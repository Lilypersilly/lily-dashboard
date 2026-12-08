#![allow(dead_code)]

//! Runtime compositor blur helper for `lily-iced-dashboard` and future `lily-iced-*`
//! floating layer-shell surfaces.
//!
//! `exwlshellev-0.21.4` unconditionally attaches `ext_background_effect_surface_v1` on surface
//! creation, so `BlurOption::Region` (sliced into rounded-corner horizontal strips via
//! `rounded_rect_to_region_strips`) must ALWAYS be submitted on Hyprland 0.56+ as well as
//! non-Hyprland compositors, alongside Hyprlua `hl.layer_rule` / classic `layerrule` with
//! `ignore_alpha = 0.25`. Never modifies `~/.config/hypr/*.lua` or `hyprland.conf`.

use std::process::Command;
use std::sync::atomic::{AtomicU8, Ordering};

use iced_exwlshell::reexport::{BlurOption, BlurRegion};

use crate::core::config;
use crate::core::layout::ResolvedRect;

pub const DEFAULT_IGNORE_ALPHA: f32 = 0.25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BlurPath {
    None = 0,
    Hyprlua = 1,
    HyprlandClassic = 2,
    WaylandBackgroundEffect = 3,
}

impl BlurPath {
    pub fn label(self) -> &'static str {
        match self {
            Self::Hyprlua => "Hyprlua (hl.layer_rule + ext-background-effect-v1 strips)",
            Self::HyprlandClassic => "Classic Hyprland (layerrule + ext-background-effect-v1 strips)",
            Self::WaylandBackgroundEffect => "Wayland ext-background-effect-v1 (BlurOption::Region)",
            Self::None => "ext-background-effect-v1 (Hyprland IPC unreachable)",
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Hyprlua,
            2 => Self::HyprlandClassic,
            3 => Self::WaylandBackgroundEffect,
            _ => Self::None,
        }
    }
}

static LAST_BLUR_PATH: AtomicU8 = AtomicU8::new(BlurPath::None as u8);

pub fn current_blur_path() -> BlurPath {
    BlurPath::from_u8(LAST_BLUR_PATH.load(Ordering::Relaxed))
}

pub fn is_hyprland_session() -> bool {
    let has_sig = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    has_sig && crate::core::bin_exists("hyprctl")
}

pub fn sanitize_namespace(ns: &str) -> String {
    let cleaned: String = ns
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    if cleaned.is_empty() {
        "lily-iced-surface".to_string()
    } else {
        cleaned
    }
}

pub fn hyprlua_layer_rule_expr(namespace: &str, ignore_alpha: f32) -> String {
    let ns = sanitize_namespace(namespace);
    let alpha = ignore_alpha.clamp(0.0, 1.0);
    format!(
        "hl.layer_rule({{ name = \"{ns}-blur\", match = {{ namespace = \"^{ns}$\" }}, blur = true, blur_popups = true, ignore_alpha = {alpha:.2} }})"
    )
}

pub fn classic_named_layer_rule_batch(namespace: &str, ignore_alpha: f32) -> String {
    let ns = sanitize_namespace(namespace);
    let alpha = ignore_alpha.clamp(0.0, 1.0);
    format!(
        "keyword layerrule[{ns}-blur]:match:namespace ^{ns}$ ; \
         keyword layerrule[{ns}-blur]:blur on ; \
         keyword layerrule[{ns}-blur]:blur_popups on ; \
         keyword layerrule[{ns}-blur]:ignore_alpha {alpha:.2}"
    )
}

pub fn classic_inline_layer_rule_batch(namespace: &str, ignore_alpha: f32) -> String {
    let ns = sanitize_namespace(namespace);
    let alpha = ignore_alpha.clamp(0.0, 1.0);
    format!(
        "keyword layerrule blur on, match:namespace ^{ns}$ ; \
         keyword layerrule blur_popups on, match:namespace ^{ns}$ ; \
         keyword layerrule ignore_alpha {alpha:.2}, match:namespace ^{ns}$"
    )
}

fn hyprctl_output_ok(output: &std::process::Output) -> bool {
    if !output.status.success() {
        return false;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    let has_err = |s: &str| {
        s.contains("couldn't connect")
            || s.contains("unknown")
            || s.contains("invalid")
            || s.contains("error")
    };
    !has_err(&stdout) && !has_err(&stderr)
}

pub fn apply_surface_blur(namespace: &str) -> BlurPath {
    apply_surface_blur_with_alpha(namespace, DEFAULT_IGNORE_ALPHA)
}

pub fn apply_surface_blur_with_alpha(namespace: &str, ignore_alpha: f32) -> BlurPath {
    let ns = sanitize_namespace(namespace);
    let path = if !is_hyprland_session() {
        BlurPath::WaylandBackgroundEffect
    } else {
        let mut resolved = BlurPath::None;

        if config::is_hyprlua() {
            let expr = hyprlua_layer_rule_expr(&ns, ignore_alpha);
            if let Ok(out) = Command::new("hyprctl").args(["eval", &expr]).output() {
                if hyprctl_output_ok(&out) {
                    resolved = BlurPath::Hyprlua;
                }
            }
        }

        if resolved == BlurPath::None {
            let named_batch = classic_named_layer_rule_batch(&ns, ignore_alpha);
            let named_ok = Command::new("hyprctl")
                .args(["--batch", &named_batch])
                .output()
                .map(|out| hyprctl_output_ok(&out))
                .unwrap_or(false);
            if named_ok {
                resolved = BlurPath::HyprlandClassic;
            } else {
                let inline_batch = classic_inline_layer_rule_batch(&ns, ignore_alpha);
                let inline_ok = Command::new("hyprctl")
                    .args(["--batch", &inline_batch])
                    .output()
                    .map(|out| hyprctl_output_ok(&out))
                    .unwrap_or(false);
                if inline_ok {
                    resolved = BlurPath::HyprlandClassic;
                }
            }
        }

        if resolved == BlurPath::None {
            eprintln!(
                "[lily-iced] blur: Hyprland IPC unavailable for namespace '{}'; relying on ext-background-effect-v1 strips",
                ns
            );
        }
        resolved
    };

    LAST_BLUR_PATH.store(path as u8, Ordering::Relaxed);
    path
}

pub fn blur_option_for_rects(rects: &[ResolvedRect]) -> BlurOption {
    let regions: Vec<BlurRegion> = rects
        .iter()
        .filter(|r| r.w > 0 && r.h > 0)
        .map(|r| BlurRegion {
            x: r.x,
            y: r.y,
            width: r.w,
            height: r.h,
        })
        .collect();
    if regions.is_empty() {
        BlurOption::None
    } else {
        BlurOption::Region(regions)
    }
}

fn corner_inset(r: f32, dist_from_edge: f32) -> i32 {
    if r < 1.0 || dist_from_edge >= r {
        return 0;
    }
    let dy = r - dist_from_edge;
    let dx = (r * r - dy * dy).max(0.0).sqrt();
    (r - dx).ceil().max(0.0) as i32
}

/// Slices a rounded rectangle (`radii = [top_left, top_right, bottom_right, bottom_left]`)
/// into 1 (when sharp) or ~5–7 inscribed horizontal strips so `ext-background-effect-v1`
/// never bleeds square blur past rounded island corners.
pub fn rounded_rect_corners_to_region_strips(
    rect: ResolvedRect,
    radii: [f32; 4],
) -> Vec<BlurRegion> {
    if rect.w <= 0 || rect.h <= 0 {
        return Vec::new();
    }

    let half_min = (rect.w as f32 * 0.5).min(rect.h as f32 * 0.5);
    let tl = radii[0].clamp(0.0, half_min);
    let tr = radii[1].clamp(0.0, half_min);
    let br = radii[2].clamp(0.0, half_min);
    let bl = radii[3].clamp(0.0, half_min);

    let max_r = tl.max(tr).max(br).max(bl);
    if max_r < 1.5 {
        return vec![BlurRegion {
            x: rect.x,
            y: rect.y,
            width: rect.w,
            height: rect.h,
        }];
    }

    let top_r = (tl.max(tr).round() as i32).min(rect.h / 2);
    let bot_r = (bl.max(br).round() as i32).min(rect.h - top_r);

    let arc_bands = |r: i32| -> i32 {
        if r <= 0 {
            0
        } else if r <= 4 {
            2
        } else {
            3
        }
    };

    let top_bands = arc_bands(top_r);
    let bot_bands = arc_bands(bot_r);

    let mut strips = Vec::with_capacity((top_bands + 1 + bot_bands) as usize);

    for i in 0..top_bands {
        let y0 = (i * top_r) / top_bands;
        let y1 = ((i + 1) * top_r) / top_bands;
        let h = y1 - y0;
        if h <= 0 {
            continue;
        }
        let left_in = corner_inset(tl, y0 as f32);
        let right_in = corner_inset(tr, y0 as f32);
        let w = rect.w - left_in - right_in;
        if w > 0 {
            strips.push(BlurRegion {
                x: rect.x + left_in,
                y: rect.y + y0,
                width: w,
                height: h,
            });
        }
    }

    let center_end = rect.h - bot_r;
    let center_h = center_end - top_r;
    if center_h > 0 {
        strips.push(BlurRegion {
            x: rect.x,
            y: rect.y + top_r,
            width: rect.w,
            height: center_h,
        });
    }

    for i in (0..bot_bands).rev() {
        let d = (i * bot_r) / bot_bands;
        let d_next = ((i + 1) * bot_r) / bot_bands;
        let h = d_next - d;
        if h <= 0 {
            continue;
        }
        let left_in = corner_inset(bl, d as f32);
        let right_in = corner_inset(br, d as f32);
        let w = rect.w - left_in - right_in;
        if w > 0 {
            strips.push(BlurRegion {
                x: rect.x + left_in,
                y: rect.y + rect.h - d_next,
                width: w,
                height: h,
            });
        }
    }

    strips
}

pub fn rounded_rect_to_region_strips(rect: ResolvedRect, radius: f32) -> Vec<BlurRegion> {
    rounded_rect_corners_to_region_strips(rect, [radius; 4])
}

pub fn blur_option_for_rounded_rects(rects: &[(ResolvedRect, [f32; 4])]) -> BlurOption {
    let mut regions = Vec::new();
    for &(rect, radii) in rects {
        regions.extend(rounded_rect_corners_to_region_strips(rect, radii));
    }
    if regions.is_empty() {
        BlurOption::None
    } else {
        BlurOption::Region(regions)
    }
}

pub fn blur_option_for_rects_with_radius(rects: &[ResolvedRect], radius: f32) -> BlurOption {
    let mut regions = Vec::new();
    for &rect in rects {
        regions.extend(rounded_rect_to_region_strips(rect, radius));
    }
    if regions.is_empty() {
        BlurOption::None
    } else {
        BlurOption::Region(regions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_namespace_strips_unsafe_chars() {
        assert_eq!(sanitize_namespace("  lily-iced-dashboard  "), "lily-iced-dashboard");
        assert_eq!(sanitize_namespace("lily$iced;rm -rf"), "lilyicedrm-rf");
        assert_eq!(sanitize_namespace("!!!"), "lily-iced-surface");
    }

    #[test]
    fn hyprlua_layer_rule_matches_expected_syntax() {
        let expr = hyprlua_layer_rule_expr("lily-iced-dashboard", DEFAULT_IGNORE_ALPHA);
        assert_eq!(
            expr,
            "hl.layer_rule({ name = \"lily-iced-dashboard-blur\", match = { namespace = \"^lily-iced-dashboard$\" }, blur = true, blur_popups = true, ignore_alpha = 0.25 })"
        );
    }

    #[test]
    fn classic_batches_include_namespace_and_ignore_alpha() {
        let named = classic_named_layer_rule_batch("lily-iced-osd", DEFAULT_IGNORE_ALPHA);
        assert!(named.contains("layerrule[lily-iced-osd-blur]:match:namespace ^lily-iced-osd$"));
        assert!(named.contains("layerrule[lily-iced-osd-blur]:blur on"));
        assert!(named.contains("layerrule[lily-iced-osd-blur]:blur_popups on"));
        assert!(named.contains("layerrule[lily-iced-osd-blur]:ignore_alpha 0.25"));

        let inline = classic_inline_layer_rule_batch("lily-iced-osd", DEFAULT_IGNORE_ALPHA);
        assert!(inline.contains("keyword layerrule blur on, match:namespace ^lily-iced-osd$"));
        assert!(inline.contains("keyword layerrule ignore_alpha 0.25, match:namespace ^lily-iced-osd$"));
    }

    #[test]
    fn blur_option_for_rects_filters_empty_and_maps_regions() {
        assert_eq!(blur_option_for_rects(&[]), BlurOption::None);
        assert_eq!(
            blur_option_for_rects(&[ResolvedRect {
                x: 0,
                y: 0,
                w: 0,
                h: 20,
            }]),
            BlurOption::None
        );

        let opt = blur_option_for_rects(&[
            ResolvedRect {
                x: 12,
                y: 12,
                w: 500,
                h: 44,
            },
            ResolvedRect {
                x: 12,
                y: 68,
                w: 148,
                h: 900,
            },
        ]);
        assert_eq!(
            opt,
            BlurOption::Region(vec![
                BlurRegion {
                    x: 12,
                    y: 12,
                    width: 500,
                    height: 44,
                },
                BlurRegion {
                    x: 12,
                    y: 68,
                    width: 148,
                    height: 900,
                },
            ])
        );
    }

    #[test]
    fn rounded_rect_strips_handle_sharp_rounded_and_pill_radii() {
        let rect = ResolvedRect {
            x: 20,
            y: 40,
            w: 400,
            h: 600,
        };

        // Sharp theme (0px radius) -> single exact rect
        let sharp = rounded_rect_to_region_strips(rect, 0.0);
        assert_eq!(sharp.len(), 1);
        assert_eq!(
            sharp[0],
            BlurRegion {
                x: 20,
                y: 40,
                width: 400,
                height: 600,
            }
        );

        // Standard rounded rect (16px) -> 7 strips (3 top + 1 center + 3 bottom)
        let rounded = rounded_rect_to_region_strips(rect, 16.0);
        assert_eq!(rounded.len(), 7);
        assert_eq!(rounded[0].y, 40);
        assert!(rounded[0].width < rounded[3].width);
        assert_eq!(rounded[3].width, 400);
        assert!(rounded[6].width < rounded[3].width);

        // Verify contiguous vertical coverage and inscribed corner bounds
        let mut cur_y = rect.y;
        for strip in &rounded {
            assert_eq!(strip.y, cur_y);
            assert!(strip.width > 0 && strip.height > 0);
            assert!(strip.x >= rect.x && strip.x + strip.width <= rect.x + rect.w);
            cur_y += strip.height;
        }
        assert_eq!(cur_y, rect.y + rect.h);

        // Verify top-most strip corner is inside the 16px quarter-circle arc
        let top_strip = &rounded[0];
        let inset = top_strip.x - rect.x;
        assert!(inset >= 16);

        // Small radius (3px) -> 5 strips
        let small = rounded_rect_to_region_strips(rect, 3.0);
        assert_eq!(small.len(), 5);

        // Pill radius clamping (999px on 120x32)
        let pill = rounded_rect_to_region_strips(
            ResolvedRect {
                x: 0,
                y: 0,
                w: 120,
                h: 32,
            },
            999.0,
        );
        assert!(!pill.is_empty());
        for s in &pill {
            assert!(s.width > 0 && s.height > 0);
            assert!(s.x >= 0 && s.x + s.width <= 120);
        }

        // Empty input -> BlurOption::None
        assert_eq!(blur_option_for_rounded_rects(&[]), BlurOption::None);
    }
}
