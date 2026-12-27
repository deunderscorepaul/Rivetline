//! Built-in crisp vector text rasterizer powered by `skrifa` + `tiny-skia`.
//!
//! Produces anti-aliased straight-alpha `RgbaTexture` assets with clean outer outlines,
//! optional drop shadows, letter spacing, italic slant, and multi-line alignment so markings
//! and stencils stay razor sharp at 4K resolution.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, MetadataProvider};
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform,
};
use wt_dds::RgbaTexture;

const MAX_TEXT_DIM: u32 = 4096;

/// Horizontal alignment for multi-line vector text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    Left,
    #[default]
    Center,
    Right,
}

impl TextAlign {
    pub fn from_str_name(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "left" => Self::Left,
            "right" => Self::Right,
            _ => Self::Center,
        }
    }
}

/// Styling parameters for [`render_text_rgba`].
#[derive(Debug, Clone)]
pub struct TextStyle {
    /// Preset name (`"impact"`, `"bahnschrift"`, `"arial_bold"`, `"agency_bold"`,
    /// `"segoe_bold"`, `"consolas_bold"`) or a direct path to a `.ttf` / `.otf` file.
    pub font: String,
    pub font_size_px: f32,
    pub fill_color: [u8; 4],
    pub outline_color: [u8; 4],
    pub outline_width_px: f32,
    pub shadow_color: [u8; 4],
    pub shadow_offset_px: [f32; 2],
    pub letter_spacing_px: f32,
    pub line_height: f32,
    pub italic_deg: f32,
    pub align: TextAlign,
    pub padding_px: u32,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            font: "impact".to_string(),
            font_size_px: 180.0,
            fill_color: [246, 249, 252, 255],
            outline_color: [14, 18, 24, 255],
            outline_width_px: 14.0,
            shadow_color: [0, 0, 0, 150],
            shadow_offset_px: [0.0, 0.0],
            letter_spacing_px: 4.0,
            line_height: 1.12,
            italic_deg: 0.0,
            align: TextAlign::Center,
            padding_px: 16,
        }
    }
}

/// Built-in font preset names available across Windows, macOS, and Linux.
pub fn available_font_presets() -> &'static [&'static str] {
    &[
        "impact",
        "bahnschrift",
        "arial_bold",
        "agency_bold",
        "segoe_bold",
        "consolas_bold",
    ]
}

fn font_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(target_os = "windows")]
    {
        if let Ok(windir) = std::env::var("WINDIR") {
            dirs.push(PathBuf::from(windir).join("Fonts"));
        }
        dirs.push(PathBuf::from(r"C:\Windows\Fonts"));
    }
    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from("/System/Library/Fonts"));
        dirs.push(PathBuf::from("/System/Library/Fonts/Supplemental"));
        dirs.push(PathBuf::from("/Library/Fonts"));
    }
    dirs.push(PathBuf::from("/usr/share/fonts"));
    dirs.push(PathBuf::from("/usr/share/fonts/truetype"));
    dirs.push(PathBuf::from("/usr/share/fonts/truetype/dejavu"));
    dirs.push(PathBuf::from("/usr/share/fonts/truetype/liberation"));
    dirs.push(PathBuf::from("/usr/share/fonts/opentype"));
    dirs
}

fn candidate_filenames(preset: &str) -> &'static [&'static str] {
    match preset.trim().to_ascii_lowercase().as_str() {
        "impact" => &["impact.ttf", "Impact.ttf"],
        "bahnschrift" => &["bahnschrift.ttf", "Bahnschrift.ttf"],
        "arial_bold" | "arial" => &["arialbd.ttf", "Arial Bold.ttf", "LiberationSans-Bold.ttf"],
        "agency_bold" | "agency" => &["AGENCYB.TTF", "agencyb.ttf", "AGENCYR.TTF"],
        "segoe_bold" | "segoe" => &["segoeuib.ttf", "SegoeUIBold.ttf"],
        "consolas_bold" | "consolas" => &["consolab.ttf", "Consolas Bold.ttf"],
        _ => &[],
    }
}

fn fallback_filenames() -> &'static [&'static str] {
    &[
        "impact.ttf",
        "arialbd.ttf",
        "segoeuib.ttf",
        "Arial Bold.ttf",
        "DejaVuSans-Bold.ttf",
        "LiberationSans-Bold.ttf",
        "arial.ttf",
    ]
}

fn find_font_in_dirs(dirs: &[PathBuf], names: &[&str]) -> Option<PathBuf> {
    for name in names {
        for dir in dirs {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Resolve a font preset name or file path into raw TrueType/OpenType bytes.
pub fn resolve_font_bytes(name_or_path: &str) -> Result<Vec<u8>> {
    let direct = Path::new(name_or_path);
    if direct.is_file() {
        return std::fs::read(direct)
            .with_context(|| format!("failed to read font file `{}`", direct.display()));
    }

    let dirs = font_search_dirs();
    let specific = candidate_filenames(name_or_path);
    if let Some(found) = find_font_in_dirs(&dirs, specific) {
        return std::fs::read(&found)
            .with_context(|| format!("failed to read font `{}`", found.display()));
    }

    // Try treating `name_or_path` as a filename inside the system font directories.
    let single = [name_or_path];
    if let Some(found) = find_font_in_dirs(&dirs, &single) {
        return std::fs::read(&found)
            .with_context(|| format!("failed to read font `{}`", found.display()));
    }

    // Fallback chain of bold sans-serif system fonts.
    if let Some(found) = find_font_in_dirs(&dirs, fallback_filenames()) {
        return std::fs::read(&found)
            .with_context(|| format!("failed to read fallback font `{}`", found.display()));
    }

    bail!("could not locate font `{name_or_path}` or any bold system fallback font")
}

struct SkiaOutlinePen<'a> {
    builder: &'a mut PathBuilder,
    pen_x: f32,
    baseline_y: f32,
    italic_tan: f32,
}

impl SkiaOutlinePen<'_> {
    #[inline]
    fn map_pt(&self, x: f32, y: f32) -> (f32, f32) {
        (self.pen_x + x + y * self.italic_tan, self.baseline_y - y)
    }
}

impl OutlinePen for SkiaOutlinePen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let (mx, my) = self.map_pt(x, y);
        self.builder.move_to(mx, my);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let (mx, my) = self.map_pt(x, y);
        self.builder.line_to(mx, my);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let (mcx, mcy) = self.map_pt(cx0, cy0);
        let (mx, my) = self.map_pt(x, y);
        self.builder.quad_to(mcx, mcy, mx, my);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let (mcx0, mcy0) = self.map_pt(cx0, cy0);
        let (mcx1, mcy1) = self.map_pt(cx1, cy1);
        let (mx, my) = self.map_pt(x, y);
        self.builder.cubic_to(mcx0, mcy0, mcx1, mcy1, mx, my);
    }

    fn close(&mut self) {
        self.builder.close();
    }
}

/// Render crisp, anti-aliased vector text with optional outer outline and drop shadow into a
/// straight-alpha [`RgbaTexture`].
pub fn render_text_rgba(text: &str, style: &TextStyle) -> Result<RgbaTexture> {
    if text.trim().is_empty() {
        bail!("cannot render empty text");
    }

    let font_bytes = resolve_font_bytes(&style.font)?;
    let font = FontRef::new(&font_bytes)
        .map_err(|e| anyhow!("failed to parse font `{}`: {e}", style.font))?;

    let font_size_px = style.font_size_px.clamp(16.0, 640.0);
    let outline_width_px = style.outline_width_px.clamp(0.0, 80.0);
    let italic_tan = style.italic_deg.clamp(-30.0, 30.0).to_radians().tan();
    let line_height_mult = style.line_height.clamp(0.7, 3.0);
    let size = Size::new(font_size_px);

    // Apply bold weight on variable fonts (e.g. Bahnschrift) when a `wght` axis exists.
    let has_wght = font.axes().iter().any(|a| a.tag().to_string() == "wght");
    let var_loc = if has_wght {
        Some(font.axes().location([("wght", 700.0)]))
    } else {
        None
    };
    let loc_ref = match &var_loc {
        Some(loc) => LocationRef::from(loc),
        None => LocationRef::default(),
    };

    let metrics = font.metrics(size, loc_ref);
    let glyph_metrics = font.glyph_metrics(size, loc_ref);
    let charmap = font.charmap();
    let outlines = font.outline_glyphs();

    let ascent = if metrics.ascent > 0.0 {
        metrics.ascent
    } else {
        font_size_px * 0.8
    };
    let descent = if metrics.descent < 0.0 {
        -metrics.descent
    } else {
        font_size_px * 0.2
    };
    let line_step = ((ascent + descent) * line_height_mult).max(font_size_px * 0.7);

    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        bail!("text contains no lines");
    }

    // Measure advance widths for horizontal alignment.
    let mut line_advances = Vec::with_capacity(lines.len());
    let mut max_line_w = 0.0f32;
    for line in &lines {
        let mut x = 0.0f32;
        let chars: Vec<char> = line.chars().collect();
        for (idx, &ch) in chars.iter().enumerate() {
            if let Some(gid) = charmap.map(ch) {
                x += glyph_metrics
                    .advance_width(gid)
                    .unwrap_or(font_size_px * 0.35);
            } else {
                x += font_size_px * 0.35;
            }
            if idx + 1 < chars.len() {
                x += style.letter_spacing_px;
            }
        }
        line_advances.push(x);
        max_line_w = max_line_w.max(x);
    }

    let mut pb = PathBuilder::new();
    for (line_idx, line) in lines.iter().enumerate() {
        let line_w = line_advances[line_idx];
        let start_x = match style.align {
            TextAlign::Left => 0.0,
            TextAlign::Center => (max_line_w - line_w) * 0.5,
            TextAlign::Right => max_line_w - line_w,
        };
        let baseline_y = ascent + line_idx as f32 * line_step;
        let mut pen_x = start_x;
        let chars: Vec<char> = line.chars().collect();
        for (idx, &ch) in chars.iter().enumerate() {
            if let Some(gid) = charmap.map(ch) {
                if let Some(outline) = outlines.get(gid) {
                    let mut pen = SkiaOutlinePen {
                        builder: &mut pb,
                        pen_x,
                        baseline_y,
                        italic_tan,
                    };
                    let _ = outline.draw(DrawSettings::unhinted(size, loc_ref), &mut pen);
                }
                pen_x += glyph_metrics
                    .advance_width(gid)
                    .unwrap_or(font_size_px * 0.35);
            } else {
                pen_x += font_size_px * 0.35;
            }
            if idx + 1 < chars.len() {
                pen_x += style.letter_spacing_px;
            }
        }
    }

    let raw_path = pb
        .finish()
        .ok_or_else(|| anyhow!("failed to build vector glyph path for `{text}`"))?;
    let bounds = raw_path.bounds();

    let shadow_dx = style.shadow_offset_px[0];
    let shadow_dy = style.shadow_offset_px[1];
    let has_shadow =
        style.shadow_color[3] > 0 && (shadow_dx.abs() > 0.01 || shadow_dy.abs() > 0.01);

    let pad = style.padding_px as f32;
    let margin_left = outline_width_px
        + pad
        + if has_shadow {
            (-shadow_dx).max(0.0)
        } else {
            0.0
        };
    let margin_right = outline_width_px + pad + if has_shadow { shadow_dx.max(0.0) } else { 0.0 };
    let margin_top = outline_width_px
        + pad
        + if has_shadow {
            (-shadow_dy).max(0.0)
        } else {
            0.0
        };
    let margin_bottom = outline_width_px + pad + if has_shadow { shadow_dy.max(0.0) } else { 0.0 };

    let content_w = (bounds.right() - bounds.left()).max(1.0);
    let content_h = (bounds.bottom() - bounds.top()).max(1.0);
    let tex_w = ((content_w + margin_left + margin_right).ceil() as u32).clamp(1, MAX_TEXT_DIM);
    let tex_h = ((content_h + margin_top + margin_bottom).ceil() as u32).clamp(1, MAX_TEXT_DIM);

    let tx = margin_left - bounds.left();
    let ty = margin_top - bounds.top();

    let base_transform = Transform::from_translate(tx, ty);
    let mut pixmap = Pixmap::new(tex_w, tex_h)
        .ok_or_else(|| anyhow!("failed to allocate {tex_w}x{tex_h} pixmap"))?;

    let mut stroke = Stroke {
        width: outline_width_px * 2.0,
        line_join: LineJoin::Round,
        line_cap: LineCap::Round,
        miter_limit: 3.0,
        ..Default::default()
    };

    // Pass 1: Optional drop shadow (translated fill + outline)
    if has_shadow {
        let shadow_tf = Transform::from_translate(tx + shadow_dx, ty + shadow_dy);
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(
            style.shadow_color[0],
            style.shadow_color[1],
            style.shadow_color[2],
            style.shadow_color[3],
        ));
        paint.anti_alias = true;
        if outline_width_px > 0.05 {
            pixmap.stroke_path(&raw_path, &paint, &stroke, shadow_tf, None);
        }
        pixmap.fill_path(&raw_path, &paint, FillRule::Winding, shadow_tf, None);
    }

    // Pass 2: Clean outer outline stroke (drawn BEFORE fill so letters stay full-weight)
    if outline_width_px > 0.05 && style.outline_color[3] > 0 {
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(
            style.outline_color[0],
            style.outline_color[1],
            style.outline_color[2],
            style.outline_color[3],
        ));
        paint.anti_alias = true;
        stroke.width = outline_width_px * 2.0;
        pixmap.stroke_path(&raw_path, &paint, &stroke, base_transform, None);
    }

    // Pass 3: Crisp solid fill on top
    if style.fill_color[3] > 0 {
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(
            style.fill_color[0],
            style.fill_color[1],
            style.fill_color[2],
            style.fill_color[3],
        ));
        paint.anti_alias = true;
        pixmap.fill_path(&raw_path, &paint, FillRule::Winding, base_transform, None);
    }

    // Un-premultiply tiny_skia's premultiplied RGBA output back to straight-alpha RGBA.
    let src = pixmap.data();
    let mut out = vec![0u8; src.len()];
    for (dst_px, src_px) in out.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        let a = src_px[3];
        if a == 0 {
            continue;
        }
        if a == 255 {
            dst_px.copy_from_slice(src_px);
        } else {
            let au = u32::from(a);
            dst_px[0] = ((u32::from(src_px[0]) * 255 + au / 2) / au).min(255) as u8;
            dst_px[1] = ((u32::from(src_px[1]) * 255 + au / 2) / au).min(255) as u8;
            dst_px[2] = ((u32::from(src_px[2]) * 255 + au / 2) / au).min(255) as u8;
            dst_px[3] = a;
        }
    }

    RgbaTexture::new(tex_w, tex_h, out).context("invalid text texture dimensions")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_text_rgba_produces_crisp_outlined_glyphs() {
        let style = TextStyle {
            font: "impact".to_string(),
            font_size_px: 120.0,
            fill_color: [248, 250, 252, 255],
            outline_color: [16, 20, 26, 255],
            outline_width_px: 10.0,
            shadow_color: [0, 0, 0, 0],
            shadow_offset_px: [0.0, 0.0],
            letter_spacing_px: 4.0,
            line_height: 1.1,
            italic_deg: 0.0,
            align: TextAlign::Center,
            padding_px: 12,
        };
        let tex = render_text_rgba("ZERO ULTRA", &style).expect("render text");
        assert!(
            tex.width > 100 && tex.height > 60,
            "unexpected size {}x{}",
            tex.width,
            tex.height
        );

        // Corners must be transparent
        assert_eq!(tex.data[3], 0, "top-left corner should be transparent");
        let br = ((tex.height as usize - 1) * tex.width as usize + (tex.width as usize - 1)) * 4;
        assert_eq!(
            tex.data[br + 3],
            0,
            "bottom-right corner should be transparent"
        );

        let mut fill_pixels = 0usize;
        let mut outline_pixels = 0usize;
        for px in tex.data.chunks_exact(4) {
            if px[3] > 230 {
                if px[0] > 220 && px[1] > 220 && px[2] > 220 {
                    fill_pixels += 1;
                } else if px[0] < 40 && px[1] < 40 && px[2] < 50 {
                    outline_pixels += 1;
                }
            }
        }
        assert!(
            fill_pixels > 500,
            "expected crisp fill pixels, got {fill_pixels}"
        );
        assert!(
            outline_pixels > 500,
            "expected crisp outline pixels, got {outline_pixels}"
        );
    }
}
