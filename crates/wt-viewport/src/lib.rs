//! Custom hardware-accelerated War Thunder `wgpu` 3D viewport embedded in `egui`.
//!
//! Renders multi-material `texturecraft_geom::Mesh` vehicles with:
//! - Dagor PBR shading (GGX specular, Hangar daylight rig, MikkTSpace normal mapping)
//! - Live War Thunder tank camo-passthrough compositor (scale, rotation, wear sliders)
//! - 7 instant channel inspection modes (`1`–`7` hotkeys)
//! - Hardware `Depth32Float` offscreen target blitted cleanly into `egui`'s render pass

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use bytemuck::{Pod, Zeroable};
use egui_wgpu::{CallbackResources, CallbackTrait, ScreenDescriptor};
use glam::{Mat4, Vec3};
use rayon::prelude::*;
use texturecraft_geom::{Mesh, OrbitCamera};
use wgpu::util::DeviceExt;
use wt_project::{SkinProject, TankCamoPreviewParams};

/// Interactive channel & shading inspection modes (Hotkeys `1`–`7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    FinalPbr = 0,
    Albedo = 1,
    CamoMask = 2,
    Roughness = 3,
    Metallic = 4,
    Normals = 5,
    UvChecker = 6,
}

impl ViewMode {
    pub const ALL: [Self; 7] = [
        Self::FinalPbr,
        Self::Albedo,
        Self::CamoMask,
        Self::Roughness,
        Self::Metallic,
        Self::Normals,
        Self::UvChecker,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::FinalPbr => "1: Final PBR",
            Self::Albedo => "2: Albedo (_c RGB)",
            Self::CamoMask => "3: Tank Camo Mask (_c A)",
            Self::Roughness => "4: Roughness (_n R)",
            Self::Metallic => "5: Metallic (_n B)",
            Self::Normals => "6: Normals (_n G+A)",
            Self::UvChecker => "7: UV Grid",
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuVertex {
    position: [f32; 3],
    normal: [f32; 3],
    tangent: [f32; 4],
    uv: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct FrameUniforms {
    view_proj: [[f32; 4]; 4],
    camera_pos: [f32; 4],
    camo_params: [f32; 4],
    display_params: [f32; 4],
}

/// CPU-side snapshot of one slot's textures ready to upload if its `revision` changed.
pub struct SlotUpload {
    pub slot_index: usize,
    pub revision: u64,
    pub mr_revision: u64,
    pub normal_revision: u64,
    pub damaged: bool,
    pub damage_revision: u64,
    pub width: u32,
    pub height: u32,
    /// When `Some([x0, y0, x1, y1])`, `albedo_rgba` / `mr_rgba` contain tightly packed sub-rect pixels.
    pub partial_rect: Option<[u32; 4]>,
    pub albedo_rgba: Option<Arc<Vec<u8>>>,
    pub mr_rgba: Option<Arc<Vec<u8>>>,
    pub normal_gl_rgba: Option<Arc<Vec<u8>>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SlotRevState {
    rev: u64,
    mr_rev: u64,
    normal_rev: u64,
    damaged: bool,
    damage_rev: u64,
    width: u32,
    height: u32,
}

/// CPU-side snapshot of the mesh ready to upload if `mesh_revision` changed.
pub struct MeshUpload {
    pub revision: u64,
    pub(crate) vertices: Vec<GpuVertex>,
    pub indices: Vec<u32>,
    /// `(slot_index, index_start, index_count)` draw calls.
    pub draws: Vec<(usize, u32, u32)>,
}

/// Shared revision tracker committed inside `CallbackTrait::prepare` so discarded `egui`
/// sizing passes or clipped frames can never drop a pending mesh or texture upload.
#[derive(Default)]
struct UploadedRevisions {
    mesh_rev: u64,
    slot_revs: HashMap<usize, SlotRevState>,
}

/// Frame parameters passed from the `egui` UI into `egui_wgpu::Callback`.
pub struct ViewportCallback {
    pub width_px: u32,
    pub height_px: u32,
    pub view_proj: Mat4,
    pub camera_pos: Vec3,
    pub camo_preview: TankCamoPreviewParams,
    pub view_mode: ViewMode,
    pub light_yaw_rad: f32,
    pub exposure: f32,
    pub show_symmetry_guide: bool,
    pub preview_damaged: bool,
    pub camo_swatch_slot: Option<usize>,
    pub mesh_upload: Option<MeshUpload>,
    pub slot_uploads: Vec<SlotUpload>,
    uploaded: Arc<Mutex<UploadedRevisions>>,
}

/// Snapshot helper that prepares a [`ViewportCallback`] from the live [`SkinProject`].
/// Tracks uploaded revisions so unchanged 4K textures are never re-copied or re-uploaded.
#[derive(Default)]
pub struct ViewportSyncState {
    uploaded: Arc<Mutex<UploadedRevisions>>,
}

type MipCache = (u32, u32, Vec<u8>);

impl ViewportSyncState {
    pub fn invalidate_all(&mut self) {
        if let Ok(mut guard) = self.uploaded.lock() {
            guard.mesh_rev = 0;
            guard.slot_revs.clear();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_callback(
        &mut self,
        project: &SkinProject,
        camera: &OrbitCamera,
        width_px: u32,
        height_px: u32,
        view_mode: ViewMode,
        light_yaw_rad: f32,
        exposure: f32,
        show_symmetry_guide: bool,
    ) -> ViewportCallback {
        let aspect = (width_px.max(1) as f32) / (height_px.max(1) as f32);
        let (uploaded_mesh_rev, uploaded_slot_revs) = self
            .uploaded
            .lock()
            .map(|g| (g.mesh_rev, g.slot_revs.clone()))
            .unwrap_or_default();

        let mesh_upload = if uploaded_mesh_rev != project.mesh_revision {
            Some(build_mesh_upload(
                &project.mesh,
                &project.material_to_slot,
                project.active_slot,
                project.mesh_revision,
            ))
        } else {
            None
        };

        let mut slot_uploads = Vec::new();
        for (idx, slot) in project.slots.iter().enumerate() {
            let use_damaged = project.preview_damaged
                && slot.damage_settings.enabled
                && slot.damage_preview.is_some();
            let prev = uploaded_slot_revs.get(&idx).copied();
            if use_damaged {
                if prev.is_some_and(|p| {
                    p.damaged
                        && p.damage_rev == slot.damage_revision
                        && p.width == slot.width
                        && p.height == slot.height
                }) {
                    continue;
                }
                let dmg = slot.damage_preview.as_ref().expect("checked above");
                slot_uploads.push(SlotUpload {
                    slot_index: idx,
                    revision: slot.revision,
                    mr_revision: slot.mr_revision,
                    normal_revision: slot.normal_revision,
                    damaged: true,
                    damage_revision: slot.damage_revision,
                    width: slot.width,
                    height: slot.height,
                    partial_rect: None,
                    albedo_rgba: Some(Arc::new(dmg.albedo_rgba.clone())),
                    mr_rgba: Some(Arc::new(dmg.mr_rgba.clone())),
                    normal_gl_rgba: Some(Arc::new(dmg.normal_gl_rgba.clone())),
                });
                continue;
            }

            let switched_from_damaged = prev.is_some_and(|p| p.damaged);
            if !switched_from_damaged
                && prev.is_some_and(|p| {
                    p.rev == slot.revision && p.width == slot.width && p.height == slot.height
                })
            {
                continue;
            }
            let same_dims = !switched_from_damaged
                && prev.is_some_and(|p| p.width == slot.width && p.height == slot.height);
            let partial_rect = if same_dims
                && let Some(p) = prev
                && let Some(dirty) = slot.dirty_rect_since(p.rev)
            {
                let ax0 = dirty.x0 & !31;
                let ay0 = dirty.y0 & !31;
                let ax1 = ((dirty.x1 + 31) & !31).min(slot.width);
                let ay1 = ((dirty.y1 + 31) & !31).min(slot.height);
                let sub_area =
                    u64::from(ax1.saturating_sub(ax0)) * u64::from(ay1.saturating_sub(ay0));
                let full_area = u64::from(slot.width) * u64::from(slot.height);
                if sub_area > 0 && sub_area * 2 < full_area {
                    Some([ax0, ay0, ax1, ay1])
                } else {
                    None
                }
            } else {
                None
            };

            let need_mr = !same_dims || prev.is_none_or(|p| p.mr_rev != slot.mr_revision);
            let need_normal =
                !same_dims || prev.is_none_or(|p| p.normal_rev != slot.normal_revision);

            if let Some(rect) = partial_rect {
                let extract = |buf: &[u8]| -> Arc<Vec<u8>> {
                    let sw = slot.width as usize;
                    let x0 = rect[0] as usize;
                    let y0 = rect[1] as usize;
                    let rw = (rect[2] - rect[0]) as usize;
                    let rh = (rect[3] - rect[1]) as usize;
                    let mut sub = Vec::with_capacity(rw * rh * 4);
                    for dy in 0..rh {
                        let start = ((y0 + dy) * sw + x0) * 4;
                        sub.extend_from_slice(&buf[start..start + rw * 4]);
                    }
                    Arc::new(sub)
                };
                slot_uploads.push(SlotUpload {
                    slot_index: idx,
                    revision: slot.revision,
                    mr_revision: slot.mr_revision,
                    normal_revision: slot.normal_revision,
                    damaged: false,
                    damage_revision: slot.damage_revision,
                    width: slot.width,
                    height: slot.height,
                    partial_rect: Some(rect),
                    albedo_rgba: Some(extract(&slot.composited_albedo_rgba)),
                    mr_rgba: need_mr.then(|| extract(&slot.composited_mr_rgba)),
                    normal_gl_rgba: None,
                });
            } else {
                slot_uploads.push(SlotUpload {
                    slot_index: idx,
                    revision: slot.revision,
                    mr_revision: slot.mr_revision,
                    normal_revision: slot.normal_revision,
                    damaged: false,
                    damage_revision: slot.damage_revision,
                    width: slot.width,
                    height: slot.height,
                    partial_rect: None,
                    albedo_rgba: Some(Arc::new(slot.composited_albedo_rgba.clone())),
                    mr_rgba: need_mr.then(|| Arc::new(slot.composited_mr_rgba.clone())),
                    normal_gl_rgba: need_normal
                        .then(|| Arc::new(slot.composited_normal_gl_rgba.clone())),
                });
            }
        }

        ViewportCallback {
            width_px: width_px.max(1),
            height_px: height_px.max(1),
            view_proj: camera.view_proj(aspect),
            camera_pos: camera.eye(),
            camo_preview: project.camo_preview,
            view_mode,
            light_yaw_rad,
            exposure,
            show_symmetry_guide,
            preview_damaged: project.preview_damaged,
            camo_swatch_slot: project.camo_swatch_slot,
            mesh_upload,
            slot_uploads,
            uploaded: Arc::clone(&self.uploaded),
        }
    }
}

fn build_mesh_upload(
    mesh: &Mesh,
    material_to_slot: &[Option<usize>],
    fallback_slot: usize,
    revision: u64,
) -> MeshUpload {
    let mut vertices = Vec::with_capacity(mesh.positions.len());
    for i in 0..mesh.positions.len() {
        let p = mesh.positions[i];
        let n = mesh.normals.get(i).copied().unwrap_or(Vec3::Y);
        let t = mesh
            .tangents
            .get(i)
            .copied()
            .unwrap_or(glam::Vec4::new(1.0, 0.0, 0.0, 1.0));
        let uv = mesh.uvs.get(i).copied().unwrap_or(glam::Vec2::ZERO);
        vertices.push(GpuVertex {
            position: p.to_array(),
            normal: n.to_array(),
            tangent: t.to_array(),
            uv: uv.to_array(),
        });
    }

    let draws = if mesh.submeshes.is_empty() {
        vec![(fallback_slot, 0, mesh.indices.len() as u32)]
    } else if material_to_slot.is_empty() {
        mesh.submeshes
            .iter()
            .map(|sm| (fallback_slot, sm.start, sm.count))
            .collect()
    } else {
        mesh.submeshes
            .iter()
            .filter_map(|sm| {
                let slot = material_to_slot.get(sm.material).and_then(|&s| s)?;
                Some((slot, sm.start, sm.count))
            })
            .collect()
    };

    MeshUpload {
        revision,
        vertices,
        indices: mesh.indices.clone(),
        draws,
    }
}

const CACHED_MIP_LEVEL: u32 = 5;

struct GpuSlotTextures {
    width: u32,
    height: u32,
    mip_level_count: u32,
    albedo_tex: wgpu::Texture,
    albedo_view: wgpu::TextureView,
    albedo_mip5: Option<(u32, u32, Vec<u8>)>,
    mr_tex: wgpu::Texture,
    mr_view: wgpu::TextureView,
    mr_mip5: Option<(u32, u32, Vec<u8>)>,
    normal_tex: wgpu::Texture,
    normal_view: wgpu::TextureView,
}

struct OffscreenTarget {
    width: u32,
    height: u32,
    _color_tex: wgpu::Texture,
    color_view: wgpu::TextureView,
    _depth_tex: wgpu::Texture,
    depth_view: wgpu::TextureView,
    blit_bind_group: wgpu::BindGroup,
}

struct GpuMesh {
    vertex_buf: wgpu::Buffer,
    index_buf: wgpu::Buffer,
    draws: Vec<(usize, u32, u32)>,
}

/// Persistent GPU resources stored in `egui_wgpu::CallbackResources`.
pub struct ViewportRenderer {
    scene_pipeline: wgpu::RenderPipeline,
    blit_pipeline: wgpu::RenderPipeline,
    uniform_buf: wgpu::Buffer,
    frame_bind_group: wgpu::BindGroup,
    mat_bind_group_layout: wgpu::BindGroupLayout,
    blit_bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    fallback_slot: GpuSlotTextures,
    default_camo_tex: wgpu::Texture,
    default_camo_view: wgpu::TextureView,
    slots: HashMap<usize, GpuSlotTextures>,
    mesh: Option<GpuMesh>,
    offscreen: Option<OffscreenTarget>,
}

impl ViewportRenderer {
    /// Initialize GPU pipelines and register into `egui_wgpu::CallbackResources`.
    pub fn register(render_state: &egui_wgpu::RenderState) {
        let renderer = Self::new(
            &render_state.device,
            &render_state.queue,
            render_state.target_format,
        );
        render_state
            .renderer
            .write()
            .callback_resources
            .insert(renderer);
    }

    fn new(device: &wgpu::Device, queue: &wgpu::Queue, target_format: wgpu::TextureFormat) -> Self {
        let scene_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("wt_dagor_pbr_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });
        let blit_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("wt_viewport_blit_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("blit.wgsl").into()),
        });

        let frame_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("wt_frame_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };

        let mat_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("wt_material_bgl"),
                entries: &[
                    tex_entry(0),
                    tex_entry(1),
                    tex_entry(2),
                    tex_entry(3),
                    wgpu::BindGroupLayoutEntry {
                        binding: 4,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });

        let blit_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("wt_blit_bgl"),
                entries: &[
                    tex_entry(0),
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });

        let scene_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("wt_scene_pipeline_layout"),
            bind_group_layouts: &[Some(&frame_bgl), Some(&mat_bind_group_layout)],
            immediate_size: 0,
        });

        let scene_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("wt_dagor_pbr_pipeline"),
            layout: Some(&scene_layout),
            vertex: wgpu::VertexState {
                module: &scene_shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<GpuVertex>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x3,
                        1 => Float32x3,
                        2 => Float32x4,
                        3 => Float32x2
                    ],
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &scene_shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let blit_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("wt_blit_pipeline_layout"),
            bind_group_layouts: &[Some(&blit_bind_group_layout)],
            immediate_size: 0,
        });

        let blit_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("wt_blit_pipeline"),
            layout: Some(&blit_layout),
            vertex: wgpu::VertexState {
                module: &blit_shader,
                entry_point: Some("vs_blit"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &blit_shader,
                entry_point: Some("fs_blit"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let init_uniforms = FrameUniforms {
            view_proj: Mat4::IDENTITY.to_cols_array_2d(),
            camera_pos: [0.0, 1.0, 3.0, 1.0],
            camo_params: [1.0, 0.0, 0.0, 0.0],
            display_params: [0.0, 0.7, 1.0, 0.0],
        };
        let uniform_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("wt_frame_uniforms"),
            contents: bytemuck::bytes_of(&init_uniforms),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let frame_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("wt_frame_bg"),
            layout: &frame_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buf.as_entire_binding(),
            }],
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("wt_linear_repeat_sampler"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });

        let fallback_slot = create_slot_textures(
            device,
            queue,
            1,
            1,
            &[120, 128, 118, 255],
            &[0, 180, 0, 255],
            &[128, 128, 255, 255],
        );
        // Built-in default olive-drab camo swatch when a tank skin doesn't ship one
        let (default_camo_tex, default_camo_view, _) = upload_rgba_texture(
            device,
            queue,
            "wt_default_camo",
            2,
            2,
            &[
                84, 92, 66, 255, 76, 84, 58, 255, 76, 84, 58, 255, 88, 96, 68, 255,
            ],
        );

        Self {
            scene_pipeline,
            blit_pipeline,
            uniform_buf,
            frame_bind_group,
            mat_bind_group_layout,
            blit_bind_group_layout,
            sampler,
            fallback_slot,
            default_camo_tex,
            default_camo_view,
            slots: HashMap::new(),
            mesh: None,
            offscreen: None,
        }
    }

    fn ensure_offscreen(&mut self, device: &wgpu::Device, width: u32, height: u32) {
        let w = width.max(1);
        let h = height.max(1);
        if self
            .offscreen
            .as_ref()
            .is_some_and(|o| o.width == w && o.height == h)
        {
            return;
        }
        let color_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("wt_offscreen_color"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let color_view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("wt_offscreen_depth"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let blit_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("wt_blit_bg"),
            layout: &self.blit_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&color_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });

        self.offscreen = Some(OffscreenTarget {
            width: w,
            height: h,
            _color_tex: color_tex,
            color_view,
            _depth_tex: depth_tex,
            depth_view,
            blit_bind_group,
        });
    }
}

fn generate_mip_level(src: &[u8], src_w: u32, src_h: u32) -> (u32, u32, Vec<u8>) {
    let dst_w = (src_w / 2).max(1);
    let dst_h = (src_h / 2).max(1);
    let mut dst = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    let sw = src_w as usize;
    let dw = dst_w as usize;
    let fill_row = |y: usize, row: &mut [u8]| {
        let sy0 = (y * 2).min(src_h as usize - 1);
        let sy1 = (y * 2 + 1).min(src_h as usize - 1);
        for x in 0..dw {
            let sx0 = (x * 2).min(sw - 1);
            let sx1 = (x * 2 + 1).min(sw - 1);
            let i00 = (sy0 * sw + sx0) * 4;
            let i10 = (sy0 * sw + sx1) * 4;
            let i01 = (sy1 * sw + sx0) * 4;
            let i11 = (sy1 * sw + sx1) * 4;
            let o = x * 4;
            for c in 0..4 {
                let sum = u32::from(src[i00 + c])
                    + u32::from(src[i10 + c])
                    + u32::from(src[i01 + c])
                    + u32::from(src[i11 + c]);
                row[o + c] = ((sum + 2) / 4) as u8;
            }
        }
    };
    if dw * dst_h as usize >= 16_384 {
        dst.par_chunks_exact_mut(dw * 4)
            .enumerate()
            .for_each(|(y, row)| fill_row(y, row));
    } else {
        for (y, row) in dst.chunks_exact_mut(dw * 4).enumerate() {
            fill_row(y, row);
        }
    }
    (dst_w, dst_h, dst)
}

fn write_texture_full_mips(
    queue: &wgpu::Queue,
    tex: &wgpu::Texture,
    base_w: u32,
    base_h: u32,
    mip_level_count: u32,
    rgba: &[u8],
) -> Option<(u32, u32, Vec<u8>)> {
    let size = wgpu::Extent3d {
        width: base_w,
        height: base_h,
        depth_or_array_layers: 1,
    };
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * base_w),
            rows_per_image: Some(base_h),
        },
        size,
    );

    let mut mip5_cache = None;
    if mip_level_count > 1 && rgba.len() >= (base_w as usize) * (base_h as usize) * 4 {
        let mut cur_w = base_w;
        let mut cur_h = base_h;
        let mut cur_data = generate_mip_level(rgba, cur_w, cur_h);
        for level in 1..mip_level_count {
            let (mw, mh, ref mdata) = cur_data;
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: level,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                mdata,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * mw),
                    rows_per_image: Some(mh),
                },
                wgpu::Extent3d {
                    width: mw,
                    height: mh,
                    depth_or_array_layers: 1,
                },
            );
            if level == CACHED_MIP_LEVEL && mip_level_count > CACHED_MIP_LEVEL + 1 {
                mip5_cache = Some((mw, mh, mdata.clone()));
            }
            cur_w = mw;
            cur_h = mh;
            if level + 1 < mip_level_count {
                cur_data = generate_mip_level(mdata, cur_w, cur_h);
            }
        }
    }
    mip5_cache
}

fn update_rgba_texture_partial(
    queue: &wgpu::Queue,
    tex: &wgpu::Texture,
    mip_level_count: u32,
    mip5_cache: &mut Option<(u32, u32, Vec<u8>)>,
    rect: [u32; 4],
    sub_rgba: &[u8],
) {
    let [mut ox, mut oy, x1, y1] = rect;
    let mut rw = x1.saturating_sub(ox);
    let mut rh = y1.saturating_sub(oy);
    if rw == 0 || rh == 0 || sub_rgba.len() < (rw as usize) * (rh as usize) * 4 {
        return;
    }

    // Mip 0 sub-rect write
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: tex,
            mip_level: 0,
            origin: wgpu::Origin3d { x: ox, y: oy, z: 0 },
            aspect: wgpu::TextureAspect::All,
        },
        sub_rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * rw),
            rows_per_image: Some(rh),
        },
        wgpu::Extent3d {
            width: rw,
            height: rh,
            depth_or_array_layers: 1,
        },
    );

    let max_sub_mip = CACHED_MIP_LEVEL.min(mip_level_count.saturating_sub(1));
    let mut cur_buf: Option<Vec<u8>> = None;
    for level in 1..=max_sub_mip {
        let src = cur_buf.as_deref().unwrap_or(sub_rgba);
        let (nw, nh, next) = generate_mip_level(src, rw, rh);
        ox /= 2;
        oy /= 2;
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: tex,
                mip_level: level,
                origin: wgpu::Origin3d { x: ox, y: oy, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            &next,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * nw),
                rows_per_image: Some(nh),
            },
            wgpu::Extent3d {
                width: nw,
                height: nh,
                depth_or_array_layers: 1,
            },
        );
        rw = nw;
        rh = nh;
        cur_buf = Some(next);
    }

    // Update cached mip 5 and regenerate tiny tail mips 6..N (< 0.05 ms)
    if mip_level_count > CACHED_MIP_LEVEL + 1
        && let Some((m5w, m5h, m5_data)) = mip5_cache.as_mut()
        && let Some(sub_m5) = cur_buf.as_ref()
    {
        let dst_w = *m5w as usize;
        let dst_h = *m5h as usize;
        for dy in 0..(rh as usize) {
            let ty = oy as usize + dy;
            if ty >= dst_h {
                break;
            }
            for dx in 0..(rw as usize) {
                let tx = ox as usize + dx;
                if tx >= dst_w {
                    break;
                }
                let s = (dy * rw as usize + dx) * 4;
                let d = (ty * dst_w + tx) * 4;
                m5_data[d..d + 4].copy_from_slice(&sub_m5[s..s + 4]);
            }
        }
        let mut cur_w = *m5w;
        let mut cur_h = *m5h;
        let mut cur = generate_mip_level(m5_data, cur_w, cur_h);
        for level in (CACHED_MIP_LEVEL + 1)..mip_level_count {
            let (mw, mh, ref mdata) = cur;
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: level,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                mdata,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * mw),
                    rows_per_image: Some(mh),
                },
                wgpu::Extent3d {
                    width: mw,
                    height: mh,
                    depth_or_array_layers: 1,
                },
            );
            cur_w = mw;
            cur_h = mh;
            if level + 1 < mip_level_count {
                cur = generate_mip_level(mdata, cur_w, cur_h);
            }
        }
    }
}

fn upload_rgba_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> (wgpu::Texture, wgpu::TextureView, Option<MipCache>) {
    let base_w = width.max(1);
    let base_h = height.max(1);
    let max_dim = base_w.max(base_h);
    let mip_level_count = max_dim.ilog2() + 1;
    let size = wgpu::Extent3d {
        width: base_w,
        height: base_h,
        depth_or_array_layers: 1,
    };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size,
        mip_level_count,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let mip5_cache = write_texture_full_mips(queue, &tex, base_w, base_h, mip_level_count, rgba);
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view, mip5_cache)
}

fn create_slot_textures(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    width: u32,
    height: u32,
    albedo_rgba: &[u8],
    mr_rgba: &[u8],
    normal_rgba: &[u8],
) -> GpuSlotTextures {
    let base_w = width.max(1);
    let base_h = height.max(1);
    let mip_level_count = base_w.max(base_h).ilog2() + 1;
    let (albedo_tex, albedo_view, albedo_mip5) =
        upload_rgba_texture(device, queue, "wt_slot_albedo", base_w, base_h, albedo_rgba);
    let (mr_tex, mr_view, mr_mip5) =
        upload_rgba_texture(device, queue, "wt_slot_mr", base_w, base_h, mr_rgba);
    let (normal_tex, normal_view, _) =
        upload_rgba_texture(device, queue, "wt_slot_normal", base_w, base_h, normal_rgba);
    GpuSlotTextures {
        width: base_w,
        height: base_h,
        mip_level_count,
        albedo_tex,
        albedo_view,
        albedo_mip5,
        mr_tex,
        mr_view,
        mr_mip5,
        normal_tex,
        normal_view,
    }
}

impl CallbackTrait for ViewportCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &ScreenDescriptor,
        egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Some(renderer) = callback_resources.get_mut::<ViewportRenderer>() else {
            return Vec::new();
        };

        // 1. Upload mesh if changed
        if let Some(m) = &self.mesh_upload {
            let vertex_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("wt_vehicle_vb"),
                contents: bytemuck::cast_slice(&m.vertices),
                usage: wgpu::BufferUsages::VERTEX,
            });
            let index_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("wt_vehicle_ib"),
                contents: bytemuck::cast_slice(&m.indices),
                usage: wgpu::BufferUsages::INDEX,
            });
            renderer.mesh = Some(GpuMesh {
                vertex_buf,
                index_buf,
                draws: m.draws.clone(),
            });
            if let Ok(mut guard) = self.uploaded.lock() {
                guard.mesh_rev = m.revision;
            }
        }

        // 2. Upload any modified slot textures (sub-rect in-place for brush strokes, selective channels otherwise)
        for up in &self.slot_uploads {
            let dims_match = renderer
                .slots
                .get(&up.slot_index)
                .is_some_and(|s| s.width == up.width && s.height == up.height);
            if let Some(rect) = up.partial_rect
                && dims_match
                && let Some(gpu_slot) = renderer.slots.get_mut(&up.slot_index)
            {
                if let Some(ref sub) = up.albedo_rgba {
                    update_rgba_texture_partial(
                        queue,
                        &gpu_slot.albedo_tex,
                        gpu_slot.mip_level_count,
                        &mut gpu_slot.albedo_mip5,
                        rect,
                        sub,
                    );
                }
                if let Some(ref sub) = up.mr_rgba {
                    update_rgba_texture_partial(
                        queue,
                        &gpu_slot.mr_tex,
                        gpu_slot.mip_level_count,
                        &mut gpu_slot.mr_mip5,
                        rect,
                        sub,
                    );
                }
            } else if dims_match && let Some(gpu_slot) = renderer.slots.get_mut(&up.slot_index) {
                if let Some(ref full) = up.albedo_rgba {
                    gpu_slot.albedo_mip5 = write_texture_full_mips(
                        queue,
                        &gpu_slot.albedo_tex,
                        gpu_slot.width,
                        gpu_slot.height,
                        gpu_slot.mip_level_count,
                        full,
                    );
                }
                if let Some(ref full) = up.mr_rgba {
                    gpu_slot.mr_mip5 = write_texture_full_mips(
                        queue,
                        &gpu_slot.mr_tex,
                        gpu_slot.width,
                        gpu_slot.height,
                        gpu_slot.mip_level_count,
                        full,
                    );
                }
                if let Some(ref full) = up.normal_gl_rgba {
                    write_texture_full_mips(
                        queue,
                        &gpu_slot.normal_tex,
                        gpu_slot.width,
                        gpu_slot.height,
                        gpu_slot.mip_level_count,
                        full,
                    );
                }
            } else if let (Some(albedo), Some(mr), Some(normal)) =
                (&up.albedo_rgba, &up.mr_rgba, &up.normal_gl_rgba)
            {
                let gpu_slot =
                    create_slot_textures(device, queue, up.width, up.height, albedo, mr, normal);
                renderer.slots.insert(up.slot_index, gpu_slot);
            }
            if let Ok(mut guard) = self.uploaded.lock() {
                guard.slot_revs.insert(
                    up.slot_index,
                    SlotRevState {
                        rev: up.revision,
                        mr_rev: up.mr_revision,
                        normal_rev: up.normal_revision,
                        damaged: up.damaged,
                        damage_rev: up.damage_revision,
                        width: up.width,
                        height: up.height,
                    },
                );
            }
        }

        // 3. Update frame uniforms
        let uniforms = FrameUniforms {
            view_proj: self.view_proj.to_cols_array_2d(),
            camera_pos: [
                self.camera_pos.x,
                self.camera_pos.y,
                self.camera_pos.z,
                if self.preview_damaged { 1.0 } else { 0.0 },
            ],
            camo_params: [
                self.camo_preview.scale,
                self.camo_preview.rotation_deg.to_radians(),
                self.camo_preview.wear,
                if self.camo_preview.enabled { 1.0 } else { 0.0 },
            ],
            display_params: [
                (self.view_mode as u32) as f32,
                self.light_yaw_rad,
                self.exposure,
                if self.show_symmetry_guide { 1.0 } else { 0.0 },
            ],
        };
        queue.write_buffer(&renderer.uniform_buf, 0, bytemuck::bytes_of(&uniforms));

        // 4. Resize offscreen color + depth target and render the 3D vehicle
        renderer.ensure_offscreen(device, self.width_px, self.height_px);
        let Some(offscreen) = renderer.offscreen.as_ref() else {
            return Vec::new();
        };

        let camo_view = self
            .camo_swatch_slot
            .and_then(|idx| renderer.slots.get(&idx))
            .map(|s| &s.albedo_view)
            .unwrap_or(&renderer.default_camo_view);
        let _ = &renderer.default_camo_tex;

        // Pre-build bind groups per unique slot used in this draw list
        let mut draw_bgs: HashMap<usize, wgpu::BindGroup> = HashMap::new();
        if let Some(mesh) = &renderer.mesh {
            for &(slot_idx, _, _) in &mesh.draws {
                draw_bgs.entry(slot_idx).or_insert_with(|| {
                    let s = renderer
                        .slots
                        .get(&slot_idx)
                        .unwrap_or(&renderer.fallback_slot);
                    device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("wt_mat_bg"),
                        layout: &renderer.mat_bind_group_layout,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::TextureView(&s.albedo_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::TextureView(&s.mr_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: wgpu::BindingResource::TextureView(&s.normal_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 3,
                                resource: wgpu::BindingResource::TextureView(camo_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 4,
                                resource: wgpu::BindingResource::Sampler(&renderer.sampler),
                            },
                        ],
                    })
                });
            }
        }

        {
            let mut pass = egui_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("wt_3d_scene_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &offscreen.color_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.067,
                            g: 0.078,
                            b: 0.102,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &offscreen.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            if let Some(mesh) = &renderer.mesh {
                pass.set_pipeline(&renderer.scene_pipeline);
                pass.set_bind_group(0, &renderer.frame_bind_group, &[]);
                pass.set_vertex_buffer(0, mesh.vertex_buf.slice(..));
                pass.set_index_buffer(mesh.index_buf.slice(..), wgpu::IndexFormat::Uint32);
                for &(slot_idx, start, count) in &mesh.draws {
                    if count == 0 {
                        continue;
                    }
                    if let Some(bg) = draw_bgs.get(&slot_idx) {
                        pass.set_bind_group(1, bg, &[]);
                        pass.draw_indexed(start..(start + count), 0, 0..1);
                    }
                }
            }
        }

        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &CallbackResources,
    ) {
        let Some(renderer) = callback_resources.get::<ViewportRenderer>() else {
            return;
        };
        let Some(offscreen) = &renderer.offscreen else {
            return;
        };
        render_pass.set_pipeline(&renderer.blit_pipeline);
        render_pass.set_bind_group(0, &offscreen.blit_bind_group, &[]);
        render_pass.draw(0..3, 0..1);
    }
}
