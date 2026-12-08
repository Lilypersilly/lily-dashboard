#![allow(dead_code)]

//! Ultra-snappy, zero-idle interpolated mouse-wheel scrolling wrapper around Iced's
//! `Scrollable`, preserving fading overlay scrollbars and strict `0 Hz` idle guarantees.

use std::any::Any;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Instant;

use iced::advanced::layout as iced_layout;
use iced::advanced::mouse;
use iced::advanced::overlay;
use iced::advanced::renderer;
use iced::advanced::widget::operation::{self, Operation};
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::{Clipboard, Shell, Widget};
use iced::keyboard;
use iced::touch;
use iced::widget::{scrollable, Id as WidgetId};
use iced::window;
use iced::{Element, Event, Length, Pixels, Point, Rectangle, Size, Vector};

use super::motion::{clamp_alpha, current_popup_opacity, RedrawNeed, ScrollbarFadeState};
use super::widgets::thin_scrollbar;
use super::StyleTokens;

// ============================================================================
// Smooth Scroll Feel Tuning Constants
// ============================================================================

/// Exponential decay stiffness `k` (1/s) for notched mouse-wheel interpolation.
/// Higher values feel tighter and settle faster with zero overshoot:
/// - `26.0`: ~90ms visual settle (90% of distance covered)
/// - `32.0`: ~72ms visual settle (ultra-snappy, crisp desktop feel)
pub const SMOOTH_SCROLL_STIFFNESS: f32 = 32.0;

/// Vertical pixels scrolled per notched mouse-wheel line (`ScrollDelta::Lines`).
/// Matches Iced's native `60.0` px/line step so wheel travel distance feels familiar.
pub const SMOOTH_SCROLL_PIXELS_PER_LINE: f32 = 60.0;

/// Distance threshold (in logical pixels) below which `current_y` snaps directly
/// to `target_y` and stops requesting redraws (`0 Hz` idle).
pub const SMOOTH_SCROLL_SNAP_EPSILON: f32 = 0.5;

/// Maximum per-frame delta-time (in seconds) used to advance exponential decay,
/// preventing large visual jumps after a compositor stall.
pub const SMOOTH_SCROLL_MAX_DT_SECS: f32 = 0.05;

/// Tolerance (in logical pixels) when comparing `inner` translation against our
/// last applied sub-pixel offset. Absorbs Iced's `.round()` on `translation.y`
/// without triggering a false external-jump sync.
const EXTERNAL_SYNC_TOLERANCE: f32 = 1.0;

/// Returns `+1.0` for top-anchored scrollables and `-1.0` for bottom-anchored ones,
/// mapping visual downward deltas into `iced_widget::scrollable`'s native offset space.
#[inline]
pub fn anchor_sign(anchor: scrollable::Anchor) -> f32 {
    match anchor {
        scrollable::Anchor::Start => 1.0,
        scrollable::Anchor::End => -1.0,
    }
}

/// Maps Iced's visual `translation.y` (`0` = top, `max_y` = bottom) into native `offset_y`.
#[inline]
pub fn translation_to_native_offset_y(
    translation_y: f32,
    max_y: f32,
    anchor: scrollable::Anchor,
) -> f32 {
    let max_y = if max_y.is_finite() { max_y.max(0.0) } else { 0.0 };
    let ty = if translation_y.is_finite() {
        translation_y.clamp(0.0, max_y)
    } else {
        0.0
    };
    match anchor {
        scrollable::Anchor::Start => ty,
        scrollable::Anchor::End => (max_y - ty).clamp(0.0, max_y),
    }
}

#[inline]
fn clean_non_neg(v: f32) -> f32 {
    if v.is_finite() {
        v.max(0.0)
    } else {
        0.0
    }
}

/// Pure widget-local interpolation state for notched mouse-wheel scrolling.
///
/// Tracks `current_y` and `target_y` in Iced's native vertical offset space
/// (`0.0..=max_offset`), advancing via frame-rate-independent exponential decay
/// and snapping cleanly to `0 Hz` idle once `(target_y - current_y).abs() < 0.5`.
#[derive(Clone, Copy, Debug)]
pub struct SmoothScrollState {
    current_y: f32,
    target_y: f32,
    last_applied_y: f32,
    animating: bool,
    last_tick: Option<Instant>,
}

impl Default for SmoothScrollState {
    fn default() -> Self {
        Self::new()
    }
}

impl SmoothScrollState {
    pub const fn new() -> Self {
        Self {
            current_y: 0.0,
            target_y: 0.0,
            last_applied_y: 0.0,
            animating: false,
            last_tick: None,
        }
    }

    #[inline]
    pub fn current_y(&self) -> f32 {
        self.current_y
    }

    #[inline]
    pub fn target_y(&self) -> f32 {
        self.target_y
    }

    #[inline]
    pub fn is_animating(&self) -> bool {
        self.animating
    }

    /// Returns `true` if `observed_offset_y` differs from our last applied offset
    /// by more than `EXTERNAL_SYNC_TOLERANCE` (e.g. scrollbar drag, `scroll_to`,
    /// or PageUp/PageDown jump).
    #[inline]
    pub fn is_external_change(&self, observed_offset_y: f32, max_offset: f32) -> bool {
        let max_y = clean_non_neg(max_offset);
        let obs = clean_non_neg(observed_offset_y).min(max_y);
        let applied = clean_non_neg(self.last_applied_y).min(max_y);
        (obs - applied).abs() > EXTERNAL_SYNC_TOLERANCE
    }

    /// Cancels any active interpolation and snaps all tracked offsets to `observed_offset_y`.
    pub fn sync_external(&mut self, observed_offset_y: f32, max_offset: f32) {
        let max_y = clean_non_neg(max_offset);
        let obs = clean_non_neg(observed_offset_y).min(max_y);
        self.current_y = obs;
        self.target_y = obs;
        self.last_applied_y = obs;
        self.animating = false;
        self.last_tick = None;
    }

    /// Checks whether `observed_offset_y` diverged externally; if so, cancels
    /// interpolation, syncs `target_y = current_y = observed_offset_y`, and returns `true`.
    pub fn detect_and_sync_external(&mut self, observed_offset_y: f32, max_offset: f32) -> bool {
        if self.is_external_change(observed_offset_y, max_offset) {
            self.sync_external(observed_offset_y, max_offset);
            true
        } else {
            false
        }
    }

    /// Called after a `ScrollDelta::Pixels` event passes through 1:1 to `inner`.
    /// Immediately syncs `target_y = current_y` with zero added latency.
    #[inline]
    pub fn on_pixel_scroll(&mut self, observed_offset_y: f32, max_offset: f32) {
        self.sync_external(observed_offset_y, max_offset);
    }

    /// Returns `true` if applying `delta_offset` (in native offset space) would move
    /// the scroll target or continue an active wheel animation within `0.0..=max_offset`.
    /// Used by nested-scroll probing so inner scrollables only claim wheels they can scroll.
    pub fn will_consume_wheel(
        &self,
        observed_offset_y: f32,
        delta_offset: f32,
        max_offset: f32,
    ) -> bool {
        let max_y = clean_non_neg(max_offset);
        if max_y <= 0.5 || !delta_offset.is_finite() || delta_offset.abs() <= f32::EPSILON {
            return false;
        }
        let external = self.is_external_change(observed_offset_y, max_y);
        let base_target = if external {
            clean_non_neg(observed_offset_y).min(max_y)
        } else {
            clean_non_neg(self.target_y).min(max_y)
        };
        let next_target = (base_target + delta_offset).clamp(0.0, max_y);
        let target_moved = (next_target - base_target).abs() > 0.01;
        target_moved || (!external && self.animating)
    }

    /// Accumulates a notched mouse-wheel pixel delta onto `target_y` (clamped to
    /// `0.0..=max_offset`). Returns `true` if the event should be captured and redraw requested.
    pub fn apply_wheel_delta(
        &mut self,
        delta_offset: f32,
        max_offset: f32,
        now: Instant,
    ) -> bool {
        let max_y = clean_non_neg(max_offset);
        self.current_y = clean_non_neg(self.current_y).min(max_y);
        self.target_y = clean_non_neg(self.target_y).min(max_y);
        self.last_applied_y = clean_non_neg(self.last_applied_y).min(max_y);

        if max_y <= 0.5 || !delta_offset.is_finite() {
            self.animating = false;
            self.last_tick = None;
            return false;
        }

        let prev_target = self.target_y;
        let next_target = (prev_target + delta_offset).clamp(0.0, max_y);
        let target_moved = (next_target - prev_target).abs() > 0.01;

        if !target_moved && !self.animating {
            return false;
        }

        self.target_y = next_target;
        if (self.target_y - self.current_y).abs() < SMOOTH_SCROLL_SNAP_EPSILON {
            self.current_y = self.target_y;
            self.last_applied_y = self.current_y;
            self.animating = false;
            self.last_tick = None;
            return target_moved;
        }

        if !self.animating {
            self.animating = true;
            self.last_tick = Some(now);
        }
        true
    }

    /// Advances interpolation using the wall-clock timestamp from `RedrawRequested(now)`.
    /// Returns `true` while another frame is required, or `false` once settled (`0 Hz` idle).
    pub fn advance(&mut self, now: Instant, max_offset: f32) -> bool {
        let max_y = clean_non_neg(max_offset);
        if !self.animating {
            self.current_y = clean_non_neg(self.current_y).min(max_y);
            self.target_y = self.current_y;
            self.last_applied_y = self.current_y;
            self.last_tick = None;
            return false;
        }

        let dt = match self.last_tick {
            Some(prev) => now
                .saturating_duration_since(prev)
                .as_secs_f32()
                .clamp(0.0, SMOOTH_SCROLL_MAX_DT_SECS),
            None => 0.0,
        };
        self.last_tick = Some(now);
        self.advance_dt(dt, max_y)
    }

    /// Deterministic delta-time exponential decay step (also used directly in unit tests).
    /// Returns `true` while still animating, or `false` once snapped to `target_y`.
    pub fn advance_dt(&mut self, dt_secs: f32, max_offset: f32) -> bool {
        let max_y = clean_non_neg(max_offset);
        self.current_y = clean_non_neg(self.current_y).min(max_y);
        self.target_y = clean_non_neg(self.target_y).min(max_y);

        if !self.animating {
            self.target_y = self.current_y;
            self.last_applied_y = self.current_y;
            self.last_tick = None;
            return false;
        }

        let dt = if dt_secs.is_finite() {
            dt_secs.clamp(0.0, SMOOTH_SCROLL_MAX_DT_SECS)
        } else {
            0.0
        };

        if dt > 0.0 {
            let alpha = 1.0 - (-SMOOTH_SCROLL_STIFFNESS * dt).exp();
            self.current_y =
                (self.current_y + (self.target_y - self.current_y) * alpha).clamp(0.0, max_y);
        }

        if (self.target_y - self.current_y).abs() < SMOOTH_SCROLL_SNAP_EPSILON {
            self.current_y = self.target_y;
            self.last_applied_y = self.current_y;
            self.animating = false;
            self.last_tick = None;
            return false;
        }

        self.last_applied_y = self.current_y;
        true
    }
}

#[derive(Clone, Copy, Debug)]
struct SmoothScrollWidgetState {
    smooth: SmoothScrollState,
    fade: ScrollbarFadeState,
    modifiers: keyboard::Modifiers,
}

impl Default for SmoothScrollWidgetState {
    fn default() -> Self {
        Self {
            smooth: SmoothScrollState::new(),
            fade: ScrollbarFadeState::new(),
            modifiers: keyboard::Modifiers::default(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct SmoothScrollProbeData {
    has_vertical: bool,
    anchor: scrollable::Anchor,
    smooth: SmoothScrollState,
}

#[derive(Default)]
struct ReadScrollState {
    metrics: Option<(Rectangle, Rectangle, Vector)>,
}

impl Operation for ReadScrollState {
    fn traverse(&mut self, _operate: &mut dyn FnMut(&mut dyn Operation)) {}

    fn scrollable(
        &mut self,
        _id: Option<&WidgetId>,
        bounds: Rectangle,
        content_bounds: Rectangle,
        translation: Vector,
        _state: &mut dyn operation::Scrollable,
    ) {
        if self.metrics.is_none() {
            self.metrics = Some((bounds, content_bounds, translation));
        }
    }
}

struct WriteScrollOffsetY(f32);

impl Operation for WriteScrollOffsetY {
    fn traverse(&mut self, _operate: &mut dyn FnMut(&mut dyn Operation)) {}

    fn scrollable(
        &mut self,
        _id: Option<&WidgetId>,
        _bounds: Rectangle,
        _content_bounds: Rectangle,
        _translation: Vector,
        state: &mut dyn operation::Scrollable,
    ) {
        state.scroll_to(operation::scrollable::AbsoluteOffset {
            x: None,
            y: Some(self.0),
        });
    }
}

struct TrackedScrollable<'a> {
    inner: &'a mut dyn operation::Scrollable,
    touched: &'a mut bool,
}

impl operation::Scrollable for TrackedScrollable<'_> {
    fn snap_to(&mut self, offset: operation::scrollable::RelativeOffset<Option<f32>>) {
        *self.touched = true;
        self.inner.snap_to(offset);
    }

    fn scroll_to(&mut self, offset: operation::scrollable::AbsoluteOffset<Option<f32>>) {
        *self.touched = true;
        self.inner.scroll_to(offset);
    }

    fn scroll_by(
        &mut self,
        offset: operation::scrollable::AbsoluteOffset,
        bounds: Rectangle,
        content_bounds: Rectangle,
    ) {
        *self.touched = true;
        self.inner.scroll_by(offset, bounds, content_bounds);
    }
}

struct InterceptScrollOp<'a> {
    inner_op: &'a mut dyn Operation,
    touched: bool,
}

impl Operation for InterceptScrollOp<'_> {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        // Forward directly to inner_op so descendants are visited without interception.
        self.inner_op.traverse(operate);
    }

    fn container(&mut self, id: Option<&WidgetId>, bounds: Rectangle) {
        self.inner_op.container(id, bounds);
    }

    fn scrollable(
        &mut self,
        id: Option<&WidgetId>,
        bounds: Rectangle,
        content_bounds: Rectangle,
        translation: Vector,
        state: &mut dyn operation::Scrollable,
    ) {
        let mut tracked = TrackedScrollable {
            inner: state,
            touched: &mut self.touched,
        };
        self.inner_op
            .scrollable(id, bounds, content_bounds, translation, &mut tracked);
    }

    fn focusable(
        &mut self,
        id: Option<&WidgetId>,
        bounds: Rectangle,
        state: &mut dyn operation::Focusable,
    ) {
        self.inner_op.focusable(id, bounds, state);
    }

    fn text_input(
        &mut self,
        id: Option<&WidgetId>,
        bounds: Rectangle,
        state: &mut dyn operation::TextInput,
    ) {
        self.inner_op.text_input(id, bounds, state);
    }

    fn text(&mut self, id: Option<&WidgetId>, bounds: Rectangle, text: &str) {
        self.inner_op.text(id, bounds, text);
    }

    fn custom(&mut self, id: Option<&WidgetId>, bounds: Rectangle, state: &mut dyn Any) {
        self.inner_op.custom(id, bounds, state);
    }

    fn finish(&self) -> operation::Outcome<()> {
        self.inner_op.finish()
    }
}

struct ProbeNestedScrollable {
    cursor_pos: Point,
    visual_delta_y: f32,
    self_metrics: Option<(Rectangle, Rectangle, Vector)>,
    scroll_frames: Vec<(Rectangle, Vector)>,
    pending_frame: Option<(Rectangle, Vector)>,
    pending_smooth_probe: Option<SmoothScrollProbeData>,
    child_will_consume: bool,
}

impl ProbeNestedScrollable {
    fn new(cursor_pos: Point, visual_delta_y: f32) -> Self {
        Self {
            cursor_pos,
            visual_delta_y,
            self_metrics: None,
            scroll_frames: Vec::new(),
            pending_frame: None,
            pending_smooth_probe: None,
            child_will_consume: false,
        }
    }

    fn cursor_over_child(&self, child_bounds: Rectangle) -> bool {
        let mut c = self.cursor_pos;
        for (frame_bounds, frame_trans) in &self.scroll_frames {
            if !frame_bounds.contains(c) {
                return false;
            }
            c = c + *frame_trans;
        }
        child_bounds.contains(c)
    }
}

impl Operation for ProbeNestedScrollable {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        if self.child_will_consume {
            self.pending_frame = None;
            return;
        }
        let pushed = if let Some(frame) = self.pending_frame.take() {
            self.scroll_frames.push(frame);
            true
        } else {
            false
        };
        operate(self);
        if pushed {
            self.scroll_frames.pop();
        }
    }

    fn custom(&mut self, _id: Option<&WidgetId>, _bounds: Rectangle, state: &mut dyn Any) {
        if let Some(data) = state.downcast_ref::<SmoothScrollProbeData>() {
            self.pending_smooth_probe = Some(*data);
        }
    }

    fn scrollable(
        &mut self,
        _id: Option<&WidgetId>,
        bounds: Rectangle,
        content_bounds: Rectangle,
        translation: Vector,
        _state: &mut dyn operation::Scrollable,
    ) {
        if self.self_metrics.is_none() {
            self.self_metrics = Some((bounds, content_bounds, translation));
            self.pending_frame = Some((bounds, translation));
            return;
        }

        let probe_data = self.pending_smooth_probe.take();
        if self.child_will_consume || !self.cursor_over_child(bounds) {
            self.pending_frame = Some((bounds, translation));
            return;
        }

        let max_y = (content_bounds.height - bounds.height).max(0.0);
        if max_y > 0.5 {
            if let Some(data) = probe_data {
                if data.has_vertical {
                    let observed_y =
                        translation_to_native_offset_y(translation.y, max_y, data.anchor);
                    let native_delta = self.visual_delta_y * anchor_sign(data.anchor);
                    if data
                        .smooth
                        .will_consume_wheel(observed_y, native_delta, max_y)
                    {
                        self.child_will_consume = true;
                    }
                }
            } else {
                // Plain Iced scrollable without SmoothScrollable wrapper:
                // consume if it has vertical room in the wheel's direction.
                if (self.visual_delta_y > 0.0 && translation.y < max_y - 0.5)
                    || (self.visual_delta_y < 0.0 && translation.y > 0.5)
                {
                    self.child_will_consume = true;
                }
            }
        }

        self.pending_frame = Some((bounds, translation));
    }
}

#[inline]
fn apply_redraw_need<Message>(shell: &mut Shell<'_, Message>, need: RedrawNeed) {
    match need {
        RedrawNeed::None => {}
        RedrawNeed::NextFrame => shell.request_redraw(),
        RedrawNeed::At(deadline) => shell.request_redraw_at(deadline),
    }
}

#[inline]
fn infer_vertical_anchor(direction: &scrollable::Direction) -> scrollable::Anchor {
    match direction.vertical() {
        Some(sb) if *sb == (*sb).anchor(scrollable::Anchor::End) => scrollable::Anchor::End,
        _ => scrollable::Anchor::Start,
    }
}

/// Overlay scrollable wrapper combining fading slim pill scrollbars with
/// ultra-snappy, zero-idle exponential-decay wheel interpolation.
///
/// - `ScrollDelta::Lines`: intercepted and smoothed via `SmoothScrollState`
/// - `ScrollDelta::Pixels`: passed straight through 1:1 with zero latency
/// - Scrollbar drag / touch / `operation::scroll_to`: detected and synced immediately
pub struct SmoothScrollable<'a, Message> {
    inner: scrollable::Scrollable<'a, Message>,
    fade_alpha: Arc<AtomicU32>,
    has_vertical: bool,
    has_horizontal: bool,
    vertical_anchor: scrollable::Anchor,
    id: Option<WidgetId>,
}

impl<'a, Message: 'a> SmoothScrollable<'a, Message> {
    pub fn new(
        content: impl Into<Element<'a, Message>>,
        tokens: &'a StyleTokens,
        scrollbar: scrollable::Scrollbar,
    ) -> Self {
        let fade_alpha = Arc::new(AtomicU32::new(0.0_f32.to_bits()));
        let direction = scrollable::Direction::Vertical(scrollbar);
        let vertical_anchor = infer_vertical_anchor(&direction);
        let inner = scrollable::Scrollable::with_direction(content, direction)
            .style(tokens.fading_scrollable_style(Arc::clone(&fade_alpha)));
        Self {
            inner,
            fade_alpha,
            has_vertical: true,
            has_horizontal: false,
            vertical_anchor,
            id: None,
        }
    }

    pub fn id(mut self, id: impl Into<WidgetId>) -> Self {
        let id = id.into();
        self.id = Some(id.clone());
        self.inner = self.inner.id(id);
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.inner = self.inner.width(width);
        self
    }

    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.inner = self.inner.height(height);
        self
    }

    pub fn direction(mut self, direction: impl Into<scrollable::Direction>) -> Self {
        let direction = direction.into();
        self.has_vertical = direction.vertical().is_some();
        self.has_horizontal = direction.horizontal().is_some();
        self.vertical_anchor = infer_vertical_anchor(&direction);
        self.inner = self.inner.direction(direction);
        self
    }

    pub fn on_scroll(mut self, f: impl Fn(scrollable::Viewport) -> Message + 'a) -> Self {
        self.inner = self.inner.on_scroll(f);
        self
    }

    pub fn anchor_top(mut self) -> Self {
        self.vertical_anchor = scrollable::Anchor::Start;
        self.inner = self.inner.anchor_top();
        self
    }

    pub fn anchor_bottom(mut self) -> Self {
        self.vertical_anchor = scrollable::Anchor::End;
        self.inner = self.inner.anchor_bottom();
        self
    }

    pub fn spacing(mut self, new_spacing: impl Into<Pixels>) -> Self {
        self.inner = self.inner.spacing(new_spacing);
        self
    }

    pub fn auto_scroll(mut self, auto_scroll: bool) -> Self {
        self.inner = self.inner.auto_scroll(auto_scroll);
        self
    }

    fn read_inner_metrics(
        &mut self,
        tree: &mut Tree,
        layout: iced_layout::Layout<'_>,
        renderer: &iced::Renderer,
    ) -> Option<(Rectangle, Rectangle, Vector)> {
        let mut reader = ReadScrollState::default();
        Widget::<Message, iced::Theme, iced::Renderer>::operate(
            &mut self.inner,
            &mut tree.children[0],
            layout,
            renderer,
            &mut reader,
        );
        reader.metrics
    }

    fn write_inner_offset_y(
        &mut self,
        tree: &mut Tree,
        layout: iced_layout::Layout<'_>,
        renderer: &iced::Renderer,
        offset_y: f32,
    ) {
        let mut writer = WriteScrollOffsetY(offset_y);
        Widget::<Message, iced::Theme, iced::Renderer>::operate(
            &mut self.inner,
            &mut tree.children[0],
            layout,
            renderer,
            &mut writer,
        );
    }
}

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer>
    for SmoothScrollable<'a, Message>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<SmoothScrollWidgetState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(SmoothScrollWidgetState::default())
    }

    fn children(&self) -> Vec<Tree> {
        let inner_w: &dyn Widget<Message, iced::Theme, iced::Renderer> = &self.inner;
        vec![Tree::new(inner_w)]
    }

    fn diff(&self, tree: &mut Tree) {
        let inner_w: &dyn Widget<Message, iced::Theme, iced::Renderer> = &self.inner;
        tree.diff_children(&[inner_w]);
    }

    fn size(&self) -> Size<Length> {
        Widget::<Message, iced::Theme, iced::Renderer>::size(&self.inner)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &iced_layout::Limits,
    ) -> iced_layout::Node {
        Widget::<Message, iced::Theme, iced::Renderer>::layout(
            &mut self.inner,
            &mut tree.children[0],
            renderer,
            limits,
        )
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: iced_layout::Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        let st = tree.state.downcast_mut::<SmoothScrollWidgetState>();
        let mut probe_data = SmoothScrollProbeData {
            has_vertical: self.has_vertical,
            anchor: self.vertical_anchor,
            smooth: st.smooth,
        };
        operation.custom(self.id.as_ref(), layout.bounds(), &mut probe_data);

        let touched = {
            let mut intercept = InterceptScrollOp {
                inner_op: operation,
                touched: false,
            };
            Widget::<Message, iced::Theme, iced::Renderer>::operate(
                &mut self.inner,
                &mut tree.children[0],
                layout,
                renderer,
                &mut intercept,
            );
            intercept.touched
        };

        if touched && self.has_vertical {
            if let Some((bounds, content_bounds, translation)) =
                self.read_inner_metrics(tree, layout, renderer)
            {
                let max_y = (content_bounds.height - bounds.height).max(0.0);
                let observed_y = translation_to_native_offset_y(
                    translation.y,
                    max_y,
                    self.vertical_anchor,
                );
                let st = tree.state.downcast_mut::<SmoothScrollWidgetState>();
                st.smooth.sync_external(observed_y, max_y);
            }
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let over_pane = cursor.is_over(bounds);
        let over_rail = cursor
            .position_over(bounds)
            .is_some_and(|p| p.x >= bounds.x + bounds.width - 14.0);

        if let Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) = event {
            let st = tree.state.downcast_mut::<SmoothScrollWidgetState>();
            st.modifiers = *modifiers;
        }

        // 1. Notched mouse-wheel events: intercept vertical Lines when cursor is over this
        //    pane and no inner scrollable claims them, driving smooth interpolation instead.
        if let Event::Mouse(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Lines { x, y },
        }) = event
        {
            let shift_pressed = tree
                .state
                .downcast_ref::<SmoothScrollWidgetState>()
                .modifiers
                .shift();
            let (sx, sy) = if cfg!(target_os = "macos") && shift_pressed {
                (*y, *x)
            } else {
                (*x, *y)
            };
            let movement = if !shift_pressed {
                Vector::new(sx, sy)
            } else {
                Vector::new(sy, sx)
            };

            if !shell.is_event_captured() && self.has_vertical && movement.y.abs() > f32::EPSILON {
                if let Some(cursor_pos) = cursor.position_over(bounds) {
                    let visual_delta_y = -movement.y * SMOOTH_SCROLL_PIXELS_PER_LINE;
                    let mut probe = ProbeNestedScrollable::new(cursor_pos, visual_delta_y);
                    Widget::<Message, iced::Theme, iced::Renderer>::operate(
                        &mut self.inner,
                        &mut tree.children[0],
                        layout,
                        renderer,
                        &mut probe,
                    );

                    if !probe.child_will_consume {
                        if let Some((b, cb, trans)) = probe.self_metrics {
                            let max_y = (cb.height - b.height).max(0.0);
                            let anchor = self.vertical_anchor;
                            let observed_y =
                                translation_to_native_offset_y(trans.y, max_y, anchor);
                            let native_delta = visual_delta_y * anchor_sign(anchor);
                            let now = Instant::now();

                            let (consumed, immediate_snap) = {
                                let st = tree.state.downcast_mut::<SmoothScrollWidgetState>();
                                st.smooth.detect_and_sync_external(observed_y, max_y);
                                let consumed =
                                    st.smooth.apply_wheel_delta(native_delta, max_y, now);
                                let snap = if consumed && !st.smooth.is_animating() {
                                    Some(st.smooth.current_y())
                                } else {
                                    None
                                };
                                (consumed, snap)
                            };

                            if let Some(snap_y) = immediate_snap {
                                self.write_inner_offset_y(tree, layout, renderer, snap_y);
                            }

                            if consumed {
                                shell.capture_event();
                                shell.request_redraw();
                                let fade_need = tree
                                    .state
                                    .downcast_mut::<SmoothScrollWidgetState>()
                                    .fade
                                    .on_scroll(now);
                                apply_redraw_need(shell, fade_need);
                            }

                            if movement.x.abs() > f32::EPSILON && self.has_horizontal {
                                let horiz_event = Event::Mouse(mouse::Event::WheelScrolled {
                                    delta: mouse::ScrollDelta::Pixels {
                                        x: movement.x * SMOOTH_SCROLL_PIXELS_PER_LINE,
                                        y: 0.0,
                                    },
                                });
                                Widget::<Message, iced::Theme, iced::Renderer>::update(
                                    &mut self.inner,
                                    &mut tree.children[0],
                                    &horiz_event,
                                    layout,
                                    cursor,
                                    renderer,
                                    clipboard,
                                    shell,
                                    viewport,
                                );
                            }
                            return;
                        }
                    }
                }
            }

            // Inner scrollable handles it, or horizontal-only/non-vertical delta: forward as-is.
            Widget::<Message, iced::Theme, iced::Renderer>::update(
                &mut self.inner,
                &mut tree.children[0],
                event,
                layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
            return;
        }

        // 2. Touchpad / high-res wheel: 1:1 passthrough with immediate target sync.
        if let Event::Mouse(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Pixels { .. },
        }) = event
        {
            Widget::<Message, iced::Theme, iced::Renderer>::update(
                &mut self.inner,
                &mut tree.children[0],
                event,
                layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );

            if over_pane && self.has_vertical {
                if let Some((b, cb, trans)) = self.read_inner_metrics(tree, layout, renderer) {
                    let max_y = (cb.height - b.height).max(0.0);
                    let observed_y = translation_to_native_offset_y(
                        trans.y,
                        max_y,
                        self.vertical_anchor,
                    );
                    let st = tree.state.downcast_mut::<SmoothScrollWidgetState>();
                    let moved = (observed_y - st.smooth.current_y()).abs() > 0.01;
                    st.smooth.on_pixel_scroll(observed_y, max_y);
                    if moved {
                        let fade_need = st.fade.on_scroll(Instant::now());
                        apply_redraw_need(shell, fade_need);
                    }
                }
            }
            return;
        }

        // 3. RedrawRequested(now): advance active wheel interpolation BEFORE inner.update
        //    so `notify_viewport` publishes `.on_scroll` and `draw()` renders the new offset
        //    on the same frame, stopping immediately at `0 Hz` idle when settled.
        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            let mut smooth_still_animating = false;
            let (is_animating, is_dragging) = {
                let st = tree.state.downcast_ref::<SmoothScrollWidgetState>();
                (st.smooth.is_animating(), st.fade.dragging)
            };

            if self.has_vertical && (is_animating || is_dragging) {
                if let Some((b, cb, trans)) = self.read_inner_metrics(tree, layout, renderer) {
                    let max_y = (cb.height - b.height).max(0.0);
                    let observed_y = translation_to_native_offset_y(
                        trans.y,
                        max_y,
                        self.vertical_anchor,
                    );

                    let write_offset = {
                        let st = tree.state.downcast_mut::<SmoothScrollWidgetState>();
                        if st.fade.dragging {
                            st.smooth.sync_external(observed_y, max_y);
                            None
                        } else if st.smooth.detect_and_sync_external(observed_y, max_y) {
                            None
                        } else {
                            smooth_still_animating = st.smooth.advance(*now, max_y);
                            Some(st.smooth.current_y())
                        }
                    };

                    if let Some(new_y) = write_offset {
                        self.write_inner_offset_y(tree, layout, renderer, new_y);
                    }
                }
            }

            Widget::<Message, iced::Theme, iced::Renderer>::update(
                &mut self.inner,
                &mut tree.children[0],
                event,
                layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );

            let fade_need = tree
                .state
                .downcast_mut::<SmoothScrollWidgetState>()
                .fade
                .on_redraw(*now);
            if smooth_still_animating {
                shell.request_redraw();
            } else {
                apply_redraw_need(shell, fade_need);
            }
            return;
        }

        // 4. All other events (scrollbar drag, touch scroll, cursor move/hover, keyboard):
        //    forward to inner first, then sync fade state and cancel interpolation if dragged/touched.
        Widget::<Message, iced::Theme, iced::Renderer>::update(
            &mut self.inner,
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );

        let fade_need = {
            let st = tree.state.downcast_mut::<SmoothScrollWidgetState>();
            match event {
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) if over_rail => {
                    st.fade.on_drag_change(true, Instant::now())
                }
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
                    if st.fade.dragging =>
                {
                    st.fade.on_drag_change(false, Instant::now())
                }
                Event::Mouse(
                    mouse::Event::CursorMoved { .. }
                    | mouse::Event::CursorEntered
                    | mouse::Event::CursorLeft,
                ) => st.fade.on_hover_change(over_pane, over_rail, Instant::now()),
                _ => RedrawNeed::None,
            }
        };

        let should_sync_direct = {
            let st = tree.state.downcast_ref::<SmoothScrollWidgetState>();
            st.fade.dragging
                || matches!(
                    event,
                    Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) if over_rail
                )
                || matches!(event, Event::Touch(_))
        };

        if should_sync_direct && self.has_vertical {
            if let Some((b, cb, trans)) = self.read_inner_metrics(tree, layout, renderer) {
                let max_y = (cb.height - b.height).max(0.0);
                let observed_y = translation_to_native_offset_y(
                    trans.y,
                    max_y,
                    self.vertical_anchor,
                );
                let st = tree.state.downcast_mut::<SmoothScrollWidgetState>();
                st.smooth.sync_external(observed_y, max_y);
            }
        }

        apply_redraw_need(shell, fade_need);
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        Widget::<Message, iced::Theme, iced::Renderer>::mouse_interaction(
            &self.inner,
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
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let st = tree.state.downcast_ref::<SmoothScrollWidgetState>();
        let eff_alpha = clamp_alpha(st.fade.opacity() * current_popup_opacity());
        self.fade_alpha.store(eff_alpha.to_bits(), Ordering::Relaxed);
        Widget::<Message, iced::Theme, iced::Renderer>::draw(
            &self.inner,
            &tree.children[0],
            renderer,
            theme,
            renderer_style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: iced_layout::Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        Widget::<Message, iced::Theme, iced::Renderer>::overlay(
            &mut self.inner,
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, Message: 'a> From<SmoothScrollable<'a, Message>> for Element<'a, Message> {
    fn from(s: SmoothScrollable<'a, Message>) -> Self {
        Element::new(s)
    }
}

/// Top-anchored smooth scrollable using the standard slim fading overlay scrollbar.
pub fn smooth_scrollable<'a, M: 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
) -> SmoothScrollable<'a, M> {
    SmoothScrollable::new(content, tokens, thin_scrollbar())
}

/// Bottom-anchored smooth scrollable (e.g. live log viewers) using the slim fading overlay scrollbar.
pub fn smooth_scrollable_end<'a, M: 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
) -> SmoothScrollable<'a, M> {
    SmoothScrollable::new(
        content,
        tokens,
        thin_scrollbar().anchor(scrollable::Anchor::End),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn exponential_decay_converges_monotonically_and_snaps_to_zero_idle() {
        let mut s = SmoothScrollState::new();
        let t0 = Instant::now();
        assert!(!s.is_animating());

        // Single mouse-wheel notch (60 px)
        assert!(s.apply_wheel_delta(SMOOTH_SCROLL_PIXELS_PER_LINE, 1000.0, t0));
        assert!(s.is_animating());
        assert_eq!(s.target_y(), SMOOTH_SCROLL_PIXELS_PER_LINE);
        assert_eq!(s.current_y(), 0.0);

        let mut prev = s.current_y();
        let mut t = t0;
        let mut frames = 0usize;
        let frame_dt = Duration::from_millis(8); // ~120 Hz frames

        // Check ~80ms visual settle: >90% of distance covered with zero overshoot
        for _ in 0..10 {
            t += frame_dt;
            let _ = s.advance(t, 1000.0);
            assert!(
                s.current_y() >= prev && s.current_y() <= s.target_y(),
                "must advance monotonically without overshoot"
            );
            prev = s.current_y();
            frames += 1;
        }
        assert!(
            s.current_y() >= SMOOTH_SCROLL_PIXELS_PER_LINE * 0.90,
            "expected >90% settle within 80ms at k={}, got {}",
            SMOOTH_SCROLL_STIFFNESS,
            s.current_y()
        );

        // Finish settling and verify strict 0 Hz idle
        while s.is_animating() && frames < 40 {
            t += frame_dt;
            let _ = s.advance(t, 1000.0);
            frames += 1;
        }
        assert!(!s.is_animating());
        assert_eq!(s.current_y(), s.target_y());
        assert!(!s.advance(t + Duration::from_millis(16), 1000.0));

        // Smaller delta (12 px) snaps completely to 0 Hz idle within <= 100ms
        let mut small = SmoothScrollState::new();
        let ts = Instant::now();
        assert!(small.apply_wheel_delta(12.0, 1000.0, ts));
        let mut elapsed_ms = 0u64;
        while small.is_animating() && elapsed_ms < 200 {
            elapsed_ms += 10;
            let _ = small.advance_dt(0.010, 1000.0);
        }
        assert!(!small.is_animating());
        assert!(elapsed_ms <= 100, "small delta took {}ms", elapsed_ms);

        // Frame-rate independence: 4 x 16ms vs 8 x 8ms produce identical positions
        let mut a = SmoothScrollState::new();
        let mut b = SmoothScrollState::new();
        let base_t = Instant::now();
        a.apply_wheel_delta(120.0, 1000.0, base_t);
        b.apply_wheel_delta(120.0, 1000.0, base_t);
        for _ in 0..4 {
            a.advance_dt(0.016, 1000.0);
        }
        for _ in 0..8 {
            b.advance_dt(0.008, 1000.0);
        }
        assert!((a.current_y() - b.current_y()).abs() < 0.01);
    }

    #[test]
    fn bounds_clamping_and_shrinking_content() {
        let mut s = SmoothScrollState::new();
        let t0 = Instant::now();

        // Non-scrollable container (max_offset == 0.0) never animates
        assert!(!s.apply_wheel_delta(60.0, 0.0, t0));
        assert!(!s.is_animating());
        assert_eq!(s.current_y(), 0.0);

        // Scrolling past bottom clamps target_y cleanly to max_offset
        assert!(s.apply_wheel_delta(500.0, 140.0, t0));
        assert_eq!(s.target_y(), 140.0);

        // Shrinking max_offset mid-flight clamps both current_y and target_y
        s.advance_dt(0.020, 140.0);
        assert!(s.current_y() > 0.0);
        s.advance_dt(0.020, 40.0);
        assert!(s.current_y() <= 40.0);
        assert_eq!(s.target_y(), 40.0);

        // Settle and test scrolling above top clamps to 0.0
        for _ in 0..30 {
            if !s.advance_dt(0.016, 40.0) {
                break;
            }
        }
        assert!(!s.is_animating());
        assert_eq!(s.current_y(), 40.0);

        assert!(s.apply_wheel_delta(-200.0, 40.0, t0 + Duration::from_secs(1)));
        assert_eq!(s.target_y(), 0.0);
        for _ in 0..30 {
            if !s.advance_dt(0.016, 40.0) {
                break;
            }
        }
        assert!(!s.is_animating());
        assert_eq!(s.current_y(), 0.0);
    }

    #[test]
    fn pixel_scroll_bypasses_interpolation_and_syncs_immediately() {
        let mut s = SmoothScrollState::new();
        let t0 = Instant::now();

        assert!(s.apply_wheel_delta(180.0, 500.0, t0));
        assert!(s.is_animating());

        // Touchpad / high-res wheel passes 1:1 to inner and immediately syncs state
        s.on_pixel_scroll(42.5, 500.0);
        assert!(!s.is_animating());
        assert_eq!(s.current_y(), 42.5);
        assert_eq!(s.target_y(), 42.5);
        assert!(!s.advance_dt(0.016, 500.0));
    }

    #[test]
    fn external_offset_sync_cancels_stale_target_without_fighting_rounding() {
        let mut s = SmoothScrollState::new();
        let t0 = Instant::now();

        assert!(s.apply_wheel_delta(180.0, 600.0, t0));
        assert!(s.advance_dt(0.016, 600.0));
        let cur = s.current_y();
        assert!(s.is_animating());

        // Iced's `translation.y` is `.round()`ed; <= 1.0px rounding delta must NOT cancel
        let rounded_obs = cur.round();
        assert!(!s.detect_and_sync_external(rounded_obs, 600.0));
        assert!(s.is_animating());
        assert_eq!(s.target_y(), 180.0);

        // Large external jump (scrollbar thumb drag / keyboard jump / scroll_to) cancels immediately
        assert!(s.detect_and_sync_external(320.0, 600.0));
        assert!(!s.is_animating());
        assert_eq!(s.current_y(), 320.0);
        assert_eq!(s.target_y(), 320.0);
    }

    #[test]
    fn nested_boundary_consumption_and_anchor_end_roundtrip() {
        let mut s = SmoothScrollState::new();

        // At top (0.0), scrolling up (-60) cannot move -> parent scrollable should handle it
        assert!(!s.will_consume_wheel(0.0, -60.0, 200.0));
        // At top (0.0), scrolling down (+60) can move -> inner scrollable claims it
        assert!(s.will_consume_wheel(0.0, 60.0, 200.0));

        // At bottom (200.0), scrolling down (+60) cannot move -> parent handles it
        s.sync_external(200.0, 200.0);
        assert!(!s.will_consume_wheel(200.0, 60.0, 200.0));
        // At bottom (200.0), scrolling up (-60) can move -> inner claims it
        assert!(s.will_consume_wheel(200.0, -60.0, 200.0));

        // Anchor::Start vs Anchor::End coordinate conversions
        assert_eq!(anchor_sign(scrollable::Anchor::Start), 1.0);
        assert_eq!(anchor_sign(scrollable::Anchor::End), -1.0);
        assert_eq!(
            translation_to_native_offset_y(120.0, 300.0, scrollable::Anchor::Start),
            120.0
        );
        assert_eq!(
            translation_to_native_offset_y(300.0, 300.0, scrollable::Anchor::End),
            0.0
        );
        assert_eq!(
            translation_to_native_offset_y(240.0, 300.0, scrollable::Anchor::End),
            60.0
        );
    }
}
