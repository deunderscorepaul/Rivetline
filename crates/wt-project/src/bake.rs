//! Fast multi-threaded mesh-map baking (Ambient Occlusion, Curvature, World Height, Up-Normal)
//! and 3D world-space surface caches built on `texturecraft_geom::UvGBuffer` and `Bvh`.

use glam::Vec3;
use rayon::prelude::*;
use texturecraft_geom::{Bvh, Mesh, UvGBuffer};

/// Baked per-slot mesh maps driving smart weathering (edge metal chipping, crevice grime,
/// lower-hull mud/dust) and seamless tri-planar 3D camouflage.
#[derive(Debug, Clone)]
pub struct BakedMeshMaps {
    pub width: u32,
    pub height: u32,
    /// Ambient occlusion (`0` = fully occluded crevice, `255` = fully open).
    pub ao: Vec<u8>,
    /// Surface convexity / edge curvature (`128` = flat, `255` = sharp convex armor edge).
    pub curvature: Vec<u8>,
    /// Normalized world-space height (`0` = bottom of tracks/wheels, `255` = roof/tail fin).
    pub height_norm: Vec<u8>,
    /// Upward-facing world normal (`0` = vertical/underside, `255` = flat top deck/wing top).
    pub up_normal: Vec<u8>,
    /// World-space 3D position per baked texel (for seamless tri-planar 3D camo).
    pub world_pos: Vec<[f32; 3]>,
    /// World-space 3D normal per baked texel.
    pub world_nrm: Vec<[f32; 3]>,
    /// Whether this texel was covered by a mesh triangle.
    pub covered: Vec<bool>,
}

impl BakedMeshMaps {
    /// Sample `(ao, curvature, height, up_normal)` as `0.0..=1.0` at normalized UV `(u, v)`.
    #[inline]
    pub fn sample_maps(&self, u: f32, v: f32) -> (f32, f32, f32, f32) {
        let x = ((u.clamp(0.0, 0.9999) * self.width as f32) as usize).min(self.width as usize - 1);
        let y =
            ((v.clamp(0.0, 0.9999) * self.height as f32) as usize).min(self.height as usize - 1);
        let i = y * self.width as usize + x;
        (
            f32::from(self.ao[i]) / 255.0,
            f32::from(self.curvature[i]) / 255.0,
            f32::from(self.height_norm[i]) / 255.0,
            f32::from(self.up_normal[i]) / 255.0,
        )
    }

    /// Sample world-space 3D `(pos, normal)` at normalized UV `(u, v)`, if covered.
    #[inline]
    pub fn sample_world(&self, u: f32, v: f32) -> Option<(Vec3, Vec3)> {
        let x = ((u.clamp(0.0, 0.9999) * self.width as f32) as usize).min(self.width as usize - 1);
        let y =
            ((v.clamp(0.0, 0.9999) * self.height as f32) as usize).min(self.height as usize - 1);
        let i = y * self.width as usize + x;
        if !self.covered[i] {
            return None;
        }
        Some((
            Vec3::from_array(self.world_pos[i]),
            Vec3::from_array(self.world_nrm[i]),
        ))
    }
}

/// Bake AO, Curvature, Height, and Up-Normal maps for all mesh materials assigned to a TextureSlot.
///
/// Automatically caps the bake grid to `max_dim` (e.g. `1024`) while preserving non-square aspect
/// ratios (`4096x2048` -> `1024x512`) so baking finishes in sub-second time.
pub fn bake_slot_mesh_maps(
    mesh: &Mesh,
    bvh: &Bvh,
    materials: &[usize],
    slot_width: u32,
    slot_height: u32,
    max_dim: u32,
    ao_rays: u32,
) -> BakedMeshMaps {
    let scale = (slot_width.max(slot_height) as f32 / max_dim.max(64) as f32).max(1.0);
    let width = ((slot_width as f32 / scale).round() as u32).max(64);
    let height = ((slot_height as f32 / scale).round() as u32).max(64);
    let px = (width as usize) * (height as usize);

    let (bounds_lo, bounds_hi) = mesh.bounds();
    let mesh_diag = (bounds_hi - bounds_lo).length().max(0.01);
    let height_span = (bounds_hi.y - bounds_lo.y).max(0.001);
    let ray_bias = mesh_diag * 0.0015;
    let ao_max_dist = mesh_diag * 0.28;

    // Rasterize G-buffers for every material mapped to this slot and merge covered surfaces
    let mut world_pos = vec![[0.0f32; 3]; px];
    let mut world_nrm = vec![[0.0f32, 1.0, 0.0]; px];
    let mut geo_nrm = vec![[0.0f32, 1.0, 0.0]; px];
    let mut covered = vec![false; px];

    for &mat_idx in materials {
        if let Ok(gb) = UvGBuffer::try_new(mesh, mat_idx, width, height) {
            for i in 0..px {
                if covered[i] {
                    continue;
                }
                if let Some(s) = gb.surface(mesh, i) {
                    world_pos[i] = s.pos.to_array();
                    world_nrm[i] = s.nrm.normalize_or(Vec3::Y).to_array();
                    geo_nrm[i] = s.geo_nrm.normalize_or(Vec3::Y).to_array();
                    covered[i] = true;
                }
            }
        }
    }

    // 1. Height, Up-Normal, and raytraced Ambient Occlusion (parallel over texels)
    let mut ao = vec![255u8; px];
    let mut height_norm = vec![128u8; px];
    let mut up_normal = vec![128u8; px];
    let ray_count = ao_rays.clamp(4, 32);

    ao.par_iter_mut()
        .zip(height_norm.par_iter_mut())
        .zip(up_normal.par_iter_mut())
        .enumerate()
        .for_each(|(i, ((ao_out, h_out), up_out))| {
            if !covered[i] {
                return;
            }
            let p = Vec3::from_array(world_pos[i]);
            let n = Vec3::from_array(world_nrm[i]);
            let gn = Vec3::from_array(geo_nrm[i]);

            let h = ((p.y - bounds_lo.y) / height_span).clamp(0.0, 1.0);
            *h_out = (h * 255.0).round() as u8;
            *up_out = (n.y.clamp(0.0, 1.0) * 255.0).round() as u8;

            // Build orthonormal tangent basis around geometric normal
            let helper = if gn.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
            let t = gn.cross(helper).normalize_or(Vec3::X);
            let b = gn.cross(t);

            let origin = p + gn * ray_bias;
            let mut hits = 0u32;
            let rot = ((i as u32).wrapping_mul(2_654_435_761) & 0xFFFF) as f32 / 65536.0
                * std::f32::consts::TAU;

            for r in 0..ray_count {
                // Fibonacci cosine-weighted hemisphere directions
                let u = (r as f32 + 0.5) / ray_count as f32;
                let phi = rot + r as f32 * 2.399_963_2;
                let sin_t = (1.0 - u).max(0.0).sqrt();
                let cos_t = u.sqrt();
                let dir = (t * (phi.cos() * sin_t) + b * (phi.sin() * sin_t) + gn * cos_t)
                    .normalize_or(gn);
                if bvh.occluded(origin, dir, ao_max_dist) {
                    hits += 1;
                }
            }
            let openness = 1.0 - (hits as f32 / ray_count as f32);
            *ao_out = (openness.clamp(0.0, 1.0) * 255.0).round() as u8;
        });

    // 2. Curvature / Convexity from screen-space normal divergence across adjacent UV texels
    let w = width as usize;
    let h = height as usize;
    let mut curvature = vec![128u8; px];
    curvature
        .par_iter_mut()
        .enumerate()
        .for_each(|(i, curv_out)| {
            if !covered[i] {
                return;
            }
            let x = i % w;
            let y = i / w;
            let p0 = Vec3::from_array(world_pos[i]);
            let n0 = Vec3::from_array(world_nrm[i]);

            let mut convex_sum = 0.0f32;
            let mut count = 0.0f32;
            for (dx, dy) in [(-2i32, 0), (2, 0), (0, -2), (0, 2), (-1, -1), (1, 1)] {
                let nx = x as i32 + dx;
                let ny = y as i32 + dy;
                if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                    continue;
                }
                let j = (ny as usize) * w + (nx as usize);
                if !covered[j] {
                    continue;
                }
                let dp = Vec3::from_array(world_pos[j]) - p0;
                let dist = dp.length();
                if dist > 1e-5 && dist < mesh_diag * 0.08 {
                    let dn = Vec3::from_array(world_nrm[j]) - n0;
                    // Positive dot(dn, dp / dist) -> convex outward edge; negative -> concave crease
                    convex_sum += dn.dot(dp / dist);
                    count += 1.0;
                }
            }
            if count > 0.0 {
                let c = (0.5 + (convex_sum / count) * 2.4).clamp(0.0, 1.0);
                *curv_out = (c * 255.0).round() as u8;
            }
        });

    BakedMeshMaps {
        width,
        height,
        ao,
        curvature,
        height_norm,
        up_normal,
        world_pos,
        world_nrm,
        covered,
    }
}
