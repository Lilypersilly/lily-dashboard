#![allow(dead_code)]

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::renderer::{self, Renderer as _};
use iced::advanced::text::{self as adv_text, Renderer as _, Text};
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::{Clipboard, Shell, Widget};
use iced::futures::channel::mpsc as futures_mpsc;
use iced::futures::{SinkExt, StreamExt};
use iced::widget::{column, container, mouse_area, row, text, Space};
use iced::{
    border, stream, Alignment, Background, Border, Color, Element, Event, Font, Length, Point,
    Rectangle, Size, Subscription, Task,
};
use zbus::interface;
use zbus::message::Header;
use zbus::object_server::SignalEmitter;

use crate::chrome::spawn_blocking_task;
use crate::core::config::{self, AppConfig};
use crate::core::icons::load_tray_icon;
use crate::core::layout::ResolvedRect;
use crate::core::module::wrap_popover_with_style_shaders;
use crate::core::sounds::{self, SoundEvent};
use crate::shader::{BackdropShader, OverlayShader};
use crate::style::frame::{make_cached_bg_image, rgba_image, CachedBgImage, ImageFit};
use crate::style::widgets::{
    fav_item_btn, icon_text, line_del_btn, primary_btn, section_header,
    sidebar_footer_btn, subnote, themed_scrollable, tray_icon_btn, ws_pill_active_style,
    ws_pill_btn_gliding,
};
use crate::style::StyleTokens;
use crate::widgets::{
    gliding_hash, gliding_indicator, gliding_target, GLIDING_WORKSPACE_DURATION,
};

// ==========================================
// DATA MODELS
// ==========================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceItem {
    pub id: i32,
    pub name: String,
    pub active: bool,
}

pub fn workspace_list_signature(workspaces: &[WorkspaceItem]) -> u64 {
    let mut h = DefaultHasher::new();
    workspaces.len().hash(&mut h);
    for ws in workspaces {
        ws.id.hash(&mut h);
        ws.name.hash(&mut h);
    }
    h.finish()
}

#[derive(Clone, Debug, PartialEq)]
pub struct WsWindow {
    pub address: String,
    pub class: String,
    pub title: String,
    pub at: [f64; 2],
    pub size: [f64; 2],
    pub floating: bool,
    pub focused: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MonitorGeom {
    pub id: i64,
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub focused: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WsPreviewData {
    pub ws_id: i32,
    pub ws_name: String,
    pub mon_name: String,
    pub mon_x: f64,
    pub mon_y: f64,
    pub mon_w: f64,
    pub mon_h: f64,
    pub windows: Vec<WsWindow>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProjectedWindowRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub window: WsWindow,
}

#[derive(Clone, Debug)]
pub struct TrayItemInfo {
    pub service: String,
    pub path: String,
    pub title: String,
    pub icon_name: String,
    pub icon_image: Option<Arc<CachedBgImage>>,
    pub icon_fingerprint: u64,
}

impl PartialEq for TrayItemInfo {
    fn eq(&self, other: &Self) -> bool {
        self.service == other.service
            && self.path == other.path
            && self.title == other.title
            && self.icon_name == other.icon_name
            && self.icon_fingerprint == other.icon_fingerprint
            && self.icon_image.as_ref().map(|i| i.id) == other.icon_image.as_ref().map(|i| i.id)
    }
}

impl Eq for TrayItemInfo {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatteryReading {
    pub icon: &'static str,
    pub pct: u8,
    pub tooltip: String,
    pub low: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotifState {
    pub unread: u32,
    pub dnd: bool,
}

#[derive(Clone, Debug)]
pub enum TrayMsg {
    WorkspacesUpdated(Vec<WorkspaceItem>),
    SwitchWorkspace(i32),
    CycleWorkspace(i32),
    RequestWsPreview(i32, String),
    HoverWsPreview(i32, String),
    WsPreviewLoaded(u64, WsPreviewData),
    CloseWsPreview,
    FocusWindow(String),
    CloseWindow(String),
    TrayItemsUpdated(Vec<TrayItemInfo>),
    ActivateTrayItem(String, String),
    OpenTrayItemMenu(String, String, String, Point),
    CloseTrayItemMenu,
    TrayItemContextMenu(String, String),
    TrayItemSecondaryActivate(String, String),
    BatteryUpdated(Option<BatteryReading>),
    NotifUpdated(NotifState),
    NotifClicked,
    NotifToggleDnd,
    PollHardwareAndNotifs,
    ActionDone,
}

#[derive(Clone, Debug, Default)]
pub enum TrayAction {
    #[default]
    None,
    RegionsChanged,
    StatusNote(String),
    DndToggled(bool),
    ToggleNotifCenter,
}

// ==========================================
// STATE
// ==========================================

pub struct TrayState {
    pub workspaces: Vec<WorkspaceItem>,
    pub ws_preview: Option<WsPreviewData>,
    pub ws_preview_anchor: Option<Point>,
    ws_preview_gen: u64,
    pub tray_items: Vec<TrayItemInfo>,
    pub tray_menu: Option<TrayItemMenu>,
    pub battery: Option<BatteryReading>,
    pub notif: NotifState,
}

#[derive(Clone, Debug)]
pub struct TrayItemMenu {
    pub service: String,
    pub path: String,
    pub title: String,
    pub pos: Point,
}

impl Default for TrayState {
    fn default() -> Self {
        Self::new()
    }
}

impl TrayState {
    pub fn new() -> Self {
        Self {
            workspaces: vec![WorkspaceItem {
                id: 1,
                name: "1".to_string(),
                active: true,
            }],
            ws_preview: None,
            ws_preview_anchor: None,
            ws_preview_gen: 0,
            tray_items: Vec::new(),
            tray_menu: None,
            battery: None,
            notif: NotifState::default(),
        }
    }

    pub fn sync_native_notif(&mut self, unread: u32, dnd: bool) {
        self.notif = NotifState { unread, dnd };
    }

    pub fn active_ws_id(&self) -> i32 {
        self.workspaces
            .iter()
            .find(|w| w.active)
            .map(|w| w.id)
            .unwrap_or(1)
    }

    pub fn has_open_popover(&self) -> bool {
        self.ws_preview.is_some() || self.tray_menu.is_some()
    }

    pub fn close_popovers(&mut self) -> bool {
        let had = self.has_open_popover();
        self.ws_preview = None;
        self.ws_preview_anchor = None;
        self.tray_menu = None;
        had
    }

    pub fn refresh_on_open(&self, cfg: &AppConfig) -> Task<TrayMsg> {
        let daemon = cfg.tools.notification_daemon.clone();
        let dnd_cfg = cfg.notifications.dnd;
        Task::batch([
            spawn_blocking_task(|| TrayMsg::WorkspacesUpdated(fetch_workspaces())),
            spawn_blocking_task(|| TrayMsg::BatteryUpdated(read_primary_battery())),
            if daemon == "dunst" || daemon == "mako" || daemon == "native" {
                spawn_blocking_task(move || {
                    TrayMsg::NotifUpdated(fetch_notif_state(&daemon, dnd_cfg))
                })
            } else {
                Task::none()
            },
        ])
    }

    pub fn ws_preview_rect(&self, window_size: Size) -> Option<ResolvedRect> {
        let preview = self.ws_preview.as_ref()?;
        let mw = window_size.width.max(640.0) as i32;
        let mh = window_size.height.max(480.0) as i32;
        let (map_w, map_h) = compute_minimap_size(preview.mon_w, preview.mon_h);
        let rows = preview.windows.len().min(8) as i32;
        let card_w = (map_w.round() as i32 + 24).max(276);
        let card_h = if preview.windows.is_empty() {
            92
        } else {
            64 + map_h.round() as i32 + rows * 32
        }
        .min(mh - 24);
        let anchor = self.ws_preview_anchor.unwrap_or(Point::new(24.0, 58.0));
        let x = (anchor.x.round() as i32).clamp(8, (mw - card_w - 8).max(8));
        let y = (anchor.y.round() as i32).clamp(8, (mh - card_h - 8).max(8));
        Some(ResolvedRect {
            x,
            y,
            w: card_w,
            h: card_h,
        })
    }

    pub fn tray_menu_rect(&self, window_size: Size) -> Option<ResolvedRect> {
        let menu = self.tray_menu.as_ref()?;
        let mw = window_size.width.max(640.0) as i32;
        let mh = window_size.height.max(480.0) as i32;
        let w = 196;
        let h = 128;
        let x = (menu.pos.x.round() as i32).clamp(8, (mw - w - 8).max(8));
        let y = (menu.pos.y.round() as i32).clamp(8, (mh - h - 8).max(8));
        Some(ResolvedRect { x, y, w, h })
    }

    pub fn subscription(
        &self,
        drawer_open: bool,
        ws_always_visible: bool,
        tray_always_visible: bool,
        cfg: &AppConfig,
    ) -> Subscription<TrayMsg> {
        let ws_active = drawer_open || ws_always_visible;
        let tray_active = drawer_open || tray_always_visible;
        if !ws_active && !tray_active {
            return Subscription::none();
        }

        let mut subs = Vec::new();
        if ws_active {
            subs.push(hyprland_workspace_subscription(true));
        }
        if tray_active {
            if cfg.layout.chrome.show_tray {
                subs.push(sni_tray_subscription(true));
            }
            if cfg.layout.chrome.show_status_strip {
                subs.push(iced::time::every(Duration::from_secs(30)).map(|_| {
                    TrayMsg::PollHardwareAndNotifs
                }));
                match cfg.tools.notification_daemon.as_str() {
                    "swaync" => subs.push(swaync_stream_subscription(true)),
                    "dunst" | "mako" => {
                        subs.push(iced::time::every(Duration::from_secs(15)).map(|_| {
                            TrayMsg::PollHardwareAndNotifs
                        }));
                    }
                    _ => {}
                }
            }
        }
        Subscription::batch(subs)
    }

    pub fn update(
        &mut self,
        msg: TrayMsg,
        cfg: &AppConfig,
        cursor_pos: Point,
    ) -> (Task<TrayMsg>, TrayAction) {
        match msg {
            TrayMsg::WorkspacesUpdated(items) => {
                if !items.is_empty() && items != self.workspaces {
                    self.workspaces = items;
                }
                (Task::none(), TrayAction::None)
            }
            TrayMsg::SwitchWorkspace(ws_id) => {
                let had_pop = self.close_popovers();
                sounds::play(SoundEvent::ButtonClick);
                let target = ws_id.to_string();
                let task = spawn_blocking_task(move || {
                    config::hypr_focus_workspace(&target);
                    TrayMsg::WorkspacesUpdated(fetch_workspaces())
                });
                (
                    task,
                    if had_pop {
                        TrayAction::RegionsChanged
                    } else {
                        TrayAction::None
                    },
                )
            }
            TrayMsg::CycleWorkspace(delta) => {
                let arg = if delta > 0 { "e+1" } else { "e-1" };
                let task = spawn_blocking_task(move || {
                    config::hypr_focus_workspace(arg);
                    TrayMsg::WorkspacesUpdated(fetch_workspaces())
                });
                (task, TrayAction::None)
            }
            TrayMsg::RequestWsPreview(ws_id, ws_name) => {
                if self
                    .ws_preview
                    .as_ref()
                    .is_some_and(|p| p.ws_id == ws_id)
                {
                    self.ws_preview = None;
                    self.ws_preview_anchor = None;
                    sounds::play(SoundEvent::PaneClose);
                    return (Task::none(), TrayAction::RegionsChanged);
                }
                self.tray_menu = None;
                self.ws_preview_gen = self.ws_preview_gen.wrapping_add(1);
                let my_gen = self.ws_preview_gen;
                self.ws_preview_anchor = Some(Point::new(
                    (cursor_pos.x - 40.0).max(12.0),
                    (cursor_pos.y + 18.0).max(58.0),
                ));
                let task = spawn_blocking_task(move || {
                    TrayMsg::WsPreviewLoaded(my_gen, fetch_workspace_preview(ws_id, ws_name))
                });
                (task, TrayAction::None)
            }
            TrayMsg::HoverWsPreview(ws_id, ws_name) => {
                if self
                    .ws_preview
                    .as_ref()
                    .is_some_and(|p| p.ws_id == ws_id)
                    || self.tray_menu.is_some()
                {
                    return (Task::none(), TrayAction::None);
                }
                self.ws_preview_gen = self.ws_preview_gen.wrapping_add(1);
                let my_gen = self.ws_preview_gen;
                self.ws_preview_anchor = Some(Point::new(
                    (cursor_pos.x - 40.0).max(12.0),
                    (cursor_pos.y + 18.0).max(58.0),
                ));
                let task = spawn_blocking_task(move || {
                    TrayMsg::WsPreviewLoaded(my_gen, fetch_workspace_preview(ws_id, ws_name))
                });
                (task, TrayAction::None)
            }
            TrayMsg::WsPreviewLoaded(req_gen, data) => {
                if req_gen == self.ws_preview_gen {
                    self.ws_preview = Some(data);
                    sounds::play(SoundEvent::PaneOpen);
                    (Task::none(), TrayAction::RegionsChanged)
                } else {
                    (Task::none(), TrayAction::None)
                }
            }
            TrayMsg::CloseWsPreview => {
                let changed = self.ws_preview.take().is_some();
                self.ws_preview_anchor = None;
                if changed {
                    sounds::play(SoundEvent::PaneClose);
                    (Task::none(), TrayAction::RegionsChanged)
                } else {
                    (Task::none(), TrayAction::None)
                }
            }
            TrayMsg::FocusWindow(address) => {
                self.close_popovers();
                sounds::play(SoundEvent::ButtonClick);
                let task = spawn_blocking_task(move || {
                    config::hypr_focus_window(&address);
                    TrayMsg::ActionDone
                });
                (task, TrayAction::RegionsChanged)
            }
            TrayMsg::CloseWindow(address) => {
                sounds::play(SoundEvent::DestructiveClick);
                if let Some(ref mut prev) = self.ws_preview {
                    prev.windows.retain(|w| w.address != address);
                }
                let task = spawn_blocking_task(move || {
                    config::hypr_close_window(&address);
                    TrayMsg::ActionDone
                });
                (task, TrayAction::RegionsChanged)
            }
            TrayMsg::TrayItemsUpdated(items) => {
                self.tray_items = items;
                (Task::none(), TrayAction::None)
            }
            TrayMsg::ActivateTrayItem(service, path) => {
                let had_pop = self.close_popovers();
                sounds::play(SoundEvent::ButtonClick);
                let task = spawn_blocking_task(move || {
                    call_sni_method(&service, &path, "Activate", 0, 0);
                    TrayMsg::ActionDone
                });
                (
                    task,
                    if had_pop {
                        TrayAction::RegionsChanged
                    } else {
                        TrayAction::None
                    },
                )
            }
            TrayMsg::OpenTrayItemMenu(service, path, title, pos) => {
                self.ws_preview = None;
                self.ws_preview_anchor = None;
                self.tray_menu = Some(TrayItemMenu {
                    service,
                    path,
                    title,
                    pos,
                });
                sounds::play(SoundEvent::ButtonClick);
                (Task::none(), TrayAction::RegionsChanged)
            }
            TrayMsg::CloseTrayItemMenu => {
                let changed = self.tray_menu.take().is_some();
                (
                    Task::none(),
                    if changed {
                        TrayAction::RegionsChanged
                    } else {
                        TrayAction::None
                    },
                )
            }
            TrayMsg::TrayItemContextMenu(service, path) => {
                let pos = self
                    .tray_menu
                    .as_ref()
                    .map(|m| m.pos)
                    .unwrap_or(cursor_pos);
                self.tray_menu = None;
                sounds::play(SoundEvent::ButtonClick);
                let task = spawn_blocking_task(move || {
                    call_sni_method(
                        &service,
                        &path,
                        "ContextMenu",
                        pos.x.round() as i32,
                        pos.y.round() as i32,
                    );
                    TrayMsg::ActionDone
                });
                (task, TrayAction::RegionsChanged)
            }
            TrayMsg::TrayItemSecondaryActivate(service, path) => {
                self.tray_menu = None;
                sounds::play(SoundEvent::ButtonClick);
                let task = spawn_blocking_task(move || {
                    call_sni_method(&service, &path, "SecondaryActivate", 0, 0);
                    TrayMsg::ActionDone
                });
                (task, TrayAction::RegionsChanged)
            }
            TrayMsg::BatteryUpdated(reading) => {
                self.battery = reading;
                (Task::none(), TrayAction::None)
            }
            TrayMsg::NotifUpdated(st) => {
                self.notif = st;
                (Task::none(), TrayAction::None)
            }
            TrayMsg::NotifClicked => {
                sounds::play(SoundEvent::ButtonClick);
                let daemon = cfg.tools.notification_daemon.clone();
                if daemon == "native" {
                    return (Task::none(), TrayAction::ToggleNotifCenter);
                }
                let task = spawn_blocking_task(move || {
                    match daemon.as_str() {
                        "swaync" => {
                            let _ = Command::new("swaync-client").args(["-t", "-sw"]).spawn();
                        }
                        "dunst" => {
                            let _ = Command::new("dunstctl").arg("history-pop").spawn();
                        }
                        "mako" => {
                            let _ = Command::new("makoctl").arg("restore").spawn();
                        }
                        _ => {}
                    }
                    TrayMsg::ActionDone
                });
                (task, TrayAction::None)
            }
            TrayMsg::NotifToggleDnd => {
                sounds::play(SoundEvent::ButtonClick);
                let daemon = cfg.tools.notification_daemon.clone();
                if daemon == "native" {
                    let next = !cfg.notifications.dnd;
                    self.notif.dnd = next;
                    return (Task::none(), TrayAction::DndToggled(next));
                }
                let dnd_cfg = cfg.notifications.dnd;
                let task = spawn_blocking_task(move || {
                    match daemon.as_str() {
                        "swaync" => {
                            let _ = Command::new("swaync-client").args(["-d", "-sw"]).status();
                        }
                        "dunst" => {
                            let _ = Command::new("dunstctl")
                                .args(["set-paused", "toggle"])
                                .status();
                        }
                        "mako" => {
                            let _ = Command::new("makoctl")
                                .args(["mode", "-t", "do-not-disturb"])
                                .status();
                        }
                        _ => {}
                    }
                    TrayMsg::NotifUpdated(fetch_notif_state(&daemon, dnd_cfg))
                });
                (task, TrayAction::None)
            }
            TrayMsg::PollHardwareAndNotifs => {
                let daemon = cfg.tools.notification_daemon.clone();
                let dnd_cfg = cfg.notifications.dnd;
                let bat_task =
                    spawn_blocking_task(|| TrayMsg::BatteryUpdated(read_primary_battery()));
                let notif_task = if daemon == "dunst" || daemon == "mako" {
                    spawn_blocking_task(move || {
                        TrayMsg::NotifUpdated(fetch_notif_state(&daemon, dnd_cfg))
                    })
                } else {
                    Task::none()
                };
                (Task::batch([bat_task, notif_task]), TrayAction::None)
            }
            TrayMsg::ActionDone => (Task::none(), TrayAction::None),
        }
    }

    // ==========================================
    // VIEWS
    // ==========================================

    pub fn view_workspace_pills<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, TrayMsg> {
        let mut ws_row = row![].spacing(5).align_y(Alignment::Center);
        let mut active_key = None;
        for ws in &self.workspaces {
            if ws.active && active_key.is_none() {
                active_key = Some(gliding_hash(ws.id));
            }
            let pill = ws_pill_btn_gliding(
                tokens,
                text(ws.name.as_str())
                    .font(tokens.mono_font_bold())
                    .size(tokens.fs(12.0)),
                ws.active,
                TrayMsg::SwitchWorkspace(ws.id),
            );
            let wrapped = mouse_area(pill)
                .on_enter(TrayMsg::HoverWsPreview(ws.id, ws.name.clone()))
                .on_right_press(TrayMsg::RequestWsPreview(ws.id, ws.name.clone()));
            ws_row = ws_row.push(gliding_target(wrapped, ws.active));
        }

        let list_sig = workspace_list_signature(&self.workspaces);
        let gliding = gliding_indicator(ws_row, list_sig, active_key)
            .pill_style(ws_pill_active_style(tokens))
            .duration(GLIDING_WORKSPACE_DURATION);

        mouse_area(gliding)
            .on_scroll(|delta| match delta {
                iced::mouse::ScrollDelta::Lines { y, .. }
                | iced::mouse::ScrollDelta::Pixels { y, .. } => {
                    if y < 0.0 {
                        TrayMsg::CycleWorkspace(1)
                    } else {
                        TrayMsg::CycleWorkspace(-1)
                    }
                }
            })
            .into()
    }

    pub fn view_tray_items_row<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        max_items: usize,
    ) -> Element<'a, TrayMsg> {
        let visible_items: Vec<&TrayItemInfo> = self
            .tray_items
            .iter()
            .filter(|item| item.icon_image.is_some())
            .collect();
        if visible_items.is_empty() {
            return Space::new().width(0).height(0).into();
        }
        let chunk_sz = max_items.max(1);
        let mut col = column![].spacing(2).align_x(Alignment::Start);
        for chunk in visible_items.chunks(chunk_sz) {
            let mut r = row![].spacing(4).align_y(Alignment::Center);
            for item in chunk {
                let Some(ref img) = item.icon_image else {
                    continue;
                };
                let btn = tray_icon_btn(
                    tokens,
                    rgba_image(img.clone(), 16.0, 16.0, 2.0, ImageFit::Contain),
                    TrayMsg::ActivateTrayItem(item.service.clone(), item.path.clone()),
                );
                let svc = item.service.clone();
                let path = item.path.clone();
                let title = item.title.clone();
                let area = mouse_area(btn).on_right_press(TrayMsg::OpenTrayItemMenu(
                    svc,
                    path,
                    title,
                    crate::shader::cursor_pos(),
                ));
                r = r.push(area);
            }
            col = col.push(r);
        }
        col.into()
    }

    pub fn view_status_badges<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        cfg: &AppConfig,
    ) -> Element<'a, TrayMsg> {
        let mut r = row![].spacing(4).align_y(Alignment::Center).width(Length::Fill);

        if cfg.layout.chrome.show_status_strip {
            if let Some(ref bat) = self.battery {
                let col = if bat.low {
                    Color::from_rgb8(0xf3, 0x8b, 0xa8)
                } else {
                    tokens.fg_muted()
                };
                r = r.push(
                    row![
                        icon_text(tokens, bat.icon, 11.0).color(col),
                        text(format!("{}%", bat.pct))
                            .font(tokens.mono_font_bold())
                            .size(tokens.fs(11.0))
                            .color(col),
                    ]
                    .spacing(3)
                    .align_y(Alignment::Center),
                );
            }
        }

        r = r.push(Space::new().width(Length::Fill));

        if cfg.tools.notification_daemon != "none" {
            let dnd = if cfg.tools.notification_daemon == "native" {
                cfg.notifications.dnd
            } else {
                self.notif.dnd
            };
            let label = if dnd {
                if self.notif.unread > 0 {
                    format!("󰂛 {}", self.notif.unread)
                } else {
                    "󰂛".to_string()
                }
            } else if self.notif.unread > 0 {
                format!("󰂚 {}", self.notif.unread)
            } else {
                "󰂚".to_string()
            };
            let bell_color = if self.notif.unread > 0 {
                tokens.accent2(1.0)
            } else {
                tokens.fg_muted()
            };
            let btn = sidebar_footer_btn(
                tokens,
                text(label)
                    .font(tokens.mono_font_bold())
                    .size(tokens.fs(11.0))
                    .color(bell_color),
                TrayMsg::NotifClicked,
            );
            r = r.push(mouse_area(btn).on_right_press(TrayMsg::NotifToggleDnd));
        }

        r.into()
    }

    pub fn view_ws_preview_popover<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        shaders_active: bool,
        backdrop: Option<&BackdropShader>,
        overlay: Option<&OverlayShader>,
        slot: usize,
    ) -> Option<Element<'a, TrayMsg>> {
        let data = self.ws_preview.as_ref()?;
        let (map_w, map_h) = compute_minimap_size(data.mon_w, data.mon_h);
        let card_w = (map_w + 24.0).max(276.0);

        let hdr = row![
            section_header(tokens, &format!("WORKSPACE {}", data.ws_name)),
            Space::new().width(Length::Fill),
            subnote(tokens, format!("{} • {} win", data.mon_name, data.windows.len())),
            line_del_btn(tokens, "×", TrayMsg::CloseWsPreview),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let mut col = column![hdr].spacing(8);

        if data.windows.is_empty() {
            col = col
                .push(subnote(tokens, "Empty workspace"))
                .push(
                    primary_btn(tokens, "Switch Here", TrayMsg::SwitchWorkspace(data.ws_id))
                        .width(Length::Fill),
                );
            return Some(wrap_popover_with_style_shaders(
                col.into(),
                tokens.context_menu_frame_style(),
                8,
                card_w,
                slot,
                shaders_active,
                tokens,
                backdrop,
                overlay,
            ));
        }

        let projected = project_workspace_windows(data, map_w, map_h);
        let minimap: Element<'a, TrayMsg> = Element::new(WorkspaceMiniMap::new(
            projected,
            map_w,
            map_h,
            tokens.bg_contrast(0.95),
            tokens.bg_pill(0.90),
            tokens.accent(0.45),
            tokens.accent2(0.95),
            tokens.selection(0.42),
            tokens.fg_main(),
            tokens.ui_font_bold(),
            tokens.font_scale,
        ));

        col = col.push(container(minimap).center_x(Length::Fill));

        let mut win_list = column![].spacing(4);
        for win in data.windows.iter().rev().take(8) {
            let title_short: String = win.title.chars().take(28).collect();
            let row_el = row![
                fav_item_btn(
                    tokens,
                    text(format!("{} — {}", win.class, title_short)).size(tokens.fs(12.0)),
                    win.focused,
                    TrayMsg::FocusWindow(win.address.clone()),
                )
                .width(Length::Fill),
                line_del_btn(
                    tokens,
                    "×",
                    TrayMsg::CloseWindow(win.address.clone()),
                ),
            ]
            .spacing(4)
            .align_y(Alignment::Center);
            win_list = win_list.push(row_el);
        }
        col = col.push(themed_scrollable(tokens, win_list).height(Length::Shrink));

        Some(wrap_popover_with_style_shaders(
            col.into(),
            tokens.context_menu_frame_style(),
            8,
            card_w,
            slot,
            shaders_active,
            tokens,
            backdrop,
            overlay,
        ))
    }

    pub fn view_tray_menu_popover<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        shaders_active: bool,
        backdrop: Option<&BackdropShader>,
        overlay: Option<&OverlayShader>,
        slot: usize,
    ) -> Option<Element<'a, TrayMsg>> {
        let menu = self.tray_menu.as_ref()?;
        let content = column![
            row![
                section_header(tokens, &menu.title),
                Space::new().width(Length::Fill),
                line_del_btn(tokens, "×", TrayMsg::CloseTrayItemMenu),
            ]
            .align_y(Alignment::Center),
            fav_item_btn(
                tokens,
                text("Activate").size(tokens.fs(12.0)),
                false,
                TrayMsg::ActivateTrayItem(menu.service.clone(), menu.path.clone()),
            )
            .width(Length::Fill),
            fav_item_btn(
                tokens,
                text("Context Menu").size(tokens.fs(12.0)),
                false,
                TrayMsg::TrayItemContextMenu(menu.service.clone(), menu.path.clone()),
            )
            .width(Length::Fill),
            fav_item_btn(
                tokens,
                text("Secondary Action").size(tokens.fs(12.0)),
                false,
                TrayMsg::TrayItemSecondaryActivate(menu.service.clone(), menu.path.clone()),
            )
            .width(Length::Fill),
        ]
        .spacing(4);
        Some(wrap_popover_with_style_shaders(
            content.into(),
            tokens.context_menu_frame_style(),
            8,
            196.0,
            slot,
            shaders_active,
            tokens,
            backdrop,
            overlay,
        ))
    }
}

// ==========================================
// CUSTOM WORKSPACE MINI-MAP WIDGET
// ==========================================

struct MiniMapState {
    hovered_idx: Option<usize>,
}

struct WorkspaceMiniMap {
    rects: Vec<ProjectedWindowRect>,
    width: f32,
    height: f32,
    bg_monitor: Color,
    bg_window: Color,
    border_color: Color,
    focused_color: Color,
    floating_color: Color,
    text_color: Color,
    label_font: Font,
    font_scale: f32,
}

impl WorkspaceMiniMap {
    #[allow(clippy::too_many_arguments)]
    fn new(
        rects: Vec<ProjectedWindowRect>,
        width: f32,
        height: f32,
        bg_monitor: Color,
        bg_window: Color,
        border_color: Color,
        focused_color: Color,
        floating_color: Color,
        text_color: Color,
        label_font: Font,
        font_scale: f32,
    ) -> Self {
        Self {
            rects,
            width,
            height,
            bg_monitor,
            bg_window,
            border_color,
            focused_color,
            floating_color,
            text_color,
            label_font,
            font_scale,
        }
    }

    fn hit_test(&self, origin: Point, cursor: mouse::Cursor) -> Option<usize> {
        let pos = cursor.position()?;
        let lx = pos.x - origin.x;
        let ly = pos.y - origin.y;
        if lx < 0.0 || ly < 0.0 || lx > self.width || ly > self.height {
            return None;
        }
        self.rects
            .iter()
            .enumerate()
            .rev()
            .find(|(_, r)| lx >= r.x && lx <= r.x + r.w && ly >= r.y && ly <= r.y + r.h)
            .map(|(i, _)| i)
    }
}

impl Widget<TrayMsg, iced::Theme, iced::Renderer> for WorkspaceMiniMap {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<MiniMapState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(MiniMapState { hovered_idx: None })
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(self.width), Length::Fixed(self.height))
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        _limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(Size::new(self.width, self.height))
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, TrayMsg>,
        _viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let st = tree.state.downcast_mut::<MiniMapState>();
        let hit = self.hit_test(bounds.position(), cursor);
        if st.hovered_idx != hit {
            st.hovered_idx = hit;
            shell.request_redraw();
        }
        if let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event {
            if let Some(idx) = hit {
                if let Some(item) = self.rects.get(idx) {
                    shell.publish(TrayMsg::FocusWindow(item.window.address.clone()));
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
        if self.hit_test(layout.bounds().position(), cursor).is_some() {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }

    fn draw(
        &self,
        tree: &Tree,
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
        let st = tree.state.downcast_ref::<MiniMapState>();

        renderer.fill_quad(
            renderer::Quad {
                bounds,
                border: Border {
                    color: self.border_color,
                    width: 1.0,
                    radius: border::Radius::from(8.0),
                },
                ..renderer::Quad::default()
            },
            Background::Color(self.bg_monitor),
        );

        let default_font = self.label_font;
        for (idx, r) in self.rects.iter().enumerate() {
            let pad = 2.0;
            let bx = bounds.x + r.x + pad;
            let by = bounds.y + r.y + pad;
            let bw = (r.w - pad * 2.0).max(8.0);
            let bh = (r.h - pad * 2.0).max(8.0);
            let hovered = st.hovered_idx == Some(idx);

            let fill = if r.window.focused {
                Color {
                    a: if hovered { 0.42 } else { 0.28 },
                    ..self.focused_color
                }
            } else if r.window.floating {
                Color {
                    a: if hovered { 0.46 } else { 0.30 },
                    ..self.floating_color
                }
            } else if hovered {
                Color {
                    a: 0.98,
                    ..self.bg_window
                }
            } else {
                self.bg_window
            };

            let bcol = if r.window.focused || hovered {
                self.focused_color
            } else {
                self.border_color
            };
            let bwidth = if r.window.focused || hovered { 1.5 } else { 1.0 };

            let w_rect = Rectangle {
                x: bx,
                y: by,
                width: bw,
                height: bh,
            };
            renderer.fill_quad(
                renderer::Quad {
                    bounds: w_rect,
                    border: Border {
                        color: bcol,
                        width: bwidth,
                        radius: border::Radius::from(5.0),
                    },
                    ..renderer::Quad::default()
                },
                Background::Color(fill),
            );

            if bw >= 28.0 && bh >= 16.0 {
                let short_name: String = r.window.class.chars().take(14).collect();
                let base_fs = if bh >= 32.0 { 10.5 } else { 9.0 };
                let font_size = (base_fs * self.font_scale)
                    .round()
                    .max(8.0)
                    .min((bh - 4.0).max(8.0));
                let text_clip = w_rect
                    .shrink(2.0)
                    .intersection(&clipped)
                    .unwrap_or(w_rect);
                renderer.fill_text(
                    Text {
                        content: short_name,
                        bounds: Size::new((bw - 4.0).max(4.0), (bh - 2.0).max(4.0)),
                        size: iced::Pixels(font_size),
                        line_height: adv_text::LineHeight::default(),
                        font: default_font,
                        align_x: adv_text::Alignment::Center,
                        align_y: iced::alignment::Vertical::Center,
                        shaping: adv_text::Shaping::Basic,
                        wrapping: adv_text::Wrapping::None,
                    },
                    Point::new(bx + bw * 0.5, by + bh * 0.5),
                    self.text_color,
                    text_clip,
                );
            }
        }
    }
}

// ==========================================
// HYPRLAND WORKSPACE & GEOMETRY HELPERS
// ==========================================

pub fn parse_workspaces_json(active_json: &[u8], workspaces_json: &[u8]) -> Vec<WorkspaceItem> {
    let active_id = serde_json::from_slice::<serde_json::Value>(active_json)
        .ok()
        .and_then(|v| v.get("id").and_then(|i| i.as_i64()))
        .unwrap_or(1) as i32;

    let mut list = Vec::new();
    if let Ok(arr) = serde_json::from_slice::<Vec<serde_json::Value>>(workspaces_json) {
        for ws in arr {
            let id = ws.get("id").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            if id <= 0 {
                continue;
            }
            let name = ws
                .get("name")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
                .unwrap_or_else(|| id.to_string());
            list.push(WorkspaceItem {
                id,
                name,
                active: id == active_id,
            });
        }
    }

    if list.is_empty() {
        list.push(WorkspaceItem {
            id: active_id.max(1),
            name: active_id.max(1).to_string(),
            active: true,
        });
    }
    list.sort_by_key(|w| w.id);
    list
}

pub fn parse_monitors_json(monitors_json: &[u8]) -> HashMap<i64, MonitorGeom> {
    let mut mon_map = HashMap::new();
    if let Ok(arr) = serde_json::from_slice::<Vec<serde_json::Value>>(monitors_json) {
        for m in arr {
            let id = m.get("id").and_then(|v| v.as_i64()).unwrap_or(-1);
            let name = m
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("Monitor")
                .to_string();
            let x = m.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let y = m.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let raw_w = m.get("width").and_then(|v| v.as_f64()).unwrap_or(1920.0);
            let raw_h = m.get("height").and_then(|v| v.as_f64()).unwrap_or(1080.0);
            let scale = m
                .get("scale")
                .and_then(|v| v.as_f64())
                .filter(|s| *s > 0.1)
                .unwrap_or(1.0);
            let transform = m.get("transform").and_then(|v| v.as_i64()).unwrap_or(0);
            let (w, h) = if transform % 2 == 1 {
                (raw_h / scale, raw_w / scale)
            } else {
                (raw_w / scale, raw_h / scale)
            };
            let focused = m.get("focused").and_then(|v| v.as_bool()).unwrap_or(false);
            mon_map.insert(
                id,
                MonitorGeom {
                    id,
                    name,
                    x,
                    y,
                    w: w.max(1.0),
                    h: h.max(1.0),
                    focused,
                },
            );
        }
    }
    mon_map
}

pub fn parse_clients_json(
    clients_json: &[u8],
    ws_id: i32,
    mon_map: &HashMap<i64, MonitorGeom>,
) -> (MonitorGeom, Vec<WsWindow>) {
    let mut chosen = mon_map
        .values()
        .find(|m| m.focused)
        .cloned()
        .or_else(|| mon_map.values().next().cloned())
        .unwrap_or(MonitorGeom {
            id: 0,
            name: "Monitor".to_string(),
            x: 0.0,
            y: 0.0,
            w: 1920.0,
            h: 1080.0,
            focused: true,
        });

    let mut windows = Vec::new();
    if let Ok(arr) = serde_json::from_slice::<Vec<serde_json::Value>>(clients_json) {
        for c in arr {
            let mapped = c.get("mapped").and_then(|v| v.as_bool()).unwrap_or(false);
            let hidden = c.get("hidden").and_then(|v| v.as_bool()).unwrap_or(false);
            if !mapped || hidden {
                continue;
            }
            let c_ws_id = c
                .get("workspace")
                .and_then(|w| w.get("id"))
                .and_then(|v| v.as_i64())
                .unwrap_or(-999) as i32;
            if c_ws_id != ws_id {
                continue;
            }
            let mon_id = c.get("monitor").and_then(|v| v.as_i64()).unwrap_or(-1);
            if let Some(m) = mon_map.get(&mon_id) {
                chosen = m.clone();
            }
            let address = c
                .get("address")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let class = c
                .get("class")
                .and_then(|v| v.as_str())
                .unwrap_or("App")
                .to_string();
            let title = c
                .get("title")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&class)
                .to_string();
            let at_arr = c.get("at").and_then(|v| v.as_array());
            let sz_arr = c.get("size").and_then(|v| v.as_array());
            let ax = at_arr.and_then(|a| a.first()).and_then(|v| v.as_f64()).unwrap_or(0.0);
            let ay = at_arr.and_then(|a| a.get(1)).and_then(|v| v.as_f64()).unwrap_or(0.0);
            let sw = sz_arr.and_then(|a| a.first()).and_then(|v| v.as_f64()).unwrap_or(200.0);
            let sh = sz_arr.and_then(|a| a.get(1)).and_then(|v| v.as_f64()).unwrap_or(200.0);
            let floating = c.get("floating").and_then(|v| v.as_bool()).unwrap_or(false);
            let focus_hist = c.get("focusHistoryID").and_then(|v| v.as_i64()).unwrap_or(99);

            windows.push(WsWindow {
                address,
                class,
                title,
                at: [ax, ay],
                size: [sw, sh],
                floating,
                focused: focus_hist == 0,
            });
        }
    }

    windows.sort_by_key(|w| (w.floating, w.focused));
    (chosen, windows)
}

pub fn compute_minimap_size(mon_w: f64, mon_h: f64) -> (f32, f32) {
    let mw = mon_w.max(1.0);
    let mh = mon_h.max(1.0);
    if mh > mw {
        let h = 180.0_f64;
        let w = (h * (mw / mh)).clamp(84.0, 220.0);
        (w as f32, h as f32)
    } else {
        let w = 256.0_f64;
        let h = (w * (mh / mw)).clamp(96.0, 160.0);
        (w as f32, h as f32)
    }
}

pub fn project_workspace_windows(
    data: &WsPreviewData,
    map_w: f32,
    map_h: f32,
) -> Vec<ProjectedWindowRect> {
    let mw = map_w as f64;
    let mh = map_h as f64;
    let mon_w = data.mon_w.max(1.0);
    let mon_h = data.mon_h.max(1.0);

    data.windows
        .iter()
        .map(|w| {
            let rx = ((w.at[0] - data.mon_x) / mon_w) * mw;
            let ry = ((w.at[1] - data.mon_y) / mon_h) * mh;
            let rw = (w.size[0] / mon_w) * mw;
            let rh = (w.size[1] / mon_h) * mh;

            let x = rx.max(2.0).min((mw - 16.0).max(2.0));
            let y = ry.max(2.0).min((mh - 14.0).max(2.0));
            let avail_w = (mw - x - 2.0).max(10.0);
            let avail_h = (mh - y - 2.0).max(10.0);
            let cw = rw.min(avail_w).max(12.0_f64.min(avail_w));
            let ch = rh.min(avail_h).max(10.0_f64.min(avail_h));

            ProjectedWindowRect {
                x: x as f32,
                y: y as f32,
                w: cw as f32,
                h: ch as f32,
                window: w.clone(),
            }
        })
        .collect()
}

pub fn fetch_workspaces() -> Vec<WorkspaceItem> {
    let active_bytes = Command::new("hyprctl")
        .args(["activeworkspace", "-j"])
        .output()
        .map(|o| o.stdout)
        .unwrap_or_default();
    let ws_bytes = Command::new("hyprctl")
        .args(["workspaces", "-j"])
        .output()
        .map(|o| o.stdout)
        .unwrap_or_default();
    parse_workspaces_json(&active_bytes, &ws_bytes)
}

pub fn fetch_workspace_preview(ws_id: i32, ws_name: String) -> WsPreviewData {
    let mon_bytes = Command::new("hyprctl")
        .args(["monitors", "-j"])
        .output()
        .map(|o| o.stdout)
        .unwrap_or_default();
    let mon_map = parse_monitors_json(&mon_bytes);

    let clients_bytes = Command::new("hyprctl")
        .args(["clients", "-j"])
        .output()
        .map(|o| o.stdout)
        .unwrap_or_default();
    let (chosen, windows) = parse_clients_json(&clients_bytes, ws_id, &mon_map);

    WsPreviewData {
        ws_id,
        ws_name,
        mon_name: chosen.name,
        mon_x: chosen.x,
        mon_y: chosen.y,
        mon_w: chosen.w.max(1.0),
        mon_h: chosen.h.max(1.0),
        windows,
    }
}

fn hyprland_workspace_subscription(active: bool) -> Subscription<TrayMsg> {
    if !active {
        return Subscription::none();
    }
    Subscription::run(hyprland_socket_stream)
}

fn hyprland_socket_stream() -> impl iced::futures::Stream<Item = TrayMsg> {
    stream::channel(16, |mut output: futures_mpsc::Sender<TrayMsg>| async move {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let (tx, mut rx) = futures_mpsc::unbounded::<Vec<WorkspaceItem>>();

        std::thread::spawn(move || {
            let _ = tx.unbounded_send(fetch_workspaces());
            let signature = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default();
            let runtime_dir =
                std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/1000".to_string());
            let sock_path = format!("{}/hypr/{}/.socket2.sock", runtime_dir, signature);

            while !stop_bg.load(Ordering::Relaxed) {
                if let Ok(stream) = UnixStream::connect(&sock_path) {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    while !stop_bg.load(Ordering::Relaxed) {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) => break,
                            Ok(_) => {
                                if line.starts_with("workspace>>")
                                    || line.starts_with("workspacev2>>")
                                    || line.starts_with("createworkspace")
                                    || line.starts_with("destroyworkspace")
                                    || line.starts_with("focusedmon>>")
                                    || line.starts_with("movewindow")
                                    || line.starts_with("openwindow")
                                    || line.starts_with("closewindow")
                                {
                                    if tx.unbounded_send(fetch_workspaces()).is_err() {
                                        return;
                                    }
                                }
                            }
                            Err(e)
                                if e.kind() == std::io::ErrorKind::WouldBlock
                                    || e.kind() == std::io::ErrorKind::TimedOut =>
                            {
                                continue;
                            }
                            Err(_) => break,
                        }
                    }
                } else {
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        });

        while let Some(items) = rx.next().await {
            if output.send(TrayMsg::WorkspacesUpdated(items)).await.is_err() {
                break;
            }
        }
        stop.store(true, Ordering::Relaxed);
    })
}

// ==========================================
// D-BUS STATUSNOTIFIERWATCHER SYSTEM TRAY
// ==========================================

struct SniWatcher {
    items: Arc<Mutex<Vec<String>>>,
    notify_tx: futures_mpsc::UnboundedSender<()>,
}

#[interface(name = "org.kde.StatusNotifierWatcher")]
impl SniWatcher {
    async fn register_status_notifier_item(
        &self,
        service: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) {
        let entry = if service.starts_with('/') {
            let sender = header
                .sender()
                .map(|s| s.as_str().to_string())
                .unwrap_or_default();
            if sender.is_empty() {
                return;
            }
            format!("{}{}", sender, service)
        } else if service.contains('/') {
            service.to_string()
        } else {
            format!("{}/StatusNotifierItem", service)
        };

        let mut added = false;
        if let Ok(mut list) = self.items.lock() {
            if !list.contains(&entry) {
                list.push(entry.clone());
                added = true;
            }
        }
        if added {
            let _ = Self::status_notifier_item_registered(&emitter, &entry).await;
            let _ = self.notify_tx.unbounded_send(());
        }
    }

    async fn register_status_notifier_host(&self, _service: &str) {}

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.items.lock().map(|l| l.clone()).unwrap_or_default()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_item_unregistered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;
}

pub fn split_sni_service_path(entry: &str) -> (String, String) {
    if let Some((svc, rest)) = entry.split_once('/') {
        (svc.to_string(), format!("/{}", rest))
    } else {
        (entry.to_string(), "/StatusNotifierItem".to_string())
    }
}

pub fn argb_pixmap_to_rgba(pixmaps: Vec<(i32, i32, Vec<u8>)>) -> Option<(u32, u32, Vec<u8>)> {
    let best = pixmaps
        .into_iter()
        .filter(|(w, h, data)| {
            *w > 0 && *h > 0 && data.len() == (*w as usize) * (*h as usize) * 4
        })
        .min_by_key(|(w, _, _)| (*w - 24).abs())?;
    let (w, h, argb) = best;
    let mut rgba = vec![0u8; argb.len()];
    let mut has_opaque = false;
    for chunk_idx in 0..(argb.len() / 4) {
        let i = chunk_idx * 4;
        let a = argb[i];
        rgba[i] = argb[i + 1];
        rgba[i + 1] = argb[i + 2];
        rgba[i + 2] = argb[i + 3];
        rgba[i + 3] = a;
        if a > 0 {
            has_opaque = true;
        }
    }
    if !has_opaque {
        return None;
    }
    Some((w as u32, h as u32, rgba))
}

fn rgba_fingerprint(w: u32, h: u32, rgba: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325 ^ ((w as u64) << 32) ^ (h as u64);
    let step = (rgba.len() / 64).max(1);
    for &b in rgba.iter().step_by(step) {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

async fn query_sni_item_async(conn: &zbus::Connection, entry: &str) -> Option<TrayItemInfo> {
    let (service, path) = split_sni_service_path(entry);
    let proxy = zbus::Proxy::new(
        conn,
        service.as_str(),
        path.as_str(),
        "org.kde.StatusNotifierItem",
    )
    .await
    .ok()?;

    let title: String = match proxy.get_property::<String>("Title").await {
        Ok(t) => t,
        Err(_) => proxy.get_property::<String>("Id").await.ok()?,
    };
    let icon_name: String = proxy
        .get_property::<String>("IconName")
        .await
        .unwrap_or_default();
    let icon_theme_path: String = proxy
        .get_property::<String>("IconThemePath")
        .await
        .unwrap_or_default();
    let pixmaps = proxy
        .get_property::<Vec<(i32, i32, Vec<u8>)>>("IconPixmap")
        .await
        .ok();

    let (icon_image, icon_fingerprint) = if let Some((w, h, rgba)) =
        pixmaps.and_then(argb_pixmap_to_rgba)
    {
        let fp = rgba_fingerprint(w, h, &rgba);
        (Some(make_cached_bg_image(w, h, rgba)), fp)
    } else if !icon_name.trim().is_empty() {
        let img = load_tray_icon(&icon_name, &icon_theme_path, 20)?;
        let fp = rgba_fingerprint(img.width, img.height, &img.rgba);
        (Some(img), fp)
    } else {
        return None;
    };

    Some(TrayItemInfo {
        service,
        path,
        title,
        icon_name,
        icon_image,
        icon_fingerprint,
    })
}

async fn fetch_external_watcher_items_async(conn: &zbus::Connection) -> Vec<String> {
    let Ok(proxy) = zbus::Proxy::new(
        conn,
        "org.kde.StatusNotifierWatcher",
        "/StatusNotifierWatcher",
        "org.kde.StatusNotifierWatcher",
    )
    .await
    else {
        return Vec::new();
    };
    proxy
        .get_property::<Vec<String>>("RegisteredStatusNotifierItems")
        .await
        .unwrap_or_default()
}

fn call_sni_method(service: &str, path: &str, method: &str, x: i32, y: i32) {
    if let Ok(conn) = zbus::blocking::Connection::session() {
        if let Ok(proxy) =
            zbus::blocking::Proxy::new(&conn, service, path, "org.kde.StatusNotifierItem")
        {
            let res: Result<(), _> = proxy.call(method, &(x, y));
            if res.is_err() && method == "ContextMenu" {
                let _: Result<(), _> = proxy.call("SecondaryActivate", &(x, y));
            }
        }
    }
}

fn sni_tray_subscription(active: bool) -> Subscription<TrayMsg> {
    if !active {
        return Subscription::none();
    }
    Subscription::run(sni_tray_stream)
}

fn sni_tray_stream() -> impl iced::futures::Stream<Item = TrayMsg> {
    stream::channel(16, |mut output: futures_mpsc::Sender<TrayMsg>| async move {
        let items_arc: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let (tx_wake, mut rx_wake) = futures_mpsc::unbounded::<()>();

        let watcher = SniWatcher {
            items: Arc::clone(&items_arc),
            notify_tx: tx_wake.clone(),
        };

        let Ok(conn) = (match zbus::connection::Builder::session() {
            Ok(b) => match b.serve_at("/StatusNotifierWatcher", watcher) {
                Ok(b) => b.build().await,
                Err(_) => return,
            },
            Err(_) => return,
        }) else {
            iced::futures::future::pending::<()>().await;
            return;
        };

        let mut owns_watcher = conn
            .request_name("org.kde.StatusNotifierWatcher")
            .await
            .is_ok();

        let dbus_proxy = zbus::fdo::DBusProxy::new(&conn).await.ok();
        let mut owner_stream = match dbus_proxy.as_ref() {
            Some(p) => p.receive_name_owner_changed().await.ok(),
            None => None,
        };

        let ext_proxy = zbus::Proxy::new(
            &conn,
            "org.kde.StatusNotifierWatcher",
            "/StatusNotifierWatcher",
            "org.kde.StatusNotifierWatcher",
        )
        .await
        .ok();
        let mut ext_reg_stream = match ext_proxy.as_ref() {
            Some(p) => p.receive_signal("StatusNotifierItemRegistered").await.ok(),
            None => None,
        };
        let mut ext_unreg_stream = match ext_proxy.as_ref() {
            Some(p) => p
                .receive_signal("StatusNotifierItemUnregistered")
                .await
                .ok(),
            None => None,
        };

        let mut last_keys: Vec<String> = Vec::new();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_timer = Arc::clone(&stop);
        let tx_timer = tx_wake.clone();
        std::thread::spawn(move || {
            while !stop_timer.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(10));
                if stop_timer.load(Ordering::Relaxed) || tx_timer.unbounded_send(()).is_err() {
                    break;
                }
            }
        });

        loop {
            if !owns_watcher
                && conn
                    .request_name("org.kde.StatusNotifierWatcher")
                    .await
                    .is_ok()
            {
                owns_watcher = true;
            }

            let mut candidate_entries: Vec<String> = if owns_watcher {
                items_arc.lock().map(|l| l.clone()).unwrap_or_default()
            } else {
                fetch_external_watcher_items_async(&conn).await
            };

            let mut seen = HashSet::new();
            candidate_entries.retain(|e| seen.insert(e.clone()));

            let mut alive_entries = Vec::new();
            let mut resolved_items = Vec::new();
            for entry in candidate_entries {
                if let Some(info) = query_sni_item_async(&conn, &entry).await {
                    alive_entries.push(entry);
                    resolved_items.push(info);
                }
            }

            if owns_watcher {
                if let Ok(mut list) = items_arc.lock() {
                    *list = alive_entries;
                }
            }

            let new_keys: Vec<String> = resolved_items
                .iter()
                .map(|i| {
                    format!(
                        "{}:{}|{}|{}|{}",
                        i.service, i.path, i.title, i.icon_name, i.icon_fingerprint
                    )
                })
                .collect();

            if new_keys != last_keys {
                last_keys = new_keys;
                if output
                    .send(TrayMsg::TrayItemsUpdated(resolved_items))
                    .await
                    .is_err()
                {
                    break;
                }
            }

            // Wait purely event-driven on local watcher registration, D-Bus owner changes,
            // external StatusNotifierWatcher signals, or the 10s fallback sweep.
            let wake_fut = rx_wake.next();
            let owner_fut = async {
                if let Some(ref mut st) = owner_stream {
                    st.next().await.is_some()
                } else {
                    iced::futures::future::pending::<bool>().await
                }
            };
            let ext_reg_fut = async {
                if let Some(ref mut st) = ext_reg_stream {
                    st.next().await.is_some()
                } else {
                    iced::futures::future::pending::<bool>().await
                }
            };
            let ext_unreg_fut = async {
                if let Some(ref mut st) = ext_unreg_stream {
                    st.next().await.is_some()
                } else {
                    iced::futures::future::pending::<bool>().await
                }
            };

            iced::futures::pin_mut!(wake_fut, owner_fut, ext_reg_fut, ext_unreg_fut);
            iced::futures::future::select(
                iced::futures::future::select(wake_fut, owner_fut),
                iced::futures::future::select(ext_reg_fut, ext_unreg_fut),
            )
            .await;
        }
        stop.store(true, Ordering::Relaxed);
    })
}

// ==========================================
// BATTERY & NOTIFICATION DAEMONS
// ==========================================

pub fn read_primary_battery() -> Option<BatteryReading> {
    read_primary_battery_from(Path::new("/sys/class/power_supply"))
}

pub fn read_primary_battery_from(dir: &Path) -> Option<BatteryReading> {
    let entries = fs::read_dir(dir).ok()?;
    let mut mouse: Option<BatteryReading> = None;
    let mut laptop: Option<BatteryReading> = None;

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let path = entry.path();
        let Ok(cap_str) = fs::read_to_string(path.join("capacity")) else {
            continue;
        };
        let Ok(pct) = cap_str.trim().parse::<u8>() else {
            continue;
        };
        let status = fs::read_to_string(path.join("status"))
            .unwrap_or_default()
            .trim()
            .to_string();
        let model = fs::read_to_string(path.join("model_name"))
            .unwrap_or_else(|_| name.clone())
            .trim()
            .to_string();

        if name.starts_with("hidpp_battery") || model.to_lowercase().contains("mouse") {
            mouse = Some(BatteryReading {
                icon: "󰍽",
                pct,
                tooltip: format!("{}: {}% ({})", model, pct, status),
                low: pct <= 20,
            });
        } else if name.starts_with("BAT") {
            let icon = if status == "Charging" {
                "󰂄"
            } else if pct >= 80 {
                ""
            } else if pct >= 55 {
                ""
            } else if pct >= 30 {
                ""
            } else if pct >= 15 {
                ""
            } else {
                ""
            };
            laptop = Some(BatteryReading {
                icon,
                pct,
                tooltip: format!("{}: {}% ({})", model, pct, status),
                low: pct <= 20 && status != "Charging",
            });
        }
    }

    mouse.or(laptop)
}

pub fn parse_swaync_line(line: &str) -> Option<NotifState> {
    let v = serde_json::from_str::<serde_json::Value>(line).ok()?;
    let text = v.get("text").and_then(|x| x.as_str()).unwrap_or("0");
    let unread = text.trim().parse::<u32>().unwrap_or(0);
    let class_str = v.get("class").and_then(|x| x.as_str()).unwrap_or("");
    let alt_str = v.get("alt").and_then(|x| x.as_str()).unwrap_or("");
    let dnd = class_str.contains("dnd") || alt_str.contains("dnd");
    Some(NotifState { unread, dnd })
}

pub fn parse_mako_mode_output(out: &str) -> bool {
    out.lines().any(|l| l.trim() == "do-not-disturb")
}

pub fn fetch_notif_state(daemon: &str, native_dnd: bool) -> NotifState {
    match daemon {
        "dunst" => {
            let dnd = Command::new("dunstctl")
                .arg("is-paused")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "true")
                .unwrap_or(false);
            let unread = Command::new("dunstctl")
                .args(["count", "waiting"])
                .output()
                .ok()
                .and_then(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .trim()
                        .parse::<u32>()
                        .ok()
                })
                .unwrap_or(0);
            NotifState { unread, dnd }
        }
        "mako" => {
            let dnd = Command::new("makoctl")
                .arg("mode")
                .output()
                .ok()
                .map(|o| parse_mako_mode_output(&String::from_utf8_lossy(&o.stdout)))
                .unwrap_or(false);
            NotifState { unread: 0, dnd }
        }
        "native" => NotifState {
            unread: crate::surfaces::notifications::unread_count(),
            dnd: native_dnd,
        },
        _ => NotifState::default(),
    }
}

fn swaync_stream_subscription(active: bool) -> Subscription<TrayMsg> {
    if !active {
        return Subscription::none();
    }
    Subscription::run(swaync_stream)
}

fn swaync_stream() -> impl iced::futures::Stream<Item = TrayMsg> {
    stream::channel(16, |mut output: futures_mpsc::Sender<TrayMsg>| async move {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let (tx, mut rx) = futures_mpsc::unbounded::<NotifState>();

        std::thread::spawn(move || {
            if let Ok(mut child) = Command::new("swaync-client")
                .arg("-swb")
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(stdout) = child.stdout.take() {
                    let reader = BufReader::new(stdout);
                    for line in reader.lines().map_while(Result::ok) {
                        if stop_bg.load(Ordering::Relaxed) {
                            break;
                        }
                        if let Some(st) = parse_swaync_line(&line) {
                            if tx.unbounded_send(st).is_err() {
                                break;
                            }
                        }
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
            }
        });

        while let Some(st) = rx.next().await {
            if output.send(TrayMsg::NotifUpdated(st)).await.is_err() {
                break;
            }
        }
        stop.store(true, Ordering::Relaxed);
    })
}

// ==========================================
// UNIT TESTS
// ==========================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_workspaces_and_filters_special() {
        let active = br#"{"id": 2, "name": "2"}"#;
        let all = br#"[
            {"id": -99, "name": "special:scratch"},
            {"id": 3, "name": "three"},
            {"id": 1, "name": "1"},
            {"id": 2, "name": "2"}
        ]"#;
        let items = parse_workspaces_json(active, all);
        assert_eq!(
            items,
            vec![
                WorkspaceItem {
                    id: 1,
                    name: "1".into(),
                    active: false
                },
                WorkspaceItem {
                    id: 2,
                    name: "2".into(),
                    active: true
                },
                WorkspaceItem {
                    id: 3,
                    name: "three".into(),
                    active: false
                },
            ]
        );
    }

    #[test]
    fn parses_rotated_monitors_and_projects_client_geometry() {
        let mons = br#"[
            {"id": 0, "name": "DP-1", "x": 0, "y": 0, "width": 2560, "height": 1440, "scale": 1.0, "transform": 0, "focused": true},
            {"id": 1, "name": "DP-2", "x": 2560, "y": 0, "width": 1920, "height": 1080, "scale": 1.0, "transform": 1, "focused": false}
        ]"#;
        let mon_map = parse_monitors_json(mons);
        assert_eq!(mon_map[&1].w, 1080.0);
        assert_eq!(mon_map[&1].h, 1920.0);

        let clients = br#"[
            {"address": "0x1", "mapped": true, "hidden": false, "workspace": {"id": 2}, "monitor": 0, "class": "kitty", "title": "zsh", "at": [12, 12], "size": [1260, 1416], "floating": false, "focusHistoryID": 1},
            {"address": "0x2", "mapped": true, "hidden": false, "workspace": {"id": 2}, "monitor": 0, "class": "firefox", "title": "Docs", "at": [1280, 12], "size": [1268, 1416], "floating": true, "focusHistoryID": 0},
            {"address": "0x3", "mapped": false, "hidden": false, "workspace": {"id": 2}, "monitor": 0, "class": "ghost", "title": "x", "at": [0, 0], "size": [100, 100], "floating": false, "focusHistoryID": 2}
        ]"#;
        let (chosen, windows) = parse_clients_json(clients, 2, &mon_map);
        assert_eq!(chosen.name, "DP-1");
        assert_eq!(windows.len(), 2);
        // Tiled before floating/focused
        assert_eq!(windows[0].class, "kitty");
        assert_eq!(windows[1].class, "firefox");
        assert!(windows[1].focused);

        let data = WsPreviewData {
            ws_id: 2,
            ws_name: "2".into(),
            mon_name: chosen.name,
            mon_x: chosen.x,
            mon_y: chosen.y,
            mon_w: chosen.w,
            mon_h: chosen.h,
            windows,
        };
        let (map_w, map_h) = compute_minimap_size(data.mon_w, data.mon_h);
        assert!((map_w - 256.0).abs() < 0.01);
        assert!((map_h - 144.0).abs() < 0.5);

        let rects = project_workspace_windows(&data, map_w, map_h);
        assert_eq!(rects.len(), 2);
        assert!(rects[0].x >= 2.0 && rects[0].x + rects[0].w <= map_w);
        assert!(rects[1].x > rects[0].x);

        // Portrait monitor check
        let (pm_w, pm_h) = compute_minimap_size(1080.0, 1920.0);
        assert!((pm_h - 180.0).abs() < 0.01);
        assert!(pm_w < pm_h);
    }

    #[test]
    fn reads_mouse_battery_from_sysfs_mock() {
        let tmp = std::env::temp_dir().join(format!("lily_bat_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let bat = tmp.join("BAT0");
        let mouse = tmp.join("hidpp_battery_0");
        fs::create_dir_all(&bat).unwrap();
        fs::create_dir_all(&mouse).unwrap();

        fs::write(bat.join("capacity"), "92\n").unwrap();
        fs::write(bat.join("status"), "Discharging\n").unwrap();
        fs::write(bat.join("model_name"), "Internal\n").unwrap();

        fs::write(mouse.join("capacity"), "18\n").unwrap();
        fs::write(mouse.join("status"), "Discharging\n").unwrap();
        fs::write(mouse.join("model_name"), "G Pro Wireless\n").unwrap();

        let reading = read_primary_battery_from(&tmp).expect("should detect mouse battery");
        assert_eq!(reading.pct, 18);
        assert_eq!(reading.icon, "󰍽");
        assert!(reading.low);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parses_swaync_mako_and_sni_paths() {
        let st = parse_swaync_line(r#"{"text":"4","alt":"dnd-notification","class":"dnd"}"#)
            .expect("valid swaync line");
        assert_eq!(st, NotifState { unread: 4, dnd: true });

        assert!(parse_mako_mode_output("default\ndo-not-disturb\n"));
        assert!(!parse_mako_mode_output("default\n"));

        assert_eq!(
            split_sni_service_path(":1.42/org/ayatana/NotificationItem/nm_applet"),
            (":1.42".into(), "/org/ayatana/NotificationItem/nm_applet".into())
        );
        assert_eq!(
            split_sni_service_path("org.kde.StatusNotifierItem-123"),
            ("org.kde.StatusNotifierItem-123".into(), "/StatusNotifierItem".into())
        );
    }

    #[test]
    fn converts_argb_pixmap_and_rejects_blank_or_invalid() {
        // Invalid byte count rejected
        assert!(argb_pixmap_to_rgba(vec![(2, 2, vec![0; 4])]).is_none());

        // All-transparent 2x2 pixmap rejected
        assert!(argb_pixmap_to_rgba(vec![(2, 2, vec![0; 16])]).is_none());

        // Valid 1x1 ARGB [A=0x80, R=0x11, G=0x22, B=0x33] -> RGBA [0x11, 0x22, 0x33, 0x80]
        let converted = argb_pixmap_to_rgba(vec![(1, 1, vec![0x80, 0x11, 0x22, 0x33])])
            .expect("valid pixmap");
        assert_eq!(converted, (1, 1, vec![0x11, 0x22, 0x33, 0x80]));
    }
}
