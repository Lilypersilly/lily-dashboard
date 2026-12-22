#![allow(dead_code)]

//! Lightweight reusable gliding active-indicator container (`GlidingIndicator`)
//! and target marker (`GlidingTarget`) using widget-local `MotionValue` state.
//!
//! Tracks the active child's layout bounds inside widget-local `State` and smoothly
//! glides the active accent pill/highlight and optional edge bar over ~115-120ms
//! cubic ease-out (`MotionValue`) with zero overshoot:
//! - Snaps immediately on initial mount (no startup travel from `(0, 0)`).
//! - Snaps immediately when the list signature changes (count/order/structure).
//! - Stops requesting frames the instant all four axes settle (`0 Hz` idle).

use std::any::Any;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::overlay;
use iced::advanced::renderer;
use iced::advanced::widget::operation::Operation;
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::widget::Id as WidgetId;
use iced::advanced::{Clipboard, Shell, Widget};
use iced::border::Radius;
use iced::window;
use iced::{
    Background, Border, Color, Element, Event, Gradient, Length, Rectangle, Shadow, Size, Vector,
};

use crate::style::frame::{ActiveIndicatorEdge, FrameStyle, PerSideBorders, SideBorder};
use crate::style::motion::{
    clamp_alpha, current_popup_opacity, scale_color_alpha, scale_iced_shadow, MotionValue,
};

pub const GLIDING_SIDEBAR_DURATION: Duration = Duration::from_millis(120);
pub const GLIDING_WORKSPACE_DURATION: Duration = Duration::from_millis(115);
pub const GLIDING_LIST_SELECTION_DURATION: Duration = Duration::from_millis(85);
pub const GLIDING_SEGMENTED_DURATION: Duration = Duration::from_millis(120);
pub const GLIDING_DEFAULT_DURATION: Duration = Duration::from_millis(120);

/// Deterministic 64-bit hash helper for list signatures and target keys.
#[inline]
pub fn gliding_hash<K: Hash>(key: K) -> u64 {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

/// Visual styling for the gliding active pill drawn behind the active child.
#[derive(Clone, Debug, Default)]
pub struct GlidingPillStyle {
    pub background: Option<Background>,
    pub borders: PerSideBorders,
    pub radius: Radius,
    pub shadow: Shadow,
}

impl GlidingPillStyle {
    pub fn from_frame_style(frame: &FrameStyle) -> Self {
        Self {
            background: frame.background.clone(),
            borders: frame.borders,
            radius: frame.radius,
            shadow: frame.effective_shadow(),
        }
    }
}

/// Optional accent edge bar drawn above the active child (matching `ActiveIndicator`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlidingEdgeBar {
    pub edge: ActiveIndicatorEdge,
    pub color: Color,
}

impl GlidingEdgeBar {
    pub fn left(color: Color) -> Self {
        Self {
            edge: ActiveIndicatorEdge::Left,
            color,
        }
    }

    pub fn bottom(color: Color) -> Self {
        Self {
            edge: ActiveIndicatorEdge::Bottom,
            color,
        }
    }
}

#[inline]
fn sanitize_rect(rect: Rectangle) -> Option<Rectangle> {
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
        || rect.width <= 0.0
        || rect.height <= 0.0
    {
        return None;
    }
    Some(rect)
}

/// Pure widget-local state for [`GlidingIndicator`], testable without a window or GPU surface.
#[derive(Clone, Copy, Debug)]
pub struct GlidingIndicatorState {
    initialized: bool,
    visible: bool,
    list_signature: u64,
    active_key: Option<u64>,
    duration: Duration,
    x: MotionValue,
    y: MotionValue,
    width: MotionValue,
    height: MotionValue,
}

impl GlidingIndicatorState {
    pub fn new(duration: Duration) -> Self {
        Self {
            initialized: false,
            visible: false,
            list_signature: 0,
            active_key: None,
            duration,
            x: MotionValue::new(0.0, duration),
            y: MotionValue::new(0.0, duration),
            width: MotionValue::new(0.0, duration),
            height: MotionValue::new(0.0, duration),
        }
    }

    #[inline]
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    #[inline]
    pub fn is_animating(&self) -> bool {
        self.visible
            && (self.x.is_animating()
                || self.y.is_animating()
                || self.width.is_animating()
                || self.height.is_animating())
    }

    #[inline]
    pub fn needs_initial_redraw(&self) -> bool {
        self.visible
            && (self.x.needs_initial_redraw()
                || self.y.needs_initial_redraw()
                || self.width.needs_initial_redraw()
                || self.height.needs_initial_redraw())
    }

    #[inline]
    pub fn rect(&self) -> Option<Rectangle> {
        if !self.visible {
            return None;
        }
        Some(Rectangle {
            x: self.x.value(),
            y: self.y.value(),
            width: self.width.value().max(0.0),
            height: self.height.value().max(0.0),
        })
    }

    fn set_duration(&mut self, duration: Duration) {
        self.duration = duration;
        self.x.set_duration(duration);
        self.y.set_duration(duration);
        self.width.set_duration(duration);
        self.height.set_duration(duration);
    }

    pub fn snap_to(&mut self, rect: Rectangle) {
        let x = if rect.x.is_finite() { rect.x } else { 0.0 };
        let y = if rect.y.is_finite() { rect.y } else { 0.0 };
        let w = if rect.width.is_finite() {
            rect.width.max(0.0)
        } else {
            0.0
        };
        let h = if rect.height.is_finite() {
            rect.height.max(0.0)
        } else {
            0.0
        };
        self.x.snap(x);
        self.y.snap(y);
        self.width.snap(w);
        self.height.snap(h);
    }

    /// Reconciles widget-local bounds against the current layout pass.
    ///
    /// Returns `true` when switching active keys initiated a new glide animation.
    pub fn reconcile_layout(
        &mut self,
        list_signature: u64,
        active_key: Option<u64>,
        target_rect: Option<Rectangle>,
        duration: Duration,
    ) -> bool {
        self.set_duration(duration);

        let Some(rect) = target_rect.and_then(sanitize_rect) else {
            self.visible = false;
            self.initialized = false;
            self.list_signature = list_signature;
            self.active_key = active_key;
            self.x.snap(self.x.value());
            self.y.snap(self.y.value());
            self.width.snap(self.width.value());
            self.height.snap(self.height.value());
            return false;
        };

        if !self.initialized || !self.visible {
            self.snap_to(rect);
            self.initialized = true;
            self.visible = true;
            self.list_signature = list_signature;
            self.active_key = active_key;
            return false;
        }

        if self.list_signature != list_signature {
            self.snap_to(rect);
            self.list_signature = list_signature;
            self.active_key = active_key;
            return false;
        }

        if self.active_key == active_key {
            if !self.is_animating() {
                // Track container resizes / font-scale changes 1:1 while settled.
                self.snap_to(rect);
            } else {
                let _ = self.x.set_target(rect.x);
                let _ = self.y.set_target(rect.y);
                let _ = self.width.set_target(rect.width);
                let _ = self.height.set_target(rect.height);
            }
            return false;
        }

        self.active_key = active_key;
        let sx = self.x.set_target(rect.x);
        let sy = self.y.set_target(rect.y);
        let sw = self.width.set_target(rect.width);
        let sh = self.height.set_target(rect.height);
        sx || sy || sw || sh
    }

    /// Advances all 4 axes using wall-clock `now`. Returns `true` if another frame is needed.
    pub fn advance(&mut self, now: Instant) -> bool {
        if !self.visible {
            return false;
        }
        let ax = self.x.advance(now);
        let ay = self.y.advance(now);
        let aw = self.width.advance(now);
        let ah = self.height.advance(now);
        ax || ay || aw || ah
    }

    /// Deterministic delta-time advance across all 4 axes (for unit tests).
    pub fn advance_dt(&mut self, dt_secs: f32) -> bool {
        if !self.visible {
            return false;
        }
        let ax = self.x.advance_dt(dt_secs);
        let ay = self.y.advance_dt(dt_secs);
        let aw = self.width.advance_dt(dt_secs);
        let ah = self.height.advance_dt(dt_secs);
        ax || ay || aw || ah
    }
}

struct GlidingTargetMarker;

/// Marks a child item inside [`GlidingIndicator`] as the currently active glide target.
pub struct GlidingTarget<'a, Message> {
    content: Element<'a, Message>,
    active: bool,
}

pub fn gliding_target<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    active: bool,
) -> GlidingTarget<'a, Message> {
    GlidingTarget {
        content: content.into(),
        active,
    }
}

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer> for GlidingTarget<'a, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::stateless()
    }

    fn state(&self) -> tree::State {
        tree::State::None
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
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
        if self.active {
            let mut marker = GlidingTargetMarker;
            operation.custom(None, layout.bounds(), &mut marker);
        }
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

impl<'a, Message: 'a> From<GlidingTarget<'a, Message>> for Element<'a, Message> {
    fn from(target: GlidingTarget<'a, Message>) -> Self {
        Element::new(target)
    }
}

#[derive(Default)]
struct ActiveTargetFinder {
    found: Option<Rectangle>,
}

impl Operation for ActiveTargetFinder {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        if self.found.is_none() {
            operate(self);
        }
    }

    fn custom(&mut self, _id: Option<&WidgetId>, bounds: Rectangle, state: &mut dyn Any) {
        if self.found.is_none() && state.is::<GlidingTargetMarker>() {
            self.found = Some(bounds);
        }
    }
}

/// Overlay/underlay container that tracks a [`GlidingTarget`] child and smoothly glides
/// the active pill highlight and optional accent edge bar at strict `0 Hz` idle.
pub struct GlidingIndicator<'a, Message> {
    content: Element<'a, Message>,
    list_signature: u64,
    active_key: Option<u64>,
    pill_style: Option<GlidingPillStyle>,
    edge_bar: Option<GlidingEdgeBar>,
    duration: Duration,
}

pub fn gliding_indicator<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    list_signature: u64,
    active_key: Option<u64>,
) -> GlidingIndicator<'a, Message> {
    GlidingIndicator {
        content: content.into(),
        list_signature,
        active_key,
        pill_style: None,
        edge_bar: None,
        duration: GLIDING_DEFAULT_DURATION,
    }
}

impl<'a, Message: 'a> GlidingIndicator<'a, Message> {
    pub fn pill_style(mut self, style: GlidingPillStyle) -> Self {
        self.pill_style = Some(style);
        self
    }

    pub fn edge_bar(mut self, bar: GlidingEdgeBar) -> Self {
        self.edge_bar = Some(bar);
        self
    }

    pub fn maybe_edge_bar(mut self, bar: Option<GlidingEdgeBar>) -> Self {
        self.edge_bar = bar;
        self
    }

    pub fn duration(mut self, duration: Duration) -> Self {
        self.duration = duration;
        self
    }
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

#[inline]
fn side_visible(s: SideBorder) -> bool {
    s.width > 0.0 && s.color.a > 0.001
}

fn draw_gliding_pill(
    renderer: &mut iced::Renderer,
    bounds: Rectangle,
    style: &GlidingPillStyle,
    popup_op: f32,
) {
    use iced::advanced::Renderer as _;

    let b = &style.borders;
    let any_border =
        side_visible(b.top) || side_visible(b.right) || side_visible(b.bottom) || side_visible(b.left);
    let shadow = scale_iced_shadow(style.shadow, popup_op, 1.0);
    let has_shadow = shadow.color.a > 0.001;

    if style.background.is_none() && !any_border && !has_shadow {
        return;
    }

    let bg = style
        .background
        .clone()
        .map(|bg| scale_background_alpha(bg, popup_op))
        .unwrap_or(Background::Color(Color::TRANSPARENT));

    let uniform_border = if any_border && b.is_uniform() {
        Border {
            color: scale_color_alpha(b.top.color, popup_op),
            width: b.top.width,
            radius: style.radius,
        }
    } else {
        Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: style.radius,
        }
    };

    renderer.fill_quad(
        renderer::Quad {
            bounds,
            border: uniform_border,
            shadow,
            snap: true,
        },
        bg,
    );

    if any_border && !b.is_uniform() {
        let mut draw_strip = |rect: Rectangle, side: SideBorder| {
            if !side_visible(side) || rect.width <= 0.0 || rect.height <= 0.0 {
                return;
            }
            let col = scale_color_alpha(side.color, popup_op);
            if col.a <= 0.001 {
                return;
            }
            renderer.fill_quad(
                renderer::Quad {
                    bounds: rect,
                    border: Border::default(),
                    shadow: Shadow::default(),
                    snap: true,
                },
                Background::Color(col),
            );
        };
        draw_strip(
            Rectangle {
                x: bounds.x,
                y: bounds.y,
                width: bounds.width,
                height: b.top.width.min(bounds.height),
            },
            b.top,
        );
        draw_strip(
            Rectangle {
                x: bounds.x,
                y: (bounds.y + bounds.height - b.bottom.width).max(bounds.y),
                width: bounds.width,
                height: b.bottom.width.min(bounds.height),
            },
            b.bottom,
        );
        draw_strip(
            Rectangle {
                x: bounds.x,
                y: bounds.y,
                width: b.left.width.min(bounds.width),
                height: bounds.height,
            },
            b.left,
        );
        draw_strip(
            Rectangle {
                x: (bounds.x + bounds.width - b.right.width).max(bounds.x),
                y: bounds.y,
                width: b.right.width.min(bounds.width),
                height: bounds.height,
            },
            b.right,
        );
    }
}

fn draw_gliding_edge_bar(
    renderer: &mut iced::Renderer,
    bounds: Rectangle,
    bar: GlidingEdgeBar,
    popup_op: f32,
) {
    use iced::advanced::Renderer as _;

    let col = scale_color_alpha(bar.color, popup_op);
    if col.a <= 0.002 {
        return;
    }

    let quad_bounds = match bar.edge {
        ActiveIndicatorEdge::Left => {
            let h = (bounds.height - 10.0).max(8.0).min(bounds.height);
            let y = bounds.y + (bounds.height - h) * 0.5;
            Rectangle {
                x: bounds.x + 3.0,
                y,
                width: 3.0,
                height: h,
            }
        }
        ActiveIndicatorEdge::Bottom => {
            let w = (bounds.width - 14.0).max(10.0).min(bounds.width);
            let x = bounds.x + (bounds.width - w) * 0.5;
            Rectangle {
                x,
                y: bounds.y + bounds.height - 4.5,
                width: w,
                height: 2.5,
            }
        }
    };

    renderer.fill_quad(
        renderer::Quad {
            bounds: quad_bounds,
            border: Border {
                radius: Radius::from(999.0),
                ..Border::default()
            },
            shadow: Shadow::default(),
            snap: true,
        },
        Background::Color(col),
    );
}

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer>
    for GlidingIndicator<'a, Message>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<GlidingIndicatorState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(GlidingIndicatorState::new(self.duration))
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let node = self
            .content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits);

        let mut finder = ActiveTargetFinder::default();
        self.content.as_widget_mut().operate(
            &mut tree.children[0],
            Layout::new(&node),
            renderer,
            &mut finder,
        );

        let st = tree.state.downcast_mut::<GlidingIndicatorState>();
        st.reconcile_layout(
            self.list_signature,
            self.active_key,
            finder.found,
            self.duration,
        );

        node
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

        let st = tree.state.downcast_mut::<GlidingIndicatorState>();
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
        let st = tree.state.downcast_ref::<GlidingIndicatorState>();
        let origin = layout.bounds().position();
        let pill_bounds = st.rect().map(|r| Rectangle {
            x: origin.x + r.x,
            y: origin.y + r.y,
            width: r.width,
            height: r.height,
        });
        let popup_op = clamp_alpha(current_popup_opacity());

        if let (Some(bounds), Some(ref pill)) = (pill_bounds, &self.pill_style) {
            if popup_op > 0.001 && bounds.intersection(viewport).is_some() {
                draw_gliding_pill(renderer, bounds, pill, popup_op);
            }
        }

        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            renderer_style,
            layout,
            cursor,
            viewport,
        );

        if let (Some(bounds), Some(bar)) = (pill_bounds, self.edge_bar) {
            if popup_op > 0.001 && bounds.intersection(viewport).is_some() {
                draw_gliding_edge_bar(renderer, bounds, bar, popup_op);
            }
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

impl<'a, Message: 'a> From<GlidingIndicator<'a, Message>> for Element<'a, Message> {
    fn from(indicator: GlidingIndicator<'a, Message>) -> Self {
        Element::new(indicator)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx_eq(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.05
    }

    #[test]
    fn initial_mount_and_vertical_glide_converge_to_zero_idle() {
        // Initial mount snaps cleanly without traveling from (0, 0).
        let mut st = GlidingIndicatorState::new(GLIDING_SIDEBAR_DURATION);
        let tab1 = Rectangle::new(iced::Point::new(8.0, 32.0), Size::new(120.0, 28.0));
        let tab2 = Rectangle::new(iced::Point::new(8.0, 128.0), Size::new(120.0, 28.0));

        assert!(!st.reconcile_layout(42, Some(1), Some(tab1), GLIDING_SIDEBAR_DURATION));
        assert!(st.is_visible());
        assert!(!st.is_animating());
        assert!(!st.needs_initial_redraw());
        assert!(approx_eq(st.rect().unwrap().y, tab1.y));

        // Sidebar vertical glide (120ms) progresses monotonically with zero overshoot.
        assert!(st.reconcile_layout(42, Some(2), Some(tab2), GLIDING_SIDEBAR_DURATION));
        assert!(st.is_animating());
        assert!(st.needs_initial_redraw());

        let mut prev_y = st.rect().unwrap().y;
        for _ in 0..3 {
            assert!(st.advance_dt(0.030));
            let y = st.rect().unwrap().y;
            assert!(y > prev_y && y <= tab2.y + 0.001);
            prev_y = y;
        }
        assert!(!st.advance_dt(0.040));
        assert!(!st.is_animating());
        assert!(!st.advance_dt(0.016));
        assert!(approx_eq(st.rect().unwrap().y, tab2.y));

        // List selection vertical glide (85ms) glides on Up/Down and snaps on filter/list change.
        let mut list = GlidingIndicatorState::new(GLIDING_LIST_SELECTION_DURATION);
        let row0 = Rectangle::new(iced::Point::new(0.0, 26.0), Size::new(260.0, 44.0));
        let row1 = Rectangle::new(iced::Point::new(0.0, 76.0), Size::new(260.0, 44.0));

        assert!(!list.reconcile_layout(100, Some(0), Some(row0), GLIDING_LIST_SELECTION_DURATION));
        assert!(list.reconcile_layout(100, Some(1), Some(row1), GLIDING_LIST_SELECTION_DURATION));
        assert!(list.advance_dt(0.030));
        let mid_y = list.rect().unwrap().y;
        assert!(mid_y > row0.y && mid_y < row1.y);
        assert!(!list.advance_dt(0.100));
        assert!(!list.is_animating());
        assert!(approx_eq(list.rect().unwrap().y, row1.y));

        // List signature change snaps immediately without drifting from row1.
        assert!(!list.reconcile_layout(200, Some(0), Some(row0), GLIDING_LIST_SELECTION_DURATION));
        assert!(!list.is_animating());
        assert!(approx_eq(list.rect().unwrap().y, row0.y));
    }

    #[test]
    fn horizontal_glide_and_list_change_snap() {
        // Workspace pill glide (115ms) with wall-clock Instant ticks settles cleanly.
        let mut ws = GlidingIndicatorState::new(GLIDING_WORKSPACE_DURATION);
        let ws1 = Rectangle::new(iced::Point::new(0.0, 0.0), Size::new(26.0, 24.0));
        let ws3 = Rectangle::new(iced::Point::new(62.0, 0.0), Size::new(34.0, 24.0));
        let ws_reordered = Rectangle::new(iced::Point::new(99.0, 0.0), Size::new(32.0, 24.0));

        assert!(!ws.reconcile_layout(777, Some(1), Some(ws1), GLIDING_WORKSPACE_DURATION));
        assert!(ws.reconcile_layout(777, Some(3), Some(ws3), GLIDING_WORKSPACE_DURATION));

        let mut now = Instant::now();
        assert!(ws.advance(now));
        assert!(!ws.needs_initial_redraw());
        for _ in 0..2 {
            now += Duration::from_millis(45);
            assert!(ws.advance(now));
            let cur = ws.rect().unwrap();
            assert!(cur.x > ws1.x && cur.x <= ws3.x + 0.001);
            assert!(cur.width >= ws1.width - 0.001 && cur.width <= ws3.width + 0.001);
        }
        now += Duration::from_millis(35);
        assert!(!ws.advance(now));
        assert!(!ws.is_animating());
        assert!(approx_eq(ws.rect().unwrap().x, ws3.x));

        // Mid-glide list signature change snaps cleanly to prevent stale drift.
        assert!(ws.reconcile_layout(777, Some(2), Some(ws1), GLIDING_WORKSPACE_DURATION));
        assert!(ws.advance_dt(0.040));
        assert!(ws.is_animating());
        assert!(!ws.reconcile_layout(778, Some(4), Some(ws_reordered), GLIDING_WORKSPACE_DURATION));
        assert!(!ws.is_animating());
        assert!(approx_eq(ws.rect().unwrap().x, ws_reordered.x));
        assert!(approx_eq(ws.rect().unwrap().width, ws_reordered.width));

        // Segmented picker horizontal glide (120ms) settles to 0 Hz idle.
        let mut seg = GlidingIndicatorState::new(GLIDING_SEGMENTED_DURATION);
        let seg0 = Rectangle::new(iced::Point::new(0.0, 0.0), Size::new(90.0, 28.0));
        let seg2 = Rectangle::new(iced::Point::new(190.0, 0.0), Size::new(90.0, 28.0));
        assert!(!seg.reconcile_layout(77, Some(0), Some(seg0), GLIDING_SEGMENTED_DURATION));
        assert!(seg.reconcile_layout(77, Some(2), Some(seg2), GLIDING_SEGMENTED_DURATION));
        assert!(seg.advance_dt(0.050));
        let mid_x = seg.rect().unwrap().x;
        assert!(mid_x > 0.0 && mid_x < 190.0);
        assert!(!seg.advance_dt(0.120));
        assert!(!seg.is_animating());
        assert!(approx_eq(seg.rect().unwrap().x, 190.0));
    }

    #[test]
    fn missing_target_hides_and_reappear_snaps() {
        let mut st = GlidingIndicatorState::new(GLIDING_SIDEBAR_DURATION);
        let r1 = Rectangle::new(iced::Point::new(0.0, 40.0), Size::new(110.0, 28.0));
        let r2 = Rectangle::new(iced::Point::new(0.0, 180.0), Size::new(110.0, 28.0));

        st.reconcile_layout(5, Some(1), Some(r1), GLIDING_SIDEBAR_DURATION);
        assert!(st.is_visible());

        assert!(!st.reconcile_layout(5, None, None, GLIDING_SIDEBAR_DURATION));
        assert!(!st.is_visible());
        assert!(!st.is_animating());
        assert!(st.rect().is_none());

        // Reappearing after being hidden must snap cleanly without flying from stale r1.
        assert!(!st.reconcile_layout(5, Some(2), Some(r2), GLIDING_SIDEBAR_DURATION));
        assert!(st.is_visible());
        assert!(!st.is_animating());
        assert!(approx_eq(st.rect().unwrap().y, r2.y));
    }

    #[test]
    fn same_active_resize_snaps_when_settled() {
        let mut st = GlidingIndicatorState::new(GLIDING_SIDEBAR_DURATION);
        let r1 = Rectangle::new(iced::Point::new(4.0, 20.0), Size::new(100.0, 28.0));
        let r1_resized = Rectangle::new(iced::Point::new(4.0, 22.0), Size::new(140.0, 32.0));

        st.reconcile_layout(9, Some(1), Some(r1), GLIDING_SIDEBAR_DURATION);
        let started = st.reconcile_layout(9, Some(1), Some(r1_resized), GLIDING_SIDEBAR_DURATION);
        assert!(!started);
        assert!(!st.is_animating());
        let r = st.rect().unwrap();
        assert!(approx_eq(r.width, 140.0));
        assert!(approx_eq(r.height, 32.0));
    }
}
