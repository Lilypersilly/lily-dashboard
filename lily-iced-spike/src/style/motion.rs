#![allow(dead_code)]

//! Lightweight widget-local micro-animation primitives and math helpers
//! with strict `0 Hz` idle guarantees once animations settle.

use std::cell::Cell;
use std::time::{Duration, Instant};

use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::overlay;
use iced::advanced::renderer;
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::widget::Operation;
use iced::advanced::{Clipboard, Shell, Widget};
use iced::window;
use iced::{Color, Element, Event, Length, Rectangle, Shadow, Size, Vector};

use super::css::CssShadow;

thread_local! {
    static POPUP_OPACITY: Cell<f32> = const { Cell::new(1.0) };
}

/// Returns the active scoped popup entrance opacity (`0.0..=1.0`), defaulting to `1.0`.
#[inline]
pub fn current_popup_opacity() -> f32 {
    POPUP_OPACITY.with(|cell| clamp_alpha(cell.get()))
}

struct PopupOpacityGuard(f32);

impl Drop for PopupOpacityGuard {
    fn drop(&mut self) {
        POPUP_OPACITY.with(|cell| cell.set(self.0));
    }
}

/// Executes `f` with a scoped thread-local popup opacity, always restoring the prior value.
pub fn with_popup_opacity<R>(op: f32, f: impl FnOnce() -> R) -> R {
    let clamped = clamp_alpha(op);
    let prev = POPUP_OPACITY.with(|cell| {
        let p = cell.get();
        cell.set(clamp_alpha(p * clamped));
        p
    });
    let _guard = PopupOpacityGuard(prev);
    f()
}

/// Cubic ease-out curve: `1 - (1 - t)^3` for `t` in `0.0..=1.0`.
#[inline]
pub fn cubic_ease_out(t: f32) -> f32 {
    if !t.is_finite() {
        return 0.0;
    }
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

/// Clamps alpha safely into `0.0..=1.0`, guarding NaN/inf to `0.0`.
#[inline]
pub fn clamp_alpha(a: f32) -> f32 {
    if a.is_finite() {
        a.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Multiplies `c.a` by `factor`, clamping both into `0.0..=1.0`.
#[inline]
pub fn scale_color_alpha(c: Color, factor: f32) -> Color {
    Color {
        a: clamp_alpha(clamp_alpha(c.a) * clamp_alpha(factor)),
        ..c
    }
}

/// Linearly interpolates two colors component-wise.
#[inline]
pub fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    Color::from_rgba(
        a.r + (b.r - a.r) * t,
        a.g + (b.g - a.g) * t,
        a.b + (b.b - a.b) * t,
        clamp_alpha(a.a + (b.a - a.a) * t),
    )
}

/// Darkens RGB channels by `amount` (`0.0..=1.0`) while preserving alpha.
#[inline]
pub fn darken_color(c: Color, amount: f32) -> Color {
    let amt = if amount.is_finite() {
        amount.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let k = 1.0 - amt;
    Color::from_rgba(
        (c.r * k).clamp(0.0, 1.0),
        (c.g * k).clamp(0.0, 1.0),
        (c.b * k).clamp(0.0, 1.0),
        clamp_alpha(c.a),
    )
}

/// Scales a `CssShadow` by `alpha_scale` and non-negative `depth_scale`.
#[inline]
pub fn scale_shadow(s: CssShadow, alpha_scale: f32, depth_scale: f32) -> CssShadow {
    let ds = if depth_scale.is_finite() {
        depth_scale.max(0.0)
    } else {
        0.0
    };
    CssShadow {
        inset: s.inset,
        offset_x: s.offset_x,
        offset_y: s.offset_y * ds,
        blur: s.blur * ds,
        spread: s.spread * ds,
        color: scale_color_alpha(s.color, alpha_scale),
    }
}

/// Scales an `iced::Shadow` by `alpha_scale` and non-negative `depth_scale`.
#[inline]
pub fn scale_iced_shadow(s: Shadow, alpha_scale: f32, depth_scale: f32) -> Shadow {
    let ds = if depth_scale.is_finite() {
        depth_scale.max(0.0)
    } else {
        0.0
    };
    Shadow {
        color: scale_color_alpha(s.color, alpha_scale),
        offset: Vector::new(s.offset.x, s.offset.y * ds),
        blur_radius: s.blur_radius * ds,
    }
}

/// Widget-local eased float value that settles cleanly to `target` and stops ticking (`0 Hz` idle).
#[derive(Clone, Copy, Debug)]
pub struct MotionValue {
    value: f32,
    from: f32,
    target: f32,
    progress: f32,
    duration: Duration,
    last_tick: Option<Instant>,
}

impl MotionValue {
    pub fn new(initial: f32, duration: Duration) -> Self {
        let v = if initial.is_finite() { initial } else { 0.0 };
        Self {
            value: v,
            from: v,
            target: v,
            progress: 1.0,
            duration,
            last_tick: None,
        }
    }

    pub fn starting_from(from: f32, target: f32, duration: Duration) -> Self {
        let f = if from.is_finite() { from } else { 0.0 };
        let t = if target.is_finite() { target } else { 0.0 };
        if (f - t).abs() <= 0.0001 || duration.is_zero() {
            return Self::new(t, duration);
        }
        Self {
            value: f,
            from: f,
            target: t,
            progress: 0.0,
            duration,
            last_tick: None,
        }
    }

    #[inline]
    pub fn value(&self) -> f32 {
        self.value
    }

    #[inline]
    pub fn target(&self) -> f32 {
        self.target
    }

    #[inline]
    pub fn needs_initial_redraw(&self) -> bool {
        self.is_animating() && self.last_tick.is_none()
    }

    #[inline]
    pub fn is_animating(&self) -> bool {
        self.progress < 1.0 && (self.value - self.target).abs() > 0.0001
    }

    pub fn set_duration(&mut self, duration: Duration) {
        self.duration = duration;
    }

    /// Updates target; returns `true` if a new animation was started and needs a redraw.
    pub fn set_target(&mut self, target: f32) -> bool {
        let target = if target.is_finite() { target } else { 0.0 };
        if (self.target - target).abs() <= 0.0001 {
            return false;
        }
        self.from = self.value;
        self.target = target;
        if self.duration.is_zero() || (self.value - target).abs() <= 0.0001 {
            self.value = target;
            self.progress = 1.0;
            self.last_tick = None;
            return false;
        }
        self.progress = 0.0;
        self.last_tick = None;
        true
    }

    pub fn snap(&mut self, value: f32) {
        let v = if value.is_finite() { value } else { 0.0 };
        self.value = v;
        self.from = v;
        self.target = v;
        self.progress = 1.0;
        self.last_tick = None;
    }

    /// Advances using `now`. Returns `true` if still animating and another frame is needed.
    pub fn advance(&mut self, now: Instant) -> bool {
        if !self.is_animating() {
            self.value = self.target;
            self.progress = 1.0;
            self.last_tick = None;
            return false;
        }
        let Some(prev) = self.last_tick else {
            self.last_tick = Some(now);
            return true;
        };
        let dt = now.saturating_duration_since(prev).as_secs_f32().clamp(0.0, 0.05);
        self.last_tick = Some(now);
        self.advance_dt(dt)
    }

    /// Deterministic delta-time advance (also used in unit tests). Returns `true` if still animating.
    pub fn advance_dt(&mut self, dt_secs: f32) -> bool {
        if !self.is_animating() {
            self.value = self.target;
            self.progress = 1.0;
            self.last_tick = None;
            return false;
        }
        let dur = self.duration.as_secs_f32();
        if dur <= 0.0001 {
            self.snap(self.target);
            return false;
        }
        let dt = if dt_secs.is_finite() {
            dt_secs.max(0.0)
        } else {
            0.0
        };
        self.progress = (self.progress + dt / dur).min(1.0);
        if self.progress >= 1.0 {
            self.snap(self.target);
            return false;
        }
        let eased = cubic_ease_out(self.progress);
        self.value = self.from + (self.target - self.from) * eased;
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedrawNeed {
    None,
    NextFrame,
    At(Instant),
}

const SCROLLBAR_FADE_IN: Duration = Duration::from_millis(110);
const SCROLLBAR_FADE_OUT: Duration = Duration::from_millis(220);
const SCROLLBAR_HOLD: Duration = Duration::from_millis(650);

/// Widget-local overlay scrollbar visibility & fade controller.
#[derive(Clone, Copy, Debug)]
pub struct ScrollbarFadeState {
    pub hovered_pane: bool,
    pub hovered_rail: bool,
    pub dragging: bool,
    pub hold_until: Option<Instant>,
    pub opacity: MotionValue,
}

impl Default for ScrollbarFadeState {
    fn default() -> Self {
        Self::new()
    }
}

impl ScrollbarFadeState {
    pub fn new() -> Self {
        Self {
            hovered_pane: false,
            hovered_rail: false,
            dragging: false,
            hold_until: None,
            opacity: MotionValue::new(0.0, SCROLLBAR_FADE_OUT),
        }
    }

    #[inline]
    pub fn opacity(&self) -> f32 {
        clamp_alpha(self.opacity.value())
    }

    fn desired_target(&self, now: Instant) -> f32 {
        let hold_active = self.hold_until.is_some_and(|dl| now < dl);
        if self.dragging || hold_active {
            1.0
        } else if self.hovered_rail {
            0.85
        } else if self.hovered_pane {
            0.38
        } else {
            0.0
        }
    }

    fn sync_target(&mut self, now: Instant) -> RedrawNeed {
        let target = self.desired_target(now);
        let dur = if target >= self.opacity.value() {
            SCROLLBAR_FADE_IN
        } else {
            SCROLLBAR_FADE_OUT
        };
        self.opacity.set_duration(dur);
        let started = self.opacity.set_target(target);
        if started || self.opacity.is_animating() {
            RedrawNeed::NextFrame
        } else if let Some(dl) = self.hold_until {
            if now < dl {
                RedrawNeed::At(dl)
            } else {
                RedrawNeed::None
            }
        } else {
            RedrawNeed::None
        }
    }

    pub fn on_scroll(&mut self, now: Instant) -> RedrawNeed {
        self.hold_until = Some(now + SCROLLBAR_HOLD);
        self.sync_target(now)
    }

    pub fn on_hover_change(&mut self, pane: bool, rail: bool, now: Instant) -> RedrawNeed {
        if self.hovered_pane == pane && self.hovered_rail == rail {
            return RedrawNeed::None;
        }
        self.hovered_pane = pane;
        self.hovered_rail = rail;
        self.sync_target(now)
    }

    pub fn on_drag_change(&mut self, dragging: bool, now: Instant) -> RedrawNeed {
        if self.dragging == dragging {
            return RedrawNeed::None;
        }
        self.dragging = dragging;
        self.sync_target(now)
    }

    pub fn on_redraw(&mut self, now: Instant) -> RedrawNeed {
        if let Some(dl) = self.hold_until {
            if now >= dl {
                self.hold_until = None;
            }
        }
        let target = self.desired_target(now);
        if (self.opacity.target() - target).abs() > 0.0001 {
            let dur = if target >= self.opacity.value() {
                SCROLLBAR_FADE_IN
            } else {
                SCROLLBAR_FADE_OUT
            };
            self.opacity.set_duration(dur);
            self.opacity.set_target(target);
        }

        let still_animating = self.opacity.advance(now);
        if still_animating {
            RedrawNeed::NextFrame
        } else if let Some(dl) = self.hold_until {
            if now < dl {
                RedrawNeed::At(dl)
            } else {
                RedrawNeed::None
            }
        } else {
            RedrawNeed::None
        }
    }
}

/// Applies a crisp `100ms` cubic ease-out micro-entrance (`-5px` vertical settle + opacity fade)
/// to `stack!` popups and popovers using widget-local state at strict `0 Hz` idle once settled.
pub struct PopupEntrance<'a, Message> {
    key: u64,
    offset_y: f32,
    content: Element<'a, Message>,
}

impl<'a, Message: 'a> PopupEntrance<'a, Message> {
    pub fn new(key: u64, content: impl Into<Element<'a, Message>>) -> Self {
        Self {
            key,
            offset_y: -5.0,
            content: content.into(),
        }
    }

    pub fn offset_y(mut self, offset_y: f32) -> Self {
        self.offset_y = offset_y;
        self
    }
}

#[derive(Clone, Copy, Debug)]
struct PopupEntranceState {
    key: u64,
    motion: MotionValue,
}

const POPUP_ENTRANCE_DURATION: Duration = Duration::from_millis(100);

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer> for PopupEntrance<'a, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<PopupEntranceState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(PopupEntranceState {
            key: self.key,
            motion: MotionValue::starting_from(0.0, 1.0, POPUP_ENTRANCE_DURATION),
        })
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        let st = tree.state.downcast_mut::<PopupEntranceState>();
        if st.key != self.key {
            st.key = self.key;
            st.motion = MotionValue::starting_from(0.0, 1.0, POPUP_ENTRANCE_DURATION);
        }
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );

        let st = tree.state.downcast_mut::<PopupEntranceState>();
        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            if st.motion.advance(*now) {
                shell.request_redraw();
            }
        } else if st.motion.needs_initial_redraw() {
            shell.request_redraw();
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        renderer_style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        let st = *tree.state.downcast_ref::<PopupEntranceState>();
        let t = clamp_alpha(st.motion.value());
        if t < 0.999 {
            let dy = self.offset_y * (1.0 - t);
            let child_style = renderer::Style {
                text_color: scale_color_alpha(renderer_style.text_color, t),
            };
            renderer.with_translation(Vector::new(0.0, dy), |renderer| {
                with_popup_opacity(t, || {
                    self.content.as_widget().draw(
                        &tree.children[0],
                        renderer,
                        theme,
                        &child_style,
                        layout,
                        cursor,
                        viewport,
                    );
                });
            });
        } else {
            self.content.as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                renderer_style,
                layout,
                cursor,
                viewport,
            );
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, Message: 'a> From<PopupEntrance<'a, Message>> for Element<'a, Message> {
    fn from(p: PopupEntrance<'a, Message>) -> Self {
        Element::new(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_value_eases_and_settles_to_zero_idle() {
        let mut mv = MotionValue::starting_from(0.0, 1.0, Duration::from_millis(100));
        assert!(mv.is_animating());
        assert!(mv.needs_initial_redraw());

        let t0 = Instant::now();
        assert!(mv.advance(t0));
        assert_eq!(mv.value(), 0.0);

        let t1 = t0 + Duration::from_millis(50);
        assert!(mv.advance(t1));
        assert!(mv.value() > 0.5 && mv.value() < 1.0);

        // Step past total duration (advance caps dt at 50ms per frame)
        let t2 = t1 + Duration::from_millis(40);
        assert!(mv.advance(t2));
        let t3 = t2 + Duration::from_millis(20);
        assert!(!mv.advance(t3));
        assert!(!mv.is_animating());
        assert_eq!(mv.value(), 1.0);
        assert!(!mv.advance(t3 + Duration::from_millis(16)));
    }

    #[test]
    fn clamped_alpha_and_shadow_scaling_bounds() {
        assert_eq!(clamp_alpha(f32::NAN), 0.0);
        assert_eq!(clamp_alpha(f32::INFINITY), 0.0);
        assert_eq!(clamp_alpha(-0.5), 0.0);
        assert_eq!(clamp_alpha(1.8), 1.0);

        let base = CssShadow {
            inset: false,
            offset_x: 0.0,
            offset_y: 6.0,
            blur: 18.0,
            spread: 2.0,
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.50),
        };
        let scaled = scale_shadow(base, 0.5, 0.5);
        assert!((scaled.offset_y - 3.0).abs() < 1e-5);
        assert!((scaled.blur - 9.0).abs() < 1e-5);
        assert!((scaled.spread - 1.0).abs() < 1e-5);
        assert!((scaled.color.a - 0.25).abs() < 1e-5);

        let clamped_neg = scale_shadow(base, -1.0, -2.0);
        assert_eq!(clamped_neg.offset_y, 0.0);
        assert_eq!(clamped_neg.blur, 0.0);
        assert_eq!(clamped_neg.color.a, 0.0);
    }

    #[test]
    fn scrollbar_fade_settles_to_zero_idle_after_scroll_and_hover_leave() {
        let mut fade = ScrollbarFadeState::new();
        let t0 = Instant::now();
        assert_eq!(fade.opacity(), 0.0);

        assert_eq!(fade.on_scroll(t0), RedrawNeed::NextFrame);
        assert_eq!(fade.on_redraw(t0), RedrawNeed::NextFrame);

        // Advance through 110ms fade-in
        let mut t = t0;
        for _ in 0..4 {
            t += Duration::from_millis(40);
            let _ = fade.on_redraw(t);
        }
        assert!((fade.opacity() - 1.0).abs() < 0.001);
        // During hold window, returns At(deadline) instead of spinning at 60Hz
        assert!(matches!(fade.on_redraw(t), RedrawNeed::At(_)));

        // Once hold deadline passes, fades back out to 0.0
        let t_expire = t0 + SCROLLBAR_HOLD + Duration::from_millis(1);
        assert_eq!(fade.on_redraw(t_expire), RedrawNeed::NextFrame);

        let mut tf = t_expire;
        for _ in 0..8 {
            tf += Duration::from_millis(40);
            let _ = fade.on_redraw(tf);
        }
        assert_eq!(fade.opacity(), 0.0);
        assert_eq!(fade.on_redraw(tf + Duration::from_millis(20)), RedrawNeed::None);
    }
}
