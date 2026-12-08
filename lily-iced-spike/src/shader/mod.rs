//! WGSL & runtime-translated GLSL shader pipeline & color grading for Iced/wgpu.
//!
//! Supports hot-reloaded `shaders/backdrop.wgsl` / `shaders/backdrop.frag` (with Aurora Grid
//! fallback) and click-through `shaders/overlay.wgsl` / `shaders/overlay.frag`, sharing a unified
//! 128-byte std140 uniform block (`u_resolution`, `u_mouse`, `u_time`, `u_scale`,
//! `u_drawer_progress`, `u_event_pulse`, plus 6 graded palette colors) and `shaders/grade.conf`
//! color grading.
//!
//! Stretch item (explicitly deferred): whole-UI offscreen `post.frag` / `post.wgsl`
//! post-processing pass.

pub mod backdrop;
pub mod glsl;
pub mod grade;
pub mod overlay;

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use bytemuck::{Pod, Zeroable};
use iced::{Point, Rectangle, Size};

/// Shader visibility calibration constants (midpoint between GTK4 dark charcoal glass
/// depth and crisp scanline/grid/click-ripple legibility).
pub const BACKDROP_ALPHA_MIN: f32 = 0.48;
pub const BACKDROP_ALPHA_MAX: f32 = 0.62;
pub const BACKDROP_ALPHA_DEFAULT: f32 = 0.54;

pub const OVERLAY_ALPHA_MIN: f32 = 0.38;
pub const OVERLAY_ALPHA_MAX: f32 = 0.52;
pub const OVERLAY_ALPHA_DEFAULT: f32 = 0.44;

/// sRGB-to-linear compositing curve tuning for `lily_composite_out`.
pub const SRGB_LOW_ALPHA_FLOOR: f32 = 0.16;
pub const SRGB_SMOOTHSTEP_LO: f32 = 0.22;
pub const SRGB_SMOOTHSTEP_HI: f32 = 0.92;
pub const SRGB_EXCESS_GAMMA: f32 = 1.85;

pub use backdrop::BackdropShader;
pub use glsl::{translate_glsl_fragment_to_wgsl, GLSL_COMPAT_VERTEX_WGSL};
pub use grade::{
    active_shader_style_key, resolve_active_grade, ColorGradeMatrix, COLOR_GRADE_PRESETS,
};
pub use overlay::OverlayShader;

/// Compiled shader source passed to `BackdropPipeline::try_build_compiled_pipeline`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompiledShader {
    /// Combined WGSL module with `@vertex fn vs_main` and `@fragment fn fs_main`.
    Wgsl(Arc<str>),
    /// Fragment-only WGSL emitted by naga (`@fragment fn main`), paired with `GLSL_COMPAT_VERTEX_WGSL`.
    GlslTranslatedWgsl(Arc<str>),
}

/// Shared frame-paced shader clock updated directly from `Program::update` on `RedrawRequested`
/// without triggering full `UserInterface` view rebuilds.
#[derive(Debug)]
pub struct ShaderClock {
    pub time: f32,
    pub pulse: f32,
    pub fps_cap: u32,
    last_frame_at: Option<Instant>,
    last_redraw_instant: Option<Instant>,
    next_frame_at: Option<Instant>,
}

impl ShaderClock {
    pub fn new(fps_cap: u32) -> Self {
        Self {
            time: 0.0,
            pulse: 0.0,
            fps_cap: if fps_cap <= 30 { 30 } else { 60 },
            last_frame_at: None,
            last_redraw_instant: None,
            next_frame_at: None,
        }
    }

    pub fn set_fps_cap(&mut self, fps: u32) {
        self.fps_cap = if fps <= 30 { 30 } else { 60 };
    }

    pub fn trigger_pulse(&mut self, strength: f32) {
        self.pulse = self.pulse.max(strength.clamp(0.0, 1.0));
    }

    pub fn reset(&mut self) {
        self.last_frame_at = None;
        self.last_redraw_instant = None;
        self.next_frame_at = None;
    }

    /// Advances `time` and decays `pulse` at most once per redraw `now`, returning the next
    /// frame target instant according to `fps_cap`.
    pub fn tick(&mut self, now: Instant) -> Instant {
        if self.last_redraw_instant == Some(now) {
            if let Some(next) = self.next_frame_at {
                return next;
            }
        }

        let cap = self.fps_cap.max(15);
        let default_dt = 1.0 / cap as f32;
        let dt = self
            .last_frame_at
            .map(|prev| now.saturating_duration_since(prev).as_secs_f32())
            .unwrap_or(default_dt)
            .min(0.1);

        self.last_frame_at = Some(now);
        self.last_redraw_instant = Some(now);
        self.time += dt;
        self.pulse = (self.pulse - dt * 2.2).max(0.0);

        let next = now + Duration::from_nanos(1_000_000_000 / cap as u64);
        self.next_frame_at = Some(next);
        next
    }

    pub fn snapshot(&self) -> (f32, f32) {
        (self.time, self.pulse)
    }
}

static CURSOR_POS: OnceLock<Mutex<Option<Point>>> = OnceLock::new();
static BACKDROP_ERROR_SLOT: OnceLock<Arc<Mutex<Option<String>>>> = OnceLock::new();
static OVERLAY_ERROR_SLOT: OnceLock<Arc<Mutex<Option<String>>>> = OnceLock::new();

pub fn backdrop_error_slot() -> Arc<Mutex<Option<String>>> {
    BACKDROP_ERROR_SLOT
        .get_or_init(|| Arc::new(Mutex::new(None)))
        .clone()
}

pub fn overlay_error_slot() -> Arc<Mutex<Option<String>>> {
    OVERLAY_ERROR_SLOT
        .get_or_init(|| Arc::new(Mutex::new(None)))
        .clone()
}

fn cursor_slot() -> &'static Mutex<Option<Point>> {
    CURSOR_POS.get_or_init(|| Mutex::new(None))
}

/// Records the latest window cursor position without dispatching an Iced `Message`.
pub fn set_cursor_pos(pos: Point) {
    if let Ok(mut guard) = cursor_slot().lock() {
        *guard = Some(pos);
    }
}

/// Returns the latest recorded window cursor position if known.
pub fn last_cursor_pos() -> Option<Point> {
    cursor_slot().lock().ok().and_then(|g| *g)
}

/// Returns the latest recorded window cursor position.
pub fn cursor_pos() -> Point {
    last_cursor_pos().unwrap_or_else(|| Point::new(0.0, 0.0))
}

/// Normalizes the recorded cursor position to bottom-left `[0..1]` UV coordinates.
#[allow(dead_code)]
pub fn normalized_mouse_uv(window_size: Size) -> [f32; 2] {
    let pos = cursor_pos();
    let w = window_size.width.max(1.0);
    let h = window_size.height.max(1.0);
    [
        (pos.x / w).clamp(0.0, 1.0),
        (1.0 - (pos.y / h)).clamp(0.0, 1.0),
    ]
}

/// Translates a window-space cursor position into local bottom-left `[0..1]` UV coordinates
/// relative to a shaded pane's `bounds`.
pub fn local_mouse_uv(cursor_pos: Option<Point>, bounds: Rectangle) -> [f32; 2] {
    let Some(pos) = cursor_pos else {
        return [0.5, 0.5];
    };
    let w = bounds.width.max(1.0);
    let h = bounds.height.max(1.0);
    [
        ((pos.x - bounds.x) / w).clamp(-1.0, 2.0),
        (1.0 - ((pos.y - bounds.y) / h)).clamp(-1.0, 2.0),
    ]
}

/// Shared std140-aligned 128-byte uniform block passed to both backdrop and overlay shaders
/// at `@group(0) @binding(0)`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct ShaderUniforms {
    pub u_resolution: [f32; 2],
    pub u_mouse: [f32; 2],
    pub u_time: f32,
    pub u_scale: f32,
    pub u_drawer_progress: f32,
    pub u_event_pulse: f32,
    pub u_bg_main: [f32; 4],
    pub u_bg_pill: [f32; 4],
    pub u_fg_main: [f32; 4],
    pub u_accent: [f32; 4],
    pub u_accent2: [f32; 4],
    pub u_selection: [f32; 4],
}

/// Per-island compositing uniforms bound at `@group(0) @binding(1)` for both backdrop and
/// overlay shaders so custom WGSL/GLSL shaders clip accurately to per-corner island radii
/// and attenuate cleanly with `Surface Opacity`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct ShaderCompositeUniforms {
    pub bounds_origin: [f32; 2],
    pub bounds_size: [f32; 2],
    pub radii: [f32; 4],
    pub alpha_scale: f32,
    pub is_srgb: f32,
    pub _pad: [f32; 2],
}

/// Computes the backdrop shader alpha attenuation factor from `surface_alpha` (`glass_opacity`)
/// so shaders sit softly behind dark charcoal glass without washing it out.
pub fn backdrop_alpha_scale(surface_alpha: f32) -> f32 {
    let sa = surface_alpha.clamp(0.30, 1.0);
    let t = (sa - 0.30) / 0.70;
    (BACKDROP_ALPHA_MAX - t * (BACKDROP_ALPHA_MAX - BACKDROP_ALPHA_MIN))
        .clamp(BACKDROP_ALPHA_MIN, BACKDROP_ALPHA_MAX)
}

/// Computes the overlay shader alpha attenuation factor from `surface_alpha` (`glass_opacity`)
/// so scanlines, grids, and vignettes remain subtle over dark glass and text.
pub fn overlay_alpha_scale(surface_alpha: f32) -> f32 {
    let sa = surface_alpha.clamp(0.30, 1.0);
    let t = (sa - 0.30) / 0.70;
    (OVERLAY_ALPHA_MAX - t * (OVERLAY_ALPHA_MAX - OVERLAY_ALPHA_MIN))
        .clamp(OVERLAY_ALPHA_MIN, OVERLAY_ALPHA_MAX)
}
