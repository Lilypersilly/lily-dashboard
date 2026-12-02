//! Optional GLSL fragment shader layers and native GSK color-grading filters
//! for Lily Dashboard Style Packages (`~/.config/lily-dashboard/styles/<key>/shaders/`).
//!
//! Architecture & Performance Guarantees:
//! - Zero GPU surfaces (`GtkGLArea`) are instantiated unless `shaders_enabled == true`
//!   and `backdrop.frag` and/or `overlay.frag` exist for the active shader style.
//! - Zero idle GPU usage: `GLArea`s use `auto_render(false)` and the `FrameClock` tick
//!   callback removes itself (`ControlFlow::Break`) as soon as the drawer closes.
//! - Zero new Cargo dependencies: OpenGL 3.3 Core / ES 3.0 functions are resolved dynamically
//!   at runtime via `eglGetProcAddress` / `dlopen` / `dlsym`.
//! - Safe fallback on GLSL compile/link errors or `grade.conf` parse warnings with live
//!   diagnostics surfaced in `System -> Styling`.

use crate::config::{self, AppConfig};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{graphene, Box as GtkBox, GLArea, TickCallbackId, Widget, Window};
use std::cell::{Cell, RefCell};
use std::ffi::CString;
use std::fs;
use std::os::raw::{c_char, c_int, c_uint, c_void};
use std::path::Path;
use std::rc::Rc;

// ==========================================
// BUILT-IN STARTER TEMPLATES & PRESETS
// ==========================================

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

pub const STARTER_BACKDROP_FRAG: &str = r#"// Lily Dashboard Style Backdrop Shader (backdrop.frag)
// Built-in uniforms (auto-injected when #version is omitted):
//   u_time (float), u_resolution (vec2), u_scale (float), u_mouse (vec2, [0..1] UV)
//   u_bg_main, u_bg_pill, u_fg_main, u_accent, u_accent2, u_selection (vec4)
//   u_drawer_progress (float 0..1), u_event_pulse (float 0..1)
// Output `fragColor` uses premultiplied alpha.

void main() {
    vec2 uv = v_uv;
    float t = u_time * 0.28;

    // Gentle aurora / plasma drift driven by the active theme palette
    float wave1 = sin(uv.x * 3.4 + t) * cos(uv.y * 2.6 - t * 0.7);
    float wave2 = sin((uv.x + uv.y) * 4.2 - t * 1.15) * 0.5 + 0.5;
    float blend = clamp(0.5 + 0.35 * wave1 + 0.25 * (wave2 - 0.5), 0.0, 1.0);

    vec3 base_col = mix(u_bg_main.rgb, u_bg_pill.rgb, 0.35);
    vec3 glow_col = mix(u_accent.rgb, u_accent2.rgb, blend);

    // Subtle pointer glow + EventBus / click ripple
    float dist_m = distance(uv, u_mouse);
    float mouse_glow = exp(-dist_m * 4.5) * 0.22;
    float ripple = sin(dist_m * 28.0 - u_time * 10.0) * 0.5 + 0.5;
    float pulse = u_event_pulse * exp(-dist_m * 3.0) * (0.28 + 0.22 * ripple);

    vec3 col = mix(base_col, glow_col, 0.18 + 0.14 * wave2 + mouse_glow + pulse);
    float alpha = (0.36 + 0.10 * wave2 + mouse_glow * 0.5) * clamp(u_drawer_progress, 0.0, 1.0);
    fragColor = vec4(col * alpha, alpha);
}
"#;

pub const STARTER_OVERLAY_FRAG: &str = r#"// Lily Dashboard Style Overlay Shader (overlay.frag)
// Composited click-through over dashboard widgets.
// Output `fragColor` uses premultiplied alpha (keep alpha subtle so text stays crisp).

void main() {
    vec2 uv = v_uv;
    vec2 px = uv * u_resolution;

    // Fine CRT scanlines scaled to physical pixels
    float scan = 0.5 + 0.5 * sin(px.y * (3.14159265 / max(1.0, u_scale)));
    float scan_alpha = scan * 0.045;

    // Soft edge vignette
    vec2 centered = uv * 2.0 - 1.0;
    float vig = smoothstep(0.55, 1.45, dot(centered, centered)) * 0.14;

    // Momentary horizontal sweep on clicks / tab switches / EventBus triggers
    float sweep_y = fract(1.0 - u_event_pulse * 0.9);
    float sweep = exp(-abs(uv.y - sweep_y) * 48.0) * u_event_pulse * 0.22;

    vec3 tint = mix(vec3(0.0), u_accent2.rgb, clamp(sweep * 4.0, 0.0, 1.0));
    float alpha = clamp(scan_alpha + vig + sweep, 0.0, 0.45) * clamp(u_drawer_progress, 0.0, 1.0);
    fragColor = vec4(tint * alpha, alpha);
}
"#;

pub const STARTER_GRADE_CONF: &str = r#"# Lily Dashboard Native GSK Color Grading (Vulkan — zero GL context)
# Used when System -> Styling -> Color Grading is set to "Style Default".
#
# Available presets:
#   none | phosphor-green | amber-crt | sepia | high-contrast | monochrome | cyber-cool | warm-film
preset = none

# Optional fine adjustments stacked on top of the preset:
# contrast = 1.0
# brightness = 0.0
# saturation = 1.0
# tint = #e975ca
# tint_strength = 0.0
"#;

// ==========================================
// DYNAMIC OPENGL / GLES LOADER (ZERO CRATES)
// ==========================================

mod gl_api {
    use super::*;

    pub const GL_COLOR_BUFFER_BIT: c_uint = 0x0000_4000;
    pub const GL_TRIANGLES: c_uint = 0x0004;
    pub const GL_DEPTH_TEST: c_uint = 0x0B71;
    pub const GL_BLEND: c_uint = 0x0BE2;
    pub const GL_FRAGMENT_SHADER: c_uint = 0x8B30;
    pub const GL_VERTEX_SHADER: c_uint = 0x8B31;
    pub const GL_COMPILE_STATUS: c_uint = 0x8B81;
    pub const GL_LINK_STATUS: c_uint = 0x8B82;
    pub const GL_INFO_LOG_LENGTH: c_uint = 0x8B84;

    const RTLD_LAZY: c_int = 1;
    const RTLD_DEFAULT: *mut c_void = std::ptr::null_mut();

    extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    #[derive(Clone, Copy)]
    pub struct GlFns {
        pub viewport: unsafe extern "C" fn(c_int, c_int, c_int, c_int),
        pub clear_color: unsafe extern "C" fn(f32, f32, f32, f32),
        pub clear: unsafe extern "C" fn(c_uint),
        pub disable: unsafe extern "C" fn(c_uint),
        pub create_shader: unsafe extern "C" fn(c_uint) -> c_uint,
        pub shader_source: unsafe extern "C" fn(c_uint, c_int, *const *const c_char, *const c_int),
        pub compile_shader: unsafe extern "C" fn(c_uint),
        pub get_shaderiv: unsafe extern "C" fn(c_uint, c_uint, *mut c_int),
        pub get_shader_info_log: unsafe extern "C" fn(c_uint, c_int, *mut c_int, *mut c_char),
        pub delete_shader: unsafe extern "C" fn(c_uint),
        pub create_program: unsafe extern "C" fn() -> c_uint,
        pub attach_shader: unsafe extern "C" fn(c_uint, c_uint),
        pub link_program: unsafe extern "C" fn(c_uint),
        pub get_programiv: unsafe extern "C" fn(c_uint, c_uint, *mut c_int),
        pub get_program_info_log: unsafe extern "C" fn(c_uint, c_int, *mut c_int, *mut c_char),
        pub delete_program: unsafe extern "C" fn(c_uint),
        pub use_program: unsafe extern "C" fn(c_uint),
        pub get_uniform_location: unsafe extern "C" fn(c_uint, *const c_char) -> c_int,
        pub uniform1f: unsafe extern "C" fn(c_int, f32),
        pub uniform2f: unsafe extern "C" fn(c_int, f32, f32),
        pub uniform4f: unsafe extern "C" fn(c_int, f32, f32, f32, f32),
        pub gen_vertex_arrays: unsafe extern "C" fn(c_int, *mut c_uint),
        pub bind_vertex_array: unsafe extern "C" fn(c_uint),
        pub delete_vertex_arrays: unsafe extern "C" fn(c_int, *const c_uint),
        pub draw_arrays: unsafe extern "C" fn(c_uint, c_int, c_int),
    }

    type EglGetProcAddressFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;

    fn resolve_symbol(
        egl_gpa: Option<EglGetProcAddressFn>,
        handles: &[*mut c_void],
        name: &str,
    ) -> Result<*mut c_void, String> {
        let cname = CString::new(name).map_err(|_| format!("Invalid GL symbol name: {}", name))?;

        for &handle in handles {
            let ptr = unsafe { dlsym(handle, cname.as_ptr()) };
            if !ptr.is_null() {
                return Ok(ptr);
            }
        }
        if let Some(gpa) = egl_gpa {
            let ptr = unsafe { gpa(cname.as_ptr()) };
            if !ptr.is_null() {
                return Ok(ptr);
            }
        }
        let ptr = unsafe { dlsym(RTLD_DEFAULT, cname.as_ptr()) };
        if !ptr.is_null() {
            return Ok(ptr);
        }

        Err(format!("Failed to resolve OpenGL symbol '{}'", name))
    }

    fn load_for_context(is_es: bool) -> Result<GlFns, String> {
        let mut handles: Vec<*mut c_void> = Vec::new();
        let libs: &[&[u8]] = if is_es {
            &[b"libGLESv2.so.2\0", b"libOpenGL.so.0\0", b"libGL.so.1\0"]
        } else {
            &[b"libOpenGL.so.0\0", b"libGL.so.1\0", b"libGLESv2.so.2\0"]
        };
        for &lib in libs {
            let h = unsafe { dlopen(lib.as_ptr() as *const c_char, RTLD_LAZY) };
            if !h.is_null() {
                handles.push(h);
            }
        }

        let egl_gpa: Option<EglGetProcAddressFn> = unsafe {
            let egl_h = dlopen(b"libEGL.so.1\0".as_ptr() as *const c_char, RTLD_LAZY);
            if egl_h.is_null() {
                None
            } else {
                let p = dlsym(egl_h, b"eglGetProcAddress\0".as_ptr() as *const c_char);
                if p.is_null() {
                    None
                } else {
                    Some(std::mem::transmute::<*mut c_void, EglGetProcAddressFn>(p))
                }
            }
        };

        macro_rules! load_fn {
            ($sym:expr, $ty:ty) => {{
                let p = resolve_symbol(egl_gpa, &handles, $sym)?;
                unsafe { std::mem::transmute::<*mut c_void, $ty>(p) }
            }};
        }

        Ok(GlFns {
            viewport: load_fn!("glViewport", unsafe extern "C" fn(c_int, c_int, c_int, c_int)),
            clear_color: load_fn!("glClearColor", unsafe extern "C" fn(f32, f32, f32, f32)),
            clear: load_fn!("glClear", unsafe extern "C" fn(c_uint)),
            disable: load_fn!("glDisable", unsafe extern "C" fn(c_uint)),
            create_shader: load_fn!("glCreateShader", unsafe extern "C" fn(c_uint) -> c_uint),
            shader_source: load_fn!(
                "glShaderSource",
                unsafe extern "C" fn(c_uint, c_int, *const *const c_char, *const c_int)
            ),
            compile_shader: load_fn!("glCompileShader", unsafe extern "C" fn(c_uint)),
            get_shaderiv: load_fn!("glGetShaderiv", unsafe extern "C" fn(c_uint, c_uint, *mut c_int)),
            get_shader_info_log: load_fn!(
                "glGetShaderInfoLog",
                unsafe extern "C" fn(c_uint, c_int, *mut c_int, *mut c_char)
            ),
            delete_shader: load_fn!("glDeleteShader", unsafe extern "C" fn(c_uint)),
            create_program: load_fn!("glCreateProgram", unsafe extern "C" fn() -> c_uint),
            attach_shader: load_fn!("glAttachShader", unsafe extern "C" fn(c_uint, c_uint)),
            link_program: load_fn!("glLinkProgram", unsafe extern "C" fn(c_uint)),
            get_programiv: load_fn!(
                "glGetProgramiv",
                unsafe extern "C" fn(c_uint, c_uint, *mut c_int)
            ),
            get_program_info_log: load_fn!(
                "glGetProgramInfoLog",
                unsafe extern "C" fn(c_uint, c_int, *mut c_int, *mut c_char)
            ),
            delete_program: load_fn!("glDeleteProgram", unsafe extern "C" fn(c_uint)),
            use_program: load_fn!("glUseProgram", unsafe extern "C" fn(c_uint)),
            get_uniform_location: load_fn!(
                "glGetUniformLocation",
                unsafe extern "C" fn(c_uint, *const c_char) -> c_int
            ),
            uniform1f: load_fn!("glUniform1f", unsafe extern "C" fn(c_int, f32)),
            uniform2f: load_fn!("glUniform2f", unsafe extern "C" fn(c_int, f32, f32)),
            uniform4f: load_fn!("glUniform4f", unsafe extern "C" fn(c_int, f32, f32, f32, f32)),
            gen_vertex_arrays: load_fn!(
                "glGenVertexArrays",
                unsafe extern "C" fn(c_int, *mut c_uint)
            ),
            bind_vertex_array: load_fn!("glBindVertexArray", unsafe extern "C" fn(c_uint)),
            delete_vertex_arrays: load_fn!(
                "glDeleteVertexArrays",
                unsafe extern "C" fn(c_int, *const c_uint)
            ),
            draw_arrays: load_fn!("glDrawArrays", unsafe extern "C" fn(c_uint, c_int, c_int)),
        })
    }

    thread_local! {
        static GL_DESKTOP: RefCell<Option<Result<GlFns, String>>> = const { RefCell::new(None) };
        static GL_ES: RefCell<Option<Result<GlFns, String>>> = const { RefCell::new(None) };
    }

    pub fn get(is_es: bool) -> Result<GlFns, String> {
        let cell = if is_es { &GL_ES } else { &GL_DESKTOP };
        cell.with(|slot| {
            let mut borrow = slot.borrow_mut();
            if let Some(res) = borrow.as_ref() {
                return res.clone();
            }
            let loaded = load_for_context(is_es);
            *borrow = Some(loaded.clone());
            loaded
        })
    }
}

// ==========================================
// GLSL PREPROCESSOR & BUILT-IN UNIFORMS
// ==========================================

const BUILTIN_UNIFORMS: &[(&str, &str)] = &[
    ("u_time", "float"),
    ("u_resolution", "vec2"),
    ("u_scale", "float"),
    ("u_mouse", "vec2"),
    ("u_bg_main", "vec4"),
    ("u_bg_pill", "vec4"),
    ("u_fg_main", "vec4"),
    ("u_accent", "vec4"),
    ("u_accent2", "vec4"),
    ("u_selection", "vec4"),
    ("u_drawer_progress", "float"),
    ("u_event_pulse", "float"),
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

fn vertex_shader_source(is_es: bool) -> String {
    let header = if is_es {
        "#version 300 es\nprecision highp float;\n"
    } else {
        "#version 330 core\n"
    };
    format!(
        "{}\
         out vec2 v_uv;\n\
         void main() {{\n\
             vec2 pos = vec2((gl_VertexID == 1) ? 3.0 : -1.0, (gl_VertexID == 2) ? 3.0 : -1.0);\n\
             v_uv = pos * 0.5 + 0.5;\n\
             gl_Position = vec4(pos, 0.0, 1.0);\n\
         }}\n",
        header
    )
}

/// Prepares a user fragment shader for Desktop GL 3.3 Core or OpenGL ES 3.0:
/// - Translates `#version 330 core` <-> `#version 300 es` when `#version` is present.
/// - Auto-injects version header, `in vec2 v_uv;`, `out vec4 fragColor;`, and any missing
///   built-in `u_*` uniforms when `#version` is omitted.
/// - Appends a Shadertoy-compatible `main()` wrapper when `mainImage(` is defined without `main(`.
pub fn preprocess_fragment_source(raw: &str, is_es: bool) -> String {
    let trimmed = raw.trim_start_matches('\u{feff}');
    let has_version = trimmed
        .lines()
        .any(|line| line.trim_start().starts_with("#version"));

    let mut body = if has_version {
        let mut out_lines = Vec::new();
        let mut saw_precision = !is_es;
        for line in trimmed.lines() {
            let t = line.trim();
            if t.starts_with("#version") {
                if is_es {
                    out_lines.push("#version 300 es".to_string());
                } else {
                    out_lines.push("#version 330 core".to_string());
                }
                continue;
            }
            if is_es && t.starts_with("precision ") {
                saw_precision = true;
            }
            out_lines.push(line.to_string());
        }
        if is_es && !saw_precision && out_lines.len() >= 1 {
            out_lines.insert(1, "precision highp float;".to_string());
        }
        out_lines.join("\n")
    } else {
        let mut prelude = String::new();
        if is_es {
            prelude.push_str("#version 300 es\nprecision highp float;\n");
        } else {
            prelude.push_str("#version 330 core\n");
        }
        if !contains_identifier(trimmed, "v_uv") || !trimmed.contains("in vec2 v_uv") {
            prelude.push_str("in vec2 v_uv;\n");
        }
        if !trimmed.contains("out vec4 fragColor") {
            prelude.push_str("out vec4 fragColor;\n");
        }
        for &(name, ty) in BUILTIN_UNIFORMS {
            let decl_pat = format!("uniform {} {}", ty, name);
            if !trimmed.contains(&decl_pat) {
                prelude.push_str(&format!("uniform {} {};\n", ty, name));
            }
        }
        prelude.push('\n');
        prelude.push_str(trimmed);
        prelude
    };

    if contains_identifier(&body, "mainImage") && !body.contains("void main(") {
        body.push_str("\nvoid main() { mainImage(fragColor, v_uv * u_resolution); }\n");
    }
    if !body.ends_with('\n') {
        body.push('\n');
    }
    body
}

// ==========================================
// NATIVE GSK COLOR-GRADING ENGINE
// ==========================================

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorGradeMatrix {
    pub enabled: bool,
    /// Row-major 4x4 matrix following `graphene::Matrix::from_float` convention:
    /// row `r` = input channel (`0=R, 1=G, 2=B, 3=A`), column `c` = output channel.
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
                1.0, 0.0, 0.0, 0.0, // R_in -> R,G,B,A
                0.0, 1.0, 0.0, 0.0, // G_in
                0.0, 0.0, 1.0, 0.0, // B_in
                0.0, 0.0, 0.0, 1.0, // A_in
            ],
            offset: [0.0, 0.0, 0.0, 0.0],
        }
    }

    pub fn to_graphene_matrix(self) -> graphene::Matrix {
        graphene::Matrix::from_float(self.matrix)
    }

    pub fn to_graphene_offset(self) -> graphene::Vec4 {
        graphene::Vec4::from_float(self.offset)
    }

    /// Combines `self` followed by `next` (`out = next(self(in))`), preserving alpha.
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
        // Keep alpha strictly unmodified so transparent regions remain transparent.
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
            "cyber-cool" => Some(
                Self::saturation(1.12).then(Self::tint([0.36, 0.78, 1.0], 0.14)),
            ),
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
            if let Some(idx) = rest.find(" #") {
                &v_trim[..1 + idx]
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

// ==========================================
// ColorGradeBin GTK4 SUBCLASS WIDGET
// ==========================================

mod imp {
    use super::*;

    pub struct ColorGradeBin {
        pub child: RefCell<Option<Widget>>,
        pub grade: Cell<ColorGradeMatrix>,
    }

    impl Default for ColorGradeBin {
        fn default() -> Self {
            Self {
                child: RefCell::new(None),
                grade: Cell::new(ColorGradeMatrix::identity()),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ColorGradeBin {
        const NAME: &'static str = "LilyColorGradeBin";
        type Type = super::ColorGradeBin;
        type ParentType = Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk4::BinLayout>();
        }
    }

    impl ObjectImpl for ColorGradeBin {
        fn dispose(&self) {
            if let Some(ch) = self.child.borrow_mut().take() {
                ch.unparent();
            }
        }
    }

    impl WidgetImpl for ColorGradeBin {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let grade = self.grade.get();
            if !grade.enabled {
                self.parent_snapshot(snapshot);
                return;
            }
            let mat = grade.to_graphene_matrix();
            let off = grade.to_graphene_offset();
            snapshot.push_color_matrix(&mat, &off);
            self.parent_snapshot(snapshot);
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct ColorGradeBin(ObjectSubclass<imp::ColorGradeBin>)
        @extends Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl ColorGradeBin {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_child(&self, child: Option<&impl IsA<Widget>>) {
        let imp = self.imp();
        if let Some(prev) = imp.child.borrow_mut().take() {
            prev.unparent();
        }
        if let Some(next) = child {
            let w: Widget = next.as_ref().clone();
            w.set_parent(self);
            *imp.child.borrow_mut() = Some(w);
        }
    }

    pub fn set_grade(&self, grade: ColorGradeMatrix) {
        let imp = self.imp();
        if imp.grade.get() != grade {
            imp.grade.set(grade);
            self.queue_draw();
        }
    }
}

// ==========================================
// PALETTE, STYLE RESOLUTION & DIAGNOSTICS
// ==========================================

#[derive(Clone, Copy, Debug)]
pub struct ShaderPalette {
    pub bg_main: [f32; 4],
    pub bg_pill: [f32; 4],
    pub fg_main: [f32; 4],
    pub accent: [f32; 4],
    pub accent2: [f32; 4],
    pub selection: [f32; 4],
}

impl Default for ShaderPalette {
    fn default() -> Self {
        Self {
            bg_main: [0.11, 0.086, 0.118, 1.0],
            bg_pill: [0.165, 0.125, 0.176, 1.0],
            fg_main: [0.996, 0.894, 1.0, 1.0],
            accent: [0.914, 0.459, 0.792, 1.0],
            accent2: [1.0, 0.761, 1.0, 1.0],
            selection: [0.749, 0.251, 0.631, 1.0],
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ShaderDiagnostics {
    pub backdrop_active: bool,
    pub overlay_active: bool,
    pub color_grade_active: bool,
    pub backdrop_error: Option<String>,
    pub overlay_error: Option<String>,
    pub grade_error: Option<String>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ShaderPerfStats {
    pub has_active_gl: bool,
    pub render_fps: f32,
    pub clock_fps: f32,
    pub monitor_hz: f32,
}

fn parse_hex_rgb(raw: &str) -> Option<[f32; 3]> {
    let clean = raw.trim().trim_start_matches('#');
    if clean.len() < 6 {
        return None;
    }
    let r = u8::from_str_radix(&clean[0..2], 16).ok()?;
    let g = u8::from_str_radix(&clean[2..4], 16).ok()?;
    let b = u8::from_str_radix(&clean[4..6], 16).ok()?;
    Some([r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0])
}

fn parse_hex_rgba(raw: &str, fallback: [f32; 4]) -> [f32; 4] {
    if let Some([r, g, b]) = parse_hex_rgb(raw) {
        [r, g, b, 1.0]
    } else {
        fallback
    }
}

pub fn active_shader_style_key(cfg: &AppConfig) -> Option<String> {
    if !cfg.shaders_enabled {
        return None;
    }
    let raw = if cfg.shader_unlinked {
        cfg.shader_style.trim()
    } else {
        cfg.button_style.trim()
    };
    if raw.is_empty() || raw.eq_ignore_ascii_case("none") {
        None
    } else {
        Some(raw.to_string())
    }
}

pub fn fps_cap_interval_us(cap: &str) -> i64 {
    match cap.trim().to_ascii_lowercase().as_str() {
        "30" => 32_500,
        "monitor" | "native" | "unlimited" => 0,
        _ => 15_500,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShaderSlot {
    Backdrop,
    Overlay,
}

#[derive(Default)]
struct GlShaderProgram {
    program: c_uint,
    vao: c_uint,
    is_es: bool,
    u_time: c_int,
    u_resolution: c_int,
    u_scale: c_int,
    u_mouse: c_int,
    u_bg_main: c_int,
    u_bg_pill: c_int,
    u_fg_main: c_int,
    u_accent: c_int,
    u_accent2: c_int,
    u_selection: c_int,
    u_drawer_progress: c_int,
    u_event_pulse: c_int,
}

struct ShaderLayer {
    area: GLArea,
    source: Rc<RefCell<String>>,
    source_dirty: Rc<Cell<bool>>,
}

struct ShaderHosts {
    window: Window,
    classic_grade_bin: ColorGradeBin,
    classic_backdrop_slot: GtkBox,
    classic_overlay_slot: GtkBox,
    custom_grade_bin: ColorGradeBin,
    custom_backdrop_slot: GtkBox,
    custom_overlay_slot: GtkBox,
}

struct UniformSnapshot {
    time_s: f32,
    scale: f32,
    mouse: (f32, f32),
    palette: ShaderPalette,
    drawer_progress: f32,
    event_pulse: f32,
}

struct ShaderRuntime {
    hosts: Option<ShaderHosts>,
    aux_grade_bins: Vec<glib::WeakRef<ColorGradeBin>>,
    is_classic_mode: bool,
    custom_bounds: (i32, i32, i32, i32),
    palette: ShaderPalette,
    loaded_fingerprint: String,
    backdrop: Option<ShaderLayer>,
    overlay: Option<ShaderLayer>,
    grade: ColorGradeMatrix,
    diagnostics: ShaderDiagnostics,
    drawer_open: bool,
    drawer_closing: bool,
    slide_start_us: i64,
    slide_duration_us: i64,
    slide_from: f32,
    slide_to: f32,
    drawer_progress: f32,
    event_pulse: f32,
    mouse_norm: (f32, f32),
    elapsed_time_s: f64,
    last_tick_us: Option<i64>,
    last_render_us: Option<i64>,
    fps_cap_us: i64,
    perf_window_start_us: i64,
    perf_render_frames: u32,
    measured_render_fps: f32,
    measured_clock_fps: f32,
    monitor_hz: f32,
    needs_immediate_frame: bool,
    tick_id: Option<TickCallbackId>,
}

impl Default for ShaderRuntime {
    fn default() -> Self {
        Self {
            hosts: None,
            aux_grade_bins: Vec::new(),
            is_classic_mode: true,
            custom_bounds: (0, 0, 400, 400),
            palette: ShaderPalette::default(),
            loaded_fingerprint: String::new(),
            backdrop: None,
            overlay: None,
            grade: ColorGradeMatrix::identity(),
            diagnostics: ShaderDiagnostics::default(),
            drawer_open: false,
            drawer_closing: false,
            slide_start_us: 0,
            slide_duration_us: 250_000,
            slide_from: 0.0,
            slide_to: 0.0,
            drawer_progress: 0.0,
            event_pulse: 0.0,
            mouse_norm: (0.5, 0.5),
            elapsed_time_s: 0.0,
            last_tick_us: None,
            last_render_us: None,
            fps_cap_us: 15_500,
            perf_window_start_us: 0,
            perf_render_frames: 0,
            measured_render_fps: 0.0,
            measured_clock_fps: 0.0,
            monitor_hz: 0.0,
            needs_immediate_frame: false,
            tick_id: None,
        }
    }
}

thread_local! {
    static RUNTIME: RefCell<ShaderRuntime> = RefCell::new(ShaderRuntime::default());
}

fn set_slot_error(slot: ShaderSlot, err: Option<String>) {
    RUNTIME.with(|rt| {
        let mut r = rt.borrow_mut();
        match slot {
            ShaderSlot::Backdrop => r.diagnostics.backdrop_error = err,
            ShaderSlot::Overlay => r.diagnostics.overlay_error = err,
        }
    });
}

fn read_uniform_snapshot() -> UniformSnapshot {
    RUNTIME.with(|rt| {
        let r = rt.borrow();
        UniformSnapshot {
            time_s: r.elapsed_time_s as f32,
            scale: 1.0,
            mouse: r.mouse_norm,
            palette: r.palette,
            drawer_progress: r.drawer_progress,
            event_pulse: r.event_pulse,
        }
    })
}

fn compile_shader_stage(
    gl: &gl_api::GlFns,
    stage: c_uint,
    src: &str,
    label: &str,
) -> Result<c_uint, String> {
    let c_src = CString::new(src).map_err(|_| format!("{}: shader contains NUL byte", label))?;
    let shader = unsafe { (gl.create_shader)(stage) };
    if shader == 0 {
        return Err(format!("{}: glCreateShader returned 0", label));
    }
    let ptr = c_src.as_ptr();
    unsafe {
        (gl.shader_source)(shader, 1, &ptr, std::ptr::null());
        (gl.compile_shader)(shader);
    }
    let mut ok: c_int = 0;
    unsafe {
        (gl.get_shaderiv)(shader, gl_api::GL_COMPILE_STATUS, &mut ok);
    }
    if ok == 0 {
        let mut len: c_int = 0;
        unsafe {
            (gl.get_shaderiv)(shader, gl_api::GL_INFO_LOG_LENGTH, &mut len);
        }
        let mut buf = vec![0u8; len.max(1) as usize];
        let mut written: c_int = 0;
        unsafe {
            (gl.get_shader_info_log)(
                shader,
                buf.len() as c_int,
                &mut written,
                buf.as_mut_ptr() as *mut c_char,
            );
            (gl.delete_shader)(shader);
        }
        let log = String::from_utf8_lossy(&buf[..written.max(0) as usize])
            .trim()
            .to_string();
        return Err(format!("{}: {}", label, log));
    }
    Ok(shader)
}

fn get_uniform_loc(gl: &gl_api::GlFns, prog: c_uint, name: &str) -> c_int {
    let Ok(c) = CString::new(name) else {
        return -1;
    };
    unsafe { (gl.get_uniform_location)(prog, c.as_ptr()) }
}

fn compile_program(
    gl: &gl_api::GlFns,
    is_es: bool,
    frag_raw: &str,
    existing_vao: c_uint,
) -> Result<GlShaderProgram, String> {
    let vert_src = vertex_shader_source(is_es);
    let frag_src = preprocess_fragment_source(frag_raw, is_es);

    let vs = compile_shader_stage(gl, gl_api::GL_VERTEX_SHADER, &vert_src, "vertex")?;
    let fs = match compile_shader_stage(gl, gl_api::GL_FRAGMENT_SHADER, &frag_src, "fragment") {
        Ok(s) => s,
        Err(e) => {
            unsafe { (gl.delete_shader)(vs) };
            return Err(e);
        }
    };

    let prog = unsafe { (gl.create_program)() };
    if prog == 0 {
        unsafe {
            (gl.delete_shader)(vs);
            (gl.delete_shader)(fs);
        }
        return Err("glCreateProgram returned 0".to_string());
    }
    unsafe {
        (gl.attach_shader)(prog, vs);
        (gl.attach_shader)(prog, fs);
        (gl.link_program)(prog);
        (gl.delete_shader)(vs);
        (gl.delete_shader)(fs);
    }

    let mut linked: c_int = 0;
    unsafe {
        (gl.get_programiv)(prog, gl_api::GL_LINK_STATUS, &mut linked);
    }
    if linked == 0 {
        let mut len: c_int = 0;
        unsafe {
            (gl.get_programiv)(prog, gl_api::GL_INFO_LOG_LENGTH, &mut len);
        }
        let mut buf = vec![0u8; len.max(1) as usize];
        let mut written: c_int = 0;
        unsafe {
            (gl.get_program_info_log)(
                prog,
                buf.len() as c_int,
                &mut written,
                buf.as_mut_ptr() as *mut c_char,
            );
            (gl.delete_program)(prog);
        }
        let log = String::from_utf8_lossy(&buf[..written.max(0) as usize])
            .trim()
            .to_string();
        return Err(format!("link: {}", log));
    }

    let mut vao = existing_vao;
    if vao == 0 {
        unsafe {
            (gl.gen_vertex_arrays)(1, &mut vao);
        }
    }

    Ok(GlShaderProgram {
        program: prog,
        vao,
        is_es,
        u_time: get_uniform_loc(gl, prog, "u_time"),
        u_resolution: get_uniform_loc(gl, prog, "u_resolution"),
        u_scale: get_uniform_loc(gl, prog, "u_scale"),
        u_mouse: get_uniform_loc(gl, prog, "u_mouse"),
        u_bg_main: get_uniform_loc(gl, prog, "u_bg_main"),
        u_bg_pill: get_uniform_loc(gl, prog, "u_bg_pill"),
        u_fg_main: get_uniform_loc(gl, prog, "u_fg_main"),
        u_accent: get_uniform_loc(gl, prog, "u_accent"),
        u_accent2: get_uniform_loc(gl, prog, "u_accent2"),
        u_selection: get_uniform_loc(gl, prog, "u_selection"),
        u_drawer_progress: get_uniform_loc(gl, prog, "u_drawer_progress"),
        u_event_pulse: get_uniform_loc(gl, prog, "u_event_pulse"),
    })
}

fn create_shader_layer(slot: ShaderSlot, initial_source: String) -> ShaderLayer {
    let area = GLArea::builder()
        .auto_render(false)
        .has_depth_buffer(false)
        .has_stencil_buffer(false)
        .hexpand(true)
        .vexpand(true)
        .can_target(false)
        .focusable(false)
        .build();

    let source = Rc::new(RefCell::new(initial_source));
    let source_dirty = Rc::new(Cell::new(true));
    let viewport_px = Rc::new(Cell::new((1i32, 1i32)));
    let gl_prog: Rc<RefCell<Option<GlShaderProgram>>> = Rc::new(RefCell::new(None));

    {
        let vp = viewport_px.clone();
        area.connect_resize(move |a, w, h| {
            vp.set((w.max(1), h.max(1)));
            a.queue_render();
        });
    }

    {
        let gp = gl_prog.clone();
        area.connect_unrealize(move |a| {
            a.make_current();
            if let Some(old) = gp.borrow_mut().take() {
                if let Ok(gl) = gl_api::get(old.is_es) {
                    unsafe {
                        if old.program != 0 {
                            (gl.delete_program)(old.program);
                        }
                        if old.vao != 0 {
                            (gl.delete_vertex_arrays)(1, &old.vao);
                        }
                    }
                }
            }
        });
    }

    {
        let src_rc = source.clone();
        let dirty_rc = source_dirty.clone();
        let vp_rc = viewport_px.clone();
        let gp_rc = gl_prog.clone();
        area.connect_render(move |a, ctx| {
            if let Some(err) = a.error() {
                let msg = format!("GL context error: {}", err);
                eprintln!("[lily-shaders] {}", msg);
                set_slot_error(slot, Some(msg));
                return glib::Propagation::Stop;
            }

            let is_es = ctx.uses_es();
            let gl = match gl_api::get(is_es) {
                Ok(g) => g,
                Err(e) => {
                    eprintln!("[lily-shaders] {}", e);
                    set_slot_error(slot, Some(e));
                    return glib::Propagation::Stop;
                }
            };

            let (mut vw, mut vh) = vp_rc.get();
            let scale = a.scale_factor().max(1) as f32;
            if vw <= 1 || vh <= 1 {
                vw = ((a.width().max(1) as f32) * scale).round() as i32;
                vh = ((a.height().max(1) as f32) * scale).round() as i32;
                vp_rc.set((vw.max(1), vh.max(1)));
            }

            if dirty_rc.replace(false) {
                let raw = src_rc.borrow().clone();
                let mut prev_vao = 0;
                if let Some(old) = gp_rc.borrow_mut().take() {
                    prev_vao = old.vao;
                    unsafe {
                        if old.program != 0 {
                            (gl.delete_program)(old.program);
                        }
                    }
                }
                match compile_program(&gl, is_es, &raw, prev_vao) {
                    Ok(prog) => {
                        *gp_rc.borrow_mut() = Some(prog);
                        set_slot_error(slot, None);
                    }
                    Err(e) => {
                        let fname = match slot {
                            ShaderSlot::Backdrop => "backdrop.frag",
                            ShaderSlot::Overlay => "overlay.frag",
                        };
                        let msg = format!("{} -> {}", fname, e);
                        eprintln!("[lily-shaders] {}", msg);
                        set_slot_error(slot, Some(msg));
                        if prev_vao != 0 {
                            unsafe {
                                (gl.delete_vertex_arrays)(1, &prev_vao);
                            }
                        }
                    }
                }
            }

            unsafe {
                (gl.viewport)(0, 0, vw.max(1), vh.max(1));
                (gl.disable)(gl_api::GL_DEPTH_TEST);
                (gl.disable)(gl_api::GL_BLEND);
                (gl.clear_color)(0.0, 0.0, 0.0, 0.0);
                (gl.clear)(gl_api::GL_COLOR_BUFFER_BIT);
            }

            if let Some(ref prog) = *gp_rc.borrow() {
                let mut uni = read_uniform_snapshot();
                uni.scale = scale;
                unsafe {
                    (gl.use_program)(prog.program);
                    if prog.u_time >= 0 {
                        (gl.uniform1f)(prog.u_time, uni.time_s);
                    }
                    if prog.u_resolution >= 0 {
                        (gl.uniform2f)(prog.u_resolution, vw.max(1) as f32, vh.max(1) as f32);
                    }
                    if prog.u_scale >= 0 {
                        (gl.uniform1f)(prog.u_scale, uni.scale);
                    }
                    if prog.u_mouse >= 0 {
                        (gl.uniform2f)(prog.u_mouse, uni.mouse.0, uni.mouse.1);
                    }
                    if prog.u_bg_main >= 0 {
                        let c = uni.palette.bg_main;
                        (gl.uniform4f)(prog.u_bg_main, c[0], c[1], c[2], c[3]);
                    }
                    if prog.u_bg_pill >= 0 {
                        let c = uni.palette.bg_pill;
                        (gl.uniform4f)(prog.u_bg_pill, c[0], c[1], c[2], c[3]);
                    }
                    if prog.u_fg_main >= 0 {
                        let c = uni.palette.fg_main;
                        (gl.uniform4f)(prog.u_fg_main, c[0], c[1], c[2], c[3]);
                    }
                    if prog.u_accent >= 0 {
                        let c = uni.palette.accent;
                        (gl.uniform4f)(prog.u_accent, c[0], c[1], c[2], c[3]);
                    }
                    if prog.u_accent2 >= 0 {
                        let c = uni.palette.accent2;
                        (gl.uniform4f)(prog.u_accent2, c[0], c[1], c[2], c[3]);
                    }
                    if prog.u_selection >= 0 {
                        let c = uni.palette.selection;
                        (gl.uniform4f)(prog.u_selection, c[0], c[1], c[2], c[3]);
                    }
                    if prog.u_drawer_progress >= 0 {
                        (gl.uniform1f)(prog.u_drawer_progress, uni.drawer_progress);
                    }
                    if prog.u_event_pulse >= 0 {
                        (gl.uniform1f)(prog.u_event_pulse, uni.event_pulse);
                    }
                    if prog.vao != 0 {
                        (gl.bind_vertex_array)(prog.vao);
                    }
                    (gl.draw_arrays)(gl_api::GL_TRIANGLES, 0, 3);
                    if prog.vao != 0 {
                        (gl.bind_vertex_array)(0);
                    }
                    (gl.use_program)(0);
                }
            }

            glib::Propagation::Stop
        });
    }

    ShaderLayer {
        area,
        source,
        source_dirty,
    }
}

fn clear_box_children(b: &GtkBox) {
    while let Some(ch) = b.first_child() {
        b.remove(&ch);
    }
}

fn detach_widget(w: &Widget) {
    if let Some(parent) = w.parent() {
        if let Ok(b) = parent.downcast::<GtkBox>() {
            b.remove(w);
        }
    }
}

fn sync_hosts_locked(r: &mut ShaderRuntime) {
    let Some(ref hosts) = r.hosts else {
        return;
    };

    if r.is_classic_mode {
        hosts.custom_grade_bin.set_grade(ColorGradeMatrix::identity());
        hosts.classic_grade_bin.set_grade(r.grade);
    } else {
        hosts.classic_grade_bin.set_grade(ColorGradeMatrix::identity());
        hosts.custom_grade_bin.set_grade(r.grade);
    }
    let grade = r.grade;
    r.aux_grade_bins.retain(|wr| {
        if let Some(bin) = wr.upgrade() {
            bin.set_grade(grade);
            true
        } else {
            false
        }
    });

    let (target_bd, target_ov, other_bd, other_ov) = if r.is_classic_mode {
        (
            &hosts.classic_backdrop_slot,
            &hosts.classic_overlay_slot,
            &hosts.custom_backdrop_slot,
            &hosts.custom_overlay_slot,
        )
    } else {
        (
            &hosts.custom_backdrop_slot,
            &hosts.custom_overlay_slot,
            &hosts.classic_backdrop_slot,
            &hosts.classic_overlay_slot,
        )
    };

    clear_box_children(other_bd);
    other_bd.set_visible(false);
    clear_box_children(other_ov);
    other_ov.set_visible(false);

    if !r.is_classic_mode {
        let (x, y, w, h) = r.custom_bounds;
        for slot in [target_bd, target_ov] {
            slot.set_margin_start(x.max(0));
            slot.set_margin_top(y.max(0));
            slot.set_size_request(w.max(1), h.max(1));
        }
    }

    if let Some(ref bd) = r.backdrop {
        if bd.area.parent().as_ref() != Some(target_bd.upcast_ref()) {
            detach_widget(bd.area.upcast_ref());
            clear_box_children(target_bd);
            target_bd.append(&bd.area);
        }
        target_bd.set_visible(true);
    } else {
        clear_box_children(target_bd);
        target_bd.set_visible(false);
    }

    if let Some(ref ov) = r.overlay {
        if ov.area.parent().as_ref() != Some(target_ov.upcast_ref()) {
            detach_widget(ov.area.upcast_ref());
            clear_box_children(target_ov);
            target_ov.append(&ov.area);
        }
        target_ov.set_visible(true);
    } else {
        clear_box_children(target_ov);
        target_ov.set_visible(false);
    }

    r.diagnostics.backdrop_active = r.backdrop.is_some();
    r.diagnostics.overlay_active = r.overlay.is_some();
    r.diagnostics.color_grade_active = r.grade.enabled;
}

fn ensure_tick_running_locked(r: &mut ShaderRuntime) {
    let has_gl = r.backdrop.is_some() || r.overlay.is_some();
    let should_run = has_gl && (r.drawer_open || r.drawer_closing);

    if !should_run {
        if let Some(tid) = r.tick_id.take() {
            tid.remove();
        }
        r.last_tick_us = None;
        r.last_render_us = None;
        r.perf_window_start_us = 0;
        r.perf_render_frames = 0;
        r.measured_render_fps = 0.0;
        r.measured_clock_fps = 0.0;
        return;
    }

    if r.tick_id.is_some() {
        return;
    }

    let Some(ref hosts) = r.hosts else {
        return;
    };
    let win = hosts.window.clone();
    let tid = win.add_tick_callback(|w, clock| {
        let now_us = clock.frame_time();

        let mut render_bd: Option<GLArea> = None;
        let mut render_ov: Option<GLArea> = None;
        let mut keep_running = false;
        let mut need_mon_hz = false;

        RUNTIME.with(|rt| {
            let mut r = rt.borrow_mut();
            let has_gl = r.backdrop.is_some() || r.overlay.is_some();
            if !has_gl || (!r.drawer_open && !r.drawer_closing) {
                r.tick_id = None;
                r.last_tick_us = None;
                r.last_render_us = None;
                r.perf_window_start_us = 0;
                r.perf_render_frames = 0;
                r.measured_render_fps = 0.0;
                r.measured_clock_fps = 0.0;
                return;
            }
            keep_running = true;

            let prev_us = r.last_tick_us.replace(now_us).unwrap_or(now_us);
            let dt = ((now_us - prev_us).max(0) as f64 / 1_000_000.0).min(0.1);
            r.elapsed_time_s += dt;

            if r.slide_duration_us > 0 {
                let t = ((now_us - r.slide_start_us) as f32 / r.slide_duration_us as f32)
                    .clamp(0.0, 1.0);
                // Smooth cubic ease-out matching drawer slide feel
                let inv = 1.0 - t;
                let eased = 1.0 - inv * inv * inv;
                r.drawer_progress = r.slide_from + (r.slide_to - r.slide_from) * eased;
            } else {
                r.drawer_progress = r.slide_to;
            }

            if r.event_pulse > 0.0 {
                r.event_pulse *= (-dt as f32 * 4.5).exp();
                if r.event_pulse < 0.001 {
                    r.event_pulse = 0.0;
                }
            }

            let cap_us = r.fps_cap_us;
            let due = r.needs_immediate_frame
                || cap_us <= 0
                || r.last_render_us
                    .map(|prev| now_us - prev >= cap_us)
                    .unwrap_or(true);

            if due {
                r.last_render_us = Some(now_us);
                r.needs_immediate_frame = false;
                r.perf_render_frames = r.perf_render_frames.saturating_add(1);
                if let Some(ref bd) = r.backdrop {
                    render_bd = Some(bd.area.clone());
                }
                if let Some(ref ov) = r.overlay {
                    render_ov = Some(ov.area.clone());
                }
            }

            if r.perf_window_start_us == 0 {
                r.perf_window_start_us = now_us;
                need_mon_hz = true;
            } else if now_us - r.perf_window_start_us >= 500_000 {
                let elapsed_s = (now_us - r.perf_window_start_us) as f32 / 1_000_000.0;
                if elapsed_s > 0.0 {
                    r.measured_render_fps = r.perf_render_frames as f32 / elapsed_s;
                }
                r.measured_clock_fps = clock.fps() as f32;
                r.perf_render_frames = 0;
                r.perf_window_start_us = now_us;
                need_mon_hz = true;
            }
        });

        if need_mon_hz {
            let mon_hz = w
                .surface()
                .and_then(|s| gtk4::prelude::WidgetExt::display(w).monitor_at_surface(&s))
                .map(|m| m.refresh_rate())
                .filter(|&r| r > 0)
                .map(|r| r as f32 / 1000.0)
                .unwrap_or_else(|| {
                    let (_, ri) = clock.refresh_info(now_us);
                    if ri > 0 {
                        1_000_000.0 / ri as f32
                    } else {
                        0.0
                    }
                });
            RUNTIME.with(|rt| {
                rt.borrow_mut().monitor_hz = mon_hz;
            });
        }

        if let Some(a) = render_bd {
            a.queue_render();
        }
        if let Some(a) = render_ov {
            a.queue_render();
        }

        if keep_running {
            glib::ControlFlow::Continue
        } else {
            glib::ControlFlow::Break
        }
    });

    r.tick_id = Some(tid);
}

fn file_stamp(path: &Path) -> String {
    match fs::metadata(path) {
        Ok(m) => {
            let modified = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            format!("{}:{}:{}", path.display(), m.len(), modified)
        }
        Err(_) => format!("{}:missing", path.display()),
    }
}

fn reload_internal(force: bool) {
    let cfg = config::get();
    let style_key = active_shader_style_key(&cfg);
    let bd_path = style_key
        .as_deref()
        .and_then(config::style_backdrop_shader_path);
    let ov_path = style_key
        .as_deref()
        .and_then(config::style_overlay_shader_path);
    let grade_path = style_key.as_deref().and_then(config::style_grade_conf_path);

    let fp = format!(
        "{}|{}|{}|{}|{}",
        cfg.shaders_enabled,
        cfg.color_grade_preset,
        bd_path
            .as_deref()
            .map(file_stamp)
            .unwrap_or_else(|| "none".to_string()),
        ov_path
            .as_deref()
            .map(file_stamp)
            .unwrap_or_else(|| "none".to_string()),
        grade_path
            .as_deref()
            .map(file_stamp)
            .unwrap_or_else(|| "none".to_string()),
    );

    let cap_us = fps_cap_interval_us(&cfg.shader_fps_cap);

    let mut queue_bd: Option<GLArea> = None;
    let mut queue_ov: Option<GLArea> = None;

    RUNTIME.with(|rt| {
        let mut r = rt.borrow_mut();
        r.fps_cap_us = cap_us;
        if !force && r.loaded_fingerprint == fp {
            return;
        }
        r.loaded_fingerprint = fp;

        // 1. Update backdrop GL layer (only instantiated if shaders_enabled && backdrop.frag exists)
        if let Some(ref p) = bd_path {
            match fs::read_to_string(p) {
                Ok(src) => {
                    if let Some(ref layer) = r.backdrop {
                        *layer.source.borrow_mut() = src;
                        layer.source_dirty.set(true);
                        queue_bd = Some(layer.area.clone());
                    } else {
                        let layer = create_shader_layer(ShaderSlot::Backdrop, src);
                        queue_bd = Some(layer.area.clone());
                        r.backdrop = Some(layer);
                    }
                    r.diagnostics.backdrop_error = None;
                }
                Err(e) => {
                    r.backdrop = None;
                    r.diagnostics.backdrop_error =
                        Some(format!("backdrop.frag read error: {}", e));
                }
            }
        } else {
            r.backdrop = None;
            r.diagnostics.backdrop_error = None;
        }

        // 2. Update overlay GL layer
        if let Some(ref p) = ov_path {
            match fs::read_to_string(p) {
                Ok(src) => {
                    if let Some(ref layer) = r.overlay {
                        *layer.source.borrow_mut() = src;
                        layer.source_dirty.set(true);
                        queue_ov = Some(layer.area.clone());
                    } else {
                        let layer = create_shader_layer(ShaderSlot::Overlay, src);
                        queue_ov = Some(layer.area.clone());
                        r.overlay = Some(layer);
                    }
                    r.diagnostics.overlay_error = None;
                }
                Err(e) => {
                    r.overlay = None;
                    r.diagnostics.overlay_error =
                        Some(format!("overlay.frag read error: {}", e));
                }
            }
        } else {
            r.overlay = None;
            r.diagnostics.overlay_error = None;
        }

        // 3. Update native GSK ColorGradeMatrix (works independently of GL context)
        let preset_key = cfg.color_grade_preset.trim().to_ascii_lowercase();
        if preset_key == "style" {
            if let Some(ref gp) = grade_path {
                match fs::read_to_string(gp) {
                    Ok(raw) => {
                        let (mat, warn) = parse_grade_conf(&raw);
                        r.grade = mat;
                        r.diagnostics.grade_error = warn.map(|w| format!("grade.conf: {}", w));
                    }
                    Err(e) => {
                        r.grade = ColorGradeMatrix::identity();
                        r.diagnostics.grade_error = Some(format!("grade.conf read error: {}", e));
                    }
                }
            } else {
                r.grade = ColorGradeMatrix::identity();
                r.diagnostics.grade_error = None;
            }
        } else {
            r.grade = ColorGradeMatrix::for_preset(&preset_key).unwrap_or_default();
            r.diagnostics.grade_error = None;
        }

        r.needs_immediate_frame = true;
        sync_hosts_locked(&mut r);
        ensure_tick_running_locked(&mut r);
    });

    if let Some(a) = queue_bd {
        a.queue_render();
    }
    if let Some(a) = queue_ov {
        a.queue_render();
    }
}

// ==========================================
// PUBLIC LIFECYCLE & CONTROL API
// ==========================================

pub fn attach_hosts(
    window: &impl IsA<Window>,
    classic_grade_bin: ColorGradeBin,
    classic_backdrop_slot: GtkBox,
    classic_overlay_slot: GtkBox,
    custom_grade_bin: ColorGradeBin,
    custom_backdrop_slot: GtkBox,
    custom_overlay_slot: GtkBox,
) {
    RUNTIME.with(|rt| {
        let mut r = rt.borrow_mut();
        r.hosts = Some(ShaderHosts {
            window: window.as_ref().clone(),
            classic_grade_bin,
            classic_backdrop_slot,
            classic_overlay_slot,
            custom_grade_bin,
            custom_backdrop_slot,
            custom_overlay_slot,
        });
        sync_hosts_locked(&mut r);
    });
}

pub fn register_aux_grade_bin(bin: &ColorGradeBin) {
    RUNTIME.with(|rt| {
        let mut r = rt.borrow_mut();
        bin.set_grade(r.grade);
        r.aux_grade_bins.push(bin.downgrade());
    });
}

pub fn set_layout_mode(is_classic: bool, custom_bounds: Option<(i32, i32, i32, i32)>) {
    RUNTIME.with(|rt| {
        let mut r = rt.borrow_mut();
        r.is_classic_mode = is_classic;
        if let Some(bounds) = custom_bounds {
            r.custom_bounds = bounds;
        }
        r.needs_immediate_frame = true;
        sync_hosts_locked(&mut r);
        ensure_tick_running_locked(&mut r);
    });
}

pub fn set_drawer_transition(opening: bool, duration_ms: u64) {
    let now_us = glib::monotonic_time();
    RUNTIME.with(|rt| {
        let mut r = rt.borrow_mut();
        r.drawer_open = opening;
        r.drawer_closing = !opening;
        r.slide_start_us = now_us;
        r.slide_duration_us = (duration_ms.max(16) as i64) * 1000;
        r.slide_from = r.drawer_progress;
        r.slide_to = if opening { 1.0 } else { 0.0 };
        r.needs_immediate_frame = true;
        ensure_tick_running_locked(&mut r);
    });
}

pub fn notify_drawer_closed_idle() {
    RUNTIME.with(|rt| {
        let mut r = rt.borrow_mut();
        if !r.drawer_open {
            r.drawer_closing = false;
            r.drawer_progress = 0.0;
            r.event_pulse = 0.0;
            ensure_tick_running_locked(&mut r);
        }
    });
}

pub fn set_mouse_pos(x: f64, y: f64, width: f64, height: f64) {
    if width <= 1.0 || height <= 1.0 {
        return;
    }
    RUNTIME.with(|rt| {
        let mut r = rt.borrow_mut();
        let (nx, ny) = if r.is_classic_mode {
            (
                (x / width).clamp(0.0, 1.0) as f32,
                (1.0 - (y / height)).clamp(0.0, 1.0) as f32,
            )
        } else {
            let (bx, by, bw, bh) = r.custom_bounds;
            let w = bw.max(1) as f64;
            let h = bh.max(1) as f64;
            (
                ((x - bx as f64) / w).clamp(0.0, 1.0) as f32,
                (1.0 - ((y - by as f64) / h)).clamp(0.0, 1.0) as f32,
            )
        };
        r.mouse_norm = (nx, ny);
    });
}

pub fn set_fps_cap(cap: &str) {
    let cap_us = fps_cap_interval_us(cap);
    RUNTIME.with(|rt| {
        let mut r = rt.borrow_mut();
        r.fps_cap_us = cap_us;
        r.last_render_us = None;
        r.needs_immediate_frame = true;
    });
}

pub fn perf_stats() -> ShaderPerfStats {
    RUNTIME.with(|rt| {
        let r = rt.borrow();
        ShaderPerfStats {
            has_active_gl: r.backdrop.is_some() || r.overlay.is_some(),
            render_fps: r.measured_render_fps,
            clock_fps: r.measured_clock_fps,
            monitor_hz: r.monitor_hz,
        }
    })
}

pub fn trigger_event_pulse() {
    RUNTIME.with(|rt| {
        let mut r = rt.borrow_mut();
        r.event_pulse = 1.0;
        r.needs_immediate_frame = true;
    });
}

pub fn update_palette(
    bg_main: &str,
    bg_pill: &str,
    fg_main: &str,
    accent: &str,
    accent2: &str,
    selection: &str,
) {
    RUNTIME.with(|rt| {
        let mut r = rt.borrow_mut();
        let def = ShaderPalette::default();
        r.palette = ShaderPalette {
            bg_main: parse_hex_rgba(bg_main, def.bg_main),
            bg_pill: parse_hex_rgba(bg_pill, def.bg_pill),
            fg_main: parse_hex_rgba(fg_main, def.fg_main),
            accent: parse_hex_rgba(accent, def.accent),
            accent2: parse_hex_rgba(accent2, def.accent2),
            selection: parse_hex_rgba(selection, def.selection),
        };
        r.needs_immediate_frame = true;
    });
}

pub fn reload_if_changed() {
    reload_internal(false);
}

pub fn force_reload() {
    reload_internal(true);
}

pub fn diagnostics() -> ShaderDiagnostics {
    RUNTIME.with(|rt| rt.borrow().diagnostics.clone())
}

pub fn active_summary(cfg: &AppConfig) -> String {
    if !cfg.shaders_enabled {
        return "Style shaders disabled (0 GPU surfaces).".to_string();
    }
    let Some(style_key) = active_shader_style_key(cfg) else {
        return "Shader pack set to None (0 GPU surfaces).".to_string();
    };
    let mut parts = Vec::new();
    if config::style_backdrop_shader_path(&style_key).is_some() {
        parts.push("backdrop.frag");
    }
    if config::style_overlay_shader_path(&style_key).is_some() {
        parts.push("overlay.frag");
    }
    if config::style_grade_conf_path(&style_key).is_some() {
        parts.push("grade.conf");
    }
    if parts.is_empty() {
        format!(
            "No .frag or grade.conf files in styles/{}/shaders/ (0 GPU surfaces).",
            style_key
        )
    } else {
        format!(
            "Active in styles/{}/shaders/: {}",
            style_key,
            parts.join(", ")
        )
    }
}

// ==========================================
// UNIT TESTS
// ==========================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preprocessor_injects_headers_and_uniforms_without_version() {
        let raw = "void main() { fragColor = vec4(u_accent.rgb, u_drawer_progress); }";
        let desktop = preprocess_fragment_source(raw, false);
        assert!(desktop.starts_with("#version 330 core\n"));
        assert!(desktop.contains("in vec2 v_uv;"));
        assert!(desktop.contains("out vec4 fragColor;"));
        assert!(desktop.contains("uniform float u_time;"));
        assert!(desktop.contains("uniform float u_event_pulse;"));

        let es = preprocess_fragment_source(raw, true);
        assert!(es.starts_with("#version 300 es\nprecision highp float;\n"));
        assert!(es.contains("uniform vec4 u_selection;"));
    }

    #[test]
    fn preprocessor_does_not_duplicate_declared_uniforms_and_wraps_main_image() {
        let raw = "\
            uniform float u_time;\n\
            void mainImage(out vec4 col, in vec2 fragCoord) {\n\
                col = vec4(fragCoord / u_resolution, 0.0, 1.0);\n\
            }\n";
        let out = preprocess_fragment_source(raw, false);
        assert_eq!(out.matches("uniform float u_time;").count(), 1);
        assert!(out.contains("void main() { mainImage(fragColor, v_uv * u_resolution); }"));
    }

    #[test]
    fn preprocessor_translates_explicit_version_directive() {
        let raw = "#version 330 core\nin vec2 v_uv;\nout vec4 fragColor;\nvoid main() { fragColor = vec4(1.0); }\n";
        let es = preprocess_fragment_source(raw, true);
        assert!(es.starts_with("#version 300 es\nprecision highp float;\n"));
        assert!(!es.contains("#version 330"));
    }

    #[test]
    fn color_grade_matrix_preserves_channels_and_alpha() {
        let mono = ColorGradeMatrix::for_preset("monochrome").unwrap();
        let mat = mono.to_graphene_matrix();
        let off = mono.to_graphene_offset();

        // Pure red input with alpha 0.5 -> luminance 0.2126 across RGB, alpha preserved at 0.5
        let res = mat.transform_vec4(&graphene::Vec4::new(1.0, 0.0, 0.0, 0.5));
        assert!((res.x() - 0.2126).abs() < 1e-4);
        assert!((res.y() - 0.2126).abs() < 1e-4);
        assert!((res.z() - 0.2126).abs() < 1e-4);
        assert!((res.w() - 0.5).abs() < 1e-4);
        assert_eq!(off.w(), 0.0);

        // Phosphor green maps green input strongly to output green channel
        let phos = ColorGradeMatrix::for_preset("phosphor-green").unwrap();
        let pmat = phos.to_graphene_matrix();
        let g_res = pmat.transform_vec4(&graphene::Vec4::new(0.0, 1.0, 0.0, 0.0));
        assert!(g_res.y() > g_res.x() && g_res.y() > g_res.z());
        assert_eq!(g_res.w(), 0.0);
    }

    #[test]
    fn parse_grade_conf_parses_preset_and_adjustments() {
        let raw = "\
            # Comment\n\
            preset = sepia\n\
            contrast = 1.15 # boost\n\
            brightness = 0.05\n\
            saturation = 0.8\n\
            tint = #00ff88\n\
            tint_strength = 0.25\n";
        let (mat, warn) = parse_grade_conf(raw);
        assert!(warn.is_none());
        assert!(mat.enabled);
        let gmat = mat.to_graphene_matrix();
        let zero = gmat.transform_vec4(&graphene::Vec4::new(0.0, 0.0, 0.0, 0.0));
        assert_eq!(zero.w(), 0.0);
        assert_eq!(mat.offset[3], 0.0);
    }

    #[test]
    fn active_shader_style_key_respects_enabled_and_linking() {
        let mut cfg = AppConfig::default();
        cfg.button_style = "neon".to_string();
        assert_eq!(active_shader_style_key(&cfg).as_deref(), Some("neon"));

        cfg.shader_unlinked = true;
        cfg.shader_style = "none".to_string();
        assert_eq!(active_shader_style_key(&cfg), None);

        cfg.shader_style = "retro-crt".to_string();
        assert_eq!(active_shader_style_key(&cfg).as_deref(), Some("retro-crt"));

        cfg.shaders_enabled = false;
        assert_eq!(active_shader_style_key(&cfg), None);
    }

    #[test]
    fn fps_cap_intervals_match_expected_thresholds() {
        assert_eq!(fps_cap_interval_us("30"), 32_500);
        assert_eq!(fps_cap_interval_us("60"), 15_500);
        assert_eq!(fps_cap_interval_us("monitor"), 0);
    }
}
