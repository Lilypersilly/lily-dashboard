use naga::back::wgsl::{write_string, WriterFlags};
use naga::front::glsl::{Frontend, Options};
use naga::valid::{Capabilities, ValidationFlags, Validator};
use naga::ShaderStage;

/// Fullscreen triangle vertex shader paired with naga-translated GLSL fragment shaders.
///
/// Outputs `uv` with a bottom-left origin `(0, 0)` -> top-right `(1, 1)` to match
/// OpenGL / GTK4 GLSL `v_uv` and `u_mouse` conventions.
pub const GLSL_COMPAT_VERTEX_WGSL: &str = r#"
struct VertexOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VertexOut {
    let x = f32(i32(idx & 1u) * 4 - 1);
    let y = f32(i32(idx & 2u) * 2 - 1);
    var out: VertexOut;
    out.pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>((x + 1.0) * 0.5, (y + 1.0) * 0.5);
    return out;
}
"#;

const GLSL_PRELUDE: &str = "\
#version 450
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 fragColor;
layout(set = 0, binding = 0, std140) uniform Uniforms {
    vec2 u_resolution;
    vec2 u_mouse;
    float u_time;
    float u_scale;
    float u_drawer_progress;
    float u_event_pulse;
    vec4 u_bg_main;
    vec4 u_bg_pill;
    vec4 u_fg_main;
    vec4 u_accent;
    vec4 u_accent2;
    vec4 u_selection;
};
";

const BUILTIN_UNIFORM_NAMES: &[&str] = &[
    "u_resolution",
    "u_mouse",
    "u_time",
    "u_scale",
    "u_drawer_progress",
    "u_event_pulse",
    "u_bg_main",
    "u_bg_pill",
    "u_fg_main",
    "u_accent",
    "u_accent2",
    "u_selection",
];

fn contains_identifier(source: &str, ident: &str) -> bool {
    let mut start = 0usize;
    while let Some(pos) = source[start..].find(ident) {
        let abs = start + pos;
        let before_ok = abs == 0
            || !source[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let after_idx = abs + ident.len();
        let after_ok = after_idx >= source.len()
            || !source[after_idx..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        if before_ok && after_ok {
            return true;
        }
        start = abs + ident.len();
    }
    false
}

fn has_void_main(source: &str) -> bool {
    let mut start = 0usize;
    while let Some(pos) = source[start..].find("void") {
        let abs = start + pos;
        let before_ok = abs == 0
            || !source[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        if before_ok {
            let after_void = source[abs + 4..].trim_start();
            if let Some(after_main) = after_void.strip_prefix("main") {
                if after_main.trim_start().starts_with('(') {
                    return true;
                }
            }
        }
        start = abs + 4;
    }
    false
}

fn strip_inline_comment(line: &str) -> &str {
    line.split("//").next().unwrap_or(line).trim()
}

fn is_standalone_varying_decl(code: &str, qualifier: &str, var_name: &str) -> bool {
    if !code.ends_with(';') {
        return false;
    }
    let without_semi = code[..code.len() - 1].trim();
    // Ignore layout(...) prefix if present
    let after_layout = if let Some(rest) = without_semi.strip_prefix("layout") {
        if let Some(close) = rest.find(')') {
            rest[close + 1..].trim()
        } else {
            return false;
        }
    } else {
        without_semi
    };

    let tokens: Vec<&str> = after_layout.split_whitespace().collect();
    if tokens.len() < 3 {
        return false;
    }
    // Accept optional interpolation / precision qualifiers before/after `in`/`out`.
    let has_qual = tokens.contains(&qualifier);
    let last = tokens.last().copied().unwrap_or("");
    has_qual && last == var_name
}

fn is_builtin_uniform_decl(code: &str) -> bool {
    if !code.ends_with(';') {
        return false;
    }
    let without_semi = code[..code.len() - 1].trim();
    // Skip uniform blocks (`uniform Name { ... }`)
    if without_semi.contains('{') || without_semi.contains('}') {
        return false;
    }
    let mut rest = without_semi;
    if let Some(after_layout) = rest.strip_prefix("layout") {
        if let Some(close) = after_layout.find(')') {
            rest = after_layout[close + 1..].trim();
        } else {
            return false;
        }
    }
    let Some(after_uniform) = rest.strip_prefix("uniform") else {
        return false;
    };
    if !after_uniform.starts_with(char::is_whitespace) {
        return false;
    }
    let after_uniform = after_uniform.trim();
    // Expect `[precision] <type> <name1>[, <name2> ...]`
    let mut parts = after_uniform.split_whitespace();
    let Some(first_tok) = parts.next() else {
        return false;
    };
    let type_and_names = if matches!(first_tok, "lowp" | "mediump" | "highp") {
        after_uniform[first_tok.len()..].trim()
    } else {
        after_uniform
    };
    let Some(type_tok) = type_and_names.split_whitespace().next() else {
        return false;
    };
    let names_part = type_and_names[type_tok.len()..].trim();
    if names_part.is_empty() {
        return false;
    }
    let mut any_name = false;
    for raw_name in names_part.split(',') {
        let name = raw_name.trim();
        if name.is_empty() || !BUILTIN_UNIFORM_NAMES.contains(&name) {
            return false;
        }
        any_name = true;
    }
    any_name
}

/// Preprocesses a GTK4/Shadertoy `.frag` source into Vulkan GLSL 450 compatible with `naga`:
/// - Strips `#version` and `precision` directives, standalone `in ... v_uv;`, `out ... fragColor;`,
///   and bare built-in `uniform` declarations.
/// - Injects `#version 450`, `layout(location = 0) in vec2 v_uv;`, `layout(location = 0) out vec4 fragColor;`,
///   and the unnamed 128-byte std140 `Uniforms` block matching `ShaderUniforms`.
/// - Auto-wraps `void mainImage(out vec4, in vec2)` when `void main()` is omitted.
pub fn preprocess_glsl_fragment(raw: &str) -> String {
    let trimmed = raw.trim_start_matches('\u{feff}');
    let mut filtered_lines = Vec::new();

    for line in trimmed.lines() {
        let t = line.trim();
        let code = strip_inline_comment(t);
        if t.starts_with("#version")
            || (code.starts_with("precision ") && code.ends_with(';'))
            || is_standalone_varying_decl(code, "in", "v_uv")
            || is_standalone_varying_decl(code, "out", "fragColor")
            || is_builtin_uniform_decl(code)
        {
            filtered_lines.push(String::new());
            continue;
        }
        filtered_lines.push(line.to_string());
    }

    let mut out = String::from(GLSL_PRELUDE);
    out.push('\n');
    out.push_str(&filtered_lines.join("\n"));

    if contains_identifier(&out, "mainImage") && !has_void_main(&out) {
        out.push_str("\nvoid main() { mainImage(fragColor, v_uv * u_resolution); }\n");
    } else if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Translates a `.frag` GLSL shader into fragment-stage WGSL (`@fragment fn main`) via `naga`.
pub fn translate_glsl_fragment_to_wgsl(raw_glsl: &str) -> Result<String, String> {
    let source = preprocess_glsl_fragment(raw_glsl);

    let mut frontend = Frontend::default();
    let options = Options::from(ShaderStage::Fragment);
    let module = frontend
        .parse(&options, &source)
        .map_err(|errs| format!("GLSL parse error:\n{}", errs.emit_to_string(&source).trim()))?;

    let mut validator = Validator::new(ValidationFlags::all(), Capabilities::empty());
    let info = validator
        .validate(&module)
        .map_err(|err| format!("GLSL validation error:\n{}", err.emit_to_string(&source).trim()))?;

    let wgsl = write_string(&module, &info, WriterFlags::empty())
        .map_err(|err| format!("WGSL emit error: {}", err))?;

    Ok(wgsl)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::ShaderUniforms;

    const GTK4_STARTER_BACKDROP_FRAG: &str = r#"// Lily Dashboard Style Backdrop Shader (backdrop.frag)
void main() {
    vec2 uv = v_uv;
    float t = u_time * 0.28;

    float wave1 = sin(uv.x * 3.4 + t) * cos(uv.y * 2.6 - t * 0.7);
    float wave2 = sin((uv.x + uv.y) * 4.2 - t * 1.15) * 0.5 + 0.5;
    float blend = clamp(0.5 + 0.35 * wave1 + 0.25 * (wave2 - 0.5), 0.0, 1.0);

    vec3 base_col = mix(u_bg_main.rgb, u_bg_pill.rgb, 0.35);
    vec3 glow_col = mix(u_accent.rgb, u_accent2.rgb, blend);

    float dist_m = distance(uv, u_mouse);
    float mouse_glow = exp(-dist_m * 4.5) * 0.22;
    float ripple = sin(dist_m * 28.0 - u_time * 10.0) * 0.5 + 0.5;
    float pulse = u_event_pulse * exp(-dist_m * 3.0) * (0.28 + 0.22 * ripple);

    vec3 col = mix(base_col, glow_col, 0.18 + 0.14 * wave2 + mouse_glow + pulse);
    float alpha = (0.36 + 0.10 * wave2 + mouse_glow * 0.5) * clamp(u_drawer_progress, 0.0, 1.0);
    fragColor = vec4(col * alpha, alpha);
}
"#;

    const GTK4_STARTER_OVERLAY_FRAG: &str = r#"// Lily Dashboard Style Overlay Shader (overlay.frag)
void main() {
    vec2 uv = v_uv;
    vec2 px = uv * u_resolution;

    float scan = 0.5 + 0.5 * sin(px.y * (3.14159265 / max(1.0, u_scale)));
    float scan_alpha = scan * 0.045;

    vec2 centered = uv * 2.0 - 1.0;
    float vig = smoothstep(0.55, 1.45, dot(centered, centered)) * 0.14;

    float sweep_y = fract(1.0 - u_event_pulse * 0.9);
    float sweep = exp(-abs(uv.y - sweep_y) * 48.0) * u_event_pulse * 0.22;

    vec3 tint = mix(vec3(0.0), u_accent2.rgb, clamp(sweep * 4.0, 0.0, 1.0));
    float alpha = clamp(scan_alpha + vig + sweep, 0.0, 0.45) * clamp(u_drawer_progress, 0.0, 1.0);
    fragColor = vec4(tint * alpha, alpha);
}
"#;

    #[test]
    fn verifies_uniform_block_size_128_bytes() {
        assert_eq!(std::mem::size_of::<ShaderUniforms>(), 128);
    }

    #[test]
    fn translates_gtk4_starter_backdrop_frag() {
        let wgsl = translate_glsl_fragment_to_wgsl(GTK4_STARTER_BACKDROP_FRAG)
            .expect("starter backdrop.frag must translate");
        assert!(wgsl.contains("@fragment"));
        assert!(wgsl.contains("fn main"));
    }

    #[test]
    fn translates_gtk4_starter_overlay_frag() {
        let wgsl = translate_glsl_fragment_to_wgsl(GTK4_STARTER_OVERLAY_FRAG)
            .expect("starter overlay.frag must translate");
        assert!(wgsl.contains("@fragment"));
        assert!(wgsl.contains("fn main"));
    }

    #[test]
    fn auto_wraps_shadertoy_main_image() {
        let src = r#"
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / max(u_resolution, vec2(1.0));
    fragColor = vec4(uv, 0.5 + 0.5 * sin(u_time), 1.0);
}
"#;
        let wgsl = translate_glsl_fragment_to_wgsl(src).expect("mainImage wrapper must translate");
        assert!(wgsl.contains("@fragment"));
        assert!(wgsl.contains("fn main"));
    }

    #[test]
    fn strips_legacy_version_precision_and_bare_uniforms() {
        let src = r#"#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 fragColor;
uniform float u_time;
uniform vec2 u_resolution;
uniform vec4 u_accent;

void main() {
    fragColor = vec4(v_uv, abs(sin(u_time)), u_accent.a);
}
"#;
        let wgsl = translate_glsl_fragment_to_wgsl(src)
            .expect("legacy #version 300 es shader with bare uniforms must translate");
        assert!(wgsl.contains("@fragment"));
    }

    #[test]
    fn reports_diagnostic_error_without_panicking() {
        let bad = "void main() { fragColor = unknown_symbol + 1.0; }";
        let err = translate_glsl_fragment_to_wgsl(bad).unwrap_err();
        assert!(
            err.contains("GLSL parse error") || err.contains("GLSL validation error"),
            "unexpected error format: {}",
            err
        );
    }

    #[test]
    fn translates_installed_user_frag_shaders_if_present() {
        let styles_dir = crate::core::lily_config_dir().join("styles");
        if !styles_dir.is_dir() {
            println!("No user styles directory at {}", styles_dir.display());
            return;
        }
        let mut checked = 0usize;
        if let Ok(entries) = std::fs::read_dir(&styles_dir) {
            for entry in entries.flatten() {
                let shaders_dir = entry.path().join("shaders");
                if !shaders_dir.is_dir() {
                    continue;
                }
                for name in ["backdrop.frag", "overlay.frag"] {
                    let candidate = shaders_dir.join(name);
                    if candidate.is_file() {
                        let raw = std::fs::read_to_string(&candidate)
                            .unwrap_or_else(|e| panic!("failed reading {}: {}", candidate.display(), e));
                        let wgsl = translate_glsl_fragment_to_wgsl(&raw).unwrap_or_else(|e| {
                            panic!("failed translating {}: {}", candidate.display(), e)
                        });
                        assert!(wgsl.contains("@fragment"));
                        println!("Translated OK: {}", candidate.display());
                        checked += 1;
                    }
                }
            }
        }
        println!("Total user .frag shaders translated: {}", checked);
    }
}
