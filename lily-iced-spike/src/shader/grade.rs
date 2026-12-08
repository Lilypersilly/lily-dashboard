#![allow(dead_code)]

use std::fs;

use iced::Color;

use crate::core::config::{self, AppConfig};

pub const COLOR_GRADE_PRESETS: &[(&str, &str)] = &[
    ("style", "Style Default"),
    ("none", "Off"),
    ("phosphor-green", "Phosphor Green"),
    ("amber-crt", "Amber CRT"),
    ("sepia", "Sepia"),
    ("high-contrast", "High Contrast"),
    ("monochrome", "Monochrome"),
    ("cyber-cool", "Cyber Cool"),
    ("warm-film", "Warm Film"),
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorGradeMatrix {
    pub enabled: bool,
    /// Row-major 4x4 matrix (`row r = input R,G,B,A`, `col c = output R,G,B,A`).
    pub matrix: [f32; 16],
    pub offset: [f32; 4],
}

impl Default for ColorGradeMatrix {
    fn default() -> Self {
        Self::identity()
    }
}

impl ColorGradeMatrix {
    pub const fn identity() -> Self {
        Self {
            enabled: false,
            matrix: [
                1.0, 0.0, 0.0, 0.0, // R_in
                0.0, 1.0, 0.0, 0.0, // G_in
                0.0, 0.0, 1.0, 0.0, // B_in
                0.0, 0.0, 0.0, 1.0, // A_in
            ],
            offset: [0.0, 0.0, 0.0, 0.0],
        }
    }

    pub fn apply_rgba(&self, rgba: [f32; 4]) -> [f32; 4] {
        if !self.enabled {
            return rgba;
        }
        let m = &self.matrix;
        let o = &self.offset;
        let r = (rgba[0] * m[0] + rgba[1] * m[4] + rgba[2] * m[8] + o[0]).clamp(0.0, 1.0);
        let g = (rgba[0] * m[1] + rgba[1] * m[5] + rgba[2] * m[9] + o[1]).clamp(0.0, 1.0);
        let b = (rgba[0] * m[2] + rgba[1] * m[6] + rgba[2] * m[10] + o[2]).clamp(0.0, 1.0);
        [r, g, b, rgba[3]]
    }

    pub fn apply_color(&self, c: Color) -> Color {
        if !self.enabled {
            return c;
        }
        let [r, g, b, a] = self.apply_rgba([c.r, c.g, c.b, c.a]);
        Color::from_rgba(r, g, b, a)
    }

    fn then(self, next: Self) -> Self {
        if !self.enabled {
            return next;
        }
        if !next.enabled {
            return self;
        }
        let mut m = [0.0f32; 16];
        for r in 0..4 {
            for c in 0..4 {
                let mut sum = 0.0f32;
                for k in 0..4 {
                    sum += self.matrix[r * 4 + k] * next.matrix[k * 4 + c];
                }
                m[r * 4 + c] = sum;
            }
        }
        let mut off = [0.0f32; 4];
        for c in 0..4 {
            let mut sum = next.offset[c];
            for k in 0..4 {
                sum += self.offset[k] * next.matrix[k * 4 + c];
            }
            off[c] = sum;
        }
        m[3] = 0.0;
        m[7] = 0.0;
        m[11] = 0.0;
        m[15] = 1.0;
        off[3] = 0.0;

        Self {
            enabled: true,
            matrix: m,
            offset: off,
        }
    }

    pub fn for_preset(key: &str) -> Option<Self> {
        let norm = key.trim().to_ascii_lowercase();
        match norm.as_str() {
            "" | "none" | "off" => Some(Self::identity()),
            "monochrome" => Some(Self {
                enabled: true,
                matrix: [
                    0.2126, 0.2126, 0.2126, 0.0, //
                    0.7152, 0.7152, 0.7152, 0.0, //
                    0.0722, 0.0722, 0.0722, 0.0, //
                    0.0, 0.0, 0.0, 1.0,
                ],
                offset: [0.0, 0.0, 0.0, 0.0],
            }),
            "phosphor-green" => Some(Self {
                enabled: true,
                matrix: [
                    0.08, 0.24, 0.07, 0.0, //
                    0.22, 0.82, 0.24, 0.0, //
                    0.03, 0.09, 0.04, 0.0, //
                    0.0, 0.0, 0.0, 1.0,
                ],
                offset: [0.0, 0.015, 0.004, 0.0],
            }),
            "amber-crt" => Some(Self {
                enabled: true,
                matrix: [
                    0.46, 0.29, 0.06, 0.0, //
                    0.62, 0.44, 0.11, 0.0, //
                    0.09, 0.06, 0.03, 0.0, //
                    0.0, 0.0, 0.0, 1.0,
                ],
                offset: [0.018, 0.008, 0.0, 0.0],
            }),
            "sepia" => Some(Self {
                enabled: true,
                matrix: [
                    0.393, 0.349, 0.272, 0.0, //
                    0.769, 0.686, 0.534, 0.0, //
                    0.189, 0.168, 0.131, 0.0, //
                    0.0, 0.0, 0.0, 1.0,
                ],
                offset: [0.0, 0.0, 0.0, 0.0],
            }),
            "high-contrast" => Some(Self::contrast(1.24).then(Self::brightness(-0.04))),
            "cyber-cool" => {
                Some(Self::saturation(1.12).then(Self::tint([0.36, 0.78, 1.0], 0.14)))
            }
            "warm-film" => Some(
                Self::contrast(1.06)
                    .then(Self::saturation(0.92))
                    .then(Self::tint([1.0, 0.72, 0.48], 0.12)),
            ),
            _ => None,
        }
    }

    pub fn contrast(c: f32) -> Self {
        if (c - 1.0).abs() < 1e-4 {
            return Self::identity();
        }
        let t = 0.5 * (1.0 - c);
        Self {
            enabled: true,
            matrix: [
                c, 0.0, 0.0, 0.0, //
                0.0, c, 0.0, 0.0, //
                0.0, 0.0, c, 0.0, //
                0.0, 0.0, 0.0, 1.0,
            ],
            offset: [t, t, t, 0.0],
        }
    }

    pub fn brightness(b: f32) -> Self {
        if b.abs() < 1e-4 {
            return Self::identity();
        }
        Self {
            enabled: true,
            matrix: Self::identity().matrix,
            offset: [b, b, b, 0.0],
        }
    }

    pub fn saturation(s: f32) -> Self {
        if (s - 1.0).abs() < 1e-4 {
            return Self::identity();
        }
        let inv = 1.0 - s;
        let r = 0.2126 * inv;
        let g = 0.7152 * inv;
        let b = 0.0722 * inv;
        Self {
            enabled: true,
            matrix: [
                r + s, r, r, 0.0, //
                g, g + s, g, 0.0, //
                b, b, b + s, 0.0, //
                0.0, 0.0, 0.0, 1.0,
            ],
            offset: [0.0, 0.0, 0.0, 0.0],
        }
    }

    pub fn tint(rgb: [f32; 3], strength: f32) -> Self {
        let a = strength.clamp(0.0, 1.0);
        if a <= 1e-4 {
            return Self::identity();
        }
        let keep = 1.0 - a;
        Self {
            enabled: true,
            matrix: [
                keep, 0.0, 0.0, 0.0, //
                0.0, keep, 0.0, 0.0, //
                0.0, 0.0, keep, 0.0, //
                0.0, 0.0, 0.0, 1.0,
            ],
            offset: [rgb[0] * a, rgb[1] * a, rgb[2] * a, 0.0],
        }
    }
}

fn parse_hex_rgb(raw: &str) -> Option<[f32; 3]> {
    let clean = raw.trim().trim_start_matches('#');
    if clean.len() != 6 || !clean.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&clean[0..2], 16).ok()? as f32 / 255.0;
    let g = u8::from_str_radix(&clean[2..4], 16).ok()? as f32 / 255.0;
    let b = u8::from_str_radix(&clean[4..6], 16).ok()? as f32 / 255.0;
    Some([r, g, b])
}

pub fn parse_grade_conf(raw: &str) -> (ColorGradeMatrix, Option<String>) {
    let mut grade = ColorGradeMatrix::identity();
    let mut contrast = 1.0f32;
    let mut brightness = 0.0f32;
    let mut saturation = 1.0f32;
    let mut tint_rgb: Option<[f32; 3]> = None;
    let mut tint_strength = 0.0f32;
    let mut warnings: Vec<String> = Vec::new();

    for (idx, line) in raw.lines().enumerate() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with(';') {
            continue;
        }
        let Some((k_raw, v_raw)) = t.split_once('=') else {
            warnings.push(format!("line {}: expected key = value", idx + 1));
            continue;
        };
        let key = k_raw.trim().to_ascii_lowercase();
        let v_trim = v_raw.trim();
        let val = if let Some(rest) = v_trim.strip_prefix('#') {
            if let Some(pos) = rest.find(" #") {
                &v_trim[..1 + pos]
            } else {
                v_trim
            }
        } else {
            v_trim.split(" #").next().unwrap_or(v_trim)
        }
        .trim();

        match key.as_str() {
            "preset" => {
                if let Some(p) = ColorGradeMatrix::for_preset(val) {
                    grade = p;
                } else {
                    warnings.push(format!("line {}: unknown preset '{}'", idx + 1, val));
                }
            }
            "contrast" => match val.parse::<f32>() {
                Ok(v) if v.is_finite() => contrast = v.clamp(0.2, 2.5),
                _ => warnings.push(format!("line {}: invalid contrast '{}'", idx + 1, val)),
            },
            "brightness" => match val.parse::<f32>() {
                Ok(v) if v.is_finite() => brightness = v.clamp(-0.6, 0.6),
                _ => warnings.push(format!("line {}: invalid brightness '{}'", idx + 1, val)),
            },
            "saturation" => match val.parse::<f32>() {
                Ok(v) if v.is_finite() => saturation = v.clamp(0.0, 2.5),
                _ => warnings.push(format!("line {}: invalid saturation '{}'", idx + 1, val)),
            },
            "tint" => {
                if let Some(rgb) = parse_hex_rgb(val) {
                    tint_rgb = Some(rgb);
                } else {
                    warnings.push(format!("line {}: invalid hex tint '{}'", idx + 1, val));
                }
            }
            "tint_strength" => match val.parse::<f32>() {
                Ok(v) if v.is_finite() => tint_strength = v.clamp(0.0, 1.0),
                _ => warnings.push(format!("line {}: invalid tint_strength '{}'", idx + 1, val)),
            },
            other => {
                warnings.push(format!("line {}: unknown key '{}'", idx + 1, other));
            }
        }
    }

    grade = grade
        .then(ColorGradeMatrix::saturation(saturation))
        .then(ColorGradeMatrix::contrast(contrast))
        .then(ColorGradeMatrix::brightness(brightness));

    if let Some(rgb) = tint_rgb {
        let strength = if tint_strength > 0.0 {
            tint_strength
        } else {
            0.16
        };
        grade = grade.then(ColorGradeMatrix::tint(rgb, strength));
    }

    let err = if warnings.is_empty() {
        None
    } else {
        Some(warnings.join("; "))
    };
    (grade, err)
}

pub fn active_shader_style_key(cfg: &AppConfig) -> Option<String> {
    if cfg.shader_unlinked {
        let trimmed = cfg.shader_style.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
            None
        } else {
            Some(trimmed.to_string())
        }
    } else {
        let trimmed = cfg.button_style.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
}

pub fn resolve_active_grade(cfg: &AppConfig) -> (ColorGradeMatrix, Option<String>) {
    let key = cfg.color_grade_preset.trim().to_ascii_lowercase();
    if key == "style" || key.is_empty() {
        if let Some(style_key) = active_shader_style_key(cfg) {
            if let Some(conf_path) = config::style_grade_conf_path(&style_key) {
                if let Ok(raw) = fs::read_to_string(&conf_path) {
                    return parse_grade_conf(&raw);
                }
            }
        }
        return (ColorGradeMatrix::identity(), None);
    }
    match ColorGradeMatrix::for_preset(&key) {
        Some(m) => (m, None),
        None => (
            ColorGradeMatrix::identity(),
            Some(format!("Unknown color grade preset '{}'", cfg.color_grade_preset)),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grade_conf_parses_and_transforms() {
        let (grade, err) = parse_grade_conf("preset = monochrome\ncontrast = 1.1\n");
        assert!(err.is_none());
        assert!(grade.enabled);
        let out = grade.apply_rgba([0.8, 0.2, 0.2, 0.75]);
        assert!((out[0] - out[1]).abs() < 1e-4);
        assert!((out[1] - out[2]).abs() < 1e-4);
        assert!((out[3] - 0.75).abs() < 1e-6);
    }
}
