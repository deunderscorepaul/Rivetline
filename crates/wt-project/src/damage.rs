//! Aircraft battle-damage skin texture (`_c_dmg` / `_n_dmg`) synthesis.
//!
//! Supports two modes:
//! - **Factory mask transfer:** When a skin folder includes factory `*_c_dmg` / `*_n_dmg`
//!   textures, cutouts, scorch darkening, bare-metal edges, and dent normals are extracted
//!   by diffing the factory damaged map against the factory intact base and transferred onto
//!   the user's custom composited skin.
//! - **Procedural synthesis:** When no factory `*_c_dmg` exists, deterministic multi-caliber
//!   bullet-hole and shrapnel clusters are generated with jagged transparent cutouts,
//!   torn bare-aluminum rims (high metallic, low roughness, radial bent normals), and
//!   matte carbon-scorch halos.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use wt_dds::RgbaTexture;

use crate::TextureSlot;

/// Parameters controlling aircraft battle-damage (`_c_dmg` / `_n_dmg`) generation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DamageSettings {
    /// Whether to auto-generate and export `*_c_dmg` / `*_n_dmg` textures for this slot.
    pub enabled: bool,
    /// Overall strength of holes, bare-metal tears, and dent normals (`0.0..=1.5`).
    pub intensity: f32,
    /// Strength of carbon-scorch halos around impacts (`0.0..=1.5`).
    pub scorch: f32,
    /// Density of procedural bullet-hole and shrapnel clusters (`0.0..=1.0`).
    pub hole_density: f32,
    /// Deterministic seed controlling procedural cluster placement and jaggedness.
    pub seed: u32,
}

impl Default for DamageSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            intensity: 0.75,
            scorch: 0.65,
            hole_density: 0.50,
            seed: 42,
        }
    }
}

impl DamageSettings {
    /// Deterministic hash used to invalidate cached damage previews.
    pub fn fingerprint(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.enabled.hash(&mut h);
        self.intensity.to_bits().hash(&mut h);
        self.scorch.to_bits().hash(&mut h);
        self.hole_density.to_bits().hash(&mut h);
        self.seed.hash(&mut h);
        h.finish()
    }
}

/// Generated GPU-ready damaged texture buffers for one [`TextureSlot`].
#[derive(Debug, Clone)]
pub struct DamageMaps {
    pub albedo_rgba: Vec<u8>,
    /// Packed GPU metallic-roughness RGBA8: R=0, G=roughness, B=metallic, A=255.
    pub mr_rgba: Vec<u8>,
    /// OpenGL tangent normal RGBA8 (`+Y` up).
    pub normal_gl_rgba: Vec<u8>,
    pub source_revision: u64,
    pub settings_hash: u64,
}

#[derive(Clone, Copy)]
struct ImpactHole {
    cx: f32,
    cy: f32,
    radius: f32,
    scorch_radius: f32,
    phase: f32,
    elong_x: f32,
    elong_y: f32,
    cos_a: f32,
    sin_a: f32,
}

struct Rng64(u64);

impl Rng64 {
    fn new(seed: u32) -> Self {
        let mut s = u64::from(seed).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        s ^= s >> 30;
        s = s.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        if s == 0 {
            s = 0xD1B5_4A32_D192_ED03;
        }
        Self(s)
    }

    fn next_u64(&mut self) -> u64 {
        let mut z = self.0;
        z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
        self.0 = z;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) * (1.0 / ((1u32 << 24) as f32))
    }
}

/// Bilinearly sample an RGBA8 texture at normalized `(u, v)` in `[0, 1]`.
fn sample_bilinear_rgba(tex: &RgbaTexture, u: f32, v: f32) -> [f32; 4] {
    let w = tex.width as f32;
    let h = tex.height as f32;
    let fx = (u.clamp(0.0, 1.0) * (w - 1.0)).clamp(0.0, w - 1.0);
    let fy = (v.clamp(0.0, 1.0) * (h - 1.0)).clamp(0.0, h - 1.0);
    let x0 = fx.floor() as u32;
    let y0 = fy.floor() as u32;
    let x1 = (x0 + 1).min(tex.width - 1);
    let y1 = (y0 + 1).min(tex.height - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let read = |x: u32, y: u32| -> [f32; 4] {
        let idx = ((y * tex.width + x) * 4) as usize;
        [
            tex.data[idx] as f32,
            tex.data[idx + 1] as f32,
            tex.data[idx + 2] as f32,
            tex.data[idx + 3] as f32,
        ]
    };
    let c00 = read(x0, y0);
    let c10 = read(x1, y0);
    let c01 = read(x0, y1);
    let c11 = read(x1, y1);
    let mut out = [0.0f32; 4];
    for i in 0..4 {
        let top = c00[i] + (c10[i] - c00[i]) * tx;
        let bot = c01[i] + (c11[i] - c01[i]) * tx;
        out[i] = top + (bot - top) * ty;
    }
    out
}

/// Generate damaged albedo, metallic-roughness, and normal buffers for `slot`.
///
/// Uses factory damage mask transfer whenever `slot.factory_damage_color` or
/// `slot.factory_damage_normal` is present; otherwise synthesizes deterministic
/// procedural bullet-hole and shrapnel clusters.
pub fn generate_damage_maps(slot: &TextureSlot, settings: DamageSettings) -> DamageMaps {
    let settings_hash = settings.fingerprint();
    let w = slot.width;
    let h = slot.height;
    let px_count = (w as usize) * (h as usize);

    let mut albedo_rgba = slot.composited_albedo_rgba.clone();
    let mut mr_rgba = slot.composited_mr_rgba.clone();
    let mut normal_gl_rgba = slot.composited_normal_gl_rgba.clone();

    if px_count == 0 {
        return DamageMaps {
            albedo_rgba,
            mr_rgba,
            normal_gl_rgba,
            source_revision: slot.revision,
            settings_hash,
        };
    }

    let intensity = settings.intensity.clamp(0.0, 1.5);
    let scorch = settings.scorch.clamp(0.0, 1.5);

    if slot.factory_damage_color.is_some() || slot.factory_damage_normal.is_some() {
        apply_factory_damage(
            slot,
            w,
            h,
            intensity,
            scorch,
            &mut albedo_rgba,
            &mut mr_rgba,
            &mut normal_gl_rgba,
        );
    } else if intensity > 0.001 && settings.hole_density > 0.001 {
        apply_procedural_damage(
            w,
            h,
            intensity,
            scorch,
            settings.hole_density.clamp(0.0, 1.0),
            settings.seed,
            &mut albedo_rgba,
            &mut mr_rgba,
            &mut normal_gl_rgba,
        );
    }

    DamageMaps {
        albedo_rgba,
        mr_rgba,
        normal_gl_rgba,
        source_revision: slot.revision,
        settings_hash,
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_factory_damage(
    slot: &TextureSlot,
    w: u32,
    h: u32,
    intensity: f32,
    scorch: f32,
    albedo_rgba: &mut [u8],
    mr_rgba: &mut [u8],
    normal_gl_rgba: &mut [u8],
) {
    let factory_c = slot.factory_damage_color.as_deref();
    let factory_n = slot.factory_damage_normal.as_deref();
    let base_c = &slot.base_albedo_rgba;
    let base_n = &slot.base_normal_gl_rgb;
    let base_r = &slot.base_roughness;
    let base_m = &slot.base_metallic;
    let row_bytes = (w as usize) * 4;
    let inv_w = if w > 1 { 1.0 / (w - 1) as f32 } else { 0.0 };
    let inv_h = if h > 1 { 1.0 / (h - 1) as f32 } else { 0.0 };

    albedo_rgba
        .par_chunks_mut(row_bytes)
        .zip(mr_rgba.par_chunks_mut(row_bytes))
        .zip(normal_gl_rgba.par_chunks_mut(row_bytes))
        .enumerate()
        .for_each(|(y, ((a_row, mr_row), n_row))| {
            let v = y as f32 * inv_h;
            for x in 0..w as usize {
                let u = x as f32 * inv_w;
                let off4 = x * 4;
                let px = y * w as usize + x;
                let px4 = px * 4;
                let px3 = px * 3;

                let mut dmg_mask = 0.0f32;

                if let Some(fc) = factory_c {
                    let s = sample_bilinear_rgba(fc, u, v);
                    let bc_r = base_c.get(px4).copied().unwrap_or(128) as f32;
                    let bc_g = base_c.get(px4 + 1).copied().unwrap_or(128) as f32;
                    let bc_b = base_c.get(px4 + 2).copied().unwrap_or(128) as f32;
                    let bc_a = base_c.get(px4 + 3).copied().unwrap_or(255) as f32;

                    // 1. Transparent bullet-hole cutout transfer
                    if s[3] < 245.0 {
                        let hole_alpha = (s[3] / 255.0).clamp(0.0, 1.0);
                        let src_a = (a_row[off4 + 3] as f32) / 255.0;
                        let target_a = if bc_a < 245.0 {
                            hole_alpha
                        } else {
                            let cutout = (1.0 - hole_alpha) * intensity.clamp(0.0, 1.0);
                            (src_a * (1.0 - cutout)).clamp(0.0, 1.0)
                        };
                        a_row[off4 + 3] = (target_a * 255.0).round() as u8;
                        dmg_mask = dmg_mask.max((1.0 - hole_alpha) * intensity.clamp(0.0, 1.0));
                    }

                    // 2. Color delta (scorch darkening vs bare-metal bright tear)
                    let base_luma = (0.299 * bc_r + 0.587 * bc_g + 0.114 * bc_b) / 255.0;
                    let dmg_luma = (0.299 * s[0] + 0.587 * s[1] + 0.114 * s[2]) / 255.0;
                    let color_diff =
                        ((s[0] - bc_r).abs() + (s[1] - bc_g).abs() + (s[2] - bc_b).abs())
                            / (3.0 * 255.0);

                    if color_diff > 0.04 {
                        let w_diff = ((color_diff - 0.04) * 3.0).clamp(0.0, 1.0);
                        dmg_mask = dmg_mask.max(w_diff);

                        let delta_l = dmg_luma - base_luma;
                        if delta_l < -0.02 {
                            // Scorch / soot darkening applied multiplicatively on custom paint
                            let dark_amt = ((-delta_l) * 2.2 * scorch * intensity).clamp(0.0, 0.92);
                            let mult = 1.0 - dark_amt;
                            a_row[off4] =
                                (a_row[off4] as f32 * mult).round().clamp(0.0, 255.0) as u8;
                            a_row[off4 + 1] =
                                (a_row[off4 + 1] as f32 * mult).round().clamp(0.0, 255.0) as u8;
                            a_row[off4 + 2] =
                                (a_row[off4 + 2] as f32 * mult).round().clamp(0.0, 255.0) as u8;
                            // Scorched paint is matte and non-metallic
                            let r = mr_row[off4 + 1] as f32;
                            let m = mr_row[off4 + 2] as f32;
                            mr_row[off4 + 1] =
                                (r + (235.0 - r) * dark_amt).round().clamp(0.0, 255.0) as u8;
                            mr_row[off4 + 2] =
                                (m * (1.0 - dark_amt * 0.85)).round().clamp(0.0, 255.0) as u8;
                        } else if delta_l > 0.06 {
                            // Exposed bare aluminum / chipped paint
                            let tear = (w_diff * intensity).clamp(0.0, 1.0);
                            let metal_rgb = [188.0f32, 192.0, 196.0];
                            for c in 0..3 {
                                let cur = a_row[off4 + c] as f32;
                                a_row[off4 + c] = (cur + (metal_rgb[c] - cur) * tear)
                                    .round()
                                    .clamp(0.0, 255.0)
                                    as u8;
                            }
                            let r = mr_row[off4 + 1] as f32;
                            let m = mr_row[off4 + 2] as f32;
                            mr_row[off4 + 1] =
                                (r + (90.0 - r) * tear).round().clamp(0.0, 255.0) as u8;
                            mr_row[off4 + 2] =
                                (m + (225.0 - m) * tear).round().clamp(0.0, 255.0) as u8;
                        }
                    }
                }

                // 3. Factory packed normal dent & roughness/metallic delta transfer
                if let Some(fn_) = factory_n {
                    let s = sample_bilinear_rgba(fn_, u, v);
                    // Dagor packed _n: R=smoothness, G=DX normal Y, B=metallic, A=normal X
                    let d_rough = (255.0 - s[0]).clamp(0.0, 255.0);
                    let d_metal = s[2].clamp(0.0, 255.0);
                    let d_nx = (s[3] / 255.0) * 2.0 - 1.0;
                    // Convert DX normal Y to OpenGL +Y up
                    let d_ny = -((s[1] / 255.0) * 2.0 - 1.0);
                    let d_nz = (1.0 - (d_nx * d_nx + d_ny * d_ny)).max(0.0).sqrt();

                    let b_nx = (base_n.get(px3).copied().unwrap_or(128) as f32 / 255.0) * 2.0 - 1.0;
                    let b_ny =
                        (base_n.get(px3 + 1).copied().unwrap_or(128) as f32 / 255.0) * 2.0 - 1.0;
                    let b_nz =
                        (base_n.get(px3 + 2).copied().unwrap_or(255) as f32 / 255.0) * 2.0 - 1.0;

                    let n_diff = (d_nx - b_nx).abs() + (d_ny - b_ny).abs();
                    if n_diff > 0.04 || dmg_mask > 0.05 {
                        let w_n = ((n_diff * 2.5).max(dmg_mask) * intensity).clamp(0.0, 1.0);
                        let c_nx = (n_row[off4] as f32 / 255.0) * 2.0 - 1.0;
                        let c_ny = (n_row[off4 + 1] as f32 / 255.0) * 2.0 - 1.0;
                        let c_nz = (n_row[off4 + 2] as f32 / 255.0) * 2.0 - 1.0;

                        let out_x = c_nx + (d_nx - b_nx) * w_n;
                        let out_y = c_ny + (d_ny - b_ny) * w_n;
                        let out_z = (c_nz + (d_nz - b_nz) * w_n).max(0.1);
                        let len = (out_x * out_x + out_y * out_y + out_z * out_z)
                            .sqrt()
                            .max(1e-4);
                        n_row[off4] = ((out_x / len * 0.5 + 0.5) * 255.0)
                            .round()
                            .clamp(0.0, 255.0) as u8;
                        n_row[off4 + 1] = ((out_y / len * 0.5 + 0.5) * 255.0)
                            .round()
                            .clamp(0.0, 255.0) as u8;
                        n_row[off4 + 2] = ((out_z / len * 0.5 + 0.5) * 255.0)
                            .round()
                            .clamp(0.0, 255.0) as u8;

                        let b_r = base_r.get(px).copied().unwrap_or(190) as f32;
                        let b_m = base_m.get(px).copied().unwrap_or(0) as f32;
                        let mr_r = mr_row[off4 + 1] as f32 + (d_rough - b_r) * w_n;
                        let mr_m = mr_row[off4 + 2] as f32 + (d_metal - b_m) * w_n;
                        mr_row[off4 + 1] = mr_r.round().clamp(0.0, 255.0) as u8;
                        mr_row[off4 + 2] = mr_m.round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        });
}

#[allow(clippy::too_many_arguments)]
fn apply_procedural_damage(
    w: u32,
    h: u32,
    intensity: f32,
    scorch: f32,
    density: f32,
    seed: u32,
    albedo_rgba: &mut [u8],
    mr_rgba: &mut [u8],
    normal_gl_rgba: &mut [u8],
) {
    let mut rng = Rng64::new(seed);
    let min_dim = (w.min(h) as f32).max(32.0);
    let cluster_count = (4.0 + density * 14.0).round() as usize;
    let mut holes: Vec<ImpactHole> = Vec::with_capacity(cluster_count * 7);

    let wf = w as f32;
    let hf = h as f32;

    for _ in 0..cluster_count {
        // Keep cluster centers slightly away from hard texture edges
        let cl_x = (0.06 + rng.next_f32() * 0.88) * wf;
        let cl_y = (0.06 + rng.next_f32() * 0.88) * hf;
        let spread = min_dim * (0.045 + rng.next_f32() * 0.065);
        let hits = 3 + (rng.next_u64() % 6) as usize;

        for hit_i in 0..hits {
            let ang = rng.next_f32() * std::f32::consts::TAU;
            let dist = rng.next_f32().sqrt() * spread;
            let cx = cl_x + ang.cos() * dist;
            let cy = cl_y + ang.sin() * dist;
            if cx < 0.0 || cy < 0.0 || cx >= wf || cy >= hf {
                continue;
            }
            // Mix larger cannon rips with smaller MG / shrapnel perforations
            let is_large = hit_i == 0 && rng.next_f32() > 0.35;
            let base_r = if is_large {
                min_dim * (0.011 + rng.next_f32() * 0.013)
            } else {
                min_dim * (0.0045 + rng.next_f32() * 0.0065)
            };
            let radius = (base_r * (0.7 + 0.45 * intensity)).max(1.5);
            let scorch_radius = radius * (2.6 + scorch * 1.4);
            let elong = 1.0 + rng.next_f32() * 0.45;
            let rot = rng.next_f32() * std::f32::consts::TAU;

            holes.push(ImpactHole {
                cx,
                cy,
                radius,
                scorch_radius,
                phase: rng.next_f32() * std::f32::consts::TAU,
                elong_x: elong,
                elong_y: 1.0 / elong.sqrt(),
                cos_a: rot.cos(),
                sin_a: rot.sin(),
            });
        }
    }

    if holes.is_empty() {
        return;
    }

    // Spatial grid so per-pixel lookup is O(1) even at 4096×4096
    const GRID: usize = 32;
    let mut bins: Vec<Vec<usize>> = vec![Vec::new(); GRID * GRID];
    for (idx, hole) in holes.iter().enumerate() {
        let pad = hole.scorch_radius * 1.45;
        let gx0 = (((hole.cx - pad) / wf) * GRID as f32).floor().max(0.0) as usize;
        let gy0 = (((hole.cy - pad) / hf) * GRID as f32).floor().max(0.0) as usize;
        let gx1 = (((hole.cx + pad) / wf) * GRID as f32)
            .floor()
            .min((GRID - 1) as f32) as usize;
        let gy1 = (((hole.cy + pad) / hf) * GRID as f32)
            .floor()
            .min((GRID - 1) as f32) as usize;
        for gy in gy0..=gy1 {
            for gx in gx0..=gx1 {
                bins[gy * GRID + gx].push(idx);
            }
        }
    }

    let row_bytes = (w as usize) * 4;
    let alpha_cut = intensity.clamp(0.0, 1.0);

    albedo_rgba
        .par_chunks_mut(row_bytes)
        .zip(mr_rgba.par_chunks_mut(row_bytes))
        .zip(normal_gl_rgba.par_chunks_mut(row_bytes))
        .enumerate()
        .for_each(|(y, ((a_row, mr_row), n_row))| {
            let py = y as f32 + 0.5;
            let gy = ((py / hf) * GRID as f32)
                .floor()
                .clamp(0.0, (GRID - 1) as f32) as usize;
            let row_bin_off = gy * GRID;

            for x in 0..w as usize {
                let px = x as f32 + 0.5;
                let gx = ((px / wf) * GRID as f32)
                    .floor()
                    .clamp(0.0, (GRID - 1) as f32) as usize;
                let bucket = &bins[row_bin_off + gx];
                if bucket.is_empty() {
                    continue;
                }

                let mut best_hole_cut = 0.0f32;
                let mut best_rim = 0.0f32;
                let mut best_scorch = 0.0f32;
                let mut bend_x = 0.0f32;
                let mut bend_y = 0.0f32;

                for &h_idx in bucket {
                    let hole = &holes[h_idx];
                    let dx = px - hole.cx;
                    let dy = py - hole.cy;
                    let max_r = hole.scorch_radius * 1.35;
                    if dx.abs() > max_r || dy.abs() > max_r {
                        continue;
                    }
                    // Local rotated elliptical space
                    let rx = (dx * hole.cos_a + dy * hole.sin_a) / hole.elong_x;
                    let ry = (-dx * hole.sin_a + dy * hole.cos_a) / hole.elong_y;
                    let dist = (rx * rx + ry * ry).sqrt();
                    if dist > max_r {
                        continue;
                    }

                    let ang = ry.atan2(rx);
                    // Multi-harmonic angular jag for realistic torn aluminum petals
                    let jag = 1.0
                        + 0.16 * (ang * 5.0 + hole.phase).sin()
                        + 0.10 * (ang * 9.0 - hole.phase * 1.7).cos()
                        + 0.06 * (ang * 13.0 + hole.phase * 0.6).sin();
                    let r_hole = hole.radius * jag;
                    let r_rim = r_hole + (hole.radius * 0.52).max(1.2);
                    let r_scorch =
                        hole.scorch_radius * (0.9 + 0.12 * (ang * 3.0 + hole.phase).cos());

                    if dist < r_scorch {
                        let t = 1.0 - (dist / r_scorch).clamp(0.0, 1.0);
                        let s_amt = (t * t * 0.88 * scorch).clamp(0.0, 0.92);
                        best_scorch = best_scorch.max(s_amt);
                    }
                    if dist < r_rim {
                        let rim_t = if dist <= r_hole {
                            1.0
                        } else {
                            1.0 - ((dist - r_hole) / (r_rim - r_hole)).clamp(0.0, 1.0)
                        };
                        best_rim = best_rim.max(rim_t);

                        // Bent-metal inward normal perturbation around torn lip
                        if dist > 0.001 {
                            let nx = dx / dist;
                            let ny = dy / dist;
                            let slope = (rim_t * (1.0 - rim_t * 0.45) * 1.6) * intensity.min(1.2);
                            bend_x -= nx * slope;
                            bend_y += ny * slope; // OpenGL +Y up
                        }
                    }
                    if dist < r_hole {
                        let edge =
                            ((r_hole - dist) / (hole.radius * 0.22).max(0.8)).clamp(0.0, 1.0);
                        best_hole_cut = best_hole_cut.max(edge * alpha_cut);
                    }
                }

                if best_scorch <= 0.001 && best_rim <= 0.001 && best_hole_cut <= 0.001 {
                    continue;
                }

                let off4 = x * 4;

                // 1. Carbon scorch halo (matte, dark soot)
                if best_scorch > 0.001 {
                    let mult = 1.0 - best_scorch;
                    a_row[off4] = (a_row[off4] as f32 * mult).round().clamp(0.0, 255.0) as u8;
                    a_row[off4 + 1] =
                        (a_row[off4 + 1] as f32 * mult).round().clamp(0.0, 255.0) as u8;
                    a_row[off4 + 2] =
                        (a_row[off4 + 2] as f32 * mult).round().clamp(0.0, 255.0) as u8;

                    let r = mr_row[off4 + 1] as f32;
                    let m = mr_row[off4 + 2] as f32;
                    mr_row[off4 + 1] =
                        (r + (235.0 - r) * best_scorch).round().clamp(0.0, 255.0) as u8;
                    mr_row[off4 + 2] =
                        (m * (1.0 - best_scorch * 0.85)).round().clamp(0.0, 255.0) as u8;
                }

                // 2. Torn bare-aluminum rim (shiny metallic edge)
                if best_rim > 0.001 && best_hole_cut < 0.99 {
                    let rim_w = (best_rim * 0.9 * intensity.clamp(0.0, 1.0)).clamp(0.0, 1.0);
                    let metal_rgb = [194.0f32, 198.0, 204.0];
                    for c in 0..3 {
                        let cur = a_row[off4 + c] as f32;
                        a_row[off4 + c] = (cur + (metal_rgb[c] - cur) * rim_w)
                            .round()
                            .clamp(0.0, 255.0) as u8;
                    }
                    let r = mr_row[off4 + 1] as f32;
                    let m = mr_row[off4 + 2] as f32;
                    mr_row[off4 + 1] = (r + (82.0 - r) * rim_w).round().clamp(0.0, 255.0) as u8;
                    mr_row[off4 + 2] = (m + (230.0 - m) * rim_w).round().clamp(0.0, 255.0) as u8;
                }

                // 3. Dark hole interior + transparent alpha cutout
                if best_hole_cut > 0.001 {
                    let dark_mult = 1.0 - best_hole_cut * 0.92;
                    a_row[off4] = (a_row[off4] as f32 * dark_mult).round().clamp(0.0, 255.0) as u8;
                    a_row[off4 + 1] = (a_row[off4 + 1] as f32 * dark_mult)
                        .round()
                        .clamp(0.0, 255.0) as u8;
                    a_row[off4 + 2] = (a_row[off4 + 2] as f32 * dark_mult)
                        .round()
                        .clamp(0.0, 255.0) as u8;
                    let cur_a = a_row[off4 + 3] as f32;
                    a_row[off4 + 3] =
                        (cur_a * (1.0 - best_hole_cut)).round().clamp(0.0, 255.0) as u8;
                }

                // 4. Radial bent-metal normal perturbation
                if bend_x.abs() > 0.001 || bend_y.abs() > 0.001 {
                    let cx = (n_row[off4] as f32 / 255.0) * 2.0 - 1.0;
                    let cy = (n_row[off4 + 1] as f32 / 255.0) * 2.0 - 1.0;
                    let cz = ((n_row[off4 + 2] as f32 / 255.0) * 2.0 - 1.0).max(0.1);
                    let ox = cx + bend_x;
                    let oy = cy + bend_y;
                    let oz = cz;
                    let len = (ox * ox + oy * oy + oz * oz).sqrt().max(1e-4);
                    n_row[off4] = ((ox / len * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
                    n_row[off4 + 1] =
                        ((oy / len * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
                    n_row[off4 + 2] =
                        ((oz / len * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use wt_blk::{TextureRole, VehiclePart};

    #[test]
    fn procedural_damage_creates_transparent_holes_scorch_and_bent_normals() {
        let base_c =
            RgbaTexture::new(256, 256, vec![210, 215, 220, 255].repeat(256 * 256)).expect("base");
        let slot = TextureSlot::from_base_textures(
            "airframe".into(),
            "Airframe".into(),
            VehiclePart::Airframe,
            TextureRole::AlbedoColor,
            Some(&base_c),
            None,
            Some("plane_c.dds".into()),
            Some("plane_n.dds".into()),
        );
        let settings = DamageSettings {
            enabled: true,
            intensity: 0.9,
            scorch: 0.8,
            hole_density: 0.85,
            seed: 123,
        };
        let dmg = generate_damage_maps(&slot, settings);
        assert_eq!(dmg.albedo_rgba.len(), 256 * 256 * 4);
        assert_eq!(dmg.mr_rgba.len(), 256 * 256 * 4);
        assert_eq!(dmg.normal_gl_rgba.len(), 256 * 256 * 4);

        let transparent_holes = dmg
            .albedo_rgba
            .chunks_exact(4)
            .filter(|p| p[3] < 32)
            .count();
        let scorched_px = dmg
            .albedo_rgba
            .chunks_exact(4)
            .filter(|p| p[3] >= 200 && p[0] < 150)
            .count();
        let metallic_rim_px = dmg.mr_rgba.chunks_exact(4).filter(|p| p[2] > 180).count();
        let bent_normal_px = dmg
            .normal_gl_rgba
            .chunks_exact(4)
            .filter(|p| (p[0] as i32 - 128).abs() > 15 || (p[1] as i32 - 128).abs() > 15)
            .count();
        let untouched_px = dmg
            .albedo_rgba
            .chunks_exact(4)
            .filter(|p| p == &[210, 215, 220, 255])
            .count();

        assert!(transparent_holes > 20, "expected bullet-hole cutouts");
        assert!(scorched_px > 50, "expected scorched halo pixels");
        assert!(metallic_rim_px > 20, "expected bare-aluminum rim pixels");
        assert!(bent_normal_px > 20, "expected bent normal pixels");
        assert!(
            untouched_px > 256 * 256 / 2,
            "undamaged regions should remain intact"
        );
    }

    #[test]
    fn factory_damage_mask_transfers_holes_onto_custom_paint() {
        let w = 64u32;
        let h = 64u32;
        // Factory base: solid gray, opaque
        let base_c = RgbaTexture::new(w, h, vec![120, 120, 120, 255].repeat((w * h) as usize))
            .expect("base_c");
        // Factory damaged: transparent hole in center, scorch ring around it
        let mut fc_data = base_c.data.clone();
        for y in 0..h {
            for x in 0..w {
                let dx = x as f32 - 32.0;
                let dy = y as f32 - 32.0;
                let d = (dx * dx + dy * dy).sqrt();
                let idx = ((y * w + x) * 4) as usize;
                if d < 5.0 {
                    fc_data[idx + 3] = 0;
                } else if d < 10.0 {
                    fc_data[idx] = 30;
                    fc_data[idx + 1] = 30;
                    fc_data[idx + 2] = 30;
                }
            }
        }
        let factory_c = RgbaTexture::new(w, h, fc_data).expect("factory_c");

        let mut slot = TextureSlot::from_base_textures(
            "airframe".into(),
            "Airframe".into(),
            VehiclePart::Airframe,
            TextureRole::AlbedoColor,
            Some(&base_c),
            None,
            Some("plane_c.dds".into()),
            Some("plane_n.dds".into()),
        );
        // Simulate custom bright blue paint in composited_albedo_rgba
        for p in slot.composited_albedo_rgba.chunks_exact_mut(4) {
            p.copy_from_slice(&[40, 120, 240, 255]);
        }
        slot.factory_damage_color = Some(std::sync::Arc::new(factory_c));

        let dmg = generate_damage_maps(
            &slot,
            DamageSettings {
                enabled: true,
                intensity: 1.0,
                scorch: 1.0,
                hole_density: 0.0,
                seed: 1,
            },
        );

        let center = ((32 * w + 32) * 4) as usize;
        assert_eq!(dmg.albedo_rgba[center + 3], 0, "hole must transfer alpha=0");

        let ring = ((32 * w + 40) * 4) as usize;
        assert!(
            dmg.albedo_rgba[ring + 2] < 160 && dmg.albedo_rgba[ring + 2] > dmg.albedo_rgba[ring],
            "scorch ring must darken custom blue paint while preserving hue: {:?}",
            &dmg.albedo_rgba[ring..ring + 4]
        );

        let corner = 0usize;
        assert_eq!(
            &dmg.albedo_rgba[corner..corner + 4],
            &[40, 120, 240, 255],
            "undamaged corner must preserve custom blue paint verbatim"
        );
    }
}
