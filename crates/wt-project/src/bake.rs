//! Fast multi-threaded mesh-map baking (Ambient Occlusion, Curvature, World Height, Up-Normal)
//! and 3D world-space surface caches built on `texturecraft_geom::UvGBuffer` and `Bvh`.

use glam::{Vec2, Vec3};
use rayon::prelude::*;
use texturecraft_geom::{Bvh, Mesh};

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
    /// Whether this texel has valid world-space data (covered triangles plus 2-pass UV-gutter dilation).
    pub world_valid: Vec<bool>,
    /// Maximum world-space distance between neighboring texels before treating them as a UV seam.
    pub seam_threshold: f32,
}

impl BakedMeshMaps {
    /// Sample `(ao, curvature, height, up_normal)` as `0.0..=1.0` at normalized UV `(u, v)`
    /// using bilinear interpolation across covered corners (falling back to nearest texel).
    #[inline]
    pub fn sample_maps(&self, u: f32, v: f32) -> (f32, f32, f32, f32) {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 {
            return (1.0, 0.5, 0.5, 0.5);
        }
        let gx = (u.clamp(0.0, 1.0) * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
        let gy = (v.clamp(0.0, 1.0) * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let x0 = gx.floor() as usize;
        let y0 = gy.floor() as usize;
        let x1 = (x0 + 1).min(w - 1);
        let y1 = (y0 + 1).min(h - 1);
        let fx = gx - x0 as f32;
        let fy = gy - y0 as f32;

        let corners = [
            (y0 * w + x0, (1.0 - fx) * (1.0 - fy)),
            (y0 * w + x1, fx * (1.0 - fy)),
            (y1 * w + x0, (1.0 - fx) * fy),
            (y1 * w + x1, fx * fy),
        ];

        let mut ao = 0.0f32;
        let mut curv = 0.0f32;
        let mut height = 0.0f32;
        let mut up = 0.0f32;
        let mut wsum = 0.0f32;
        for (idx, weight) in corners {
            if self.covered[idx] && weight > 0.0 {
                ao += f32::from(self.ao[idx]) * weight;
                curv += f32::from(self.curvature[idx]) * weight;
                height += f32::from(self.height_norm[idx]) * weight;
                up += f32::from(self.up_normal[idx]) * weight;
                wsum += weight;
            }
        }
        if wsum > 1e-4 {
            let inv = 1.0 / (255.0 * wsum);
            return (ao * inv, curv * inv, height * inv, up * inv);
        }
        let nx = (gx.round() as usize).min(w - 1);
        let ny = (gy.round() as usize).min(h - 1);
        let i = ny * w + nx;
        (
            f32::from(self.ao[i]) / 255.0,
            f32::from(self.curvature[i]) / 255.0,
            f32::from(self.height_norm[i]) / 255.0,
            f32::from(self.up_normal[i]) / 255.0,
        )
    }

    /// Ultra-fast single-lookup world position for bounding-sphere early-out in 4K decal passes.
    #[inline]
    pub fn sample_world_fast(&self, u: f32, v: f32) -> Option<Vec3> {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 {
            return None;
        }
        let nx = ((u.clamp(0.0, 0.9999) * w as f32) as usize).min(w - 1);
        let ny = ((v.clamp(0.0, 0.9999) * h as f32) as usize).min(h - 1);
        let i = ny * w + nx;
        if !self.world_valid[i] {
            return None;
        }
        Some(Vec3::from_array(self.world_pos[i]))
    }

    /// Sample world-space 3D `(pos, normal)` at normalized UV `(u, v)` using seam-aware bilinear
    /// interpolation with affine 3-corner parallelogram completion along UV island borders.
    #[inline]
    pub fn sample_world(&self, u: f32, v: f32) -> Option<(Vec3, Vec3)> {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 {
            return None;
        }
        let gx = u.clamp(0.0, 1.0) * w as f32 - 0.5;
        let gy = v.clamp(0.0, 1.0) * h as f32 - 0.5;
        let nx = (gx.round().clamp(0.0, (w - 1) as f32)) as usize;
        let ny = (gy.round().clamp(0.0, (h - 1) as f32)) as usize;
        let ni = ny * w + nx;
        if !self.world_valid[ni] {
            return None;
        }

        let ref_p = Vec3::from_array(self.world_pos[ni]);
        let ref_n = Vec3::from_array(self.world_nrm[ni]);
        let max_dist_sq = self.seam_threshold * self.seam_threshold;

        let gxc = gx.clamp(0.0, (w - 1) as f32);
        let gyc = gy.clamp(0.0, (h - 1) as f32);
        let x0 = gxc.floor() as usize;
        let y0 = gyc.floor() as usize;
        let x1 = (x0 + 1).min(w - 1);
        let y1 = (y0 + 1).min(h - 1);
        let fx = gxc - x0 as f32;
        let fy = gyc - y0 as f32;

        // Corner order: 0=(0,0), 1=(1,0), 2=(0,1), 3=(1,1)
        let idxs = [y0 * w + x0, y0 * w + x1, y1 * w + x0, y1 * w + x1];
        let weights = [
            (1.0 - fx) * (1.0 - fy),
            fx * (1.0 - fy),
            (1.0 - fx) * fy,
            fx * fy,
        ];

        let mut valid = [false; 4];
        let mut ps = [Vec3::ZERO; 4];
        let mut ns = [Vec3::Y; 4];
        let mut valid_count = 0u32;
        for c in 0..4 {
            let idx = idxs[c];
            if self.world_valid[idx] {
                let p = Vec3::from_array(self.world_pos[idx]);
                let n = Vec3::from_array(self.world_nrm[idx]);
                if n.dot(ref_n) > 0.55 && (p - ref_p).length_squared() <= max_dist_sq {
                    valid[c] = true;
                    ps[c] = p;
                    ns[c] = n;
                    valid_count += 1;
                }
            }
        }

        if valid_count == 3 {
            // Synthesize missing 4th corner by affine parallelogram completion so interpolation
            // stays exactly linear right up to triangle & UV-island boundaries.
            let missing = (0..4).find(|&c| !valid[c]).unwrap();
            let (adj1, adj2, diag) = match missing {
                0 => (1, 2, 3),
                1 => (0, 3, 2),
                2 => (0, 3, 1),
                _ => (1, 2, 0),
            };
            ps[missing] = ps[adj1] + ps[adj2] - ps[diag];
            ns[missing] = (ns[adj1] + ns[adj2] - ns[diag]).normalize_or(ref_n);
            valid[missing] = true;
            valid_count = 4;
        }

        if valid_count == 4 {
            let wp =
                ps[0] * weights[0] + ps[1] * weights[1] + ps[2] * weights[2] + ps[3] * weights[3];
            let wn =
                (ns[0] * weights[0] + ns[1] * weights[1] + ns[2] * weights[2] + ns[3] * weights[3])
                    .normalize_or(ref_n);
            return Some((wp, wn));
        }

        let mut wp = Vec3::ZERO;
        let mut wn = Vec3::ZERO;
        let mut wsum = 0.0f32;
        for c in 0..4 {
            if valid[c] && weights[c] > 0.0 {
                wp += ps[c] * weights[c];
                wn += ns[c] * weights[c];
                wsum += weights[c];
            }
        }
        if wsum < 1e-4 {
            Some((ref_p, ref_n))
        } else {
            Some((wp / wsum, (wn / wsum).normalize_or(ref_n)))
        }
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

    // Rasterize triangles for every material mapped to this slot, prioritizing higher physical
    // texel density (`area_3d / area_uv`) and skipping tiny dummy break-cap / gizmo cubes whose
    // UVs span the entire [0,1]x[0,1] sheet (otherwise they overwrite the real airframe/armor).
    let w = width as usize;
    let h = height as usize;
    let mut world_pos = vec![[0.0f32; 3]; px];
    let mut world_nrm = vec![[0.0f32, 1.0, 0.0]; px];
    let mut geo_nrm = vec![[0.0f32, 1.0, 0.0]; px];
    let mut covered = vec![false; px];
    let mut best_density = vec![0.0f32; px];

    let edge2 = |a: Vec2, b: Vec2, p: Vec2| (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
    let size = Vec2::new(width as f32, height as f32);

    for &mat_idx in materials {
        for tri_idx in mesh.triangles_of(mat_idx) {
            let Some([i0, i1, i2]) = mesh.tri(tri_idx) else {
                continue;
            };
            let (Some(&p0), Some(&p1), Some(&p2)) = (
                mesh.positions.get(i0),
                mesh.positions.get(i1),
                mesh.positions.get(i2),
            ) else {
                continue;
            };
            let (Some(&uv0), Some(&uv1), Some(&uv2)) =
                (mesh.uvs.get(i0), mesh.uvs.get(i1), mesh.uvs.get(i2))
            else {
                continue;
            };
            if !uv0.is_finite() || !uv1.is_finite() || !uv2.is_finite() {
                continue;
            }

            let cross = (p1 - p0).cross(p2 - p0);
            let area_3d = 0.5 * cross.length();
            if area_3d < 1e-9 || !area_3d.is_finite() {
                continue;
            }
            let flat_n = (cross / (2.0 * area_3d)).normalize_or(Vec3::Y);

            let uv_double = (uv1.x - uv0.x) * (uv2.y - uv0.y) - (uv1.y - uv0.y) * (uv2.x - uv0.x);
            let area_uv = 0.5 * uv_double.abs();
            if area_uv < 1e-10 || !area_uv.is_finite() {
                continue;
            }
            let density = area_3d / area_uv;
            // Skip tiny dummy full-sheet gizmo/break-cap quads present in War Thunder DynModels
            if area_uv > 0.20 && density < 0.5 {
                continue;
            }

            let n0 = mesh.normals.get(i0).copied().unwrap_or(flat_n);
            let n1 = mesh.normals.get(i1).copied().unwrap_or(flat_n);
            let n2 = mesh.normals.get(i2).copied().unwrap_or(flat_n);

            let a = uv0 * size;
            let b = uv1 * size;
            let c = uv2 * size;
            let double_area_px = edge2(a, b, c);
            if double_area_px.abs() < 1e-10 {
                continue;
            }
            let sign = double_area_px.signum();
            let inv_area = 1.0 / double_area_px.abs();
            let tol = 1e-5 * double_area_px.abs();

            let x0 = a.x.min(b.x).min(c.x).floor().max(0.0) as usize;
            let x1 = (a.x.max(b.x).max(c.x).ceil().min(width as f32) as usize).min(w);
            let y0 = a.y.min(b.y).min(c.y).floor().max(0.0) as usize;
            let y1 = (a.y.max(b.y).max(c.y).ceil().min(height as f32) as usize).min(h);

            for y in y0..y1 {
                let py = y as f32 + 0.5;
                for x in x0..x1 {
                    let pt = Vec2::new(x as f32 + 0.5, py);
                    let w0 = edge2(b, c, pt) * sign;
                    let w1 = edge2(c, a, pt) * sign;
                    let w2 = edge2(a, b, pt) * sign;
                    if w0 < -tol || w1 < -tol || w2 < -tol {
                        continue;
                    }
                    let idx = y * w + x;
                    if !covered[idx] || density > best_density[idx] {
                        let b0 = w0 * inv_area;
                        let b1 = w1 * inv_area;
                        let b2 = w2 * inv_area;
                        let wp = p0 * b0 + p1 * b1 + p2 * b2;
                        let wn = (n0 * b0 + n1 * b1 + n2 * b2).normalize_or(flat_n);
                        world_pos[idx] = wp.to_array();
                        world_nrm[idx] = wn.to_array();
                        geo_nrm[idx] = flat_n.to_array();
                        covered[idx] = true;
                        best_density[idx] = density;
                    }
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

    // 2-pass UV-island gutter dilation/extrapolation into `world_valid`, `world_pos`, `world_nrm`
    // so island edges never stair-step under bilinear sampling or 4K decal projection.
    // Keep `covered` untouched for AO and curvature.
    let seam_threshold = (mesh_diag * 0.035).max(0.15);
    let mut world_valid = covered.clone();
    for _pass in 0..2 {
        let prev_valid = world_valid.clone();
        let prev_pos = world_pos.clone();
        let prev_nrm = world_nrm.clone();
        let updates: Vec<(usize, [f32; 3], [f32; 3])> = (0..px)
            .into_par_iter()
            .filter_map(|i| {
                if prev_valid[i] {
                    return None;
                }
                let x = i % w;
                let y = i / w;
                let mut sum_p = Vec3::ZERO;
                let mut sum_n = Vec3::ZERO;
                let mut count = 0.0f32;
                let mut use_diag = false;

                // Prefer 4-neighbors; fall back to diagonal neighbors only if no 4-neighbor is valid
                for (dx, dy) in [(-1i32, 0), (1, 0), (0, -1), (0, 1)] {
                    let nx = x as i32 + dx;
                    let ny = y as i32 + dy;
                    if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                        continue;
                    }
                    let j = (ny as usize) * w + (nx as usize);
                    if !prev_valid[j] {
                        continue;
                    }
                    let p_near = Vec3::from_array(prev_pos[j]);
                    let n_near = Vec3::from_array(prev_nrm[j]);
                    // Linearly extrapolate outward if the opposite texel behind `j` is also valid
                    let fx = nx + dx;
                    let fy = ny + dy;
                    let mut p_est = p_near;
                    if fx >= 0 && fy >= 0 && fx < w as i32 && fy < h as i32 {
                        let k = (fy as usize) * w + (fx as usize);
                        if prev_valid[k] {
                            let p_far = Vec3::from_array(prev_pos[k]);
                            let n_far = Vec3::from_array(prev_nrm[k]);
                            if n_far.dot(n_near) > 0.7
                                && (p_near - p_far).length() <= seam_threshold * 0.5
                            {
                                p_est = p_near + (p_near - p_far);
                            }
                        }
                    }
                    sum_p += p_est;
                    sum_n += n_near;
                    count += 1.0;
                }

                if count == 0.0 {
                    use_diag = true;
                    for (dx, dy) in [(-1i32, -1), (1, -1), (-1, 1), (1, 1)] {
                        let nx = x as i32 + dx;
                        let ny = y as i32 + dy;
                        if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                            continue;
                        }
                        let j = (ny as usize) * w + (nx as usize);
                        if !prev_valid[j] {
                            continue;
                        }
                        sum_p += Vec3::from_array(prev_pos[j]);
                        sum_n += Vec3::from_array(prev_nrm[j]);
                        count += 1.0;
                    }
                }

                if count > 0.0 {
                    let _ = use_diag;
                    let avg_p = (sum_p / count).to_array();
                    let avg_n = (sum_n / count).normalize_or(Vec3::Y).to_array();
                    Some((i, avg_p, avg_n))
                } else {
                    None
                }
            })
            .collect();

        if updates.is_empty() {
            break;
        }
        for (i, p, n) in updates {
            world_pos[i] = p;
            world_nrm[i] = n;
            world_valid[i] = true;
        }
    }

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
        world_valid,
        seam_threshold,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use texturecraft_geom::SubMesh;

    #[test]
    fn bake_skips_dummy_full_uv_cube_overwriting_real_surface() {
        // Real 4m x 4m wing triangle mapped to a small UV island [0.1..0.3] x [0.1..0.3]
        // followed by a tiny 0.02m dummy cap triangle spanning the entire [0..1] x [0..1] UV sheet.
        let mut mesh = Mesh {
            positions: vec![
                Vec3::new(0.0, 2.0, 0.0),
                Vec3::new(4.0, 2.0, 0.0),
                Vec3::new(0.0, 2.0, 4.0),
                // Dummy tiny triangle far away with upside-down normal
                Vec3::new(0.0, -5.0, 0.0),
                Vec3::new(0.02, -5.0, 0.0),
                Vec3::new(0.0, -5.0, 0.02),
            ],
            normals: vec![
                Vec3::Y,
                Vec3::Y,
                Vec3::Y,
                Vec3::NEG_Y,
                Vec3::NEG_Y,
                Vec3::NEG_Y,
            ],
            tangents: Vec::new(),
            uvs: vec![
                Vec2::new(0.1, 0.1),
                Vec2::new(0.3, 0.1),
                Vec2::new(0.1, 0.3),
                Vec2::new(0.0, 0.0),
                Vec2::new(1.0, 0.0),
                Vec2::new(0.0, 1.0),
            ],
            extra_uvs: Vec::new(),
            colors: Vec::new(),
            indices: vec![0, 1, 2, 3, 4, 5],
            submeshes: vec![SubMesh {
                name: "wing_and_dummy".into(),
                material: 0,
                start: 0,
                count: 6,
            }],
            materials: vec!["airframe".into()],
            diagonals: Vec::new(),
        };
        mesh.compute_tangents();
        let bvh = Bvh::new(&mesh);
        let maps = bake_slot_mesh_maps(&mesh, &bvh, &[0], 64, 64, 64, 4);

        let (wp, wn) = maps.sample_world(0.15, 0.15).expect("wing texel covered");
        assert!(
            (wp.y - 2.0).abs() < 0.05,
            "expected wing Y=2.0, got {}",
            wp.y
        );
        assert!(wn.y > 0.9, "expected wing normal +Y, got {wn:?}");
        assert!(
            maps.sample_world(0.8, 0.1).is_none(),
            "dummy full-sheet cube triangle should have been skipped"
        );
    }

    #[test]
    fn sample_world_bilinear_interpolates_subtexels_smoothly() {
        // Flat 4m x 4m quad spanning UV [0..1] x [0..1] mapped to (u*4, 2.0, v*4).
        let mut mesh = Mesh {
            positions: vec![
                Vec3::new(0.0, 2.0, 0.0),
                Vec3::new(4.0, 2.0, 0.0),
                Vec3::new(4.0, 2.0, 4.0),
                Vec3::new(0.0, 2.0, 4.0),
            ],
            normals: vec![Vec3::Y; 4],
            tangents: Vec::new(),
            uvs: vec![
                Vec2::new(0.0, 0.0),
                Vec2::new(1.0, 0.0),
                Vec2::new(1.0, 1.0),
                Vec2::new(0.0, 1.0),
            ],
            extra_uvs: Vec::new(),
            colors: Vec::new(),
            indices: vec![0, 1, 2, 0, 2, 3],
            submeshes: vec![SubMesh {
                name: "quad".into(),
                material: 0,
                start: 0,
                count: 6,
            }],
            materials: vec!["airframe".into()],
            diagonals: Vec::new(),
        };
        mesh.compute_tangents();
        let bvh = Bvh::new(&mesh);
        let maps = bake_slot_mesh_maps(&mesh, &bvh, &[0], 32, 32, 32, 4);

        let uv_a = Vec2::new(0.201, 0.201);
        let uv_b = Vec2::new(0.208, 0.208);
        let (pa, na) = maps.sample_world(uv_a.x, uv_a.y).expect("uv_a valid");
        let (pb, nb) = maps.sample_world(uv_b.x, uv_b.y).expect("uv_b valid");

        assert!(
            (pa - pb).length() > 0.01,
            "sub-texels inside same cell must differ via bilinear interpolation: pa={pa:?}, pb={pb:?}"
        );
        let exp_a = Vec3::new(uv_a.x * 4.0, 2.0, uv_a.y * 4.0);
        let exp_b = Vec3::new(uv_b.x * 4.0, 2.0, uv_b.y * 4.0);
        assert!(
            (pa - exp_a).length() < 0.01,
            "pa={pa:?} deviated from analytical plane {exp_a:?}"
        );
        assert!(
            (pb - exp_b).length() < 0.01,
            "pb={pb:?} deviated from analytical plane {exp_b:?}"
        );
        assert!(na.y > 0.99 && nb.y > 0.99);
    }
}
