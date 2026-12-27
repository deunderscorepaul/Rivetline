//! Built-in crisp vector shape and stripe/line rasterizer powered by `tiny-skia`.
//!
//! Produces anti-aliased straight-alpha `RgbaTexture` assets with razor-sharp borders
//! (miter/round/bevel), arbitrary aspect ratios, and rich interior fills (solid color,
//! clipped image with fit/scale/rotate/offset, or generated procedural camo) so shapes
//! and 3D lines behave like non-destructive, movable, resizable, rotatable decal layers.

use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Stroke, Transform,
};
use wt_dds::RgbaTexture;

use crate::CamoPreset;

/// Built-in vector shape presets placed as non-destructive decal layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum VectorShapeKind {
    #[default]
    Rectangle,
    RoundedRect,
    Ellipse,
    Triangle,
    Diamond,
    Star,
    Arrow,
    Cross,
}

impl VectorShapeKind {
    pub const ALL: [Self; 8] = [
        Self::Rectangle,
        Self::RoundedRect,
        Self::Ellipse,
        Self::Triangle,
        Self::Diamond,
        Self::Star,
        Self::Arrow,
        Self::Cross,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Rectangle => "Rect",
            Self::RoundedRect => "Round",
            Self::Ellipse => "Circle",
            Self::Triangle => "Triangle",
            Self::Diamond => "Diamond",
            Self::Star => "Star",
            Self::Arrow => "Arrow",
            Self::Cross => "Cross",
        }
    }
}

/// Corner join style for vector shape borders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ShapeBorderJoin {
    /// Miter (sharp) for polygonal shapes; round for rounded rects and ellipses.
    #[default]
    Auto,
    /// Razor-sharp mitered corners.
    Sharp,
    /// Smoothly rounded corners.
    Rounded,
    /// Chamfered/beveled corners.
    Bevel,
}

impl ShapeBorderJoin {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Sharp, Self::Rounded, Self::Bevel];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Sharp => "Sharp",
            Self::Rounded => "Round",
            Self::Bevel => "Bevel",
        }
    }

    pub fn resolve(self, kind: VectorShapeKind) -> LineJoin {
        match self {
            Self::Auto => match kind {
                VectorShapeKind::RoundedRect | VectorShapeKind::Ellipse => LineJoin::Round,
                _ => LineJoin::Miter,
            },
            Self::Sharp => LineJoin::Miter,
            Self::Rounded => LineJoin::Round,
            Self::Bevel => LineJoin::Bevel,
        }
    }
}

/// Mapping mode for an image filled inside a vector shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ShapeImageFit {
    /// Preserve aspect ratio and fill the entire shape (crops overflow).
    #[default]
    Cover,
    /// Preserve aspect ratio and fit the entire image inside the shape.
    Contain,
    /// Stretch image to fill the shape bounding box exactly.
    Stretch,
    /// Repeat/tile the image seamlessly across the shape interior.
    Tile,
}

impl ShapeImageFit {
    pub const ALL: [Self; 4] = [Self::Cover, Self::Contain, Self::Stretch, Self::Tile];

    pub fn label(self) -> &'static str {
        match self {
            Self::Cover => "Cover",
            Self::Contain => "Contain",
            Self::Stretch => "Stretch",
            Self::Tile => "Tile",
        }
    }
}

/// Interior fill mode for a non-destructive vector shape.
#[derive(Debug, Clone)]
pub enum ShapeFillKind {
    Solid([u8; 4]),
    Image {
        source_name: String,
        image: Arc<RgbaTexture>,
        fit: ShapeImageFit,
        scale: f32,
        offset: [f32; 2],
        rotation_deg: f32,
    },
    ProceduralCamo {
        preset: CamoPreset,
        scale: f32,
        seed: u32,
        opacity: f32,
    },
    None,
}

impl Default for ShapeFillKind {
    fn default() -> Self {
        Self::Solid([220, 60, 50, 255])
    }
}

/// Full non-destructive specification attached to a vector shape layer so it can be edited
/// and re-rasterized cleanly at any aspect ratio.
#[derive(Debug, Clone)]
pub struct VectorShapeSpec {
    pub kind: VectorShapeKind,
    pub fill: ShapeFillKind,
    pub outline_color: [u8; 4],
    pub outline_width_px: f32,
    pub border_join: ShapeBorderJoin,
    pub corner_radius_frac: f32,
    pub opacity: f32,
}

impl Default for VectorShapeSpec {
    fn default() -> Self {
        Self {
            kind: VectorShapeKind::Rectangle,
            fill: ShapeFillKind::Solid([220, 60, 50, 255]),
            outline_color: [16, 20, 26, 255],
            outline_width_px: 16.0,
            border_join: ShapeBorderJoin::Auto,
            corner_radius_frac: 0.18,
            opacity: 1.0,
        }
    }
}

/// Legacy styling options for [`render_shape_rgba`].
#[derive(Debug, Clone)]
pub struct VectorShapeStyle {
    pub size_px: u32,
    pub fill_color: [u8; 4],
    pub filled: bool,
    pub outline_color: [u8; 4],
    pub outline_width_px: f32,
    pub corner_radius_frac: f32,
}

impl Default for VectorShapeStyle {
    fn default() -> Self {
        Self {
            size_px: 512,
            fill_color: [220, 60, 50, 255],
            filled: true,
            outline_color: [16, 20, 26, 255],
            outline_width_px: 16.0,
            corner_radius_frac: 0.16,
        }
    }
}

fn unpremultiply_pixmap(pixmap: &Pixmap) -> Result<RgbaTexture> {
    let w = pixmap.width();
    let h = pixmap.height();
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
    RgbaTexture::new(w, h, out).context("invalid vector shape texture dimensions")
}

fn build_rounded_rect(x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> Option<Path> {
    let r = r.min((x1 - x0) * 0.49).min((y1 - y0) * 0.49).max(0.0);
    let k = 0.552_284_8 * r;
    let mut pb = PathBuilder::new();
    pb.move_to(x0 + r, y0);
    pb.line_to(x1 - r, y0);
    pb.cubic_to(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r);
    pb.line_to(x1, y1 - r);
    pb.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
    pb.line_to(x0 + r, y1);
    pb.cubic_to(x0 + r - k, y1, x0, y1 - r + k, x0, y1 - r);
    pb.line_to(x0, y0 + r);
    pb.cubic_to(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0);
    pb.close();
    pb.finish()
}

fn build_ellipse(cx: f32, cy: f32, rx: f32, ry: f32) -> Option<Path> {
    const K: f32 = 0.552_284_8;
    let kx = rx * K;
    let ky = ry * K;
    let mut pb = PathBuilder::new();
    pb.move_to(cx, cy - ry);
    pb.cubic_to(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy);
    pb.cubic_to(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry);
    pb.cubic_to(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy);
    pb.cubic_to(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry);
    pb.close();
    pb.finish()
}

fn build_shape_path_rect(
    kind: VectorShapeKind,
    w: f32,
    h: f32,
    pad: f32,
    corner_radius_frac: f32,
) -> Option<Path> {
    let x0 = pad;
    let y0 = pad;
    let x1 = (w - pad).max(x0 + 2.0);
    let y1 = (h - pad).max(y0 + 2.0);
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let rx = ((x1 - x0) * 0.5).max(1.0);
    let ry = ((y1 - y0) * 0.5).max(1.0);
    let min_half = rx.min(ry);

    match kind {
        VectorShapeKind::Rectangle => {
            let mut pb = PathBuilder::new();
            pb.move_to(x0, y0);
            pb.line_to(x1, y0);
            pb.line_to(x1, y1);
            pb.line_to(x0, y1);
            pb.close();
            pb.finish()
        }
        VectorShapeKind::RoundedRect => {
            let r = min_half * corner_radius_frac.clamp(0.02, 0.95);
            build_rounded_rect(x0, y0, x1, y1, r)
        }
        VectorShapeKind::Ellipse => {
            if (rx - ry).abs() < 0.25 {
                let mut pb = PathBuilder::new();
                pb.push_circle(cx, cy, rx);
                pb.finish()
            } else {
                build_ellipse(cx, cy, rx, ry)
            }
        }
        VectorShapeKind::Triangle => {
            let mut pb = PathBuilder::new();
            pb.move_to(cx, y0);
            pb.line_to(x1, y1);
            pb.line_to(x0, y1);
            pb.close();
            pb.finish()
        }
        VectorShapeKind::Diamond => {
            let mut pb = PathBuilder::new();
            pb.move_to(cx, y0);
            pb.line_to(x1, cy);
            pb.line_to(cx, y1);
            pb.line_to(x0, cy);
            pb.close();
            pb.finish()
        }
        VectorShapeKind::Star => {
            let mut pb = PathBuilder::new();
            let inner = 0.42;
            for i in 0..10 {
                let ang = -std::f32::consts::FRAC_PI_2 + i as f32 * (std::f32::consts::PI / 5.0);
                let s = if i % 2 == 0 { 1.0 } else { inner };
                let x = cx + ang.cos() * rx * s;
                let y = cy + ang.sin() * ry * s;
                if i == 0 {
                    pb.move_to(x, y);
                } else {
                    pb.line_to(x, y);
                }
            }
            pb.close();
            pb.finish()
        }
        VectorShapeKind::Arrow => {
            let shaft_h = ry * 0.34;
            let head_x = cx + rx * 0.12;
            let mut pb = PathBuilder::new();
            pb.move_to(x0, cy - shaft_h);
            pb.line_to(head_x, cy - shaft_h);
            pb.line_to(head_x, y0 + ry * 0.16);
            pb.line_to(x1, cy);
            pb.line_to(head_x, y1 - ry * 0.16);
            pb.line_to(head_x, cy + shaft_h);
            pb.line_to(x0, cy + shaft_h);
            pb.close();
            pb.finish()
        }
        VectorShapeKind::Cross => {
            let tx = min_half * 0.28;
            let ty = min_half * 0.28;
            let mut pb = PathBuilder::new();
            pb.move_to(cx - tx, y0);
            pb.line_to(cx + tx, y0);
            pb.line_to(cx + tx, cy - ty);
            pb.line_to(x1, cy - ty);
            pb.line_to(x1, cy + ty);
            pb.line_to(cx + tx, cy + ty);
            pb.line_to(cx + tx, y1);
            pb.line_to(cx - tx, y1);
            pb.line_to(cx - tx, cy + ty);
            pb.line_to(x0, cy + ty);
            pb.line_to(x0, cy - ty);
            pb.line_to(cx - tx, cy - ty);
            pb.close();
            pb.finish()
        }
    }
}

/// Render a crisp, anti-aliased vector shape with solid, image, or procedural camo fill
/// and razor-sharp border stroked cleanly on top of the fill at any aspect ratio.
pub fn render_shape_spec_rgba(
    spec: &VectorShapeSpec,
    aspect_w_over_h: f32,
    max_dim: u32,
) -> Result<RgbaTexture> {
    let max_d = max_dim.clamp(256, 1536);
    let aspect = aspect_w_over_h.clamp(0.15, 6.5);
    let (w, h) = if aspect >= 1.0 {
        let width = max_d;
        let height = ((max_d as f32 / aspect).round() as u32).max(64);
        (width & !1, height & !1)
    } else {
        let height = max_d;
        let width = ((max_d as f32 * aspect).round() as u32).max(64);
        (width & !1, height & !1)
    };
    let w = w.max(64);
    let h = h.max(64);
    let wf = w as f32;
    let hf = h as f32;
    let min_side = wf.min(hf);

    let raw_outline_w = spec.outline_width_px.clamp(0.0, 128.0) * (min_side / 1024.0);
    let effective_outline_w = if matches!(spec.fill, ShapeFillKind::None) {
        raw_outline_w.max(4.0 * min_side / 1024.0)
    } else {
        raw_outline_w
    };

    // Reserve safe padding so sharp miter corners never clip against the texture edge.
    let miter_pad_factor = match spec.border_join.resolve(spec.kind) {
        LineJoin::Miter => 1.35,
        _ => 0.72,
    };
    let pad = (effective_outline_w * miter_pad_factor + 12.0).min(min_side * 0.28);
    let path = build_shape_path_rect(spec.kind, wf, hf, pad, spec.corner_radius_frac)
        .ok_or_else(|| anyhow!("failed to build vector path for {:?}", spec.kind))?;

    let mut out_pm =
        Pixmap::new(w, h).ok_or_else(|| anyhow!("failed to allocate {w}x{h} shape pixmap"))?;
    let spec_opacity = spec.opacity.clamp(0.0, 1.0);

    // Step A: Fill interior strictly clipped to the anti-aliased vector path.
    match &spec.fill {
        ShapeFillKind::Solid(rgba) => {
            let a = ((f32::from(rgba[3]) * spec_opacity).round()).clamp(0.0, 255.0) as u8;
            if a > 0 {
                let mut paint = Paint::default();
                paint.set_color(Color::from_rgba8(rgba[0], rgba[1], rgba[2], a));
                paint.anti_alias = true;
                out_pm.fill_path(
                    &path,
                    &paint,
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
        }
        ShapeFillKind::Image {
            image,
            fit,
            scale,
            offset,
            rotation_deg,
            ..
        } => {
            let mut mask_pm = Pixmap::new(w, h)
                .ok_or_else(|| anyhow!("failed to allocate {w}x{h} shape mask pixmap"))?;
            let mut mask_paint = Paint::default();
            mask_paint.set_color(Color::WHITE);
            mask_paint.anti_alias = true;
            mask_pm.fill_path(
                &path,
                &mask_paint,
                FillRule::Winding,
                Transform::identity(),
                None,
            );

            let box_w = (wf - pad * 2.0).max(1.0);
            let box_h = (hf - pad * 2.0).max(1.0);
            let box_aspect = box_w / box_h;
            let iw = image.width.max(1) as f32;
            let ih = image.height.max(1) as f32;
            let img_aspect = iw / ih;
            let user_scale = scale.clamp(0.1, 10.0);
            let (sin_r, cos_r) = (-rotation_deg.to_radians()).sin_cos();
            let off_x = offset[0];
            let off_y = offset[1];
            let fit_mode = *fit;
            let mask_data = mask_pm.data();

            // Precompute sampling scale in image UV space per normalized shape coordinate
            let (sx, sy) = match fit_mode {
                ShapeImageFit::Stretch => (1.0 / user_scale, 1.0 / user_scale),
                ShapeImageFit::Cover => {
                    if img_aspect > box_aspect {
                        (box_aspect / (img_aspect * user_scale), 1.0 / user_scale)
                    } else {
                        (1.0 / user_scale, img_aspect / (box_aspect * user_scale))
                    }
                }
                ShapeImageFit::Contain => {
                    if img_aspect > box_aspect {
                        (1.0 / user_scale, box_aspect / (img_aspect * user_scale))
                    } else {
                        (img_aspect / (box_aspect * user_scale), 1.0 / user_scale)
                    }
                }
                ShapeImageFit::Tile => {
                    let tiles_x = (box_w / iw.max(64.0) * 1.5).max(0.5);
                    let tiles_y = (box_h / ih.max(64.0) * 1.5).max(0.5);
                    (tiles_x / user_scale, tiles_y / user_scale)
                }
            };

            let du = (sx * iw / box_w).abs();
            let dv = (sy * ih / box_h).abs();
            let supersample = du > 1.35 || dv > 1.35;
            let wi = w as usize;

            out_pm
                .data_mut()
                .par_chunks_exact_mut(wi * 4)
                .enumerate()
                .for_each(|(y, row)| {
                    let ny = (y as f32 + 0.5 - pad) / box_h - 0.5;
                    let mask_row = &mask_data[y * wi * 4..(y + 1) * wi * 4];
                    for x in 0..wi {
                        let ma = mask_row[x * 4 + 3];
                        if ma == 0 {
                            continue;
                        }
                        let nx = (x as f32 + 0.5 - pad) / box_w - 0.5;
                        let rx = nx * cos_r - ny * sin_r;
                        let ry = nx * sin_r + ny * cos_r;
                        let mut u = rx * sx + 0.5 - off_x;
                        let mut v = ry * sy + 0.5 - off_y;
                        let sample = match fit_mode {
                            ShapeImageFit::Tile => {
                                u = u.rem_euclid(1.0);
                                v = v.rem_euclid(1.0);
                                if supersample {
                                    crate::sample_decal_supersampled(
                                        image,
                                        u * iw - 0.5,
                                        v * ih - 0.5,
                                        du,
                                        dv,
                                    )
                                } else {
                                    crate::sample_bilinear_rgba(image, u * iw - 0.5, v * ih - 0.5)
                                }
                            }
                            ShapeImageFit::Contain => {
                                if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
                                    continue;
                                }
                                if supersample {
                                    crate::sample_decal_supersampled(
                                        image,
                                        u * iw - 0.5,
                                        v * ih - 0.5,
                                        du,
                                        dv,
                                    )
                                } else {
                                    crate::sample_bilinear_rgba(image, u * iw - 0.5, v * ih - 0.5)
                                }
                            }
                            ShapeImageFit::Cover | ShapeImageFit::Stretch => {
                                let cu = u.clamp(0.0, 1.0);
                                let cv = v.clamp(0.0, 1.0);
                                if supersample {
                                    crate::sample_decal_supersampled(
                                        image,
                                        cu * iw - 0.5,
                                        cv * ih - 0.5,
                                        du,
                                        dv,
                                    )
                                } else {
                                    crate::sample_bilinear_rgba(image, cu * iw - 0.5, cv * ih - 0.5)
                                }
                            }
                        };
                        let a =
                            (f32::from(sample[3]) / 255.0) * (f32::from(ma) / 255.0) * spec_opacity;
                        if a <= 0.001 {
                            continue;
                        }
                        let o = x * 4;
                        row[o] = (f32::from(sample[0]) * a).round().clamp(0.0, 255.0) as u8;
                        row[o + 1] = (f32::from(sample[1]) * a).round().clamp(0.0, 255.0) as u8;
                        row[o + 2] = (f32::from(sample[2]) * a).round().clamp(0.0, 255.0) as u8;
                        row[o + 3] = (a * 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                });
        }
        ShapeFillKind::ProceduralCamo {
            preset,
            scale,
            seed,
            opacity,
        } => {
            let mut mask_pm = Pixmap::new(w, h)
                .ok_or_else(|| anyhow!("failed to allocate {w}x{h} shape mask pixmap"))?;
            let mut mask_paint = Paint::default();
            mask_paint.set_color(Color::WHITE);
            mask_paint.anti_alias = true;
            mask_pm.fill_path(
                &path,
                &mask_paint,
                FillRule::Winding,
                Transform::identity(),
                None,
            );

            let box_w = (wf - pad * 2.0).max(1.0);
            let box_h = (hf - pad * 2.0).max(1.0);
            let aspect_x = box_w / box_w.min(box_h);
            let aspect_y = box_h / box_w.min(box_h);
            let sc = scale.clamp(0.5, 48.0);
            let preset = *preset;
            let seed = *seed;
            let fill_op = opacity.clamp(0.0, 1.0) * spec_opacity;
            let mask_data = mask_pm.data();
            let wi = w as usize;
            const SUB: [(f32, f32); 4] =
                [(-0.25, -0.25), (0.25, -0.25), (-0.25, 0.25), (0.25, 0.25)];

            out_pm
                .data_mut()
                .par_chunks_exact_mut(wi * 4)
                .enumerate()
                .for_each(|(y, row)| {
                    let mask_row = &mask_data[y * wi * 4..(y + 1) * wi * 4];
                    for x in 0..wi {
                        let ma = mask_row[x * 4 + 3];
                        if ma == 0 {
                            continue;
                        }
                        let mut acc = [0u32; 3];
                        for (ox, oy) in SUB {
                            let u = ((x as f32 + 0.5 + ox - pad) / box_w) * aspect_x;
                            let v = ((y as f32 + 0.5 + oy - pad) / box_h) * aspect_y;
                            let rgb = crate::eval_camo_preset(preset, u * sc, v * sc, seed);
                            acc[0] += u32::from(rgb[0]);
                            acc[1] += u32::from(rgb[1]);
                            acc[2] += u32::from(rgb[2]);
                        }
                        let a = (f32::from(ma) / 255.0) * fill_op;
                        let o = x * 4;
                        row[o] = ((acc[0] as f32 * 0.25) * a).round().clamp(0.0, 255.0) as u8;
                        row[o + 1] = ((acc[1] as f32 * 0.25) * a).round().clamp(0.0, 255.0) as u8;
                        row[o + 2] = ((acc[2] as f32 * 0.25) * a).round().clamp(0.0, 255.0) as u8;
                        row[o + 3] = (a * 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                });
        }
        ShapeFillKind::None => {}
    }

    // Step B: Crisp, uniform border stroked ON TOP of the fill so corners & edges stay razor sharp.
    let border_col = if matches!(spec.fill, ShapeFillKind::None) && spec.outline_color[3] == 0 {
        [16, 20, 26, 255]
    } else {
        spec.outline_color
    };
    let ba = ((f32::from(border_col[3]) * spec_opacity).round()).clamp(0.0, 255.0) as u8;
    if effective_outline_w > 0.05 && ba > 0 {
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(
            border_col[0],
            border_col[1],
            border_col[2],
            ba,
        ));
        paint.anti_alias = true;
        let stroke = Stroke {
            width: effective_outline_w,
            line_join: spec.border_join.resolve(spec.kind),
            line_cap: LineCap::Butt,
            miter_limit: 8.0,
            ..Default::default()
        };
        out_pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    unpremultiply_pixmap(&out_pm)
}

/// Render a crisp, anti-aliased vector shape into a straight-alpha [`RgbaTexture`].
pub fn render_shape_rgba(kind: VectorShapeKind, style: &VectorShapeStyle) -> Result<RgbaTexture> {
    let spec = VectorShapeSpec {
        kind,
        fill: if style.filled {
            ShapeFillKind::Solid(style.fill_color)
        } else {
            ShapeFillKind::None
        },
        outline_color: if style.filled {
            style.outline_color
        } else {
            style.fill_color
        },
        outline_width_px: style.outline_width_px * (1024.0 / style.size_px.max(64) as f32),
        border_join: ShapeBorderJoin::Auto,
        corner_radius_frac: style.corner_radius_frac,
        opacity: 1.0,
    };
    render_shape_spec_rgba(&spec, 1.0, style.size_px.clamp(256, 1536))
}

/// Render a crisp, anti-aliased horizontal line/stripe capsule for 3D decal projection.
pub fn render_line_rgba(
    length_px: u32,
    thickness_px: f32,
    color: [u8; 4],
    outline_color: [u8; 4],
    outline_width_px: f32,
    round_caps: bool,
) -> Result<RgbaTexture> {
    let w = length_px.clamp(64, 2048);
    let thick = thickness_px.clamp(6.0, 512.0);
    let outline_w = outline_width_px.clamp(0.0, thick * 0.45);
    let pad = (outline_w + 8.0).ceil();
    let h = ((thick + pad * 2.0).ceil() as u32).clamp(32, 1024);

    let cy = h as f32 * 0.5;
    let end_pad = if round_caps { thick * 0.5 + pad } else { pad };
    let x0 = end_pad.min(w as f32 * 0.45);
    let x1 = (w as f32 - end_pad).max(w as f32 * 0.55);

    let mut pb = PathBuilder::new();
    pb.move_to(x0, cy);
    pb.line_to(x1, cy);
    let path = pb
        .finish()
        .ok_or_else(|| anyhow!("failed to build vector line path"))?;

    let mut pixmap =
        Pixmap::new(w, h).ok_or_else(|| anyhow!("failed to allocate {w}x{h} line pixmap"))?;
    let cap = if round_caps {
        LineCap::Round
    } else {
        LineCap::Butt
    };

    if outline_w > 0.05 && outline_color[3] > 0 {
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(
            outline_color[0],
            outline_color[1],
            outline_color[2],
            outline_color[3],
        ));
        paint.anti_alias = true;
        let stroke = Stroke {
            width: thick + outline_w * 2.0,
            line_cap: cap,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(color[0], color[1], color[2], color[3]));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: thick,
        line_cap: cap,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);

    unpremultiply_pixmap(&pixmap)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_vector_shapes_and_line_produce_crisp_rgba() {
        let style = VectorShapeStyle {
            size_px: 256,
            fill_color: [220, 60, 50, 255],
            filled: true,
            outline_color: [16, 20, 26, 255],
            outline_width_px: 8.0,
            corner_radius_frac: 0.16,
        };
        for kind in VectorShapeKind::ALL {
            let tex = render_shape_rgba(kind, &style).expect("render shape");
            assert_eq!((tex.width, tex.height), (256, 256));
            assert_eq!(
                tex.data[3], 0,
                "{kind:?} top-left corner must be transparent"
            );
            let opaque = tex.data.chunks_exact(4).filter(|p| p[3] > 200).count();
            assert!(
                opaque > 500,
                "{kind:?} expected opaque pixels, got {opaque}"
            );
        }

        let line = render_line_rgba(512, 48.0, [250, 240, 60, 255], [16, 20, 26, 255], 6.0, true)
            .expect("render line");
        assert_eq!(line.width, 512);
        assert!(line.height >= 64);
        let center = ((line.height as usize / 2) * line.width as usize + 256) * 4;
        assert!(line.data[center + 3] > 240, "line center must be opaque");
    }

    #[test]
    fn sharp_border_and_image_and_camo_fills_and_aspect_ratio() {
        // 1. Solid rectangle with sharp miter border
        let spec_solid = VectorShapeSpec {
            kind: VectorShapeKind::Rectangle,
            fill: ShapeFillKind::Solid([220, 40, 30, 255]),
            outline_color: [10, 250, 30, 255],
            outline_width_px: 32.0,
            border_join: ShapeBorderJoin::Sharp,
            ..Default::default()
        };
        let tex = render_shape_spec_rgba(&spec_solid, 1.0, 256).expect("solid rect");
        assert_eq!(tex.data[3], 0, "outer corner must stay transparent");
        let center = ((128 * 256) + 128) * 4;
        assert_eq!(&tex.data[center..center + 4], &[220, 40, 30, 255]);

        // 2. Image-filled circle clips strictly inside path and keeps border on top
        let fill_img = Arc::new(
            RgbaTexture::new(32, 32, vec![40, 120, 245, 255].repeat(32 * 32)).expect("fill img"),
        );
        let spec_img = VectorShapeSpec {
            kind: VectorShapeKind::Ellipse,
            fill: ShapeFillKind::Image {
                source_name: "blue.png".into(),
                image: fill_img,
                fit: ShapeImageFit::Cover,
                scale: 1.0,
                offset: [0.0, 0.0],
                rotation_deg: 0.0,
            },
            outline_color: [255, 240, 20, 255],
            outline_width_px: 36.0,
            border_join: ShapeBorderJoin::Auto,
            ..Default::default()
        };
        let img_tex = render_shape_spec_rgba(&spec_img, 1.0, 256).expect("image circle");
        assert_eq!(img_tex.data[3], 0, "corner outside circle must be clear");
        let c = ((128 * 256) + 128) * 4;
        assert!(img_tex.data[c + 2] > 220 && img_tex.data[c] < 80);
        // Check yellow border pixels exist
        let border_px = img_tex
            .data
            .chunks_exact(4)
            .filter(|p| p[3] > 220 && p[0] > 220 && p[1] > 200 && p[2] < 60)
            .count();
        assert!(
            border_px > 400,
            "expected crisp yellow border pixels, got {border_px}"
        );

        // 3. Procedural camo fill produces multiple distinct colors inside shape
        let spec_camo = VectorShapeSpec {
            kind: VectorShapeKind::Star,
            fill: ShapeFillKind::ProceduralCamo {
                preset: CamoPreset::Splinter,
                scale: 5.0,
                seed: 7,
                opacity: 1.0,
            },
            outline_color: [20, 20, 20, 255],
            outline_width_px: 20.0,
            ..Default::default()
        };
        let camo_tex = render_shape_spec_rgba(&spec_camo, 1.0, 256).expect("camo star");
        assert_eq!(camo_tex.data[3], 0);
        let mut colors = std::collections::HashSet::new();
        for p in camo_tex.data.chunks_exact(4) {
            if p[3] == 255 {
                colors.insert((p[0], p[1], p[2]));
            }
        }
        assert!(
            colors.len() >= 3,
            "expected multi-color camo inside star, got {}",
            colors.len()
        );

        // 4. Non-square aspect ratio renders wide texture
        let wide = render_shape_spec_rgba(&spec_solid, 3.0, 512).expect("wide rect");
        assert_eq!(wide.width, 512);
        assert!(wide.height >= 166 && wide.height <= 174);
    }
}
