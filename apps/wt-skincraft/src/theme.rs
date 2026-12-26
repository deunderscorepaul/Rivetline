//! Modern dark studio design system & lightweight reusable UI helpers for WT-SkinCraft.

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, Vec2};

/// Studio Slate color palette.
pub mod colors {
    use eframe::egui::Color32;

    pub const CANVAS_BG: Color32 = Color32::from_rgb(17, 20, 26);
    pub const PANEL_BG: Color32 = Color32::from_rgb(23, 27, 34);
    pub const CARD_BG: Color32 = Color32::from_rgb(30, 35, 45);
    pub const CARD_BORDER: Color32 = Color32::from_rgb(45, 52, 66);
    pub const WIDGET_BG: Color32 = Color32::from_rgb(38, 44, 56);
    pub const WIDGET_HOVER: Color32 = Color32::from_rgb(49, 57, 72);
    pub const WIDGET_ACTIVE: Color32 = Color32::from_rgb(58, 68, 86);

    pub const ACCENT: Color32 = Color32::from_rgb(59, 130, 246);
    pub const ACCENT_FILL: Color32 = Color32::from_rgb(34, 62, 108);
    pub const ACCENT_TEXT: Color32 = Color32::from_rgb(191, 219, 254);

    pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(236, 241, 248);
    pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(148, 163, 184);
    pub const TEXT_MUTED: Color32 = Color32::from_rgb(100, 116, 139);

    pub const SUCCESS: Color32 = Color32::from_rgb(34, 197, 94);
    pub const WARNING: Color32 = Color32::from_rgb(245, 158, 11);
    pub const PURPLE: Color32 = Color32::from_rgb(168, 85, 247);
    pub const TEAL: Color32 = Color32::from_rgb(20, 184, 166);
}

/// Apply the WT-SkinCraft Studio Slate dark theme to an `egui::Context`.
pub fn apply_studio_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.dark_mode = true;
    visuals.override_text_color = Some(colors::TEXT_PRIMARY);
    visuals.panel_fill = colors::PANEL_BG;
    visuals.window_fill = colors::CARD_BG;
    visuals.faint_bg_color = colors::CARD_BG;
    visuals.extreme_bg_color = colors::CANVAS_BG;
    visuals.code_bg_color = colors::CANVAS_BG;

    visuals.window_stroke = Stroke::new(1.0, colors::CARD_BORDER);
    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.menu_corner_radius = CornerRadius::same(8);

    visuals.selection.bg_fill = colors::ACCENT_FILL;
    visuals.selection.stroke = Stroke::new(1.0, colors::ACCENT);

    visuals.widgets.noninteractive.bg_fill = colors::PANEL_BG;
    visuals.widgets.noninteractive.weak_bg_fill = colors::CARD_BG;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, colors::CARD_BORDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, colors::TEXT_SECONDARY);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);

    visuals.widgets.inactive.bg_fill = colors::WIDGET_BG;
    visuals.widgets.inactive.weak_bg_fill = colors::WIDGET_BG;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(52, 60, 76));
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, colors::TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(6);

    visuals.widgets.hovered.bg_fill = colors::WIDGET_HOVER;
    visuals.widgets.hovered.weak_bg_fill = colors::WIDGET_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, colors::ACCENT);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(6);

    visuals.widgets.active.bg_fill = colors::WIDGET_ACTIVE;
    visuals.widgets.active.weak_bg_fill = colors::ACCENT_FILL;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, colors::ACCENT);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.widgets.active.corner_radius = CornerRadius::same(6);

    visuals.widgets.open.bg_fill = colors::WIDGET_HOVER;
    visuals.widgets.open.weak_bg_fill = colors::WIDGET_HOVER;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, colors::ACCENT);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.widgets.open.corner_radius = CornerRadius::same(6);

    visuals.slider_trailing_fill = true;

    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        style.visuals = visuals;
        style.spacing.item_spacing = Vec2::new(8.0, 6.0);
        style.spacing.button_padding = Vec2::new(9.0, 5.0);
        style.spacing.window_margin = Margin::same(10);
        style.spacing.indent = 14.0;
        style.spacing.slider_width = 128.0;
        style.spacing.combo_height = 240.0;
    });
}

/// Render a sleek elevated inspector card with an uppercase muted title.
pub fn section_card(ui: &mut egui::Ui, title: &str, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(colors::CARD_BG)
        .stroke(Stroke::new(1.0, colors::CARD_BORDER))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(title.to_ascii_uppercase())
                    .size(10.5)
                    .strong()
                    .color(colors::TEXT_SECONDARY),
            );
            ui.add_space(5.0);
            add_contents(ui);
        });
    ui.add_space(6.0);
}

/// Render a compact colored badge pill (e.g. `TANK`, `AIRCRAFT`, `PAINT`, `DECAL`, `3D`).
pub fn badge_pill(ui: &mut egui::Ui, text: &str, accent: Color32) {
    let fill = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 34);
    let stroke = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 110);
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, stroke))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(10.0).strong().color(accent));
        });
}

/// Render a pill-styled selectable toggle button (for top bar view modes and segmented tools).
pub fn pill_toggle(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let fill = if selected {
        colors::ACCENT_FILL
    } else {
        colors::WIDGET_BG
    };
    let stroke = if selected {
        Stroke::new(1.0, colors::ACCENT)
    } else {
        Stroke::new(1.0, colors::CARD_BORDER)
    };
    let text_color = if selected {
        colors::ACCENT_TEXT
    } else {
        colors::TEXT_SECONDARY
    };
    ui.add(
        egui::Button::new(RichText::new(label).size(12.0).color(text_color))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(6)),
    )
}

/// Render a primary studio accent action button.
pub fn accent_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(
            RichText::new(label)
                .size(12.0)
                .strong()
                .color(Color32::WHITE),
        )
        .fill(colors::ACCENT)
        .stroke(Stroke::new(1.0, Color32::from_rgb(96, 165, 250)))
        .corner_radius(CornerRadius::same(6)),
    )
}

/// Draw a floating translucent glass HUD pill on top of a viewport rect.
pub fn draw_hud_pill(
    painter: &egui::Painter,
    anchor_pos: egui::Pos2,
    align: egui::Align2,
    text: &str,
    accent_dot: Option<Color32>,
) {
    let font = egui::FontId::proportional(11.5);
    let galley = painter.layout_no_wrap(text.to_string(), font, colors::TEXT_PRIMARY);
    let dot_space = if accent_dot.is_some() { 13.0 } else { 0.0 };
    let pad = Vec2::new(10.0, 5.0);
    let size = Vec2::new(
        galley.size().x + pad.x * 2.0 + dot_space,
        galley.size().y + pad.y * 2.0,
    );
    let rect = align.anchor_size(anchor_pos, size);

    painter.rect(
        rect,
        CornerRadius::same(14),
        Color32::from_rgba_unmultiplied(18, 22, 30, 215),
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(71, 85, 105, 130)),
        egui::StrokeKind::Inside,
    );
    if let Some(dot) = accent_dot {
        painter.circle_filled(
            egui::pos2(rect.left() + pad.x + 3.5, rect.center().y),
            3.5,
            dot,
        );
    }
    painter.galley(
        egui::pos2(rect.left() + pad.x + dot_space, rect.top() + pad.y),
        galley,
        colors::TEXT_PRIMARY,
    );
}
