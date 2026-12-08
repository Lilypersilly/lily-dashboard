#![allow(dead_code)]

//! Floating sticky notes (`lily-iced-sticky` layer-shell windows) bound to the dashboard.
//!
//! Each sticky supports both typing (`text_editor`) and freehand mesh drawing (`StickyDrawCanvas`)
//! on the same note, header-bar dragging, 4-corner resizing, 5 palette-blended pastel tints,
//! and top-right `×` deletion. Stickies are only visible while the dashboard is open, and
//! persist atomically to `~/.config/lily-dashboard/stickies.json` with a 900 ms debounced save.

use std::collections::HashMap;
use std::f32::consts::TAU;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use iced::advanced::graphics::color as gfx_color;
use iced::advanced::graphics::mesh::{Indexed, Mesh, Renderer as MeshRenderer, SolidVertex2D};
use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::renderer;
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::{Clipboard, Shell, Widget};
use iced::widget::{
    column, container, row, stack, text, text_editor, Space,
};
use iced::window::Id;
use iced::{
    border, Alignment, Background, Border, Color, Element, Event, Length, Padding, Point,
    Rectangle, Size, Task, Transformation,
};
use iced_exwlshell::reexport::{
    Anchor, KeyboardInteractivity, Layer, LayerSize, Margin, NewLayerShellSettings, OutputOption,
};
use serde::{Deserialize, Serialize};

use crate::core::blur;
use crate::core::layout::ResolvedRect;
use crate::core::lily_config_dir;
use crate::core::module::wrap_element_with_style_shaders;
use crate::shader::{BackdropShader, OverlayShader};
use crate::style::css::WidgetState;
use crate::style::frame::{FrameStyle, PerSideBorders, SideBorder, StyledFrame};
use crate::style::motion::{current_popup_opacity, scale_color_alpha};
use crate::style::widgets::line_del_btn;
use crate::style::StyleTokens;
use crate::surfaces::async_sleep;
pub use crate::surfaces::popout::hypr_cursor_pos;
use crate::surfaces::popout::{
    clamp_to_monitor, popout_drag_handle, popout_fade_frame, popout_pin_btn, PopoutDragState,
    PopoutFadeTransition, PopoutVisibility,
};

pub const STICKY_NAMESPACE: &str = "lily-iced-sticky";
pub const TINT_COUNT: usize = 5;
const DEBOUNCE_SAVE_MS: u64 = 900;

pub const INK_COLORS: &[(&str, [f64; 3], &str)] = &[
    ("Cream", [0.996, 0.894, 1.0], "#fee4ff"),
    ("Pink", [0.914, 0.459, 0.792], "#e975ca"),
    ("Blue", [0.537, 0.706, 0.980], "#89b4fa"),
    ("Mint", [0.651, 0.890, 0.631], "#a6e3a1"),
    ("Peach", [0.980, 0.702, 0.529], "#fab387"),
];

const TINT_HEXES: [&str; TINT_COUNT] = ["e975ca", "f9e2af", "89b4fa", "a6e3a1", "cba6f7"];

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct StickyStroke {
    pub color: [f64; 3],
    pub width: f64,
    pub points: Vec<[f64; 2]>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct StickyNote {
    pub id: u64,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    #[serde(default)]
    pub tint: usize,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub strokes: Vec<StickyStroke>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct StickiesStore {
    pub next_id: u64,
    pub notes: Vec<StickyNote>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl ResizeCorner {
    fn resize_left(self) -> bool {
        matches!(self, Self::TopLeft | Self::BottomLeft)
    }

    fn resize_top(self) -> bool {
        matches!(self, Self::TopLeft | Self::TopRight)
    }

    fn interaction(self) -> mouse::Interaction {
        match self {
            Self::TopLeft | Self::BottomRight => mouse::Interaction::ResizingDiagonallyDown,
            Self::TopRight | Self::BottomLeft => mouse::Interaction::ResizingDiagonallyUp,
        }
    }
}

#[derive(Clone, Debug)]
enum ActiveDrag {
    Move(PopoutDragState),
    Resize {
        corner: ResizeCorner,
        start_rect: (i32, i32, i32, i32),
        start_cursor: Option<(i32, i32)>,
        start_local: Point,
    },
}

struct StickyRuntime {
    note: StickyNote,
    editor: text_editor::Content,
    draw_mode: bool,
    active_ink: usize,
    active_width: f64,
    drag: Option<ActiveDrag>,
    fade: PopoutFadeTransition,
}

#[derive(Clone, Debug)]
pub enum StickiesMsg {
    DashboardOpen(bool),
    NewSticky,
    DeleteSticky(u64),
    TogglePin(u64),
    ToggleDrawMode(u64),
    CycleTint(u64),
    SelectInk(u64, usize),
    CycleStrokeWidth(u64),
    UndoStroke(u64),
    ClearStrokes(u64),
    EditorAction(u64, text_editor::Action),
    DrawStart(u64, f64, f64),
    DrawPoint(u64, f64, f64),
    DrawEnd(u64),
    MoveStart(u64, Point),
    MoveUpdate(u64, Point),
    MoveEnd(u64),
    ResizeStart(u64, ResizeCorner, Point),
    ResizeUpdate(u64, ResizeCorner, Point),
    ResizeEnd(u64),
    DebouncedSave(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StickyAction {
    None,
    Batch(Vec<StickyAction>),
    Spawn {
        note_id: u64,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
    },
    Move {
        id: Id,
        x: i32,
        y: i32,
    },
    MoveResize {
        id: Id,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
    },
    BeginHide {
        id: Id,
    },
    RestoreSurface {
        id: Id,
        w: u32,
        h: u32,
    },
    Close(Id),
}

fn collapse_actions(mut actions: Vec<StickyAction>) -> StickyAction {
    actions.retain(|a| *a != StickyAction::None);
    match actions.len() {
        0 => StickyAction::None,
        1 => actions.pop().unwrap_or(StickyAction::None),
        _ => StickyAction::Batch(actions),
    }
}

pub fn stickies_path() -> PathBuf {
    let dir = lily_config_dir();
    let _ = fs::create_dir_all(&dir);
    dir.join("stickies.json")
}

pub fn load_store_from(path: &PathBuf) -> StickiesStore {
    if let Ok(data) = fs::read_to_string(path) {
        if let Ok(st) = serde_json::from_str::<StickiesStore>(&data) {
            return st;
        }
    }
    StickiesStore {
        next_id: 1,
        notes: Vec::new(),
    }
}

pub fn save_store_atomic_to(path: &PathBuf, store: &StickiesStore) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(store) {
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, &json).is_ok() {
            if fs::rename(&tmp, path).is_err() {
                let _ = fs::write(path, &json);
                let _ = fs::remove_file(&tmp);
            }
        }
    }
}

pub fn layer_settings(x: i32, y: i32, w: u32, h: u32, blur_radius: f32) -> NewLayerShellSettings {
    let cw = w.max(200);
    let ch = h.max(160);
    NewLayerShellSettings {
        size: LayerSize::px(cw, ch),
        layer: Layer::Top,
        anchor: Anchor::Top | Anchor::Left,
        exclusive_zone: Some(0),
        margin: Some(Margin {
            top: y.max(0),
            right: 0,
            bottom: 0,
            left: x.max(0),
        }),
        keyboard_interactivity: KeyboardInteractivity::OnDemand,
        output_option: OutputOption::Active,
        events_transparent: false,
        namespace: Some(STICKY_NAMESPACE.to_string()),
        blur_option: blur::blur_option_for_rects_with_radius(
            &[ResolvedRect {
                x: 0,
                y: 0,
                w: cw as i32,
                h: ch as i32,
            }],
            blur_radius,
        ),
    }
}

fn parse_rgb_u8(hex: &str) -> (u8, u8, u8) {
    let clean: String = hex
        .trim()
        .trim_start_matches('#')
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(6)
        .collect();
    if clean.len() == 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&clean[0..2], 16),
            u8::from_str_radix(&clean[2..4], 16),
            u8::from_str_radix(&clean[4..6], 16),
        ) {
            return (r, g, b);
        }
    }
    (28, 22, 30)
}

pub fn sticky_tint_colors(tokens: &StyleTokens, tint: usize) -> (Color, Color, Color) {
    let idx = tint % TINT_COUNT;
    let (br, bg, bb) = parse_rgb_u8(&tokens.palette.bg_main);
    let (tr, tg, tb) = parse_rgb_u8(TINT_HEXES[idx]);
    let w = if idx == 0 { 0.14f32 } else { 0.22f32 };
    let inv = 1.0 - w;
    let r = (br as f32 * inv + tr as f32 * w) / 255.0;
    let g = (bg as f32 * inv + tg as f32 * w) / 255.0;
    let b = (bb as f32 * inv + tb as f32 * w) / 255.0;
    let alpha = tokens.surface_alpha.clamp(0.45, 0.98);
    let card_bg = Color::from_rgba(r, g, b, alpha);
    let border_col = Color::from_rgba(tr as f32 / 255.0, tg as f32 / 255.0, tb as f32 / 255.0, 0.55);
    let dot_col = Color::from_rgba8(tr, tg, tb, 1.0);
    (card_bg, border_col, dot_col)
}

pub struct StickiesState {
    next_id: u64,
    notes: HashMap<u64, StickyRuntime>,
    note_to_window: HashMap<u64, Id>,
    window_to_note: HashMap<Id, u64>,
    pub dashboard_open: bool,
    pub monitor_bounds: (i32, i32),
    animate_transitions: bool,
    save_gen: u64,
    dirty: bool,
    store_path: PathBuf,
}

impl Default for StickiesState {
    fn default() -> Self {
        Self::load()
    }
}

impl StickiesState {
    pub fn load() -> Self {
        Self::load_from_path(stickies_path())
    }

    pub fn load_from_path(path: PathBuf) -> Self {
        let store = load_store_from(&path);
        let mut notes = HashMap::new();
        let mut max_id = store.next_id.max(1);
        for n in store.notes {
            max_id = max_id.max(n.id + 1);
            let editor = text_editor::Content::with_text(&n.text);
            notes.insert(
                n.id,
                StickyRuntime {
                    note: n,
                    editor,
                    draw_mode: false,
                    active_ink: 0,
                    active_width: 3.0,
                    drag: None,
                    fade: PopoutFadeTransition::hidden(),
                },
            );
        }
        Self {
            next_id: max_id,
            notes,
            note_to_window: HashMap::new(),
            window_to_note: HashMap::new(),
            dashboard_open: false,
            monitor_bounds: (1920, 1080),
            animate_transitions: true,
            save_gen: 0,
            dirty: false,
            store_path: path,
        }
    }

    pub fn set_animate_transitions(&mut self, enabled: bool) {
        self.animate_transitions = enabled;
    }

    pub fn is_animating(&self) -> bool {
        self.notes.values().any(|rt| rt.fade.is_animating())
    }

    pub fn is_window_hiding(&self, id: Id) -> bool {
        self.window_to_note
            .get(&id)
            .and_then(|nid| self.notes.get(nid))
            .is_some_and(|rt| rt.fade.is_hiding())
    }

    pub fn tick_animations(&mut self, now: Instant) -> StickyAction {
        let mut ids: Vec<u64> = self.notes.keys().copied().collect();
        ids.sort_unstable();
        let mut actions = Vec::new();
        for nid in ids {
            let mut finished_hide = false;
            if let Some(rt) = self.notes.get_mut(&nid) {
                finished_hide = rt.fade.advance(now);
                if finished_hide {
                    rt.drag = None;
                }
            }
            if finished_hide {
                if let Some(win_id) = self.note_to_window.remove(&nid) {
                    self.window_to_note.remove(&win_id);
                    actions.push(StickyAction::Close(win_id));
                }
            }
        }
        collapse_actions(actions)
    }

    pub fn note_count(&self) -> usize {
        self.notes.len()
    }

    pub fn has_active_drag(&self) -> bool {
        self.notes.values().any(|rt| rt.drag.is_some())
    }

    pub fn has_any_pinned(&self) -> bool {
        self.notes.values().any(|rt| rt.note.pinned)
    }

    pub fn set_monitor_bounds(&mut self, bounds: (i32, i32)) -> StickyAction {
        self.monitor_bounds = (bounds.0.max(320), bounds.1.max(240));
        let mut actions = Vec::new();
        let mut ids: Vec<u64> = self.notes.keys().copied().collect();
        ids.sort_unstable();
        for nid in ids {
            if let Some(rt) = self.notes.get_mut(&nid) {
                let w = rt.note.w.max(200);
                let h = rt.note.h.max(160);
                let (cx, cy) = clamp_to_monitor(
                    rt.note.x,
                    rt.note.y,
                    w,
                    h,
                    self.monitor_bounds.0,
                    self.monitor_bounds.1,
                );
                if (cx, cy) != (rt.note.x, rt.note.y) {
                    rt.note.x = cx;
                    rt.note.y = cy;
                    if let Some(&id) = self.note_to_window.get(&nid) {
                        actions.push(StickyAction::Move { id, x: cx, y: cy });
                    }
                }
            }
        }
        collapse_actions(actions)
    }

    pub fn note_id_for_window(&self, id: Id) -> Option<u64> {
        self.window_to_note.get(&id).copied()
    }

    pub fn register_window(&mut self, note_id: u64, win_id: Id) {
        self.note_to_window.insert(note_id, win_id);
        self.window_to_note.insert(win_id, note_id);
    }

    pub fn handle_window_closed(&mut self, win_id: Id) {
        if let Some(note_id) = self.window_to_note.remove(&win_id) {
            self.note_to_window.remove(&note_id);
            if let Some(rt) = self.notes.get_mut(&note_id) {
                rt.drag = None;
                rt.fade.snap_hidden();
            }
        }
    }

    pub fn handle_global_drag_move(&mut self, event_win: Id, local: Point) -> StickyAction {
        let active = self
            .notes
            .iter()
            .find_map(|(&nid, rt)| match &rt.drag {
                Some(ActiveDrag::Move(_)) => Some((nid, None)),
                Some(ActiveDrag::Resize { corner, .. }) => Some((nid, Some(*corner))),
                None => None,
            });
        let Some((note_id, resize_corner)) = active else {
            return StickyAction::None;
        };
        let same_win = self.note_to_window.get(&note_id).copied() == Some(event_win);
        match resize_corner {
            None => self.apply_move_step(note_id, same_win, local),
            Some(corner) => self.apply_resize_step(note_id, corner, same_win, local),
        }
    }

    pub fn handle_global_drag_end(&mut self) -> Task<StickiesMsg> {
        let mut ended = false;
        for rt in self.notes.values_mut() {
            if rt.drag.take().is_some() {
                ended = true;
            }
        }
        if ended {
            self.schedule_debounced_save()
        } else {
            Task::none()
        }
    }

    fn apply_move_step(&mut self, note_id: u64, same_win: bool, local: Point) -> StickyAction {
        let win_id = self.note_to_window.get(&note_id).copied();
        let bounds = self.monitor_bounds;
        if let Some(rt) = self.notes.get_mut(&note_id) {
            if let Some(ActiveDrag::Move(drag)) = rt.drag {
                let w = rt.note.w.max(200);
                let h = rt.note.h.max(160);
                let (nx, ny) = drag.step(
                    (rt.note.x, rt.note.y),
                    (w, h),
                    bounds,
                    same_win,
                    local,
                    hypr_cursor_pos(),
                );
                if nx != rt.note.x || ny != rt.note.y {
                    rt.note.x = nx;
                    rt.note.y = ny;
                    if let Some(id) = win_id {
                        return StickyAction::Move { id, x: nx, y: ny };
                    }
                }
            }
        }
        StickyAction::None
    }

    fn apply_resize_step(
        &mut self,
        note_id: u64,
        corner: ResizeCorner,
        same_win: bool,
        local: Point,
    ) -> StickyAction {
        let win_id = self.note_to_window.get(&note_id).copied();
        let bounds = self.monitor_bounds;
        if let Some(rt) = self.notes.get_mut(&note_id) {
            if let Some(ActiveDrag::Resize {
                corner: active_corner,
                start_rect: (x0, y0, w0, h0),
                start_cursor,
                start_local,
            }) = rt.drag
            {
                if active_corner != corner {
                    return StickyAction::None;
                }
                let (ddx, ddy) =
                    if let (Some((gx0, gy0)), Some((gx, gy))) = (start_cursor, hypr_cursor_pos())
                    {
                        (gx - gx0, gy - gy0)
                    } else if same_win {
                        (
                            (local.x - start_local.x).round() as i32,
                            (local.y - start_local.y).round() as i32,
                        )
                    } else {
                        return StickyAction::None;
                    };
                let (raw_nx, nw) = if corner.resize_left() {
                    let nw = (w0 - ddx).clamp(200, 760);
                    let nx = x0 - (nw - w0);
                    (nx, nw)
                } else {
                    (x0, (w0 + ddx).clamp(200, 760))
                };
                let (raw_ny, nh) = if corner.resize_top() {
                    let nh = (h0 - ddy).clamp(160, 700);
                    let ny = y0 - (nh - h0);
                    (ny, nh)
                } else {
                    (y0, (h0 + ddy).clamp(160, 700))
                };
                let (nx, ny) = clamp_to_monitor(raw_nx, raw_ny, nw, nh, bounds.0, bounds.1);
                if nx != rt.note.x || ny != rt.note.y || nw != rt.note.w || nh != rt.note.h {
                    rt.note.x = nx;
                    rt.note.y = ny;
                    rt.note.w = nw;
                    rt.note.h = nh;
                    if let Some(id) = win_id {
                        return StickyAction::MoveResize {
                            id,
                            x: nx,
                            y: ny,
                            w: nw as u32,
                            h: nh as u32,
                        };
                    }
                }
            }
        }
        StickyAction::None
    }

    fn to_store(&self) -> StickiesStore {
        let mut notes: Vec<StickyNote> = self.notes.values().map(|r| r.note.clone()).collect();
        notes.sort_by_key(|n| n.id);
        StickiesStore {
            next_id: self.next_id,
            notes,
        }
    }

    pub fn flush_now(&mut self) {
        if !self.dirty {
            return;
        }
        save_store_atomic_to(&self.store_path, &self.to_store());
        self.dirty = false;
    }

    fn save_immediate(&mut self) {
        self.save_gen = self.save_gen.wrapping_add(1);
        save_store_atomic_to(&self.store_path, &self.to_store());
        self.dirty = false;
    }

    fn schedule_debounced_save(&mut self) -> Task<StickiesMsg> {
        self.dirty = true;
        self.save_gen = self.save_gen.wrapping_add(1);
        let gen = self.save_gen;
        Task::perform(
            async_sleep(Duration::from_millis(DEBOUNCE_SAVE_MS)),
            move |_| StickiesMsg::DebouncedSave(gen),
        )
    }

    pub fn update(&mut self, msg: StickiesMsg) -> (Task<StickiesMsg>, StickyAction) {
        match msg {
            StickiesMsg::DashboardOpen(open) => {
                self.dashboard_open = open;
                let mut ids: Vec<u64> = self.notes.keys().copied().collect();
                ids.sort_unstable();
                let animate = self.animate_transitions;
                if open {
                    let mut actions = Vec::new();
                    for nid in ids {
                        if let Some(&win_id) = self.note_to_window.get(&nid) {
                            if let Some(rt) = self.notes.get_mut(&nid) {
                                if rt.fade.is_hiding() {
                                    rt.fade.begin_show(animate);
                                    let w = rt.note.w.max(200) as u32;
                                    let h = rt.note.h.max(160) as u32;
                                    actions.push(StickyAction::RestoreSurface { id: win_id, w, h });
                                }
                            }
                        } else if let Some(rt) = self.notes.get_mut(&nid) {
                            if PopoutVisibility::new(true, rt.note.pinned).is_visible(true) {
                                let w = rt.note.w.max(200);
                                let h = rt.note.h.max(160);
                                let (cx, cy) = clamp_to_monitor(
                                    rt.note.x,
                                    rt.note.y,
                                    w,
                                    h,
                                    self.monitor_bounds.0,
                                    self.monitor_bounds.1,
                                );
                                rt.note.x = cx;
                                rt.note.y = cy;
                                rt.fade.begin_show(animate);
                                actions.push(StickyAction::Spawn {
                                    note_id: nid,
                                    x: cx,
                                    y: cy,
                                    w: w as u32,
                                    h: h as u32,
                                });
                            }
                        }
                    }
                    (Task::none(), collapse_actions(actions))
                } else {
                    self.flush_now();
                    let mut actions = Vec::new();
                    for nid in ids {
                        let pinned = self.notes.get(&nid).is_some_and(|rt| rt.note.pinned);
                        if !PopoutVisibility::new(true, pinned).is_visible(false) {
                            if let Some(&win_id) = self.note_to_window.get(&nid) {
                                let close_now = if let Some(rt) = self.notes.get_mut(&nid) {
                                    rt.drag = None;
                                    rt.fade.begin_hide(animate)
                                } else {
                                    true
                                };
                                if close_now {
                                    self.note_to_window.remove(&nid);
                                    self.window_to_note.remove(&win_id);
                                    actions.push(StickyAction::Close(win_id));
                                } else {
                                    actions.push(StickyAction::BeginHide { id: win_id });
                                }
                            }
                        }
                    }
                    (Task::none(), collapse_actions(actions))
                }
            }
            StickiesMsg::NewSticky => {
                let id = self.next_id;
                self.next_id += 1;
                let count = self.notes.len() as i32;
                let (nx, ny) = clamp_to_monitor(
                    424 + (count % 5) * 28,
                    48 + (count % 5) * 28,
                    270,
                    250,
                    self.monitor_bounds.0,
                    self.monitor_bounds.1,
                );
                let note = StickyNote {
                    id,
                    x: nx,
                    y: ny,
                    w: 270,
                    h: 250,
                    tint: (count as usize) % TINT_COUNT,
                    pinned: false,
                    text: String::new(),
                    strokes: Vec::new(),
                };
                let mut fade = PopoutFadeTransition::hidden();
                if self.dashboard_open {
                    fade.begin_show(self.animate_transitions);
                }
                self.notes.insert(
                    id,
                    StickyRuntime {
                        editor: text_editor::Content::new(),
                        note: note.clone(),
                        draw_mode: false,
                        active_ink: 0,
                        active_width: 3.0,
                        drag: None,
                        fade,
                    },
                );
                self.save_immediate();
                if self.dashboard_open {
                    (
                        Task::none(),
                        StickyAction::Spawn {
                            note_id: id,
                            x: note.x,
                            y: note.y,
                            w: note.w as u32,
                            h: note.h as u32,
                        },
                    )
                } else {
                    (Task::none(), StickyAction::None)
                }
            }
            StickiesMsg::DeleteSticky(note_id) => {
                self.notes.remove(&note_id);
                self.save_immediate();
                if let Some(win_id) = self.note_to_window.remove(&note_id) {
                    self.window_to_note.remove(&win_id);
                    (Task::none(), StickyAction::Close(win_id))
                } else {
                    (Task::none(), StickyAction::None)
                }
            }
            StickiesMsg::TogglePin(note_id) => {
                let mut act = StickyAction::None;
                let mut changed = false;
                let animate = self.animate_transitions;
                if let Some(rt) = self.notes.get_mut(&note_id) {
                    rt.note.pinned = !rt.note.pinned;
                    changed = true;
                    if !PopoutVisibility::new(true, rt.note.pinned).is_visible(self.dashboard_open)
                    {
                        if let Some(&win_id) = self.note_to_window.get(&note_id) {
                            rt.drag = None;
                            if rt.fade.begin_hide(animate) {
                                self.note_to_window.remove(&note_id);
                                self.window_to_note.remove(&win_id);
                                act = StickyAction::Close(win_id);
                            } else {
                                act = StickyAction::BeginHide { id: win_id };
                            }
                        }
                    } else if rt.fade.is_hiding() {
                        if let Some(&win_id) = self.note_to_window.get(&note_id) {
                            rt.fade.begin_show(animate);
                            act = StickyAction::RestoreSurface {
                                id: win_id,
                                w: rt.note.w.max(200) as u32,
                                h: rt.note.h.max(160) as u32,
                            };
                        }
                    }
                }
                let task = if changed {
                    self.schedule_debounced_save()
                } else {
                    Task::none()
                };
                (task, act)
            }
            StickiesMsg::ToggleDrawMode(note_id) => {
                if let Some(rt) = self.notes.get_mut(&note_id) {
                    rt.draw_mode = !rt.draw_mode;
                }
                (Task::none(), StickyAction::None)
            }
            StickiesMsg::CycleTint(note_id) => {
                if let Some(rt) = self.notes.get_mut(&note_id) {
                    rt.note.tint = (rt.note.tint + 1) % TINT_COUNT;
                    return (self.schedule_debounced_save(), StickyAction::None);
                }
                (Task::none(), StickyAction::None)
            }
            StickiesMsg::SelectInk(note_id, idx) => {
                if let Some(rt) = self.notes.get_mut(&note_id) {
                    rt.active_ink = idx % INK_COLORS.len();
                }
                (Task::none(), StickyAction::None)
            }
            StickiesMsg::CycleStrokeWidth(note_id) => {
                if let Some(rt) = self.notes.get_mut(&note_id) {
                    rt.active_width = if rt.active_width < 2.5 {
                        3.0
                    } else if rt.active_width < 5.0 {
                        6.0
                    } else {
                        1.8
                    };
                }
                (Task::none(), StickyAction::None)
            }
            StickiesMsg::UndoStroke(note_id) => {
                if let Some(rt) = self.notes.get_mut(&note_id) {
                    rt.note.strokes.pop();
                    return (self.schedule_debounced_save(), StickyAction::None);
                }
                (Task::none(), StickyAction::None)
            }
            StickiesMsg::ClearStrokes(note_id) => {
                if let Some(rt) = self.notes.get_mut(&note_id) {
                    if !rt.note.strokes.is_empty() {
                        rt.note.strokes.clear();
                        return (self.schedule_debounced_save(), StickyAction::None);
                    }
                }
                (Task::none(), StickyAction::None)
            }
            StickiesMsg::EditorAction(note_id, action) => {
                let is_edit = action.is_edit();
                if let Some(rt) = self.notes.get_mut(&note_id) {
                    rt.editor.perform(action);
                    if is_edit {
                        rt.note.text = rt.editor.text();
                        return (self.schedule_debounced_save(), StickyAction::None);
                    }
                }
                (Task::none(), StickyAction::None)
            }
            StickiesMsg::DrawStart(note_id, x, y) => {
                if let Some(rt) = self.notes.get_mut(&note_id) {
                    let color = INK_COLORS[rt.active_ink % INK_COLORS.len()].1;
                    rt.note.strokes.push(StickyStroke {
                        color,
                        width: rt.active_width,
                        points: vec![[x, y]],
                    });
                }
                (Task::none(), StickyAction::None)
            }
            StickiesMsg::DrawPoint(note_id, x, y) => {
                if let Some(rt) = self.notes.get_mut(&note_id) {
                    if let Some(last) = rt.note.strokes.last_mut() {
                        if let Some(&prev) = last.points.last() {
                            let dist2 = (x - prev[0]).powi(2) + (y - prev[1]).powi(2);
                            if dist2 >= 2.25 {
                                last.points.push([x, y]);
                            }
                        }
                    }
                }
                (Task::none(), StickyAction::None)
            }
            StickiesMsg::DrawEnd(_note_id) => (self.schedule_debounced_save(), StickyAction::None),
            StickiesMsg::MoveStart(note_id, local) => {
                if let Some(rt) = self.notes.get_mut(&note_id) {
                    rt.drag = Some(ActiveDrag::Move(PopoutDragState::begin(
                        (rt.note.x, rt.note.y),
                        local,
                        hypr_cursor_pos(),
                    )));
                }
                (Task::none(), StickyAction::None)
            }
            StickiesMsg::MoveUpdate(note_id, local) => {
                (Task::none(), self.apply_move_step(note_id, true, local))
            }
            StickiesMsg::MoveEnd(note_id) => {
                if let Some(rt) = self.notes.get_mut(&note_id) {
                    rt.drag = None;
                }
                (self.schedule_debounced_save(), StickyAction::None)
            }
            StickiesMsg::ResizeStart(note_id, corner, local) => {
                if let Some(rt) = self.notes.get_mut(&note_id) {
                    rt.drag = Some(ActiveDrag::Resize {
                        corner,
                        start_rect: (rt.note.x, rt.note.y, rt.note.w.max(200), rt.note.h.max(160)),
                        start_cursor: hypr_cursor_pos(),
                        start_local: local,
                    });
                }
                (Task::none(), StickyAction::None)
            }
            StickiesMsg::ResizeUpdate(note_id, corner, local) => (
                Task::none(),
                self.apply_resize_step(note_id, corner, true, local),
            ),
            StickiesMsg::ResizeEnd(note_id) => {
                if let Some(rt) = self.notes.get_mut(&note_id) {
                    rt.drag = None;
                }
                (self.schedule_debounced_save(), StickyAction::None)
            }
            StickiesMsg::DebouncedSave(gen) => {
                if gen == self.save_gen {
                    self.flush_now();
                }
                (Task::none(), StickyAction::None)
            }
        }
    }

    // ==========================================
    // VIEW
    // ==========================================

    pub fn view_note<'a>(
        &'a self,
        note_id: u64,
        tokens: &'a StyleTokens,
        size: Size,
        shaders_active: bool,
        backdrop: Option<&BackdropShader>,
        overlay: Option<&OverlayShader>,
    ) -> Element<'a, StickiesMsg> {
        let Some(rt) = self.notes.get(&note_id) else {
            return Space::new().width(Length::Fill).height(Length::Fill).into();
        };

        let opacity = rt.fade.opacity();
        let offset_y = rt.fade.offset_y();
        let interactive = !rt.fade.is_hiding();

        let (card_bg, card_border, dot_col) = sticky_tint_colors(tokens, rt.note.tint);
        let card_r = tokens.card_radius;
        let btn_r = (7.0 * tokens.rounding_scale).max(0.0);

        let mode_lbl = if rt.draw_mode { "󰃉 Draw" } else { "󰏫 Type" };
        let mode_btn = mini_btn(
            tokens,
            text(mode_lbl).size(tokens.fs(11.0)),
            rt.draw_mode,
            None,
            btn_r,
            StickiesMsg::ToggleDrawMode(note_id),
        );

        let dot_col_faded = scale_color_alpha(dot_col, opacity);
        let tint_btn = mini_btn(
            tokens,
            text("●").size(tokens.fs(12.0)).color(dot_col_faded),
            false,
            Some(dot_col),
            btn_r,
            StickiesMsg::CycleTint(note_id),
        );

        let drag_bar = popout_drag_handle(
            Space::new().width(Length::Fill).height(Length::Fixed(24.0)),
            matches!(rt.drag, Some(ActiveDrag::Move(_))),
            move |pos| StickiesMsg::MoveStart(note_id, pos),
        );

        let pin_btn = popout_pin_btn(tokens, rt.note.pinned, StickiesMsg::TogglePin(note_id))
            .key(note_id);

        let del_btn = line_del_btn(tokens, "×", StickiesMsg::DeleteSticky(note_id));

        let hdr_row = row![mode_btn, tint_btn, drag_bar, pin_btn, del_btn]
            .spacing(4)
            .align_y(Alignment::Center);

        let hdr_bg = if shaders_active {
            tokens.bg_recessed((tokens.surface_alpha * 0.78 + 0.04).clamp(0.36, 0.82))
        } else {
            tokens.bg_recessed(0.88)
        };
        let hdr_border = tokens.accent(0.35);
        let header = StyledFrame::new(hdr_row)
            .padding([4, 6])
            .width(Length::Fill)
            .style(FrameStyle {
                background: Some(Background::Color(hdr_bg)),
                borders: PerSideBorders {
                    bottom: SideBorder {
                        width: 1.0,
                        color: hdr_border,
                    },
                    ..Default::default()
                },
                radius: border::Radius {
                    top_left: card_r,
                    top_right: card_r,
                    bottom_right: 0.0,
                    bottom_left: 0.0,
                },
                ..Default::default()
            });

        let mut card_col = column![header].width(Length::Fill).height(Length::Fill);

        if rt.draw_mode {
            let mut draw_bar = row![].spacing(4).align_y(Alignment::Center);
            for (idx, (_, [r, g, b], _)) in INK_COLORS.iter().enumerate() {
                let ink_col = Color::from_rgb(*r as f32, *g as f32, *b as f32);
                draw_bar = draw_bar.push(mini_btn(
                    tokens,
                    text("●").size(tokens.fs(11.0)).color(ink_col),
                    rt.active_ink == idx,
                    Some(ink_col),
                    btn_r,
                    StickiesMsg::SelectInk(note_id, idx),
                ));
            }
            let size_lbl = if rt.active_width < 2.5 {
                "S"
            } else if rt.active_width < 5.0 {
                "M"
            } else {
                "L"
            };
            draw_bar = draw_bar
                .push(Space::new().width(Length::Fill))
                .push(mini_btn(
                    tokens,
                    text(size_lbl).size(tokens.fs(11.0)),
                    false,
                    None,
                    btn_r,
                    StickiesMsg::CycleStrokeWidth(note_id),
                ))
                .push(mini_btn(
                    tokens,
                    text("↩").size(tokens.fs(11.0)),
                    false,
                    None,
                    btn_r,
                    StickiesMsg::UndoStroke(note_id),
                ))
                .push(mini_btn(
                    tokens,
                    text("Clear").size(tokens.fs(11.0)),
                    false,
                    None,
                    btn_r,
                    StickiesMsg::ClearStrokes(note_id),
                ));
            card_col = card_col.push(container(draw_bar).padding([3, 6]).width(Length::Fill));
        }

        let editor = text_editor(&rt.editor)
            .placeholder("Write a note...")
            .size(tokens.fs(14.0))
            .on_action(move |a| StickiesMsg::EditorAction(note_id, a))
            .padding(Padding {
                top: 6.0,
                right: 10.0,
                bottom: 18.0,
                left: 10.0,
            })
            .height(Length::Fill)
            .style(sticky_editor_style(tokens, opacity));

        let draw_canvas = Element::new(StickyDrawCanvas {
            note_id,
            strokes: &rt.note.strokes,
            draw_mode: rt.draw_mode,
        });

        let body_stack = stack![
            container(editor)
                .width(Length::Fill)
                .height(Length::Fill)
                .style(container::transparent),
            draw_canvas,
        ]
        .width(Length::Fill)
        .height(Length::Fill);

        card_col = card_col.push(body_stack);

        let mut card_style = FrameStyle::default();
        card_style.background = Some(Background::Color(card_bg));
        card_style.borders = PerSideBorders::uniform(1.0, card_border);
        card_style.radius = border::Radius::from(card_r);
        card_style.outer_shadows = vec![tokens.floating_elevation_shadow()];
        card_style.inset_shadows = vec![tokens.floating_top_highlight()];

        let bd_scaled = backdrop.map(|b| b.with_drawer_progress(opacity));
        let ov_scaled = overlay.map(|o| o.with_drawer_progress(opacity));
        let card_frame = wrap_element_with_style_shaders(
            card_col.into(),
            card_style,
            0,
            false,
            size.width.max(180.0),
            size.height.max(120.0),
            32 + (note_id as usize % 32),
            shaders_active,
            tokens,
            bd_scaled.as_ref(),
            ov_scaled.as_ref(),
        );

        let is_resizing = |c: ResizeCorner| {
            matches!(
                rt.drag,
                Some(ActiveDrag::Resize { corner, .. }) if corner == c
            )
        };

        // 4 corner resize grips overlaid on the card
        let tl = place_corner(
            Alignment::Start,
            Alignment::Start,
            Element::new(StickyResizeCorner {
                note_id,
                corner: ResizeCorner::TopLeft,
                size_px: 10.0,
                resizing: is_resizing(ResizeCorner::TopLeft),
            }),
        );
        let tr = place_corner(
            Alignment::End,
            Alignment::Start,
            Element::new(StickyResizeCorner {
                note_id,
                corner: ResizeCorner::TopRight,
                size_px: 10.0,
                resizing: is_resizing(ResizeCorner::TopRight),
            }),
        );
        let bl = place_corner(
            Alignment::Start,
            Alignment::End,
            Element::new(StickyResizeCorner {
                note_id,
                corner: ResizeCorner::BottomLeft,
                size_px: 16.0,
                resizing: is_resizing(ResizeCorner::BottomLeft),
            }),
        );
        let br = place_corner(
            Alignment::End,
            Alignment::End,
            Element::new(StickyResizeCorner {
                note_id,
                corner: ResizeCorner::BottomRight,
                size_px: 16.0,
                resizing: is_resizing(ResizeCorner::BottomRight),
            }),
        );

        let content = stack![card_frame, tl, tr, bl, br]
            .width(Length::Fill)
            .height(Length::Fill);
        popout_fade_frame(opacity, offset_y, interactive, content)
    }
}

fn place_corner<'a>(
    ax: Alignment,
    ay: Alignment,
    child: Element<'a, StickiesMsg>,
) -> Element<'a, StickiesMsg> {
    container(child)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(ax)
        .align_y(ay)
        .style(container::transparent)
        .into()
}

fn mini_btn<'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, StickiesMsg>>,
    active: bool,
    fg_override: Option<Color>,
    radius: f32,
    on_press: StickiesMsg,
) -> Element<'a, StickiesMsg> {
    let state = WidgetState {
        selected: active,
        active,
        ..WidgetState::default()
    };
    let (mut idle, mut hover, mut pressed) =
        tokens.secondary_btn_frame_styles(&["sticky-mini-btn", "plan-fmt-btn"], state, active);
    if !active {
        idle.background = Some(Background::Color(tokens.fg_alpha(0.08)));
        hover.background = Some(Background::Color(tokens.fg_alpha(0.15)));
    }
    idle.radius = border::Radius::from(radius);
    hover.radius = border::Radius::from(radius);
    pressed.radius = border::Radius::from(radius);
    let fg = fg_override.unwrap_or_else(|| {
        if active {
            tokens.accent2(1.0)
        } else {
            tokens.fg_main()
        }
    });
    idle.text_color = Some(fg);
    hover.text_color = Some(fg);
    pressed.text_color = Some(fg);
    StyledFrame::new(container(content).style(container::transparent))
        .on_press(on_press)
        .padding([2, 7])
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed)
        .into()
}

fn sticky_editor_style<'a>(
    tokens: &'a StyleTokens,
    opacity: f32,
) -> impl Fn(&iced::Theme, text_editor::Status) -> text_editor::Style + 'a {
    let fg = scale_color_alpha(tokens.fg_main(), opacity);
    let muted = scale_color_alpha(tokens.fg_muted(), opacity);
    let sel = scale_color_alpha(tokens.selection(0.45), opacity);
    move |_theme, _status| text_editor::Style {
        background: Background::Color(Color::TRANSPARENT),
        border: Border::default(),
        placeholder: muted,
        value: fg,
        selection: sel,
    }
}

// ==========================================
// CUSTOM WIDGETS: DRAW CANVAS, DRAG BAR, RESIZE CORNERS
// ==========================================

#[derive(Default)]
struct DrawCanvasState {
    drawing: bool,
}

struct StickyDrawCanvas<'a> {
    note_id: u64,
    strokes: &'a [StickyStroke],
    draw_mode: bool,
}

impl<'a> Widget<StickiesMsg, iced::Theme, iced::Renderer> for StickyDrawCanvas<'a> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<DrawCanvasState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(DrawCanvasState::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.resolve(Length::Fill, Length::Fill, Size::new(220.0, 140.0)))
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, StickiesMsg>,
        _viewport: &Rectangle,
    ) {
        let st = tree.state.downcast_mut::<DrawCanvasState>();
        if !self.draw_mode {
            st.drawing = false;
            return;
        }
        let bounds = layout.bounds();
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(pos) = cursor.position_in(bounds) {
                    st.drawing = true;
                    shell.publish(StickiesMsg::DrawStart(
                        self.note_id,
                        pos.x as f64,
                        pos.y as f64,
                    ));
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                if st.drawing {
                    if let Some(pos) = cursor.position_in(bounds) {
                        shell.publish(StickiesMsg::DrawPoint(
                            self.note_id,
                            pos.x as f64,
                            pos.y as f64,
                        ));
                    }
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if st.drawing {
                    st.drawing = false;
                    shell.publish(StickiesMsg::DrawEnd(self.note_id));
                    shell.capture_event();
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        _tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if self.draw_mode && cursor.is_over(layout.bounds()) {
            mouse::Interaction::Crosshair
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let Some(clipped) = bounds.intersection(viewport) else {
            return;
        };
        if let Some(mesh) = tessellate_strokes_to_mesh(self.strokes, bounds.position(), clipped) {
            renderer.draw_mesh(mesh);
        }
    }
}

fn push_circle_fan(
    vertices: &mut Vec<SolidVertex2D>,
    indices: &mut Vec<u32>,
    cx: f32,
    cy: f32,
    radius: f32,
    packed_color: iced::advanced::graphics::color::Packed,
) {
    let segs: usize = 8;
    let center_idx = vertices.len() as u32;
    vertices.push(SolidVertex2D {
        position: [cx, cy],
        color: packed_color,
    });
    for i in 0..segs {
        let ang = (i as f32 / segs as f32) * TAU;
        vertices.push(SolidVertex2D {
            position: [cx + ang.cos() * radius, cy + ang.sin() * radius],
            color: packed_color,
        });
    }
    for i in 0..segs {
        let next = (i + 1) % segs;
        indices.extend_from_slice(&[
            center_idx,
            center_idx + 1 + i as u32,
            center_idx + 1 + next as u32,
        ]);
    }
}

fn tessellate_strokes_to_mesh(
    strokes: &[StickyStroke],
    origin: Point,
    clip_bounds: Rectangle,
) -> Option<Mesh> {
    let mut vertices: Vec<SolidVertex2D> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();

    for stroke in strokes {
        if stroke.points.is_empty() {
            continue;
        }
        let col = Color::from_rgba(
            stroke.color[0].clamp(0.0, 1.0) as f32,
            stroke.color[1].clamp(0.0, 1.0) as f32,
            stroke.color[2].clamp(0.0, 1.0) as f32,
            0.92 * current_popup_opacity(),
        );
        let packed = gfx_color::pack(col);
        let half_w = (stroke.width as f32 * 0.5).max(0.6);

        if stroke.points.len() == 1 {
            let p = stroke.points[0];
            push_circle_fan(
                &mut vertices,
                &mut indices,
                origin.x + p[0] as f32,
                origin.y + p[1] as f32,
                half_w,
                packed,
            );
            continue;
        }

        for pair in stroke.points.windows(2) {
            let x0 = pair[0][0] as f32;
            let y0 = pair[0][1] as f32;
            let x1 = pair[1][0] as f32;
            let y1 = pair[1][1] as f32;
            let dx = x1 - x0;
            let dy = y1 - y0;
            let len = (dx * dx + dy * dy).sqrt();
            if len >= 1e-4 {
                let nx = -dy / len * half_w;
                let ny = dx / len * half_w;
                let base = vertices.len() as u32;
                vertices.push(SolidVertex2D {
                    position: [origin.x + x0 + nx, origin.y + y0 + ny],
                    color: packed,
                });
                vertices.push(SolidVertex2D {
                    position: [origin.x + x0 - nx, origin.y + y0 - ny],
                    color: packed,
                });
                vertices.push(SolidVertex2D {
                    position: [origin.x + x1 + nx, origin.y + y1 + ny],
                    color: packed,
                });
                vertices.push(SolidVertex2D {
                    position: [origin.x + x1 - nx, origin.y + y1 - ny],
                    color: packed,
                });
                indices.extend_from_slice(&[base, base + 1, base + 2, base + 2, base + 1, base + 3]);
            }
        }
        for p in &stroke.points {
            push_circle_fan(
                &mut vertices,
                &mut indices,
                origin.x + p[0] as f32,
                origin.y + p[1] as f32,
                half_w,
                packed,
            );
        }
    }

    if indices.is_empty() {
        return None;
    }

    Some(Mesh::Solid {
        buffers: Indexed { vertices, indices },
        transformation: Transformation::IDENTITY,
        clip_bounds,
    })
}

struct StickyResizeCorner {
    note_id: u64,
    corner: ResizeCorner,
    size_px: f32,
    resizing: bool,
}

impl Widget<StickiesMsg, iced::Theme, iced::Renderer> for StickyResizeCorner {
    fn tag(&self) -> tree::Tag {
        tree::Tag::stateless()
    }

    fn state(&self) -> tree::State {
        tree::State::None
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(self.size_px), Length::Fixed(self.size_px))
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        _limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(Size::new(self.size_px, self.size_px))
    }

    fn update(
        &mut self,
        _tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, StickiesMsg>,
        _viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        if let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event {
            if let Some(pos) = cursor.position() {
                if bounds.contains(pos) {
                    shell.publish(StickiesMsg::ResizeStart(self.note_id, self.corner, pos));
                    shell.capture_event();
                }
            }
        }
    }

    fn mouse_interaction(
        &self,
        _tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if self.resizing || cursor.is_over(layout.bounds()) {
            self.corner.interaction()
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        _renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        _layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced_exwlshell::reexport::BlurOption;

    fn temp_store_path(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("lily-iced-stickies-{}-{}.json", std::process::id(), name));
        let _ = fs::remove_file(&p);
        p
    }

    #[test]
    fn stickies_json_roundtrip_matches_gtk_schema() {
        let path = temp_store_path("roundtrip");
        let raw = r#"{
  "next_id": 4,
  "notes": [
    {
      "id": 2,
      "x": 450,
      "y": 80,
      "w": 280,
      "h": 260,
      "tint": 3,
      "text": "Buy groceries",
      "strokes": [
        { "color": [0.914, 0.459, 0.792], "width": 3.0, "points": [[10.0, 20.0], [30.0, 40.0]] }
      ]
    }
  ]
}"#;
        fs::write(&path, raw).unwrap();

        let mut st = StickiesState::load_from_path(path.clone());
        assert_eq!(st.note_count(), 1);

        let (_t1, act1) = st.update(StickiesMsg::DashboardOpen(true));
        assert_eq!(
            act1,
            StickyAction::Spawn {
                note_id: 2,
                x: 450,
                y: 80,
                w: 280,
                h: 260,
            }
        );

        let win_id = Id::unique();
        st.register_window(2, win_id);

        // Settle entrance fade to visible (opacity == 1.0)
        let mut t = Instant::now();
        assert_eq!(st.tick_animations(t), StickyAction::None);
        for _ in 0..4 {
            t += Duration::from_millis(35);
            let _ = st.tick_animations(t);
        }
        assert!(!st.is_animating());

        // Undo & clear strokes + tint cycle
        let _ = st.update(StickiesMsg::CycleTint(2));
        assert_eq!(st.notes.get(&2).unwrap().note.tint, 4);
        let _ = st.update(StickiesMsg::UndoStroke(2));
        assert!(st.notes.get(&2).unwrap().note.strokes.is_empty());

        // Add stroke points and clear
        let _ = st.update(StickiesMsg::DrawStart(2, 12.0, 14.0));
        let _ = st.update(StickiesMsg::DrawPoint(2, 12.5, 14.5)); // < 2.25 dist2 ignored
        let _ = st.update(StickiesMsg::DrawPoint(2, 20.0, 24.0));
        assert_eq!(st.notes.get(&2).unwrap().note.strokes[0].points.len(), 2);
        let _ = st.update(StickiesMsg::ClearStrokes(2));
        assert!(st.notes.get(&2).unwrap().note.strokes.is_empty());

        // Closing dashboard starts fade-out and closes window after ~100ms settle
        let (_t2, act2) = st.update(StickiesMsg::DashboardOpen(false));
        assert_eq!(act2, StickyAction::BeginHide { id: win_id });
        assert!(st.is_animating());
        assert_eq!(st.tick_animations(t), StickyAction::None);
        let mut closed_act = StickyAction::None;
        for _ in 0..4 {
            t += Duration::from_millis(35);
            let act = st.tick_animations(t);
            if act != StickyAction::None {
                closed_act = act;
                break;
            }
        }
        assert_eq!(closed_act, StickyAction::Close(win_id));
        assert!(!st.is_animating());

        let reloaded = load_store_from(&path);
        assert_eq!(reloaded.notes[0].tint, 4);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn new_sticky_cascades_and_delete_closes_window() {
        let path = temp_store_path("create_del");
        let mut st = StickiesState::load_from_path(path.clone());
        let _ = st.update(StickiesMsg::DashboardOpen(true));

        let (_t1, act1) = st.update(StickiesMsg::NewSticky);
        assert_eq!(
            act1,
            StickyAction::Spawn {
                note_id: 1,
                x: 424,
                y: 48,
                w: 270,
                h: 250,
            }
        );
        let win1 = Id::unique();
        st.register_window(1, win1);

        let (_t2, act2) = st.update(StickiesMsg::DeleteSticky(1));
        assert_eq!(act2, StickyAction::Close(win1));
        assert_eq!(st.note_count(), 0);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn sticky_layer_settings_top_left_with_blur_region() {
        let s = layer_settings(424, 48, 270, 250, 12.0);
        assert_eq!(s.layer, Layer::Top);
        assert_eq!(s.anchor, Anchor::Top | Anchor::Left);
        assert_eq!(s.keyboard_interactivity, KeyboardInteractivity::OnDemand);
        assert_eq!(s.namespace.as_deref(), Some(STICKY_NAMESPACE));
        assert_eq!(
            s.margin,
            Some(Margin {
                top: 48,
                right: 0,
                bottom: 0,
                left: 424,
            })
        );
        assert!(matches!(s.blur_option, BlurOption::Region(ref r) if !r.is_empty()));
    }

    #[test]
    fn pinned_sticky_stays_open_and_unpinned_hides_and_restores() {
        let path = temp_store_path("pin_visibility");
        let mut st = StickiesState::load_from_path(path.clone());
        st.monitor_bounds = (1920, 1080);
        let _ = st.update(StickiesMsg::DashboardOpen(true));

        let (_, spawn1) = st.update(StickiesMsg::NewSticky);
        let StickyAction::Spawn { note_id: n1, .. } = spawn1 else {
            panic!("expected Spawn for note 1");
        };
        let win1 = Id::unique();
        st.register_window(n1, win1);

        let (_, spawn2) = st.update(StickiesMsg::NewSticky);
        let StickyAction::Spawn { note_id: n2, .. } = spawn2 else {
            panic!("expected Spawn for note 2");
        };
        let win2 = Id::unique();
        st.register_window(n2, win2);

        // Pin note 1, leave note 2 unpinned, and settle entrance animations
        let _ = st.update(StickiesMsg::TogglePin(n1));
        let mut t = Instant::now();
        assert_eq!(st.tick_animations(t), StickyAction::None);
        for _ in 0..4 {
            t += Duration::from_millis(35);
            let _ = st.tick_animations(t);
        }
        assert!(!st.is_animating());

        // Closing dashboard starts hide fade on unpinned note 2; pinned note 1 stays mapped & idle
        let (_, close_act) = st.update(StickiesMsg::DashboardOpen(false));
        assert_eq!(close_act, StickyAction::BeginHide { id: win2 });
        assert!(st.is_window_hiding(win2));
        assert!(!st.is_window_hiding(win1));

        assert_eq!(st.tick_animations(t), StickyAction::None);
        let mut settled_close = StickyAction::None;
        for _ in 0..4 {
            t += Duration::from_millis(35);
            let act = st.tick_animations(t);
            if act != StickyAction::None {
                settled_close = act;
                break;
            }
        }
        assert_eq!(settled_close, StickyAction::Close(win2));
        assert!(!st.is_animating());
        assert_eq!(st.note_id_for_window(win1), Some(n1));
        assert_eq!(st.note_id_for_window(win2), None);

        // Reopening dashboard restores unpinned note 2 without re-spawning note 1
        let (_, reopen_act) = st.update(StickiesMsg::DashboardOpen(true));
        assert!(matches!(
            reopen_act,
            StickyAction::Spawn { note_id, .. } if note_id == n2
        ));
        let win2_reopened = Id::unique();
        st.register_window(n2, win2_reopened);
        for _ in 0..5 {
            t += Duration::from_millis(35);
            let _ = st.tick_animations(t);
        }
        assert!(!st.is_animating());

        // Unpinning note 1 while dashboard is closed fades it out and closes it
        let _ = st.update(StickiesMsg::DashboardOpen(false));
        let (_, unpin_act) = st.update(StickiesMsg::TogglePin(n1));
        assert_eq!(unpin_act, StickyAction::BeginHide { id: win1 });
        assert!(st.is_window_hiding(win1));
        assert_eq!(st.tick_animations(t), StickyAction::None);
        let mut unpin_closed = false;
        for _ in 0..4 {
            t += Duration::from_millis(35);
            if matches!(st.tick_animations(t), StickyAction::Batch(ref list) if list.contains(&StickyAction::Close(win1)))
            {
                unpin_closed = true;
                break;
            }
        }
        assert!(unpin_closed);
        assert!(!st.is_animating());
        assert_eq!(st.note_id_for_window(win1), None);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn unpinned_sticky_fade_hide_restore_and_pinned_unaffected() {
        let path = temp_store_path("fade_lifecycle");
        let mut st = StickiesState::load_from_path(path.clone());
        st.monitor_bounds = (1920, 1080);
        let _ = st.update(StickiesMsg::DashboardOpen(true));

        let (_, spawn1) = st.update(StickiesMsg::NewSticky);
        let StickyAction::Spawn { note_id: n1, .. } = spawn1 else {
            panic!("expected Spawn for pinned note");
        };
        let win1 = Id::unique();
        st.register_window(n1, win1);
        let _ = st.update(StickiesMsg::TogglePin(n1));

        let (_, spawn2) = st.update(StickiesMsg::NewSticky);
        let StickyAction::Spawn { note_id: n2, .. } = spawn2 else {
            panic!("expected Spawn for unpinned note");
        };
        let win2 = Id::unique();
        st.register_window(n2, win2);

        // Settle initial entrance animations to 0 Hz idle
        let mut t = Instant::now();
        assert_eq!(st.tick_animations(t), StickyAction::None);
        for _ in 0..4 {
            t += Duration::from_millis(35);
            let _ = st.tick_animations(t);
        }
        assert!(!st.is_animating());
        assert_eq!(st.notes.get(&n1).unwrap().fade.opacity(), 1.0);
        assert_eq!(st.notes.get(&n2).unwrap().fade.opacity(), 1.0);

        // Close dashboard -> unpinned note 2 begins hide fade; pinned note 1 unaffected
        let (_, act) = st.update(StickiesMsg::DashboardOpen(false));
        assert_eq!(act, StickyAction::BeginHide { id: win2 });
        assert!(st.is_animating());
        assert!(st.is_window_hiding(win2));
        assert!(!st.is_window_hiding(win1));
        assert_eq!(st.notes.get(&n1).unwrap().fade.opacity(), 1.0);

        // Reopen mid-hide -> restores existing window without respawn and settles cleanly
        t += Duration::from_millis(35);
        assert_eq!(st.tick_animations(t), StickyAction::None);
        let (_, restore_act) = st.update(StickiesMsg::DashboardOpen(true));
        assert_eq!(
            restore_act,
            StickyAction::RestoreSurface {
                id: win2,
                w: 270,
                h: 250,
            }
        );
        assert!(!st.is_window_hiding(win2));
        assert_eq!(st.tick_animations(t), StickyAction::None);
        for _ in 0..4 {
            t += Duration::from_millis(35);
            let _ = st.tick_animations(t);
        }
        assert!(!st.is_animating());
        assert_eq!(st.notes.get(&n2).unwrap().fade.opacity(), 1.0);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn sticky_drag_clamps_to_active_monitor_bounds() {
        let path = temp_store_path("drag_clamp");
        let mut st = StickiesState::load_from_path(path.clone());
        st.monitor_bounds = (1280, 720);
        let _ = st.update(StickiesMsg::DashboardOpen(true));
        let (_, spawn) = st.update(StickiesMsg::NewSticky);
        let StickyAction::Spawn { note_id, .. } = spawn else {
            panic!("expected Spawn");
        };
        let win = Id::unique();
        st.register_window(note_id, win);

        let _ = st.update(StickiesMsg::MoveStart(note_id, Point::new(40.0, 12.0)));
        let (_, move_act) = st.update(StickiesMsg::MoveUpdate(note_id, Point::new(5000.0, 5000.0)));
        assert_eq!(
            move_act,
            StickyAction::Move {
                id: win,
                x: 1280 - 270,
                y: 720 - 250,
            }
        );
        let _ = st.update(StickiesMsg::MoveEnd(note_id));
        let _ = fs::remove_file(&path);
    }
}
