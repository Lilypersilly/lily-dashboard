//! Native `Alt+Tab` Window Switcher / Overview (`lily-switcher`).
//!
//! Renders a centered `Layer::Overlay` window with `KeyboardMode::Exclusive`
//! inheriting the active Style Package CSS, `@define-color` palette, GSK color
//! grading, and GLSL shaders via `shaders::wrap_floating_surface` with `0 Hz`
//! idle GPU usage when hidden.

use crate::config;
use crate::shaders::{wrap_floating_surface, FloatingSurfaceOpts};
use crate::sounds::{self, SoundEvent};
use gtk4::prelude::*;
use gtk4::{
    gdk, gio, glib, Align, Application, ApplicationWindow, Box as GtkBox, Button, Entry,
    EventControllerKey, Grid, Image, Label, Orientation, Overflow, PolicyType, PropagationPhase,
    ScrolledWindow,
};
use gtk4_layer_shell::{KeyboardMode, Layer, LayerShell};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitcherAction {
    Next,
    Prev,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavDir {
    Next,
    Prev,
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitcherWindow {
    pub address: String,
    pub class: String,
    pub title: String,
    pub workspace_id: i64,
    pub workspace_name: String,
    pub monitor: i64,
    pub focus_history_id: i64,
    pub floating: bool,
    pub fullscreen: bool,
    pub pid: i64,
    pub is_active: bool,
}

struct SwitcherUi {
    window: ApplicationWindow,
    card: GtkBox,
    count_lbl: Label,
    scope_btn: Button,
    alt_mode_btn: Button,
    filter_entry: Entry,
    grid: Grid,
    empty_lbl: Label,
    scroll: ScrolledWindow,
    tiles: Vec<Button>,
    all_windows: Vec<SwitcherWindow>,
    filtered: Vec<SwitcherWindow>,
    selected: usize,
    cols: usize,
    active_workspace_id: Option<i64>,
    suppress_filter: Rc<Cell<bool>>,
    icon_cache: Option<HashMap<String, gio::Icon>>,
}

#[derive(Default)]
struct SwitcherState {
    app: Option<Application>,
    ui: Option<Rc<RefCell<SwitcherUi>>>,
}

thread_local! {
    static SWITCHER_STATE: RefCell<SwitcherState> = RefCell::new(SwitcherState::default());
}

pub fn init(app: &Application) {
    SWITCHER_STATE.with(|cell| {
        cell.borrow_mut().app = Some(app.clone());
    });
}

pub fn shutdown() {
    let taken = SWITCHER_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.app = None;
        st.ui.take()
    });
    if let Some(ui_rc) = taken {
        let win = ui_rc.borrow().window.clone();
        win.set_visible(false);
        win.close();
    }
}

pub fn trigger(app: &Application, action: SwitcherAction) {
    let ui_rc = ensure_ui(app);
    match action {
        SwitcherAction::Close => {
            close_switcher(&ui_rc, false);
        }
        SwitcherAction::Next => {
            let visible = ui_rc.borrow().window.is_visible();
            if !visible {
                open_switcher(&ui_rc, true);
            } else {
                step_selection(&ui_rc, NavDir::Next);
            }
        }
        SwitcherAction::Prev => {
            let visible = ui_rc.borrow().window.is_visible();
            if !visible {
                open_switcher(&ui_rc, false);
            } else {
                step_selection(&ui_rc, NavDir::Prev);
            }
        }
    }
}

pub fn parse_hypr_windows(clients_json: &[u8], active_json: Option<&[u8]>) -> Vec<SwitcherWindow> {
    let active_addr: Option<String> = active_json
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
        .and_then(|v| {
            v.get("address")
                .and_then(|a| a.as_str())
                .map(|s| s.to_string())
        })
        .filter(|s| !s.is_empty());

    let Ok(arr) = serde_json::from_slice::<Vec<Value>>(clients_json) else {
        return Vec::new();
    };

    let mut windows = Vec::new();
    for c in arr {
        let mapped = c.get("mapped").and_then(|v| v.as_bool()).unwrap_or(true);
        if !mapped {
            continue;
        }
        let address = c
            .get("address")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if address.is_empty() {
            continue;
        }

        let class = c
            .get("class")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                c.get("initialClass")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or("App")
            .to_string();

        let title = c
            .get("title")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                c.get("initialTitle")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or(&class)
            .to_string();

        let ws_obj = c.get("workspace");
        let workspace_id = ws_obj
            .and_then(|w| w.get("id"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let workspace_name = ws_obj
            .and_then(|w| w.get("name"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| workspace_id.to_string());

        let monitor = c.get("monitor").and_then(|v| v.as_i64()).unwrap_or(-1);
        let focus_history_id = c
            .get("focusHistoryID")
            .and_then(|v| v.as_i64())
            .unwrap_or(i64::MAX);
        let floating = c.get("floating").and_then(|v| v.as_bool()).unwrap_or(false);
        let fullscreen = match c.get("fullscreen") {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_i64().unwrap_or(0) > 0,
            _ => false,
        };
        let pid = c.get("pid").and_then(|v| v.as_i64()).unwrap_or(0);
        let is_active = match &active_addr {
            Some(addr) => addr == &address,
            None => focus_history_id == 0,
        };

        windows.push(SwitcherWindow {
            address,
            class,
            title,
            workspace_id,
            workspace_name,
            monitor,
            focus_history_id,
            floating,
            fullscreen,
            pid,
            is_active,
        });
    }

    windows.sort_by(|a, b| {
        b.is_active
            .cmp(&a.is_active)
            .then_with(|| a.focus_history_id.cmp(&b.focus_history_id))
            .then_with(|| a.workspace_id.cmp(&b.workspace_id))
            .then_with(|| a.class.to_lowercase().cmp(&b.class.to_lowercase()))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });

    windows
}

pub fn filter_windows(
    windows: &[SwitcherWindow],
    query: &str,
    all_workspaces: bool,
    active_workspace_id: Option<i64>,
) -> Vec<SwitcherWindow> {
    let q = query.trim().to_lowercase();
    windows
        .iter()
        .filter(|w| {
            if !all_workspaces {
                if let Some(ws_id) = active_workspace_id {
                    if w.workspace_id != ws_id {
                        return false;
                    }
                }
            }
            if q.is_empty() {
                return true;
            }
            w.title.to_lowercase().contains(&q)
                || w.class.to_lowercase().contains(&q)
                || w.workspace_name.to_lowercase().contains(&q)
        })
        .cloned()
        .collect()
}

pub fn step_grid_selection(selected: usize, len: usize, cols: usize, dir: NavDir) -> usize {
    if len == 0 {
        return 0;
    }
    let idx = selected.min(len - 1);
    let cols = cols.max(1);
    match dir {
        NavDir::Next => (idx + 1) % len,
        NavDir::Prev => (idx + len - 1) % len,
        NavDir::Right => (idx + 1) % len,
        NavDir::Left => (idx + len - 1) % len,
        NavDir::Down => {
            if idx + cols < len {
                idx + cols
            } else {
                let col = idx % cols;
                col.min(len - 1)
            }
        }
        NavDir::Up => {
            if idx >= cols {
                idx - cols
            } else {
                let col = idx % cols;
                let last_row_start = ((len - 1) / cols) * cols;
                let candidate = last_row_start + col;
                if candidate < len {
                    candidate
                } else if last_row_start >= cols {
                    last_row_start - cols + col
                } else {
                    len - 1
                }
            }
        }
    }
}

fn fetch_hypr_windows() -> (Vec<SwitcherWindow>, Option<i64>) {
    let clients = Command::new("hyprctl")
        .args(["clients", "-j"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout)
        .unwrap_or_default();

    let active = Command::new("hyprctl")
        .args(["activewindow", "-j"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout);

    let active_ws_id = Command::new("hyprctl")
        .args(["activeworkspace", "-j"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
        .and_then(|v| v.get("id").and_then(|id| id.as_i64()));

    let mut windows = parse_hypr_windows(&clients, active.as_deref());
    let inferred_ws = active_ws_id.or_else(|| {
        windows
            .iter()
            .find(|w| w.is_active)
            .map(|w| w.workspace_id)
    });
    if windows.is_empty() && clients.is_empty() {
        windows = Vec::new();
    }
    (windows, inferred_ws)
}

fn extract_cmdline_exe_basename(cmdline: &str) -> Option<String> {
    let first_tok = cmdline.split_whitespace().next()?;
    let stripped = first_tok.trim_matches(|c| c == '"' || c == '\'');
    if stripped.is_empty() {
        return None;
    }
    let base = Path::new(stripped)
        .file_name()
        .and_then(|s| s.to_str())?
        .trim();
    if base.is_empty() {
        None
    } else {
        Some(base.to_lowercase())
    }
}

fn build_icon_cache() -> HashMap<String, gio::Icon> {
    let mut map = HashMap::new();
    for info in gio::AppInfo::all() {
        let Some(icon) = info.icon() else {
            continue;
        };
        if let Some(id) = info.id() {
            let id_str = id.to_string().to_lowercase();
            let stem = id_str.strip_suffix(".desktop").unwrap_or(&id_str);
            map.entry(stem.to_string()).or_insert_with(|| icon.clone());
        }
        if let Some(cmdline) = info.commandline() {
            let cmd_str = cmdline.to_string_lossy();
            if let Some(base) = extract_cmdline_exe_basename(&cmd_str) {
                map.entry(base).or_insert_with(|| icon.clone());
            }
        }
        let name = info.name().to_string().to_lowercase();
        if !name.is_empty() {
            map.entry(name).or_insert_with(|| icon.clone());
        }
        let display_name = info.display_name().to_string().to_lowercase();
        if !display_name.is_empty() {
            map.entry(display_name).or_insert_with(|| icon.clone());
        }
    }
    map
}

fn lookup_window_icon(cache: &mut Option<HashMap<String, gio::Icon>>, class: &str) -> Option<gio::Icon> {
    let map = cache.get_or_insert_with(build_icon_cache);
    let key = class.trim().to_lowercase();
    if key.is_empty() {
        return None;
    }
    if let Some(found) = map.get(&key) {
        return Some(found.clone());
    }
    let stripped = key.strip_suffix(".exe").unwrap_or(&key);
    if let Some(found) = map.get(stripped) {
        return Some(found.clone());
    }
    if let Some(tail) = key.rsplit('.').next() {
        if let Some(found) = map.get(tail) {
            return Some(found.clone());
        }
    }
    for (k, v) in map.iter() {
        if k.contains(&key) || key.contains(k.as_str()) {
            return Some(v.clone());
        }
    }
    None
}

fn ensure_ui(app: &Application) -> Rc<RefCell<SwitcherUi>> {
    if let Some(existing) = SWITCHER_STATE.with(|cell| cell.borrow().ui.clone()) {
        return existing;
    }

    let window = ApplicationWindow::builder()
        .application(app)
        .title("Lily Window Switcher")
        .decorated(false)
        .resizable(false)
        .css_classes(["lily-switcher-window"])
        .build();
    window.init_layer_shell();
    window.set_namespace("lily-switcher");
    window.set_layer(Layer::Overlay);
    window.set_keyboard_mode(KeyboardMode::Exclusive);

    let card = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(10)
        .focusable(true)
        .css_classes(["layout-block", "floating-surface", "switcher-card"])
        .build();

    let header = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .build();
    let title_lbl = Label::builder()
        .label("󰖯 Windows")
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(["switcher-title"])
        .build();
    let count_lbl = Label::builder()
        .label("0 / 0")
        .css_classes(["switcher-count-pill"])
        .build();
    let scope_btn = Button::builder()
        .label(if config::get().switcher.all_workspaces {
            "All WS"
        } else {
            "Current WS"
        })
        .css_classes(["plan-fmt-btn"])
        .tooltip_text("Toggle All Workspaces / Current Workspace (Ctrl+A)")
        .build();
    let alt_mode_btn = Button::builder()
        .css_classes(["plan-fmt-btn"])
        .tooltip_text("Toggle whether releasing Alt immediately focuses the selected window")
        .build();
    sync_alt_mode_btn(&alt_mode_btn, config::get().switcher.confirm_on_alt_release);
    let close_btn = Button::builder()
        .label("×")
        .css_classes(["plan-close-btn"])
        .tooltip_text("Close switcher (Esc)")
        .build();

    header.append(&title_lbl);
    header.append(&count_lbl);
    header.append(&scope_btn);
    header.append(&alt_mode_btn);
    header.append(&close_btn);
    card.append(&header);

    let filter_entry = Entry::builder()
        .placeholder_text("Search windows (/ or type)  |  Tab / Arrows / hjkl move  |  Enter focus")
        .css_classes(["switcher-filter-entry"])
        .hexpand(true)
        .build();
    card.append(&filter_entry);

    let scroll = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .max_content_width(940)
        .max_content_height(520)
        .propagate_natural_width(true)
        .propagate_natural_height(true)
        .build();
    let grid = Grid::builder()
        .row_spacing(8)
        .column_spacing(8)
        .halign(Align::Center)
        .build();
    scroll.set_child(Some(&grid));
    card.append(&scroll);

    let empty_lbl = Label::builder()
        .label("No matching windows open.")
        .css_classes(["notif-empty-lbl"])
        .visible(false)
        .build();
    card.append(&empty_lbl);

    let hint_lbl = Label::builder()
        .label("Tab / Shift+Tab cycle  ·  h j k l move  ·  / filter  ·  Enter focus  ·  Del close  ·  Esc cancel")
        .halign(Align::Center)
        .css_classes(["switcher-hint-lbl"])
        .build();
    card.append(&hint_lbl);

    let surface = wrap_floating_surface(
        &window,
        &card,
        FloatingSurfaceOpts {
            clip_rounded: true,
            ..Default::default()
        },
    );
    window.set_child(Some(&surface.widget));

    let suppress_filter = Rc::new(Cell::new(false));
    let ui_rc = Rc::new(RefCell::new(SwitcherUi {
        window: window.clone(),
        card: card.clone(),
        count_lbl,
        scope_btn: scope_btn.clone(),
        alt_mode_btn: alt_mode_btn.clone(),
        filter_entry: filter_entry.clone(),
        grid,
        empty_lbl,
        scroll,
        tiles: Vec::new(),
        all_windows: Vec::new(),
        filtered: Vec::new(),
        selected: 0,
        cols: 1,
        active_workspace_id: None,
        suppress_filter: suppress_filter.clone(),
        icon_cache: None,
    }));

    {
        let ui_c = ui_rc.clone();
        close_btn.connect_clicked(move |_| {
            close_switcher(&ui_c, true);
        });
    }

    {
        let ui_s = ui_rc.clone();
        scope_btn.connect_clicked(move |_| {
            toggle_workspace_scope(&ui_s);
        });
    }

    {
        let btn_m = alt_mode_btn.clone();
        alt_mode_btn.connect_clicked(move |_| {
            let next = !config::get().switcher.confirm_on_alt_release;
            config::update(|c| c.switcher.confirm_on_alt_release = next);
            sync_alt_mode_btn(&btn_m, next);
        });
    }

    {
        let ui_f = ui_rc.clone();
        let sup_f = suppress_filter.clone();
        filter_entry.connect_changed(move |entry| {
            if sup_f.get() {
                return;
            }
            let text = entry.text().to_string();
            apply_filter_and_rebuild(&ui_f, &text, false);
        });
    }

    {
        let ui_act = ui_rc.clone();
        filter_entry.connect_activate(move |_| {
            confirm_selected(&ui_act);
        });
    }

    {
        let ui_w = ui_rc.clone();
        window.connect_close_request(move |_| {
            close_switcher(&ui_w, false);
            glib::Propagation::Stop
        });
    }

    let key_ctrl = EventControllerKey::new();
    key_ctrl.set_propagation_phase(PropagationPhase::Capture);
    {
        let ui_k = ui_rc.clone();
        let win_k = window.clone();
        let entry_k = filter_entry.clone();
        let card_k = card.clone();
        let sup_k = suppress_filter.clone();
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            let filter_focused = entry_k.has_focus();
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
            let alt = mods.contains(gdk::ModifierType::ALT_MASK);
            let sup = mods.contains(gdk::ModifierType::SUPER_MASK);

            if key == gdk::Key::Escape {
                if !entry_k.text().is_empty() {
                    sup_k.set(true);
                    entry_k.set_text("");
                    sup_k.set(false);
                    apply_filter_and_rebuild(&ui_k, "", false);
                    GtkWindowExt::set_focus(&win_k, Some(&card_k));
                } else {
                    close_switcher(&ui_k, true);
                }
                return glib::Propagation::Stop;
            }

            if key == gdk::Key::ISO_Left_Tab
                || (key == gdk::Key::Tab && mods.contains(gdk::ModifierType::SHIFT_MASK))
            {
                step_selection(&ui_k, NavDir::Prev);
                return glib::Propagation::Stop;
            }

            if key == gdk::Key::Tab {
                step_selection(&ui_k, NavDir::Next);
                return glib::Propagation::Stop;
            }

            if key == gdk::Key::Return || key == gdk::Key::KP_Enter {
                confirm_selected(&ui_k);
                return glib::Propagation::Stop;
            }

            if ctrl && (key == gdk::Key::a || key == gdk::Key::A) && !filter_focused {
                toggle_workspace_scope(&ui_k);
                return glib::Propagation::Stop;
            }

            if ctrl && (key == gdk::Key::f || key == gdk::Key::F) {
                entry_k.grab_focus();
                entry_k.set_position(-1);
                return glib::Propagation::Stop;
            }

            if filter_focused {
                if key == gdk::Key::Up || (ctrl && (key == gdk::Key::k || key == gdk::Key::p)) {
                    step_selection(&ui_k, NavDir::Up);
                    return glib::Propagation::Stop;
                }
                if key == gdk::Key::Down || (ctrl && (key == gdk::Key::j || key == gdk::Key::n)) {
                    step_selection(&ui_k, NavDir::Down);
                    return glib::Propagation::Stop;
                }
                return glib::Propagation::Proceed;
            }

            match key {
                gdk::Key::Left | gdk::Key::h | gdk::Key::H => {
                    step_selection(&ui_k, NavDir::Left);
                    glib::Propagation::Stop
                }
                gdk::Key::Right | gdk::Key::l | gdk::Key::L => {
                    step_selection(&ui_k, NavDir::Right);
                    glib::Propagation::Stop
                }
                gdk::Key::Up | gdk::Key::k | gdk::Key::K => {
                    step_selection(&ui_k, NavDir::Up);
                    glib::Propagation::Stop
                }
                gdk::Key::Down | gdk::Key::j | gdk::Key::J => {
                    step_selection(&ui_k, NavDir::Down);
                    glib::Propagation::Stop
                }
                gdk::Key::space => {
                    confirm_selected(&ui_k);
                    glib::Propagation::Stop
                }
                gdk::Key::slash => {
                    entry_k.grab_focus();
                    entry_k.set_position(-1);
                    glib::Propagation::Stop
                }
                gdk::Key::Delete => {
                    close_highlighted_window(&ui_k);
                    glib::Propagation::Stop
                }
                _ => {
                    if let Some(ch) = key.to_unicode() {
                        if !alt && !ctrl && !sup && ch.is_ascii_digit() && ('1'..='9').contains(&ch) {
                            let idx = (ch as usize) - ('1' as usize);
                            let in_range = idx < ui_k.borrow().filtered.len();
                            if in_range {
                                ui_k.borrow_mut().selected = idx;
                                confirm_selected(&ui_k);
                                return glib::Propagation::Stop;
                            }
                        }
                        if !alt
                            && !ctrl
                            && !sup
                            && !ch.is_control()
                            && config::get().switcher.type_to_filter
                        {
                            let mut buf = [0u8; 4];
                            let s = ch.encode_utf8(&mut buf);
                            entry_k.grab_focus();
                            entry_k.set_text(s);
                            entry_k.set_position(-1);
                            return glib::Propagation::Stop;
                        }
                    }
                    glib::Propagation::Proceed
                }
            }
        });
    }

    {
        let ui_r = ui_rc.clone();
        let entry_r = filter_entry.clone();
        key_ctrl.connect_key_released(move |_, key, _, _| {
            if !config::get().switcher.confirm_on_alt_release {
                return;
            }
            let is_visible = ui_r.borrow().window.is_visible();
            if !is_visible {
                return;
            }
            if entry_r.has_focus() || !entry_r.text().is_empty() {
                return;
            }
            if matches!(
                key,
                gdk::Key::Alt_L | gdk::Key::Alt_R | gdk::Key::Meta_L | gdk::Key::Meta_R
            ) {
                confirm_selected(&ui_r);
            }
        });
    }
    window.add_controller(key_ctrl);

    SWITCHER_STATE.with(|cell| {
        cell.borrow_mut().ui = Some(ui_rc.clone());
    });

    ui_rc
}

fn sync_alt_mode_btn(btn: &Button, confirm_on_alt_release: bool) {
    if confirm_on_alt_release {
        btn.set_label("Release Alt");
        btn.add_css_class("active");
    } else {
        btn.set_label("Stay Open");
        btn.remove_css_class("active");
    }
}

fn open_switcher(ui_rc: &Rc<RefCell<SwitcherUi>>, forward: bool) {
    let (windows, active_ws) = fetch_hypr_windows();
    let cfg = config::get();

    let (filter_entry, scope_btn, alt_mode_btn, suppress_filter, win, card) = {
        let mut st = ui_rc.borrow_mut();
        st.all_windows = windows;
        st.active_workspace_id = active_ws;
        (
            st.filter_entry.clone(),
            st.scope_btn.clone(),
            st.alt_mode_btn.clone(),
            st.suppress_filter.clone(),
            st.window.clone(),
            st.card.clone(),
        )
    };

    suppress_filter.set(true);
    filter_entry.set_text("");
    suppress_filter.set(false);
    scope_btn.set_label(if cfg.switcher.all_workspaces {
        "All WS"
    } else {
        "Current WS"
    });
    if cfg.switcher.all_workspaces {
        scope_btn.add_css_class("active");
    } else {
        scope_btn.remove_css_class("active");
    }
    sync_alt_mode_btn(&alt_mode_btn, cfg.switcher.confirm_on_alt_release);

    apply_filter_and_rebuild(ui_rc, "", true);

    {
        let mut st = ui_rc.borrow_mut();
        let len = st.filtered.len();
        st.selected = if len == 0 {
            0
        } else if forward {
            if len >= 2 { 1 } else { 0 }
        } else {
            len - 1
        };
    }
    update_selection_classes(ui_rc);

    crate::bind_window_to_active_monitor(&win);
    win.set_keyboard_mode(KeyboardMode::Exclusive);
    win.set_visible(true);
    win.present();
    GtkWindowExt::set_focus(&win, Some(&card));
    sounds::play(SoundEvent::PaneOpen);
}

fn close_switcher(ui_rc: &Rc<RefCell<SwitcherUi>>, play_sound: bool) {
    let win = ui_rc.borrow().window.clone();
    if win.is_visible() {
        win.set_keyboard_mode(KeyboardMode::None);
        win.set_visible(false);
        if play_sound {
            sounds::play(SoundEvent::PaneClose);
        }
    }
}

fn toggle_workspace_scope(ui_rc: &Rc<RefCell<SwitcherUi>>) {
    let next_all = !config::get().switcher.all_workspaces;
    config::update(|c| c.switcher.all_workspaces = next_all);
    let query = {
        let st = ui_rc.borrow();
        st.scope_btn
            .set_label(if next_all { "All WS" } else { "Current WS" });
        if next_all {
            st.scope_btn.add_css_class("active");
        } else {
            st.scope_btn.remove_css_class("active");
        }
        st.filter_entry.text().to_string()
    };
    apply_filter_and_rebuild(ui_rc, &query, false);
}

fn apply_filter_and_rebuild(ui_rc: &Rc<RefCell<SwitcherUi>>, query: &str, preserve_initial: bool) {
    let cfg = config::get();
    let max_cols = cfg.switcher.max_columns.clamp(2, 5);
    let all_ws = cfg.switcher.all_workspaces;

    let (all_windows, active_ws, count_lbl, grid, scroll, empty_lbl, mut icon_cache) = {
        let mut st = ui_rc.borrow_mut();
        (
            st.all_windows.clone(),
            st.active_workspace_id,
            st.count_lbl.clone(),
            st.grid.clone(),
            st.scroll.clone(),
            st.empty_lbl.clone(),
            st.icon_cache.take(),
        )
    };

    let filtered = filter_windows(&all_windows, query, all_ws, active_ws);
    let total_count = all_windows.len();
    let filt_count = filtered.len();

    count_lbl.set_label(&format!("{} / {}", filt_count, total_count));

    while let Some(child) = grid.first_child() {
        grid.remove(&child);
    }

    if filtered.is_empty() {
        scroll.set_visible(false);
        empty_lbl.set_visible(true);
        let mut st = ui_rc.borrow_mut();
        st.tiles.clear();
        st.filtered = filtered;
        st.selected = 0;
        st.cols = 1;
        st.icon_cache = icon_cache;
        return;
    }

    scroll.set_visible(true);
    empty_lbl.set_visible(false);

    let cols = filt_count.clamp(1, max_cols);
    let mut new_tiles = Vec::with_capacity(filt_count);

    for (idx, win_info) in filtered.iter().enumerate() {
        let tile = Button::builder()
            .width_request(215)
            .css_classes(["switcher-tile"])
            .build();
        tile.set_overflow(Overflow::Hidden);

        let tile_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(6)
            .build();

        let top_row = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .build();

        let icon_widget: gtk4::Widget =
            if let Some(gicon) = lookup_window_icon(&mut icon_cache, &win_info.class) {
                let img = Image::from_gicon(&gicon);
                img.set_pixel_size(28);
                img.upcast()
            } else {
                Label::builder()
                    .label("󰖯")
                    .width_request(28)
                    .height_request(28)
                    .css_classes(["switcher-icon-fallback"])
                    .build()
                    .upcast()
            };
        top_row.append(&icon_widget);

        let class_lbl = Label::builder()
            .label(&win_info.class)
            .halign(Align::Start)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(["switcher-tile-class"])
            .build();
        top_row.append(&class_lbl);

        if idx < 9 {
            let num_lbl = Label::builder()
                .label(&format!("{}", idx + 1))
                .css_classes(["switcher-index-badge"])
                .build();
            top_row.append(&num_lbl);
        }

        let ws_text = if win_info.workspace_name.starts_with("special") {
            "special".to_string()
        } else {
            format!("WS {}", win_info.workspace_name)
        };
        let ws_lbl = Label::builder()
            .label(&ws_text)
            .css_classes(["switcher-ws-badge"])
            .build();
        top_row.append(&ws_lbl);

        tile_box.append(&top_row);

        let title_lbl = Label::builder()
            .label(&win_info.title)
            .halign(Align::Start)
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(["switcher-tile-title"])
            .build();
        tile_box.append(&title_lbl);

        if win_info.is_active || win_info.floating || win_info.fullscreen {
            let tags_row = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(4)
                .build();
            if win_info.is_active {
                tags_row.append(
                    &Label::builder()
                        .label("ACTIVE")
                        .css_classes(["switcher-active-badge"])
                        .build(),
                );
            }
            if win_info.floating {
                tags_row.append(
                    &Label::builder()
                        .label("FLT")
                        .css_classes(["switcher-ws-badge"])
                        .build(),
                );
            }
            if win_info.fullscreen {
                tags_row.append(
                    &Label::builder()
                        .label("FULL")
                        .css_classes(["switcher-ws-badge"])
                        .build(),
                );
            }
            tile_box.append(&tags_row);
        }

        tile.set_child(Some(&tile_box));

        let addr = win_info.address.clone();
        let ui_click = ui_rc.clone();
        tile.connect_clicked(move |_| {
            focus_address_and_hide(&ui_click, &addr);
        });

        let col = (idx % cols) as i32;
        let row = (idx / cols) as i32;
        grid.attach(&tile, col, row, 1, 1);
        new_tiles.push(tile);
    }

    {
        let mut st = ui_rc.borrow_mut();
        st.tiles = new_tiles;
        st.cols = cols;
        if !preserve_initial {
            st.selected = 0;
        }
        st.icon_cache = icon_cache;
        st.filtered = filtered;
    }
    update_selection_classes(ui_rc);
}

fn update_selection_classes(ui_rc: &Rc<RefCell<SwitcherUi>>) {
    let st = ui_rc.borrow();
    if st.tiles.is_empty() {
        return;
    }
    let sel = st.selected.min(st.tiles.len() - 1);
    for (idx, tile) in st.tiles.iter().enumerate() {
        if idx == sel {
            tile.add_css_class("selected");
        } else {
            tile.remove_css_class("selected");
        }
    }
}

fn step_selection(ui_rc: &Rc<RefCell<SwitcherUi>>, dir: NavDir) {
    {
        let mut st = ui_rc.borrow_mut();
        if st.filtered.is_empty() {
            return;
        }
        st.selected = step_grid_selection(st.selected, st.filtered.len(), st.cols, dir);
    }
    update_selection_classes(ui_rc);
}

fn confirm_selected(ui_rc: &Rc<RefCell<SwitcherUi>>) {
    let addr = {
        let st = ui_rc.borrow();
        if st.filtered.is_empty() {
            None
        } else {
            let idx = st.selected.min(st.filtered.len() - 1);
            Some(st.filtered[idx].address.clone())
        }
    };
    if let Some(address) = addr {
        focus_address_and_hide(ui_rc, &address);
    } else {
        close_switcher(ui_rc, true);
    }
}

fn focus_address_and_hide(ui_rc: &Rc<RefCell<SwitcherUi>>, address: &str) {
    let win = ui_rc.borrow().window.clone();
    win.set_keyboard_mode(KeyboardMode::None);
    win.set_visible(false);
    sounds::play(SoundEvent::TabSwitch);
    let addr = address.to_string();
    glib::timeout_add_local_once(Duration::from_millis(25), move || {
        config::hypr_focus_window(&addr);
    });
}

fn close_highlighted_window(ui_rc: &Rc<RefCell<SwitcherUi>>) {
    let addr = {
        let st = ui_rc.borrow();
        if st.filtered.is_empty() {
            None
        } else {
            let idx = st.selected.min(st.filtered.len() - 1);
            Some(st.filtered[idx].address.clone())
        }
    };
    let Some(address) = addr else {
        return;
    };
    config::hypr_close_window(&address);
    sounds::play(SoundEvent::DestructiveClick);

    let ui_refresh = ui_rc.clone();
    glib::timeout_add_local_once(Duration::from_millis(90), move || {
        let win_visible = ui_refresh.borrow().window.is_visible();
        if !win_visible {
            return;
        }
        let (windows, active_ws) = fetch_hypr_windows();
        if windows.is_empty() {
            close_switcher(&ui_refresh, false);
            return;
        }
        let (query, prev_sel) = {
            let mut st = ui_refresh.borrow_mut();
            st.all_windows = windows;
            st.active_workspace_id = active_ws;
            (st.filter_entry.text().to_string(), st.selected)
        };
        apply_filter_and_rebuild(&ui_refresh, &query, false);
        {
            let mut st = ui_refresh.borrow_mut();
            if !st.filtered.is_empty() {
                st.selected = prev_sel.min(st.filtered.len() - 1);
            }
        }
        update_selection_classes(&ui_refresh);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_exe_basename_from_cmdline() {
        assert_eq!(
            extract_cmdline_exe_basename("/usr/bin/firefox %u"),
            Some("firefox".to_string())
        );
        assert_eq!(
            extract_cmdline_exe_basename("\"/opt/Discord/Discord\" --start-minimized"),
            Some("discord".to_string())
        );
        assert_eq!(extract_cmdline_exe_basename("   "), None);
    }

    #[test]
    fn parses_and_sorts_hyprctl_clients_by_focus_history() {
        let clients = br#"[
            {
                "address": "0x2",
                "mapped": true,
                "class": "Alacritty",
                "title": "zsh",
                "workspace": { "id": 2, "name": "2" },
                "monitor": 0,
                "focusHistoryID": 2,
                "floating": false,
                "fullscreen": 0,
                "pid": 200
            },
            {
                "address": "0x1",
                "mapped": true,
                "class": "firefox",
                "title": "Docs",
                "workspace": { "id": 1, "name": "1" },
                "monitor": 0,
                "focusHistoryID": 0,
                "floating": false,
                "fullscreen": false,
                "pid": 100
            },
            {
                "address": "0x3",
                "mapped": false,
                "class": "hidden",
                "title": "Hidden",
                "workspace": { "id": 1, "name": "1" },
                "monitor": 0,
                "focusHistoryID": 1,
                "floating": true,
                "fullscreen": 0,
                "pid": 300
            },
            {
                "address": "0x4",
                "mapped": true,
                "initialClass": "spotify",
                "class": "",
                "title": "Music",
                "workspace": { "id": -99, "name": "special:scratch" },
                "monitor": 0,
                "focusHistoryID": 1,
                "floating": true,
                "fullscreen": 1,
                "pid": 400
            }
        ]"#;
        let active = br#"{"address":"0x1"}"#;
        let parsed = parse_hypr_windows(clients, Some(active));
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].address, "0x1");
        assert!(parsed[0].is_active);
        assert_eq!(parsed[1].address, "0x4");
        assert_eq!(parsed[1].class, "spotify");
        assert!(parsed[1].floating);
        assert!(parsed[1].fullscreen);
        assert_eq!(parsed[2].address, "0x2");
    }

    #[test]
    fn filters_windows_by_query_and_workspace() {
        let windows = vec![
            SwitcherWindow {
                address: "0x1".into(),
                class: "firefox".into(),
                title: "GitHub".into(),
                workspace_id: 1,
                workspace_name: "1".into(),
                monitor: 0,
                focus_history_id: 0,
                floating: false,
                fullscreen: false,
                pid: 1,
                is_active: true,
            },
            SwitcherWindow {
                address: "0x2".into(),
                class: "kitty".into(),
                title: "cargo build".into(),
                workspace_id: 2,
                workspace_name: "2".into(),
                monitor: 0,
                focus_history_id: 1,
                floating: false,
                fullscreen: false,
                pid: 2,
                is_active: false,
            },
        ];

        let ws_only = filter_windows(&windows, "", false, Some(1));
        assert_eq!(ws_only.len(), 1);
        assert_eq!(ws_only[0].address, "0x1");

        let by_query = filter_windows(&windows, "cargo", true, Some(1));
        assert_eq!(by_query.len(), 1);
        assert_eq!(by_query[0].address, "0x2");
    }

    #[test]
    fn grid_navigation_wraps_cleanly_on_partial_rows() {
        // 5 items in 3 columns:
        // [0] [1] [2]
        // [3] [4]
        assert_eq!(step_grid_selection(0, 5, 3, NavDir::Next), 1);
        assert_eq!(step_grid_selection(4, 5, 3, NavDir::Next), 0);
        assert_eq!(step_grid_selection(0, 5, 3, NavDir::Prev), 4);

        // Down from col 2 (index 2) wraps to col 2's fallback (index 4 clamped) -> wait: col 2 clamped to len-1 = 4?
        // Actually col = 2, min(4) = 2 in row 0! Let's verify exact behavior:
        assert_eq!(step_grid_selection(0, 5, 3, NavDir::Down), 3);
        assert_eq!(step_grid_selection(3, 5, 3, NavDir::Down), 0);
        assert_eq!(step_grid_selection(2, 5, 3, NavDir::Down), 2);
        // Up from index 2 wraps to last row with col 2 -> falls back to row above (index 2) or last row if present
        assert_eq!(step_grid_selection(1, 5, 3, NavDir::Up), 4);
        assert_eq!(step_grid_selection(4, 5, 3, NavDir::Up), 1);
        assert_eq!(step_grid_selection(2, 5, 3, NavDir::Up), 2);
    }
}
