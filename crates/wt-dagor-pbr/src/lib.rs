//! Bidirectional transcoder between War Thunder's Dagor Engine packed textures (`_c`, `_n`)
//! and standard OpenGL PBR channels (`BaseColor`, `Roughness`, `Metallic`, `Normal`, `CamoPassthrough`).
//!
//! Verified against real WT Live sample skins (`jas39c_n.dds`, `leopard_2a5_body_c.dds`) and
//! `patodois/wt-unpack`'s `split_packed_normal`:
//!
//! - Dagor `_n` RGBA layout:
//!   - `R`: Smoothness (`0` = rough/matte, `255` = smooth/glossy) -> `Roughness = 255 - R`
//!   - `G`: DirectX-convention Tangent Normal Y -> OpenGL `y = -(G / 127.5 - 1.0)`
//!   - `B`: Metallic (`0` = painted dielectric, `255` = bare metal)
//!   - `A`: Tangent Normal X -> `x = A / 127.5 - 1.0`
//!   - `Z` is reconstructed as `sqrt(max(0, 1 - x^2 - y^2))`.
//!
//! - Dagor Tank `_c` RGBA layout:
//!   - `RGB`: Custom painted diffuse/albedo color (sRGB)
//!   - `A`: Camo Passthrough Mask (`0` = blocks tileable camo so custom RGB shows,
//!     `255` = lets in-game/tileable camo bleed through, grayscale = blend)

use glam::Vec3;
use rayon::prelude::*;
use thiserror::Error;
use wt_dds::RgbaTexture;

#[derive(Debug, Error)]
pub enum PbrError {
    #[error("Dimension mismatch: expected {expected} elements for {width}x{height}, got {actual}")]
    DimensionMismatch {
        width: u32,
        height: u32,
        expected: usize,
        actual: usize,
    },
    #[error("DDS buffer error: {0}")]
    Dds(#[from] wt_dds::DdsError),
}

pub type Result<T> = std::result::Result<T, PbrError>;

/// Unpacked standard PBR maps extracted from a Dagor `_n` texture.
#[derive(Debug, Clone)]
pub struct UnpackedNormalMaterial {
    pub width: u32,
    pub height: u32,
    /// Single-channel roughness (`0` = mirror smooth, `255` = fully matte).
    pub roughness: Vec<u8>,
    /// Single-channel metallic (`0` = painted dielectric, `255` = bare metal).
    pub metallic: Vec<u8>,
    /// OpenGL-convention (`+Y` up) tangent-space normal map, tightly packed RGB8 (`width * height * 3`).
    pub normal_gl_rgb: Vec<u8>,
}

impl UnpackedNormalMaterial {
    /// Convert single-channel roughness into an RGBA8 grayscale texture (for PNG export / preview).
    pub fn roughness_rgba(&self) -> RgbaTexture {
        gray_to_rgba(self.width, self.height, &self.roughness)
    }

    /// Convert single-channel metallic into an RGBA8 grayscale texture (for PNG export / preview).
    pub fn metallic_rgba(&self) -> RgbaTexture {
        gray_to_rgba(self.width, self.height, &self.metallic)
    }

    /// Convert OpenGL RGB8 normal map into RGBA8 (alpha = 255).
    pub fn normal_gl_rgba(&self) -> RgbaTexture {
        rgb_to_rgba(self.width, self.height, &self.normal_gl_rgb)
    }
}

/// Unpacked Dagor tank `_c` color + camo passthrough mask.
#[derive(Debug, Clone)]
pub struct UnpackedTankColor {
    pub width: u32,
    pub height: u32,
    /// Tightly packed sRGB albedo (`width * height * 3`).
    pub albedo_rgb: Vec<u8>,
    /// Camo passthrough mask (`0` = custom paint blocks camo, `255` = tileable camo shows through).
    pub camo_passthrough: Vec<u8>,
}

impl UnpackedTankColor {
    pub fn albedo_rgba(&self) -> RgbaTexture {
        rgb_to_rgba(self.width, self.height, &self.albedo_rgb)
    }

    pub fn camo_mask_rgba(&self) -> RgbaTexture {
        gray_to_rgba(self.width, self.height, &self.camo_passthrough)
    }
}

/// Unpack a Dagor `_n` RGBA8 texture into standard PBR `roughness`, `metallic`, and OpenGL tangent `normal_gl_rgb`.
pub fn unpack_dagor_normal(packed: &RgbaTexture) -> UnpackedNormalMaterial {
    let pixel_count = (packed.width as usize) * (packed.height as usize);
    let mut roughness = vec![0u8; pixel_count];
    let mut metallic = vec![0u8; pixel_count];
    let mut normal_gl_rgb = vec![0u8; pixel_count * 3];

    roughness
        .par_iter_mut()
        .zip(metallic.par_iter_mut())
        .zip(normal_gl_rgb.par_chunks_exact_mut(3))
        .zip(packed.data.par_chunks_exact(4))
        .for_each(|(((r_out, m_out), n_out), src)| {
            *r_out = 255u8.saturating_sub(src[0]);
            *m_out = src[2];
            let x = f32::from(src[3]) / 127.5 - 1.0;
            // DirectX-style green -> flip for OpenGL (+Y up)
            let y = -(f32::from(src[1]) / 127.5 - 1.0);
            let z = (1.0 - x * x - y * y).max(0.0).sqrt();
            n_out[0] = ((x * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
            n_out[1] = ((y * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
            n_out[2] = ((z * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
        });

    UnpackedNormalMaterial {
        width: packed.width,
        height: packed.height,
        roughness,
        metallic,
        normal_gl_rgb,
    }
}

/// Pack standard PBR `roughness`, `metallic`, and OpenGL tangent `normal_gl_rgb` back into a Dagor `_n` RGBA8 texture.
pub fn pack_dagor_normal(
    width: u32,
    height: u32,
    roughness: &[u8],
    metallic: &[u8],
    normal_gl_rgb: &[u8],
) -> Result<RgbaTexture> {
    let pixel_count = (width as usize) * (height as usize);
    if roughness.len() != pixel_count {
        return Err(PbrError::DimensionMismatch {
            width,
            height,
            expected: pixel_count,
            actual: roughness.len(),
        });
    }
    if metallic.len() != pixel_count {
        return Err(PbrError::DimensionMismatch {
            width,
            height,
            expected: pixel_count,
            actual: metallic.len(),
        });
    }
    if normal_gl_rgb.len() != pixel_count * 3 {
        return Err(PbrError::DimensionMismatch {
            width,
            height,
            expected: pixel_count * 3,
            actual: normal_gl_rgb.len(),
        });
    }

    let mut data = vec![0u8; pixel_count * 4];
    data.par_chunks_exact_mut(4)
        .enumerate()
        .for_each(|(i, dst)| {
            let n = &normal_gl_rgb[i * 3..i * 3 + 3];
            // R = smoothness (255 - roughness)
            dst[0] = 255u8.saturating_sub(roughness[i]);
            // G = DirectX normal Y (flip OpenGL normal Y)
            dst[1] = 255u8.saturating_sub(n[1]);
            // B = metallic
            dst[2] = metallic[i];
            // A = normal X
            dst[3] = n[0];
        });

    Ok(RgbaTexture::new(width, height, data)?)
}

/// Split a Dagor tank `_c` RGBA8 texture into sRGB `albedo_rgb` and `camo_passthrough` alpha mask.
pub fn unpack_tank_color(color: &RgbaTexture) -> UnpackedTankColor {
    let pixel_count = (color.width as usize) * (color.height as usize);
    let mut albedo_rgb = vec![0u8; pixel_count * 3];
    let mut camo_passthrough = vec![0u8; pixel_count];

    albedo_rgb
        .par_chunks_exact_mut(3)
        .zip(camo_passthrough.par_iter_mut())
        .zip(color.data.par_chunks_exact(4))
        .for_each(|((rgb, mask), src)| {
            rgb[0] = src[0];
            rgb[1] = src[1];
            rgb[2] = src[2];
            *mask = src[3];
        });

    UnpackedTankColor {
        width: color.width,
        height: color.height,
        albedo_rgb,
        camo_passthrough,
    }
}

/// Combine sRGB `albedo_rgb` and `camo_passthrough` mask into a Dagor tank `_c` RGBA8 texture.
pub fn pack_tank_color(
    width: u32,
    height: u32,
    albedo_rgb: &[u8],
    camo_passthrough: &[u8],
) -> Result<RgbaTexture> {
    let pixel_count = (width as usize) * (height as usize);
    if albedo_rgb.len() != pixel_count * 3 {
        return Err(PbrError::DimensionMismatch {
            width,
            height,
            expected: pixel_count * 3,
            actual: albedo_rgb.len(),
        });
    }
    if camo_passthrough.len() != pixel_count {
        return Err(PbrError::DimensionMismatch {
            width,
            height,
            expected: pixel_count,
            actual: camo_passthrough.len(),
        });
    }

    let mut data = vec![0u8; pixel_count * 4];
    data.par_chunks_exact_mut(4)
        .enumerate()
        .for_each(|(i, dst)| {
            let rgb = &albedo_rgb[i * 3..i * 3 + 3];
            dst[0] = rgb[0];
            dst[1] = rgb[1];
            dst[2] = rgb[2];
            dst[3] = camo_passthrough[i];
        });

    Ok(RgbaTexture::new(width, height, data)?)
}

/// Reoriented Normal Mapping (RNM) blend of two OpenGL-convention tangent normal maps (`+Y` up).
///
/// Used to preserve stock factory panel lines, rivets, and weld seams from the vehicle's base `_n`
/// map while layering painted normal details or raised decals on top.
pub fn blend_rnm_normals(
    base_gl_rgb: &[u8],
    detail_gl_rgb: &[u8],
    detail_strength: f32,
) -> Vec<u8> {
    assert_eq!(base_gl_rgb.len(), detail_gl_rgb.len());
    let strength = detail_strength.clamp(0.0, 2.0);
    let mut out = vec![0u8; base_gl_rgb.len()];

    out.par_chunks_exact_mut(3)
        .zip(base_gl_rgb.par_chunks_exact(3))
        .zip(detail_gl_rgb.par_chunks_exact(3))
        .for_each(|((dst, b), d)| {
            let t = Vec3::new(
                f32::from(b[0]) / 127.5 - 1.0,
                f32::from(b[1]) / 127.5 - 1.0,
                (f32::from(b[2]) / 127.5 - 1.0).max(0.001),
            )
            .normalize_or(Vec3::Z)
                + Vec3::new(0.0, 0.0, 1.0);

            let dx = (f32::from(d[0]) / 127.5 - 1.0) * strength;
            let dy = (f32::from(d[1]) / 127.5 - 1.0) * strength;
            let dz = (1.0 - dx * dx - dy * dy).max(0.001).sqrt();
            let u = Vec3::new(-dx, -dy, dz);

            let r = (t * t.dot(u) - u * t.z).normalize_or(Vec3::Z);
            dst[0] = ((r.x * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
            dst[1] = ((r.y * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
            dst[2] = ((r.z * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
        });

    out
}

fn gray_to_rgba(width: u32, height: u32, gray: &[u8]) -> RgbaTexture {
    let mut data = Vec::with_capacity(gray.len() * 4);
    for &g in gray {
        data.extend_from_slice(&[g, g, g, 255]);
    }
    RgbaTexture {
        width,
        height,
        data,
    }
}

fn rgb_to_rgba(width: u32, height: u32, rgb: &[u8]) -> RgbaTexture {
    let mut data = Vec::with_capacity((rgb.len() / 3) * 4);
    for px in rgb.chunks_exact(3) {
        data.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    RgbaTexture {
        width,
        height,
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dagor_normal_roundtrip_preserves_channels_within_1lsb() {
        // Test painted matte, glossy chrome, and tilted bevel normal
        let pixels = vec![
            // R=smoothness, G=DX normal Y, B=metallic, A=normal X
            0u8, 128, 8, 128, // matte painted flat
            220, 128, 255, 128, // glossy bare metal flat
            100, 180, 40, 90, // beveled surface
            64, 70, 190, 200, // opposite bevel
        ];
        let packed = RgbaTexture::new(2, 2, pixels.clone()).expect("valid");
        let unpacked = unpack_dagor_normal(&packed);
        assert_eq!(unpacked.roughness[0], 255);
        assert_eq!(unpacked.metallic[0], 8);
        assert_eq!(unpacked.roughness[1], 35);
        assert_eq!(unpacked.metallic[1], 255);

        let repacked = pack_dagor_normal(
            2,
            2,
            &unpacked.roughness,
            &unpacked.metallic,
            &unpacked.normal_gl_rgb,
        )
        .expect("repack");

        for (a, b) in pixels.iter().zip(repacked.data.iter()) {
            assert!(
                a.abs_diff(*b) <= 1,
                "expected {a} ≈ {b} in round-trip: orig={pixels:?}, got={:?}",
                repacked.data
            );
        }
    }

    #[test]
    fn rnm_with_flat_detail_is_identity() {
        // Unit normal: x=(160/127.5-1)=0.255, y=(100/127.5-1)=-0.216, z=sqrt(1-x^2-y^2)=0.943 -> 248
        let base = vec![160u8, 100, 248, 128, 128, 255];
        let flat = vec![128u8, 128, 255, 128, 128, 255];
        let out = blend_rnm_normals(&base, &flat, 1.0);
        for (a, b) in base.iter().zip(out.iter()) {
            assert!(a.abs_diff(*b) <= 2, "expected {a} ≈ {b}");
        }
    }
}
