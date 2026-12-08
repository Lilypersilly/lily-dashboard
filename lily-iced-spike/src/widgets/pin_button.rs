#![allow(dead_code)]

//! Reusable monochrome `AnimatedPinButton` widget using widget-local `MotionValue` state:
//! smooth `120ms` ease-out accent tint crossfade + pushpin orientation rotation (`32°` unpinned
//! <-> `0°` pinned) and tactile hover/press feedback, stopping redraws (`0 Hz` idle) once settled.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use iced::advanced::graphics::color as gfx_color;
use iced::advanced::graphics::mesh::{Indexed, Mesh, Renderer as MeshRenderer, SolidVertex2D};
use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::renderer;
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::{Clipboard, Shell, Widget};
use iced::border::{self, Radius};
use iced::window;
use iced::{
    Background, Border, Color, Element, Event, Length, Rectangle, Shadow, Size, Transformation,
    Vector,
};

use crate::style::motion::{
    clamp_alpha, current_popup_opacity, lerp_color, scale_color_alpha, MotionValue,
};
use crate::style::StyleTokens;

pub const PIN_TOGGLE_DURATION: Duration = Duration::from_millis(120);
pub const PIN_HOVER_DURATION: Duration = Duration::from_millis(90);
pub const PIN_PRESS_DURATION: Duration = Duration::from_millis(70);
pub const PIN_PINNED_DEG: f32 = 0.0;
pub const PIN_UNPINNED_DEG: f32 = 32.0;

#[inline]
fn hash_key<K: Hash>(key: K) -> u64 {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

#[inline]
fn target_pin_t(pinned: bool) -> f32 {
    if pinned {
        1.0
    } else {
        0.0
    }
}

/// Pure widget-local state for [`AnimatedPinButton`], testable without a window or GPU surface.
#[derive(Clone, Copy, Debug)]
pub struct PinButtonState {
    key: Option<u64>,
    pinned: bool,
    hovered: bool,
    pressed: bool,
    pin_progress: MotionValue,
    hover_progress: MotionValue,
    press_progress: MotionValue,
}

impl PinButtonState {
    pub fn new(key: Option<u64>, pinned: bool, duration: Duration) -> Self {
        Self {
            key,
            pinned,
            hovered: false,
            pressed: false,
            pin_progress: MotionValue::new(target_pin_t(pinned), duration),
            hover_progress: MotionValue::new(0.0, PIN_HOVER_DURATION),
            press_progress: MotionValue::new(0.0, PIN_PRESS_DURATION),
        }
    }

    #[inline]
    pub fn pinned(&self) -> bool {
        self.pinned
    }

    #[inline]
    pub fn pin_t(&self) -> f32 {
        clamp_alpha(self.pin_progress.value())
    }

    #[inline]
    pub fn hover_t(&self) -> f32 {
        clamp_alpha(self.hover_progress.value())
    }

    #[inline]
    pub fn press_t(&self) -> f32 {
        clamp_alpha(self.press_progress.value())
    }

    #[inline]
    pub fn angle_deg(&self) -> f32 {
        PIN_UNPINNED_DEG + (PIN_PINNED_DEG - PIN_UNPINNED_DEG) * self.pin_t()
    }

    #[inline]
    pub fn is_animating(&self) -> bool {
        self.pin_progress.is_animating()
            || self.hover_progress.is_animating()
            || self.press_progress.is_animating()
    }

    #[inline]
    pub fn needs_initial_redraw(&self) -> bool {
        self.pin_progress.needs_initial_redraw()
            || self.hover_progress.needs_initial_redraw()
            || self.press_progress.needs_initial_redraw()
    }

    /// Reconciles widget-local state against the latest `key` and `pinned` flag.
    /// Returns `true` if a new toggle transition started.
    pub fn reconcile(&mut self, key: Option<u64>, pinned: bool, duration: Duration) -> bool {
        self.pin_progress.set_duration(duration);

        if self.key != key {
            self.key = key;
            self.pinned = pinned;
            self.hovered = false;
            self.pressed = false;
            self.pin_progress.snap(target_pin_t(pinned));
            self.hover_progress.snap(0.0);
            self.press_progress.snap(0.0);
            return false;
        }

        self.pinned = pinned;
        self.pin_progress.set_target(target_pin_t(pinned))
    }

    pub fn set_hovered(&mut self, hovered: bool) -> bool {
        self.hovered = hovered;
        self.hover_progress
            .set_target(if hovered { 1.0 } else { 0.0 })
    }

    pub fn set_pressed(&mut self, pressed: bool) -> bool {
        self.pressed = pressed;
        self.press_progress
            .set_target(if pressed { 1.0 } else { 0.0 })
    }

    pub fn advance(&mut self, now: Instant) -> bool {
        let a = self.pin_progress.advance(now);
        let b = self.hover_progress.advance(now);
        let c = self.press_progress.advance(now);
        a || b || c
    }

    pub fn advance_dt(&mut self, dt_secs: f32) -> bool {
        let a = self.pin_progress.advance_dt(dt_secs);
        let b = self.hover_progress.advance_dt(dt_secs);
        let c = self.press_progress.advance_dt(dt_secs);
        a || b || c
    }
}

fn push_quad(
    vertices: &mut Vec<SolidVertex2D>,
    indices: &mut Vec<u32>,
    pts: [(f32, f32); 4],
    packed: gfx_color::Packed,
) {
    let base = vertices.len() as u32;
    for (x, y) in pts {
        vertices.push(SolidVertex2D {
            position: [x, y],
            color: packed,
        });
    }
    indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
}

fn build_pin_mesh(
    bounds: Rectangle,
    glyph_size: f32,
    angle_deg: f32,
    scale: f32,
    offset_y: f32,
    color: Color,
    clip_bounds: Rectangle,
) -> Option<Mesh> {
    let r = glyph_size.min(bounds.width).min(bounds.height).max(0.0) * 0.42 * scale;
    if r <= 0.35 || color.a <= 0.002 {
        return None;
    }

    let cx = bounds.x + bounds.width * 0.5;
    let cy = bounds.y + bounds.height * 0.5 + offset_y;
    let rad = angle_deg.to_radians();
    let (sin_a, cos_a) = rad.sin_cos();
    let packed = gfx_color::pack(color);

    let xform = |(lx, ly): (f32, f32)| -> (f32, f32) {
        let rx = lx * cos_a - ly * sin_a;
        let ry = lx * sin_a + ly * cos_a;
        (cx + rx, cy + ry)
    };

    let mut vertices = Vec::with_capacity(15);
    let mut indices = Vec::with_capacity(21);

    // Pushpin cap (top bar)
    push_quad(
        &mut vertices,
        &mut indices,
        [
            xform((-0.58 * r, -0.92 * r)),
            xform((0.58 * r, -0.92 * r)),
            xform((0.58 * r, -0.56 * r)),
            xform((-0.58 * r, -0.56 * r)),
        ],
        packed,
    );

    // Tapered body
    push_quad(
        &mut vertices,
        &mut indices,
        [
            xform((-0.36 * r, -0.56 * r)),
            xform((0.36 * r, -0.56 * r)),
            xform((0.46 * r, 0.06 * r)),
            xform((-0.46 * r, 0.06 * r)),
        ],
        packed,
    );

    // Flange collar
    push_quad(
        &mut vertices,
        &mut indices,
        [
            xform((-0.78 * r, 0.06 * r)),
            xform((0.78 * r, 0.06 * r)),
            xform((0.78 * r, 0.34 * r)),
            xform((-0.78 * r, 0.34 * r)),
        ],
        packed,
    );

    // Needle tip
    let base = vertices.len() as u32;
    for pt in [
        xform((-0.14 * r, 0.34 * r)),
        xform((0.14 * r, 0.34 * r)),
        xform((0.0, 0.96 * r)),
    ] {
        vertices.push(SolidVertex2D {
            position: [pt.0, pt.1],
            color: packed,
        });
    }
    indices.extend_from_slice(&[base, base + 1, base + 2]);

    Some(Mesh::Solid {
        buffers: Indexed { vertices, indices },
        transformation: Transformation::IDENTITY,
        clip_bounds,
    })
}

#[derive(Clone, Copy, Debug)]
struct PinVisualPalette {
    unpinned_bg_idle: Color,
    unpinned_bg_hover: Color,
    unpinned_bg_pressed: Color,
    unpinned_border_idle: Color,
    unpinned_border_hover: Color,
    unpinned_border_pressed: Color,
    unpinned_fg_idle: Color,
    unpinned_fg_hover: Color,
    pinned_bg_idle: Color,
    pinned_bg_hover: Color,
    pinned_bg_pressed: Color,
    pinned_border_idle: Color,
    pinned_border_hover: Color,
    pinned_border_pressed: Color,
    pinned_fg: Color,
    pressed_fg: Color,
}

impl PinVisualPalette {
    fn from_tokens(tokens: &StyleTokens) -> Self {
        Self {
            unpinned_bg_idle: tokens.fg_alpha(0.08),
            unpinned_bg_hover: tokens.fg_alpha(0.15),
            unpinned_bg_pressed: tokens.fg_alpha(0.22),
            unpinned_border_idle: tokens.fg_alpha(0.16),
            unpinned_border_hover: tokens.accent(0.50),
            unpinned_border_pressed: tokens.accent(0.75),
            unpinned_fg_idle: tokens.fg_muted(),
            unpinned_fg_hover: tokens.fg_main(),
            pinned_bg_idle: tokens.accent(0.28),
            pinned_bg_hover: tokens.accent(0.38),
            pinned_bg_pressed: tokens.accent(0.48),
            pinned_border_idle: tokens.accent2(0.85),
            pinned_border_hover: tokens.accent2(1.0),
            pinned_border_pressed: tokens.accent2(1.0),
            pinned_fg: tokens.accent2(1.0),
            pressed_fg: tokens.fg_main(),
        }
    }
}

/// Tactile monochrome pin toggle button with `120ms` ease-out accent tint crossfade
/// and pushpin orientation feedback (`32°` unpinned <-> `0°` pinned).
pub struct AnimatedPinButton<Message> {
    pinned: bool,
    on_press: Message,
    key: Option<u64>,
    duration: Duration,
    glyph_size: f32,
    radius: f32,
    palette: PinVisualPalette,
}

pub fn animated_pin_button<M: Clone>(
    tokens: &StyleTokens,
    pinned: bool,
    on_press: M,
) -> AnimatedPinButton<M> {
    AnimatedPinButton {
        pinned,
        on_press,
        key: None,
        duration: PIN_TOGGLE_DURATION,
        glyph_size: tokens.fs(12.0).max(8.0),
        radius: (7.0 * tokens.rounding_scale).max(0.0),
        palette: PinVisualPalette::from_tokens(tokens),
    }
}

impl<Message> AnimatedPinButton<Message> {
    pub fn key<K: Hash>(mut self, key: K) -> Self {
        self.key = Some(hash_key(key));
        self
    }

    pub fn key_u64(mut self, key: u64) -> Self {
        self.key = Some(key);
        self
    }

    pub fn duration(mut self, duration: Duration) -> Self {
        self.duration = duration;
        self
    }
}

impl<Message: Clone> Widget<Message, iced::Theme, iced::Renderer> for AnimatedPinButton<Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<PinButtonState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(PinButtonState::new(self.key, self.pinned, self.duration))
    }

    fn diff(&self, tree: &mut Tree) {
        let st = tree.state.downcast_mut::<PinButtonState>();
        st.reconcile(self.key, self.pinned, self.duration);
    }

    fn size(&self) -> Size<Length> {
        let w = (self.glyph_size + 14.0).round();
        let h = ((self.glyph_size + 2.0).max(14.0) + 6.0).round();
        Size::new(Length::Fixed(w), Length::Fixed(h))
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let w = (self.glyph_size + 14.0).round();
        let h = ((self.glyph_size + 2.0).max(14.0) + 6.0).round();
        layout::atomic(limits, Length::Fixed(w), Length::Fixed(h))
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let st = tree.state.downcast_mut::<PinButtonState>();
        let mut redraw = false;

        match event {
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                if st.set_hovered(cursor.is_over(bounds)) {
                    redraw = true;
                }
            }
            Event::Mouse(mouse::Event::CursorLeft) => {
                if st.set_hovered(false) {
                    redraw = true;
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if cursor.is_over(bounds) {
                    let _ = st.set_pressed(true);
                    shell.capture_event();
                    redraw = true;
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if st.pressed {
                    let _ = st.set_pressed(false);
                    if cursor.is_over(bounds) {
                        shell.publish(self.on_press.clone());
                    }
                    shell.capture_event();
                    redraw = true;
                }
            }
            Event::Window(window::Event::RedrawRequested(now)) => {
                if st.advance(*now) {
                    redraw = true;
                }
            }
            _ => {}
        }

        if redraw || st.needs_initial_redraw() {
            shell.request_redraw();
        }
    }

    fn mouse_interaction(
        &self,
        _tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if cursor.is_over(layout.bounds()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _renderer_style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        let popup_op = current_popup_opacity();
        if popup_op <= 0.001 {
            return;
        }

        let bounds = layout.bounds();
        let Some(clipped) = bounds.intersection(viewport) else {
            return;
        };

        let st = *tree.state.downcast_ref::<PinButtonState>();
        let pin_t = st.pin_t();
        let hover_t = st.hover_t();
        let press_t = st.press_t();

        let unpinned_bg = lerp_color(
            lerp_color(self.palette.unpinned_bg_idle, self.palette.unpinned_bg_hover, hover_t),
            self.palette.unpinned_bg_pressed,
            press_t,
        );
        let pinned_bg = lerp_color(
            lerp_color(self.palette.pinned_bg_idle, self.palette.pinned_bg_hover, hover_t),
            self.palette.pinned_bg_pressed,
            press_t,
        );
        let bg = scale_color_alpha(lerp_color(unpinned_bg, pinned_bg, pin_t), popup_op);

        let unpinned_border = lerp_color(
            lerp_color(
                self.palette.unpinned_border_idle,
                self.palette.unpinned_border_hover,
                hover_t,
            ),
            self.palette.unpinned_border_pressed,
            press_t,
        );
        let pinned_border = lerp_color(
            lerp_color(
                self.palette.pinned_border_idle,
                self.palette.pinned_border_hover,
                hover_t,
            ),
            self.palette.pinned_border_pressed,
            press_t,
        );
        let border_col = scale_color_alpha(lerp_color(unpinned_border, pinned_border, pin_t), popup_op);

        let unpinned_fg = lerp_color(
            lerp_color(self.palette.unpinned_fg_idle, self.palette.unpinned_fg_hover, hover_t),
            self.palette.pressed_fg,
            press_t,
        );
        let pinned_fg = lerp_color(self.palette.pinned_fg, self.palette.pressed_fg, press_t * 0.35);
        let fg = scale_color_alpha(lerp_color(unpinned_fg, pinned_fg, pin_t), popup_op);

        renderer.fill_quad(
            renderer::Quad {
                bounds,
                border: Border {
                    color: border_col,
                    width: 1.0,
                    radius: Radius::from(self.radius),
                },
                shadow: Shadow {
                    color: scale_color_alpha(Color::BLACK, 0.14 * press_t * popup_op),
                    offset: Vector::new(0.0, 1.0),
                    blur_radius: 2.0 * press_t,
                },
                snap: true,
            },
            Background::Color(bg),
        );

        let scale = 1.0 - 0.08 * press_t;
        let offset_y = 0.5 * pin_t + 1.0 * press_t;
        if let Some(mesh) = build_pin_mesh(
            bounds,
            self.glyph_size,
            st.angle_deg(),
            scale,
            offset_y,
            fg,
            clipped,
        ) {
            renderer.draw_mesh(mesh);
        }
    }
}

impl<'a, Message: Clone + 'a> From<AnimatedPinButton<Message>> for Element<'a, Message> {
    fn from(btn: AnimatedPinButton<Message>) -> Self {
        Element::new(btn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_button_state_crossfades_rotates_presses_and_settles_to_zero_idle() {
        let mut st = PinButtonState::new(Some(1), false, PIN_TOGGLE_DURATION);
        assert!(!st.pinned());
        assert_eq!(st.pin_t(), 0.0);
        assert_eq!(st.angle_deg(), PIN_UNPINNED_DEG);
        assert!(!st.is_animating());
        assert!(!st.advance(Instant::now()));

        // Toggle pinned -> starts 120ms ease-out crossfade + orientation settle to 0 deg
        assert!(st.reconcile(Some(1), true, PIN_TOGGLE_DURATION));
        assert!(st.pinned());
        assert!(st.is_animating());
        assert!(st.needs_initial_redraw());

        let t0 = Instant::now();
        assert!(st.advance(t0));
        assert_eq!(st.pin_t(), 0.0);

        let t1 = t0 + Duration::from_millis(45);
        assert!(st.advance(t1));
        let t2 = t1 + Duration::from_millis(35);
        assert!(st.advance(t2));
        assert!(st.pin_t() > 0.5 && st.pin_t() < 1.0);
        assert!(st.angle_deg() > PIN_PINNED_DEG && st.angle_deg() < PIN_UNPINNED_DEG);

        let t3 = t2 + Duration::from_millis(45);
        assert!(!st.advance(t3));
        assert!(!st.is_animating());
        assert_eq!(st.pin_t(), 1.0);
        assert_eq!(st.angle_deg(), PIN_PINNED_DEG);
        assert!(!st.advance(t3 + Duration::from_millis(16)));

        // Tactile press & release also settle cleanly to 0 Hz idle
        assert!(st.set_pressed(true));
        assert!(st.is_animating());
        let mut t = t3;
        assert!(st.advance(t));
        for _ in 0..3 {
            t += Duration::from_millis(35);
            let _ = st.advance(t);
        }
        assert!(!st.is_animating());
        assert_eq!(st.press_t(), 1.0);

        assert!(st.set_pressed(false));
        assert!(st.advance(t));
        for _ in 0..3 {
            t += Duration::from_millis(35);
            let _ = st.advance(t);
        }
        assert!(!st.is_animating());
        assert_eq!(st.press_t(), 0.0);

        // Slot recycle with a new key snaps without spurious transition
        assert!(!st.reconcile(Some(2), false, PIN_TOGGLE_DURATION));
        assert!(!st.pinned());
        assert_eq!(st.pin_t(), 0.0);
        assert_eq!(st.angle_deg(), PIN_UNPINNED_DEG);
        assert!(!st.is_animating());
        assert!(!st.needs_initial_redraw());
    }
}
