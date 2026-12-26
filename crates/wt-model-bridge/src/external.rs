//! External 3D model importers (`.glb`, `.gltf`, and `.obj`) producing validated
//! `texturecraft_geom::Mesh` geometry with MikkTSpace tangents and material-slot metadata.
//!
//! Allows loading vehicles exported from War Thunder CDK AssetViewer, `wt-asset-explorer`,
//! Blender, Sketchfab, or WT Live Models alongside native `.wtveh` packs.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use glam::{Mat4, Vec2, Vec3};
use texturecraft_geom::{Mesh as TcMesh, SubMesh as TcSubMesh};
use wt_blk::{SkinVehicleKind, TextureRole, VehiclePart, infer_vehicle_part};

/// Metadata for one material discovered in an imported `.glb`, `.gltf`, or `.obj` model.
#[derive(Debug, Clone)]
pub struct ExternalMaterial {
    pub index: usize,
    pub name: String,
    pub part: VehiclePart,
}

/// Imported 3D model ready to attach to a `SkinProject`.
#[derive(Debug, Clone)]
pub struct ExternalModel {
    pub name: String,
    pub vehicle_kind: SkinVehicleKind,
    pub mesh: TcMesh,
    pub materials: Vec<ExternalMaterial>,
}

/// Load a `.glb`, `.gltf`, or `.obj` 3D mesh from disk and build a validated `texturecraft_geom::Mesh`.
pub fn load_external_mesh(path: &Path) -> Result<ExternalModel> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "glb" | "gltf" => load_gltf(path),
        "obj" => load_obj(path),
        other => bail!("Unsupported 3D model extension `.{other}` (expected .glb, .gltf, or .obj)"),
    }
}

fn load_gltf(path: &Path) -> Result<ExternalModel> {
    let (doc, buffers, _images) =
        gltf::import(path).with_context(|| format!("importing glTF/GLB `{}`", path.display()))?;

    let mut material_names: Vec<String> = doc
        .materials()
        .enumerate()
        .map(|(i, m)| {
            m.name()
                .map(str::to_string)
                .unwrap_or_else(|| format!("material_{i}"))
        })
        .collect();
    if material_names.is_empty() {
        material_names.push("default".into());
    }

    let mut positions: Vec<Vec3> = Vec::new();
    let mut normals: Vec<Vec3> = Vec::new();
    let mut uvs: Vec<Vec2> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut submeshes: Vec<TcSubMesh> = Vec::new();
    let mut any_missing_normals = false;

    let visit_node = |node: &gltf::Node<'_>,
                      world: Mat4,
                      positions: &mut Vec<Vec3>,
                      normals: &mut Vec<Vec3>,
                      uvs: &mut Vec<Vec2>,
                      indices: &mut Vec<u32>,
                      submeshes: &mut Vec<TcSubMesh>,
                      any_missing_normals: &mut bool| {
        let Some(mesh) = node.mesh() else { return };
        let normal_mat = glam::Mat3::from_mat4(world).inverse().transpose();
        let node_name = node
            .name()
            .or_else(|| mesh.name())
            .unwrap_or("part")
            .to_string();

        for (prim_idx, prim) in mesh.primitives().enumerate() {
            if prim.mode() != gltf::mesh::Mode::Triangles {
                continue;
            }
            let reader = prim.reader(|buf| buffers.get(buf.index()).map(|d| d.0.as_slice()));
            let Some(pos_iter) = reader.read_positions() else {
                continue;
            };
            let prim_positions: Vec<Vec3> = pos_iter
                .map(|p| world.transform_point3(Vec3::from_array(p)))
                .collect();
            if prim_positions.is_empty() {
                continue;
            }

            let prim_normals: Vec<Vec3> = if let Some(n_iter) = reader.read_normals() {
                n_iter
                    .map(|n| (normal_mat * Vec3::from_array(n)).normalize_or(Vec3::Y))
                    .collect()
            } else {
                *any_missing_normals = true;
                vec![Vec3::Y; prim_positions.len()]
            };

            let prim_uvs: Vec<Vec2> = if let Some(uv_iter) = reader.read_tex_coords(0) {
                uv_iter.into_f32().map(Vec2::from_array).collect()
            } else {
                vec![Vec2::ZERO; prim_positions.len()]
            };

            let prim_indices: Vec<u32> = if let Some(idx_iter) = reader.read_indices() {
                idx_iter.into_u32().collect()
            } else {
                (0..prim_positions.len() as u32).collect()
            };
            if prim_indices.len() < 3 {
                continue;
            }

            let base_v = positions.len() as u32;
            let start = indices.len() as u32;
            positions.extend_from_slice(&prim_positions);
            normals.extend_from_slice(&prim_normals);
            uvs.extend_from_slice(&prim_uvs);
            for i in prim_indices {
                indices.push(base_v + i);
            }

            let mat_idx = prim.material().index().unwrap_or(0);
            submeshes.push(TcSubMesh {
                name: if prim_idx == 0 {
                    node_name.clone()
                } else {
                    format!("{node_name}_{prim_idx}")
                },
                material: mat_idx,
                start,
                count: indices.len() as u32 - start,
            });
        }
    };

    fn walk(node: gltf::Node<'_>, parent: Mat4, f: &mut impl FnMut(&gltf::Node<'_>, Mat4)) {
        let local = Mat4::from_cols_array_2d(&node.transform().matrix());
        let world = parent * local;
        f(&node, world);
        for child in node.children() {
            walk(child, world, f);
        }
    }

    if let Some(scene) = doc.default_scene().or_else(|| doc.scenes().next()) {
        for root in scene.nodes() {
            walk(root, Mat4::IDENTITY, &mut |n, w| {
                visit_node(
                    n,
                    w,
                    &mut positions,
                    &mut normals,
                    &mut uvs,
                    &mut indices,
                    &mut submeshes,
                    &mut any_missing_normals,
                );
            });
        }
    }

    anyhow::ensure!(
        !positions.is_empty() && !indices.is_empty(),
        "glTF/GLB `{}` contains no triangle geometry",
        path.display()
    );

    finalize_external_model(
        path,
        positions,
        normals,
        uvs,
        indices,
        submeshes,
        material_names,
        any_missing_normals,
    )
}

fn load_obj(path: &Path) -> Result<ExternalModel> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("reading Wavefront OBJ `{}`", path.display()))?;

    let mut raw_pos: Vec<Vec3> = Vec::new();
    let mut raw_uv: Vec<Vec2> = Vec::new();
    let mut raw_nrm: Vec<Vec3> = Vec::new();

    let mut positions: Vec<Vec3> = Vec::new();
    let mut normals: Vec<Vec3> = Vec::new();
    let mut uvs: Vec<Vec2> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut submeshes: Vec<TcSubMesh> = Vec::new();

    let mut material_names: Vec<String> = vec!["default".into()];
    let mut mat_map: HashMap<String, usize> = HashMap::from([("default".into(), 0)]);
    let mut vertex_dedup: HashMap<(i64, i64, i64), u32> = HashMap::new();

    let mut current_group = "part".to_string();
    let mut current_mat: usize = 0;
    let mut current_start: u32 = 0;
    let mut any_missing_normals = false;

    let flush_submesh = |submeshes: &mut Vec<TcSubMesh>,
                         name: &str,
                         mat: usize,
                         start: &mut u32,
                         indices_len: usize| {
        let end = indices_len as u32;
        if end > *start {
            submeshes.push(TcSubMesh {
                name: name.to_string(),
                material: mat,
                start: *start,
                count: end - *start,
            });
            *start = end;
        }
    };

    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(tag) = parts.next() else { continue };
        match tag {
            "v" => {
                let x: f32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
                let y: f32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
                let z: f32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
                raw_pos.push(Vec3::new(x, y, z));
            }
            "vt" => {
                let u: f32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
                let v: f32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
                // OBJ UV origin is bottom-left; flip V to top-left (glTF/Dagor convention)
                raw_uv.push(Vec2::new(u, 1.0 - v));
            }
            "vn" => {
                let x: f32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
                let y: f32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(1.0);
                let z: f32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
                raw_nrm.push(Vec3::new(x, y, z).normalize_or(Vec3::Y));
            }
            "o" | "g" => {
                flush_submesh(
                    &mut submeshes,
                    &current_group,
                    current_mat,
                    &mut current_start,
                    indices.len(),
                );
                current_group = parts.collect::<Vec<_>>().join("_");
                if current_group.is_empty() {
                    current_group = "part".into();
                }
            }
            "usemtl" => {
                flush_submesh(
                    &mut submeshes,
                    &current_group,
                    current_mat,
                    &mut current_start,
                    indices.len(),
                );
                let name = parts.collect::<Vec<_>>().join("_");
                if !name.is_empty() {
                    current_mat = *mat_map.entry(name.clone()).or_insert_with(|| {
                        let id = material_names.len();
                        material_names.push(name);
                        id
                    });
                }
            }
            "f" => {
                let mut face_verts: Vec<u32> = Vec::new();
                for token in parts {
                    let mut segs = token.split('/');
                    let pi = parse_obj_index(segs.next(), raw_pos.len());
                    let ti = parse_obj_index(segs.next(), raw_uv.len());
                    let ni = parse_obj_index(segs.next(), raw_nrm.len());
                    let Some(p_idx) = pi else { continue };

                    let key = (
                        p_idx as i64,
                        ti.map(|v| v as i64).unwrap_or(-1),
                        ni.map(|v| v as i64).unwrap_or(-1),
                    );
                    let vert_idx = *vertex_dedup.entry(key).or_insert_with(|| {
                        let id = positions.len() as u32;
                        positions.push(raw_pos[p_idx]);
                        uvs.push(ti.map(|i| raw_uv[i]).unwrap_or(Vec2::ZERO));
                        if let Some(n_i) = ni {
                            normals.push(raw_nrm[n_i]);
                        } else {
                            any_missing_normals = true;
                            normals.push(Vec3::Y);
                        }
                        id
                    });
                    face_verts.push(vert_idx);
                }
                // Triangle fan for quads / n-gons
                if face_verts.len() >= 3 {
                    for k in 1..(face_verts.len() - 1) {
                        indices.push(face_verts[0]);
                        indices.push(face_verts[k]);
                        indices.push(face_verts[k + 1]);
                    }
                }
            }
            _ => {}
        }
    }

    flush_submesh(
        &mut submeshes,
        &current_group,
        current_mat,
        &mut current_start,
        indices.len(),
    );

    anyhow::ensure!(
        !positions.is_empty() && !indices.is_empty(),
        "OBJ `{}` contains no triangle faces",
        path.display()
    );

    finalize_external_model(
        path,
        positions,
        normals,
        uvs,
        indices,
        submeshes,
        material_names,
        any_missing_normals,
    )
}

fn parse_obj_index(token: Option<&str>, len: usize) -> Option<usize> {
    let s = token?.trim();
    if s.is_empty() {
        return None;
    }
    let idx: isize = s.parse().ok()?;
    if idx > 0 {
        let u = (idx - 1) as usize;
        (u < len).then_some(u)
    } else if idx < 0 {
        let u = len as isize + idx;
        (u >= 0 && (u as usize) < len).then_some(u as usize)
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn finalize_external_model(
    path: &Path,
    positions: Vec<Vec3>,
    normals: Vec<Vec3>,
    uvs: Vec<Vec2>,
    indices: Vec<u32>,
    submeshes: Vec<TcSubMesh>,
    material_names: Vec<String>,
    recompute_normals: bool,
) -> Result<ExternalModel> {
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("imported_model")
        .to_string();

    let materials: Vec<ExternalMaterial> = material_names
        .iter()
        .enumerate()
        .map(|(index, mat_name)| ExternalMaterial {
            index,
            name: mat_name.clone(),
            part: infer_vehicle_part(mat_name, TextureRole::AlbedoColor),
        })
        .collect();

    let vehicle_kind = if materials.iter().any(|m| {
        matches!(
            m.part,
            VehiclePart::Body | VehiclePart::Turret | VehiclePart::Gun | VehiclePart::Tracks
        )
    }) {
        SkinVehicleKind::Tank
    } else {
        SkinVehicleKind::Aircraft
    };

    let mut mesh = TcMesh {
        positions,
        normals,
        tangents: Vec::new(),
        uvs,
        extra_uvs: Vec::new(),
        colors: Vec::new(),
        indices,
        submeshes,
        materials: material_names,
        diagonals: Vec::new(),
    };
    if recompute_normals {
        mesh.compute_normals();
    }
    mesh.compute_tangents();
    mesh.validate()
        .map_err(|e| anyhow!("invalid imported mesh `{name}`: {e}"))?;

    Ok(ExternalModel {
        name,
        vehicle_kind,
        mesh,
        materials,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_multi_material_obj_with_quad_triangulation() {
        let obj = "\
# Simple 2-material tank box test
v 0 0 0
v 1 0 0
v 1 1 0
v 0 1 0
v 0 1 1
v 1 1 1
vt 0 0
vt 1 0
vt 1 1
vt 0 1
g hull
usemtl leopard_body_c
f 1/1 2/2 3/3 4/4
g turret
usemtl leopard_turret_c
f 4/1 3/2 6/3 5/4
";
        let tmp = std::env::temp_dir().join("wt_external_test.obj");
        fs::write(&tmp, obj).expect("write obj");
        let model = load_external_mesh(&tmp).expect("load obj");
        let _ = fs::remove_file(&tmp);

        assert_eq!(model.vehicle_kind, SkinVehicleKind::Tank);
        assert_eq!(model.mesh.triangle_count(), 4);
        assert_eq!(model.mesh.submeshes.len(), 2);
        assert_eq!(model.mesh.tangents.len(), model.mesh.vertex_count());
        assert!(model.materials.iter().any(|m| m.part == VehiclePart::Body));
        assert!(
            model
                .materials
                .iter()
                .any(|m| m.part == VehiclePart::Turret)
        );
    }
}
