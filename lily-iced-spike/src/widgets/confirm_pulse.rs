#![allow(dead_code)]

//! Lightweight one-shot tactile confirmation pulse wrapper (`ConfirmPulse`) using
//! widget-local `MotionValue` state: flashes a crisp accent border + subtle fill
//! from `1.0 -> 0.0` over ~260ms cubic ease-out when `pulse_gen` increments to a
//! non-zero generation, and settles cleanly back to `0 Hz` idle.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::overlay;
use iced::advanced::renderer;
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::widget::Operation;
use iced::advanced::{Clipboard, Shell, Widget};
use iced::border::Radius;
use iced::touch;
use iced::window;
use iced::{Background, Border, Color, Element, Event, Length, Rectangle, Shadow, Size, Vector};

use crate::style::motion::{clamp_alpha, current_popup_opacity, scale_color_alpha, MotionValue};

pub const CONFIRM_PULSE_DURATION: Duration = Duration::from_millis(260);

#[inline]
fn hash_key<K: Hash>(key: K) -> u64 {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

/// Pure widget-local state for [`ConfirmPulse`], testable without a window or GPU surface.
#[derive(Clone, Copy, Debug)]
pub struct ConfirmPulseState {
    key: Option<u64>,
    last_gen: u64,
    pressed_inside: bool,
    intensity: MotionValue,
}

impl ConfirmPulseState {
    pub fn new(key: Option<u64>, pulse_gen: u64, duration: Duration) -> Self {
        Self {
            key,
            last_gen: pulse_gen,
            pressed_inside: false,
            intensity: MotionValue::new(0.0, duration),
        }
    }

    /// Manually starts a one-shot pulse (used by click-triggered soft animations).
    pub fn trigger(&mut self, duration: Duration) -> bool {
        self.intensity = MotionValue::starting_from(1.0, 0.0, duration);
        self.intensity.is_animating()
    }

    #[inline]
    pub fn intensity(&self) -> f32 {
        clamp_alpha(self.intensity.value())
    }

    #[inline]
    pub fn is_animating(&self) -> bool {
        self.intensity.is_animating()
    }

    #[inline]
    pub fn needs_initial_redraw(&self) -> bool {
        self.intensity.needs_initial_redraw()
    }

    /// Reconciles widget-local pulse state against `key` and `pulse_gen`.
    /// Returns `true` if a new one-shot confirmation pulse started.
    pub fn reconcile(&mut self, key: Option<u64>, pulse_gen: u64, duration: Duration) -> bool {
        self.intensity.set_duration(duration);

        if self.key != key {
            self.key = key;
            self.last_gen = pulse_gen;
            self.intensity.snap(0.0);
            return false;
        }

        if pulse_gen != self.last_gen {
            self.last_gen = pulse_gen;
            if pulse_gen != 0 {
                self.intensity = MotionValue::starting_from(1.0, 0.0, duration);
                return self.intensity.is_animating();
            }
        }

        false
    }

    pub fn advance(&mut self, now: Instant) -> bool {
        self.intensity.advance(now)
    }

    pub fn advance_dt(&mut self, dt_secs: f32) -> bool {
        self.intensity.advance_dt(dt_secs)
    }
}

/// Wraps a control with a one-shot accent border + translucent fill flash upon confirmation.
pub struct ConfirmPulse<'a, Message> {
    content: Element<'a, Message>,
    key: Option<u64>,
    pulse_gen: u64,
    accent: Color,
    radius: Radius,
    duration: Duration,
    soft: bool,
    trigger_on_click: bool,
    nudge: Vector,
}

pub fn confirm_pulse<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    pulse_gen: u64,
    accent: Color,
) -> ConfirmPulse<'a, Message> {
    ConfirmPulse {
        content: content.into(),
        key: None,
        pulse_gen,
        accent,
        radius: Radius::from(0.0),
        duration: CONFIRM_PULSE_DURATION,
        soft: false,
        trigger_on_click: false,
        nudge: Vector::ZERO,
    }
}

impl<'a, Message: 'a> ConfirmPulse<'a, Message> {
    pub fn key<K: Hash>(mut self, key: K) -> Self {
        self.key = Some(hash_key(key));
        self
    }

    pub fn key_u64(mut self, key: u64) -> Self {
        self.key = Some(key);
        self
    }

    pub fn radius(mut self, radius: impl Into<Radius>) -> Self {
        self.radius = radius.into();
        self
    }

    pub fn duration(mut self, duration: Duration) -> Self {
        self.duration = duration;
        self
    }

    pub fn soft(mut self, soft: bool) -> Self {
        self.soft = soft;
        self
    }

    pub fn trigger_on_click(mut self, enabled: bool) -> Self {
        self.trigger_on_click = enabled;
        self
    }

    pub fn nudge(mut self, dx: f32, dy: f32) -> Self {
        self.nudge = Vector::new(dx, dy);
        self
    }
}

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer> for ConfirmPulse<'a, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<ConfirmPulseState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(ConfirmPulseState::new(
            self.key,
            self.pulse_gen,
            self.duration,
        ))
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        let st = tree.state.downcast_mut::<ConfirmPulseState>();
        st.reconcile(self.key, self.pulse_gen, self.duration);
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

        let st = tree.state.downcast_mut::<ConfirmPulseState>();
        if self.trigger_on_click {
            let over = cursor.is_over(layout.bounds());
            match event {
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
                | Event::Touch(touch::Event::FingerPressed { .. }) => {
                    st.pressed_inside = over;
                }
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
                | Event::Touch(touch::Event::FingerLifted { .. }) => {
                    if st.pressed_inside && over && st.trigger(self.duration) {
                        shell.request_redraw();
                    }
                    st.pressed_inside = false;
                }
                _ => {}
            }
        }
        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            if st.advance(*now) {
                shell.request_redraw();
            }
        } else if st.needs_initial_redraw() {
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

        let st = *tree.state.downcast_ref::<ConfirmPulseState>();
        let eff = clamp_alpha(st.intensity() * current_popup_opacity());
        let bounds = layout.bounds();
        let (border_w, border_a, fill_a) = if self.soft {
            (1.0, 0.55, 0.14)
        } else {
            (1.5, 0.88, 0.22)
        };
        let has_nudge = eff > 0.001 && (self.nudge.x != 0.0 || self.nudge.y != 0.0);

        let draw_body = |renderer: &mut iced::Renderer| {
            self.content.as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                renderer_style,
                layout,
                cursor,
                viewport,
            );
            if eff > 0.001 && bounds.intersection(viewport).is_some() {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds,
                        border: Border {
                            color: scale_color_alpha(self.accent, border_a * eff),
                            width: border_w,
                            radius: self.radius,
                        },
                        shadow: Shadow::default(),
                        snap: true,
                    },
                    Background::Color(scale_color_alpha(self.accent, fill_a * eff)),
                );
            }
        };

        if has_nudge {
            renderer.with_translation(
                Vector::new(self.nudge.x * eff, self.nudge.y * eff),
                draw_body,
            );
        } else {
            draw_body(renderer);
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

impl<'a, Message: 'a> From<ConfirmPulse<'a, Message>> for Element<'a, Message> {
    fn from(pulse: ConfirmPulse<'a, Message>) -> Self {
        Element::new(pulse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirm_pulse_one_shot_decays_cleanly_to_zero_idle() {
        // Initial mount starts settled at 0.0 even when pulse_gen is non-zero.
        let mut st = ConfirmPulseState::new(Some(7), 3, CONFIRM_PULSE_DURATION);
        assert_eq!(st.intensity(), 0.0);
        assert!(!st.is_animating());
        assert!(!st.needs_initial_redraw());
        assert!(!st.advance(Instant::now()));

        // Bumping pulse_gen starts a one-shot 1.0 -> 0.0 decay over 260ms.
        assert!(st.reconcile(Some(7), 4, CONFIRM_PULSE_DURATION));
        assert!(st.is_animating());
        assert!(st.needs_initial_redraw());
        assert_eq!(st.intensity(), 1.0);

        let t0 = Instant::now();
        assert!(st.advance(t0));
        assert_eq!(st.intensity(), 1.0);

        let mut t = t0;
        let mut prev = st.intensity();
        for _ in 0..3 {
            t += Duration::from_millis(45);
            assert!(st.advance(t));
            let cur = st.intensity();
            assert!(cur > 0.0 && cur < prev);
            prev = cur;
        }

        // Advance past 260ms total (45*3 = 135ms so far; 3 more 45ms steps reach 270ms).
        for _ in 0..2 {
            t += Duration::from_millis(45);
            assert!(st.advance(t));
        }
        t += Duration::from_millis(45);
        assert!(!st.advance(t));
        assert!(!st.is_animating());
        assert_eq!(st.intensity(), 0.0);
        assert!(!st.advance(t + Duration::from_millis(16)));

        // Resetting pulse_gen to 0 (e.g. badge timeout) must not re-trigger.
        assert!(!st.reconcile(Some(7), 0, CONFIRM_PULSE_DURATION));
        assert!(!st.is_animating());
        assert_eq!(st.intensity(), 0.0);

        // Bumping pulse_gen again fires a fresh one-shot pulse.
        assert!(st.reconcile(Some(7), 5, CONFIRM_PULSE_DURATION));
        assert!(st.is_animating());
        assert_eq!(st.intensity(), 1.0);
    }

    #[test]
    fn confirm_pulse_slot_recycle_snaps_to_idle() {
        let mut st = ConfirmPulseState::new(Some(1), 0, CONFIRM_PULSE_DURATION);
        assert!(st.reconcile(Some(1), 1, CONFIRM_PULSE_DURATION));
        assert!(st.is_animating());

        // Slot recycled to a different key snaps to idle without flashing.
        assert!(!st.reconcile(Some(2), 9, CONFIRM_PULSE_DURATION));
        assert_eq!(st.intensity(), 0.0);
        assert!(!st.is_animating());
        assert!(!st.needs_initial_redraw());
    }

    #[test]
    fn confirm_pulse_trigger_on_click_decays_to_zero_idle() {
        let mut st = ConfirmPulseState::new(Some(9), 0, Duration::from_millis(200));
        assert!(st.trigger(Duration::from_millis(200)));
        assert_eq!(st.intensity(), 1.0);
        assert!(st.is_animating());

        assert!(st.advance_dt(0.050));
        let mid = st.intensity();
        assert!(mid > 0.0 && mid < 1.0);

        assert!(!st.advance_dt(0.200));
        assert_eq!(st.intensity(), 0.0);
        assert!(!st.is_animating());
    }
}
