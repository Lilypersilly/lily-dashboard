#![allow(dead_code)]

//! Reusable `SmoothBar` and `SmoothScrubber` widgets using frame-rate-independent
//! exponential decay (~90ms settle, zero overshoot) for discrete updates, with
//! immediate 1:1 drag bypass and strict `0 Hz` idle termination once settled.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::renderer;
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::{Clipboard, Shell, Widget};
use iced::touch;
use iced::widget::progress_bar;
use iced::window;
use iced::{
    border, Background, Border, Color, Element, Event, Gradient, Length, Rectangle, Shadow, Size,
    Theme,
};

use crate::style::motion::{
    clamp_alpha, current_popup_opacity, lerp_color, scale_color_alpha, MotionValue,
};
use crate::style::StyleTokens;

/// Exponential decay stiffness `k` (1/s) for discrete meter/bar updates:
/// covers ~90% in ~42ms and settles within ~90ms with zero overshoot.
pub const SMOOTH_BAR_DECAY_RATE: f32 = 55.0;

/// Normalized distance below which the bar snaps directly to `target` and stops redrawing (`0 Hz`).
pub const SMOOTH_BAR_SNAP_EPSILON: f32 = 0.002;

/// Maximum per-frame delta time (seconds) to avoid visual jumps after compositor stalls.
pub const SMOOTH_BAR_MAX_DT_SECS: f32 = 0.05;

#[inline]
fn hash_key<K: Hash>(key: K) -> u64 {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

fn scale_background_alpha(bg: Background, factor: f32) -> Background {
    if factor >= 0.999 {
        return bg;
    }
    match bg {
        Background::Color(c) => Background::Color(scale_color_alpha(c, factor)),
        Background::Gradient(Gradient::Linear(mut lin)) => {
            for stop in lin.stops.iter_mut().flatten() {
                stop.color = scale_color_alpha(stop.color, factor);
            }
            Background::Gradient(Gradient::Linear(lin))
        }
    }
}

/// Pure widget-local exponential-decay state for normalized (`0.0..=1.0`) progress and scrubbers.
#[derive(Clone, Copy, Debug)]
pub struct SmoothBarState {
    key: Option<u64>,
    current: f32,
    target: f32,
    dragging: bool,
    last_tick: Option<Instant>,
}

impl SmoothBarState {
    pub fn new(initial: f32) -> Self {
        Self::with_key(None, initial)
    }

    pub fn with_key(key: Option<u64>, initial: f32) -> Self {
        let v = clamp_alpha(initial);
        Self {
            key,
            current: v,
            target: v,
            dragging: false,
            last_tick: None,
        }
    }

    #[inline]
    pub fn value(&self) -> f32 {
        self.current
    }

    #[inline]
    pub fn target(&self) -> f32 {
        self.target
    }

    #[inline]
    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    #[inline]
    pub fn is_animating(&self) -> bool {
        !self.dragging && (self.target - self.current).abs() > SMOOTH_BAR_SNAP_EPSILON
    }

    #[inline]
    pub fn needs_initial_redraw(&self) -> bool {
        self.is_animating() && self.last_tick.is_none()
    }

    pub fn snap(&mut self, value: f32) {
        let v = clamp_alpha(value);
        self.current = v;
        self.target = v;
        self.last_tick = None;
    }

    pub fn set_dragging(&mut self, dragging: bool) {
        if self.dragging == dragging {
            return;
        }
        self.dragging = dragging;
        if dragging {
            self.current = self.target;
            self.last_tick = None;
        }
    }

    /// Updates target. Bypasses interpolation 1:1 whenever `dragging` is active.
    /// Returns `true` if interpolation is active and needs redraws.
    pub fn set_target(&mut self, target: f32) -> bool {
        let target = clamp_alpha(target);
        if self.dragging {
            self.current = target;
            self.target = target;
            self.last_tick = None;
            return false;
        }
        self.target = target;
        if (self.target - self.current).abs() <= SMOOTH_BAR_SNAP_EPSILON {
            self.current = target;
            self.last_tick = None;
            return false;
        }
        true
    }

    /// Reconciles against an identity `key` and `target`: key changes snap immediately
    /// instead of gliding between unrelated items/tracks.
    pub fn reconcile(&mut self, key: Option<u64>, target: f32) -> bool {
        if self.key != key {
            self.key = key;
            self.snap(target);
            return false;
        }
        self.set_target(target)
    }

    /// Advances using `now`. Returns `true` while still animating, `false` at `0 Hz` idle.
    pub fn advance(&mut self, now: Instant) -> bool {
        if !self.is_animating() {
            self.current = self.target;
            self.last_tick = None;
            return false;
        }
        let Some(prev) = self.last_tick else {
            self.last_tick = Some(now);
            return true;
        };
        let dt = now
            .saturating_duration_since(prev)
            .as_secs_f32()
            .clamp(0.0, SMOOTH_BAR_MAX_DT_SECS);
        self.last_tick = Some(now);
        self.advance_dt(dt)
    }

    /// Deterministic delta-time advance (also used in unit tests).
    pub fn advance_dt(&mut self, dt_secs: f32) -> bool {
        if !self.is_animating() {
            self.current = self.target;
            self.last_tick = None;
            return false;
        }
        let dt = if dt_secs.is_finite() {
            dt_secs.max(0.0)
        } else {
            0.0
        };
        if dt <= 0.0 {
            return true;
        }
        let decay = (-SMOOTH_BAR_DECAY_RATE * dt).exp();
        let lo = self.current.min(self.target);
        let hi = self.current.max(self.target);
        let next = (self.target + (self.current - self.target) * decay).clamp(lo, hi);
        if (self.target - next).abs() <= SMOOTH_BAR_SNAP_EPSILON {
            self.current = self.target;
            self.last_tick = None;
            false
        } else {
            self.current = next;
            true
        }
    }
}

/// Drop-in smoothly interpolated progress/meter bar (`0 Hz` idle once settled).
pub struct SmoothBar<'a> {
    norm_value: f32,
    key: Option<u64>,
    length: Length,
    girth: Length,
    dragging: bool,
    style: Option<Box<dyn Fn(&Theme) -> progress_bar::Style + 'a>>,
}

pub fn smooth_bar<'a>(range: RangeInclusive<f32>, value: f32) -> SmoothBar<'a> {
    let (start, end) = (*range.start(), *range.end());
    let norm = if end > start && value.is_finite() {
        ((value - start) / (end - start)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    SmoothBar {
        norm_value: norm,
        key: None,
        length: Length::Fill,
        girth: Length::Fixed(10.0),
        dragging: false,
        style: None,
    }
}

impl<'a> SmoothBar<'a> {
    pub fn key<K: Hash>(mut self, key: K) -> Self {
        self.key = Some(hash_key(key));
        self
    }

    pub fn key_u64(mut self, key: u64) -> Self {
        self.key = Some(key);
        self
    }

    pub fn length(mut self, length: impl Into<Length>) -> Self {
        self.length = length.into();
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.length = width.into();
        self
    }

    pub fn girth(mut self, girth: impl Into<Length>) -> Self {
        self.girth = girth.into();
        self
    }

    pub fn dragging(mut self, dragging: bool) -> Self {
        self.dragging = dragging;
        self
    }

    pub fn style(mut self, f: impl Fn(&Theme) -> progress_bar::Style + 'a) -> Self {
        self.style = Some(Box::new(f));
        self
    }

    fn resolve_style(&self, theme: &Theme) -> progress_bar::Style {
        if let Some(ref f) = self.style {
            f(theme)
        } else {
            let pal = theme.extended_palette();
            progress_bar::Style {
                background: Background::Color(pal.background.strong.color),
                bar: Background::Color(pal.primary.base.color),
                border: Border {
                    color: Color::TRANSPARENT,
                    width: 0.0,
                    radius: border::Radius::from(4.0),
                },
            }
        }
    }
}

impl<'a, Message: 'a> Widget<Message, Theme, iced::Renderer> for SmoothBar<'a> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<SmoothBarState>()
    }

    fn state(&self) -> tree::State {
        let mut st = SmoothBarState::with_key(self.key, self.norm_value);
        st.set_dragging(self.dragging);
        tree::State::new(st)
    }

    fn diff(&self, tree: &mut Tree) {
        let st = tree.state.downcast_mut::<SmoothBarState>();
        st.set_dragging(self.dragging);
        st.reconcile(self.key, self.norm_value);
    }

    fn size(&self) -> Size<Length> {
        Size::new(self.length, self.girth)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::atomic(limits, self.length, self.girth)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        _layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let st = tree.state.downcast_mut::<SmoothBarState>();
        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            if st.advance(*now) {
                shell.request_redraw();
            }
        } else if st.needs_initial_redraw() {
            shell.request_redraw();
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        _renderer_style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        let bounds = layout.bounds();
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return;
        }
        let st = *tree.state.downcast_ref::<SmoothBarState>();
        let fill = clamp_alpha(st.value());
        let popup_op = current_popup_opacity();
        let style = self.resolve_style(theme);

        renderer.fill_quad(
            renderer::Quad {
                bounds,
                border: Border {
                    color: scale_color_alpha(style.border.color, popup_op),
                    ..style.border
                },
                ..renderer::Quad::default()
            },
            scale_background_alpha(style.background, popup_op),
        );

        let active_w = bounds.width * fill;
        if active_w > 0.5 {
            renderer.fill_quad(
                renderer::Quad {
                    bounds: Rectangle {
                        width: active_w,
                        ..bounds
                    },
                    border: Border {
                        color: Color::TRANSPARENT,
                        width: 0.0,
                        radius: style.border.radius,
                    },
                    ..renderer::Quad::default()
                },
                scale_background_alpha(style.bar, popup_op),
            );
        }
    }
}

impl<'a, Message: 'a> From<SmoothBar<'a>> for Element<'a, Message> {
    fn from(bar: SmoothBar<'a>) -> Self {
        Element::new(bar)
    }
}

#[derive(Clone, Copy, Debug)]
struct SmoothScrubberState {
    bar: SmoothBarState,
    hovered: bool,
    hover_t: MotionValue,
    drag_t: MotionValue,
    last_emitted: Option<f64>,
}

impl SmoothScrubberState {
    fn new(key: Option<u64>, initial: f32) -> Self {
        Self {
            bar: SmoothBarState::with_key(key, initial),
            hovered: false,
            hover_t: MotionValue::new(0.0, Duration::from_millis(100)),
            drag_t: MotionValue::new(0.0, Duration::from_millis(90)),
            last_emitted: None,
        }
    }
}

#[derive(Clone, Copy)]
struct ScrubberColors {
    rail_active: Color,
    rail_bg: Color,
    rail_border: Color,
    handle_idle: Color,
    handle_hover: Color,
    handle_drag: Color,
    border_idle: Color,
    border_hover: Color,
    border_drag: Color,
    ring_color: Color,
}

impl ScrubberColors {
    fn from_tokens(tokens: &StyleTokens) -> Self {
        Self {
            rail_active: tokens.accent2(1.0),
            rail_bg: tokens.recessed_well_bg(0.94),
            rail_border: tokens.recessed_well_edge(),
            handle_idle: tokens.bg_main(1.0),
            handle_hover: tokens.bg_pill(1.0),
            handle_drag: tokens.accent_tint(0.34),
            border_idle: tokens.accent2(0.92),
            border_hover: tokens.accent2(1.0),
            border_drag: lerp_color(tokens.accent2(1.0), tokens.fg_main(), 0.35),
            ring_color: tokens.accent2(1.0),
        }
    }
}

/// Interactive `f64` scrubber that smoothly decays passive progress updates (~90ms, zero overshoot)
/// while bypassing interpolation 1:1 during user dragging (`0 Hz` idle once settled).
pub struct SmoothScrubber<'a, Message> {
    colors: ScrubberColors,
    range: RangeInclusive<f64>,
    norm_value: f32,
    key: Option<u64>,
    step: Option<f64>,
    on_change: Box<dyn Fn(f64) -> Message + 'a>,
    on_release: Option<Message>,
    width: Length,
}

pub fn smooth_scrubber<'a, Message: Clone + 'a>(
    tokens: &'a StyleTokens,
    range: RangeInclusive<f64>,
    value: f64,
    on_change: impl Fn(f64) -> Message + 'a,
) -> SmoothScrubber<'a, Message> {
    let (start, end) = (*range.start(), *range.end());
    let norm = if end > start && value.is_finite() {
        ((value - start) / (end - start)).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    SmoothScrubber {
        colors: ScrubberColors::from_tokens(tokens),
        range,
        norm_value: norm,
        key: None,
        step: None,
        on_change: Box::new(on_change),
        on_release: None,
        width: Length::Fill,
    }
}

impl<'a, Message: Clone + 'a> SmoothScrubber<'a, Message> {
    pub fn key<K: Hash>(mut self, key: K) -> Self {
        self.key = Some(hash_key(key));
        self
    }

    pub fn step(mut self, step: f64) -> Self {
        self.step = Some(step);
        self
    }

    pub fn on_release(mut self, msg: Message) -> Self {
        self.on_release = Some(msg);
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = width.into();
        self
    }

    fn apply_cursor_x(
        &self,
        st: &mut SmoothScrubberState,
        bounds: Rectangle,
        cursor_x: f32,
        shell: &mut Shell<'_, Message>,
    ) {
        let base_r = 6.0_f32;
        let usable_w = (bounds.width - base_r * 2.0).max(1.0);
        let raw_norm = ((cursor_x - (bounds.x + base_r)) / usable_w).clamp(0.0, 1.0);
        let (start, end) = (*self.range.start(), *self.range.end());
        let val = if end > start {
            let mut v = start + (end - start) * f64::from(raw_norm);
            if let Some(step) = self.step {
                if step > 0.0 && step.is_finite() {
                    v = start + ((v - start) / step).round() * step;
                }
            }
            v.clamp(start, end)
        } else {
            start
        };
        let stepped_norm = if end > start {
            ((val - start) / (end - start)).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        // 1:1 bypass while dragging: snap immediately without exponential lag.
        st.bar.snap(stepped_norm);
        if st.last_emitted.is_none_or(|prev| (prev - val).abs() > 1e-9) {
            st.last_emitted = Some(val);
            shell.publish((self.on_change)(val));
        }
    }
}

impl<'a, Message: Clone + 'a> Widget<Message, Theme, iced::Renderer>
    for SmoothScrubber<'a, Message>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<SmoothScrubberState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(SmoothScrubberState::new(self.key, self.norm_value))
    }

    fn diff(&self, tree: &mut Tree) {
        let st = tree.state.downcast_mut::<SmoothScrubberState>();
        if st.bar.key != self.key {
            st.bar.reconcile(self.key, self.norm_value);
            st.last_emitted = None;
        } else if !st.bar.is_dragging() {
            st.bar.reconcile(self.key, self.norm_value);
        }
    }

    fn size(&self) -> Size<Length> {
        Size::new(self.width, Length::Fixed(22.0))
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::atomic(limits, self.width, Length::Fixed(22.0))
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
        let st = tree.state.downcast_mut::<SmoothScrubberState>();
        let bounds = layout.bounds();
        let over = cursor.is_over(bounds);

        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(pos) = cursor.position_over(bounds) {
                    st.bar.set_dragging(true);
                    self.apply_cursor_x(st, bounds, pos.x, shell);
                    shell.capture_event();
                }
            }
            Event::Touch(touch::Event::FingerPressed { position, .. }) => {
                if bounds.contains(*position) {
                    st.bar.set_dragging(true);
                    self.apply_cursor_x(st, bounds, position.x, shell);
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if st.bar.is_dragging() {
                    self.apply_cursor_x(st, bounds, position.x, shell);
                    shell.capture_event();
                }
            }
            Event::Touch(touch::Event::FingerMoved { position, .. }) => {
                if st.bar.is_dragging() {
                    self.apply_cursor_x(st, bounds, position.x, shell);
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
            | Event::Touch(touch::Event::FingerLifted { .. } | touch::Event::FingerLost { .. }) => {
                if st.bar.is_dragging() {
                    st.bar.set_dragging(false);
                    st.last_emitted = None;
                    if let Some(ref msg) = self.on_release {
                        shell.publish(msg.clone());
                    }
                    shell.capture_event();
                }
            }
            _ => {}
        }

        st.hovered = over;
        let dragging = st.bar.is_dragging();
        let mut redraw = st.bar.needs_initial_redraw()
            || st.hover_t.needs_initial_redraw()
            || st.drag_t.needs_initial_redraw();
        if st.hover_t.set_target(if over || dragging { 1.0 } else { 0.0 }) {
            redraw = true;
        }
        if st.drag_t.set_target(if dragging { 1.0 } else { 0.0 }) {
            redraw = true;
        }
        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            let a = st.bar.advance(*now);
            let b = st.hover_t.advance(*now);
            let c = st.drag_t.advance(*now);
            if a || b || c {
                redraw = true;
            }
        }
        if redraw {
            shell.request_redraw();
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let st = *tree.state.downcast_ref::<SmoothScrubberState>();
        if st.bar.is_dragging() {
            mouse::Interaction::Grabbing
        } else if cursor.is_over(layout.bounds()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &Theme,
        _renderer_style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        let bounds = layout.bounds();
        if bounds.width <= 0.0 || bounds.height <= 0.0 {
            return;
        }
        let st = *tree.state.downcast_ref::<SmoothScrubberState>();
        let norm = clamp_alpha(st.bar.value());
        let hover_t = clamp_alpha(st.hover_t.value());
        let drag_t = clamp_alpha(st.drag_t.value());
        let popup_op = current_popup_opacity();

        let rail_h = 6.0_f32;
        let rail_y = bounds.y + (bounds.height - rail_h) * 0.5;
        let rail_bounds = Rectangle {
            x: bounds.x,
            y: rail_y,
            width: bounds.width,
            height: rail_h,
        };

        renderer.fill_quad(
            renderer::Quad {
                bounds: rail_bounds,
                border: Border {
                    color: scale_color_alpha(self.colors.rail_border, popup_op),
                    width: 1.0,
                    radius: border::Radius::from(999.0),
                },
                shadow: Shadow::default(),
                snap: false,
            },
            Background::Color(scale_color_alpha(self.colors.rail_bg, popup_op)),
        );

        let handle_r = 6.0 + 1.4 * hover_t + 1.0 * drag_t;
        let base_r = 6.0_f32;
        let usable_w = (bounds.width - base_r * 2.0).max(0.0);
        let cx = bounds.x + base_r + usable_w * norm;
        let cy = bounds.y + bounds.height * 0.5;

        let active_w = (cx - bounds.x).clamp(0.0, bounds.width);
        if active_w > 0.5 {
            renderer.fill_quad(
                renderer::Quad {
                    bounds: Rectangle {
                        x: bounds.x,
                        y: rail_y,
                        width: active_w,
                        height: rail_h,
                    },
                    border: Border {
                        color: Color::TRANSPARENT,
                        width: 0.0,
                        radius: border::Radius::from(999.0),
                    },
                    shadow: Shadow::default(),
                    snap: false,
                },
                Background::Color(scale_color_alpha(self.colors.rail_active, popup_op)),
            );
        }

        let halo_t = (hover_t * 0.60 + drag_t * 0.40).clamp(0.0, 1.0);
        if halo_t > 0.01 {
            let halo_r = handle_r + 3.5 + 1.5 * drag_t;
            let halo_a = (0.14 * hover_t + 0.14 * drag_t) * popup_op;
            if halo_a > 0.002 {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: Rectangle {
                            x: cx - halo_r,
                            y: cy - halo_r,
                            width: halo_r * 2.0,
                            height: halo_r * 2.0,
                        },
                        border: Border {
                            color: scale_color_alpha(self.colors.ring_color, halo_a * 1.4),
                            width: 1.0,
                            radius: border::Radius::from(999.0),
                        },
                        shadow: Shadow::default(),
                        snap: false,
                    },
                    Background::Color(scale_color_alpha(self.colors.ring_color, halo_a)),
                );
            }
        }

        let handle_bg = lerp_color(
            lerp_color(self.colors.handle_idle, self.colors.handle_hover, hover_t),
            self.colors.handle_drag,
            drag_t,
        );
        let border_color = lerp_color(
            lerp_color(self.colors.border_idle, self.colors.border_hover, hover_t),
            self.colors.border_drag,
            drag_t,
        );
        let border_width = 2.0 + 0.25 * hover_t + 0.45 * drag_t;
        renderer.fill_quad(
            renderer::Quad {
                bounds: Rectangle {
                    x: cx - handle_r,
                    y: cy - handle_r,
                    width: handle_r * 2.0,
                    height: handle_r * 2.0,
                },
                border: Border {
                    color: scale_color_alpha(border_color, popup_op),
                    width: border_width,
                    radius: border::Radius::from(999.0),
                },
                shadow: Shadow::default(),
                snap: false,
            },
            Background::Color(scale_color_alpha(handle_bg, popup_op)),
        );
    }
}

impl<'a, Message: Clone + 'a> From<SmoothScrubber<'a, Message>> for Element<'a, Message> {
    fn from(s: SmoothScrubber<'a, Message>) -> Self {
        Element::new(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smooth_bar_exp_decay_frame_rate_independent_zero_overshoot_and_zero_idle() {
        let mut bar_16 = SmoothBarState::new(0.2);
        let mut bar_8 = SmoothBarState::new(0.2);

        assert!(bar_16.set_target(0.8));
        assert!(bar_8.set_target(0.8));
        assert!(bar_16.is_animating());
        assert!(bar_16.needs_initial_redraw());

        // Frame-rate independence: 1x16ms == 2x8ms.
        assert!(bar_16.advance_dt(0.016));
        assert!(bar_8.advance_dt(0.008));
        assert!(bar_8.advance_dt(0.008));
        assert!((bar_16.value() - bar_8.value()).abs() < 1e-5);

        // Monotonic approach with zero overshoot over ~90-120ms until 0 Hz settle.
        let t0 = Instant::now();
        let mut bar = SmoothBarState::new(0.2);
        assert!(bar.set_target(0.8));
        assert!(bar.advance(t0));
        let mut prev = bar.value();
        let mut t = t0;
        let mut frames = 0;
        while bar.advance(t + Duration::from_millis(16)) {
            t += Duration::from_millis(16);
            frames += 1;
            let v = bar.value();
            assert!(v >= prev && v <= 0.8, "overshoot or non-monotonic: {v}");
            prev = v;
            assert!(frames < 12, "took too long to settle: {frames}");
        }
        assert!(frames >= 4 && frames <= 8, "expected ~90ms settle, got {frames} frames");
        assert!(!bar.is_animating());
        assert_eq!(bar.value(), 0.8);

        // Strict 0 Hz idle after settling.
        assert!(!bar.advance(t + Duration::from_millis(32)));
        assert!(!bar.needs_initial_redraw());
    }

    #[test]
    fn smooth_bar_drag_bypasses_interpolation_1_to_1() {
        let mut bar = SmoothBarState::new(0.1);
        bar.set_dragging(true);
        assert!(!bar.is_animating());

        // Every discrete update snaps 1:1 immediately with zero redraws requested.
        assert!(!bar.set_target(0.75));
        assert_eq!(bar.value(), 0.75);
        assert!(!bar.is_animating());
        assert!(!bar.needs_initial_redraw());
        assert!(!bar.advance(Instant::now()));

        assert!(!bar.set_target(0.35));
        assert_eq!(bar.value(), 0.35);

        // Releasing drag resumes smooth passive decay on subsequent updates.
        bar.set_dragging(false);
        assert!(bar.set_target(0.9));
        assert!(bar.is_animating());
        assert_eq!(bar.value(), 0.35);
    }

    #[test]
    fn smooth_bar_key_change_snaps_immediately() {
        let mut bar = SmoothBarState::with_key(Some(1), 0.2);
        assert!(bar.set_target(0.8));
        assert!(bar.is_animating());

        // Switching key snaps to the new item's value instead of gliding across items.
        assert!(!bar.reconcile(Some(2), 0.1));
        assert_eq!(bar.value(), 0.1);
        assert!(!bar.is_animating());
        assert!(!bar.advance(Instant::now()));
    }
}
