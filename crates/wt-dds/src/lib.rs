//! DDS (DXT5/BC3, BC1, BC7, RGBA) and TGA texture codec tailored for War Thunder custom skins.
//!
//! Handles real-world WT Live DDS quirks including `mipmaps = 0` headers, non-square aspect ratios
//! (`4096x2048` tank turrets, `2048x1024` guns), and fast multi-threaded BC3 encoding.

use std::fs::{self, File};
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};

use ddsfile::Dds;
use image::{ImageFormat as ImgFormat, RgbaImage};
use image_dds::{ImageFormat, Mipmaps, Quality, SurfaceRgba8};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DdsError {
    #[error("I/O error on `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("DDS header/container error: {0}")]
    DdsFile(#[from] ddsfile::Error),
    #[error("DDS encode/decode error: {0}")]
    Codec(#[from] image_dds::error::SurfaceError),
    #[error("DDS conversion error: {0}")]
    CreateDds(#[from] image_dds::CreateDdsError),
    #[error("DDS image creation error: {0}")]
    CreateImage(#[from] image_dds::error::CreateImageError),
    #[error("Image codec error: {0}")]
    Image(#[from] image::ImageError),
    #[error("Unsupported texture extension `{0}`")]
    UnsupportedExtension(String),
    #[error(
        "Invalid texture buffer: expected {expected} bytes for {width}x{height} RGBA8, got {actual}"
    )]
    InvalidBuffer {
        width: u32,
        height: u32,
        expected: usize,
        actual: usize,
    },
}

pub type Result<T> = std::result::Result<T, DdsError>;

/// Lightweight header metadata for a `.dds` or `.tga` texture file (fast inspection without full decode).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextureInfo {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub mipmap_count: u32,
    pub format: String,
    pub is_power_of_two: bool,
    pub file_size_bytes: u64,
}

/// Decoded RGBA8 image buffer.
#[derive(Debug, Clone)]
pub struct RgbaTexture {
    pub width: u32,
    pub height: u32,
    /// Tightly packed row-major RGBA8 pixels (`width * height * 4` bytes).
    pub data: Vec<u8>,
}

impl RgbaTexture {
    pub fn new(width: u32, height: u32, data: Vec<u8>) -> Result<Self> {
        let expected = (width as usize) * (height as usize) * 4;
        if data.len() != expected {
            return Err(DdsError::InvalidBuffer {
                width,
                height,
                expected,
                actual: data.len(),
            });
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    pub fn to_rgba_image(&self) -> Result<RgbaImage> {
        RgbaImage::from_raw(self.width, self.height, self.data.clone()).ok_or(
            DdsError::InvalidBuffer {
                width: self.width,
                height: self.height,
                expected: (self.width as usize) * (self.height as usize) * 4,
                actual: self.data.len(),
            },
        )
    }

    pub fn from_rgba_image(img: RgbaImage) -> Self {
        let (width, height) = img.dimensions();
        Self {
            width,
            height,
            data: img.into_raw(),
        }
    }

    /// Compute basic per-channel summary statistics (min, median, p90, max, mean) for diagnostics.
    pub fn channel_stats(&self) -> [ChannelStats; 4] {
        let pixel_count = (self.width as usize) * (self.height as usize);
        let mut hists = [[0u64; 256]; 4];
        let mut sums = [0u64; 4];
        for px in self.data.chunks_exact(4) {
            for c in 0..4 {
                let v = px[c];
                hists[c][v as usize] += 1;
                sums[c] += u64::from(v);
            }
        }
        std::array::from_fn(|c| {
            let h = &hists[c];
            let min = h.iter().position(|&n| n > 0).unwrap_or(0) as u8;
            let max = h.iter().rposition(|&n| n > 0).unwrap_or(0) as u8;
            let percentile = |num: usize, den: usize| -> u8 {
                let target = (pixel_count * num / den).max(1) as u64;
                let mut acc = 0u64;
                for (val, &cnt) in h.iter().enumerate() {
                    acc += cnt;
                    if acc >= target {
                        return val as u8;
                    }
                }
                max
            };
            ChannelStats {
                min,
                p10: percentile(1, 10),
                median: percentile(1, 2),
                p90: percentile(9, 10),
                max,
                mean: if pixel_count > 0 {
                    sums[c] as f32 / pixel_count as f32
                } else {
                    0.0
                },
            }
        })
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ChannelStats {
    pub min: u8,
    pub p10: u8,
    pub median: u8,
    pub p90: u8,
    pub max: u8,
    pub mean: f32,
}

/// Export format options for War Thunder textures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExportFormat {
    /// War Thunder standard BC3 / DXT5 DDS (safest, widest compatibility).
    DdsBc3,
    /// Higher-quality BC7 DDS (DX10 header).
    DdsBc7,
    /// Uncompressed 32-bit TGA (instant write for rapid in-hangar `Alt+F9` iteration).
    Tga32,
    /// Standard 32-bit PNG (for intermediate PBR inspection/editing).
    Png32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ExportOptions {
    pub format: ExportFormat,
    /// Whether to generate a full mipmap chain for DDS outputs.
    pub generate_mipmaps: bool,
    /// Fast vs. high-quality BCn block compression.
    pub high_quality: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::DdsBc3,
            generate_mipmaps: true,
            high_quality: false,
        }
    }
}

/// Quickly inspect a `.dds`, `.tga`, or `.png` file's header metadata.
pub fn inspect_texture(path: &Path) -> Result<TextureInfo> {
    let meta = fs::metadata(path).map_err(|source| DdsError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match ext.as_str() {
        "dds" => {
            let file = File::open(path).map_err(|source| DdsError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            let mut reader = BufReader::new(file);
            let dds = Dds::read(&mut reader)?;
            let width = dds.get_width();
            let height = dds.get_height();
            let mipmap_count = dds.get_num_mipmap_levels().max(1);
            let format = if let Some(dxgi) = dds.get_dxgi_format() {
                format!("{dxgi:?}")
            } else if let Some(d3d) = dds.get_d3d_format() {
                format!("{d3d:?}")
            } else {
                "UnknownDDS".to_string()
            };
            Ok(TextureInfo {
                path: path.to_path_buf(),
                width,
                height,
                mipmap_count,
                format,
                is_power_of_two: width.is_power_of_two() && height.is_power_of_two(),
                file_size_bytes: meta.len(),
            })
        }
        "tga" | "png" | "jpg" | "jpeg" | "webp" => {
            let (width, height) = image::image_dimensions(path)?;
            Ok(TextureInfo {
                path: path.to_path_buf(),
                width,
                height,
                mipmap_count: 1,
                format: ext.to_ascii_uppercase(),
                is_power_of_two: width.is_power_of_two() && height.is_power_of_two(),
                file_size_bytes: meta.len(),
            })
        }
        other => Err(DdsError::UnsupportedExtension(other.to_string())),
    }
}

/// Read and decode a `.dds`, `.tga`, or `.png` texture file to RGBA8.
pub fn read_texture(path: &Path) -> Result<RgbaTexture> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match ext.as_str() {
        "dds" => {
            let file = File::open(path).map_err(|source| DdsError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            let mut reader = BufReader::new(file);
            let dds = Dds::read(&mut reader)?;
            let img = image_dds::image_from_dds(&dds, 0)?;
            Ok(RgbaTexture::from_rgba_image(img))
        }
        "tga" | "png" | "jpg" | "jpeg" | "webp" | "bmp" => {
            let img = image::open(path)?.to_rgba8();
            Ok(RgbaTexture::from_rgba_image(img))
        }
        other => Err(DdsError::UnsupportedExtension(other.to_string())),
    }
}

/// Encode and write an [`RgbaTexture`] to disk in the requested War Thunder format.
pub fn write_texture(texture: &RgbaTexture, path: &Path, options: ExportOptions) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| DdsError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
    }

    let img = texture.to_rgba_image()?;
    match options.format {
        ExportFormat::DdsBc3 | ExportFormat::DdsBc7 => {
            let target_fmt = match options.format {
                ExportFormat::DdsBc3 => ImageFormat::BC3RgbaUnorm,
                ExportFormat::DdsBc7 => ImageFormat::BC7RgbaUnorm,
                _ => unreachable!(),
            };
            let quality = if options.high_quality {
                Quality::Normal
            } else {
                Quality::Fast
            };
            let mipmaps = if options.generate_mipmaps {
                Mipmaps::GeneratedAutomatic
            } else {
                Mipmaps::Disabled
            };
            let surface = SurfaceRgba8::from_image(&img);
            let encoded = surface.encode(target_fmt, quality, mipmaps)?;
            let dds = encoded.to_dds()?;
            let file = File::create(path).map_err(|source| DdsError::Io {
                path: path.to_path_buf(),
                source,
            })?;
            let mut writer = BufWriter::new(file);
            dds.write(&mut writer)?;
        }
        ExportFormat::Tga32 => {
            img.save_with_format(path, ImgFormat::Tga)?;
        }
        ExportFormat::Png32 => {
            img.save_with_format(path, ImgFormat::Png)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_non_square_bc3_with_mipmaps() {
        let w = 64u32;
        let h = 32u32;
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                data.extend_from_slice(&[(x * 4) as u8, (y * 8) as u8, 128, 200]);
            }
        }
        let tex = RgbaTexture::new(w, h, data).expect("valid buffer");
        let tmp = std::env::temp_dir().join("wt_dds_test_nonsquare.dds");
        write_texture(
            &tex,
            &tmp,
            ExportOptions {
                format: ExportFormat::DdsBc3,
                generate_mipmaps: true,
                high_quality: false,
            },
        )
        .expect("encode bc3");

        let info = inspect_texture(&tmp).expect("inspect");
        assert_eq!(info.width, 64);
        assert_eq!(info.height, 32);
        assert!(info.mipmap_count >= 6);
        assert!(info.is_power_of_two);

        let decoded = read_texture(&tmp).expect("decode bc3");
        assert_eq!(decoded.width, 64);
        assert_eq!(decoded.height, 32);
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn decode_real_sample_dds_if_present() {
        let detail = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../samples/JAS39A&C_Koharu_BA/aircraft_normal_detail_n.dds");
        if detail.exists() {
            let info = inspect_texture(&detail).expect("inspect detail dds");
            assert_eq!(info.width, 512);
            assert_eq!(info.height, 512);
            let tex = read_texture(&detail).expect("decode detail dds");
            assert_eq!(tex.data.len(), 512 * 512 * 4);
        }

        let camo = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../samples/Leopard 2A4 HK416 GFL 4K DDS/ger_camo_bronzegruen.dds");
        if camo.exists() {
            let tex = read_texture(&camo).expect("decode camo swatch");
            assert_eq!(tex.width, 512);
            assert_eq!(tex.height, 512);
        }
    }
}
