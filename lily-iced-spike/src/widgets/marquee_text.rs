#![allow(dead_code)]

//! Single-line ping-pong scrolling text widget (`MarqueeText`) with strict `0 Hz`
//! idle when the label fits and `RedrawNeed::At` dwell scheduling during pauses.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::overlay;
use iced::advanced::renderer::{self, Renderer as _};
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::widget::Operation;
use iced::advanced::{Clipboard, Shell, Widget};
use iced::widget::{text, text::Wrapping};
use iced::window;
use iced::{Color, Element, Event, Font, Length, Rectangle, Size, Vector};

use crate::style::motion::{
    clamp_alpha, current_popup_opacity, scale_color_alpha, RedrawNeed,
};

pub const MARQUEE_SPEED_PX_PER_SEC: f32 = 28.0;
pub const MARQUEE_END_PAUSE: Duration = Duration::from_millis(1500);
pub const MARQUEE_START_PAUSE: Duration = Duration::from_millis(1750);
const MAX_STEP_DT_SECS: f32 = 0.05;

#[inline]
fn hash_text(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// Pure, testable widget-local state for [`MarqueeText`].
#[derive(Clone, Copy, Debug)]
pub struct MarqueeState {
    text_hash: u64,
    max_scroll: f32,
    offset: f32,
    dir: f32,
    pause_remaining: Option<Duration>,
    pause_until: Option<Instant>,
    last_tick: Option<Instant>,
    needs_kick: bool,
}

impl Default for MarqueeState {
    fn default() -> Self {
        Self::new()
    }
}

impl MarqueeState {
    pub fn new() -> Self {
        Self {
            text_hash: 0,
            max_scroll: 0.0,
            offset: 0.0,
            dir: 1.0,
            pause_remaining: None,
            pause_until: None,
            last_tick: None,
            needs_kick: false,
        }
    }

    #[inline]
    pub fn offset(&self) -> f32 {
        self.offset
    }

    #[inline]
    pub fn is_overflowing(&self) -> bool {
        self.max_scroll > 0.0
    }

    #[inline]
    pub fn needs_kick(&self) -> bool {
        self.needs_kick
    }

    pub fn reconcile(&mut self, content: &str, max_scroll: f32) {
        let next_hash = hash_text(content);
        let clean_max = if max_scroll.is_finite() && max_scroll > 2.0 {
            max_scroll
        } else {
            0.0
        };

        if clean_max == 0.0 {
            self.text_hash = next_hash;
            self.max_scroll = 0.0;
            self.offset = 0.0;
            self.dir = 1.0;
            self.pause_remaining = None;
            self.pause_until = None;
            self.last_tick = None;
            self.needs_kick = false;
            return;
        }

        if self.text_hash != next_hash || self.max_scroll == 0.0 {
            self.text_hash = next_hash;
            self.max_scroll = clean_max;
            self.offset = 0.0;
            self.dir = 1.0;
            self.pause_remaining = Some(MARQUEE_END_PAUSE);
            self.pause_until = None;
            self.last_tick = None;
            self.needs_kick = true;
        } else {
            self.max_scroll = clean_max;
            self.offset = self.offset.clamp(0.0, clean_max);
        }
    }

    pub fn tick(&mut self, now: Instant) -> RedrawNeed {
        if self.max_scroll <= 0.0 {
            self.needs_kick = false;
            return RedrawNeed::None;
        }

        self.needs_kick = false;

        if let Some(dur) = self.pause_remaining.take() {
            let until = now + dur;
            self.pause_until = Some(until);
            self.last_tick = None;
            return RedrawNeed::At(until);
        }

        if let Some(until) = self.pause_until {
            if now < until {
                return RedrawNeed::At(until);
            }
            self.pause_until = None;
            self.last_tick = Some(now);
            return RedrawNeed::NextFrame;
        }

        let dt = self
            .last_tick
            .map(|prev| now.saturating_duration_since(prev).as_secs_f32().min(MAX_STEP_DT_SECS))
            .unwrap_or(0.0);
        self.last_tick = Some(now);

        let next = self.offset + self.dir * MARQUEE_SPEED_PX_PER_SEC * dt;
        if self.dir > 0.0 && next >= self.max_scroll {
            self.offset = self.max_scroll;
            self.dir = -1.0;
            let until = now + MARQUEE_END_PAUSE;
            self.pause_until = Some(until);
            self.last_tick = None;
            RedrawNeed::At(until)
        } else if self.dir < 0.0 && next <= 0.0 {
            self.offset = 0.0;
            self.dir = 1.0;
            let until = now + MARQUEE_START_PAUSE;
            self.pause_until = Some(until);
            self.last_tick = None;
            RedrawNeed::At(until)
        } else {
            self.offset = next.clamp(0.0, self.max_scroll);
            RedrawNeed::NextFrame
        }
    }
}

/// Single-line text widget that stays `0 Hz` idle when it fits and gently ping-pongs
/// horizontally when clipped inside its container.
pub struct MarqueeText<'a, Message> {
    content_text: String,
    width: Length,
    size: Option<f32>,
    font: Option<Font>,
    color: Option<Color>,
    child: Element<'a, Message>,
}

fn build_inner_text<'a, Message: 'a>(
    content: &str,
    size: Option<f32>,
    font: Option<Font>,
) -> Element<'a, Message> {
    let mut t = text(content.to_string()).wrapping(Wrapping::None);
    if let Some(sz) = size {
        t = t.size(sz);
    }
    if let Some(f) = font {
        t = t.font(f);
    }
    t.into()
}

pub fn marquee_text<'a, Message: 'a>(label: impl Into<String>) -> MarqueeText<'a, Message> {
    let content_text = label.into();
    let child = build_inner_text(&content_text, None, None);
    MarqueeText {
        content_text,
        width: Length::Fill,
        size: None,
        font: None,
        color: None,
        child,
    }
}

impl<'a, Message: 'a> MarqueeText<'a, Message> {
    pub fn size(mut self, size: f32) -> Self {
        self.size = Some(size);
        self.child = build_inner_text(&self.content_text, self.size, self.font);
        self
    }

    pub fn font(mut self, font: Font) -> Self {
        self.font = Some(font);
        self.child = build_inner_text(&self.content_text, self.size, self.font);
        self
    }

    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = width.into();
        self
    }
}

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer> for MarqueeText<'a, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<MarqueeState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(MarqueeState::new())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.child)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.child));
    }

    fn size(&self) -> Size<Length> {
        Size::new(self.width, Length::Shrink)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let measure_limits =
            layout::Limits::new(Size::ZERO, Size::new(f32::INFINITY, limits.max().height));
        let child_node =
            self.child
                .as_widget_mut()
                .layout(&mut tree.children[0], renderer, &measure_limits);
        let content_size = child_node.size();
        let own_size = limits.resolve(self.width, Length::Shrink, content_size);

        let st = tree.state.downcast_mut::<MarqueeState>();
        let overflow = (content_size.width - own_size.width).max(0.0);
        st.reconcile(&self.content_text, overflow);

        layout::Node::with_children(own_size, vec![child_node])
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        if let Some(child_layout) = layout.children().next() {
            self.child.as_widget_mut().operate(
                &mut tree.children[0],
                child_layout,
                renderer,
                operation,
            );
        }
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
        if let Some(child_layout) = layout.children().next() {
            self.child.as_widget_mut().update(
                &mut tree.children[0],
                event,
                child_layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }

        let st = tree.state.downcast_mut::<MarqueeState>();
        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            match st.tick(*now) {
                RedrawNeed::None => {}
                RedrawNeed::NextFrame => shell.request_redraw(),
                RedrawNeed::At(deadline) => shell.request_redraw_at(deadline),
            }
        } else if st.needs_kick() {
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
        layout
            .children()
            .next()
            .map(|child_layout| {
                self.child.as_widget().mouse_interaction(
                    &tree.children[0],
                    child_layout,
                    cursor,
                    viewport,
                    renderer,
                )
            })
            .unwrap_or_default()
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
        let Some(child_layout) = layout.children().next() else {
            return;
        };
        let bounds = layout.bounds();
        if bounds.intersection(viewport).is_none() {
            return;
        }
        let popup_op = clamp_alpha(current_popup_opacity());
        if popup_op <= 0.001 {
            return;
        }

        let base_color = self.color.unwrap_or(renderer_style.text_color);
        let child_style = renderer::Style {
            text_color: scale_color_alpha(base_color, popup_op),
        };
        let st = tree.state.downcast_ref::<MarqueeState>();
        let offset = st.offset();

        renderer.with_layer(bounds, |clipped| {
            let shifted_vp = Rectangle {
                x: bounds.x + offset,
                y: bounds.y,
                width: bounds.width,
                height: bounds.height,
            };
            clipped.with_translation(Vector::new(-offset, 0.0), |translated| {
                self.child.as_widget().draw(
                    &tree.children[0],
                    translated,
                    theme,
                    &child_style,
                    child_layout,
                    cursor,
                    &shifted_vp,
                );
            });
        });
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        let child_layout = layout.children().next()?;
        self.child.as_widget_mut().overlay(
            &mut tree.children[0],
            child_layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, Message: 'a> From<MarqueeText<'a, Message>> for Element<'a, Message> {
    fn from(m: MarqueeText<'a, Message>) -> Self {
        Element::new(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_stays_zero_hz_idle() {
        let mut st = MarqueeState::new();
        st.reconcile("Short Title", 0.0);
        assert!(!st.is_overflowing());
        assert!(!st.needs_kick());
        assert_eq!(st.offset(), 0.0);
        assert_eq!(st.tick(Instant::now()), RedrawNeed::None);

        // Tiny overflow <= 2px also stays idle.
        st.reconcile("Short Title", 1.5);
        assert!(!st.is_overflowing());
        assert_eq!(st.tick(Instant::now()), RedrawNeed::None);
    }

    #[test]
    fn overflowing_text_dwells_ping_pongs_and_resets_on_track_change() {
        let mut st = MarqueeState::new();
        let t0 = Instant::now();

        st.reconcile("Very Long Track Title That Overflows", 28.0);
        assert!(st.is_overflowing());
        assert!(st.needs_kick());

        // Initial dwell schedules a single wake-up after MARQUEE_END_PAUSE.
        assert_eq!(st.tick(t0), RedrawNeed::At(t0 + MARQUEE_END_PAUSE));
        assert!(!st.needs_kick());
        assert_eq!(st.offset(), 0.0);

        // Early wake-up still sleeps until deadline.
        let early = t0 + Duration::from_millis(500);
        assert_eq!(st.tick(early), RedrawNeed::At(t0 + MARQUEE_END_PAUSE));

        // After dwell expires, begins scrolling forward.
        let mut now = t0 + MARQUEE_END_PAUSE;
        assert_eq!(st.tick(now), RedrawNeed::NextFrame);

        // 20 * 50ms = 1.0s at 28 px/s reaches max_scroll (28px) and pauses.
        let mut reached_end = false;
        for _ in 0..25 {
            now += Duration::from_millis(50);
            match st.tick(now) {
                RedrawNeed::NextFrame => {
                    assert!(st.offset() > 0.0 && st.offset() < 28.0);
                }
                RedrawNeed::At(until) => {
                    assert_eq!(st.offset(), 28.0);
                    assert_eq!(until, now + MARQUEE_END_PAUSE);
                    reached_end = true;
                    break;
                }
                RedrawNeed::None => panic!("unexpected RedrawNeed::None while scrolling"),
            }
        }
        assert!(reached_end);

        // Advance past end pause and scroll back to 0.
        now += MARQUEE_END_PAUSE;
        assert_eq!(st.tick(now), RedrawNeed::NextFrame);
        let mut reached_start = false;
        for _ in 0..25 {
            now += Duration::from_millis(50);
            match st.tick(now) {
                RedrawNeed::NextFrame => {
                    assert!(st.offset() > 0.0 && st.offset() < 28.0);
                }
                RedrawNeed::At(until) => {
                    assert_eq!(st.offset(), 0.0);
                    assert_eq!(until, now + MARQUEE_START_PAUSE);
                    reached_start = true;
                    break;
                }
                RedrawNeed::None => panic!("unexpected RedrawNeed::None while reversing"),
            }
        }
        assert!(reached_start);

        // Track change resets offset back to 0 immediately.
        st.reconcile("Another Long Track Title", 50.0);
        assert_eq!(st.offset(), 0.0);
        assert!(st.needs_kick());
    }
}
