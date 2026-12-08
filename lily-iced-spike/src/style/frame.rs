#![allow(dead_code)]

//! `StyledFrame` custom Iced widget + `FrameStyle` rendering primitives that stock
//! `iced::widget::container` lacks:
//! - Per-side borders (`border-top`, `border-right`, `border-bottom`, `border-left`)
//! - Inset shadow bands (`box-shadow: inset ...`) and multi-layer outer glow shadows
//! - Linear gradient backgrounds and optional cached `background-image: url(...)`
//! - Interactive hover/pressed state transitions at strict 0 Hz idle.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::overlay;
use iced::advanced::renderer;
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::widget::Operation;
use iced::advanced::{Clipboard, Shell, Widget};
use iced::border::Radius;
use iced::touch;
use iced::wgpu;
use iced::widget::shader::{Pipeline, Primitive, Program, Viewport};
use iced::window;
use iced::{
    alignment, Alignment, Background, Border, Color, Element, Event, Gradient, Length, Padding,
    Rectangle, Shadow, Size, Vector,
};

use super::css::{with_alpha, CssShadow, ResolvedCssStyle};
use super::motion::{
    clamp_alpha, current_popup_opacity, darken_color, lerp_color, scale_color_alpha,
    scale_shadow, MotionValue,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SideBorder {
    pub width: f32,
    pub color: Color,
}

impl Default for SideBorder {
    fn default() -> Self {
        Self {
            width: 0.0,
            color: Color::TRANSPARENT,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PerSideBorders {
    pub top: SideBorder,
    pub right: SideBorder,
    pub bottom: SideBorder,
    pub left: SideBorder,
}

impl PerSideBorders {
    pub fn uniform(width: f32, color: Color) -> Self {
        let side = SideBorder { width, color };
        Self {
            top: side,
            right: side,
            bottom: side,
            left: side,
        }
    }

    pub fn is_uniform(&self) -> bool {
        self.top == self.right && self.right == self.bottom && self.bottom == self.left
    }

    pub fn max_width(&self) -> f32 {
        self.top
            .width
            .max(self.right.width)
            .max(self.bottom.width)
            .max(self.left.width)
    }
}

#[derive(Clone, Debug)]
pub struct CachedBgImage {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
}

impl PartialEq for CachedBgImage {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FrameStyle {
    pub background: Option<Background>,
    pub background_image: Option<Arc<CachedBgImage>>,
    pub text_color: Option<Color>,
    pub borders: PerSideBorders,
    pub radius: Radius,
    pub outer_shadows: Vec<CssShadow>,
    pub inset_shadows: Vec<CssShadow>,
    pub padding: Option<Padding>,
    pub opacity: f32,
    pub snap: bool,
}

impl Default for FrameStyle {
    fn default() -> Self {
        Self {
            background: None,
            background_image: None,
            text_color: None,
            borders: PerSideBorders::default(),
            radius: Radius::from(0.0),
            outer_shadows: Vec::new(),
            inset_shadows: Vec::new(),
            padding: None,
            opacity: 1.0,
            snap: true,
        }
    }
}

impl FrameStyle {
    pub fn apply_css(
        &mut self,
        css: &ResolvedCssStyle,
        rounding_scale: f32,
        preserve_pill: bool,
    ) {
        let op = css.opacity.unwrap_or(1.0).clamp(0.0, 1.0);
        self.opacity = op;

        if let Some(ref grad) = css.background_gradient {
            self.background = Some(grad.to_iced_background(op));
        } else if let Some(c) = css.background_color {
            self.background = if c.a <= 0.001 {
                None
            } else {
                Some(Background::Color(with_alpha(c, op)))
            };
        }

        if let Some(ref path) = css.background_image_path {
            self.background_image = load_bg_image_cached(path);
        }

        if let Some(tc) = css.color {
            self.text_color = Some(with_alpha(tc, op));
        }

        if let Some(b) = css.border_top {
            self.borders.top = SideBorder {
                width: b.width,
                color: with_alpha(b.color, op),
            };
        }
        if let Some(b) = css.border_right {
            self.borders.right = SideBorder {
                width: b.width,
                color: with_alpha(b.color, op),
            };
        }
        if let Some(b) = css.border_bottom {
            self.borders.bottom = SideBorder {
                width: b.width,
                color: with_alpha(b.color, op),
            };
        }
        if let Some(b) = css.border_left {
            self.borders.left = SideBorder {
                width: b.width,
                color: with_alpha(b.color, op),
            };
        }

        if let Some(r) = css.border_radius {
            let scale_corner = |v: f32| -> f32 {
                if preserve_pill && v >= 900.0 {
                    v
                } else {
                    (v * rounding_scale).max(0.0)
                }
            };
            self.radius = Radius {
                top_left: scale_corner(r.top_left),
                top_right: scale_corner(r.top_right),
                bottom_right: scale_corner(r.bottom_right),
                bottom_left: scale_corner(r.bottom_left),
            };
        }

        if let Some(ref shadows) = css.shadows {
            self.outer_shadows.clear();
            self.inset_shadows.clear();
            for s in shadows {
                let mut sc = *s;
                sc.color = with_alpha(sc.color, op);
                if sc.inset {
                    self.inset_shadows.push(sc);
                } else {
                    self.outer_shadows.push(sc);
                }
            }
        }

        if let Some(pad) = css.padding {
            self.padding = Some(pad);
        }
    }

    pub fn effective_border(&self) -> Border {
        let mut w = 0.0_f32;
        let mut color = Color::TRANSPARENT;
        for side in [
            self.borders.top,
            self.borders.left,
            self.borders.bottom,
            self.borders.right,
        ] {
            if side.width > 0.0 && side.color.a > 0.001 {
                if side.width > w {
                    w = side.width;
                }
                if color == Color::TRANSPARENT {
                    color = side.color;
                }
            }
        }
        Border {
            color,
            width: w,
            radius: self.radius,
        }
    }

    pub fn effective_shadow(&self) -> Shadow {
        self.outer_shadows
            .first()
            .map(|s| Shadow {
                color: s.color,
                offset: Vector::new(s.offset_x, s.offset_y),
                blur_radius: s.blur,
            })
            .unwrap_or_default()
    }

    /// Splits a `FrameStyle` into `(base_surface, foreground_chrome)` so per-island
    /// shaders composite identically to GTK4:
    /// `base_surface (dark translucent fill + bg image + outer shadows)` ->
    /// `BackdropShader` -> `foreground_chrome (widgets + borders + inset shadows)` ->
    /// `OverlayShader`.
    pub fn split_for_shader_layers(&self) -> (Self, Self) {
        let base = Self {
            background: self.background.clone(),
            background_image: self.background_image.clone(),
            text_color: None,
            borders: PerSideBorders::default(),
            radius: self.radius,
            outer_shadows: self.outer_shadows.clone(),
            inset_shadows: Vec::new(),
            padding: None,
            opacity: self.opacity,
            snap: self.snap,
        };
        let chrome = Self {
            background: None,
            background_image: None,
            text_color: self.text_color,
            borders: self.borders,
            radius: self.radius,
            outer_shadows: Vec::new(),
            inset_shadows: self.inset_shadows.clone(),
            padding: self.padding,
            opacity: self.opacity,
            snap: self.snap,
        };
        (base, chrome)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveIndicatorEdge {
    Left,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActiveIndicator {
    pub edge: ActiveIndicatorEdge,
    pub color: Color,
    pub active: bool,
}

impl ActiveIndicator {
    pub fn left_pill(color: Color, active: bool) -> Self {
        Self {
            edge: ActiveIndicatorEdge::Left,
            color,
            active,
        }
    }

    pub fn bottom_pill(color: Color, active: bool) -> Self {
        Self {
            edge: ActiveIndicatorEdge::Bottom,
            color,
            active,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct FrameState {
    hovered: bool,
    pressed: bool,
    hover_progress: MotionValue,
    press_depth: MotionValue,
    indicator_progress: MotionValue,
}

impl FrameState {
    fn new(indicator_active: bool) -> Self {
        let ind = if indicator_active { 1.0 } else { 0.0 };
        Self {
            hovered: false,
            pressed: false,
            hover_progress: MotionValue::new(0.0, Duration::from_millis(90)),
            press_depth: MotionValue::new(0.0, Duration::from_millis(95)),
            indicator_progress: MotionValue::new(ind, Duration::from_millis(110)),
        }
    }
}

pub struct StyledFrame<'a, Message> {
    content: Element<'a, Message>,
    bg_image_el: Option<Element<'a, Message>>,
    style: FrameStyle,
    hover_style: Option<FrameStyle>,
    pressed_style: Option<FrameStyle>,
    active_indicator: Option<ActiveIndicator>,
    width: Length,
    height: Length,
    max_width: f32,
    max_height: f32,
    padding: Padding,
    horizontal_alignment: alignment::Horizontal,
    vertical_alignment: alignment::Vertical,
    clip: bool,
    on_press: Option<Message>,
}

impl<'a, Message: Clone + 'a> StyledFrame<'a, Message> {
    pub fn new(content: impl Into<Element<'a, Message>>) -> Self {
        Self {
            content: content.into(),
            bg_image_el: None,
            style: FrameStyle::default(),
            hover_style: None,
            pressed_style: None,
            active_indicator: None,
            width: Length::Shrink,
            height: Length::Shrink,
            max_width: f32::INFINITY,
            max_height: f32::INFINITY,
            padding: Padding::ZERO,
            horizontal_alignment: alignment::Horizontal::Left,
            vertical_alignment: alignment::Vertical::Top,
            clip: false,
            on_press: None,
        }
    }

    pub fn style(mut self, style: FrameStyle) -> Self {
        self.style = style;
        self.refresh_bg_image_el();
        self
    }

    pub fn hover_style(mut self, style: FrameStyle) -> Self {
        self.hover_style = Some(style);
        self
    }

    pub fn pressed_style(mut self, style: FrameStyle) -> Self {
        self.pressed_style = Some(style);
        self
    }

    pub fn active_indicator(mut self, indicator: ActiveIndicator) -> Self {
        self.active_indicator = Some(indicator);
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = width.into();
        self
    }

    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.height = height.into();
        self
    }

    pub fn max_width(mut self, max_width: f32) -> Self {
        self.max_width = max_width;
        self
    }

    pub fn max_height(mut self, max_height: f32) -> Self {
        self.max_height = max_height;
        self
    }

    pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
        self.padding = padding.into();
        self
    }

    pub fn align_x(mut self, align: impl Into<alignment::Horizontal>) -> Self {
        self.horizontal_alignment = align.into();
        self
    }

    pub fn align_y(mut self, align: impl Into<alignment::Vertical>) -> Self {
        self.vertical_alignment = align.into();
        self
    }

    pub fn center_x(self, width: impl Into<Length>) -> Self {
        self.width(width).align_x(alignment::Horizontal::Center)
    }

    pub fn center_y(self, height: impl Into<Length>) -> Self {
        self.height(height).align_y(alignment::Vertical::Center)
    }

    pub fn clip(mut self, clip: bool) -> Self {
        self.clip = clip;
        self
    }

    pub fn on_press(mut self, msg: Message) -> Self {
        self.on_press = Some(msg);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        if disabled {
            self.on_press = None;
            self.hover_style = None;
            self.pressed_style = None;
            self.style.opacity *= 0.45;
        }
        self
    }

    fn refresh_bg_image_el(&mut self) {
        self.bg_image_el = self.style.background_image.as_ref().map(|img| {
            viewport_guarded(
                iced::widget::shader(BgImageProgram {
                    image: img.clone(),
                    radius: self.style.radius,
                    opacity: self.style.opacity,
                    opacity_bits: None,
                    fit: ImageFit::Cover,
                })
                .width(Length::Fill)
                .height(Length::Fill),
            )
        });
    }

    fn active_style(&self, state: FrameState) -> &FrameStyle {
        if state.pressed {
            if let Some(ref ps) = self.pressed_style {
                return ps;
            }
        }
        if state.hovered {
            if let Some(ref hs) = self.hover_style {
                return hs;
            }
        }
        &self.style
    }

    fn resolve_draw_style(&self, _state: FrameState, hover_t: f32, press_t: f32) -> FrameStyle {
        let mut out = self.style.clone();
        if hover_t > 0.001 {
            if let Some(ref hs) = self.hover_style {
                out = lerp_frame_style(&out, hs, hover_t);
            }
        }
        if press_t > 0.001 {
            if let Some(ref ps) = self.pressed_style {
                out = lerp_frame_style(&out, ps, press_t);
            }
            if let Some(Background::Color(c)) = out.background {
                out.background = Some(Background::Color(darken_color(c, 0.10 * press_t)));
            }
            if !out.outer_shadows.is_empty() {
                for s in &mut out.outer_shadows {
                    *s = scale_shadow(*s, 1.0 - 0.30 * press_t, 1.0 - 0.55 * press_t);
                }
            }
            out.inset_shadows.push(CssShadow {
                inset: true,
                offset_x: 0.0,
                offset_y: 1.0,
                blur: 0.0,
                spread: 0.0,
                color: Color::from_rgba(0.0, 0.0, 0.0, 0.15 * press_t),
            });
        }
        out
    }

    fn effective_padding(&self, state: FrameState) -> Padding {
        self.active_style(state).padding.unwrap_or(self.padding)
    }
}

fn lerp_background(a: Option<&Background>, b: Option<&Background>, t: f32) -> Option<Background> {
    match (a, b) {
        (Some(Background::Color(ca)), Some(Background::Color(cb))) => {
            Some(Background::Color(lerp_color(*ca, *cb, t)))
        }
        (None, Some(Background::Color(cb))) => {
            Some(Background::Color(lerp_color(Color::TRANSPARENT, *cb, t)))
        }
        (Some(Background::Color(ca)), None) => {
            Some(Background::Color(lerp_color(*ca, Color::TRANSPARENT, t)))
        }
        (Some(ba), Some(bb)) => Some(if t >= 0.5 { bb.clone() } else { ba.clone() }),
        (None, Some(bb)) => (t >= 0.5).then(|| bb.clone()),
        (Some(ba), None) => (t < 0.5).then(|| ba.clone()),
        (None, None) => None,
    }
}

fn lerp_side_border(a: SideBorder, b: SideBorder, t: f32) -> SideBorder {
    SideBorder {
        width: a.width + (b.width - a.width) * t,
        color: lerp_color(a.color, b.color, t),
    }
}

fn lerp_frame_style(a: &FrameStyle, b: &FrameStyle, t: f32) -> FrameStyle {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.001 {
        return a.clone();
    }
    if t >= 0.999 {
        return b.clone();
    }
    let borders = PerSideBorders {
        top: lerp_side_border(a.borders.top, b.borders.top, t),
        right: lerp_side_border(a.borders.right, b.borders.right, t),
        bottom: lerp_side_border(a.borders.bottom, b.borders.bottom, t),
        left: lerp_side_border(a.borders.left, b.borders.left, t),
    };
    let text_color = match (a.text_color, b.text_color) {
        (Some(ca), Some(cb)) => Some(lerp_color(ca, cb, t)),
        (Some(c), None) | (None, Some(c)) => Some(c),
        (None, None) => None,
    };
    let radius = Radius {
        top_left: a.radius.top_left + (b.radius.top_left - a.radius.top_left) * t,
        top_right: a.radius.top_right + (b.radius.top_right - a.radius.top_right) * t,
        bottom_right: a.radius.bottom_right + (b.radius.bottom_right - a.radius.bottom_right) * t,
        bottom_left: a.radius.bottom_left + (b.radius.bottom_left - a.radius.bottom_left) * t,
    };
    let outer_shadows = if t >= 0.5 {
        b.outer_shadows.clone()
    } else {
        a.outer_shadows.clone()
    };
    let inset_shadows = if t >= 0.5 {
        b.inset_shadows.clone()
    } else {
        a.inset_shadows.clone()
    };
    FrameStyle {
        background: lerp_background(a.background.as_ref(), b.background.as_ref(), t),
        background_image: if t >= 0.5 {
            b.background_image.clone()
        } else {
            a.background_image.clone()
        },
        text_color,
        borders,
        radius,
        outer_shadows,
        inset_shadows,
        padding: if t >= 0.5 { b.padding } else { a.padding },
        opacity: a.opacity + (b.opacity - a.opacity) * t,
        snap: b.snap,
    }
}

fn apply_frame_opacity(style: &mut FrameStyle, op: f32) {
    let op = clamp_alpha(op);
    if let Some(ref mut bg) = style.background {
        match bg {
            Background::Color(c) => *c = scale_color_alpha(*c, op),
            Background::Gradient(Gradient::Linear(lin)) => {
                let mut next = *lin;
                for stop in next.stops.iter_mut().flatten() {
                    stop.color = scale_color_alpha(stop.color, op);
                }
                *bg = Background::Gradient(Gradient::Linear(next));
            }
        }
    }
    if let Some(ref mut tc) = style.text_color {
        *tc = scale_color_alpha(*tc, op);
    }
    style.borders.top.color = scale_color_alpha(style.borders.top.color, op);
    style.borders.right.color = scale_color_alpha(style.borders.right.color, op);
    style.borders.bottom.color = scale_color_alpha(style.borders.bottom.color, op);
    style.borders.left.color = scale_color_alpha(style.borders.left.color, op);
    for s in &mut style.outer_shadows {
        s.color = scale_color_alpha(s.color, op);
    }
    for s in &mut style.inset_shadows {
        s.color = scale_color_alpha(s.color, op);
    }
    style.opacity *= op;
}

fn draw_active_indicator(
    renderer: &mut iced::Renderer,
    bounds: Rectangle,
    ind: ActiveIndicator,
    t: f32,
    popup_op: f32,
    snap: bool,
) {
    use iced::advanced::Renderer as _;

    let col = scale_color_alpha(ind.color, t * popup_op);
    if col.a <= 0.002 {
        return;
    }
    let quad_bounds = match ind.edge {
        ActiveIndicatorEdge::Left => {
            let h = (bounds.height - 10.0).max(8.0) * (0.45 + 0.55 * t);
            let y = bounds.y + (bounds.height - h) * 0.5;
            Rectangle {
                x: bounds.x + 3.0,
                y,
                width: 3.0,
                height: h,
            }
        }
        ActiveIndicatorEdge::Bottom => {
            let w = (bounds.width - 14.0).max(10.0) * (0.45 + 0.55 * t);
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
            snap,
        },
        Background::Color(col),
    );
}

impl<'a, Message: Clone + 'a> Widget<Message, iced::Theme, iced::Renderer>
    for StyledFrame<'a, Message>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<FrameState>()
    }

    fn state(&self) -> tree::State {
        let ind_active = self.active_indicator.is_some_and(|i| i.active);
        tree::State::new(FrameState::new(ind_active))
    }

    fn children(&self) -> Vec<Tree> {
        let mut out = Vec::with_capacity(2);
        out.push(Tree::new(&self.content));
        if let Some(ref bg) = self.bg_image_el {
            out.push(Tree::new(bg));
        }
        out
    }

    fn diff(&self, tree: &mut Tree) {
        if let Some(ind) = self.active_indicator {
            let state = tree.state.downcast_mut::<FrameState>();
            let _ = state
                .indicator_progress
                .set_target(if ind.active { 1.0 } else { 0.0 });
        }
        if let Some(ref bg) = self.bg_image_el {
            tree.diff_children(&[&self.content, bg]);
        } else {
            tree.diff_children(std::slice::from_ref(&self.content));
        }
    }

    fn size(&self) -> Size<Length> {
        Size {
            width: self.width,
            height: self.height,
        }
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let state = *tree.state.downcast_ref::<FrameState>();
        let padding = self.effective_padding(state);
        let content_node = layout::positioned(
            &limits.max_width(self.max_width).max_height(self.max_height),
            self.width,
            self.height,
            padding,
            |inner_limits| {
                self.content.as_widget_mut().layout(
                    &mut tree.children[0],
                    renderer,
                    &inner_limits.loose(),
                )
            },
            |content, size| {
                content.align(
                    Alignment::from(self.horizontal_alignment),
                    Alignment::from(self.vertical_alignment),
                    size,
                )
            },
        );

        let total_size = content_node.size();
        if let (Some(bg), Some(bg_tree)) = (&mut self.bg_image_el, tree.children.get_mut(1)) {
            let bg_limits = layout::Limits::new(total_size, total_size);
            let bg_node = bg.as_widget_mut().layout(bg_tree, renderer, &bg_limits);
            let mut nodes = content_node.children().to_vec();
            nodes.push(bg_node);
            layout::Node::with_children(total_size, nodes)
        } else {
            content_node
        }
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        operation.container(None, layout.bounds());
        operation.traverse(&mut |operation| {
            if let Some(child_layout) = layout.children().next() {
                self.content.as_widget_mut().operate(
                    &mut tree.children[0],
                    child_layout,
                    renderer,
                    operation,
                );
            }
        });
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
            self.content.as_widget_mut().update(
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

        if shell.is_event_captured() {
            return;
        }

        let bounds = layout.bounds();
        let interactive =
            self.on_press.is_some() || self.hover_style.is_some() || self.pressed_style.is_some();
        let has_indicator = self.active_indicator.is_some();
        if !interactive && !has_indicator {
            return;
        }

        let state = tree.state.downcast_mut::<FrameState>();
        let prev_hovered = state.hovered;
        let prev_pressed = state.pressed;
        let mut needs_redraw = state.indicator_progress.needs_initial_redraw();

        if interactive {
            let over = cursor.is_over(bounds);
            state.hovered = over;

            match event {
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
                | Event::Touch(touch::Event::FingerPressed { .. }) => {
                    if self.on_press.is_some() && over {
                        state.pressed = true;
                        shell.capture_event();
                    }
                }
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
                | Event::Touch(touch::Event::FingerLifted { .. }) => {
                    if let Some(msg) = &self.on_press {
                        if state.pressed {
                            state.pressed = false;
                            if over {
                                shell.publish(msg.clone());
                            }
                            shell.capture_event();
                        }
                    }
                }
                Event::Touch(touch::Event::FingerLost { .. }) => {
                    state.pressed = false;
                }
                _ => {}
            }

            if state.hover_progress.set_target(if state.hovered { 1.0 } else { 0.0 }) {
                needs_redraw = true;
            }
            let press_target = if self.on_press.is_some() && state.pressed {
                1.0
            } else {
                0.0
            };
            if state.press_depth.set_target(press_target) {
                needs_redraw = true;
            }
        }

        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            let a = state.hover_progress.advance(*now);
            let b = state.press_depth.advance(*now);
            let c = state.indicator_progress.advance(*now);
            if a || b || c {
                needs_redraw = true;
            }
        }

        if state.hovered != prev_hovered || state.pressed != prev_pressed || needs_redraw {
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
        let child_interaction = layout
            .children()
            .next()
            .map(|child_layout| {
                self.content.as_widget().mouse_interaction(
                    &tree.children[0],
                    child_layout,
                    cursor,
                    viewport,
                    renderer,
                )
            })
            .unwrap_or_default();

        if child_interaction != mouse::Interaction::None {
            return child_interaction;
        }
        if self.on_press.is_some() && cursor.is_over(layout.bounds()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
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

        let bounds = layout.bounds();
        let Some(clipped_viewport) = bounds.intersection(viewport) else {
            return;
        };

        let state = *tree.state.downcast_ref::<FrameState>();
        let hover_t = clamp_alpha(state.hover_progress.value());
        let press_t = if self.on_press.is_some() {
            clamp_alpha(state.press_depth.value())
        } else {
            0.0
        };
        let popup_op = current_popup_opacity();

        let mut computed_style = self.resolve_draw_style(state, hover_t, press_t);
        if popup_op < 0.999 {
            apply_frame_opacity(&mut computed_style, popup_op);
        }
        let style = &computed_style;

        draw_frame_background_fill(renderer, style, bounds);

        if let (Some(bg), Some(bg_tree), Some(bg_layout)) = (
            &self.bg_image_el,
            tree.children.get(1),
            layout.children().nth(1),
        ) {
            bg.as_widget().draw(
                bg_tree,
                renderer,
                theme,
                renderer_style,
                bg_layout,
                cursor,
                &clipped_viewport,
            );
        }

        if let Some(child_layout) = layout.children().next() {
            let base_tc = style.text_color.unwrap_or(renderer_style.text_color);
            let child_style = renderer::Style {
                text_color: if popup_op < 0.999 {
                    scale_color_alpha(base_tc, popup_op)
                } else {
                    base_tc
                },
            };
            let child_vp = if self.clip {
                &clipped_viewport
            } else {
                viewport
            };
            if press_t > 0.001 {
                renderer.with_translation(Vector::new(0.0, 1.0 * press_t), |renderer| {
                    self.content.as_widget().draw(
                        &tree.children[0],
                        renderer,
                        theme,
                        &child_style,
                        child_layout,
                        cursor,
                        child_vp,
                    );
                });
            } else {
                self.content.as_widget().draw(
                    &tree.children[0],
                    renderer,
                    theme,
                    &child_style,
                    child_layout,
                    cursor,
                    child_vp,
                );
            }
        }

        // Draw borders and inset shadows above children so inner fills/dividers never step on outer rounded corners
        draw_frame_borders(renderer, style, bounds);
        draw_inset_shadows(renderer, style, bounds);

        if let Some(ind) = self.active_indicator {
            let t = clamp_alpha(state.indicator_progress.value());
            if t > 0.01 {
                draw_active_indicator(renderer, bounds, ind, t, popup_op, style.snap);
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
        let child_layout = layout.children().next()?;
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            child_layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, Message: Clone + 'a> From<StyledFrame<'a, Message>> for Element<'a, Message> {
    fn from(frame: StyledFrame<'a, Message>) -> Self {
        Element::new(frame)
    }
}

fn shared_uniform_border(b: &PerSideBorders) -> (f32, Color) {
    let visible = |s: SideBorder| s.width > 0.0 && s.color.a > 0.001;
    if !visible(b.top) && !visible(b.right) && !visible(b.bottom) && !visible(b.left) {
        return (0.0, Color::TRANSPARENT);
    }
    if b.is_uniform() {
        return (b.top.width, b.top.color);
    }
    if visible(b.top)
        && visible(b.right)
        && visible(b.bottom)
        && visible(b.left)
        && b.top.color == b.right.color
        && b.right.color == b.bottom.color
        && b.bottom.color == b.left.color
    {
        let min_w = b
            .top
            .width
            .min(b.right.width)
            .min(b.bottom.width)
            .min(b.left.width);
        return (min_w, b.top.color);
    }
    (0.0, Color::TRANSPARENT)
}

fn draw_frame_background_fill(
    renderer: &mut iced::Renderer,
    style: &FrameStyle,
    bounds: Rectangle,
) {
    use iced::advanced::Renderer as _;

    // Extra outer shadows beyond the primary quad shadow (or shadows with non-zero spread)
    for (idx, s) in style.outer_shadows.iter().enumerate() {
        if idx == 0 && s.spread.abs() < 0.01 {
            continue;
        }
        let sp = s.spread;
        let sb = Rectangle {
            x: bounds.x - sp,
            y: bounds.y - sp,
            width: (bounds.width + sp * 2.0).max(1.0),
            height: (bounds.height + sp * 2.0).max(1.0),
        };
        let r = Radius {
            top_left: (style.radius.top_left + sp).max(0.0),
            top_right: (style.radius.top_right + sp).max(0.0),
            bottom_right: (style.radius.bottom_right + sp).max(0.0),
            bottom_left: (style.radius.bottom_left + sp).max(0.0),
        };
        renderer.fill_quad(
            renderer::Quad {
                bounds: sb,
                border: Border {
                    radius: r,
                    ..Border::default()
                },
                shadow: Shadow {
                    color: s.color,
                    offset: Vector::new(s.offset_x, s.offset_y),
                    blur_radius: s.blur,
                },
                snap: style.snap,
            },
            Background::Color(Color::TRANSPARENT),
        );
    }

    let primary_shadow = style
        .outer_shadows
        .first()
        .filter(|s| s.spread.abs() < 0.01)
        .map(|s| Shadow {
            color: s.color,
            offset: Vector::new(s.offset_x, s.offset_y),
            blur_radius: s.blur,
        })
        .unwrap_or_default();

    if style.background.is_some() || primary_shadow.color.a > 0.0 {
        renderer.fill_quad(
            renderer::Quad {
                bounds,
                border: Border {
                    color: Color::TRANSPARENT,
                    width: 0.0,
                    radius: style.radius,
                },
                shadow: primary_shadow,
                snap: style.snap,
            },
            style
                .background
                .unwrap_or(Background::Color(Color::TRANSPARENT)),
        );
    }
}

fn draw_frame_borders(renderer: &mut iced::Renderer, style: &FrameStyle, bounds: Rectangle) {
    use iced::advanced::Renderer as _;

    let b = &style.borders;
    let is_vis = |s: SideBorder| s.width > 0.0 && s.color.a > 0.001;
    let vt = is_vis(b.top);
    let vr = is_vis(b.right);
    let vb = is_vis(b.bottom);
    let vl = is_vis(b.left);

    if !vt && !vr && !vb && !vl {
        return;
    }

    // Check if all visible sides share the same (width, color)
    let visible_sides = [b.top, b.right, b.bottom, b.left]
        .into_iter()
        .filter(|&s| is_vis(s))
        .collect::<Vec<_>>();
    let first = visible_sides[0];
    let all_visible_match = visible_sides
        .iter()
        .all(|s| (s.width - first.width).abs() < 0.01 && s.color == first.color);

    if all_visible_match {
        if vt && vr && vb && vl {
            renderer.fill_quad(
                renderer::Quad {
                    bounds,
                    border: Border {
                        color: first.color,
                        width: first.width,
                        radius: style.radius,
                    },
                    shadow: Shadow::default(),
                    snap: style.snap,
                },
                Background::Color(Color::TRANSPARENT),
            );
            return;
        }

        // Partial (e.g. 3-sided classic docked panel): expand absent sides outward by `w` and
        // clip strictly to `bounds` via `with_layer` so visible rounded corners render smoothly.
        let w = first.width;
        let expanded = Rectangle {
            x: if vl { bounds.x } else { bounds.x - w },
            y: if vt { bounds.y } else { bounds.y - w },
            width: bounds.width + if vl { 0.0 } else { w } + if vr { 0.0 } else { w },
            height: bounds.height + if vt { 0.0 } else { w } + if vb { 0.0 } else { w },
        };
        let eff_radius = Radius {
            top_left: if vt && vl { style.radius.top_left } else { 0.0 },
            top_right: if vt && vr { style.radius.top_right } else { 0.0 },
            bottom_right: if vb && vr { style.radius.bottom_right } else { 0.0 },
            bottom_left: if vb && vl { style.radius.bottom_left } else { 0.0 },
        };
        renderer.with_layer(bounds, |clipped| {
            clipped.fill_quad(
                renderer::Quad {
                    bounds: expanded,
                    border: Border {
                        color: first.color,
                        width: w,
                        radius: eff_radius,
                    },
                    shadow: Shadow::default(),
                    snap: style.snap,
                },
                Background::Color(Color::TRANSPARENT),
            );
        });
        return;
    }

    let (uni_w, uni_col) = shared_uniform_border(b);
    if uni_w > 0.0 {
        renderer.fill_quad(
            renderer::Quad {
                bounds,
                border: Border {
                    color: uni_col,
                    width: uni_w,
                    radius: style.radius,
                },
                shadow: Shadow::default(),
                snap: style.snap,
            },
            Background::Color(Color::TRANSPARENT),
        );
    }

    let trim = |r: f32| -> f32 {
        if r <= 2.5 {
            0.0
        } else {
            (r * 0.30).min(bounds.width * 0.25).min(bounds.height * 0.25)
        }
    };
    let tl_in = trim(style.radius.top_left);
    let tr_in = trim(style.radius.top_right);
    let br_in = trim(style.radius.bottom_right);
    let bl_in = trim(style.radius.bottom_left);

    let needs_side = |side: SideBorder| {
        side.width > 0.0 && side.color.a > 0.001 && (side.width != uni_w || side.color != uni_col)
    };

    if needs_side(b.top) {
        let w = (bounds.width - tl_in - tr_in).max(0.0);
        if w > 0.0 {
            renderer.fill_quad(
                renderer::Quad {
                    bounds: Rectangle {
                        x: bounds.x + tl_in,
                        y: bounds.y,
                        width: w,
                        height: b.top.width.min(bounds.height),
                    },
                    border: Border {
                        radius: Radius {
                            top_left: (style.radius.top_left * 0.4).min(b.top.width),
                            top_right: (style.radius.top_right * 0.4).min(b.top.width),
                            bottom_right: 0.0,
                            bottom_left: 0.0,
                        },
                        ..Border::default()
                    },
                    shadow: Shadow::default(),
                    snap: style.snap,
                },
                Background::Color(b.top.color),
            );
        }
    }

    if needs_side(b.bottom) {
        let h = b.bottom.width.min(bounds.height);
        let w = (bounds.width - bl_in - br_in).max(0.0);
        if w > 0.0 {
            renderer.fill_quad(
                renderer::Quad {
                    bounds: Rectangle {
                        x: bounds.x + bl_in,
                        y: bounds.y + bounds.height - h,
                        width: w,
                        height: h,
                    },
                    border: Border {
                        radius: Radius {
                            top_left: 0.0,
                            top_right: 0.0,
                            bottom_right: (style.radius.bottom_right * 0.4).min(h),
                            bottom_left: (style.radius.bottom_left * 0.4).min(h),
                        },
                        ..Border::default()
                    },
                    shadow: Shadow::default(),
                    snap: style.snap,
                },
                Background::Color(b.bottom.color),
            );
        }
    }

    if needs_side(b.left) {
        let w = b.left.width.min(bounds.width);
        let h = (bounds.height - tl_in - bl_in).max(0.0);
        if h > 0.0 {
            renderer.fill_quad(
                renderer::Quad {
                    bounds: Rectangle {
                        x: bounds.x,
                        y: bounds.y + tl_in,
                        width: w,
                        height: h,
                    },
                    border: Border::default(),
                    shadow: Shadow::default(),
                    snap: style.snap,
                },
                Background::Color(b.left.color),
            );
        }
    }

    if needs_side(b.right) {
        let w = b.right.width.min(bounds.width);
        let h = (bounds.height - tr_in - br_in).max(0.0);
        if h > 0.0 {
            renderer.fill_quad(
                renderer::Quad {
                    bounds: Rectangle {
                        x: bounds.x + bounds.width - w,
                        y: bounds.y + tr_in,
                        width: w,
                        height: h,
                    },
                    border: Border::default(),
                    shadow: Shadow::default(),
                    snap: style.snap,
                },
                Background::Color(b.right.color),
            );
        }
    }
}

fn draw_inset_shadows(renderer: &mut iced::Renderer, style: &FrameStyle, bounds: Rectangle) {
    use iced::advanced::Renderer as _;

    if style.inset_shadows.is_empty() {
        return;
    }

    let b = &style.borders;
    let inner = Rectangle {
        x: bounds.x + b.left.width,
        y: bounds.y + b.top.width,
        width: (bounds.width - b.left.width - b.right.width).max(0.0),
        height: (bounds.height - b.top.width - b.bottom.width).max(0.0),
    };
    if inner.width <= 0.5 || inner.height <= 0.5 {
        return;
    }

    let inner_radius = Radius {
        top_left: (style.radius.top_left - b.top.width.max(b.left.width)).max(0.0),
        top_right: (style.radius.top_right - b.top.width.max(b.right.width)).max(0.0),
        bottom_right: (style.radius.bottom_right - b.bottom.width.max(b.right.width)).max(0.0),
        bottom_left: (style.radius.bottom_left - b.bottom.width.max(b.left.width)).max(0.0),
    };

    for s in &style.inset_shadows {
        if s.color.a <= 0.001 {
            continue;
        }
        if s.offset_x.abs() < 0.01 && s.offset_y.abs() < 0.01 && s.spread > 0.0 {
            renderer.fill_quad(
                renderer::Quad {
                    bounds: inner,
                    border: Border {
                        color: s.color,
                        width: s.spread.min(inner.width * 0.5).min(inner.height * 0.5),
                        radius: inner_radius,
                    },
                    shadow: Shadow::default(),
                    snap: style.snap,
                },
                Background::Color(Color::TRANSPARENT),
            );
            continue;
        }

        let steps = if s.blur > 0.5 { 3 } else { 1 };
        let step_fade = [1.0_f32, 0.42, 0.16];
        let blur_band = (s.blur * 0.35).max(0.0);

        for step in 0..steps {
            let col = with_alpha(s.color, step_fade[step]);
            let inset_off = step as f32 * blur_band;

            if s.offset_y > 0.0 {
                let h = (s.offset_y + s.spread.max(0.0) + blur_band * 0.5)
                    .min(inner.height - inset_off);
                let (trim_l, trim_r) = if s.blur <= 0.5 && step == 0 {
                    (
                        (inner_radius.top_left * 0.45).min(inner.width * 0.25),
                        (inner_radius.top_right * 0.45).min(inner.width * 0.25),
                    )
                } else {
                    (0.0, 0.0)
                };
                let strip_w = (inner.width - trim_l - trim_r).max(0.0);
                if h > 0.0 && strip_w > 0.0 {
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle {
                                x: inner.x + trim_l,
                                y: inner.y + inset_off,
                                width: strip_w,
                                height: h,
                            },
                            border: Border::default(),
                            shadow: Shadow::default(),
                            snap: style.snap,
                        },
                        Background::Color(col),
                    );
                }
            } else if s.offset_y < 0.0 {
                let h = ((-s.offset_y) + s.spread.max(0.0) + blur_band * 0.5)
                    .min(inner.height - inset_off);
                let (trim_l, trim_r) = if s.blur <= 0.5 && step == 0 {
                    (
                        (inner_radius.bottom_left * 0.45).min(inner.width * 0.25),
                        (inner_radius.bottom_right * 0.45).min(inner.width * 0.25),
                    )
                } else {
                    (0.0, 0.0)
                };
                let strip_w = (inner.width - trim_l - trim_r).max(0.0);
                if h > 0.0 && strip_w > 0.0 {
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle {
                                x: inner.x + trim_l,
                                y: inner.y + inner.height - h - inset_off,
                                width: strip_w,
                                height: h,
                            },
                            border: Border::default(),
                            shadow: Shadow::default(),
                            snap: style.snap,
                        },
                        Background::Color(col),
                    );
                }
            }

            if s.offset_x > 0.0 {
                let w = (s.offset_x + s.spread.max(0.0) + blur_band * 0.5)
                    .min(inner.width - inset_off);
                if w > 0.0 {
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle {
                                x: inner.x + inset_off,
                                y: inner.y,
                                width: w,
                                height: inner.height,
                            },
                            border: Border::default(),
                            shadow: Shadow::default(),
                            snap: style.snap,
                        },
                        Background::Color(col),
                    );
                }
            } else if s.offset_x < 0.0 {
                let w = ((-s.offset_x) + s.spread.max(0.0) + blur_band * 0.5)
                    .min(inner.width - inset_off);
                if w > 0.0 {
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: Rectangle {
                                x: inner.x + inner.width - w - inset_off,
                                y: inner.y,
                                width: w,
                                height: inner.height,
                            },
                            border: Border::default(),
                            shadow: Shadow::default(),
                            snap: style.snap,
                        },
                        Background::Color(col),
                    );
                }
            }
        }
    }
}

// =============================================================================
// Cached Background Image Loader (pure-Rust BMP + optional ffmpeg pipe decode)
// =============================================================================

static NEXT_IMAGE_ID: AtomicU64 = AtomicU64::new(1);
static IMAGE_CACHE: OnceLock<Mutex<HashMap<(PathBuf, Option<SystemTime>), Option<Arc<CachedBgImage>>>>> =
    OnceLock::new();

pub fn make_cached_bg_image(width: u32, height: u32, rgba: Vec<u8>) -> Arc<CachedBgImage> {
    Arc::new(CachedBgImage {
        id: NEXT_IMAGE_ID.fetch_add(1, Ordering::Relaxed),
        width,
        height,
        rgba: Arc::new(rgba),
    })
}

pub fn load_bg_image_cached(path: &Path) -> Option<Arc<CachedBgImage>> {
    if !path.is_file() {
        return None;
    }
    let mtime = fs::metadata(path).ok().and_then(|m| m.modified().ok());
    let key = (path.to_path_buf(), mtime);
    let cache = IMAGE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(hit) = guard.get(&key) {
            return hit.clone();
        }
    }

    let decoded = decode_image_to_rgba(path).map(|(width, height, rgba)| {
        Arc::new(CachedBgImage {
            id: NEXT_IMAGE_ID.fetch_add(1, Ordering::Relaxed),
            width,
            height,
            rgba: Arc::new(rgba),
        })
    });

    if let Ok(mut guard) = cache.lock() {
        if guard.len() > 24 {
            guard.clear();
        }
        guard.insert(key, decoded.clone());
    }
    decoded
}

fn decode_image_to_rgba(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("bmp"))
    {
        if let Ok(bytes) = fs::read(path) {
            if let Some(decoded) = decode_bmp_rgba(&bytes) {
                return Some(decoded);
            }
        }
    }
    if crate::core::bin_exists("ffmpeg") {
        if let Ok(out) = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-i",
                &path.to_string_lossy(),
                "-frames:v",
                "1",
                "-f",
                "image2pipe",
                "-vcodec",
                "bmp",
                "-",
            ])
            .output()
        {
            if out.status.success() {
                return decode_bmp_rgba(&out.stdout);
            }
        }
    }
    None
}

fn decode_bmp_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.len() < 54 || &bytes[0..2] != b"BM" {
        return None;
    }
    let pixel_offset = u32::from_le_bytes(bytes[10..14].try_into().ok()?) as usize;
    let width_i = i32::from_le_bytes(bytes[18..22].try_into().ok()?);
    let height_i = i32::from_le_bytes(bytes[22..26].try_into().ok()?);
    let bpp = u16::from_le_bytes(bytes[28..30].try_into().ok()?);
    let compression = u32::from_le_bytes(bytes[30..34].try_into().ok()?);

    if width_i <= 0 || height_i == 0 || (compression != 0 && compression != 3) {
        return None;
    }
    if bpp != 24 && bpp != 32 {
        return None;
    }
    let width = width_i as u32;
    let top_down = height_i < 0;
    let height = height_i.unsigned_abs();
    if width > 8192 || height > 8192 {
        return None;
    }

    let bytes_pp = (bpp / 8) as usize;
    let row_stride = ((width as usize * bytes_pp) + 3) & !3;
    let needed = pixel_offset.checked_add(row_stride.checked_mul(height as usize)?)?;
    if bytes.len() < needed {
        return None;
    }

    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    for y in 0..height as usize {
        let src_row = if top_down { y } else { height as usize - 1 - y };
        let row_start = pixel_offset + src_row * row_stride;
        for x in 0..width as usize {
            let src = row_start + x * bytes_pp;
            let dst = (y * width as usize + x) * 4;
            rgba[dst] = bytes[src + 2];
            rgba[dst + 1] = bytes[src + 1];
            rgba[dst + 2] = bytes[src];
            rgba[dst + 3] = if bytes_pp == 4 { bytes[src + 3] } else { 255 };
        }
    }
    Some((width, height, rgba))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFit {
    Cover,
    Contain,
}

pub fn rgba_image<'a, M: 'a>(
    image: Arc<CachedBgImage>,
    width: f32,
    height: f32,
    radius: f32,
    fit: ImageFit,
) -> Element<'a, M> {
    viewport_guarded(
        iced::widget::shader(BgImageProgram {
            image,
            radius: Radius::from(radius),
            opacity: 1.0,
            opacity_bits: None,
            fit,
        })
        .width(Length::Fixed(width))
        .height(Length::Fixed(height)),
    )
}

pub fn rgba_image_dynamic_opacity<'a, M: 'a>(
    image: Arc<CachedBgImage>,
    width: Length,
    height: Length,
    radius: Radius,
    fit: ImageFit,
    opacity_bits: Arc<AtomicU32>,
) -> Element<'a, M> {
    viewport_guarded(
        iced::widget::shader(BgImageProgram {
            image,
            radius,
            opacity: 1.0,
            opacity_bits: Some(opacity_bits),
            fit,
        })
        .width(width)
        .height(height),
    )
}

/// Guards a custom `iced::widget::shader` child so `iced_wgpu` never invokes
/// `RenderPass::set_viewport` with out-of-bounds or negative coordinates during slide transitions.
pub struct ViewportGuarded<'a, Message> {
    inner: Element<'a, Message>,
}

pub fn viewport_guarded<'a, M: 'a>(inner: impl Into<Element<'a, M>>) -> Element<'a, M> {
    Element::new(ViewportGuarded {
        inner: inner.into(),
    })
}

/// Shrink-aware layered card widget that sizes `base`, `backdrop`, and optional `overlay`
/// layers to match `content`'s measured bounds while keeping `overlay` click-through.
pub struct ShaderLayeredCard<'a, Message> {
    content: Element<'a, Message>,
    base: Element<'a, Message>,
    backdrop: Element<'a, Message>,
    overlay: Option<Element<'a, Message>>,
    width: Length,
    height: Length,
}

pub fn shader_layered_card<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    base: impl Into<Element<'a, Message>>,
    backdrop: impl Into<Element<'a, Message>>,
    overlay: Option<Element<'a, Message>>,
    width: Length,
    height: Length,
) -> Element<'a, Message> {
    Element::new(ShaderLayeredCard {
        content: content.into(),
        base: base.into(),
        backdrop: backdrop.into(),
        overlay,
        width,
        height,
    })
}

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer>
    for ShaderLayeredCard<'a, Message>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::stateless()
    }

    fn state(&self) -> tree::State {
        tree::State::None
    }

    fn children(&self) -> Vec<Tree> {
        let mut out = Vec::with_capacity(4);
        out.push(Tree::new(&self.content));
        out.push(Tree::new(&self.base));
        out.push(Tree::new(&self.backdrop));
        if let Some(ref ov) = self.overlay {
            out.push(Tree::new(ov));
        }
        out
    }

    fn diff(&self, tree: &mut Tree) {
        if let Some(ref ov) = self.overlay {
            tree.diff_children(&[&self.content, &self.base, &self.backdrop, ov]);
        } else {
            tree.diff_children(&[&self.content, &self.base, &self.backdrop]);
        }
    }

    fn size(&self) -> Size<Length> {
        Size {
            width: self.width,
            height: self.height,
        }
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let content_limits = limits.width(self.width).height(self.height);
        let content_node =
            self.content
                .as_widget_mut()
                .layout(&mut tree.children[0], renderer, &content_limits);
        let total_size = content_node.size();
        let exact_limits = layout::Limits::new(total_size, total_size);
        let base_node =
            self.base
                .as_widget_mut()
                .layout(&mut tree.children[1], renderer, &exact_limits);
        let backdrop_node =
            self.backdrop
                .as_widget_mut()
                .layout(&mut tree.children[2], renderer, &exact_limits);
        let mut nodes = Vec::with_capacity(4);
        nodes.push(content_node);
        nodes.push(base_node);
        nodes.push(backdrop_node);
        if let (Some(ov), Some(ov_tree)) = (&mut self.overlay, tree.children.get_mut(3)) {
            nodes.push(ov.as_widget_mut().layout(ov_tree, renderer, &exact_limits));
        }
        layout::Node::with_children(total_size, nodes)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        if let Some(content_layout) = layout.children().next() {
            self.content.as_widget_mut().operate(
                &mut tree.children[0],
                content_layout,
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
        let mut layouts = layout.children();
        let content_layout = layouts.next();
        let _base_layout = layouts.next();
        let backdrop_layout = layouts.next();
        let overlay_layout = layouts.next();

        if let Some(cl) = content_layout {
            self.content.as_widget_mut().update(
                &mut tree.children[0],
                event,
                cl,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }
        if let (Some(bl), Some(bt)) = (backdrop_layout, tree.children.get_mut(2)) {
            self.backdrop.as_widget_mut().update(
                bt, event, bl, cursor, renderer, clipboard, shell, viewport,
            );
        }
        if let (Some(ov), Some(ol), Some(ot)) =
            (&mut self.overlay, overlay_layout, tree.children.get_mut(3))
        {
            ov.as_widget_mut().update(
                ot, event, ol, cursor, renderer, clipboard, shell, viewport,
            );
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
        if let Some(cl) = layout.children().next() {
            self.content
                .as_widget()
                .mouse_interaction(&tree.children[0], cl, cursor, viewport, renderer)
        } else {
            mouse::Interaction::default()
        }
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
        let mut layouts = layout.children();
        let Some(content_layout) = layouts.next() else {
            return;
        };
        let Some(base_layout) = layouts.next() else {
            return;
        };
        let Some(backdrop_layout) = layouts.next() else {
            return;
        };
        let overlay_layout = layouts.next();

        self.base.as_widget().draw(
            &tree.children[1],
            renderer,
            theme,
            renderer_style,
            base_layout,
            cursor,
            viewport,
        );
        self.backdrop.as_widget().draw(
            &tree.children[2],
            renderer,
            theme,
            renderer_style,
            backdrop_layout,
            cursor,
            viewport,
        );
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            renderer_style,
            content_layout,
            cursor,
            viewport,
        );
        if let (Some(ov), Some(ol), Some(ot)) =
            (&self.overlay, overlay_layout, tree.children.get(3))
        {
            ov.as_widget()
                .draw(ot, renderer, theme, renderer_style, ol, cursor, viewport);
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
        let cl = layout.children().next()?;
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            cl,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer> for ViewportGuarded<'a, Message> {
    fn tag(&self) -> tree::Tag {
        self.inner.as_widget().tag()
    }

    fn state(&self) -> tree::State {
        self.inner.as_widget().state()
    }

    fn children(&self) -> Vec<Tree> {
        self.inner.as_widget().children()
    }

    fn diff(&self, tree: &mut Tree) {
        self.inner.as_widget().diff(tree);
    }

    fn size(&self) -> Size<Length> {
        self.inner.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.inner.as_widget_mut().layout(tree, renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        self.inner
            .as_widget_mut()
            .operate(tree, layout, renderer, operation);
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
        self.inner.as_widget_mut().update(
            tree, event, layout, cursor, renderer, clipboard, shell, viewport,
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
        self.inner
            .as_widget()
            .mouse_interaction(tree, layout, cursor, viewport, renderer)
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
        let b = layout.bounds();
        if b.width >= 1.0
            && b.height >= 1.0
            && b.x >= 0.0
            && b.y >= 0.0
            && b.x >= viewport.x
            && b.y >= viewport.y
            && b.x + b.width <= viewport.x + viewport.width
            && b.y + b.height <= viewport.y + viewport.height
        {
            self.inner
                .as_widget()
                .draw(tree, renderer, theme, renderer_style, layout, cursor, viewport);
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
        self.inner
            .as_widget_mut()
            .overlay(tree, layout, renderer, viewport, translation)
    }
}

#[derive(Clone, Debug)]
struct BgImageProgram {
    image: Arc<CachedBgImage>,
    radius: Radius,
    opacity: f32,
    opacity_bits: Option<Arc<AtomicU32>>,
    fit: ImageFit,
}

impl<Message> Program<Message> for BgImageProgram {
    type State = ();
    type Primitive = BgImagePrimitive;

    fn draw(
        &self,
        _state: &Self::State,
        _cursor: iced::mouse::Cursor,
        bounds: Rectangle,
    ) -> Self::Primitive {
        let opacity = self
            .opacity_bits
            .as_ref()
            .map(|bits| clamp_alpha(f32::from_bits(bits.load(Ordering::Relaxed))))
            .unwrap_or(self.opacity);
        BgImagePrimitive {
            image: self.image.clone(),
            radius: self.radius,
            opacity,
            fit: self.fit,
            bounds_size: [bounds.width.max(1.0), bounds.height.max(1.0)],
        }
    }
}

#[derive(Debug)]
struct BgImagePrimitive {
    image: Arc<CachedBgImage>,
    radius: Radius,
    opacity: f32,
    fit: ImageFit,
    bounds_size: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct BgImageUniforms {
    bounds_size: [f32; 2],
    image_size: [f32; 2],
    radii: [f32; 4],
    opacity: f32,
    fit_mode: f32,
    _pad: [f32; 2],
}

const BG_IMAGE_WGSL: &str = r#"
struct Uniforms {
    bounds_size: vec2<f32>,
    image_size: vec2<f32>,
    radii: vec4<f32>,
    opacity: f32,
    fit_mode: f32,
    _pad1: f32,
    _pad2: f32,
};

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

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
    out.uv = vec2<f32>((x + 1.0) * 0.5, (1.0 - y) * 0.5);
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let b = max(u.bounds_size, vec2<f32>(1.0, 1.0));
    let im = max(u.image_size, vec2<f32>(1.0, 1.0));
    let b_aspect = b.x / b.y;
    let i_aspect = im.x / im.y;
    var uv = in.uv;
    if (u.fit_mode > 0.5) {
        if (b_aspect > i_aspect) {
            let s = b_aspect / i_aspect;
            uv.x = (uv.x - 0.5) * s + 0.5;
        } else {
            let s = i_aspect / b_aspect;
            uv.y = (uv.y - 0.5) * s + 0.5;
        }
    } else {
        if (b_aspect > i_aspect) {
            let s = i_aspect / b_aspect;
            uv.y = (uv.y - 0.5) * s + 0.5;
        } else {
            let s = b_aspect / i_aspect;
            uv.x = (uv.x - 0.5) * s + 0.5;
        }
    }
    let sample = textureSample(tex, samp, clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0)));
    let in_bounds = select(
        1.0,
        select(0.0, 1.0, uv.x >= 0.0 && uv.x <= 1.0 && uv.y >= 0.0 && uv.y <= 1.0),
        u.fit_mode > 0.5,
    );

    let p = (in.uv - 0.5) * b;
    let half_b = b * 0.5;
    // radii = [tl, tr, br, bl]
    let r_top = select(u.radii.x, u.radii.y, p.x > 0.0);
    let r_bot = select(u.radii.w, u.radii.z, p.x > 0.0);
    let r = min(select(r_top, r_bot, p.y > 0.0), min(half_b.x, half_b.y));
    let q = abs(p) - (half_b - vec2<f32>(r, r));
    let sdf = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
    let mask = 1.0 - smoothstep(-0.75, 0.75, sdf);

    let a = sample.a * u.opacity * mask * in_bounds;
    return vec4<f32>(sample.rgb * a, a);
}
"#;

const MAX_GPU_IMAGE_TEXTURES: usize = 384;

struct CachedTextureEntry {
    uniform_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

struct BgImagePipeline {
    bind_group_layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    textures: HashMap<u64, CachedTextureEntry>,
    order: VecDeque<u64>,
}

impl Pipeline for BgImagePipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lily-bg-image-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lily-bg-image-shader"),
            source: wgpu::ShaderSource::Wgsl(BG_IMAGE_WGSL.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lily-bg-image-layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("lily-bg-image-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("lily-bg-image-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        Self {
            bind_group_layout,
            pipeline,
            sampler,
            textures: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

/// Validates `width * height * 4` RGBA8 byte length and pads each row to `wgpu`'s
/// 256-byte `COPY_BYTES_PER_ROW_ALIGNMENT` so sub-64px textures never suffer stride corruption.
pub fn pad_rgba_rows_256(width: u32, height: u32, rgba: &[u8]) -> Option<(u32, Cow<'_, [u8]>)> {
    if width == 0 || height == 0 {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    let unpadded_bpr = w.checked_mul(4)?;
    let expected_len = unpadded_bpr.checked_mul(h)?;
    if rgba.len() != expected_len {
        return None;
    }
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
    let padded_bpr = unpadded_bpr.div_ceil(align) * align;
    if padded_bpr == unpadded_bpr {
        return Some((unpadded_bpr as u32, Cow::Borrowed(rgba)));
    }
    let mut out = vec![0u8; padded_bpr.checked_mul(h)?];
    for row in 0..h {
        let src = row * unpadded_bpr;
        let dst = row * padded_bpr;
        out[dst..dst + unpadded_bpr].copy_from_slice(&rgba[src..src + unpadded_bpr]);
    }
    Some((padded_bpr as u32, Cow::Owned(out)))
}

impl Primitive for BgImagePrimitive {
    type Pipeline = BgImagePipeline;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        if !pipeline.textures.contains_key(&self.image.id) {
            let Some((bytes_per_row, upload_bytes)) =
                pad_rgba_rows_256(self.image.width, self.image.height, &self.image.rgba)
            else {
                return;
            };
            while pipeline.textures.len() >= MAX_GPU_IMAGE_TEXTURES {
                if let Some(evict_id) = pipeline.order.pop_front() {
                    pipeline.textures.remove(&evict_id);
                } else {
                    break;
                }
            }
            let size = wgpu::Extent3d {
                width: self.image.width.max(1),
                height: self.image.height.max(1),
                depth_or_array_layers: 1,
            };
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("lily-bg-image-tex"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                upload_bytes.as_ref(),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(self.image.height),
                },
                size,
            );
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("lily-bg-image-uniforms"),
                size: std::mem::size_of::<BgImageUniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("lily-bg-image-bg"),
                layout: &pipeline.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: uniform_buffer.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&pipeline.sampler),
                    },
                ],
            });
            pipeline.order.push_back(self.image.id);
            pipeline.textures.insert(
                self.image.id,
                CachedTextureEntry {
                    uniform_buffer,
                    bind_group,
                },
            );
        }

        let scale = viewport.scale_factor();
        let u = BgImageUniforms {
            bounds_size: [
                (self.bounds_size[0] * scale).max(1.0),
                (self.bounds_size[1] * scale).max(1.0),
            ],
            image_size: [self.image.width as f32, self.image.height as f32],
            radii: [
                self.radius.top_left * scale,
                self.radius.top_right * scale,
                self.radius.bottom_right * scale,
                self.radius.bottom_left * scale,
            ],
            opacity: self.opacity,
            fit_mode: match self.fit {
                ImageFit::Cover => 0.0,
                ImageFit::Contain => 1.0,
            },
            _pad: [0.0; 2],
        };
        if let Some(entry) = pipeline.textures.get(&self.image.id) {
            queue.write_buffer(&entry.uniform_buffer, 0, bytemuck::bytes_of(&u));
        }
    }

    fn draw(&self, pipeline: &Self::Pipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        if let Some(entry) = pipeline.textures.get(&self.image.id) {
            render_pass.set_pipeline(&pipeline.pipeline);
            render_pass.set_bind_group(0, &entry.bind_group, &[]);
            render_pass.draw(0..3, 0..1);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pad_rgba_rows_validates_rgba8_and_aligns_strides() {
        // Reject RGB8 (3 bytes per pixel) buffer
        let rgb8 = vec![128u8; 36 * 36 * 3];
        assert!(pad_rgba_rows_256(36, 36, &rgb8).is_none());

        // 36x36 RGBA8 (144 bytes/row) -> padded to 256 bytes/row preserving row pixels
        let mut rgba36 = vec![0u8; 36 * 36 * 4];
        for row in 0..36usize {
            let off = row * 36 * 4;
            rgba36[off] = row as u8;
            rgba36[off + 3] = 255;
        }
        let (bpr36, padded36) = pad_rgba_rows_256(36, 36, &rgba36).expect("36x36 RGBA8 valid");
        assert_eq!(bpr36, 256);
        assert_eq!(padded36.len(), 256 * 36);
        for row in 0..36usize {
            assert_eq!(padded36[row * 256], row as u8);
            assert_eq!(padded36[row * 256 + 3], 255);
        }

        // 64x64 RGBA8 (256 bytes/row) -> zero-copy borrow
        let rgba64 = vec![42u8; 64 * 64 * 4];
        let (bpr64, padded64) = pad_rgba_rows_256(64, 64, &rgba64).expect("64x64 RGBA8 valid");
        assert_eq!(bpr64, 256);
        assert!(matches!(padded64, Cow::Borrowed(_)));
    }
}
