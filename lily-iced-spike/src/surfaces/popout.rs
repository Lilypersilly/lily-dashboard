#![allow(dead_code)]

//! Shared reusable geometry, drag math, visibility state machine, persistence,
//! and monochrome header widgets (`PopoutDragHandle`, `popout_pin_btn`) for
//! movable & pinnable pop-out surfaces (`StandaloneTabPopout`, `media_popout`, `stickies`).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use iced::advanced::layout as iced_layout;
use iced::advanced::mouse;
use iced::advanced::overlay;
use iced::advanced::renderer;
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::widget::Operation;
use iced::advanced::{Clipboard, Shell, Widget};
use iced::window;
use iced::{Element, Event, Length, Point, Rectangle, Size, Vector};
use iced_exwlshell::reexport::Margin;
use serde::{Deserialize, Serialize};

use crate::core::lily_config_dir;
use crate::core::storage::ModuleStorage;
use crate::style::motion::{clamp_alpha, scale_color_alpha, with_popup_opacity, MotionValue};
use crate::style::StyleTokens;
use crate::widgets::{animated_pin_button, AnimatedPinButton};

/// Clamps `(x, y)` so a window of size `(win_w, win_h)` stays wholly inside `(monitor_w, monitor_h)`.
pub fn clamp_to_monitor(
    x: i32,
    y: i32,
    win_w: i32,
    win_h: i32,
    monitor_w: i32,
    monitor_h: i32,
) -> (i32, i32) {
    let max_x = (monitor_w.max(1) - win_w.max(1)).max(0);
    let max_y = (monitor_h.max(1) - win_h.max(1)).max(0);
    (x.clamp(0, max_x), y.clamp(0, max_y))
}

/// Computes a centered `(x, y)` position clamped within the active monitor bounds.
pub fn default_centered_pos(
    monitor_w: i32,
    monitor_h: i32,
    win_w: i32,
    win_h: i32,
) -> (i32, i32) {
    clamp_to_monitor(
        (monitor_w - win_w) / 2,
        (monitor_h - win_h) / 2,
        win_w,
        win_h,
        monitor_w,
        monitor_h,
    )
}

/// Computes a bottom-right `(x, y)` position with `(margin_right, margin_bottom)` inset, clamped to monitor.
pub fn default_bottom_right_pos(
    monitor_w: i32,
    monitor_h: i32,
    win_w: i32,
    win_h: i32,
    margin_right: i32,
    margin_bottom: i32,
) -> (i32, i32) {
    clamp_to_monitor(
        monitor_w - win_w - margin_right,
        monitor_h - win_h - margin_bottom,
        win_w,
        win_h,
        monitor_w,
        monitor_h,
    )
}

/// Converts `(x, y)` into `Anchor::Top | Anchor::Left` Wayland layer-shell margins.
pub fn top_left_margin(x: i32, y: i32) -> Margin {
    Margin {
        top: y.max(0),
        right: 0,
        bottom: 0,
        left: x.max(0),
    }
}

/// Fast (~50us) direct query to Hyprland's IPC socket for global cursor position.
/// Works identically under Hyprlua and classic Hyprland, avoiding surface-local
/// coordinate feedback loops when moving or resizing layer-shell windows.
pub fn hypr_cursor_pos() -> Option<(i32, i32)> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/1000".to_string());
    let sock_path = format!("{}/hypr/{}/.socket.sock", runtime, sig);
    let mut stream = UnixStream::connect(&sock_path).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
    stream.write_all(b"cursorpos").ok()?;
    let mut out = String::new();
    stream.read_to_string(&mut out).ok()?;
    let (xs, ys) = out.trim().split_once(',')?;
    let x = xs.trim().parse::<i32>().ok()?;
    let y = ys.trim().parse::<i32>().ok()?;
    Some((x, y))
}

/// Dashboard-coupled visibility state machine for pop-out windows.
///
/// Effective visibility is `user_open && (pinned || dashboard_open)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PopoutVisibility {
    #[serde(default)]
    pub user_open: bool,
    #[serde(default)]
    pub pinned: bool,
}

impl PopoutVisibility {
    pub const fn new(user_open: bool, pinned: bool) -> Self {
        Self { user_open, pinned }
    }

    pub const fn is_visible(self, dashboard_open: bool) -> bool {
        self.user_open && (self.pinned || dashboard_open)
    }

    pub fn open(&mut self) {
        self.user_open = true;
    }

    pub fn close_explicit(&mut self) {
        self.user_open = false;
    }

    pub fn toggle_pinned(&mut self) -> bool {
        self.pinned = !self.pinned;
        self.pinned
    }
}

/// Active Wayland drag state for a pop-out window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PopoutDragState {
    pub start_pos: (i32, i32),
    pub grab_offset: Point,
    pub start_global_cursor: Option<(i32, i32)>,
}

impl PopoutDragState {
    pub fn begin(
        start_pos: (i32, i32),
        grab_offset: Point,
        start_global_cursor: Option<(i32, i32)>,
    ) -> Self {
        Self {
            start_pos,
            grab_offset,
            start_global_cursor,
        }
    }

    /// Computes the next clamped `(x, y)` margin without feedback loops.
    ///
    /// When Hyprland's global cursor socket is available, tracks `start_pos + (global - start_global)`.
    /// Otherwise (non-Hyprland Wayland or tests), applies `delta = cursor_pos - grab_offset` to
    /// `current_pos` only when the event originated on the dragged surface itself, because
    /// updating `Margin::Top | Left` shifts the surface under the stationary pointer so the next
    /// surface-local `cursor_pos` naturally returns near `grab_offset`.
    pub fn step(
        &self,
        current_pos: (i32, i32),
        win_size: (i32, i32),
        monitor_bounds: (i32, i32),
        same_window: bool,
        cursor_pos: Point,
        current_global_cursor: Option<(i32, i32)>,
    ) -> (i32, i32) {
        let (raw_x, raw_y) =
            if let (Some((gx0, gy0)), Some((gx, gy))) = (self.start_global_cursor, current_global_cursor)
            {
                (self.start_pos.0 + (gx - gx0), self.start_pos.1 + (gy - gy0))
            } else if same_window {
                let dx = (cursor_pos.x - self.grab_offset.x).round() as i32;
                let dy = (cursor_pos.y - self.grab_offset.y).round() as i32;
                (current_pos.0 + dx, current_pos.1 + dy)
            } else {
                current_pos
            };
        clamp_to_monitor(
            raw_x,
            raw_y,
            win_size.0,
            win_size.1,
            monitor_bounds.0,
            monitor_bounds.1,
        )
    }
}

/// Persisted position + pinned state for a named pop-out window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedPopoutEntry {
    #[serde(default)]
    pub pos: Option<(i32, i32)>,
    #[serde(default)]
    pub pinned: bool,
}

/// Combined reusable state for a movable, pinnable pop-out window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PopoutWindowState {
    pub visibility: PopoutVisibility,
    pub pos: Option<(i32, i32)>,
    pub drag: Option<PopoutDragState>,
}

impl PopoutWindowState {
    pub fn new(user_open: bool, pinned: bool) -> Self {
        Self {
            visibility: PopoutVisibility::new(user_open, pinned),
            pos: None,
            drag: None,
        }
    }

    pub fn is_visible(&self, dashboard_open: bool) -> bool {
        self.visibility.is_visible(dashboard_open)
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn resolved_pos(
        &self,
        default_pos: (i32, i32),
        win_size: (i32, i32),
        monitor_bounds: (i32, i32),
    ) -> (i32, i32) {
        let (x, y) = self.pos.unwrap_or(default_pos);
        clamp_to_monitor(x, y, win_size.0, win_size.1, monitor_bounds.0, monitor_bounds.1)
    }

    pub fn clamp_saved_pos(&mut self, win_size: (i32, i32), monitor_bounds: (i32, i32)) -> bool {
        let Some((x, y)) = self.pos else {
            return false;
        };
        let clamped = clamp_to_monitor(x, y, win_size.0, win_size.1, monitor_bounds.0, monitor_bounds.1);
        if clamped != (x, y) {
            self.pos = Some(clamped);
            true
        } else {
            false
        }
    }

    pub fn start_drag(
        &mut self,
        current_pos: (i32, i32),
        grab_offset: Point,
        global_cursor: Option<(i32, i32)>,
    ) {
        self.pos = Some(current_pos);
        self.drag = Some(PopoutDragState::begin(current_pos, grab_offset, global_cursor));
    }

    pub fn update_drag(
        &mut self,
        win_size: (i32, i32),
        monitor_bounds: (i32, i32),
        same_window: bool,
        cursor_pos: Point,
        global_cursor: Option<(i32, i32)>,
    ) -> Option<(i32, i32)> {
        let drag = self.drag?;
        let cur = self.pos.unwrap_or(drag.start_pos);
        let next = drag.step(
            cur,
            win_size,
            monitor_bounds,
            same_window,
            cursor_pos,
            global_cursor,
        );
        if next != cur {
            self.pos = Some(next);
            Some(next)
        } else {
            None
        }
    }

    pub fn end_drag(&mut self) -> bool {
        self.drag.take().is_some()
    }

    pub fn toggle_pinned(&mut self) -> bool {
        self.visibility.toggle_pinned()
    }

    pub fn to_persisted(&self) -> PersistedPopoutEntry {
        PersistedPopoutEntry {
            pos: self.pos,
            pinned: self.visibility.pinned,
        }
    }

    pub fn apply_persisted(&mut self, entry: &PersistedPopoutEntry) {
        self.pos = entry.pos;
        self.visibility.pinned = entry.pinned;
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PopoutsDiskState {
    #[serde(default)]
    pub entries: HashMap<String, PersistedPopoutEntry>,
}

/// Debounced atomic persistence (`~/.config/lily-dashboard/popouts.json`) for pop-out positions and pins.
#[derive(Clone, Debug)]
pub struct PopoutStore {
    storage: ModuleStorage,
    data: PopoutsDiskState,
}

impl Default for PopoutStore {
    fn default() -> Self {
        Self::load()
    }
}

impl PopoutStore {
    pub fn load() -> Self {
        Self::at_path(lily_config_dir().join("popouts.json"))
    }

    pub fn at_path(path: PathBuf) -> Self {
        let storage = ModuleStorage::at_path(path, false);
        let data = storage.load::<PopoutsDiskState>().unwrap_or_default();
        Self { storage, data }
    }

    pub fn get(&self, key: &str) -> Option<&PersistedPopoutEntry> {
        self.data.entries.get(key)
    }

    pub fn save_entry(&mut self, key: impl Into<String>, entry: PersistedPopoutEntry) {
        let key = key.into();
        if self.data.entries.get(&key) == Some(&entry) {
            return;
        }
        self.data.entries.insert(key, entry);
        self.storage.save(&self.data);
    }

    pub fn save_immediate(&self) {
        self.storage.save_immediate(&self.data);
    }

    pub fn flush(&self) {
        self.storage.flush();
    }
}

/// Transparent wrapper widget that turns an empty header/title bar region into a left-click
/// drag handle without intercepting clicks already handled by nested buttons or controls.
pub struct PopoutDragHandle<'a, Message> {
    content: Element<'a, Message>,
    dragging: bool,
    on_start: Box<dyn Fn(Point) -> Message + 'a>,
}

impl<'a, Message: 'a> PopoutDragHandle<'a, Message> {
    pub fn new(
        content: impl Into<Element<'a, Message>>,
        dragging: bool,
        on_start: impl Fn(Point) -> Message + 'a,
    ) -> Self {
        Self {
            content: content.into(),
            dragging,
            on_start: Box::new(on_start),
        }
    }
}

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer> for PopoutDragHandle<'a, Message> {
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

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &iced_layout::Limits,
    ) -> iced_layout::Node {
        let child_node =
            self.content
                .as_widget_mut()
                .layout(&mut tree.children[0], renderer, limits);
        let size = child_node.size();
        iced_layout::Node::with_children(size, vec![child_node])
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: iced_layout::Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        if let Some(child_layout) = layout.children().next() {
            self.content.as_widget_mut().operate(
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
        layout: iced_layout::Layout<'_>,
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
        if let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event {
            if let Some(pos) = cursor.position() {
                if layout.bounds().contains(pos) {
                    shell.publish((self.on_start)(pos));
                    shell.capture_event();
                }
            }
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if self.dragging {
            return mouse::Interaction::Grabbing;
        }
        if let Some(child_layout) = layout.children().next() {
            let child_ix = self.content.as_widget().mouse_interaction(
                &tree.children[0],
                child_layout,
                cursor,
                viewport,
                renderer,
            );
            if child_ix != mouse::Interaction::None {
                return child_ix;
            }
        }
        if cursor.is_over(layout.bounds()) {
            mouse::Interaction::Grab
        } else {
            mouse::Interaction::None
        }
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
        if let Some(child_layout) = layout.children().next() {
            self.content.as_widget().draw(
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

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: iced_layout::Layout<'b>,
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

impl<'a, Message: 'a> From<PopoutDragHandle<'a, Message>> for Element<'a, Message> {
    fn from(h: PopoutDragHandle<'a, Message>) -> Self {
        Element::new(h)
    }
}

/// Wraps a header/title element in a non-intrusive left-click drag handle.
pub fn popout_drag_handle<'a, M: 'a>(
    content: impl Into<Element<'a, M>>,
    dragging: bool,
    on_start: impl Fn(Point) -> M + 'a,
) -> Element<'a, M> {
    PopoutDragHandle::new(content, dragging, on_start).into()
}

/// Duration of the unpinned pop-out hide/restore fade & vertical settle transition.
pub const POPOUT_FADE_DURATION: Duration = Duration::from_millis(100);
/// Subtle vertical settle offset (px) during pop-out hide/restore transitions.
pub const POPOUT_SETTLE_OFFSET_Y: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopoutFadePhase {
    Hidden,
    Showing,
    Visible,
    Hiding,
}

/// Pure, `0 Hz` idle state machine for unpinned pop-out hide/restore fade + settle transitions.
#[derive(Clone, Copy, Debug)]
pub struct PopoutFadeTransition {
    phase: PopoutFadePhase,
    opacity: MotionValue,
}

impl Default for PopoutFadeTransition {
    fn default() -> Self {
        Self::hidden()
    }
}

impl PopoutFadeTransition {
    pub fn visible() -> Self {
        Self {
            phase: PopoutFadePhase::Visible,
            opacity: MotionValue::new(1.0, POPOUT_FADE_DURATION),
        }
    }

    pub fn hidden() -> Self {
        Self {
            phase: PopoutFadePhase::Hidden,
            opacity: MotionValue::new(0.0, POPOUT_FADE_DURATION),
        }
    }

    #[inline]
    pub fn phase(&self) -> PopoutFadePhase {
        self.phase
    }

    #[inline]
    pub fn opacity(&self) -> f32 {
        clamp_alpha(self.opacity.value())
    }

    #[inline]
    pub fn offset_y(&self) -> f32 {
        POPOUT_SETTLE_OFFSET_Y * (1.0 - self.opacity())
    }

    #[inline]
    pub fn is_animating(&self) -> bool {
        self.opacity.is_animating()
    }

    #[inline]
    pub fn is_hiding(&self) -> bool {
        self.phase == PopoutFadePhase::Hiding
    }

    #[inline]
    pub fn is_hidden(&self) -> bool {
        self.phase == PopoutFadePhase::Hidden
    }

    #[inline]
    pub fn should_have_surface(&self) -> bool {
        self.phase != PopoutFadePhase::Hidden
    }

    #[inline]
    pub fn input_region_active(&self) -> bool {
        matches!(self.phase, PopoutFadePhase::Showing | PopoutFadePhase::Visible)
    }

    pub fn snap_visible(&mut self) {
        self.phase = PopoutFadePhase::Visible;
        self.opacity.set_duration(POPOUT_FADE_DURATION);
        self.opacity.snap(1.0);
    }

    pub fn snap_hidden(&mut self) {
        self.phase = PopoutFadePhase::Hidden;
        self.opacity.set_duration(POPOUT_FADE_DURATION);
        self.opacity.snap(0.0);
    }

    /// Starts or reverses into a restore fade-in (or snaps to visible if `!animate`).
    pub fn begin_show(&mut self, animate: bool) {
        if !animate {
            self.snap_visible();
            return;
        }
        match self.phase {
            PopoutFadePhase::Visible | PopoutFadePhase::Showing => {}
            PopoutFadePhase::Hidden => {
                self.phase = PopoutFadePhase::Showing;
                self.opacity = MotionValue::starting_from(0.0, 1.0, POPOUT_FADE_DURATION);
            }
            PopoutFadePhase::Hiding => {
                self.phase = PopoutFadePhase::Showing;
                self.opacity.set_duration(POPOUT_FADE_DURATION);
                let _ = self.opacity.set_target(1.0);
            }
        }
    }

    /// Starts a hide fade-out. Returns `true` if the surface should unmap immediately
    /// (e.g. `!animate` or opacity already at `0.0`).
    pub fn begin_hide(&mut self, animate: bool) -> bool {
        if !animate {
            self.snap_hidden();
            return true;
        }
        match self.phase {
            PopoutFadePhase::Hidden | PopoutFadePhase::Hiding => false,
            PopoutFadePhase::Visible | PopoutFadePhase::Showing => {
                if self.opacity() <= 0.001 {
                    self.snap_hidden();
                    true
                } else {
                    self.phase = PopoutFadePhase::Hiding;
                    self.opacity.set_duration(POPOUT_FADE_DURATION);
                    let _ = self.opacity.set_target(0.0);
                    false
                }
            }
        }
    }

    /// Advances the fade using `now`. Returns `true` ONLY on the tick where `Hiding` reaches
    /// `0.0` and settles into `Hidden` (signalling the caller to unmap the surface).
    pub fn advance(&mut self, now: Instant) -> bool {
        if !self.is_animating() {
            return match self.phase {
                PopoutFadePhase::Showing => {
                    self.phase = PopoutFadePhase::Visible;
                    false
                }
                PopoutFadePhase::Hiding => {
                    self.phase = PopoutFadePhase::Hidden;
                    true
                }
                PopoutFadePhase::Hidden | PopoutFadePhase::Visible => false,
            };
        }
        let still = self.opacity.advance(now);
        if !still {
            match self.phase {
                PopoutFadePhase::Showing => {
                    self.phase = PopoutFadePhase::Visible;
                    false
                }
                PopoutFadePhase::Hiding => {
                    self.phase = PopoutFadePhase::Hidden;
                    true
                }
                PopoutFadePhase::Hidden | PopoutFadePhase::Visible => false,
            }
        } else {
            false
        }
    }

    /// Deterministic delta-time advance (for unit tests). Returns `true` when `Hiding -> Hidden`.
    pub fn advance_dt(&mut self, dt_secs: f32) -> bool {
        if !self.is_animating() {
            return match self.phase {
                PopoutFadePhase::Showing => {
                    self.phase = PopoutFadePhase::Visible;
                    false
                }
                PopoutFadePhase::Hiding => {
                    self.phase = PopoutFadePhase::Hidden;
                    true
                }
                PopoutFadePhase::Hidden | PopoutFadePhase::Visible => false,
            };
        }
        let still = self.opacity.advance_dt(dt_secs);
        if !still {
            match self.phase {
                PopoutFadePhase::Showing => {
                    self.phase = PopoutFadePhase::Visible;
                    false
                }
                PopoutFadePhase::Hiding => {
                    self.phase = PopoutFadePhase::Hidden;
                    true
                }
                PopoutFadePhase::Hidden | PopoutFadePhase::Visible => false,
            }
        } else {
            false
        }
    }
}

/// Stateless wrapper applying `PopoutFadeTransition` opacity + vertical settle (`~4px`)
/// and suppressing interactive events while hiding.
pub struct PopoutFadeFrame<'a, Message> {
    opacity: f32,
    offset_y: f32,
    interactive: bool,
    content: Element<'a, Message>,
}

impl<'a, Message: 'a> PopoutFadeFrame<'a, Message> {
    pub fn new(
        opacity: f32,
        offset_y: f32,
        interactive: bool,
        content: impl Into<Element<'a, Message>>,
    ) -> Self {
        Self {
            opacity: clamp_alpha(opacity),
            offset_y: if offset_y.is_finite() { offset_y } else { 0.0 },
            interactive,
            content: content.into(),
        }
    }
}

pub fn popout_fade_frame<'a, M: 'a>(
    opacity: f32,
    offset_y: f32,
    interactive: bool,
    content: impl Into<Element<'a, M>>,
) -> Element<'a, M> {
    PopoutFadeFrame::new(opacity, offset_y, interactive, content).into()
}

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer> for PopoutFadeFrame<'a, Message> {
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

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &iced_layout::Limits,
    ) -> iced_layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: iced_layout::Layout<'_>,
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
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        if !self.interactive && !matches!(event, Event::Window(window::Event::RedrawRequested(_))) {
            return;
        }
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
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if !self.interactive {
            return mouse::Interaction::None;
        }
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
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        let op = clamp_alpha(self.opacity);
        if op <= 0.001 {
            return;
        }
        if op < 0.999 || self.offset_y.abs() > 0.01 {
            let child_style = renderer::Style {
                text_color: scale_color_alpha(renderer_style.text_color, op),
            };
            renderer.with_translation(Vector::new(0.0, self.offset_y), |renderer| {
                with_popup_opacity(op, || {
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
        layout: iced_layout::Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        if !self.interactive {
            return None;
        }
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, Message: 'a> From<PopoutFadeFrame<'a, Message>> for Element<'a, Message> {
    fn from(frame: PopoutFadeFrame<'a, Message>) -> Self {
        Element::new(frame)
    }
}

/// Compact tactile monochrome pin toggle button for pop-out window headers.
///
/// Uses [`AnimatedPinButton`] (`120ms` ease-out accent tint crossfade + pushpin orientation)
/// at strict `0 Hz` idle once settled.
pub fn popout_pin_btn<M: Clone>(
    tokens: &StyleTokens,
    pinned: bool,
    on_press: M,
) -> AnimatedPinButton<M> {
    animated_pin_button(tokens, pinned, on_press)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn visibility_state_machine_pinned_unpinned_and_explicit_close() {
        // Unpinned pop-out follows dashboard open/close
        let mut unpinned = PopoutVisibility::new(true, false);
        assert!(unpinned.is_visible(true));
        assert!(!unpinned.is_visible(false)); // hides on dashboard close
        assert!(unpinned.is_visible(true)); // restores on dashboard reopen

        // Pinning keeps it visible across dashboard close
        assert!(unpinned.toggle_pinned());
        assert!(unpinned.is_visible(false));
        assert!(unpinned.is_visible(true));

        // Unpinning while dashboard closed hides it immediately
        assert!(!unpinned.toggle_pinned());
        assert!(!unpinned.is_visible(false));
        assert!(unpinned.is_visible(true));

        // Explicit close keeps it closed even when dashboard reopens (pinned or unpinned)
        unpinned.toggle_pinned();
        unpinned.close_explicit();
        assert!(!unpinned.is_visible(false));
        assert!(!unpinned.is_visible(true));

        // Explicit reopen restores visibility
        unpinned.open();
        assert!(unpinned.is_visible(false));
        assert!(unpinned.is_visible(true));
    }

    #[test]
    fn drag_position_clamps_within_active_monitor_bounds() {
        assert_eq!(clamp_to_monitor(-40, -15, 300, 200, 1920, 1080), (0, 0));
        assert_eq!(
            clamp_to_monitor(1800, 1000, 300, 200, 1920, 1080),
            (1620, 880)
        );
        // Oversized window collapses cleanly to (0, 0) without panicking
        assert_eq!(clamp_to_monitor(50, 50, 2200, 1400, 1920, 1080), (0, 0));

        // Surface-local delta math applies delta = cursor_pos - grab_offset cleanly & clamps
        let mut st = PopoutWindowState::new(true, false);
        st.start_drag((100, 100), Point::new(40.0, 12.0), None);
        // Pointer moves +150, +80 relative to grab_offset inside same surface
        let moved = st.update_drag(
            (400, 300),
            (1920, 1080),
            true,
            Point::new(190.0, 92.0),
            None,
        );
        assert_eq!(moved, Some((250, 180)));
        assert_eq!(st.pos, Some((250, 180)));

        // Foreign window motion without global cursor is ignored
        let ignored = st.update_drag(
            (400, 300),
            (1920, 1080),
            false,
            Point::new(900.0, 900.0),
            None,
        );
        assert_eq!(ignored, None);

        // Extreme positive delta clamps at monitor edge (1920 - 400, 1080 - 300)
        let clamped = st.update_drag(
            (400, 300),
            (1920, 1080),
            true,
            Point::new(3000.0, 2000.0),
            None,
        );
        assert_eq!(clamped, Some((1520, 780)));

        // Global cursor path computes start_pos + (global - start_global)
        st.start_drag((200, 120), Point::new(10.0, 10.0), Some((500, 300)));
        let global_moved = st.update_drag(
            (400, 300),
            (1920, 1080),
            false,
            Point::ORIGIN,
            Some((650, 250)),
        );
        assert_eq!(global_moved, Some((350, 70)));
        assert!(st.end_drag());
        assert!(!st.is_dragging());
    }

    #[test]
    fn popout_store_roundtrips_position_and_pinned_state() {
        let uniq = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("lily-popouts-{}.json", uniq));
        let _ = std::fs::remove_file(&path);

        let mut store = PopoutStore::at_path(path.clone());
        store.save_entry(
            "tab:music",
            PersistedPopoutEntry {
                pos: Some((320, 140)),
                pinned: true,
            },
        );
        store.save_immediate();

        let reloaded = PopoutStore::at_path(path.clone());
        assert_eq!(
            reloaded.get("tab:music"),
            Some(&PersistedPopoutEntry {
                pos: Some((320, 140)),
                pinned: true,
            })
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn popout_fade_lifecycle_hide_restore_mid_cancel_and_zero_idle() {
        let mut fade = PopoutFadeTransition::hidden();
        assert_eq!(fade.phase(), PopoutFadePhase::Hidden);
        assert_eq!(fade.opacity(), 0.0);
        assert!(!fade.should_have_surface());
        assert!(!fade.input_region_active());
        assert!(!fade.is_animating());

        // Restore fade: 0.0 -> 1.0 over 100ms, settling to Visible + 0 Hz idle
        fade.begin_show(true);
        assert_eq!(fade.phase(), PopoutFadePhase::Showing);
        assert!(fade.should_have_surface());
        assert!(fade.input_region_active());
        assert!(fade.is_animating());

        let t0 = Instant::now();
        assert!(!fade.advance(t0));
        let t1 = t0 + Duration::from_millis(45);
        assert!(!fade.advance(t1));
        assert!(fade.opacity() > 0.4 && fade.opacity() < 1.0);
        assert!(fade.offset_y() > 0.0 && fade.offset_y() < POPOUT_SETTLE_OFFSET_Y);

        let t2 = t1 + Duration::from_millis(40);
        assert!(!fade.advance(t2));
        let t3 = t2 + Duration::from_millis(25);
        assert!(!fade.advance(t3));
        assert_eq!(fade.phase(), PopoutFadePhase::Visible);
        assert_eq!(fade.opacity(), 1.0);
        assert_eq!(fade.offset_y(), 0.0);
        assert!(!fade.is_animating());
        assert!(!fade.advance(t3 + Duration::from_millis(16)));

        // Hide fade: 1.0 -> 0.0 over 100ms, disabling input region immediately & signalling unmap at 0.0
        assert!(!fade.begin_hide(true));
        assert_eq!(fade.phase(), PopoutFadePhase::Hiding);
        assert!(fade.is_hiding());
        assert!(!fade.input_region_active());
        assert!(fade.is_animating());

        let th0 = t3;
        assert!(!fade.advance(th0));
        let th1 = th0 + Duration::from_millis(40);
        assert!(!fade.advance(th1));
        assert!(fade.opacity() > 0.0 && fade.opacity() < 0.7);
        assert!(fade.offset_y() > 0.0 && fade.offset_y() < POPOUT_SETTLE_OFFSET_Y);

        // Mid-hide restore reverses cleanly from current opacity back to Visible without unmapping
        fade.begin_show(true);
        assert_eq!(fade.phase(), PopoutFadePhase::Showing);
        assert!(fade.input_region_active());
        let mut tr = th1;
        assert!(!fade.advance(tr));
        for _ in 0..4 {
            tr += Duration::from_millis(35);
            assert!(!fade.advance(tr));
        }
        assert_eq!(fade.phase(), PopoutFadePhase::Visible);
        assert_eq!(fade.opacity(), 1.0);
        assert!(!fade.is_animating());

        // Full hide settles to Hidden + returns true once to unmap, then 0 Hz idle
        assert!(!fade.begin_hide(true));
        let mut th = tr;
        assert!(!fade.advance(th));
        let mut unmapped = false;
        for _ in 0..4 {
            th += Duration::from_millis(35);
            if fade.advance(th) {
                unmapped = true;
                break;
            }
        }
        assert!(unmapped);
        assert_eq!(fade.phase(), PopoutFadePhase::Hidden);
        assert_eq!(fade.opacity(), 0.0);
        assert!(!fade.should_have_surface());
        assert!(!fade.is_animating());
        assert!(!fade.advance(th + Duration::from_millis(16)));
    }
}
