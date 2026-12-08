#![allow(dead_code)]

//! Shared reusable geometry, drag math, visibility state machine, persistence,
//! and monochrome header widgets (`PopoutDragHandle`, `popout_pin_btn`) for
//! movable & pinnable pop-out surfaces (`StandaloneTabPopout`, `media_popout`, `stickies`).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use iced::advanced::layout as iced_layout;
use iced::advanced::mouse;
use iced::advanced::overlay;
use iced::advanced::renderer;
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::widget::Operation;
use iced::advanced::{Clipboard, Shell, Widget};
use iced::widget::container;
use iced::{
    border, Alignment, Background, Element, Event, Length, Point, Rectangle, Size, Vector,
};
use iced_exwlshell::reexport::Margin;
use serde::{Deserialize, Serialize};

use crate::core::lily_config_dir;
use crate::core::storage::ModuleStorage;
use crate::style::css::WidgetState;
use crate::style::frame::{PerSideBorders, StyledFrame};
use crate::style::widgets::icon_text;
use crate::style::StyleTokens;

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

/// Compact monochrome pin toggle button for pop-out window headers.
///
/// Uses verified `MesloLGL Nerd Font` glyphs (`󰐃` pinned / `󰤰` unpinned),
/// active accent fill/tint when pinned, and muted tonal style when unpinned.
pub fn popout_pin_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    pinned: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    let state = WidgetState {
        pinned,
        selected: pinned,
        active: pinned,
        ..WidgetState::default()
    };
    let (mut idle, mut hover, mut pressed) =
        tokens.secondary_btn_frame_styles(&["popout-pin-btn", "plan-fmt-btn"], state, pinned);

    let radius = border::Radius::from((7.0 * tokens.rounding_scale).max(0.0));
    idle.radius = radius;
    hover.radius = radius;
    pressed.radius = radius;

    let (glyph, fg) = if pinned {
        idle.background = Some(Background::Color(tokens.accent(0.28)));
        idle.borders = PerSideBorders::uniform(1.0, tokens.accent2(0.85));
        hover.background = Some(Background::Color(tokens.accent(0.38)));
        hover.borders = PerSideBorders::uniform(1.0, tokens.accent2(1.0));
        pressed.background = Some(Background::Color(tokens.accent(0.48)));
        pressed.borders = PerSideBorders::uniform(1.0, tokens.accent2(1.0));
        ("󰐃", tokens.accent2(1.0))
    } else {
        idle.background = Some(Background::Color(tokens.fg_alpha(0.08)));
        idle.borders = PerSideBorders::uniform(1.0, tokens.fg_alpha(0.16));
        hover.background = Some(Background::Color(tokens.fg_alpha(0.15)));
        hover.borders = PerSideBorders::uniform(1.0, tokens.accent(0.50));
        pressed.background = Some(Background::Color(tokens.fg_alpha(0.22)));
        pressed.borders = PerSideBorders::uniform(1.0, tokens.accent(0.75));
        ("󰤰", tokens.fg_muted())
    };
    idle.text_color = Some(fg);
    hover.text_color = Some(if pinned { tokens.accent2(1.0) } else { tokens.fg_main() });
    pressed.text_color = Some(tokens.fg_main());

    StyledFrame::new(
        container(icon_text(tokens, glyph, 12.0).color(fg))
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .style(container::transparent),
    )
    .on_press(on_press)
    .padding([3, 7])
    .align_x(Alignment::Center)
    .align_y(Alignment::Center)
    .style(idle)
    .hover_style(hover)
    .pressed_style(pressed)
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
}
