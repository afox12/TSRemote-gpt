//! Window styling and local font fallback. No fonts are downloaded or bundled.

use std::path::Path;

use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle};

const CANVAS: Color32 = Color32::from_rgb(246, 248, 252);
const PANEL: Color32 = Color32::WHITE;
const SURFACE: Color32 = Color32::from_rgb(240, 244, 250);
const BORDER: Color32 = Color32::from_rgb(216, 225, 239);
const TEXT: Color32 = Color32::from_rgb(35, 51, 75);
const MUTED: Color32 = Color32::from_rgb(91, 106, 128);
const ACCENT: Color32 = Color32::from_rgb(41, 88, 193);

pub(crate) fn apply(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Light);
    ctx.set_global_style(slate_style());
    install_local_fonts(ctx);
}

fn slate_style() -> egui::Style {
    let mut style = egui::Style {
        text_styles: [
            (TextStyle::Heading, FontId::proportional(23.0)),
            (TextStyle::Body, FontId::proportional(15.0)),
            (TextStyle::Button, FontId::proportional(14.0)),
            (TextStyle::Small, FontId::proportional(12.5)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into(),
        ..Default::default()
    };
    style.spacing.item_spacing = egui::vec2(10.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.interact_size.y = 30.0;
    style.spacing.window_margin = egui::Margin::same(14);
    style.spacing.menu_margin = egui::Margin::same(10);
    style.spacing.combo_width = 160.0;
    style.spacing.tooltip_width = 380.0;
    style.spacing.icon_spacing = 7.0;
    style.spacing.scroll.bar_width = 10.0;
    style.spacing.scroll.handle_min_length = 28.0;

    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = CANVAS;
    visuals.window_fill = PANEL;
    visuals.window_stroke = Stroke::new(1.0, BORDER);
    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.menu_corner_radius = CornerRadius::same(8);
    visuals.faint_bg_color = PANEL;
    visuals.extreme_bg_color = Color32::from_rgb(232, 238, 247);
    visuals.text_edit_bg_color = Some(Color32::WHITE);
    visuals.code_bg_color = SURFACE;
    visuals.weak_text_color = Some(MUTED);
    visuals.hyperlink_color = ACCENT;
    visuals.warn_fg_color = Color32::from_rgb(151, 93, 13);
    visuals.error_fg_color = Color32::from_rgb(186, 48, 64);
    visuals.selection.bg_fill = Color32::from_rgb(221, 234, 255);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT);

    for widget in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widget.corner_radius = CornerRadius::same(6);
        widget.expansion = 0.0;
        widget.bg_stroke = Stroke::new(1.0, BORDER);
        widget.fg_stroke = Stroke::new(1.0, TEXT);
    }
    visuals.widgets.noninteractive.bg_fill = PANEL;
    visuals.widgets.noninteractive.weak_bg_fill = PANEL;
    visuals.widgets.inactive.bg_fill = SURFACE;
    visuals.widgets.inactive.weak_bg_fill = SURFACE;
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(227, 237, 253);
    visuals.widgets.hovered.weak_bg_fill = visuals.widgets.hovered.bg_fill;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.active.bg_fill = Color32::from_rgb(213, 229, 252);
    visuals.widgets.active.weak_bg_fill = visuals.widgets.active.bg_fill;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::from_rgb(30, 73, 164));
    visuals.widgets.open = visuals.widgets.hovered;
    style.visuals = visuals;
    style
}

fn install_local_fonts(ctx: &egui::Context) {
    let windows = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
    let directory = windows.join("Fonts");
    let mut fonts = egui::FontDefinitions::default();
    // Keep egui's bundled glyphs for symbols and as the fallback on systems
    // where a font is absent. Local system fonts are never copied to the package.
    if load_font(&mut fonts, &directory, "tsremote-segoe", &["segoeui.ttf"]) {
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "tsremote-segoe".to_owned());
    }
    if load_font(
        &mut fonts,
        &directory,
        "tsremote-cjk",
        &["msyh.ttc", "msyh.ttf", "simhei.ttf", "simsun.ttc"],
    ) {
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts
                .families
                .entry(family)
                .or_default()
                .push("tsremote-cjk".to_owned());
        }
    }
    ctx.set_fonts(fonts);
}

fn load_font(
    definitions: &mut egui::FontDefinitions,
    directory: &Path,
    name: &str,
    candidates: &[&str],
) -> bool {
    for candidate in candidates {
        if let Ok(data) = std::fs::read(directory.join(candidate)) {
            definitions
                .font_data
                .insert(name.to_owned(), egui::FontData::from_owned(data).into());
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(color: Color32) -> f32 {
        let linear = |byte: u8| {
            let value = f32::from(byte) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(color.r()) + 0.7152 * linear(color.g()) + 0.0722 * linear(color.b())
    }

    fn contrast(a: Color32, b: Color32) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn ordinary_and_muted_text_remain_legible_on_light_surfaces() {
        let style = slate_style();
        let visuals = &style.visuals;
        assert!(!visuals.dark_mode);
        for background in [
            visuals.panel_fill,
            visuals.window_fill,
            visuals.widgets.inactive.bg_fill,
            visuals.widgets.hovered.bg_fill,
            visuals.text_edit_bg_color.unwrap(),
        ] {
            assert!(contrast(visuals.text_color(), background) >= 7.0);
            assert!(contrast(visuals.weak_text_color(), background) >= 4.5);
            assert!(contrast(visuals.hyperlink_color, background) >= 4.5);
        }
        assert!(contrast(visuals.selection.stroke.color, visuals.selection.bg_fill) >= 4.5);
    }

    #[test]
    fn keyboard_focus_and_controls_have_a_distinct_accessible_state() {
        let style = slate_style();
        assert!(style.spacing.interact_size.y >= 28.0);
        assert!(
            style.text_styles[&TextStyle::Heading].size > style.text_styles[&TextStyle::Body].size
        );
        let widgets = &style.visuals.widgets;
        assert!(contrast(widgets.active.fg_stroke.color, widgets.active.bg_fill) >= 4.5);
        assert_ne!(
            widgets.active.bg_stroke.color,
            widgets.inactive.bg_stroke.color
        );
    }
}
