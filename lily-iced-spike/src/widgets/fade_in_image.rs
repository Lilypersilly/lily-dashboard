#![allow(dead_code)]

//! Reusable `FadeInImage` wrapper around `CachedBgImage` / `BgImageProgram` using
//! widget-local `MotionValue` state: fades `0.0 -> 1.0` over ~120ms ease-out when a
//! decoded image replaces a placeholder, starts at `1.0` immediately when already cached,
//! and stops requesting redraws (`0 Hz` idle) once settled.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::overlay;
use iced::advanced::renderer;
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::widget::Operation;
use iced::advanced::{Clipboard, Shell, Widget};
use iced::border::Radius;
use iced::window;
use iced::{Element, Event, Length, Rectangle, Size, Vector};

use crate::style::frame::{rgba_image_dynamic_opacity, CachedBgImage, ImageFit};
use crate::style::motion::{clamp_alpha, current_popup_opacity, MotionValue};

pub const FADE_IN_DURATION: Duration = Duration::from_millis(120);

#[inline]
fn hash_key<K: Hash>(key: K) -> u64 {
    let mut h = DefaultHasher::new();
    key.hash(&mut h);
    h.finish()
}

/// Pure widget-local state for [`FadeInImage`], testable without a window or GPU surface.
#[derive(Clone, Copy, Debug)]
pub struct FadeInState {
    source_key: Option<u64>,
    has_image: bool,
    loaded_id: Option<u64>,
    opacity: MotionValue,
}

impl FadeInState {
    pub fn new(source_key: Option<u64>, image_id: Option<u64>, duration: Duration) -> Self {
        let has_image = image_id.is_some();
        let initial = if has_image { 1.0 } else { 0.0 };
        Self {
            source_key,
            has_image,
            loaded_id: image_id,
            opacity: MotionValue::new(initial, duration),
        }
    }

    #[inline]
    pub fn opacity(&self) -> f32 {
        clamp_alpha(self.opacity.value())
    }

    #[inline]
    pub fn is_animating(&self) -> bool {
        self.opacity.is_animating()
    }

    #[inline]
    pub fn needs_initial_redraw(&self) -> bool {
        self.opacity.needs_initial_redraw()
    }

    /// Reconciles widget-local state against the latest `source_key` and `image_id`.
    /// Returns `true` if a new fade-in transition started.
    pub fn reconcile(
        &mut self,
        source_key: Option<u64>,
        image_id: Option<u64>,
        duration: Duration,
    ) -> bool {
        self.opacity.set_duration(duration);

        // Slot recycled to a different item: snap immediately (cached -> 1.0, missing -> 0.0).
        if self.source_key != source_key {
            self.source_key = source_key;
            self.has_image = image_id.is_some();
            self.loaded_id = image_id;
            self.opacity.snap(if self.has_image { 1.0 } else { 0.0 });
            return false;
        }

        match (self.has_image, image_id) {
            (false, Some(id)) => {
                self.has_image = true;
                self.loaded_id = Some(id);
                self.opacity = MotionValue::starting_from(0.0, 1.0, duration);
                self.opacity.is_animating()
            }
            (true, None) => {
                self.has_image = false;
                self.loaded_id = None;
                self.opacity.snap(0.0);
                false
            }
            (true, Some(id)) => {
                // Keep existing opacity (settled 1.0 stays 1.0; active fade continues).
                self.loaded_id = Some(id);
                false
            }
            (false, None) => false,
        }
    }

    pub fn advance(&mut self, now: Instant) -> bool {
        self.opacity.advance(now)
    }

    pub fn advance_dt(&mut self, dt_secs: f32) -> bool {
        self.opacity.advance_dt(dt_secs)
    }
}

/// Builder for a rounded raster image that crossfades from `placeholder` when decoded asynchronously.
pub struct FadeInImage<'a, Message> {
    image: Option<Arc<CachedBgImage>>,
    placeholder: Element<'a, Message>,
    source_key: Option<u64>,
    width: Length,
    height: Length,
    radius: Radius,
    fit: ImageFit,
    duration: Duration,
}

pub fn fade_in_image<'a, Message: 'a>(
    image: Option<Arc<CachedBgImage>>,
    placeholder: impl Into<Element<'a, Message>>,
) -> FadeInImage<'a, Message> {
    FadeInImage {
        image,
        placeholder: placeholder.into(),
        source_key: None,
        width: Length::Shrink,
        height: Length::Shrink,
        radius: Radius::from(0.0),
        fit: ImageFit::Cover,
        duration: FADE_IN_DURATION,
    }
}

impl<'a, Message: 'a> FadeInImage<'a, Message> {
    pub fn key<K: Hash>(mut self, key: K) -> Self {
        self.source_key = Some(hash_key(key));
        self
    }

    pub fn key_u64(mut self, key: u64) -> Self {
        self.source_key = Some(key);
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

    pub fn radius(mut self, radius: impl Into<Radius>) -> Self {
        self.radius = radius.into();
        self
    }

    pub fn fit(mut self, fit: ImageFit) -> Self {
        self.fit = fit;
        self
    }

    pub fn duration(mut self, duration: Duration) -> Self {
        self.duration = duration;
        self
    }
}

struct FadeInImageWidget<'a, Message> {
    placeholder: Element<'a, Message>,
    image_el: Option<Element<'a, Message>>,
    image_id: Option<u64>,
    source_key: Option<u64>,
    opacity_bits: Arc<AtomicU32>,
    width: Length,
    height: Length,
    duration: Duration,
}

impl<'a, Message: 'a> From<FadeInImage<'a, Message>> for Element<'a, Message> {
    fn from(builder: FadeInImage<'a, Message>) -> Self {
        let image_id = builder.image.as_ref().map(|img| img.id);
        let initial_op = if image_id.is_some() { 1.0_f32 } else { 0.0_f32 };
        let opacity_bits = Arc::new(AtomicU32::new(initial_op.to_bits()));
        let image_el = builder.image.map(|img| {
            rgba_image_dynamic_opacity(
                img,
                Length::Fill,
                Length::Fill,
                builder.radius,
                builder.fit,
                Arc::clone(&opacity_bits),
            )
        });
        Element::new(FadeInImageWidget {
            placeholder: builder.placeholder,
            image_el,
            image_id,
            source_key: builder.source_key,
            opacity_bits,
            width: builder.width,
            height: builder.height,
            duration: builder.duration,
        })
    }
}

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer>
    for FadeInImageWidget<'a, Message>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<FadeInState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(FadeInState::new(
            self.source_key,
            self.image_id,
            self.duration,
        ))
    }

    fn children(&self) -> Vec<Tree> {
        let mut out = Vec::with_capacity(2);
        out.push(Tree::new(&self.placeholder));
        if let Some(ref img_el) = self.image_el {
            out.push(Tree::new(img_el));
        }
        out
    }

    fn diff(&self, tree: &mut Tree) {
        let st = tree.state.downcast_mut::<FadeInState>();
        st.reconcile(self.source_key, self.image_id, self.duration);
        if let Some(ref img_el) = self.image_el {
            tree.diff_children(&[&self.placeholder, img_el]);
        } else {
            tree.diff_children(std::slice::from_ref(&self.placeholder));
        }
    }

    fn size(&self) -> Size<Length> {
        Size::new(self.width, self.height)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let child_limits = limits.width(self.width).height(self.height);
        let placeholder_node = self.placeholder.as_widget_mut().layout(
            &mut tree.children[0],
            renderer,
            &child_limits,
        );
        let total_size = child_limits.resolve(self.width, self.height, placeholder_node.size());
        let mut children = Vec::with_capacity(2);
        children.push(placeholder_node);
        if let (Some(img_el), Some(img_tree)) = (&mut self.image_el, tree.children.get_mut(1)) {
            let exact = layout::Limits::new(total_size, total_size);
            children.push(img_el.as_widget_mut().layout(img_tree, renderer, &exact));
        }
        layout::Node::with_children(total_size, children)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        if let Some(child_layout) = layout.children().next() {
            self.placeholder.as_widget_mut().operate(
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
            self.placeholder.as_widget_mut().update(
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
        if let (Some(img_el), Some(img_tree), Some(img_layout)) = (
            &mut self.image_el,
            tree.children.get_mut(1),
            layout.children().nth(1),
        ) {
            img_el.as_widget_mut().update(
                img_tree, event, img_layout, cursor, renderer, clipboard, shell, viewport,
            );
        }

        let st = tree.state.downcast_mut::<FadeInState>();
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
        if let Some(child_layout) = layout.children().next() {
            self.placeholder.as_widget().mouse_interaction(
                &tree.children[0],
                child_layout,
                cursor,
                viewport,
                renderer,
            )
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
        let st = *tree.state.downcast_ref::<FadeInState>();
        let opacity = clamp_alpha(st.opacity());

        if self.image_el.is_none() || opacity < 0.999 {
            if let Some(child_layout) = layout.children().next() {
                self.placeholder.as_widget().draw(
                    &tree.children[0],
                    renderer,
                    theme,
                    renderer_style,
                    child_layout,
                    cursor,
                    viewport,
                );
            }
        }

        if let (Some(img_el), Some(img_tree), Some(img_layout)) = (
            &self.image_el,
            tree.children.get(1),
            layout.children().nth(1),
        ) {
            let effective_op = clamp_alpha(opacity * current_popup_opacity());
            self.opacity_bits
                .store(effective_op.to_bits(), Ordering::Relaxed);
            if effective_op > 0.001 {
                img_el.as_widget().draw(
                    img_tree,
                    renderer,
                    theme,
                    renderer_style,
                    img_layout,
                    cursor,
                    viewport,
                );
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
        self.placeholder.as_widget_mut().overlay(
            &mut tree.children[0],
            child_layout,
            renderer,
            viewport,
            translation,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_to_loaded_ramps_and_settles_to_zero_idle() {
        let mut st = FadeInState::new(Some(42), None, FADE_IN_DURATION);
        assert_eq!(st.opacity(), 0.0);
        assert!(!st.is_animating());

        // Async image decode completes for the same key -> starts 0.0 -> 1.0 fade.
        assert!(st.reconcile(Some(42), Some(1001), FADE_IN_DURATION));
        assert!(st.is_animating());
        assert!(st.needs_initial_redraw());
        assert_eq!(st.opacity(), 0.0);

        let t0 = Instant::now();
        assert!(st.advance(t0));
        assert_eq!(st.opacity(), 0.0);

        let t1 = t0 + Duration::from_millis(50);
        assert!(st.advance(t1));
        assert!(st.opacity() > 0.5 && st.opacity() < 1.0);

        // Advance past 120ms total (advance caps dt at 50ms per frame).
        let t2 = t1 + Duration::from_millis(50);
        assert!(st.advance(t2));
        let t3 = t2 + Duration::from_millis(25);
        assert!(!st.advance(t3));
        assert!(!st.is_animating());
        assert_eq!(st.opacity(), 1.0);

        // Once settled, further ticks and unrelated reconciles stay at 0 Hz idle without re-fading.
        assert!(!st.advance(t3 + Duration::from_millis(16)));
        assert!(!st.reconcile(Some(42), Some(1001), FADE_IN_DURATION));
        assert_eq!(st.opacity(), 1.0);
        assert!(!st.is_animating());
    }

    #[test]
    fn already_loaded_starts_settled_and_slot_recycle_snaps() {
        // Cached image on initial build starts at 1.0 with zero animation.
        let mut st = FadeInState::new(Some(7), Some(99), FADE_IN_DURATION);
        assert_eq!(st.opacity(), 1.0);
        assert!(!st.is_animating());
        assert!(!st.needs_initial_redraw());
        assert!(!st.advance(Instant::now()));

        // Recycling the slot to a different cached item snaps immediately to 1.0.
        assert!(!st.reconcile(Some(8), Some(100), FADE_IN_DURATION));
        assert_eq!(st.opacity(), 1.0);
        assert!(!st.is_animating());

        // Recycling to an uncached item snaps to 0.0 (placeholder), then fades when it loads.
        assert!(!st.reconcile(Some(9), None, FADE_IN_DURATION));
        assert_eq!(st.opacity(), 0.0);
        assert!(!st.is_animating());

        assert!(st.reconcile(Some(9), Some(101), FADE_IN_DURATION));
        assert!(st.is_animating());
    }
}
