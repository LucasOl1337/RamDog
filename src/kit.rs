//! Leaf UI foundation shared across RamDog views, `--gerenciador`, and addons:
//! palette, font/style setup, stateless locale-aware formatting, widgets, OS URL
//! openers, and the uniform `AddonAction` contract. Zero upward dependencies on `app`.

use egui::{Color32, RichText, Stroke, Vec2};

use crate::config::Locale;

pub const MB: u64 = 1024 * 1024;
pub const GB: u64 = 1024 * 1024 * 1024;
pub const ROW_R: f32 = 8.0;

/// Neutral dark libadwaita-inspired palette (window 1e1e1e, sidebar 242424, card 2b2b2b)
/// and GNOME blue accent. Category and RAM-heat colors stay semantic outside the accent.
pub const BG: Color32 = Color32::from_rgb(30, 30, 30);
pub const PANEL: Color32 = Color32::from_rgb(36, 36, 36);
pub const SURFACE: Color32 = Color32::from_rgb(43, 43, 43);
pub const SURFACE_HI: Color32 = Color32::from_rgb(54, 54, 54);
pub const LINE: Color32 = Color32::from_rgb(51, 51, 51);
pub const TEXT: Color32 = Color32::from_rgb(245, 245, 245);
pub const MUTED: Color32 = Color32::from_rgb(154, 154, 154);
pub const ACCENT: Color32 = Color32::from_rgb(53, 132, 228);
pub const ACCENT_BG: Color32 = Color32::from_rgb(45, 62, 84);
pub const ACCENT_FG: Color32 = Color32::from_rgb(120, 174, 237);
/// Green "holding" / orange "ramping" for STABILIZE (ported from TempHUD).
pub const THERM_STAB_BG: Color32 = Color32::from_rgb(10, 61, 50);
pub const THERM_STAB_FG: Color32 = Color32::from_rgb(105, 240, 174);
pub const THERM_WARN_BG: Color32 = Color32::from_rgb(74, 28, 11);
pub const THERM_WARN_FG: Color32 = Color32::from_rgb(255, 171, 145);

/// Uniform side-effect contract returned by every tool/addon view (`Boot`, `Drains`,
/// `Screens`, `Clean`, `Sweep`, `Heat`) and dispatched centrally by `App`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddonAction {
    Kill(Vec<u32>),
    Toast(String, bool),
    SaveCfg,
}

pub fn setup_fonts(ctx: &egui::Context) {
    use egui::{FontData, FontDefinitions, FontFamily};
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
    let fonts_dir = format!("{windir}\\Fonts\\");
    let mut defs = FontDefinitions::default();
    if let Ok(bytes) = std::fs::read(format!("{fonts_dir}segoeui.ttf")) {
        defs.font_data.insert(
            "segoeui".into(),
            std::sync::Arc::new(FontData::from_owned(bytes)),
        );
        defs.families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "segoeui".into());
    }
    if let Ok(bytes) = std::fs::read(format!("{fonts_dir}seguisym.ttf")) {
        defs.font_data.insert(
            "seguisym".into(),
            std::sync::Arc::new(FontData::from_owned(bytes)),
        );
        defs.families
            .entry(FontFamily::Proportional)
            .or_default()
            .push("seguisym".into());
        defs.families
            .entry(FontFamily::Monospace)
            .or_default()
            .push("seguisym".into());
    }
    if let Ok(bytes) = std::fs::read(format!("{fonts_dir}consola.ttf")) {
        defs.font_data.insert(
            "consolas".into(),
            std::sync::Arc::new(FontData::from_owned(bytes)),
        );
        defs.families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "consolas".into());
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(bytes) = std::fs::read("/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf") {
            defs.font_data.insert(
                "adwaita".into(),
                std::sync::Arc::new(FontData::from_owned(bytes)),
            );
            defs.families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "adwaita".into());
        }
        if let Ok(bytes) = std::fs::read("/usr/share/fonts/Adwaita/AdwaitaMono-Regular.ttf") {
            defs.font_data.insert(
                "adwaitamono".into(),
                std::sync::Arc::new(FontData::from_owned(bytes)),
            );
            defs.families
                .entry(FontFamily::Monospace)
                .or_default()
                .insert(0, "adwaitamono".into());
        }
    }
    ctx.set_fonts(defs);
}

pub fn setup_style(ctx: &egui::Context) {
    setup_fonts(ctx);
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = SURFACE;
    v.extreme_bg_color = BG;
    v.faint_bg_color = Color32::from_rgb(38, 38, 38);
    v.code_bg_color = SURFACE;
    v.override_text_color = Some(TEXT);
    v.hyperlink_color = ACCENT;
    v.window_stroke = Stroke::new(1.0_f32, LINE);
    v.window_corner_radius = 8.0.into();
    v.menu_corner_radius = 6.0.into();
    v.selection.bg_fill = ACCENT_BG;
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    v.widgets.noninteractive.bg_fill = PANEL;
    v.widgets.noninteractive.weak_bg_fill = PANEL;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, LINE);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.inactive.bg_fill = SURFACE_HI;
    v.widgets.inactive.weak_bg_fill = SURFACE_HI;
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(215, 215, 215));
    v.widgets.hovered.bg_fill = Color32::from_rgb(64, 64, 64);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(64, 64, 64);
    v.widgets.hovered.bg_stroke = Stroke::NONE;
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.widgets.active.bg_fill = ACCENT_BG;
    v.widgets.active.weak_bg_fill = ACCENT_BG;
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.widgets.open.bg_fill = SURFACE_HI;
    v.widgets.open.weak_bg_fill = SURFACE_HI;
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = 8.0.into();
    }
    v.striped = false;
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        use egui::{FontFamily, FontId, TextStyle};
        s.text_styles
            .insert(TextStyle::Body, FontId::new(13.0, FontFamily::Proportional));
        s.text_styles.insert(
            TextStyle::Button,
            FontId::new(13.0, FontFamily::Proportional),
        );
        s.text_styles.insert(
            TextStyle::Small,
            FontId::new(11.5, FontFamily::Proportional),
        );
        s.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(12.0, FontFamily::Monospace),
        );
        s.text_styles.insert(
            TextStyle::Heading,
            FontId::new(17.0, FontFamily::Proportional),
        );
        s.spacing.item_spacing = egui::vec2(8.0, 4.0);
        s.spacing.button_padding = egui::vec2(10.0, 4.0);
        s.spacing.menu_margin = egui::Margin::same(8);
        s.interaction.selectable_labels = false;
        s.interaction.tooltip_delay = 0.35;
        // RamDog is a live data panel, not an animated scene: zero-duration transitions
        // avoid extra GPU repaint bursts on Wayland/OpenGL during hover and scroll.
        s.animation_time = 0.0;
    });
}

/// Format a floating-point number with explicit locale separators:
/// Portuguese (`1.234,5`) or English (`1,234.5`).
pub fn fmt_num(v: f64, decimals: usize, locale: Locale) -> String {
    let (group, point) = match locale {
        Locale::English => (',', '.'),
        Locale::Portuguese => ('.', ','),
    };
    let s = format!("{:.*}", decimals, v);
    let (int, frac) = match s.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (s.as_str(), None),
    };
    let (sign, unsigned) = match int.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", int),
    };
    let mut out = String::with_capacity(s.len() + 4);
    out.push_str(sign);
    let digits: Vec<char> = unsigned.chars().collect();
    for (i, c) in digits.iter().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(group);
        }
        out.push(*c);
    }
    if let Some(f) = frac {
        out.push(point);
        out.push_str(f);
    }
    out
}

pub fn fmt_bytes(b: u64, locale: Locale) -> String {
    if b >= GB {
        format!("{} GB", fmt_num(b as f64 / GB as f64, 2, locale))
    } else {
        format!("{} MB", fmt_num(b as f64 / MB as f64, 1, locale))
    }
}

pub fn fmt_bytes_short(b: u64, locale: Locale) -> String {
    if b >= GB {
        format!("{} GB", fmt_num(b as f64 / GB as f64, 1, locale))
    } else {
        format!("{} MB", fmt_num(b as f64 / MB as f64, 0, locale))
    }
}

pub fn fmt_gb(b: u64, locale: Locale) -> String {
    format!("{} GB", fmt_num(b as f64 / GB as f64, 1, locale))
}

/// Variable-precision percentage: one decimal below 10%, integer at or above 10%.
pub fn fmt_pct(p: f32, locale: Locale) -> String {
    let decimals = if p < 10.0 { 1 } else { 0 };
    format!("{}%", fmt_num(p as f64, decimals, locale))
}

pub fn fmt_bps(bps: f64, locale: Locale) -> String {
    let b = bps.max(0.0) as u64;
    if b >= GB {
        format!("{} GB/s", fmt_num(b as f64 / GB as f64, 2, locale))
    } else if b >= MB {
        format!("{} MB/s", fmt_num(b as f64 / MB as f64, 1, locale))
    } else {
        format!("{} KB/s", fmt_num(b as f64 / 1024.0, 0, locale))
    }
}

pub fn fmt_age(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}min", secs / 60)
    } else if secs < 86400 {
        format!("{}h {}min", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}d {}h", secs / 86400, (secs % 86400) / 3600)
    }
}

/// Origin labels that start out in Portuguese during sampling and must render
/// in the interface locale.
pub fn launcher_label(label: String, locale: Locale) -> String {
    if locale == Locale::English {
        if label == "projeto" {
            return "project".into();
        }
        label.replace("desktop (navegador)", "desktop (browser)")
    } else {
        label
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn open_url(url: &str) {
    #[cfg(windows)]
    let _ = std::process::Command::new("cmd")
        .args(["/c", "start", "", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

pub fn open_in_explorer(path: &str) {
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer.exe")
        .arg(format!("/select,{path}"))
        .spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open")
        .args(["-R", path])
        .spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(dir) = std::path::Path::new(path).parent() {
            let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
        }
    }
}

/// Intro line for an addon view (the title already lives in the window header).
pub fn intro(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).color(MUTED).size(12.5)).wrap());
}

/// Pill-button toolbar row.
pub fn toolbar<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.spacing_mut().button_padding = Vec2::new(10.0, 5.0);
        add(ui)
    })
    .inner
}

pub fn button(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_owned()).size(12.5))
        .fill(SURFACE_HI)
        .stroke(Stroke::NONE)
        .corner_radius(ROW_R)
}

pub fn primary(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_owned()).size(12.5).color(TEXT))
        .fill(ACCENT_BG)
        .stroke(Stroke::new(1.0_f32, ACCENT.gamma_multiply(0.7)))
        .corner_radius(ROW_R)
}

pub fn danger(text: &str) -> egui::Button<'static> {
    egui::Button::new(
        RichText::new(text.to_owned())
            .size(12.5)
            .color(Color32::WHITE),
    )
    .fill(Color32::from_rgb(170, 50, 50))
    .stroke(Stroke::NONE)
    .corner_radius(ROW_R)
}

/// Boxed-list row: window background inset inside a card.
pub fn row<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(BG)
        .corner_radius(ROW_R)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().button_padding = Vec2::new(10.0, 4.0);
            add(ui)
        })
        .inner
}

/// Status pill badge tinted at 18% opacity.
pub fn badge(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.18))
        .corner_radius(999.0)
        .inner_margin(egui::Margin::symmetric(8, 1))
        .show(ui, |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            ui.label(RichText::new(text).size(11.0).color(color));
        })
        .response
}

/// Title + subtitle stacked in two lines, matching the process table rows.
pub fn two_lines(ui: &mut egui::Ui, title: impl Into<RichText>, sub: &str) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        ui.add(egui::Label::new(title.into().size(13.0)).truncate());
        if !sub.is_empty() {
            ui.add(egui::Label::new(RichText::new(sub).size(11.5).color(MUTED)).truncate());
        }
    });
}

/// Secondary muted label matching the rest of the UI.
pub fn muted(text: &str) -> RichText {
    RichText::new(text).size(11.5).color(MUTED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_is_stateless_and_follows_explicit_locale() {
        assert_eq!(fmt_num(1234.5, 1, Locale::Portuguese), "1.234,5");
        assert_eq!(fmt_num(1234.5, 1, Locale::English), "1,234.5");
        assert_eq!(fmt_num(-1234.5, 1, Locale::English), "-1,234.5");
        assert_eq!(fmt_num(999.0, 0, Locale::English), "999");

        assert_eq!(fmt_bytes(2 * GB + 512 * MB, Locale::Portuguese), "2,50 GB");
        assert_eq!(fmt_bytes(2 * GB + 512 * MB, Locale::English), "2.50 GB");
        assert_eq!(fmt_bytes_short(512 * MB, Locale::English), "512 MB");
        assert_eq!(fmt_bps(1536.0 * 1024.0, Locale::English), "1.5 MB/s");
        assert_eq!(fmt_age(45), "45s");
        assert_eq!(fmt_age(125), "2min");
        assert_eq!(fmt_age(3720), "1h 2min");
        assert_eq!(fmt_age(90000), "1d 1h");
    }

    #[test]
    fn launcher_label_translates_known_portuguese_tokens() {
        assert_eq!(launcher_label("projeto".into(), Locale::English), "project");
        assert_eq!(
            launcher_label("desktop (navegador)".into(), Locale::English),
            "desktop (browser)"
        );
        assert_eq!(
            launcher_label("projeto".into(), Locale::Portuguese),
            "projeto"
        );
    }
}
