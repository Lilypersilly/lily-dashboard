#![allow(dead_code)]

//! Reusable monochrome `AnimatedChevron` widget using widget-local `MotionValue` state:
//! rotates smoothly `0.0°` (`▸`) <-> `90.0°` (`▾`) over `170ms` cubic ease-out,
//! inherits active text color or uses an explicit monochrome tint, scales crisply with
//! `tokens.fs(...)`, and stops requesting redraws (`0 Hz` idle) once settled.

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
use iced::window;
use iced::{Color, Element, Event, Length, Rectangle, Size, Transformation};

use crate::style::motion::{current_popup_opacity, scale_color_alpha, MotionValue};

pub const CHEVRON_DURATION: Duration = Duration::from_millis(170);
pub const CHEVRON_COLLAPSED_DEG: f32 = 0.0;
pub const CHEVRON_EXPANDED_DEG: f32 = 90.0;

#[inline]
pub fn clamp_angle_deg(deg: f32) -> f32 {
    if deg.is_finite() {
        deg.clamp(CHEVRON_COLLAPSED_DEG, CHEVRON_EXPANDED_DEG)
    } else {
        CHEVRON_COLLAPSED_DEG
    }
}

#[inline]
fn target_angle(expanded: bool) -> f32 {
    if expanded {
        CHEVRON_EXPANDED_DEG
    } else {
        CHEVRON_COLLAPSED_DEG
    }
}

#[inline]
fn hash_key<K: Hash>(key: K) -> u64 {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

/// Pure widget-local state for [`AnimatedChevron`], testable without a window or GPU surface.
#[derive(Clone, Copy, Debug)]
pub struct AnimatedChevronState {
    key: Option<u64>,
    expanded: bool,
    angle_deg: MotionValue,
}

impl AnimatedChevronState {
    pub fn new(key: Option<u64>, expanded: bool, duration: Duration) -> Self {
        Self {
            key,
            expanded,
            angle_deg: MotionValue::new(target_angle(expanded), duration),
        }
    }

    #[inline]
    pub fn angle_deg(&self) -> f32 {
        clamp_angle_deg(self.angle_deg.value())
    }

    #[inline]
    pub fn expanded(&self) -> bool {
        self.expanded
    }

    #[inline]
    pub fn is_animating(&self) -> bool {
        self.angle_deg.is_animating()
    }

    #[inline]
    pub fn needs_initial_redraw(&self) -> bool {
        self.angle_deg.needs_initial_redraw()
    }

    /// Reconciles widget-local state against the latest `key` and `expanded` flag.
    /// Returns `true` if a new rotation transition started.
    pub fn reconcile(&mut self, key: Option<u64>, expanded: bool, duration: Duration) -> bool {
        self.angle_deg.set_duration(duration);

        if self.key != key {
            self.key = key;
            self.expanded = expanded;
            self.angle_deg.snap(target_angle(expanded));
            return false;
        }

        self.expanded = expanded;
        self.angle_deg.set_target(target_angle(expanded))
    }

    pub fn advance(&mut self, now: Instant) -> bool {
        self.angle_deg.advance(now)
    }

    pub fn advance_dt(&mut self, dt_secs: f32) -> bool {
        self.angle_deg.advance_dt(dt_secs)
    }
}

fn build_chevron_mesh(
    bounds: Rectangle,
    glyph_size: f32,
    angle_deg: f32,
    color: Color,
    clip_bounds: Rectangle,
) -> Option<Mesh> {
    let r = glyph_size.min(bounds.width).min(bounds.height).max(0.0) * 0.34;
    if r <= 0.25 || color.a <= 0.002 {
        return None;
    }

    let cx = bounds.x + bounds.width * 0.5;
    let cy = bounds.y + bounds.height * 0.5;
    let rad = clamp_angle_deg(angle_deg).to_radians();
    let (sin_a, cos_a) = rad.sin_cos();
    let packed = gfx_color::pack(color);

    let local = [(0.92 * r, 0.0), (-0.56 * r, -0.88 * r), (-0.56 * r, 0.88 * r)];
    let vertices = local
        .into_iter()
        .map(|(lx, ly)| {
            let rx = lx * cos_a - ly * sin_a;
            let ry = lx * sin_a + ly * cos_a;
            SolidVertex2D {
                position: [cx + rx, cy + ry],
                color: packed,
            }
        })
        .collect();

    Some(Mesh::Solid {
        buffers: Indexed {
            vertices,
            indices: vec![0, 1, 2],
        },
        transformation: Transformation::IDENTITY,
        clip_bounds,
    })
}

/// Crisp monochrome vector chevron (`0°` collapsed `▸` <-> `90°` expanded `▾`).
pub struct AnimatedChevron {
    expanded: bool,
    key: Option<u64>,
    size: f32,
    width: Option<Length>,
    height: Option<Length>,
    color: Option<Color>,
    duration: Duration,
}

pub fn animated_chevron(expanded: bool) -> AnimatedChevron {
    AnimatedChevron {
        expanded,
        key: None,
        size: 12.0,
        width: None,
        height: None,
        color: None,
        duration: CHEVRON_DURATION,
    }
}

impl AnimatedChevron {
    pub fn key<K: Hash>(mut self, key: K) -> Self {
        self.key = Some(hash_key(key));
        self
    }

    pub fn key_u64(mut self, key: u64) -> Self {
        self.key = Some(key);
        self
    }

    pub fn size(mut self, size: f32) -> Self {
        self.size = size.max(1.0);
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = Some(width.into());
        self
    }

    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.height = Some(height.into());
        self
    }

    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    pub fn duration(mut self, duration: Duration) -> Self {
        self.duration = duration;
        self
    }
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for AnimatedChevron {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<AnimatedChevronState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(AnimatedChevronState::new(
            self.key,
            self.expanded,
            self.duration,
        ))
    }

    fn diff(&self, tree: &mut Tree) {
        let st = tree.state.downcast_mut::<AnimatedChevronState>();
        st.reconcile(self.key, self.expanded, self.duration);
    }

    fn size(&self) -> Size<Length> {
        Size::new(
            self.width.unwrap_or(Length::Fixed(self.size)),
            self.height.unwrap_or(Length::Fixed(self.size)),
        )
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let w = self.width.unwrap_or(Length::Fixed(self.size));
        let h = self.height.unwrap_or(Length::Fixed(self.size));
        layout::atomic(limits, w, h)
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
        let st = tree.state.downcast_mut::<AnimatedChevronState>();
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
        _theme: &iced::Theme,
        renderer_style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let Some(clipped) = bounds.intersection(viewport) else {
            return;
        };

        let st = *tree.state.downcast_ref::<AnimatedChevronState>();
        let color = match self.color {
            Some(c) => scale_color_alpha(c, current_popup_opacity()),
            None => renderer_style.text_color,
        };
        if let Some(mesh) = build_chevron_mesh(bounds, self.size, st.angle_deg(), color, clipped) {
            renderer.draw_mesh(mesh);
        }
    }
}

impl<'a, Message: 'a> From<AnimatedChevron> for Element<'a, Message> {
    fn from(chevron: AnimatedChevron) -> Self {
        Element::new(chevron)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chevron_angle_interpolates_clamps_and_settles_to_zero_idle() {
        assert_eq!(clamp_angle_deg(-10.0), 0.0);
        assert_eq!(clamp_angle_deg(135.0), 90.0);
        assert_eq!(clamp_angle_deg(f32::NAN), 0.0);
        assert_eq!(clamp_angle_deg(f32::INFINITY), 0.0);
        assert_eq!(clamp_angle_deg(45.0), 45.0);

        let mut st = AnimatedChevronState::new(Some(1), false, CHEVRON_DURATION);
        assert_eq!(st.angle_deg(), 0.0);
        assert!(!st.expanded());
        assert!(!st.is_animating());
        assert!(!st.advance(Instant::now()));

        // Expanding triggers 0.0 -> 90.0 rotation over 170ms cubic ease-out.
        assert!(st.reconcile(Some(1), true, CHEVRON_DURATION));
        assert!(st.expanded());
        assert!(st.is_animating());
        assert!(st.needs_initial_redraw());
        assert_eq!(st.angle_deg(), 0.0);

        let t0 = Instant::now();
        assert!(st.advance(t0));
        assert_eq!(st.angle_deg(), 0.0);

        // Step <=50ms per frame (matching MotionValue::advance dt cap).
        let t1 = t0 + Duration::from_millis(45);
        assert!(st.advance(t1));
        let t2 = t1 + Duration::from_millis(40);
        assert!(st.advance(t2));
        // Around 85ms / 170ms = 0.50 progress, cubic ease-out is well above midpoint (> 45°).
        assert!(st.angle_deg() > 45.0 && st.angle_deg() < 90.0);

        let t3 = t2 + Duration::from_millis(45);
        assert!(st.advance(t3));
        let t4 = t3 + Duration::from_millis(45);
        assert!(!st.advance(t4));
        assert!(!st.is_animating());
        assert_eq!(st.angle_deg(), 90.0);
        assert!(!st.advance(t4 + Duration::from_millis(16)));

        // Collapsing reverses 90.0 -> 0.0 and returns to 0 Hz idle.
        assert!(st.reconcile(Some(1), false, CHEVRON_DURATION));
        assert!(!st.expanded());
        assert!(st.is_animating());

        let mut t = t4;
        assert!(st.advance(t));
        for _ in 0..5 {
            t += Duration::from_millis(40);
            let _ = st.advance(t);
        }
        assert!(!st.is_animating());
        assert_eq!(st.angle_deg(), 0.0);
        assert!(!st.advance(t + Duration::from_millis(16)));
    }

    #[test]
    fn chevron_slot_recycle_snaps_without_spurious_rotation() {
        let mut st = AnimatedChevronState::new(Some(10), false, CHEVRON_DURATION);
        assert_eq!(st.angle_deg(), 0.0);

        assert!(!st.reconcile(Some(11), true, CHEVRON_DURATION));
        assert_eq!(st.angle_deg(), 90.0);
        assert!(!st.is_animating());
        assert!(!st.needs_initial_redraw());

        assert!(!st.reconcile(Some(12), false, CHEVRON_DURATION));
        assert_eq!(st.angle_deg(), 0.0);
        assert!(!st.is_animating());
    }
}
