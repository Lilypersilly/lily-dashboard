#![allow(dead_code)]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use iced::widget::{button, container, progress_bar, scrollable, slider, text_input, toggler};
use iced::{border, font, Background, Border, Color, Font, Shadow, Theme};
use serde::{Deserialize, Serialize};

use super::css::{with_alpha, CssPalette, CssShadow, ResolvedCssStyle, StyleSheet, WidgetState};
use super::frame::{FrameStyle, PerSideBorders, SideBorder};
use super::motion::{clamp_alpha, darken_color, lerp_color, scale_color_alpha};
use crate::core::config::{self, AppConfig};
use crate::core::themes;
use crate::shader::{
    active_shader_style_key, resolve_active_grade, translate_glsl_fragment_to_wgsl,
    ColorGradeMatrix, CompiledShader,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonVariant {
    Tonal,
    Outlined,
    Pill,
    Solid,
    Neon,
    Ghost,
}

impl ButtonVariant {
    pub fn from_style_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "outlined" => Self::Outlined,
            "pill" => Self::Pill,
            "solid" => Self::Solid,
            "neon" => Self::Neon,
            "ghost" => Self::Ghost,
            _ => Self::Tonal,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemePalette {
    pub key: String,
    pub name: String,
    pub bg_main: String,
    pub bg_pill: String,
    pub bg_recessed: String,
    pub bg_contrast: String,
    pub fg_main: String,
    pub fg_muted: String,
    pub accent: String,
    pub magenta: String,
    pub selection: String,
}

impl Default for ThemePalette {
    fn default() -> Self {
        Self {
            key: "marshmallow".to_string(),
            name: "Marshmallow".to_string(),
            bg_main: "#1c161e".to_string(),
            bg_pill: "#2a202d".to_string(),
            bg_recessed: "#140f16".to_string(),
            bg_contrast: "#110d13".to_string(),
            fg_main: "#fee4ff".to_string(),
            fg_muted: "#b99ec0".to_string(),
            accent: "#e975ca".to_string(),
            magenta: "#ffc2ff".to_string(),
            selection: "#bf40a1".to_string(),
        }
    }
}

impl ThemePalette {
    pub fn from_config(cfg: &AppConfig) -> Self {
        let map = config::resolve_theme_colors(cfg);
        let get = |k: &str, fb: &str| {
            map.get(k)
                .map(|s| {
                    let t = s.trim();
                    if t.starts_with('#') {
                        t.to_string()
                    } else {
                        format!("#{}", t)
                    }
                })
                .unwrap_or_else(|| fb.to_string())
        };

        let all = themes::list_all_themes();
        let name = if cfg.theme_preset == "auto" {
            "Auto (System)".to_string()
        } else if let Some(found) = all.iter().find(|t| t.key == cfg.theme_preset) {
            found.name.clone()
        } else {
            cfg.theme_preset.clone()
        };

        Self {
            key: cfg.theme_preset.clone(),
            name,
            bg_main: get("bg_main", "#1c161e"),
            bg_pill: get("bg_pill", "#2a202d"),
            bg_recessed: get("bg_recessed", "#140f16"),
            bg_contrast: get("bg_contrast", "#110d13"),
            fg_main: get("fg_main", "#fee4ff"),
            fg_muted: get("fg_muted", "#b99ec0"),
            accent: get("accent", "#e975ca"),
            magenta: get("magenta", "#ffc2ff"),
            selection: get("selection", "#bf40a1"),
        }
    }

    pub fn parse_hex(raw: &str, alpha: f32) -> Color {
        let clean: String = raw
            .trim()
            .trim_start_matches('#')
            .chars()
            .filter(|c| c.is_ascii_hexdigit())
            .take(6)
            .collect();
        if clean.len() == 6 {
            if let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&clean[0..2], 16),
                u8::from_str_radix(&clean[2..4], 16),
                u8::from_str_radix(&clean[4..6], 16),
            ) {
                return Color::from_rgba8(r, g, b, alpha.clamp(0.0, 1.0));
            }
        }
        Color::from_rgba8(28, 22, 30, alpha.clamp(0.0, 1.0))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StylePackageSummary {
    pub key: String,
    pub name: String,
    pub dir: PathBuf,
    pub has_sounds: bool,
    pub has_layout: bool,
    pub has_shaders: bool,
    pub shader_count: usize,
    pub has_backdrop_wgsl: bool,
    pub has_overlay_wgsl: bool,
    pub has_backdrop_frag: bool,
    pub has_overlay_frag: bool,
    pub has_grade_conf: bool,
    pub is_stock: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StyleTokens {
    pub style_key: String,
    pub style_name: String,
    pub style_dir: Option<PathBuf>,
    pub palette: ThemePalette,
    pub panel_radius: f32,
    pub card_radius: f32,
    pub button_radius: f32,
    pub rounding_scale: f32,
    pub border_width: f32,
    pub surface_alpha: f32,
    pub button_variant: ButtonVariant,
    pub css: Arc<StyleSheet>,
    pub css_source_label: String,
    pub active_shader_key: Option<String>,
    pub backdrop_shader: Option<CompiledShader>,
    pub overlay_shader: Option<CompiledShader>,
    pub shader_source_label: String,
    pub overlay_source_label: String,
    pub backdrop_shader_error: Option<String>,
    pub overlay_shader_error: Option<String>,
    pub grade: ColorGradeMatrix,
    pub grade_error: Option<String>,
    pub font_scale: f32,
    pub ui_font: String,
    pub mono_font: String,
}

pub fn list_themes() -> Vec<ThemePalette> {
    themes::list_all_themes()
        .into_iter()
        .map(|t| ThemePalette {
            key: t.key,
            name: t.name,
            bg_main: format!("#{}", t.bg_main),
            bg_pill: format!("#{}", t.bg_pill),
            bg_recessed: format!("#{}", t.bg_recessed),
            bg_contrast: format!("#{}", t.bg_contrast),
            fg_main: format!("#{}", t.fg_main),
            fg_muted: format!("#{}", t.fg_muted),
            accent: format!("#{}", t.accent),
            magenta: format!("#{}", t.magenta),
            selection: format!("#{}", t.selection),
        })
        .collect()
}

pub fn list_style_packages() -> Vec<StylePackageSummary> {
    config::list_styles()
        .into_iter()
        .map(|s| {
            let has_backdrop_wgsl = config::style_backdrop_wgsl_path(&s.key).is_some();
            let has_overlay_wgsl = config::style_overlay_wgsl_path(&s.key).is_some();
            let has_backdrop_frag = config::style_backdrop_shader_path(&s.key).is_some();
            let has_overlay_frag = config::style_overlay_shader_path(&s.key).is_some();
            let has_grade_conf = config::style_grade_conf_path(&s.key).is_some();
            StylePackageSummary {
                key: s.key,
                name: s.name,
                dir: s.dir,
                has_sounds: s.sound_count > 0,
                has_layout: s.has_layout,
                has_shaders: s.has_shaders,
                shader_count: s.shader_count,
                has_backdrop_wgsl,
                has_overlay_wgsl,
                has_backdrop_frag,
                has_overlay_frag,
                has_grade_conf,
                is_stock: s.is_stock,
            }
        })
        .collect()
}

#[derive(Deserialize, Default)]
struct StyleTokenFile {
    panel_radius: Option<f32>,
    card_radius: Option<f32>,
    button_radius: Option<f32>,
    border_width: Option<f32>,
    surface_alpha: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StylePackPreview {
    pub idle: FrameStyle,
    pub hover: FrameStyle,
    pub pressed: FrameStyle,
    pub active_idle: FrameStyle,
    pub active_hover: FrameStyle,
    pub active_pressed: FrameStyle,
    pub font_weight: font::Weight,
    pub active_font_weight: font::Weight,
}

fn css_palette_and_grade(
    cfg: &AppConfig,
) -> (ThemePalette, ColorGradeMatrix, Option<String>, CssPalette, f32) {
    let palette = ThemePalette::from_config(cfg);
    let (grade, grade_error) = resolve_active_grade(cfg);
    let css_palette = CssPalette {
        bg_main: grade.apply_color(ThemePalette::parse_hex(&palette.bg_main, 1.0)),
        bg_pill: grade.apply_color(ThemePalette::parse_hex(&palette.bg_pill, 1.0)),
        bg_recessed: grade.apply_color(ThemePalette::parse_hex(&palette.bg_recessed, 1.0)),
        bg_contrast: grade.apply_color(ThemePalette::parse_hex(&palette.bg_contrast, 1.0)),
        fg_main: grade.apply_color(ThemePalette::parse_hex(&palette.fg_main, 1.0)),
        fg_muted: grade.apply_color(ThemePalette::parse_hex(&palette.fg_muted, 1.0)),
        accent: grade.apply_color(ThemePalette::parse_hex(&palette.accent, 1.0)),
        accent2: grade.apply_color(ThemePalette::parse_hex(&palette.magenta, 1.0)),
        selection: grade.apply_color(ThemePalette::parse_hex(&palette.selection, 1.0)),
    };
    let r_scale = (cfg.hyprland.rounding_scale as f32).clamp(0.0, 1.0);
    (palette, grade, grade_error, css_palette, r_scale)
}

pub fn css_palette_from_config(cfg: &AppConfig) -> (CssPalette, f32) {
    let (_, _, _, css_palette, r_scale) = css_palette_and_grade(cfg);
    (css_palette, r_scale)
}

#[inline]
fn srgb_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
fn srgb_lerp(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color::from_rgba(
        a.r + (b.r - a.r) * t,
        a.g + (b.g - a.g) * t,
        a.b + (b.b - a.b) * t,
        a.a + (b.a - a.a) * t,
    )
}

#[inline]
fn relative_luminance(c: Color) -> f32 {
    0.2126 * srgb_to_linear(c.r) + 0.7152 * srgb_to_linear(c.g) + 0.0722 * srgb_to_linear(c.b)
}

#[inline]
fn contrast_ratio(a: Color, b: Color) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Computes an `(r, g, b, a)` color for wgpu's linear-space alpha blending over `bg`
/// so the resulting composited sRGB pixel matches GTK4's sRGB-space blend `lerp(bg, fg, srgb_alpha)`.
pub fn srgb_tint_for_linear_blend(bg: Color, fg: Color, srgb_alpha: f32) -> Color {
    let a = srgb_alpha.clamp(0.0, 1.0);
    if a <= 0.001 {
        return Color::TRANSPARENT;
    }
    if a >= 0.999 {
        return Color { a: 1.0, ..fg };
    }
    let t_srgb = [
        bg.r * (1.0 - a) + fg.r * a,
        bg.g * (1.0 - a) + fg.g * a,
        bg.b * (1.0 - a) + fg.b * a,
    ];
    let t_lin = [
        srgb_to_linear(t_srgb[0]),
        srgb_to_linear(t_srgb[1]),
        srgb_to_linear(t_srgb[2]),
    ];
    let d_lin = [
        srgb_to_linear(bg.r),
        srgb_to_linear(bg.g),
        srgb_to_linear(bg.b),
    ];

    let mut a_eff = a;
    for i in 0..3 {
        if t_lin[i] < d_lin[i] && d_lin[i] > 1e-6 {
            a_eff = a_eff.max((d_lin[i] - t_lin[i]) / d_lin[i]);
        } else if t_lin[i] > d_lin[i] && (1.0 - d_lin[i]) > 1e-6 {
            a_eff = a_eff.max((t_lin[i] - d_lin[i]) / (1.0 - d_lin[i]));
        }
    }
    let a_eff = a_eff.clamp(0.001, 1.0);
    let c_lin = [
        (d_lin[0] + (t_lin[0] - d_lin[0]) / a_eff).clamp(0.0, 1.0),
        (d_lin[1] + (t_lin[1] - d_lin[1]) / a_eff).clamp(0.0, 1.0),
        (d_lin[2] + (t_lin[2] - d_lin[2]) / a_eff).clamp(0.0, 1.0),
    ];
    Color::from_rgba(
        linear_to_srgb(c_lin[0]),
        linear_to_srgb(c_lin[1]),
        linear_to_srgb(c_lin[2]),
        a_eff,
    )
}

fn contrast_fg_against_palette(
    bg: Color,
    fg_main: Color,
    bg_contrast: Color,
) -> Color {
    for cand in [fg_main, bg_contrast] {
        if contrast_ratio(cand, bg) >= 4.5 {
            return cand;
        }
    }
    [
        fg_main,
        bg_contrast,
        Color::WHITE,
        Color::from_rgb8(0x11, 0x0d, 0x13),
    ]
    .into_iter()
    .max_by(|a, b| {
        contrast_ratio(*a, bg)
            .partial_cmp(&contrast_ratio(*b, bg))
            .unwrap_or(std::cmp::Ordering::Equal)
    })
    .unwrap_or(Color::WHITE)
}

fn contrast_accent2_against_palette(
    bg: Color,
    accent2: Color,
    fg_main: Color,
    bg_contrast: Color,
) -> Color {
    if contrast_ratio(accent2, bg) >= 6.0 {
        return accent2;
    }
    let target = contrast_fg_against_palette(bg, fg_main, bg_contrast);
    for step in 1..=20 {
        let t = (step as f32) * 0.05;
        let cand = srgb_lerp(accent2, target, t);
        if contrast_ratio(cand, bg) >= 6.0 {
            return cand;
        }
    }
    target
}

fn compensate_frame_css_bg(frame: &mut FrameStyle, css: &ResolvedCssStyle, ref_bg: Color) {
    if css.background_gradient.is_none() && css.background_color.is_some() {
        if let Some(Background::Color(c)) = frame.background {
            if c.a > 0.001 && c.a < 0.999 {
                frame.background = Some(Background::Color(srgb_tint_for_linear_blend(
                    ref_bg, c, c.a,
                )));
            }
        }
    }
}

fn resolved_css_has_visuals(css: &ResolvedCssStyle) -> bool {
    css.background_color.is_some()
        || css.background_gradient.is_some()
        || css.background_image_path.is_some()
        || css.color.is_some()
        || css.border_top.is_some()
        || css.border_right.is_some()
        || css.border_bottom.is_some()
        || css.border_left.is_some()
        || css.border_radius.is_some()
        || css.shadows.is_some()
}

pub fn build_style_pack_preview(
    palette: &CssPalette,
    rounding_scale: f32,
    style_key: &str,
    is_stock: bool,
    style_dir: Option<&Path>,
    raw_css: &str,
) -> StylePackPreview {
    let sheet = StyleSheet::parse(raw_css, palette, style_dir);
    let preserve_pill = rounding_scale > 0.01;
    let r_md = (7.0 * rounding_scale).clamp(0.0, 16.0);
    let r_chk = (5.0 * rounding_scale).clamp(0.0, 10.0);
    let ref_bg = palette.bg_recessed;

    let mut base_r = r_md;
    if let Some(dir) = style_dir {
        let token_path = dir.join("tokens.json");
        if let Ok(raw) = fs::read_to_string(&token_path) {
            if let Ok(parsed) = serde_json::from_str::<StyleTokenFile>(&raw) {
                if let Some(r) = parsed.button_radius {
                    base_r = if r >= 900.0 && preserve_pill {
                        999.0
                    } else {
                        (r * rounding_scale).clamp(0.0, 20.0)
                    };
                }
            }
        }
    }

    let active_preview_fg = contrast_accent2_against_palette(
        srgb_lerp(ref_bg, palette.accent, 0.24),
        palette.accent2,
        palette.fg_main,
        palette.bg_contrast,
    );
    let mut idle = FrameStyle {
        background: Some(Background::Color(srgb_tint_for_linear_blend(
            ref_bg,
            palette.fg_main,
            0.08,
        ))),
        text_color: Some(palette.fg_main),
        borders: PerSideBorders::default(),
        radius: border::Radius::from(base_r),
        ..FrameStyle::default()
    };
    let mut hover = FrameStyle {
        background: Some(Background::Color(srgb_tint_for_linear_blend(
            ref_bg,
            palette.fg_main,
            0.15,
        ))),
        ..idle.clone()
    };
    let mut pressed = FrameStyle {
        background: Some(Background::Color(srgb_tint_for_linear_blend(
            ref_bg,
            palette.accent,
            0.24,
        ))),
        text_color: Some(active_preview_fg),
        ..idle.clone()
    };

    let mut active_idle = FrameStyle {
        background: Some(Background::Color(srgb_tint_for_linear_blend(
            ref_bg,
            palette.accent,
            0.24,
        ))),
        text_color: Some(active_preview_fg),
        borders: PerSideBorders::default(),
        radius: border::Radius::from(base_r),
        ..FrameStyle::default()
    };
    let mut active_hover = FrameStyle {
        background: Some(Background::Color(srgb_tint_for_linear_blend(
            ref_bg,
            palette.accent,
            0.38,
        ))),
        ..active_idle.clone()
    };
    let mut active_pressed = active_hover.clone();

    let active_state = WidgetState {
        active: true,
        ..WidgetState::default()
    };
    let active_hover_state = WidgetState {
        active: true,
        hover: true,
        ..WidgetState::default()
    };
    let hover_state = WidgetState {
        hover: true,
        ..WidgetState::default()
    };

    let mut font_weight = font::Weight::Normal;
    let mut active_font_weight = font::Weight::Bold;

    let key_lower = style_key.trim().to_ascii_lowercase();
    if !is_stock {
        let mut idle_css = sheet.resolve_interactive(&["plan-fmt-btn"], active_state);
        let mut hover_css = sheet.resolve_interactive(&["plan-fmt-btn"], active_hover_state);
        if !resolved_css_has_visuals(&idle_css) {
            idle_css = sheet.resolve_interactive(&["primary-btn"], active_state);
            hover_css = sheet.resolve_interactive(&["primary-btn"], active_hover_state);
        }
        idle.apply_css(&idle_css, rounding_scale, preserve_pill);
        compensate_frame_css_bg(&mut idle, &idle_css, ref_bg);
        hover.apply_css(&hover_css, rounding_scale, preserve_pill);
        compensate_frame_css_bg(&mut hover, &hover_css, ref_bg);
        pressed.apply_css(&hover_css, rounding_scale, preserve_pill);
        compensate_frame_css_bg(&mut pressed, &hover_css, ref_bg);
        active_idle.apply_css(&idle_css, rounding_scale, preserve_pill);
        compensate_frame_css_bg(&mut active_idle, &idle_css, ref_bg);
        active_hover.apply_css(&hover_css, rounding_scale, preserve_pill);
        compensate_frame_css_bg(&mut active_hover, &hover_css, ref_bg);
        active_pressed.apply_css(&hover_css, rounding_scale, preserve_pill);
        compensate_frame_css_bg(&mut active_pressed, &hover_css, ref_bg);
        if let Some(w) = idle_css.font_weight {
            font_weight = w;
            active_font_weight = w;
        }
    } else {
        match key_lower.as_str() {
            "solid" => {
                let solid_css = sheet.resolve_interactive(&["plan-fmt-btn"], active_state);
                let solid_hover_css =
                    sheet.resolve_interactive(&["plan-fmt-btn"], active_hover_state);
                idle.apply_css(&solid_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut idle, &solid_css, ref_bg);
                hover.apply_css(&solid_hover_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut hover, &solid_hover_css, ref_bg);
                pressed.apply_css(&solid_hover_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut pressed, &solid_hover_css, ref_bg);
                active_idle.apply_css(&solid_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut active_idle, &solid_css, ref_bg);
                active_hover.apply_css(&solid_hover_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut active_hover, &solid_hover_css, ref_bg);
                active_pressed.apply_css(&solid_hover_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut active_pressed, &solid_hover_css, ref_bg);
                if hover.background == idle.background {
                    hover.background = Some(Background::Color(palette.accent));
                    active_hover.background = Some(Background::Color(palette.accent));
                }
                if let Some(w) = solid_css.font_weight {
                    font_weight = w;
                    active_font_weight = w;
                }
            }
            "neon" => {
                let neon_idle_css = sheet.resolve_interactive(&["plan-fmt-btn"], hover_state);
                let neon_active_css = sheet.resolve_interactive(&["plan-fmt-btn"], active_state);
                let neon_active_hover_css =
                    sheet.resolve_interactive(&["plan-fmt-btn"], active_hover_state);
                idle.apply_css(&neon_idle_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut idle, &neon_idle_css, ref_bg);
                idle.text_color = Some(neon_idle_css.color.unwrap_or(palette.accent2));
                hover.apply_css(&neon_active_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut hover, &neon_active_css, ref_bg);
                hover.text_color = Some(neon_active_css.color.unwrap_or(palette.accent2));
                pressed.apply_css(&neon_active_hover_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut pressed, &neon_active_hover_css, ref_bg);
                pressed.text_color =
                    Some(neon_active_hover_css.color.unwrap_or(palette.accent2));

                active_idle.apply_css(&neon_active_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut active_idle, &neon_active_css, ref_bg);
                active_idle.text_color = Some(neon_active_css.color.unwrap_or(palette.accent2));
                active_hover.apply_css(&neon_active_hover_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut active_hover, &neon_active_hover_css, ref_bg);
                active_hover.text_color =
                    Some(neon_active_hover_css.color.unwrap_or(palette.accent2));
                active_pressed.apply_css(&neon_active_hover_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut active_pressed, &neon_active_hover_css, ref_bg);
                active_pressed.text_color =
                    Some(neon_active_hover_css.color.unwrap_or(palette.accent2));

                font_weight = neon_idle_css.font_weight.unwrap_or(font::Weight::Normal);
                active_font_weight = neon_active_css.font_weight.unwrap_or(font::Weight::Bold);
            }
            "ghost" => {
                let ghost_radius = border::Radius {
                    top_left: r_chk,
                    top_right: r_chk,
                    bottom_right: 2.0,
                    bottom_left: 2.0,
                };
                let ghost_border = PerSideBorders {
                    bottom: SideBorder {
                        width: 2.0,
                        color: with_alpha(palette.accent, 0.55),
                    },
                    ..PerSideBorders::default()
                };
                idle = FrameStyle {
                    background: None,
                    text_color: Some(palette.fg_main),
                    borders: ghost_border,
                    radius: ghost_radius,
                    ..FrameStyle::default()
                };
                hover = FrameStyle {
                    background: Some(Background::Color(srgb_tint_for_linear_blend(
                        ref_bg,
                        palette.fg_main,
                        0.08,
                    ))),
                    ..idle.clone()
                };
                let ghost_active_css = sheet.resolve_interactive(&["plan-fmt-btn"], active_state);
                let ghost_active_hover_css =
                    sheet.resolve_interactive(&["plan-fmt-btn"], active_hover_state);
                pressed.apply_css(&ghost_active_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut pressed, &ghost_active_css, ref_bg);
                pressed.text_color = Some(ghost_active_css.color.unwrap_or(palette.accent2));

                active_idle.apply_css(&ghost_active_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut active_idle, &ghost_active_css, ref_bg);
                active_idle.text_color = Some(ghost_active_css.color.unwrap_or(palette.accent2));
                active_hover.apply_css(&ghost_active_hover_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut active_hover, &ghost_active_hover_css, ref_bg);
                active_hover.text_color =
                    Some(ghost_active_hover_css.color.unwrap_or(palette.accent2));
                active_pressed.apply_css(&ghost_active_hover_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut active_pressed, &ghost_active_hover_css, ref_bg);
                active_pressed.text_color =
                    Some(ghost_active_hover_css.color.unwrap_or(palette.accent2));

                active_font_weight = ghost_active_css.font_weight.unwrap_or(font::Weight::Bold);
            }
            _ => {
                // tonal, outlined, pill
                let idle_css =
                    sheet.resolve_interactive(&["plan-fmt-btn"], WidgetState::default());
                let hover_css = sheet.resolve_interactive(&["plan-fmt-btn"], hover_state);
                let active_css = sheet.resolve_interactive(&["plan-fmt-btn"], active_state);
                let active_hover_css =
                    sheet.resolve_interactive(&["plan-fmt-btn"], active_hover_state);
                idle.apply_css(&idle_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut idle, &idle_css, ref_bg);
                hover.apply_css(&hover_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut hover, &hover_css, ref_bg);
                pressed.apply_css(&active_hover_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut pressed, &active_hover_css, ref_bg);
                active_idle.apply_css(&active_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut active_idle, &active_css, ref_bg);
                active_hover.apply_css(&active_hover_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut active_hover, &active_hover_css, ref_bg);
                active_pressed.apply_css(&active_hover_css, rounding_scale, preserve_pill);
                compensate_frame_css_bg(&mut active_pressed, &active_hover_css, ref_bg);
                if key_lower == "pill" && !preserve_pill {
                    let zero = border::Radius::from(0.0);
                    idle.radius = zero;
                    hover.radius = zero;
                    pressed.radius = zero;
                    active_idle.radius = zero;
                    active_hover.radius = zero;
                    active_pressed.radius = zero;
                }
                font_weight = idle_css.font_weight.unwrap_or(font::Weight::Normal);
                active_font_weight = active_css.font_weight.unwrap_or(font::Weight::Bold);
            }
        }
    }

    StylePackPreview {
        idle,
        hover,
        pressed,
        active_idle,
        active_hover,
        active_pressed,
        font_weight,
        active_font_weight,
    }
}

pub fn build_style_pack_previews_from_config(
    cfg: &AppConfig,
    packages: &[config::StylePackageInfo],
) -> HashMap<String, StylePackPreview> {
    let (palette, rounding_scale) = css_palette_from_config(cfg);
    let mut out = HashMap::with_capacity(packages.len());
    for pkg in packages {
        let raw_css = config::load_css_theme_source(&pkg.key);
        let style_dir = pkg.dir.is_dir().then_some(pkg.dir.as_path());
        out.insert(
            pkg.key.clone(),
            build_style_pack_preview(
                &palette,
                rounding_scale,
                &pkg.key,
                pkg.is_stock,
                style_dir,
                &raw_css,
            ),
        );
    }
    out
}

pub fn resolve_tokens_from_config(cfg: &AppConfig) -> StyleTokens {
    let style_key = cfg.button_style.trim();
    let style_key = if style_key.is_empty() {
        "tonal"
    } else {
        style_key
    };
    let (palette, grade, grade_error, css_palette, r_scale) = css_palette_and_grade(cfg);
    let variant = ButtonVariant::from_style_key(style_key);
    let packages = list_style_packages();
    let pkg = packages.iter().find(|p| p.key == style_key);

    let (mut panel_radius, mut card_radius, mut button_radius, mut border_width) =
        match variant {
            ButtonVariant::Tonal => (16.0, 12.0, 7.0, 1.5),
            ButtonVariant::Outlined => (16.0, 12.0, 7.0, 1.5),
            ButtonVariant::Pill => (16.0, 12.0, 999.0, 1.5),
            ButtonVariant::Solid => (14.0, 10.0, 7.0, 1.5),
            ButtonVariant::Neon => (16.0, 12.0, 7.0, 1.8),
            ButtonVariant::Ghost => (16.0, 12.0, 7.0, 1.0),
        };

    let mut style_dir = None;
    let style_name = pkg
        .map(|p| p.name.clone())
        .unwrap_or_else(|| title_case(style_key));

    if let Some(pkg) = pkg {
        if pkg.dir.is_dir() {
            style_dir = Some(pkg.dir.clone());
            let token_path = pkg.dir.join("tokens.json");
            if let Ok(raw) = fs::read_to_string(&token_path) {
                if let Ok(parsed) = serde_json::from_str::<StyleTokenFile>(&raw) {
                    if let Some(r) = parsed.panel_radius {
                        panel_radius = r;
                    }
                    if let Some(r) = parsed.card_radius {
                        card_radius = r;
                    }
                    if let Some(r) = parsed.button_radius {
                        button_radius = r;
                    }
                    if let Some(b) = parsed.border_width {
                        border_width = b;
                    }
                }
            }
        }
    }

    let css_path = config::style_css_path(style_key);
    let (css, css_source_label) = match fs::read_to_string(&css_path) {
        Ok(raw) => {
            let parsed = StyleSheet::parse(&raw, &css_palette, style_dir.as_deref());
            let label = format!(
                "{} ({} rules)",
                css_path.display(),
                parsed.rule_count()
            );
            (Arc::new(parsed), label)
        }
        Err(_) => (
            Arc::new(StyleSheet::empty(&css_palette)),
            "built-in defaults".to_string(),
        ),
    };

    let panel_css = css.resolve(&["dash-box", "layout-block"], WidgetState::default());
    if let Some(r) = panel_css.border_radius {
        panel_radius = r.top_left;
    }
    let card_css = css.resolve(&["sys-card"], WidgetState::default());
    if let Some(r) = card_css.border_radius {
        card_radius = r.top_left;
    }
    let btn_css = css.resolve(&["plan-fmt-btn", "primary-btn", "sidebar-nav-btn"], WidgetState::default());
    if let Some(r) = btn_css.border_radius {
        button_radius = r.top_left.clamp(0.0, 999.0);
    }

    // Apply Hyprland config opacity & rounding scale consistently with GTK4
    let surface_alpha = (cfg.hyprland.glass_opacity as f32).clamp(0.30, 1.0);
    panel_radius = (panel_radius * r_scale).clamp(0.0, 28.0);
    card_radius = (card_radius * r_scale).clamp(0.0, 24.0);
    if variant != ButtonVariant::Pill && button_radius < 900.0 {
        button_radius = (button_radius * r_scale).clamp(0.0, 20.0);
    }

    let font_scale = (cfg.font_scale as f32).clamp(0.75, 1.50);
    let ui_font = config::resolved_ui_font_name(cfg);
    let mono_font = if cfg.mono_font.trim().is_empty() {
        "MesloLGL Nerd Font".to_string()
    } else {
        cfg.mono_font.trim().replace('\'', "")
    };

    let shader_key = active_shader_style_key(cfg);
    let (backdrop_shader, shader_source_label, backdrop_shader_error) = match shader_key.as_deref()
    {
        Some(sk) => resolve_shader_layer(
            config::style_backdrop_wgsl_path(sk),
            config::style_backdrop_shader_path(sk),
            "Built-in Aurora Grid",
        ),
        None => (None, "none (unlinked)".to_string(), None),
    };
    let (overlay_shader, overlay_source_label, overlay_shader_error) = match shader_key.as_deref() {
        Some(sk) => resolve_shader_layer(
            config::style_overlay_wgsl_path(sk),
            config::style_overlay_shader_path(sk),
            "none",
        ),
        None => (None, "none".to_string(), None),
    };

    StyleTokens {
        style_key: style_key.to_string(),
        style_name,
        style_dir,
        palette,
        panel_radius,
        card_radius,
        button_radius,
        rounding_scale: r_scale,
        border_width,
        surface_alpha,
        button_variant: variant,
        css,
        css_source_label,
        active_shader_key: shader_key,
        backdrop_shader,
        overlay_shader,
        shader_source_label,
        overlay_source_label,
        backdrop_shader_error,
        overlay_shader_error,
        grade,
        grade_error,
        font_scale,
        ui_font,
        mono_font,
    }
}

pub fn intern_font_name(name: &str) -> &'static str {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("Josefin Sans") {
        return "Josefin Sans";
    }
    if trimmed.eq_ignore_ascii_case("MesloLGL Nerd Font") {
        return "MesloLGL Nerd Font";
    }
    static INTERNED: OnceLock<RwLock<HashMap<String, &'static str>>> = OnceLock::new();
    let map = INTERNED.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(guard) = map.read() {
        if let Some(&existing) = guard.get(trimmed) {
            return existing;
        }
    }
    if let Ok(mut guard) = map.write() {
        if let Some(&existing) = guard.get(trimmed) {
            return existing;
        }
        let leaked: &'static str = Box::leak(trimmed.to_string().into_boxed_str());
        guard.insert(trimmed.to_string(), leaked);
        return leaked;
    }
    "Josefin Sans"
}

pub fn font_for_family(name: &str) -> Font {
    Font::with_name(intern_font_name(name))
}

fn resolve_shader_layer(
    wgsl_path: Option<PathBuf>,
    frag_path: Option<PathBuf>,
    default_label: &str,
) -> (Option<CompiledShader>, String, Option<String>) {
    if let Some(wp) = wgsl_path {
        match fs::read_to_string(&wp) {
            Ok(src) => {
                return (
                    Some(CompiledShader::Wgsl(Arc::from(src))),
                    format!("{} (WGSL)", wp.display()),
                    None,
                );
            }
            Err(err) => {
                return (
                    None,
                    format!("{} (fallback from {})", default_label, wp.display()),
                    Some(format!("Failed reading {}: {}", wp.display(), err)),
                );
            }
        }
    }
    if let Some(fp) = frag_path {
        match fs::read_to_string(&fp) {
            Ok(raw) => match translate_glsl_fragment_to_wgsl(&raw) {
                Ok(wgsl) => {
                    return (
                        Some(CompiledShader::GlslTranslatedWgsl(Arc::from(wgsl))),
                        format!("{} (GLSL -> WGSL)", fp.display()),
                        None,
                    );
                }
                Err(err) => {
                    return (
                        None,
                        format!("{} (fallback from {})", default_label, fp.display()),
                        Some(err),
                    );
                }
            },
            Err(err) => {
                return (
                    None,
                    format!("{} (fallback from {})", default_label, fp.display()),
                    Some(format!("Failed reading {}: {}", fp.display(), err)),
                );
            }
        }
    }
    (None, default_label.to_string(), None)
}

fn title_case(s: &str) -> String {
    s.split(['_', '-'])
        .filter(|p| !p.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn extract_css_px(css: &str, key: &str) -> Option<f32> {
    for line in css.lines() {
        let lower = line.trim().to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix(key) {
            if let Some(px_pos) = rest.find("px") {
                if let Ok(val) = rest[..px_pos].trim().parse::<f32>() {
                    return Some(val);
                }
            }
        }
    }
    None
}

impl StyleTokens {
    pub fn bg_main(&self, alpha: f32) -> Color {
        self.grade
            .apply_color(ThemePalette::parse_hex(&self.palette.bg_main, alpha))
    }

    pub fn bg_pill(&self, alpha: f32) -> Color {
        self.grade
            .apply_color(ThemePalette::parse_hex(&self.palette.bg_pill, alpha))
    }

    pub fn bg_recessed(&self, alpha: f32) -> Color {
        self.grade
            .apply_color(ThemePalette::parse_hex(&self.palette.bg_recessed, alpha))
    }

    pub fn bg_contrast(&self, alpha: f32) -> Color {
        self.grade
            .apply_color(ThemePalette::parse_hex(&self.palette.bg_contrast, alpha))
    }

    pub fn fg_main(&self) -> Color {
        self.grade
            .apply_color(ThemePalette::parse_hex(&self.palette.fg_main, 1.0))
    }

    pub fn fg_muted(&self) -> Color {
        let raw = self
            .grade
            .apply_color(ThemePalette::parse_hex(&self.palette.fg_muted, 1.0));
        let fg = self.fg_main();
        let bg = self.bg_main(1.0);
        let base = srgb_lerp(raw, fg, 0.30);
        if contrast_ratio(base, bg) >= 5.5 {
            return base;
        }
        let mut t = 0.32_f32;
        while t <= 0.90 {
            let cand = srgb_lerp(raw, fg, t);
            if contrast_ratio(cand, bg) >= 5.5 {
                return cand;
            }
            t += 0.02;
        }
        srgb_lerp(raw, fg, 0.90)
    }

    pub fn srgb_tint(&self, fg: Color, srgb_alpha: f32) -> Color {
        srgb_tint_for_linear_blend(self.bg_recessed(1.0), fg, srgb_alpha)
    }

    pub fn fg_tint(&self, srgb_alpha: f32) -> Color {
        self.srgb_tint(self.fg_main(), srgb_alpha)
    }

    pub fn accent_tint(&self, srgb_alpha: f32) -> Color {
        self.srgb_tint(self.accent(1.0), srgb_alpha)
    }

    pub fn contrast_fg_for(&self, bg: Color) -> Color {
        contrast_fg_against_palette(bg, self.fg_main(), self.bg_contrast(1.0))
    }

    pub fn on_accent_fg(&self) -> Color {
        self.contrast_fg_for(self.accent(1.0))
    }

    pub fn on_selection_fg(&self) -> Color {
        self.contrast_fg_for(self.selection(1.0))
    }

    pub fn contrast_accent2_on(&self, bg: Color) -> Color {
        contrast_accent2_against_palette(
            bg,
            self.accent2(1.0),
            self.fg_main(),
            self.bg_contrast(1.0),
        )
    }

    pub fn contrast_accent2(&self) -> Color {
        self.contrast_accent2_on(self.bg_recessed(1.0))
    }

    pub fn subnote_color(&self) -> Color {
        self.contrast_accent2_on(self.bg_recessed(1.0))
    }

    pub fn fg_alpha(&self, alpha: f32) -> Color {
        self.grade
            .apply_color(ThemePalette::parse_hex(&self.palette.fg_main, alpha))
    }

    #[inline]
    pub fn fs(&self, base: f32) -> f32 {
        (base * self.font_scale).round().max(8.0)
    }

    #[inline]
    pub fn row_h(&self, base: f32) -> f32 {
        (base * self.font_scale.max(1.0)).round()
    }

    pub fn ui_font_regular(&self) -> Font {
        Font::with_name(intern_font_name(&self.ui_font))
    }

    pub fn ui_font_bold(&self) -> Font {
        Font {
            weight: font::Weight::Bold,
            ..self.ui_font_regular()
        }
    }

    pub fn mono_font_face(&self) -> Font {
        Font::with_name(intern_font_name(&self.mono_font))
    }

    pub fn mono_font_bold(&self) -> Font {
        Font {
            weight: font::Weight::Bold,
            ..self.mono_font_face()
        }
    }

    pub fn iced_theme(&self) -> Theme {
        Theme::custom(
            "Lily".to_string(),
            iced::theme::Palette {
                background: self.bg_main(1.0),
                text: self.fg_main(),
                primary: self.accent(1.0),
                success: self.accent2(1.0),
                warning: Color::from_rgb8(0xf9, 0xe2, 0xaf),
                danger: Color::from_rgb8(0xf3, 0x8b, 0xa8),
            },
        )
    }

    pub fn accent(&self, alpha: f32) -> Color {
        self.grade
            .apply_color(ThemePalette::parse_hex(&self.palette.accent, alpha))
    }

    pub fn accent2(&self, alpha: f32) -> Color {
        self.grade
            .apply_color(ThemePalette::parse_hex(&self.palette.magenta, alpha))
    }

    pub fn selection(&self, alpha: f32) -> Color {
        self.grade
            .apply_color(ThemePalette::parse_hex(&self.palette.selection, alpha))
    }

    pub fn color_vec4(c: Color) -> [f32; 4] {
        [c.r, c.g, c.b, c.a]
    }

    pub fn panel_corner_radii(&self, classes: &[&str]) -> [f32; 4] {
        let style = self.panel_frame_style(classes, false);
        [
            style.radius.top_left,
            style.radius.top_right,
            style.radius.bottom_right,
            style.radius.bottom_left,
        ]
    }

    pub fn panel_frame_style(&self, classes: &[&str], shaders_enabled: bool) -> FrameStyle {
        let glass_a = self.surface_alpha.clamp(0.30, 1.0);
        let recessed_a = (glass_a + 0.07).min(1.0);
        let is_recessed_slot = classes.iter().any(|c| {
            matches!(
                *c,
                "slot-tab-list"
                    | "slot-workspaces"
                    | "slot-tray"
                    | "slot-weather"
                    | "slot-power-row"
                    | "slot-reload"
                    | "sidebar-column"
            )
        });
        let is_compact_chrome = classes.iter().any(|c| {
            matches!(
                *c,
                "slot-workspaces"
                    | "slot-tray"
                    | "slot-weather"
                    | "slot-power-row"
                    | "slot-reload"
            )
        });
        let is_detail_pane = classes
            .iter()
            .any(|c| matches!(*c, "plan-detail-pane" | "slot-detail-pane"));

        let is_floating = classes.iter().any(|c| *c == "floating-surface");

        let bg = if shaders_enabled || !is_recessed_slot {
            self.bg_main(glass_a)
        } else {
            self.bg_recessed(recessed_a)
        };
        let border_color = if is_detail_pane {
            self.selection(0.82)
        } else if is_floating {
            self.accent(1.0)
        } else {
            match self.button_variant {
                ButtonVariant::Neon => self.accent(0.85),
                ButtonVariant::Outlined => self.accent(0.72),
                ButtonVariant::Ghost => self.accent(0.45),
                _ => self.accent(0.75),
            }
        };
        let bw = if is_floating {
            self.border_width.max(2.0)
        } else {
            match self.button_variant {
                ButtonVariant::Neon => self.border_width.max(1.8),
                ButtonVariant::Ghost => self.border_width.max(1.0),
                _ => self.border_width.max(1.5),
            }
        };
        let radius = if is_compact_chrome {
            self.card_radius
        } else {
            self.panel_radius
        };

        let outer_shadows = if is_floating {
            vec![self.floating_elevation_shadow()]
        } else {
            vec![CssShadow {
                inset: false,
                offset_x: 0.0,
                offset_y: 2.0,
                blur: 8.0,
                spread: 0.0,
                color: Color::from_rgba(0.0, 0.0, 0.0, 0.22),
            }]
        };
        let inset_shadows = if is_floating {
            vec![self.floating_top_highlight()]
        } else {
            Vec::new()
        };

        let mut frame = FrameStyle {
            background: Some(Background::Color(bg)),
            text_color: Some(self.fg_main()),
            borders: PerSideBorders::uniform(bw, border_color),
            radius: border::Radius::from(radius),
            outer_shadows,
            inset_shadows,
            ..FrameStyle::default()
        };
        let css = self.css.resolve(classes, WidgetState::default());
        frame.apply_css(&css, self.rounding_scale, false);
        frame
    }

    pub fn is_light_theme(&self) -> bool {
        relative_luminance(self.bg_main(1.0)) > 0.45
    }

    /// Grounded drop shadow for floating popups, context menus, and movable pop-out windows.
    pub fn floating_elevation_shadow(&self) -> CssShadow {
        let a = clamp_alpha(0.32 + 0.16 * clamp_alpha(self.surface_alpha));
        CssShadow {
            inset: false,
            offset_x: 0.0,
            offset_y: 6.0,
            blur: 18.0,
            spread: 0.0,
            color: Color::from_rgba(0.0, 0.0, 0.0, a),
        }
    }

    /// Whisper-subtle 1px top inset highlight (`~4-7%` white alpha on dark themes) scaled smoothly
    /// across the active style pack and `surface_alpha`.
    pub fn floating_top_highlight(&self) -> CssShadow {
        let a = if self.is_light_theme() {
            clamp_alpha(0.10 + 0.04 * clamp_alpha(self.surface_alpha))
        } else {
            let base = match self.button_variant {
                ButtonVariant::Tonal | ButtonVariant::Ghost => 0.052,
                ButtonVariant::Outlined | ButtonVariant::Pill | ButtonVariant::Solid => 0.062,
                ButtonVariant::Neon => 0.068,
            };
            (base * (0.80 + 0.20 * clamp_alpha(self.surface_alpha))).clamp(0.04, 0.07)
        };
        CssShadow {
            inset: true,
            offset_x: 0.0,
            offset_y: 1.0,
            blur: 0.0,
            spread: 0.0,
            color: Color::from_rgba(1.0, 1.0, 1.0, a),
        }
    }

    /// Slightly deeper charcoal fill than surrounding cards for recessed wells (inputs, slider tracks, sunken cards).
    pub fn recessed_well_bg(&self, alpha: f32) -> Color {
        let a = clamp_alpha(alpha);
        if self.is_light_theme() {
            darken_color(self.bg_recessed(a), 0.04)
        } else {
            darken_color(self.bg_contrast(a), 0.14)
        }
    }

    pub fn recessed_well_edge(&self) -> Color {
        if self.is_light_theme() {
            Color::from_rgba(0.0, 0.0, 0.0, 0.08)
        } else {
            Color::from_rgba(1.0, 1.0, 1.0, 0.05)
        }
    }

    /// Sunken card style (e.g. `QUICK STATUS`) with a slightly deeper charcoal well and subtle inner depth.
    pub fn recessed_card_frame_style(&self) -> FrameStyle {
        let bg = self.recessed_well_bg((self.surface_alpha + 0.16).clamp(0.68, 0.94));
        let borders = if self.style_key.eq_ignore_ascii_case("tonal") {
            PerSideBorders::default()
        } else {
            let border_color = match self.button_variant {
                ButtonVariant::Neon => self.accent(0.55),
                ButtonVariant::Outlined => self.accent(0.42),
                ButtonVariant::Ghost => self.accent(0.24),
                _ => self.selection(0.40),
            };
            PerSideBorders::uniform(1.0, border_color)
        };
        let card_r = (10.0 * self.rounding_scale).clamp(0.0, 20.0);
        let top_shadow_a = if self.is_light_theme() { 0.08 } else { 0.22 };
        let bottom_catch_a = if self.is_light_theme() { 0.14 } else { 0.035 };
        let mut frame = FrameStyle {
            background: Some(Background::Color(bg)),
            text_color: Some(self.fg_main()),
            borders,
            radius: border::Radius::from(card_r),
            inset_shadows: vec![
                CssShadow {
                    inset: true,
                    offset_x: 0.0,
                    offset_y: 1.0,
                    blur: 0.0,
                    spread: 0.0,
                    color: Color::from_rgba(0.0, 0.0, 0.0, top_shadow_a),
                },
                CssShadow {
                    inset: true,
                    offset_x: 0.0,
                    offset_y: -1.0,
                    blur: 0.0,
                    spread: 0.0,
                    color: Color::from_rgba(1.0, 1.0, 1.0, bottom_catch_a),
                },
            ],
            ..FrameStyle::default()
        };
        let css = self
            .css
            .resolve(&["sys-card", "plan-check-row"], WidgetState::default());
        frame.apply_css(&css, self.rounding_scale, false);
        frame
    }

    pub fn classic_outer_frame_style(&self, is_right: bool, _shaders_enabled: bool) -> FrameStyle {
        let glass_a = self.surface_alpha.clamp(0.30, 1.0);
        let r = self.panel_radius;
        let radius = if is_right {
            border::Radius {
                top_left: r,
                top_right: 0.0,
                bottom_right: 0.0,
                bottom_left: r,
            }
        } else {
            border::Radius {
                top_left: 0.0,
                top_right: r,
                bottom_right: r,
                bottom_left: 0.0,
            }
        };
        let side = super::frame::SideBorder {
            width: 1.0,
            color: self.accent(1.0),
        };
        let borders = if is_right {
            PerSideBorders {
                top: side,
                right: super::frame::SideBorder::default(),
                bottom: side,
                left: side,
            }
        } else {
            PerSideBorders {
                top: side,
                right: side,
                bottom: side,
                left: super::frame::SideBorder::default(),
            }
        };
        let mut frame = FrameStyle {
            background: Some(Background::Color(self.bg_main(glass_a))),
            text_color: Some(self.fg_main()),
            borders,
            radius,
            outer_shadows: vec![CssShadow {
                inset: false,
                offset_x: 0.0,
                offset_y: 2.0,
                blur: 8.0,
                spread: 0.0,
                color: Color::from_rgba(0.0, 0.0, 0.0, 0.22),
            }],
            ..FrameStyle::default()
        };
        let css = self.css.resolve(&["dash-box"], WidgetState::default());
        frame.apply_css(&css, self.rounding_scale, false);
        if is_right {
            frame.borders.right = super::frame::SideBorder::default();
            frame.radius.top_right = 0.0;
            frame.radius.bottom_right = 0.0;
        } else {
            frame.borders.left = super::frame::SideBorder::default();
            frame.radius.top_left = 0.0;
            frame.radius.bottom_left = 0.0;
        }
        frame
    }

    pub fn flat_card_frame_style(&self) -> FrameStyle {
        FrameStyle {
            background: None,
            text_color: Some(self.fg_main()),
            borders: PerSideBorders::default(),
            radius: border::Radius::from((10.0 * self.rounding_scale).clamp(0.0, 20.0)),
            ..FrameStyle::default()
        }
    }

    pub fn card_frame_style(&self) -> FrameStyle {
        let bg = self.bg_recessed((self.surface_alpha + 0.16).clamp(0.58, 0.92));
        let borders = if self.style_key.eq_ignore_ascii_case("tonal") {
            PerSideBorders::default()
        } else {
            let border_color = match self.button_variant {
                ButtonVariant::Neon => self.accent(0.65),
                ButtonVariant::Outlined => self.accent(0.48),
                ButtonVariant::Ghost => self.accent(0.28),
                _ => self.selection(0.45),
            };
            PerSideBorders::uniform(1.0, border_color)
        };
        let card_r = (10.0 * self.rounding_scale).clamp(0.0, 20.0);
        let mut frame = FrameStyle {
            background: Some(Background::Color(bg)),
            text_color: Some(self.fg_main()),
            borders,
            radius: border::Radius::from(card_r),
            ..FrameStyle::default()
        };
        let css = self
            .css
            .resolve(&["sys-card", "plan-check-row"], WidgetState::default());
        frame.apply_css(&css, self.rounding_scale, false);
        frame
    }

    pub fn context_menu_frame_style(&self) -> FrameStyle {
        let (bw, border_col) = match self.button_variant {
            ButtonVariant::Tonal => {
                let col = if self.is_light_theme() {
                    self.fg_alpha(0.08)
                } else {
                    Color::from_rgba(1.0, 1.0, 1.0, 0.065)
                };
                (1.0, col)
            }
            ButtonVariant::Ghost => (1.0, self.accent(0.35)),
            _ => (1.2, self.accent(0.55)),
        };
        let mut frame = FrameStyle {
            background: Some(Background::Color(
                self.bg_main(self.surface_alpha.clamp(0.30, 1.0)),
            )),
            text_color: Some(self.fg_main()),
            borders: PerSideBorders::uniform(bw, border_col),
            radius: border::Radius::from(self.card_radius),
            outer_shadows: vec![self.floating_elevation_shadow()],
            inset_shadows: vec![self.floating_top_highlight()],
            ..FrameStyle::default()
        };
        let css = self
            .css
            .resolve(&["floating-surface", "layout-block"], WidgetState::default());
        frame.apply_css(&css, self.rounding_scale, false);
        frame
    }

    pub fn primary_btn_frame_styles(&self) -> (FrameStyle, FrameStyle, FrameStyle) {
        let radius = border::Radius::from(self.button_radius);
        let eff_idle = srgb_lerp(self.bg_recessed(1.0), self.accent(1.0), 0.24);
        let eff_hover = srgb_lerp(self.bg_recessed(1.0), self.accent(1.0), 0.38);
        let base = FrameStyle {
            background: Some(Background::Color(self.accent_tint(0.24))),
            text_color: Some(self.contrast_accent2_on(eff_idle)),
            borders: PerSideBorders::default(),
            radius,
            ..FrameStyle::default()
        };
        let hover = FrameStyle {
            background: Some(Background::Color(self.accent_tint(0.38))),
            text_color: Some(self.contrast_fg_for(eff_hover)),
            ..base.clone()
        };
        let pressed = FrameStyle {
            background: Some(Background::Color(self.selection(0.85))),
            text_color: Some(self.on_selection_fg()),
            ..base.clone()
        };
        self.apply_css_interactive(&["primary-btn"], WidgetState::default(), base, hover, pressed)
    }

    pub fn secondary_btn_frame_styles(
        &self,
        classes: &[&str],
        state: WidgetState,
        selected: bool,
    ) -> (FrameStyle, FrameStyle, FrameStyle) {
        let is_nav = classes.iter().any(|c| *c == "sidebar-nav-btn");
        let is_folder = classes.iter().any(|c| *c == "sidebar-folder-btn");
        let is_footer = classes.iter().any(|c| *c == "sidebar-footer-btn");
        let is_fav = classes.iter().any(|c| *c == "fav-item-btn");
        let is_tray = classes.iter().any(|c| *c == "tray-icon-btn");
        let is_ws = classes.iter().any(|c| *c == "ws-pill-btn");
        let is_top_tool = classes.iter().any(|c| *c == "top-tool-btn");
        let is_power = classes.iter().any(|c| *c == "power-btn");

        let (base, hover, pressed) = if is_nav {
            let radius = border::Radius::from(self.button_radius);
            let idle_bg = if selected {
                Some(Background::Color(self.accent_tint(0.11)))
            } else {
                None
            };
            let fg = if selected {
                self.fg_main()
            } else {
                self.fg_muted()
            };
            let base = FrameStyle {
                background: idle_bg,
                text_color: Some(fg),
                borders: PerSideBorders::default(),
                radius,
                ..FrameStyle::default()
            };
            let hover = FrameStyle {
                background: Some(Background::Color(self.accent_tint(0.15))),
                text_color: Some(self.fg_main()),
                ..base.clone()
            };
            let pressed = FrameStyle {
                background: Some(Background::Color(self.accent_tint(0.24))),
                text_color: Some(self.fg_main()),
                ..base.clone()
            };
            (base, hover, pressed)
        } else if is_folder {
            let radius = border::Radius::from(self.button_radius);
            let idle_bg = if selected {
                Some(Background::Color(self.accent_tint(0.15)))
            } else {
                None
            };
            let fg = if selected {
                self.fg_main()
            } else {
                self.contrast_accent2()
            };
            let base = FrameStyle {
                background: idle_bg,
                text_color: Some(fg),
                borders: PerSideBorders::default(),
                radius,
                ..FrameStyle::default()
            };
            let hover = FrameStyle {
                background: Some(Background::Color(self.accent_tint(0.15))),
                text_color: Some(self.fg_main()),
                ..base.clone()
            };
            let pressed = FrameStyle {
                background: Some(Background::Color(self.accent_tint(0.24))),
                text_color: Some(self.fg_main()),
                ..base.clone()
            };
            (base, hover, pressed)
        } else if is_footer {
            let radius = border::Radius::from((6.0 * self.rounding_scale).max(0.0));
            let base = FrameStyle {
                background: None,
                text_color: Some(self.fg_main()),
                borders: PerSideBorders::default(),
                radius,
                ..FrameStyle::default()
            };
            let hover = FrameStyle {
                background: Some(Background::Color(self.accent_tint(0.15))),
                ..base.clone()
            };
            let pressed = FrameStyle {
                background: Some(Background::Color(self.accent_tint(0.24))),
                ..base.clone()
            };
            (base, hover, pressed)
        } else if is_fav {
            let radius = border::Radius::from(self.card_radius);
            let idle_bg = if selected {
                Some(Background::Color(self.selection(0.95)))
            } else {
                None
            };
            let sel_fg = self.on_selection_fg();
            let hover_bg = if selected {
                self.selection(1.0)
            } else {
                self.accent_tint(0.15)
            };
            let base = FrameStyle {
                background: idle_bg,
                text_color: Some(if selected { sel_fg } else { self.fg_main() }),
                borders: PerSideBorders::default(),
                radius,
                ..FrameStyle::default()
            };
            let hover = FrameStyle {
                background: Some(Background::Color(hover_bg)),
                text_color: Some(if selected { sel_fg } else { self.fg_main() }),
                ..base.clone()
            };
            let pressed = FrameStyle {
                background: Some(Background::Color(self.selection(1.0))),
                text_color: Some(sel_fg),
                ..base.clone()
            };
            (base, hover, pressed)
        } else if is_tray {
            let radius = border::Radius::from((7.0 * self.rounding_scale).max(0.0));
            let base = FrameStyle {
                background: None,
                text_color: Some(self.fg_main()),
                borders: PerSideBorders::default(),
                radius,
                ..FrameStyle::default()
            };
            let hover = FrameStyle {
                background: Some(Background::Color(self.fg_tint(0.15))),
                ..base.clone()
            };
            let pressed = FrameStyle {
                background: Some(Background::Color(self.accent_tint(0.24))),
                ..base.clone()
            };
            (base, hover, pressed)
        } else {
            let radius_val = if (is_ws || is_top_tool) && self.button_variant != ButtonVariant::Pill {
                self.button_radius.min((6.0 * self.rounding_scale).max(0.0))
            } else {
                self.button_radius
            };
            let radius = border::Radius::from(radius_val);
            let idle_bg = if selected {
                self.accent_tint(0.24)
            } else {
                self.fg_tint(0.08)
            };
            let hover_bg = if selected {
                self.accent_tint(0.38)
            } else {
                self.fg_tint(0.15)
            };
            let eff_active_bg = srgb_lerp(self.bg_recessed(1.0), self.accent(1.0), 0.24);
            let active_fg = self.contrast_accent2_on(eff_active_bg);
            let fg = if is_ws {
                if selected {
                    active_fg
                } else {
                    self.fg_muted()
                }
            } else if is_power || is_top_tool || selected {
                active_fg
            } else {
                self.fg_main()
            };
            let hover_fg = if is_ws || is_power || is_top_tool || selected {
                active_fg
            } else {
                self.fg_main()
            };

            let base = FrameStyle {
                background: Some(Background::Color(idle_bg)),
                text_color: Some(fg),
                borders: PerSideBorders::default(),
                radius,
                ..FrameStyle::default()
            };
            let hover = FrameStyle {
                background: Some(Background::Color(hover_bg)),
                text_color: Some(hover_fg),
                ..base.clone()
            };
            let pressed = FrameStyle {
                background: Some(Background::Color(self.accent_tint(0.38))),
                text_color: Some(hover_fg),
                ..base.clone()
            };
            (base, hover, pressed)
        };

        self.apply_css_interactive(classes, state, base, hover, pressed)
    }

    pub fn destructive_btn_frame_styles(
        &self,
        classes: &[&str],
        state: WidgetState,
    ) -> (FrameStyle, FrameStyle, FrameStyle) {
        let radius = border::Radius::from(self.button_radius);
        let red_fg = Color::from_rgb8(0xf3, 0x8b, 0xa8);
        let base = FrameStyle {
            background: Some(Background::Color(Color::from_rgba(
                0.953, 0.545, 0.659, 0.14,
            ))),
            text_color: Some(red_fg),
            borders: PerSideBorders::default(),
            radius,
            ..FrameStyle::default()
        };
        let hover = FrameStyle {
            background: Some(Background::Color(Color::from_rgba(
                0.953, 0.545, 0.659, 0.26,
            ))),
            ..base.clone()
        };
        let pressed = FrameStyle {
            background: Some(Background::Color(Color::from_rgba(
                0.953, 0.545, 0.659, 0.38,
            ))),
            ..base.clone()
        };
        self.apply_css_interactive(classes, state, base, hover, pressed)
    }

    fn apply_css_interactive(
        &self,
        classes: &[&str],
        state: WidgetState,
        mut idle: FrameStyle,
        mut hover: FrameStyle,
        mut pressed: FrameStyle,
    ) -> (FrameStyle, FrameStyle, FrameStyle) {
        let ref_bg = self.bg_recessed(1.0);
        let guard_opaque_fg = |frame: &mut FrameStyle, css: &ResolvedCssStyle| {
            if css.color.is_none() {
                if let Some(Background::Color(c)) = frame.background {
                    if c.a >= 0.85 {
                        let cur_fg = frame.text_color.unwrap_or_else(|| self.fg_main());
                        if contrast_ratio(cur_fg, c) < 4.5 {
                            frame.text_color = Some(self.contrast_fg_for(c));
                        }
                    }
                }
            }
        };

        let idle_css = self.css.resolve_interactive(classes, state);
        idle.apply_css(&idle_css, self.rounding_scale, true);
        compensate_frame_css_bg(&mut idle, &idle_css, ref_bg);
        guard_opaque_fg(&mut idle, &idle_css);

        let hover_state = WidgetState {
            hover: true,
            ..state
        };
        let hover_css = self.css.resolve_interactive(classes, hover_state);
        hover.apply_css(&hover_css, self.rounding_scale, true);
        compensate_frame_css_bg(&mut hover, &hover_css, ref_bg);
        if state.active
            && hover_css.background_color == idle_css.background_color
            && hover_css.background_color.is_some()
            && idle.background == hover.background
            && self.button_variant == ButtonVariant::Tonal
        {
            hover.background = Some(Background::Color(self.accent_tint(0.38)));
        }
        guard_opaque_fg(&mut hover, &hover_css);

        let active_state = WidgetState {
            hover: true,
            active: true,
            ..state
        };
        let active_css = self.css.resolve_interactive(classes, active_state);
        pressed.apply_css(&active_css, self.rounding_scale, true);
        compensate_frame_css_bg(&mut pressed, &active_css, ref_bg);
        guard_opaque_fg(&mut pressed, &active_css);

        (idle, hover, pressed)
    }

    pub fn panel_style(&self, shaders_enabled: bool) -> impl Fn(&Theme) -> container::Style {
        let f = self.panel_frame_style(&["dash-box", "layout-block"], shaders_enabled);
        let border = f.effective_border();
        let shadow = f.effective_shadow();
        move |_theme| container::Style {
            text_color: f.text_color,
            background: f.background,
            border,
            shadow,
            snap: true,
        }
    }

    pub fn card_style(&self) -> impl Fn(&Theme) -> container::Style {
        let f = self.card_frame_style();
        let border = f.effective_border();
        let shadow = f.effective_shadow();
        move |_theme| container::Style {
            text_color: f.text_color,
            background: f.background,
            border,
            shadow,
            snap: true,
        }
    }

    pub fn pill_badge_style(&self) -> impl Fn(&Theme) -> container::Style {
        let bg = self.accent_tint(0.24);
        let eff_bg = srgb_lerp(self.bg_recessed(1.0), self.accent(1.0), 0.24);
        let fg = self.contrast_accent2_on(eff_bg);
        let r = (6.0 * self.rounding_scale).max(4.0);
        move |_theme| container::Style {
            text_color: Some(fg),
            background: Some(Background::Color(bg)),
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: border::Radius::from(r),
            },
            shadow: Shadow::default(),
            snap: true,
        }
    }

    pub fn context_menu_style(&self) -> impl Fn(&Theme) -> container::Style {
        let f = self.context_menu_frame_style();
        let border = f.effective_border();
        let shadow = f.effective_shadow();
        move |_theme| container::Style {
            text_color: f.text_color,
            background: f.background,
            border,
            shadow,
            snap: true,
        }
    }

    pub fn button_primary(&self) -> impl Fn(&Theme, button::Status) -> button::Style {
        let (idle, hover, pressed) = self.primary_btn_frame_styles();
        let idle_b = idle.effective_border();
        let hover_b = hover.effective_border();
        let pressed_b = pressed.effective_border();
        let idle_s = idle.effective_shadow();
        let hover_s = hover.effective_shadow();
        let pressed_s = pressed.effective_shadow();
        move |_theme, status| {
            let (bg, text_color, border, shadow) = match status {
                button::Status::Active => (
                    idle.background,
                    idle.text_color.unwrap_or(Color::WHITE),
                    idle_b,
                    idle_s,
                ),
                button::Status::Hovered => (
                    hover.background,
                    hover.text_color.unwrap_or(Color::WHITE),
                    hover_b,
                    hover_s,
                ),
                button::Status::Pressed => (
                    pressed.background,
                    pressed.text_color.unwrap_or(Color::WHITE),
                    pressed_b,
                    pressed_s,
                ),
                button::Status::Disabled => (
                    Some(Background::Color(Color::from_rgba(0.5, 0.5, 0.5, 0.2))),
                    idle.text_color.unwrap_or(Color::WHITE),
                    idle_b,
                    Shadow::default(),
                ),
            };
            button::Style {
                background: bg,
                text_color,
                border,
                shadow,
                snap: true,
            }
        }
    }

    pub fn button_secondary(
        &self,
        selected: bool,
    ) -> impl Fn(&Theme, button::Status) -> button::Style {
        let state = WidgetState {
            selected,
            active: selected,
            ..WidgetState::default()
        };
        let (idle, hover, pressed) =
            self.secondary_btn_frame_styles(&["fav-item-btn"], state, selected);
        let idle_b = idle.effective_border();
        let hover_b = hover.effective_border();
        let pressed_b = pressed.effective_border();
        let idle_s = idle.effective_shadow();
        let hover_s = hover.effective_shadow();
        let pressed_s = pressed.effective_shadow();

        move |_theme, status| {
            let (bg, text_color, border, shadow) = match status {
                button::Status::Active => (
                    idle.background,
                    idle.text_color.unwrap_or(Color::WHITE),
                    idle_b,
                    idle_s,
                ),
                button::Status::Hovered => (
                    hover.background,
                    hover.text_color.unwrap_or(Color::WHITE),
                    hover_b,
                    hover_s,
                ),
                button::Status::Pressed => (
                    pressed.background,
                    pressed.text_color.unwrap_or(Color::WHITE),
                    pressed_b,
                    pressed_s,
                ),
                button::Status::Disabled => (
                    Some(Background::Color(Color::from_rgba(0.5, 0.5, 0.5, 0.15))),
                    idle.text_color.unwrap_or(Color::WHITE),
                    idle_b,
                    Shadow::default(),
                ),
            };
            button::Style {
                background: bg,
                text_color,
                border,
                shadow,
                snap: true,
            }
        }
    }

    pub fn button_destructive(&self) -> impl Fn(&Theme, button::Status) -> button::Style {
        let (idle, hover, pressed) =
            self.destructive_btn_frame_styles(&["plan-delete-menu-btn"], WidgetState::default());
        let idle_b = idle.effective_border();
        let hover_b = hover.effective_border();
        let pressed_b = pressed.effective_border();
        let idle_s = idle.effective_shadow();
        let hover_s = hover.effective_shadow();
        let pressed_s = pressed.effective_shadow();
        move |_theme, status| {
            let (bg, text_color, border, shadow) = match status {
                button::Status::Active => (
                    idle.background,
                    idle.text_color.unwrap_or(Color::WHITE),
                    idle_b,
                    idle_s,
                ),
                button::Status::Hovered => (
                    hover.background,
                    hover.text_color.unwrap_or(Color::WHITE),
                    hover_b,
                    hover_s,
                ),
                button::Status::Pressed => (
                    pressed.background,
                    pressed.text_color.unwrap_or(Color::WHITE),
                    pressed_b,
                    pressed_s,
                ),
                button::Status::Disabled => (
                    Some(Background::Color(Color::from_rgba(0.5, 0.5, 0.5, 0.15))),
                    idle.text_color.unwrap_or(Color::WHITE),
                    idle_b,
                    Shadow::default(),
                ),
            };
            button::Style {
                background: bg,
                text_color,
                border,
                shadow,
                snap: true,
            }
        }
    }

    pub fn input_style(&self) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
        self.animated_input_style(Arc::new(AtomicU32::new(0)))
    }

    pub fn animated_input_style(
        &self,
        focus_t: Arc<AtomicU32>,
    ) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
        let entry_idle = self
            .css
            .resolve_with_context(Some("entry"), &[], &[], WidgetState::default());
        let entry_focus = self.css.resolve_with_context(
            Some("entry"),
            &[],
            &[],
            WidgetState {
                focused: true,
                ..WidgetState::default()
            },
        );
        let is_tonal = self.button_variant == ButtonVariant::Tonal
            && self.style_key.eq_ignore_ascii_case("tonal");
        let bg_idle = entry_idle.background_color.unwrap_or_else(|| {
            if is_tonal {
                self.recessed_well_bg(0.86)
            } else {
                self.recessed_well_bg(0.94)
            }
        });
        let bg_focus = entry_focus.background_color.unwrap_or_else(|| {
            if is_tonal {
                self.recessed_well_bg(0.94)
            } else {
                bg_idle
            }
        });
        let fg = entry_idle.color.unwrap_or_else(|| self.fg_main());
        let placeholder = self.fg_muted();
        let selection = self.selection(0.55);
        let border_idle = entry_idle.border_top.map(|b| b.color).unwrap_or_else(|| {
            if is_tonal {
                Color::TRANSPARENT
            } else {
                self.accent_tint(0.35)
            }
        });
        let border_hover = if is_tonal {
            self.fg_tint(0.18)
        } else {
            self.accent_tint(0.55)
        };
        let border_focus = entry_focus
            .border_top
            .map(|b| b.color)
            .unwrap_or_else(|| self.accent(0.78));
        let bw = entry_idle.border_top.map(|b| b.width).unwrap_or(1.0);
        let radius = entry_idle
            .border_radius
            .map(|r| (r.top_left * self.rounding_scale).max(0.0))
            .unwrap_or_else(|| (7.0 * self.rounding_scale).max(0.0));
        move |_theme, status| {
            let t = clamp_alpha(f32::from_bits(focus_t.load(Ordering::Relaxed)));
            let is_focused = matches!(status, text_input::Status::Focused { .. });
            let is_hovered = matches!(status, text_input::Status::Hovered);
            let eff_t = if t > 0.005 {
                t
            } else if is_focused {
                1.0
            } else {
                0.0
            };
            let rest_border = if is_hovered { border_hover } else { border_idle };
            let bg = lerp_color(bg_idle, bg_focus, eff_t);
            let border_col = lerp_color(rest_border, border_focus, eff_t);
            text_input::Style {
                background: Background::Color(bg),
                border: Border {
                    color: border_col,
                    width: bw + 0.35 * eff_t,
                    radius: border::Radius::from(radius),
                },
                icon: placeholder,
                placeholder,
                value: fg,
                selection,
            }
        }
    }

    pub fn search_input_style(&self) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
        let fg = self.fg_main();
        let placeholder = self.fg_muted();
        let selection = self.selection(0.55);
        move |_theme, _status| text_input::Style {
            background: Background::Color(Color::TRANSPARENT),
            border: Border::default(),
            icon: placeholder,
            placeholder,
            value: fg,
            selection,
        }
    }

    pub fn progress_style(&self) -> impl Fn(&Theme) -> progress_bar::Style {
        let bg = self.fg_tint(0.08);
        let bar = self.accent2(1.0);
        let r = (6.0 * self.rounding_scale).max(0.0);
        move |_theme| progress_bar::Style {
            background: Background::Color(bg),
            bar: Background::Color(bar),
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: border::Radius::from(r),
            },
        }
    }

    pub fn slider_style(&self) -> impl Fn(&Theme, slider::Status) -> slider::Style {
        let rail_active = self.accent2(1.0);
        let rail_bg = self.recessed_well_bg(0.94);
        let rail_border = self.recessed_well_edge();
        let handle_idle = self.bg_main(1.0);
        let handle_hover = self.bg_pill(1.0);
        let handle_drag = self.accent_tint(0.34);
        let border_idle = self.accent2(0.92);
        let border_hover = self.accent2(1.0);
        let border_drag = lerp_color(self.accent2(1.0), self.fg_main(), 0.35);
        move |_theme, status| {
            let (radius, border_width, handle_bg, border_color) = match status {
                slider::Status::Dragged => (8.4, 2.5, handle_drag, border_drag),
                slider::Status::Hovered => (7.4, 2.2, handle_hover, border_hover),
                slider::Status::Active => (6.0, 2.0, handle_idle, border_idle),
            };
            slider::Style {
                rail: slider::Rail {
                    backgrounds: (
                        Background::Color(rail_active),
                        Background::Color(rail_bg),
                    ),
                    width: 6.0,
                    border: Border {
                        color: rail_border,
                        width: 1.0,
                        radius: border::Radius::from(999.0),
                    },
                },
                handle: slider::Handle {
                    shape: slider::HandleShape::Circle { radius },
                    background: Background::Color(handle_bg),
                    border_width,
                    border_color,
                },
            }
        }
    }

    pub fn animated_slider_style(
        &self,
        motion_bits: Arc<AtomicU64>,
    ) -> impl Fn(&Theme, slider::Status) -> slider::Style {
        let rail_active = self.accent2(1.0);
        let rail_bg = self.recessed_well_bg(0.94);
        let rail_border = self.recessed_well_edge();
        let handle_idle = self.bg_main(1.0);
        let handle_hover = self.bg_pill(1.0);
        let handle_drag = self.accent_tint(0.34);
        let border_idle = self.accent2(0.92);
        let border_hover = self.accent2(1.0);
        let border_drag = lerp_color(self.accent2(1.0), self.fg_main(), 0.35);
        move |_theme, status| {
            let bits = motion_bits.load(Ordering::Relaxed);
            let mut hover_t = clamp_alpha(f32::from_bits((bits & 0xFFFF_FFFF) as u32));
            let mut drag_t = clamp_alpha(f32::from_bits(((bits >> 32) & 0xFFFF_FFFF) as u32));
            if matches!(status, slider::Status::Hovered | slider::Status::Dragged)
                && hover_t < 0.01
            {
                hover_t = 1.0;
            }
            if matches!(status, slider::Status::Dragged) && drag_t < 0.01 {
                drag_t = 1.0;
            }
            let radius = 6.0 + 1.4 * hover_t + 1.0 * drag_t;
            let border_width = 2.0 + 0.25 * hover_t + 0.45 * drag_t;
            let handle_bg = lerp_color(lerp_color(handle_idle, handle_hover, hover_t), handle_drag, drag_t);
            let border_color =
                lerp_color(lerp_color(border_idle, border_hover, hover_t), border_drag, drag_t);
            slider::Style {
                rail: slider::Rail {
                    backgrounds: (
                        Background::Color(rail_active),
                        Background::Color(rail_bg),
                    ),
                    width: 6.0,
                    border: Border {
                        color: rail_border,
                        width: 1.0,
                        radius: border::Radius::from(999.0),
                    },
                },
                handle: slider::Handle {
                    shape: slider::HandleShape::Circle { radius },
                    background: Background::Color(handle_bg),
                    border_width,
                    border_color,
                },
            }
        }
    }

    pub fn eq_fader_style(&self) -> impl Fn(&Theme, slider::Status) -> slider::Style {
        let rail_active = self.accent2(1.0);
        let rail_bg = self.recessed_well_bg(0.94);
        let rail_border = self.accent(0.24);
        let r_sliv = (4.0 * self.rounding_scale).max(0.0);
        let handle_idle_bg = self.bg_pill(1.0);
        let handle_hover_bg = self.accent2(1.0);
        let border_idle = self.accent2(1.0);
        let border_hover = self.fg_main();
        move |_theme, status| {
            let is_hot = matches!(status, slider::Status::Hovered | slider::Status::Dragged);
            slider::Style {
                rail: slider::Rail {
                    backgrounds: (
                        Background::Color(rail_active),
                        Background::Color(rail_bg),
                    ),
                    width: 8.0,
                    border: Border {
                        color: rail_border,
                        width: 1.0,
                        radius: border::Radius::from(r_sliv),
                    },
                },
                handle: slider::Handle {
                    shape: slider::HandleShape::Rectangle {
                        width: 10,
                        border_radius: border::Radius::from(r_sliv),
                    },
                    background: Background::Color(if is_hot {
                        handle_hover_bg
                    } else {
                        handle_idle_bg
                    }),
                    border_width: 2.0,
                    border_color: if is_hot { border_hover } else { border_idle },
                },
            }
        }
    }

    pub fn toggler_style(&self) -> impl Fn(&Theme, toggler::Status) -> toggler::Style {
        let bg_off = self.fg_tint(0.10);
        let bg_off_hover = self.fg_tint(0.16);
        let bg_on = self.accent_tint(0.45);
        let bg_on_hover = self.accent_tint(0.58);
        let fg_off = self.fg_muted();
        let fg_on = self.accent2(1.0);
        let border_on = self.accent(0.55);
        move |_theme, status| {
            let (is_on, is_hover, is_disabled) = match status {
                toggler::Status::Active { is_toggled } => (is_toggled, false, false),
                toggler::Status::Hovered { is_toggled } => (is_toggled, true, false),
                toggler::Status::Disabled { is_toggled } => (is_toggled, false, true),
            };
            let bg = if is_on {
                if is_hover { bg_on_hover } else { bg_on }
            } else if is_hover {
                bg_off_hover
            } else {
                bg_off
            };
            let fg = if is_on { fg_on } else { fg_off };
            toggler::Style {
                background: Background::Color(if is_disabled {
                    Color { a: bg.a * 0.5, ..bg }
                } else {
                    bg
                }),
                background_border_width: if is_on { 1.0 } else { 0.0 },
                background_border_color: if is_on { border_on } else { Color::TRANSPARENT },
                foreground: Background::Color(fg),
                foreground_border_width: 0.0,
                foreground_border_color: Color::TRANSPARENT,
                text_color: None,
                border_radius: None,
                padding_ratio: 0.14,
            }
        }
    }

    pub fn scrollable_style(&self) -> impl Fn(&Theme, scrollable::Status) -> scrollable::Style {
        self.fading_scrollable_style(Arc::new(AtomicU32::new(1.0_f32.to_bits())))
    }

    pub fn fading_scrollable_style(
        &self,
        fade_alpha: Arc<AtomicU32>,
    ) -> impl Fn(&Theme, scrollable::Status) -> scrollable::Style {
        let scroller_base = lerp_color(self.fg_alpha(0.45), self.accent2(0.55), 0.35);
        let scroller_hover = self.accent2(0.75);
        let scroller_drag = self.accent2(0.92);
        let fg_text = self.fg_main();
        let auto_bg = self.bg_recessed(0.92);
        let auto_border = self.accent(0.45);
        move |_theme, status| {
            let alpha = clamp_alpha(f32::from_bits(fade_alpha.load(Ordering::Relaxed)));
            let (v_base, h_base) = match status {
                scrollable::Status::Hovered {
                    is_vertical_scrollbar_hovered,
                    is_horizontal_scrollbar_hovered,
                    ..
                } => (
                    if is_vertical_scrollbar_hovered {
                        scroller_hover
                    } else {
                        scroller_base
                    },
                    if is_horizontal_scrollbar_hovered {
                        scroller_hover
                    } else {
                        scroller_base
                    },
                ),
                scrollable::Status::Dragged {
                    is_vertical_scrollbar_dragged,
                    is_horizontal_scrollbar_dragged,
                    ..
                } => (
                    if is_vertical_scrollbar_dragged {
                        scroller_drag
                    } else {
                        scroller_base
                    },
                    if is_horizontal_scrollbar_dragged {
                        scroller_drag
                    } else {
                        scroller_base
                    },
                ),
                scrollable::Status::Active { .. } => (scroller_base, scroller_base),
            };
            let v_col = if alpha <= 0.002 {
                Color::TRANSPARENT
            } else {
                scale_color_alpha(v_base, alpha)
            };
            let h_col = if alpha <= 0.002 {
                Color::TRANSPARENT
            } else {
                scale_color_alpha(h_base, alpha)
            };
            let mk_rail = |col: Color| scrollable::Rail {
                background: None,
                border: Border::default(),
                scroller: scrollable::Scroller {
                    background: Background::Color(col),
                    border: Border {
                        radius: border::Radius::from(999.0),
                        ..Border::default()
                    },
                },
            };
            scrollable::Style {
                container: container::Style::default(),
                vertical_rail: mk_rail(v_col),
                horizontal_rail: mk_rail(h_col),
                gap: None,
                auto_scroll: scrollable::AutoScroll {
                    background: Background::Color(auto_bg),
                    border: Border {
                        color: auto_border,
                        width: 1.0,
                        radius: border::Radius::from(999.0),
                    },
                    shadow: Shadow::default(),
                    icon: fg_text,
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens_with_css(style_key: &str, raw_css: &str) -> StyleTokens {
        let mut cfg = AppConfig::default();
        cfg.button_style = style_key.to_string();
        let mut tokens = resolve_tokens_from_config(&cfg);
        let pal = CssPalette::default();
        tokens.css = Arc::new(StyleSheet::parse(raw_css, &pal, None));
        tokens
    }

    #[test]
    fn tonal_css_resolves_borderless_controls_and_transparent_rows() {
        let tokens = tokens_with_css("tonal", include_str!("../../../assets/css/tonal.css"));

        let (nav_idle, _, _) =
            tokens.secondary_btn_frame_styles(&["sidebar-nav-btn"], WidgetState::default(), false);
        assert!(nav_idle.background.is_none());
        assert_eq!(nav_idle.effective_border().width, 0.0);

        let (fav_idle, _, _) =
            tokens.secondary_btn_frame_styles(&["fav-item-btn"], WidgetState::default(), false);
        assert!(fav_idle.background.is_none());
        assert_eq!(fav_idle.effective_border().width, 0.0);

        let (fav_pinned, _, _) = tokens.secondary_btn_frame_styles(
            &["fav-item-btn"],
            WidgetState {
                pinned: true,
                selected: true,
                active: true,
                ..WidgetState::default()
            },
            true,
        );
        assert!(fav_pinned.background.is_some());
        assert_eq!(fav_pinned.effective_border().width, 0.0);

        for cls in ["plan-fmt-btn", "top-tool-btn", "power-btn", "ws-pill-btn"] {
            let (idle, _, _) =
                tokens.secondary_btn_frame_styles(&[cls], WidgetState::default(), false);
            assert!(idle.background.is_some(), "{} should have tonal bg", cls);
            assert_eq!(
                idle.effective_border().width,
                0.0,
                "{} must have zero visible border under Borderless Tonal",
                cls
            );
        }

        assert_eq!(
            tokens.card_frame_style().effective_border().width,
            0.0,
            "sys-card must have zero border under Borderless Tonal"
        );
    }

    #[test]
    fn outlined_css_resolves_visible_borders_on_controls_and_selected_nav() {
        let tokens = tokens_with_css("outlined", include_str!("../../../assets/css/outlined.css"));

        let (fmt_idle, _, _) =
            tokens.secondary_btn_frame_styles(&["plan-fmt-btn"], WidgetState::default(), false);
        assert_eq!(fmt_idle.effective_border().width, 1.0);
        assert!(fmt_idle.effective_border().color.a > 0.1);

        let (nav_sel, _, _) = tokens.secondary_btn_frame_styles(
            &["sidebar-nav-btn"],
            WidgetState {
                selected: true,
                ..WidgetState::default()
            },
            true,
        );
        assert_eq!(nav_sel.effective_border().width, 1.0);
        assert!(nav_sel.effective_border().color.a > 0.5);
    }

    #[test]
    fn style_pack_previews_differ_across_all_stock_and_custom_packs() {
        let pal = CssPalette::default();
        let tonal = build_style_pack_preview(
            &pal,
            1.0,
            "tonal",
            true,
            None,
            include_str!("../../../assets/css/tonal.css"),
        );
        let outlined = build_style_pack_preview(
            &pal,
            1.0,
            "outlined",
            true,
            None,
            include_str!("../../../assets/css/outlined.css"),
        );
        let pill = build_style_pack_preview(
            &pal,
            1.0,
            "pill",
            true,
            None,
            include_str!("../../../assets/css/pill.css"),
        );
        let solid = build_style_pack_preview(
            &pal,
            1.0,
            "solid",
            true,
            None,
            include_str!("../../../assets/css/solid.css"),
        );
        let neon = build_style_pack_preview(
            &pal,
            1.0,
            "neon",
            true,
            None,
            include_str!("../../../assets/css/neon.css"),
        );
        let ghost = build_style_pack_preview(
            &pal,
            1.0,
            "ghost",
            true,
            None,
            include_str!("../../../assets/css/ghost.css"),
        );

        assert_eq!(tonal.idle.radius.top_left, 7.0);
        assert_eq!(tonal.idle.effective_border().width, 0.0);

        assert_eq!(outlined.idle.effective_border().width, 1.0);
        assert!(outlined.idle.effective_border().color.a > 0.2);

        assert_eq!(pill.idle.radius.top_left, 999.0);
        assert_eq!(tonal.idle.radius.top_left, 7.0);

        assert_eq!(solid.idle.background, Some(Background::Color(pal.accent2)));
        assert_eq!(solid.idle.text_color, Some(pal.bg_contrast));

        assert!(!neon.idle.outer_shadows.is_empty());
        assert_eq!(neon.idle.text_color, Some(pal.accent2));

        assert!(ghost.idle.background.is_none());
        assert_eq!(ghost.idle.borders.top.width, 0.0);
        assert_eq!(ghost.idle.borders.bottom.width, 2.0);
        assert_eq!(ghost.active_idle.borders.bottom.width, 2.0);

        let custom_css = r#"
            .plan-fmt-btn.active {
                background-color: #102030;
                border: none;
                border-left: 3px solid @accent2;
                border-radius: 0px;
                box-shadow: inset 0px 0px 6px @accent;
                color: #abcdef;
                font-weight: bold;
            }
        "#;
        let custom = build_style_pack_preview(&pal, 1.0, "hyperdrive_hud", false, None, custom_css);
        assert_eq!(custom.idle.radius.top_left, 0.0);
        assert_eq!(custom.idle.borders.left.width, 3.0);
        assert_eq!(custom.idle.borders.top.width, 0.0);
        assert_eq!(custom.idle.inset_shadows.len(), 1);
        assert_eq!(custom.idle.text_color, Some(Color::from_rgb8(0xab, 0xcd, 0xef)));
        assert_eq!(custom.font_weight, font::Weight::Bold);
    }

    #[test]
    fn intern_font_name_is_idempotent_and_handles_defaults() {
        assert_eq!(intern_font_name(""), "Josefin Sans");
        assert_eq!(intern_font_name("  josefin sans  "), "Josefin Sans");
        assert_eq!(intern_font_name("meslolgl nerd font"), "MesloLGL Nerd Font");

        let a = intern_font_name("Anonymous Pro");
        let b = intern_font_name("Anonymous Pro");
        assert_eq!(a, "Anonymous Pro");
        assert_eq!(a.as_ptr(), b.as_ptr());
    }

    #[test]
    fn font_scale_and_row_h_scale_monotonically_within_bounds() {
        let mut cfg = AppConfig::default();
        let scales = [0.75, 0.80, 1.0, 1.35, 1.50];
        let mut prev_fs = 0.0_f32;
        let mut prev_row = 0.0_f32;
        for &s in &scales {
            cfg.font_scale = s;
            let tokens = resolve_tokens_from_config(&cfg);
            let fs11 = tokens.fs(11.0);
            let fs14 = tokens.fs(14.0);
            let row28 = tokens.row_h(28.0);
            assert!(fs11 >= 8.0);
            assert!(fs14 >= fs11);
            assert!(row28 >= 28.0);
            assert!(fs14 >= prev_fs);
            assert!(row28 >= prev_row);
            prev_fs = fs14;
            prev_row = row28;
        }
    }

    #[test]
    fn srgb_tint_matches_gtk4_srgb_blend_on_dark_and_light_themes() {
        let simulate_wgpu = |bg: Color, src: Color| -> (u8, u8, u8) {
            let a = src.a.clamp(0.0, 1.0);
            let r_lin = srgb_to_linear(bg.r) * (1.0 - a) + srgb_to_linear(src.r) * a;
            let g_lin = srgb_to_linear(bg.g) * (1.0 - a) + srgb_to_linear(src.g) * a;
            let b_lin = srgb_to_linear(bg.b) * (1.0 - a) + srgb_to_linear(src.b) * a;
            (
                (linear_to_srgb(r_lin) * 255.0).round() as u8,
                (linear_to_srgb(g_lin) * 255.0).round() as u8,
                (linear_to_srgb(b_lin) * 255.0).round() as u8,
            )
        };
        let gtk_srgb = |bg: Color, fg: Color, a: f32| -> (u8, u8, u8) {
            (
                ((bg.r * (1.0 - a) + fg.r * a) * 255.0).round() as u8,
                ((bg.g * (1.0 - a) + fg.g * a) * 255.0).round() as u8,
                ((bg.b * (1.0 - a) + fg.b * a) * 255.0).round() as u8,
            )
        };

        let dark_bg = Color::from_rgb8(0x14, 0x10, 0x16);
        let dark_fg = Color::from_rgb8(0xfe, 0xe4, 0xff);
        let dark_acc = Color::from_rgb8(0xe9, 0x75, 0xca);

        let fg08 = srgb_tint_for_linear_blend(dark_bg, dark_fg, 0.08);
        assert_eq!(simulate_wgpu(dark_bg, fg08), gtk_srgb(dark_bg, dark_fg, 0.08));
        assert_eq!(simulate_wgpu(dark_bg, fg08), (39, 33, 41));

        let acc24 = srgb_tint_for_linear_blend(dark_bg, dark_acc, 0.24);
        assert_eq!(simulate_wgpu(dark_bg, acc24), gtk_srgb(dark_bg, dark_acc, 0.24));
        assert_eq!(simulate_wgpu(dark_bg, acc24), (71, 40, 65));

        let light_bg = Color::from_rgb8(0xf3, 0xc6, 0xfb);
        let light_fg = Color::from_rgb8(0x33, 0x29, 0x36);
        let light_fg08 = srgb_tint_for_linear_blend(light_bg, light_fg, 0.08);
        assert_eq!(
            simulate_wgpu(light_bg, light_fg08),
            gtk_srgb(light_bg, light_fg, 0.08)
        );
    }

    #[test]
    fn tonal_buttons_and_inputs_have_moderate_radius_and_no_idle_pink_border() {
        let tokens = tokens_with_css("tonal", include_str!("../../../assets/css/tonal.css"));
        assert_eq!(tokens.button_radius, 7.0);
        assert!(tokens.button_radius < 9.0);

        let (ws_idle, _, _) =
            tokens.secondary_btn_frame_styles(&["ws-pill-btn"], WidgetState::default(), false);
        assert!(ws_idle.radius.top_left <= 6.0);

        let style_fn = tokens.input_style();
        let idle_input = style_fn(&tokens.iced_theme(), text_input::Status::Active);
        assert_eq!(idle_input.border.color, Color::TRANSPARENT);
    }

    #[test]
    fn text_contrast_tokens_and_on_accent_fg_meet_wcag_floors() {
        for preset in [
            "marshmellow-dark",
            "tokyo-night",
            "one-dark",
            "marshmellow-light",
            "catppuccin-mocha",
            "catppuccin-latte",
        ] {
            let mut cfg = AppConfig::default();
            cfg.theme_preset = preset.to_string();
            let tokens = resolve_tokens_from_config(&cfg);
            let muted = tokens.fg_muted();
            assert_eq!(muted.a, 1.0, "fg_muted alpha should be 1.0 for {}", preset);
            assert!(
                contrast_ratio(muted, tokens.bg_main(1.0)) >= 5.5,
                "fg_muted contrast too low on {}",
                preset
            );
            assert!(
                contrast_ratio(tokens.subnote_color(), tokens.bg_recessed(1.0)) >= 6.0,
                "subnote_color contrast too low on {}",
                preset
            );
            assert!(
                contrast_ratio(tokens.on_selection_fg(), tokens.selection(1.0)) >= 4.5,
                "on_selection_fg contrast too low on {}",
                preset
            );
            assert!(
                contrast_ratio(tokens.on_accent_fg(), tokens.accent(1.0)) >= 4.5,
                "on_accent_fg contrast too low on {}",
                preset
            );
        }
    }

    #[test]
    fn floating_elevation_and_recessed_wells_scale_safely_across_opacity_and_packs() {
        let mut prev_shadow_a = 0.0_f32;
        for alpha in [0.30_f64, 0.65, 0.99] {
            let mut cfg = AppConfig::default();
            cfg.theme_preset = "marshmellow-dark".to_string();
            cfg.hyprland.glass_opacity = alpha;
            for style_key in ["tonal", "outlined", "pill", "solid", "neon", "ghost"] {
                cfg.button_style = style_key.to_string();
                let tokens = resolve_tokens_from_config(&cfg);
                let hl = tokens.floating_top_highlight();
                assert!(
                    (0.04..=0.07).contains(&hl.color.a),
                    "dark top highlight alpha {} out of 4-7% band for {} at {}",
                    hl.color.a,
                    style_key,
                    alpha
                );
                let well = tokens.recessed_well_bg(0.90);
                let main_bg = tokens.bg_main(1.0);
                assert!(
                    relative_luminance(well) <= relative_luminance(main_bg),
                    "recessed well should be deeper than main bg for {}",
                    style_key
                );
                if style_key == "tonal" {
                    assert_eq!(tokens.recessed_card_frame_style().effective_border().width, 0.0);
                }
            }
            let tokens = resolve_tokens_from_config(&cfg);
            let sh = tokens.floating_elevation_shadow();
            assert!(sh.color.a >= prev_shadow_a);
            assert!(sh.offset_y > 0.0 && sh.blur > 0.0);
            prev_shadow_a = sh.color.a;
        }
    }
}
