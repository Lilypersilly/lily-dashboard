#![allow(dead_code)]

//! Built-in Freedesktop Notification Daemon (`org.freedesktop.Notifications`)
//! and Actionable Notification Center (`lily-iced-notifications` & `lily-iced-notification-center`).
//!
//! Design & Performance Guarantees:
//! - Zero disk writes for notification history: kept strictly in a bounded RAM `VecDeque`.
//! - Zero polling: D-Bus worker blocks on an `mpsc::Receiver`, and Iced receives events via an
//!   event-driven `stream::channel` (`0 Hz` idle).
//! - Unmaps (`RemoveWindow`) toast overlay and Notification Center windows whenever idle/empty.
//! - Corner toast stack submits per-card `WlRegion` input rects and rounded-strip
//!   `BlurOption::Region` so gaps between stacked toasts stay click-through and unblurred.
//! - Monochrome Nerd Font glyphs / plain text only (zero color emojis).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::overlay;
use iced::advanced::renderer;
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::widget::Operation;
use iced::advanced::{Clipboard, Shell, Widget};
use iced::futures::channel::mpsc as futures_mpsc;
use iced::widget::{button, column, container, mouse_area, row, text, Space};
use iced::window::Id;
use iced::{
    border, stream, Alignment, Background, Border, Color, Element, Event, Length, Rectangle, Size,
    Subscription, Task, Vector,
};
use iced_exwlshell::reexport::{
    Anchor, KeyboardInteractivity, Layer, LayerSize, Margin, NewLayerShellSettings, OutputOption,
};
use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedValue, Value};

use crate::chrome::spawn_blocking_task;
use crate::chrome::weather::read_local_clock;
use crate::core::bin_exists;
use crate::core::blur;
use crate::core::config::{self, AppConfig};
use crate::core::layout::ResolvedRect;
use crate::core::module::wrap_element_with_style_shaders;
use crate::core::sounds::{self, SoundEvent};
use crate::shader::{BackdropShader, OverlayShader};
use crate::style::frame::{
    load_bg_image_cached, make_cached_bg_image, CachedBgImage, FrameStyle, PerSideBorders,
    StyledFrame,
};
use crate::style::motion::{clamp_alpha, scale_color_alpha, with_popup_opacity, MotionValue};
use crate::style::widgets::{icon_text, line_del_btn, plan_fmt_btn, subnote, themed_scrollable};
use crate::style::StyleTokens;
use crate::surfaces::async_sleep;

pub const NOTIF_TOAST_NAMESPACE: &str = "lily-iced-notifications";
pub const NOTIF_CENTER_NAMESPACE: &str = "lily-iced-notification-center";
pub const TOAST_WIDTH: u32 = 360;
pub const TOAST_GAP: i32 = 10;
pub const TOAST_EXIT_DURATION: Duration = Duration::from_millis(140);
pub const CENTER_WIDTH: u32 = 380;
pub const CENTER_MAX_HEIGHT: u32 = 640;

const DBUS_NAME: &str = "org.freedesktop.Notifications";
const DBUS_PATH: &str = "/org/freedesktop/Notifications";
const MAX_IMAGE_DIM: i32 = 512;
const COPIED_BADGE_MS: u64 = 1400;
const EXIT_BLUR_MIN_HEIGHT: i32 = 4;
const EXIT_BLUR_MIN_OPACITY: f32 = 0.12;

// ==========================================
// 1. PUBLIC STATUS & LOCK-FREE STATE
// ==========================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotifDaemonStatus {
    Disabled,
    Starting,
    Active,
    Conflict(String),
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Urgency {
    Low = 0,
    Normal = 1,
    Critical = 2,
}

impl Urgency {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Low,
            2 => Self::Critical,
            _ => Self::Normal,
        }
    }

    pub fn border_color(self, tokens: &StyleTokens) -> Color {
        match self {
            Self::Low => tokens.accent(0.38),
            Self::Normal => tokens.accent(1.0),
            Self::Critical => Color::from_rgba8(243, 139, 168, 1.0),
        }
    }

    pub fn history_border_color(self, tokens: &StyleTokens) -> Color {
        match self {
            Self::Critical => Color::from_rgba8(243, 139, 168, 0.65),
            _ => tokens.accent(0.18),
        }
    }
}

#[derive(Clone, Debug)]
pub struct IncomingNotification {
    pub id: u32,
    pub replaces_id: u32,
    pub app_name: String,
    pub app_icon: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<(String, String)>,
    pub urgency: Urgency,
    pub resident: bool,
    pub transient: bool,
    pub suppress_sound: bool,
    pub icon_image: Option<Arc<CachedBgImage>>,
    pub expire_timeout: i32,
    pub timestamp_label: String,
}

#[derive(Clone, Debug)]
pub enum NotifBusEvent {
    Incoming(IncomingNotification),
    RemoteClose(u32),
    ToggleCenter,
    ToggleDnd,
    SyncConfig,
    StatusChanged,
}

enum WorkerCmd {
    EmitClosed(u32, u32),
    EmitAction(u32, String),
    Stop,
}

struct DaemonWorkerHandle {
    cmd_tx: mpsc::Sender<WorkerCmd>,
    join: Option<std::thread::JoinHandle<()>>,
}

#[derive(Default)]
struct BusDispatch {
    tx: Option<futures_mpsc::UnboundedSender<NotifBusEvent>>,
    backlog: Vec<NotifBusEvent>,
}

static STATUS: OnceLock<Mutex<NotifDaemonStatus>> = OnceLock::new();
static WORKER: OnceLock<Mutex<Option<DaemonWorkerHandle>>> = OnceLock::new();
static BUS_DISPATCH: OnceLock<Mutex<BusDispatch>> = OnceLock::new();
static NEXT_ID: AtomicU32 = AtomicU32::new(1);
static DND_STATE: AtomicBool = AtomicBool::new(false);
static UNREAD_COUNT: AtomicU32 = AtomicU32::new(0);

fn status_lock() -> &'static Mutex<NotifDaemonStatus> {
    STATUS.get_or_init(|| Mutex::new(NotifDaemonStatus::Disabled))
}

fn worker_lock() -> &'static Mutex<Option<DaemonWorkerHandle>> {
    WORKER.get_or_init(|| Mutex::new(None))
}

fn bus_dispatch_lock() -> &'static Mutex<BusDispatch> {
    BUS_DISPATCH.get_or_init(|| Mutex::new(BusDispatch::default()))
}

fn set_status(next: NotifDaemonStatus) {
    if let Ok(mut g) = status_lock().lock() {
        *g = next;
    }
    emit_bus_event(NotifBusEvent::StatusChanged);
}

fn emit_bus_event(ev: NotifBusEvent) {
    if let Ok(mut guard) = bus_dispatch_lock().lock() {
        if let Some(ref tx) = guard.tx {
            if tx.unbounded_send(ev.clone()).is_ok() {
                return;
            }
        }
        if guard.backlog.len() < 128 {
            guard.backlog.push(ev);
        }
    }
}

pub fn status() -> NotifDaemonStatus {
    status_lock()
        .lock()
        .map(|g| g.clone())
        .unwrap_or(NotifDaemonStatus::Disabled)
}

pub fn status_summary() -> String {
    match status() {
        NotifDaemonStatus::Disabled => "Disabled".to_string(),
        NotifDaemonStatus::Starting => "Claiming org.freedesktop.Notifications...".to_string(),
        NotifDaemonStatus::Active => "Active (org.freedesktop.Notifications)".to_string(),
        NotifDaemonStatus::Conflict(msg) => format!("Conflict: {}", msg),
        NotifDaemonStatus::Error(msg) => format!("Error: {}", msg),
    }
}

pub fn is_dnd() -> bool {
    DND_STATE.load(Ordering::Acquire)
}

pub fn unread_count() -> u32 {
    UNREAD_COUNT.load(Ordering::Acquire)
}

pub fn init() {
    let cfg = config::get();
    DND_STATE.store(cfg.notifications.dnd, Ordering::Release);
    if cfg.tools.notification_daemon == "native" {
        start_worker();
    } else {
        set_status(NotifDaemonStatus::Disabled);
    }
}

pub fn sync_daemon_from_config() {
    let cfg = config::get();
    DND_STATE.store(cfg.notifications.dnd, Ordering::Release);
    let want_native = cfg.tools.notification_daemon == "native";
    if want_native {
        let already_running = worker_lock()
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false);
        if !already_running {
            start_worker();
        }
    } else {
        stop_worker(true);
        set_status(NotifDaemonStatus::Disabled);
    }
    emit_bus_event(NotifBusEvent::SyncConfig);
}

pub fn shutdown() {
    stop_worker(true);
    if let Ok(mut g) = status_lock().lock() {
        *g = NotifDaemonStatus::Disabled;
    }
}

pub fn request_toggle_center() {
    emit_bus_event(NotifBusEvent::ToggleCenter);
}

pub fn request_toggle_dnd() {
    emit_bus_event(NotifBusEvent::ToggleDnd);
}

pub fn send_test_notification() {
    let id = allocate_notif_id(0);
    let incoming = IncomingNotification {
        id,
        replaces_id: 0,
        app_name: "Lily Dashboard".to_string(),
        app_icon: "dialog-information".to_string(),
        summary: "Verification code: 482910".to_string(),
        body: "Native notification daemon active. Use 482910 to test one-click OTP copy."
            .to_string(),
        actions: vec![
            ("default".to_string(), "Open Center".to_string()),
            ("ack".to_string(), "Acknowledge".to_string()),
        ],
        urgency: Urgency::Normal,
        resident: false,
        transient: false,
        suppress_sound: false,
        icon_image: None,
        expire_timeout: -1,
        timestamp_label: current_local_hhmm(),
    };
    emit_bus_event(NotifBusEvent::Incoming(incoming));
}

pub fn subscription() -> Subscription<NotifMsg> {
    Subscription::run(notif_event_stream).map(NotifMsg::BusEvent)
}

fn notif_event_stream() -> impl iced::futures::Stream<Item = NotifBusEvent> {
    stream::channel(
        32,
        |mut output: futures_mpsc::Sender<NotifBusEvent>| async move {
            use iced::futures::{SinkExt, StreamExt};
            let (tx, mut rx) = futures_mpsc::unbounded::<NotifBusEvent>();
            let backlog: Vec<NotifBusEvent> = {
                let mut guard = bus_dispatch_lock()
                    .lock()
                    .expect("notif bus dispatch mutex poisoned");
                guard.tx = Some(tx);
                guard.backlog.drain(..).collect()
            };

            for ev in backlog {
                if output.send(ev).await.is_err() {
                    return;
                }
            }

            while let Some(ev) = rx.next().await {
                if output.send(ev).await.is_err() {
                    break;
                }
            }

            if let Ok(mut guard) = bus_dispatch_lock().lock() {
                guard.tx = None;
            }
        },
    )
}

fn allocate_notif_id(replaces_id: u32) -> u32 {
    if replaces_id > 0 {
        return replaces_id;
    }
    loop {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        if id > 0 {
            return id;
        }
    }
}

fn send_worker_cmd(cmd: WorkerCmd) {
    if let Ok(guard) = worker_lock().lock() {
        if let Some(ref handle) = *guard {
            let _ = handle.cmd_tx.send(cmd);
        }
    }
}

// ==========================================
// 2. D-BUS SERVICE (`org.freedesktop.Notifications`)
// ==========================================

#[derive(Clone, Debug)]
struct RawImageData {
    width: i32,
    height: i32,
    rowstride: i32,
    has_alpha: bool,
    bits_per_sample: i32,
    channels: i32,
    data: Vec<u8>,
}

struct NotificationsDbusService;

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl NotificationsDbusService {
    fn get_capabilities(&self) -> Vec<String> {
        vec![
            "actions".to_string(),
            "body".to_string(),
            "body-markup".to_string(),
            "icon-static".to_string(),
            "persistence".to_string(),
            "sound".to_string(),
        ]
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        (
            "Lily Dashboard".to_string(),
            "lily-dashboard".to_string(),
            env!("CARGO_PKG_VERSION").to_string(),
            "1.2".to_string(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> u32 {
        let id = allocate_notif_id(replaces_id);
        let parsed = build_incoming_notification(
            id,
            replaces_id,
            app_name,
            app_icon,
            summary,
            body,
            actions,
            &hints,
            expire_timeout,
        );
        emit_bus_event(NotifBusEvent::Incoming(parsed));
        id
    }

    fn close_notification(&self, id: u32) {
        emit_bus_event(NotifBusEvent::RemoteClose(id));
    }

    #[zbus(signal)]
    async fn notification_closed(
        emitter: &SignalEmitter<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn action_invoked(
        emitter: &SignalEmitter<'_>,
        id: u32,
        action_key: &str,
    ) -> zbus::Result<()>;
}

fn start_worker() {
    stop_worker(true);
    set_status(NotifDaemonStatus::Starting);
    let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
    let cmd_tx_guard = cmd_tx.clone();
    let join = std::thread::Builder::new()
        .name("lily-iced-notif-dbus".to_string())
        .spawn(move || run_dbus_worker(cmd_rx))
        .ok();
    if let Ok(mut guard) = worker_lock().lock() {
        *guard = Some(DaemonWorkerHandle {
            cmd_tx: cmd_tx_guard,
            join,
        });
    }
}

fn stop_worker(wait_briefly: bool) {
    let handle = worker_lock().lock().ok().and_then(|mut g| g.take());
    if let Some(mut h) = handle {
        let _ = h.cmd_tx.send(WorkerCmd::Stop);
        if wait_briefly {
            if let Some(j) = h.join.take() {
                let _ = j.join();
            }
        }
    }
}

fn run_dbus_worker(cmd_rx: mpsc::Receiver<WorkerCmd>) {
    let conn = match zbus::blocking::Connection::session() {
        Ok(c) => c,
        Err(err) => {
            set_status(NotifDaemonStatus::Error(format!(
                "Session D-Bus connection failed: {}",
                err
            )));
            return;
        }
    };

    if let Err(err) = conn.object_server().at(DBUS_PATH, NotificationsDbusService) {
        set_status(NotifDaemonStatus::Error(format!(
            "Failed to register D-Bus object: {}",
            err
        )));
        return;
    }

    match conn.request_name_with_flags(DBUS_NAME, RequestNameFlags::DoNotQueue.into()) {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
            set_status(NotifDaemonStatus::Active);
        }
        Ok(RequestNameReply::Exists | RequestNameReply::InQueue) => {
            set_status(NotifDaemonStatus::Conflict(
                "Another notification daemon already owns org.freedesktop.Notifications"
                    .to_string(),
            ));
            return;
        }
        Err(err) => {
            set_status(NotifDaemonStatus::Error(format!(
                "Failed claiming {}: {}",
                DBUS_NAME, err
            )));
            return;
        }
    }

    // Zero-polling signal pump: blocks until UI emits a close/action or shutdown arrives.
    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            WorkerCmd::EmitClosed(id, reason) => {
                let _ = conn.emit_signal(
                    None::<&str>,
                    DBUS_PATH,
                    DBUS_NAME,
                    "NotificationClosed",
                    &(id, reason),
                );
            }
            WorkerCmd::EmitAction(id, key) => {
                let _ = conn.emit_signal(
                    None::<&str>,
                    DBUS_PATH,
                    DBUS_NAME,
                    "ActionInvoked",
                    &(id, key.as_str()),
                );
            }
            WorkerCmd::Stop => break,
        }
    }

    let _ = conn.release_name(DBUS_NAME);
}

// ==========================================
// 3. HINT PARSING, SANITIZATION & OTP HELPERS
// ==========================================

fn value_as_bool(v: &Value<'_>) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::U8(n) => Some(*n != 0),
        Value::I32(n) => Some(*n != 0),
        Value::U32(n) => Some(*n != 0),
        _ => None,
    }
}

fn value_as_u8(v: &Value<'_>) -> Option<u8> {
    match v {
        Value::U8(n) => Some(*n),
        Value::I32(n) => u8::try_from(*n).ok(),
        Value::U32(n) => u8::try_from(*n).ok(),
        Value::I16(n) => u8::try_from(*n).ok(),
        Value::U16(n) => u8::try_from(*n).ok(),
        _ => None,
    }
}

fn value_as_i32(v: &Value<'_>) -> Option<i32> {
    match v {
        Value::I32(n) => Some(*n),
        Value::U32(n) => i32::try_from(*n).ok(),
        Value::I16(n) => Some(*n as i32),
        Value::U16(n) => Some(*n as i32),
        Value::U8(n) => Some(*n as i32),
        _ => None,
    }
}

fn value_as_string(v: &Value<'_>) -> Option<String> {
    match v {
        Value::Str(s) => Some(s.as_str().to_string()),
        _ => None,
    }
}

fn extract_raw_image_data(v: &Value<'_>) -> Option<RawImageData> {
    let Value::Structure(st) = v else {
        return None;
    };
    let fields = st.fields();
    if fields.len() < 7 {
        return None;
    }
    let width = value_as_i32(&fields[0])?;
    let height = value_as_i32(&fields[1])?;
    let rowstride = value_as_i32(&fields[2])?;
    let has_alpha = value_as_bool(&fields[3])?;
    let bits_per_sample = value_as_i32(&fields[4])?;
    let channels = value_as_i32(&fields[5])?;
    let Value::Array(arr) = &fields[6] else {
        return None;
    };
    let mut data = Vec::with_capacity(arr.len());
    for item in arr.iter() {
        let b = value_as_u8(item)?;
        data.push(b);
    }
    Some(RawImageData {
        width,
        height,
        rowstride,
        has_alpha,
        bits_per_sample,
        channels,
        data,
    })
}

/// Safely validates and converts Freedesktop `image-data` / `icon_data` pixel buffers
/// into tightly packed RGBA8 bytes.
pub fn image_data_to_rgba(
    width: i32,
    height: i32,
    rowstride: i32,
    has_alpha: bool,
    bits_per_sample: i32,
    channels: i32,
    data: &[u8],
) -> Option<(i32, i32, Vec<u8>)> {
    if width <= 0 || height <= 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return None;
    }
    if bits_per_sample != 8 {
        return None;
    }
    let expected_channels = if has_alpha { 4 } else { 3 };
    if channels != expected_channels && channels != 3 && channels != 4 {
        return None;
    }
    let min_stride = width.checked_mul(channels)?;
    if rowstride < min_stride {
        return None;
    }
    let stride_usize = usize::try_from(rowstride).ok()?;
    let w_usize = usize::try_from(width).ok()?;
    let h_usize = usize::try_from(height).ok()?;
    let ch_usize = usize::try_from(channels).ok()?;
    let min_bytes = (h_usize - 1)
        .checked_mul(stride_usize)?
        .checked_add(w_usize.checked_mul(ch_usize)?)?;
    if data.len() < min_bytes {
        return None;
    }

    let mut rgba = Vec::with_capacity(w_usize * h_usize * 4);
    for y in 0..h_usize {
        let row_start = y * stride_usize;
        for x in 0..w_usize {
            let px = row_start + x * ch_usize;
            rgba.push(data[px]);
            rgba.push(data[px + 1]);
            rgba.push(data[px + 2]);
            rgba.push(if ch_usize == 4 { data[px + 3] } else { 255 });
        }
    }
    Some((width, height, rgba))
}

fn downscale_rgba_if_needed(w: i32, h: i32, rgba: Vec<u8>, max_dim: u32) -> (u32, u32, Vec<u8>) {
    let wu = w.max(1) as u32;
    let hu = h.max(1) as u32;
    if wu <= max_dim && hu <= max_dim {
        return (wu, hu, rgba);
    }
    let scale = (max_dim as f32 / wu as f32).min(max_dim as f32 / hu as f32);
    let tw = ((wu as f32 * scale).round() as u32).max(1);
    let th = ((hu as f32 * scale).round() as u32).max(1);
    let mut out = vec![0u8; (tw * th * 4) as usize];
    for dy in 0..th {
        let sy = ((dy as f32 / th as f32) * hu as f32).min((hu - 1) as f32) as u32;
        for dx in 0..tw {
            let sx = ((dx as f32 / tw as f32) * wu as f32).min((wu - 1) as f32) as u32;
            let src = ((sy * wu + sx) * 4) as usize;
            let dst = ((dy * tw + dx) * 4) as usize;
            if src + 4 <= rgba.len() && dst + 4 <= out.len() {
                out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
            }
        }
    }
    (tw, th, out)
}

fn decode_icon_file_40px(path: &Path) -> Option<Arc<CachedBgImage>> {
    if !path.is_file() {
        return None;
    }
    if bin_exists("ffmpeg") {
        if let Ok(out) = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-i",
                &path.to_string_lossy(),
                "-vf",
                "scale=40:40:force_original_aspect_ratio=decrease",
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "-",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            if out.status.success() && !out.stdout.is_empty() && out.stdout.len() % 4 == 0 {
                let pixels = out.stdout.len() / 4;
                if pixels == 40 * 40 {
                    return Some(make_cached_bg_image(40, 40, out.stdout));
                }
                let side = (pixels as f64).sqrt().round() as u32;
                if side > 0 && (side * side) as usize == pixels {
                    return Some(make_cached_bg_image(side, side, out.stdout));
                }
            }
        }
    }
    load_bg_image_cached(path)
}

fn resolve_named_icon_path(name: &str) -> Option<PathBuf> {
    let trimmed = name.trim().strip_prefix("file://").unwrap_or(name.trim());
    if trimmed.is_empty() {
        return None;
    }
    let direct = Path::new(trimmed);
    if direct.is_absolute() && direct.is_file() {
        return Some(direct.to_path_buf());
    }
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let icon_roots = [
        home.join(".local/share/icons"),
        home.join(".icons"),
        home.join(".local/share/flatpak/exports/share/icons"),
        PathBuf::from("/usr/share/icons"),
    ];
    let themes = ["hicolor", "Papirus", "Papirus-Dark", "Adwaita", "breeze"];
    let sizes = ["48x48", "32x32", "64x64", "128x128", "256x256"];
    let cats = ["apps", "status", "devices", "actions"];
    let exts = ["png", "bmp", "jpg", "webp"];

    for root in &icon_roots {
        if !root.is_dir() {
            continue;
        }
        for theme in themes {
            for sz in sizes {
                for cat in cats {
                    for ext in exts {
                        let cand = root
                            .join(theme)
                            .join(sz)
                            .join(cat)
                            .join(format!("{}.{}", trimmed, ext));
                        if cand.is_file() {
                            return Some(cand);
                        }
                    }
                }
            }
        }
    }
    for ext in exts {
        let cand = PathBuf::from(format!("/usr/share/pixmaps/{}.{}", trimmed, ext));
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn resolve_notification_icon(
    image_rgba: Option<(i32, i32, Vec<u8>)>,
    image_path: Option<&str>,
    app_icon: &str,
) -> Option<Arc<CachedBgImage>> {
    if let Some((w, h, rgba)) = image_rgba {
        let (tw, th, scaled) = downscale_rgba_if_needed(w, h, rgba, 40);
        return Some(make_cached_bg_image(tw, th, scaled));
    }
    if let Some(path_str) = image_path {
        let p = Path::new(path_str.strip_prefix("file://").unwrap_or(path_str));
        if let Some(img) = decode_icon_file_40px(p) {
            return Some(img);
        }
    }
    if !app_icon.trim().is_empty() {
        if let Some(p) = resolve_named_icon_path(app_icon) {
            if let Some(img) = decode_icon_file_40px(&p) {
                return Some(img);
            }
        }
    }
    None
}

fn current_local_hhmm() -> String {
    let (hhmm, _, _) = read_local_clock();
    hhmm
}

#[allow(clippy::too_many_arguments)]
fn build_incoming_notification(
    id: u32,
    replaces_id: u32,
    app_name: String,
    app_icon: String,
    summary: String,
    body: String,
    actions: Vec<String>,
    hints: &HashMap<String, OwnedValue>,
    expire_timeout: i32,
) -> IncomingNotification {
    let urgency = hints
        .get("urgency")
        .and_then(|ov| value_as_u8(ov))
        .map(Urgency::from_u8)
        .unwrap_or(Urgency::Normal);
    let resident = hints
        .get("resident")
        .and_then(|ov| value_as_bool(ov))
        .unwrap_or(false);
    let transient = hints
        .get("transient")
        .and_then(|ov| value_as_bool(ov))
        .unwrap_or(false);
    let suppress_sound = hints
        .get("suppress-sound")
        .and_then(|ov| value_as_bool(ov))
        .unwrap_or(false);

    let image_rgba = hints
        .get("image-data")
        .or_else(|| hints.get("image_data"))
        .or_else(|| hints.get("icon_data"))
        .and_then(|ov| extract_raw_image_data(ov))
        .and_then(|raw| {
            image_data_to_rgba(
                raw.width,
                raw.height,
                raw.rowstride,
                raw.has_alpha,
                raw.bits_per_sample,
                raw.channels,
                &raw.data,
            )
        });

    let image_path = hints
        .get("image-path")
        .or_else(|| hints.get("image_path"))
        .and_then(|ov| value_as_string(ov))
        .map(|s| s.strip_prefix("file://").unwrap_or(&s).to_string())
        .filter(|s| !s.trim().is_empty());

    let clean_app = {
        let trimmed = app_name.trim();
        if trimmed.is_empty() {
            hints
                .get("desktop-entry")
                .and_then(|ov| value_as_string(ov))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "System".to_string())
        } else {
            trimmed.to_string()
        }
    };

    let paired_actions: Vec<(String, String)> = actions
        .chunks_exact(2)
        .filter_map(|pair| {
            let key = pair[0].trim();
            let label = pair[1].trim();
            if key.is_empty() {
                None
            } else {
                Some((
                    key.to_string(),
                    if label.is_empty() {
                        key.to_string()
                    } else {
                        label.to_string()
                    },
                ))
            }
        })
        .collect();

    let clean_icon = app_icon.trim().to_string();
    let icon_image = resolve_notification_icon(image_rgba, image_path.as_deref(), &clean_icon);

    IncomingNotification {
        id,
        replaces_id,
        app_name: clean_app,
        app_icon: clean_icon,
        summary: sanitize_notification_body(summary.trim()),
        body: sanitize_notification_body(body.trim()),
        actions: paired_actions,
        urgency,
        resident,
        transient,
        suppress_sound,
        icon_image,
        expire_timeout,
        timestamp_label: current_local_hhmm(),
    }
}

/// Converts Freedesktop HTML/markup notification bodies (`<b>`, `<br>`, `<a href=...>`, entities)
/// into clean plain text safe for labels.
pub fn sanitize_notification_body(raw: &str) -> String {
    let mut text = raw
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("<br>", "\n")
        .replace("<BR>", "\n")
        .replace("</p>", "\n")
        .replace("<li>", "- ");

    let mut stripped = String::with_capacity(text.len());
    let mut in_tag = false;
    for ch in text.drain(..) {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => stripped.push(ch),
            _ => {}
        }
    }

    let decoded = stripped
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ");

    let mut lines: Vec<&str> = Vec::new();
    let mut prev_empty = false;
    for line in decoded.lines() {
        let t = line.trim_end();
        if t.trim().is_empty() {
            if !prev_empty && !lines.is_empty() {
                lines.push("");
            }
            prev_empty = true;
        } else {
            lines.push(t);
            prev_empty = false;
        }
    }
    lines.join("\n").trim().to_string()
}

/// Detects common 4-8 digit 2FA / OTP verification codes when verification context
/// is present, including split 6-digit codes like `123 456` or `123-456`.
pub fn extract_otp_code(summary: &str, body: &str) -> Option<String> {
    let combined = format!("{}\n{}", summary, body);
    let lower = combined.to_ascii_lowercase();
    const CONTEXT_KEYWORDS: &[&str] = &[
        "code",
        "otp",
        "2fa",
        "mfa",
        "verify",
        "verification",
        "passcode",
        "pin",
        "token",
        "auth",
        "login",
        "sign in",
        "sign-in",
        "security",
        "confirm",
    ];
    if !CONTEXT_KEYWORDS.iter().any(|kw| lower.contains(kw)) {
        return None;
    }

    // 1. Check split 3+3 digit patterns like "123 456" or "123-456"
    let chars: Vec<char> = combined.chars().collect();
    for i in 0..chars.len() {
        if i + 7 <= chars.len()
            && chars[i].is_ascii_digit()
            && chars[i + 1].is_ascii_digit()
            && chars[i + 2].is_ascii_digit()
            && (chars[i + 3] == ' ' || chars[i + 3] == '-')
            && chars[i + 4].is_ascii_digit()
            && chars[i + 5].is_ascii_digit()
            && chars[i + 6].is_ascii_digit()
        {
            let prev_ok = i == 0 || !chars[i - 1].is_ascii_alphanumeric();
            let next_ok = i + 7 == chars.len()
                || (!chars[i + 7].is_ascii_alphanumeric() && chars[i + 7] != '-');
            if prev_ok && next_ok {
                let code: String = [
                    chars[i],
                    chars[i + 1],
                    chars[i + 2],
                    chars[i + 4],
                    chars[i + 5],
                    chars[i + 6],
                ]
                .into_iter()
                .collect();
                return Some(code);
            }
        }
    }

    // 2. Check contiguous 4..=8 digit tokens not attached to dates, times, currency, or hex hashes.
    let bytes = combined.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let len = i - start;
            if (4..=8).contains(&len) {
                let prev = if start > 0 { Some(bytes[start - 1]) } else { None };
                let next = if i < bytes.len() { Some(bytes[i]) } else { None };
                let prev_ok = match prev {
                    None => true,
                    Some(b) => {
                        !b.is_ascii_alphanumeric()
                            && b != b':'
                            && b != b'$'
                            && b != b'-'
                            && b != b'/'
                            && b != b'.'
                            && b != b'#'
                    }
                };
                let next_ok = match next {
                    None => true,
                    Some(b'.') => !bytes.get(i + 1).is_some_and(|nb| nb.is_ascii_digit()),
                    Some(b) => {
                        !b.is_ascii_alphanumeric()
                            && b != b':'
                            && b != b'-'
                            && b != b'/'
                            && b != b'%'
                    }
                };
                if prev_ok && next_ok {
                    if let Ok(token) = std::str::from_utf8(&bytes[start..i]) {
                        return Some(token.to_string());
                    }
                }
            }
        } else {
            i += 1;
        }
    }

    None
}

// ==========================================
// 4. IN-RAM RING BUFFER & RECORD MODEL
// ==========================================

#[derive(Clone, Debug)]
pub struct NotifRecord {
    pub id: u32,
    pub app_name: String,
    pub app_icon: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<(String, String)>,
    pub urgency: Urgency,
    pub resident: bool,
    pub icon_image: Option<Arc<CachedBgImage>>,
    pub otp_code: Option<String>,
    pub timestamp_label: String,
}

impl NotifRecord {
    pub fn default_action_key(&self) -> Option<&str> {
        self.actions
            .iter()
            .find(|(k, _)| k == "default")
            .map(|(k, _)| k.as_str())
    }

    pub fn visible_actions(&self) -> impl Iterator<Item = &(String, String)> {
        self.actions.iter().filter(|(k, _)| k != "default")
    }
}

pub fn push_history_ring(
    history: &mut VecDeque<NotifRecord>,
    record: NotifRecord,
    replaces_id: u32,
    max_history: usize,
) {
    let cap = max_history.max(1);
    if replaces_id > 0 {
        if let Some(pos) = history.iter().position(|r| r.id == replaces_id) {
            history.remove(pos);
        }
    }
    history.push_front(record);
    while history.len() > cap {
        history.pop_back();
    }
}

pub fn is_app_muted(app_name: &str, muted_apps: &[String]) -> bool {
    let norm = app_name.trim().to_ascii_lowercase();
    !norm.is_empty()
        && muted_apps
            .iter()
            .any(|m| m.trim().eq_ignore_ascii_case(&norm))
}

// ==========================================
// 5. LAYER-SHELL GEOMETRY & STATE MACHINE
// ==========================================

pub fn corner_anchor_and_margin(corner: &str) -> (Anchor, Margin, bool) {
    let norm = corner.trim().to_ascii_lowercase();
    let is_bottom = norm.starts_with("bottom");
    let is_left = norm.ends_with("left");
    let anchor = match (is_bottom, is_left) {
        (false, false) => Anchor::Top | Anchor::Right,
        (false, true) => Anchor::Top | Anchor::Left,
        (true, false) => Anchor::Bottom | Anchor::Right,
        (true, true) => Anchor::Bottom | Anchor::Left,
    };
    let margin = Margin {
        top: if is_bottom { 0 } else { 16 },
        right: if is_left { 0 } else { 16 },
        bottom: if is_bottom { 16 } else { 0 },
        left: if is_left { 16 } else { 0 },
    };
    (anchor, margin, is_bottom)
}

pub fn estimate_toast_height(record: &NotifRecord) -> u32 {
    let has_icon = record.icon_image.is_some();
    let chars_per_line = if has_icon { 34 } else { 42 };
    let wrap_lines = |s: &str| -> u32 {
        if s.trim().is_empty() {
            return 0;
        }
        s.lines()
            .map(|line| {
                let len = line.chars().count().max(1);
                ((len + chars_per_line - 1) / chars_per_line) as u32
            })
            .sum::<u32>()
            .max(1)
    };

    let mut h: u32 = 24 + 22; // top/bottom padding (12*2) + header row
    let sum_lines = wrap_lines(&record.summary).min(3);
    let body_lines = wrap_lines(&record.body).min(5);
    let text_h = sum_lines * 18 + body_lines * 17 + if sum_lines > 0 && body_lines > 0 { 4 } else { 0 };
    let content_h = text_h.max(if has_icon { 42 } else { 18 });
    h += 6 + content_h;

    let has_actions = record.otp_code.is_some() || record.visible_actions().next().is_some();
    if has_actions {
        h += 6 + 28;
    }

    h.clamp(84, 240)
}

pub fn estimate_center_height(history: &VecDeque<NotifRecord>) -> u32 {
    if history.is_empty() {
        return 176;
    }
    let mut apps = HashSet::new();
    let mut body_h: u32 = 16;
    for r in history.iter().take(12) {
        apps.insert(r.app_name.to_ascii_lowercase());
        body_h += estimate_toast_height(r) + 6;
    }
    let group_headers = (apps.len() as u32) * 44;
    let total = 62 + body_h + group_headers;
    total.clamp(220, CENTER_MAX_HEIGHT)
}

pub fn toast_layer_settings(
    corner: &str,
    height: u32,
    rects: &[ResolvedRect],
    blur_radius: f32,
) -> NewLayerShellSettings {
    let (anchor, margin, _) = corner_anchor_and_margin(corner);
    NewLayerShellSettings {
        size: LayerSize::px(TOAST_WIDTH, height.max(1)),
        layer: Layer::Overlay,
        anchor,
        exclusive_zone: Some(0),
        margin: Some(margin),
        keyboard_interactivity: KeyboardInteractivity::None,
        output_option: OutputOption::Active,
        events_transparent: false,
        namespace: Some(NOTIF_TOAST_NAMESPACE.to_string()),
        blur_option: blur::blur_option_for_rects_with_radius(rects, blur_radius),
    }
}

pub fn center_layer_settings(
    corner: &str,
    height: u32,
    blur_radius: f32,
) -> NewLayerShellSettings {
    let (anchor, margin, _) = corner_anchor_and_margin(corner);
    NewLayerShellSettings {
        size: LayerSize::px(CENTER_WIDTH, height.max(176)),
        layer: Layer::Overlay,
        anchor,
        exclusive_zone: Some(0),
        margin: Some(margin),
        keyboard_interactivity: KeyboardInteractivity::OnDemand,
        output_option: OutputOption::Active,
        events_transparent: false,
        namespace: Some(NOTIF_CENTER_NAMESPACE.to_string()),
        blur_option: blur::blur_option_for_rects_with_radius(
            &[ResolvedRect {
                x: 0,
                y: 0,
                w: CENTER_WIDTH as i32,
                h: height.max(176) as i32,
            }],
            blur_radius,
        ),
    }
}

#[derive(Clone, Debug)]
struct LiveToast {
    record: NotifRecord,
    height: u32,
    timeout_ms: u32,
    timeout_gen: u64,
    hovered: bool,
    exiting: bool,
    collapse_motion: MotionValue,
}

impl LiveToast {
    fn collapse_factor(&self) -> f32 {
        if self.exiting {
            clamp_alpha(self.collapse_motion.value())
        } else {
            1.0
        }
    }

    fn visible_height(&self) -> f32 {
        (self.height as f32 * self.collapse_factor())
            .round()
            .max(0.0)
    }

    fn start_exit(&mut self) {
        self.exiting = true;
        self.hovered = false;
        self.timeout_gen = self.timeout_gen.wrapping_add(1);
        self.collapse_motion = MotionValue::starting_from(1.0, 0.0, TOAST_EXIT_DURATION);
    }
}

#[derive(Clone, Debug)]
pub enum NotifMsg {
    BusEvent(NotifBusEvent),
    ToggleCenter,
    OpenCenter,
    CloseCenter,
    ToggleDnd,
    ClearAll,
    ClearAppGroup(String),
    ToggleAppMute(String),
    DismissToast(u32),
    DismissHistory(u32),
    InvokeAction {
        id: u32,
        key: String,
        is_toast: bool,
        resident: bool,
    },
    ClickToastBody(u32),
    CopyOtp {
        id: u32,
        code: String,
    },
    ClearCopiedBadge {
        id: u32,
        gen: u64,
    },
    ToastHover(u32, bool),
    ToastTimeout {
        id: u32,
        gen: u64,
    },
    SyncConfig,
    SendTest,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotifAction {
    None,
    Batch(Vec<NotifAction>),
    SpawnToast {
        corner: String,
        height: u32,
        rects: Vec<ResolvedRect>,
    },
    UpdateToast {
        id: Id,
        corner: String,
        height: u32,
        input_rects: Vec<ResolvedRect>,
        blur_rects: Vec<ResolvedRect>,
    },
    UpdateToastRegions {
        id: Id,
        input_rects: Vec<ResolvedRect>,
        blur_rects: Vec<ResolvedRect>,
    },
    CloseToast(Id),
    SpawnCenter {
        corner: String,
        height: u32,
    },
    UpdateCenter {
        id: Id,
        corner: String,
        height: u32,
    },
    CloseCenter(Id),
    BadgeChanged {
        unread: u32,
        dnd: bool,
    },
}

pub struct NotificationsState {
    pub toast_window_id: Option<Id>,
    pub center_window_id: Option<Id>,
    pub dnd: bool,
    pub corner: String,
    history: VecDeque<NotifRecord>,
    live_toasts: Vec<LiveToast>,
    copied_otp: HashMap<u32, u64>,
    copied_gen_seq: u64,
    center_open: bool,
    last_toast_size: (u32, u32),
    last_toast_corner: String,
    last_toast_input_rects: Vec<ResolvedRect>,
    last_toast_blur_rects: Vec<ResolvedRect>,
    last_center_height: u32,
}

impl Default for NotificationsState {
    fn default() -> Self {
        Self::new()
    }
}

impl NotificationsState {
    pub fn new() -> Self {
        let cfg = config::get();
        DND_STATE.store(cfg.notifications.dnd, Ordering::Release);
        UNREAD_COUNT.store(0, Ordering::Release);
        Self {
            toast_window_id: None,
            center_window_id: None,
            dnd: cfg.notifications.dnd,
            corner: cfg.notifications.corner,
            history: VecDeque::new(),
            live_toasts: Vec::new(),
            copied_otp: HashMap::new(),
            copied_gen_seq: 0,
            center_open: false,
            last_toast_size: (0, 0),
            last_toast_corner: String::new(),
            last_toast_input_rects: Vec::new(),
            last_toast_blur_rects: Vec::new(),
            last_center_height: 0,
        }
    }

    pub fn unread_count(&self) -> u32 {
        self.history.len() as u32
    }

    pub fn is_center_open(&self) -> bool {
        self.center_open
    }

    pub fn is_animating(&self) -> bool {
        self.live_toasts.iter().any(|t| t.exiting)
    }

    pub fn handle_toast_window_closed(&mut self) {
        self.toast_window_id = None;
        self.last_toast_size = (0, 0);
        self.last_toast_corner.clear();
        self.last_toast_input_rects.clear();
        self.last_toast_blur_rects.clear();
        for t in &mut self.live_toasts {
            t.timeout_gen = t.timeout_gen.wrapping_add(1);
        }
        self.live_toasts.clear();
    }

    pub fn handle_center_window_closed(&mut self) {
        self.center_window_id = None;
        self.center_open = false;
        self.last_center_height = 0;
    }

    fn ordered_toast_indices(&self) -> Vec<usize> {
        let is_bottom = self.corner.trim().to_ascii_lowercase().starts_with("bottom");
        if is_bottom {
            // Oldest at top, newest at bottom (nearest bottom corner)
            (0..self.live_toasts.len()).collect()
        } else {
            // Newest at top (nearest top corner)
            (0..self.live_toasts.len()).rev().collect()
        }
    }

    /// Computes ordered `(toast_idx, collapse_factor, visible_height_px, gap_after_px)`
    /// entries so collapsing any toast smoothly shrinks both its height and adjacent gap.
    fn ordered_toast_layout_entries(&self) -> Vec<(usize, f32, i32, i32)> {
        let indices = self.ordered_toast_indices();
        if indices.is_empty() {
            return Vec::new();
        }
        let factors: Vec<f32> = indices
            .iter()
            .map(|&idx| self.live_toasts[idx].collapse_factor())
            .collect();
        let anchor = indices
            .iter()
            .position(|&idx| !self.live_toasts[idx].exiting)
            .unwrap_or_else(|| {
                factors
                    .iter()
                    .enumerate()
                    .max_by(|(_, a), (_, b)| a.total_cmp(b))
                    .map(|(i, _)| i)
                    .unwrap_or(0)
            });

        let mut entries = Vec::with_capacity(indices.len());
        for (pos, &idx) in indices.iter().enumerate() {
            let factor = factors[pos];
            let vis_h_px = self.live_toasts[idx].visible_height() as i32;
            let gap_after_px = if pos + 1 < indices.len() {
                let gf = if pos < anchor {
                    factors[pos]
                } else {
                    factors[pos + 1]
                };
                (TOAST_GAP as f32 * gf).round().max(0.0) as i32
            } else {
                0
            };
            entries.push((idx, factor, vis_h_px, gap_after_px));
        }
        entries
    }

    /// Computes total toast-stack window height and exact per-toast `ResolvedRect`s,
    /// preserving 10px transparent click-through gaps between stacked cards.
    pub fn toast_card_rects(&self) -> (u32, Vec<ResolvedRect>) {
        let entries = self.ordered_toast_layout_entries();
        if entries.is_empty() {
            return (0, Vec::new());
        }
        let mut rects = Vec::with_capacity(entries.len());
        let mut y: i32 = 0;
        for (_, _, vis_h, gap_after) in entries {
            if vis_h > 0 {
                rects.push(ResolvedRect {
                    x: 0,
                    y,
                    w: TOAST_WIDTH as i32,
                    h: vis_h,
                });
            }
            y += vis_h + gap_after;
        }
        (y.max(1) as u32, rects)
    }

    fn toast_surface_regions_for_height(
        &self,
        surface_height_override: Option<u32>,
    ) -> (u32, Vec<ResolvedRect>, Vec<ResolvedRect>) {
        let entries = self.ordered_toast_layout_entries();
        if entries.is_empty() {
            return (0, Vec::new(), Vec::new());
        }
        let stack_h: u32 = entries
            .iter()
            .map(|(_, _, vis_h, gap_after)| (*vis_h + *gap_after).max(0) as u32)
            .sum();
        let surface_h = surface_height_override
            .unwrap_or_else(|| self.last_toast_size.1.max(stack_h))
            .max(1);
        let is_bottom = self.corner.trim().to_ascii_lowercase().starts_with("bottom");
        let y_offset = if is_bottom {
            (surface_h as i32 - stack_h as i32).max(0)
        } else {
            0
        };

        let mut input_rects = Vec::with_capacity(entries.len());
        let mut blur_rects = Vec::with_capacity(entries.len());
        let mut y = y_offset;
        for (idx, factor, vis_h, gap_after) in entries {
            let toast = &self.live_toasts[idx];
            if !toast.exiting && vis_h > 0 {
                let rect = ResolvedRect {
                    x: 0,
                    y,
                    w: TOAST_WIDTH as i32,
                    h: vis_h,
                };
                input_rects.push(rect);
                blur_rects.push(rect);
            } else if toast.exiting
                && vis_h >= EXIT_BLUR_MIN_HEIGHT
                && factor >= EXIT_BLUR_MIN_OPACITY
            {
                blur_rects.push(ResolvedRect {
                    x: 0,
                    y,
                    w: TOAST_WIDTH as i32,
                    h: vis_h,
                });
            }
            y += vis_h + gap_after;
        }
        (stack_h, input_rects, blur_rects)
    }

    /// Computes `(stack_height, input_rects, blur_rects)` relative to the current toast surface.
    /// Exiting toasts are immediately excluded from `input_rects` so clicks pass through.
    pub fn toast_surface_regions(&self) -> (u32, Vec<ResolvedRect>, Vec<ResolvedRect>) {
        self.toast_surface_regions_for_height(None)
    }

    pub fn center_height(&self) -> u32 {
        estimate_center_height(&self.history)
    }

    fn sync_atomics(&self) -> NotifAction {
        let unread = self.history.len() as u32;
        UNREAD_COUNT.store(unread, Ordering::Release);
        DND_STATE.store(self.dnd, Ordering::Release);
        NotifAction::BadgeChanged {
            unread,
            dnd: self.dnd,
        }
    }

    fn sync_toast_window_action(&mut self) -> NotifAction {
        if self.live_toasts.is_empty() {
            self.last_toast_size = (0, 0);
            self.last_toast_corner.clear();
            self.last_toast_input_rects.clear();
            self.last_toast_blur_rects.clear();
            if let Some(id) = self.toast_window_id.take() {
                return NotifAction::CloseToast(id);
            }
            return NotifAction::None;
        }

        let entries = self.ordered_toast_layout_entries();
        let stack_h: u32 = entries
            .iter()
            .map(|(_, _, vis_h, gap_after)| (*vis_h + *gap_after).max(0) as u32)
            .sum();

        match self.toast_window_id {
            None => {
                let target_h = stack_h.max(1);
                let (_, input_rects, blur_rects) =
                    self.toast_surface_regions_for_height(Some(target_h));
                self.last_toast_size = (TOAST_WIDTH, target_h);
                self.last_toast_corner = self.corner.clone();
                self.last_toast_input_rects = input_rects;
                self.last_toast_blur_rects = blur_rects.clone();
                NotifAction::SpawnToast {
                    corner: self.corner.clone(),
                    height: target_h,
                    rects: blur_rects,
                }
            }
            Some(id) => {
                if self.is_animating() {
                    let target_h = self.last_toast_size.1.max(stack_h).max(1);
                    let (_, input_rects, blur_rects) =
                        self.toast_surface_regions_for_height(Some(target_h));
                    if target_h > self.last_toast_size.1 || self.last_toast_corner != self.corner {
                        self.last_toast_size = (TOAST_WIDTH, target_h);
                        self.last_toast_corner = self.corner.clone();
                        self.last_toast_input_rects = input_rects.clone();
                        self.last_toast_blur_rects = blur_rects.clone();
                        NotifAction::UpdateToast {
                            id,
                            corner: self.corner.clone(),
                            height: target_h,
                            input_rects,
                            blur_rects,
                        }
                    } else if input_rects != self.last_toast_input_rects
                        || blur_rects != self.last_toast_blur_rects
                    {
                        self.last_toast_input_rects = input_rects.clone();
                        self.last_toast_blur_rects = blur_rects.clone();
                        NotifAction::UpdateToastRegions {
                            id,
                            input_rects,
                            blur_rects,
                        }
                    } else {
                        NotifAction::None
                    }
                } else {
                    let target_h = stack_h.max(1);
                    let (_, input_rects, blur_rects) =
                        self.toast_surface_regions_for_height(Some(target_h));
                    if target_h != self.last_toast_size.1
                        || self.last_toast_corner != self.corner
                        || input_rects != self.last_toast_input_rects
                        || blur_rects != self.last_toast_blur_rects
                    {
                        self.last_toast_size = (TOAST_WIDTH, target_h);
                        self.last_toast_corner = self.corner.clone();
                        self.last_toast_input_rects = input_rects.clone();
                        self.last_toast_blur_rects = blur_rects.clone();
                        NotifAction::UpdateToast {
                            id,
                            corner: self.corner.clone(),
                            height: target_h,
                            input_rects,
                            blur_rects,
                        }
                    } else {
                        NotifAction::None
                    }
                }
            }
        }
    }

    fn sync_center_window_action(&mut self) -> NotifAction {
        if !self.center_open {
            self.last_center_height = 0;
            if let Some(id) = self.center_window_id.take() {
                return NotifAction::CloseCenter(id);
            }
            return NotifAction::None;
        }
        let h = self.center_height();
        match self.center_window_id {
            None => {
                self.last_center_height = h;
                NotifAction::SpawnCenter {
                    corner: self.corner.clone(),
                    height: h,
                }
            }
            Some(id) if self.last_center_height != h => {
                self.last_center_height = h;
                NotifAction::UpdateCenter {
                    id,
                    corner: self.corner.clone(),
                    height: h,
                }
            }
            Some(_) => NotifAction::None,
        }
    }

    fn clear_live_toasts(&mut self, emit_closed: bool) -> NotifAction {
        for t in self.live_toasts.drain(..) {
            if emit_closed && !t.exiting {
                send_worker_cmd(WorkerCmd::EmitClosed(t.record.id, 2));
            }
        }
        self.sync_toast_window_action()
    }

    fn start_exit_toast(&mut self, id: u32, reason: u32) -> bool {
        let Some(toast) = self.live_toasts.iter_mut().find(|t| t.record.id == id) else {
            return false;
        };
        if toast.exiting {
            return false;
        }
        toast.start_exit();
        send_worker_cmd(WorkerCmd::EmitClosed(id, reason));
        true
    }

    fn dismiss_toast(&mut self, id: u32, reason: u32) -> NotifAction {
        if self.start_exit_toast(id, reason) {
            self.sync_toast_window_action()
        } else {
            NotifAction::None
        }
    }

    pub fn tick_animations(&mut self, now: Instant) -> NotifAction {
        if !self.is_animating() {
            return NotifAction::None;
        }
        for toast in &mut self.live_toasts {
            if toast.exiting {
                let _ = toast.collapse_motion.advance(now);
            }
        }
        self.live_toasts
            .retain(|t| !t.exiting || t.collapse_motion.is_animating());
        self.sync_toast_window_action()
    }

    fn handle_incoming(&mut self, incoming: IncomingNotification) -> (Task<NotifMsg>, NotifAction) {
        let cfg = config::get();
        self.corner = cfg.notifications.corner.clone();

        let otp_code = if cfg.notifications.show_otp_copy {
            extract_otp_code(&incoming.summary, &incoming.body)
        } else {
            None
        };

        let record = NotifRecord {
            id: incoming.id,
            app_name: incoming.app_name.clone(),
            app_icon: incoming.app_icon.clone(),
            summary: incoming.summary.clone(),
            body: incoming.body.clone(),
            actions: incoming.actions.clone(),
            urgency: incoming.urgency,
            resident: incoming.resident,
            icon_image: incoming.icon_image.clone(),
            otp_code,
            timestamp_label: incoming.timestamp_label.clone(),
        };

        if !incoming.transient {
            push_history_ring(
                &mut self.history,
                record.clone(),
                incoming.replaces_id,
                cfg.notifications.max_history,
            );
        }

        let app_muted = is_app_muted(&record.app_name, &cfg.notifications.muted_apps);
        let suppress_popup = self.dnd || app_muted || self.center_open;

        let mut tasks = Vec::new();
        let mut actions = Vec::new();

        if !suppress_popup {
            if cfg.notifications.play_sounds && !incoming.suppress_sound {
                let ev = match record.urgency {
                    Urgency::Low => SoundEvent::NotifLow,
                    Urgency::Normal => SoundEvent::NotifNormal,
                    Urgency::Critical => SoundEvent::NotifCritical,
                };
                sounds::play(ev);
            }

            let timeout_ms = if incoming.expire_timeout == 0 || record.urgency == Urgency::Critical
            {
                0
            } else if incoming.expire_timeout > 0 {
                (incoming.expire_timeout as u32).clamp(1000, 60_000)
            } else {
                cfg.notifications.default_timeout_ms
            };

            if let Some(pos) = self.live_toasts.iter().position(|t| t.record.id == record.id) {
                self.live_toasts.remove(pos);
            }

            let max_visible = cfg.notifications.max_visible_toasts.max(1);
            while self.live_toasts.iter().filter(|t| !t.exiting).count() >= max_visible {
                if let Some(pos) = self.live_toasts.iter().position(|t| !t.exiting) {
                    let oldest = self.live_toasts.remove(pos);
                    send_worker_cmd(WorkerCmd::EmitClosed(oldest.record.id, 1));
                } else {
                    break;
                }
            }

            let height = estimate_toast_height(&record);
            let toast_id = record.id;
            let gen = 1u64;
            self.live_toasts.push(LiveToast {
                record,
                height,
                timeout_ms,
                timeout_gen: gen,
                hovered: false,
                exiting: false,
                collapse_motion: MotionValue::new(1.0, TOAST_EXIT_DURATION),
            });

            if timeout_ms > 0 {
                tasks.push(Task::perform(
                    async_sleep(Duration::from_millis(u64::from(timeout_ms))),
                    move |_| NotifMsg::ToastTimeout { id: toast_id, gen },
                ));
            }

            let toast_act = self.sync_toast_window_action();
            if toast_act != NotifAction::None {
                actions.push(toast_act);
            }
        }

        if self.center_open {
            let c_act = self.sync_center_window_action();
            if c_act != NotifAction::None {
                actions.push(c_act);
            }
        }

        actions.push(self.sync_atomics());
        (Task::batch(tasks), collapse_actions(actions))
    }

    pub fn update(&mut self, msg: NotifMsg) -> (Task<NotifMsg>, NotifAction) {
        match msg {
            NotifMsg::BusEvent(ev) => match ev {
                NotifBusEvent::Incoming(inc) => self.handle_incoming(inc),
                NotifBusEvent::RemoteClose(id) => {
                    let act = self.dismiss_toast(id, 3);
                    (Task::none(), act)
                }
                NotifBusEvent::ToggleCenter => self.update(NotifMsg::ToggleCenter),
                NotifBusEvent::ToggleDnd => self.update(NotifMsg::ToggleDnd),
                NotifBusEvent::SyncConfig => self.update(NotifMsg::SyncConfig),
                NotifBusEvent::StatusChanged => (Task::none(), NotifAction::None),
            },
            NotifMsg::ToggleCenter => {
                if self.center_open {
                    self.update(NotifMsg::CloseCenter)
                } else {
                    self.update(NotifMsg::OpenCenter)
                }
            }
            NotifMsg::OpenCenter => {
                self.center_open = true;
                self.corner = config::get().notifications.corner;
                let mut actions = Vec::new();
                let t_act = self.clear_live_toasts(false);
                if t_act != NotifAction::None {
                    actions.push(t_act);
                }
                let c_act = self.sync_center_window_action();
                if c_act != NotifAction::None {
                    actions.push(c_act);
                }
                (Task::none(), collapse_actions(actions))
            }
            NotifMsg::CloseCenter => {
                self.center_open = false;
                let c_act = self.sync_center_window_action();
                (Task::none(), c_act)
            }
            NotifMsg::ToggleDnd => {
                let next = !self.dnd;
                self.dnd = next;
                config::update(|c| c.notifications.dnd = next);
                let mut actions = Vec::new();
                if next {
                    let t_act = self.clear_live_toasts(true);
                    if t_act != NotifAction::None {
                        actions.push(t_act);
                    }
                }
                if self.center_open {
                    let c_act = self.sync_center_window_action();
                    if c_act != NotifAction::None {
                        actions.push(c_act);
                    }
                }
                actions.push(self.sync_atomics());
                (Task::none(), collapse_actions(actions))
            }
            NotifMsg::ClearAll => {
                self.history.clear();
                let mut actions = Vec::new();
                let t_act = self.clear_live_toasts(true);
                if t_act != NotifAction::None {
                    actions.push(t_act);
                }
                if self.center_open {
                    let c_act = self.sync_center_window_action();
                    if c_act != NotifAction::None {
                        actions.push(c_act);
                    }
                }
                actions.push(self.sync_atomics());
                (Task::none(), collapse_actions(actions))
            }
            NotifMsg::ClearAppGroup(app_name) => {
                let mut removed_ids = Vec::new();
                self.history.retain(|r| {
                    if r.app_name.eq_ignore_ascii_case(&app_name) {
                        removed_ids.push(r.id);
                        false
                    } else {
                        true
                    }
                });
                let mut actions = Vec::new();
                let mut any_exited = false;
                for id in removed_ids {
                    if self.start_exit_toast(id, 2) {
                        any_exited = true;
                    }
                }
                if any_exited {
                    let t_act = self.sync_toast_window_action();
                    if t_act != NotifAction::None {
                        actions.push(t_act);
                    }
                }
                if self.center_open {
                    let c_act = self.sync_center_window_action();
                    if c_act != NotifAction::None {
                        actions.push(c_act);
                    }
                }
                actions.push(self.sync_atomics());
                (Task::none(), collapse_actions(actions))
            }
            NotifMsg::ToggleAppMute(app_name) => {
                config::update(|c| {
                    if let Some(pos) = c
                        .notifications
                        .muted_apps
                        .iter()
                        .position(|a| a.eq_ignore_ascii_case(&app_name))
                    {
                        c.notifications.muted_apps.remove(pos);
                    } else {
                        c.notifications.muted_apps.push(app_name);
                    }
                });
                let c_act = if self.center_open {
                    self.sync_center_window_action()
                } else {
                    NotifAction::None
                };
                (Task::none(), c_act)
            }
            NotifMsg::DismissToast(id) => {
                let act = self.dismiss_toast(id, 2);
                (Task::none(), act)
            }
            NotifMsg::DismissHistory(id) => {
                if let Some(pos) = self.history.iter().position(|r| r.id == id) {
                    self.history.remove(pos);
                }
                let mut actions = Vec::new();
                let t_act = self.dismiss_toast(id, 2);
                if t_act != NotifAction::None {
                    actions.push(t_act);
                }
                if self.center_open {
                    let c_act = self.sync_center_window_action();
                    if c_act != NotifAction::None {
                        actions.push(c_act);
                    }
                }
                actions.push(self.sync_atomics());
                (Task::none(), collapse_actions(actions))
            }
            NotifMsg::InvokeAction {
                id,
                key,
                is_toast,
                resident,
            } => {
                if is_toast {
                    let Some(toast) = self.live_toasts.iter().find(|t| t.record.id == id) else {
                        return (Task::none(), NotifAction::None);
                    };
                    if toast.exiting {
                        return (Task::none(), NotifAction::None);
                    }
                }
                send_worker_cmd(WorkerCmd::EmitAction(id, key));
                if resident {
                    return (Task::none(), NotifAction::None);
                }
                if is_toast {
                    self.update(NotifMsg::DismissToast(id))
                } else {
                    self.update(NotifMsg::DismissHistory(id))
                }
            }
            NotifMsg::ClickToastBody(id) => {
                let Some(toast) = self.live_toasts.iter().find(|t| t.record.id == id) else {
                    return (Task::none(), NotifAction::None);
                };
                if toast.exiting {
                    return (Task::none(), NotifAction::None);
                }
                let resident = toast.record.resident;
                if let Some(key) = toast.record.default_action_key().map(str::to_string) {
                    send_worker_cmd(WorkerCmd::EmitAction(id, key));
                    if resident {
                        return (Task::none(), NotifAction::None);
                    }
                }
                let act = self.dismiss_toast(id, 2);
                (Task::none(), act)
            }
            NotifMsg::CopyOtp { id, code } => {
                self.copied_gen_seq = self.copied_gen_seq.wrapping_add(1);
                let gen = self.copied_gen_seq;
                self.copied_otp.insert(id, gen);
                let copy_task = spawn_blocking_task(move || {
                    let _ = Command::new("wl-copy").args(["--", &code]).spawn();
                    NotifMsg::BusEvent(NotifBusEvent::StatusChanged)
                });
                let clear_task = Task::perform(
                    async_sleep(Duration::from_millis(COPIED_BADGE_MS)),
                    move |_| NotifMsg::ClearCopiedBadge { id, gen },
                );
                (Task::batch([copy_task, clear_task]), NotifAction::None)
            }
            NotifMsg::ClearCopiedBadge { id, gen } => {
                if self.copied_otp.get(&id).copied() == Some(gen) {
                    self.copied_otp.remove(&id);
                }
                (Task::none(), NotifAction::None)
            }
            NotifMsg::ToastHover(id, hovering) => {
                if let Some(toast) = self
                    .live_toasts
                    .iter_mut()
                    .find(|t| t.record.id == id && !t.exiting)
                {
                    toast.hovered = hovering;
                    toast.timeout_gen = toast.timeout_gen.wrapping_add(1);
                    if !hovering && toast.timeout_ms > 0 {
                        let gen = toast.timeout_gen;
                        let ms = toast.timeout_ms;
                        let task = Task::perform(
                            async_sleep(Duration::from_millis(u64::from(ms))),
                            move |_| NotifMsg::ToastTimeout { id, gen },
                        );
                        return (task, NotifAction::None);
                    }
                }
                (Task::none(), NotifAction::None)
            }
            NotifMsg::ToastTimeout { id, gen } => {
                let should_close = self
                    .live_toasts
                    .iter()
                    .find(|t| t.record.id == id)
                    .is_some_and(|t| !t.exiting && t.timeout_gen == gen && !t.hovered);
                if should_close {
                    let act = self.dismiss_toast(id, 1);
                    (Task::none(), act)
                } else {
                    (Task::none(), NotifAction::None)
                }
            }
            NotifMsg::SyncConfig => {
                let cfg = config::get();
                self.dnd = cfg.notifications.dnd;
                self.corner = cfg.notifications.corner.clone();
                let mut actions = Vec::new();
                if cfg.tools.notification_daemon != "native" {
                    self.center_open = false;
                    let t_act = self.clear_live_toasts(false);
                    if t_act != NotifAction::None {
                        actions.push(t_act);
                    }
                    let c_act = self.sync_center_window_action();
                    if c_act != NotifAction::None {
                        actions.push(c_act);
                    }
                } else {
                    let t_act = self.sync_toast_window_action();
                    if t_act != NotifAction::None {
                        actions.push(t_act);
                    }
                    let c_act = self.sync_center_window_action();
                    if c_act != NotifAction::None {
                        actions.push(c_act);
                    }
                }
                actions.push(self.sync_atomics());
                (Task::none(), collapse_actions(actions))
            }
            NotifMsg::SendTest => {
                send_test_notification();
                (Task::none(), NotifAction::None)
            }
        }
    }

    // ==========================================
    // 6. VIEWS (TOAST STACK & NOTIFICATION CENTER)
    // ==========================================

    fn view_card_content<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        record: &'a NotifRecord,
        is_toast: bool,
        opacity: f32,
    ) -> Element<'a, NotifMsg> {
        let op = clamp_alpha(opacity);
        let dismiss_msg = if is_toast {
            NotifMsg::DismissToast(record.id)
        } else {
            NotifMsg::DismissHistory(record.id)
        };

        let hdr = row![
            text(&record.app_name)
                .size(tokens.fs(11.0))
                .font(tokens.ui_font_bold())
                .color(scale_color_alpha(tokens.fg_muted(), op))
                .width(Length::Fill),
            text(&record.timestamp_label)
                .size(tokens.fs(11.0))
                .font(tokens.mono_font_face())
                .color(scale_color_alpha(tokens.fg_muted(), op)),
            line_del_btn(tokens, "×", dismiss_msg),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let mut text_col = column![].spacing(3).width(Length::Fill);
        if !record.summary.is_empty() {
            text_col = text_col.push(
                text(&record.summary)
                    .size(tokens.fs(14.0))
                    .font(tokens.ui_font_bold())
                    .color(scale_color_alpha(tokens.fg_main(), op)),
            );
        }
        if !record.body.is_empty() {
            text_col = text_col.push(
                text(&record.body)
                    .size(tokens.fs(13.0))
                    .color(scale_color_alpha(
                        Color {
                            a: 0.90,
                            ..tokens.fg_main()
                        },
                        op,
                    )),
            );
        }

        let mut content_row = row![].spacing(10).align_y(Alignment::Start);
        if let Some(ref img) = record.icon_image {
            let mut img_style = FrameStyle::default();
            img_style.background_image = Some(Arc::clone(img));
            img_style.radius = border::Radius::from((8.0 * tokens.rounding_scale).max(0.0));
            img_style.opacity = op;
            content_row = content_row.push(
                StyledFrame::new(Space::new().width(40).height(40))
                    .width(Length::Fixed(40.0))
                    .height(Length::Fixed(40.0))
                    .style(img_style),
            );
        }
        content_row = content_row.push(text_col);

        let mut card_col = column![hdr, content_row].spacing(6).width(Length::Fill);

        let visible_actions: Vec<&(String, String)> = record.visible_actions().collect();
        if record.otp_code.is_some() || !visible_actions.is_empty() {
            let mut act_row = row![].spacing(6).align_y(Alignment::Center);

            if let Some(ref code) = record.otp_code {
                let copied = self.copied_otp.contains_key(&record.id);
                let label = if copied {
                    "󰄬 Copied".to_string()
                } else {
                    format!("󰆏 Copy {}", code)
                };
                let otp_bg = scale_color_alpha(
                    if copied {
                        tokens.accent(0.38)
                    } else {
                        tokens.accent(0.24)
                    },
                    op,
                );
                let otp_hover = scale_color_alpha(tokens.accent(0.38), op);
                let otp_border = scale_color_alpha(tokens.accent2(1.0), op);
                let otp_fg = scale_color_alpha(tokens.accent2(1.0), op);
                let r = (9.0 * tokens.rounding_scale).max(0.0);
                act_row = act_row.push(
                    button(
                        text(label)
                            .size(tokens.fs(12.0))
                            .font(tokens.mono_font_bold())
                            .color(otp_fg),
                    )
                    .on_press(NotifMsg::CopyOtp {
                        id: record.id,
                        code: code.clone(),
                    })
                    .padding([4, 10])
                    .style(move |_, status| {
                        let bg = match status {
                            button::Status::Hovered | button::Status::Pressed => otp_hover,
                            _ => otp_bg,
                        };
                        button::Style {
                            background: Some(Background::Color(bg)),
                            text_color: otp_fg,
                            border: Border {
                                color: otp_border,
                                width: 1.0,
                                radius: border::Radius::from(r),
                            },
                            ..Default::default()
                        }
                    }),
                );
            }

            let act_r = (8.0 * tokens.rounding_scale).max(0.0);
            for (key, label) in visible_actions {
                let id = record.id;
                let key_c = key.clone();
                let resident = record.resident;
                let act_idle = FrameStyle {
                    background: Some(Background::Color(tokens.fg_alpha(0.08))),
                    borders: PerSideBorders::uniform(1.0, tokens.accent(0.35)),
                    radius: border::Radius::from(act_r),
                    ..Default::default()
                };
                let act_hover = FrameStyle {
                    background: Some(Background::Color(tokens.fg_alpha(0.16))),
                    borders: PerSideBorders::uniform(1.0, tokens.accent2(0.75)),
                    radius: border::Radius::from(act_r),
                    ..Default::default()
                };
                act_row = act_row.push(
                    StyledFrame::new(
                        text(label)
                            .size(tokens.fs(12.0))
                            .color(scale_color_alpha(tokens.fg_main(), op)),
                    )
                    .on_press(NotifMsg::InvokeAction {
                        id,
                        key: key_c,
                        is_toast,
                        resident,
                    })
                    .padding([4, 10])
                    .style(act_idle)
                    .hover_style(act_hover.clone())
                    .pressed_style(act_hover),
                );
            }

            card_col = card_col.push(act_row);
        }

        card_col.into()
    }

    pub fn has_live_toasts(&self) -> bool {
        self.live_toasts.iter().any(|t| !t.exiting)
    }

    pub fn view_toasts<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        shaders_active: bool,
        backdrop: Option<&BackdropShader>,
        overlay: Option<&OverlayShader>,
    ) -> Element<'a, NotifMsg> {
        let entries = self.ordered_toast_layout_entries();
        if entries.is_empty() {
            return Space::new().width(Length::Fill).height(Length::Fill).into();
        }

        let is_bottom = self.corner.trim().to_ascii_lowercase().starts_with("bottom");
        let mut col = column![].spacing(0).width(Length::Fixed(TOAST_WIDTH as f32));

        for (i, (idx, factor, vis_h, gap_after)) in entries.into_iter().enumerate() {
            let toast = &self.live_toasts[idx];
            let rec = &toast.record;
            let card_shaders = shaders_active && !toast.exiting;
            let mut style = tokens.panel_frame_style(
                &["layout-block", "floating-surface", "notif-toast"],
                card_shaders,
            );
            let border_col = rec.urgency.border_color(tokens);
            style.borders = crate::style::frame::PerSideBorders::uniform(2.0, border_col);

            let card = wrap_element_with_style_shaders(
                self.view_card_content(tokens, rec, true, factor),
                style,
                [12, 14],
                false,
                TOAST_WIDTH as f32,
                toast.height as f32,
                20 + (i % 12),
                card_shaders,
                tokens,
                backdrop,
                overlay,
            );

            let id = rec.id;
            let inner: Element<'a, NotifMsg> = if toast.exiting {
                card
            } else {
                mouse_area(card)
                    .on_enter(NotifMsg::ToastHover(id, true))
                    .on_exit(NotifMsg::ToastHover(id, false))
                    .on_press(NotifMsg::ClickToastBody(id))
                    .into()
            };

            let revealer: Element<'a, NotifMsg> = ToastCollapseRevealer {
                content: inner,
                full_height: toast.height as f32,
                visible_height: vis_h as f32,
                opacity: factor,
                interactive: !toast.exiting,
            }
            .into();

            col = col.push(revealer);
            if gap_after > 0 {
                col = col.push(Space::new().height(Length::Fixed(gap_after as f32)));
            }
        }

        container(col)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(if is_bottom {
                Alignment::End
            } else {
                Alignment::Start
            })
            .style(container::transparent)
            .into()
    }

    pub fn view_center<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        cfg: &AppConfig,
    ) -> Element<'a, NotifMsg> {
        let dnd_label = if self.dnd {
            "󰂛 DND: ON"
        } else {
            "󰂚 DND: OFF"
        };

        let hdr = row![
            row![
                icon_text(tokens, "󰂚", 15.0).color(tokens.accent2(1.0)),
                text(format!("Notifications ({})", self.history.len()))
                    .size(tokens.fs(15.0))
                    .font(tokens.ui_font_bold())
                    .color(tokens.accent2(1.0)),
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .width(Length::Fill),
            plan_fmt_btn(tokens, text(dnd_label).size(tokens.fs(11.0)), self.dnd, NotifMsg::ToggleDnd),
            plan_fmt_btn(tokens, text("Clear").size(tokens.fs(11.0)), false, NotifMsg::ClearAll),
            line_del_btn(tokens, "×", NotifMsg::CloseCenter),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let body: Element<'a, NotifMsg> = if self.history.is_empty() {
            let empty_msg = if self.dnd {
                "Do Not Disturb is active — no notifications"
            } else {
                "No notifications yet"
            };
            container(subnote(tokens, empty_msg))
                .width(Length::Fill)
                .padding([28, 12])
                .center_x(Length::Fill)
                .into()
        } else {
            let mut group_order: Vec<String> = Vec::new();
            let mut seen_groups: HashSet<String> = HashSet::new();
            let mut grouped: HashMap<String, Vec<&NotifRecord>> = HashMap::new();
            for rec in &self.history {
                let key = rec.app_name.to_ascii_lowercase();
                if seen_groups.insert(key.clone()) {
                    group_order.push(key.clone());
                }
                grouped.entry(key).or_default().push(rec);
            }

            let mut groups_col = column![].spacing(8).width(Length::Fill);
            for key in group_order {
                let Some(items) = grouped.get(&key) else {
                    continue;
                };
                let display_app = items
                    .first()
                    .map(|r| r.app_name.as_str())
                    .unwrap_or("System");
                let muted = is_app_muted(display_app, &cfg.notifications.muted_apps);

                let group_hdr = row![
                    text(format!("{} ({})", display_app, items.len()))
                        .size(tokens.fs(12.0))
                        .font(tokens.ui_font_bold())
                        .color(tokens.accent2(1.0))
                        .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text(if muted { "󰂛 Muted" } else { "Mute" }).size(tokens.fs(11.0)),
                        muted,
                        NotifMsg::ToggleAppMute(display_app.to_string()),
                    ),
                    line_del_btn(
                        tokens,
                        "×",
                        NotifMsg::ClearAppGroup(display_app.to_string()),
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center);

                let mut items_col = column![group_hdr].spacing(6).width(Length::Fill);
                for item in items {
                    let mut item_style = tokens.card_frame_style();
                    item_style.background = Some(Background::Color(tokens.fg_alpha(0.04)));
                    item_style.borders = crate::style::frame::PerSideBorders::uniform(
                        1.0,
                        item.urgency.history_border_color(tokens),
                    );
                    items_col = items_col.push(
                        StyledFrame::new(self.view_card_content(tokens, item, false, 1.0))
                            .padding([8, 10])
                            .width(Length::Fill)
                            .style(item_style),
                    );
                }

                let group_bg = tokens.bg_recessed(0.86);
                let group_border = tokens.accent(0.35);
                let group_r = tokens.card_radius;
                groups_col = groups_col.push(
                    container(items_col)
                        .padding([8, 10])
                        .width(Length::Fill)
                        .style(move |_| container::Style {
                            background: Some(Background::Color(group_bg)),
                            border: Border {
                                color: group_border,
                                width: 1.0,
                                radius: border::Radius::from(group_r),
                            },
                            ..Default::default()
                        }),
                );
            }

            themed_scrollable(tokens, groups_col)
                .height(Length::Fill)
                .into()
        };

        column![hdr, body]
            .spacing(10)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}

fn collapse_actions(mut actions: Vec<NotifAction>) -> NotifAction {
    actions.retain(|a| *a != NotifAction::None);
    match actions.len() {
        0 => NotifAction::None,
        1 => actions.pop().unwrap_or(NotifAction::None),
        _ => NotifAction::Batch(actions),
    }
}

/// Vertically clips an exiting toast card to `visible_height` without squishing
/// or reflowing its text layout, while scaling its opacity cleanly (`1.0 -> 0.0`).
struct ToastCollapseRevealer<'a, Message> {
    content: Element<'a, Message>,
    full_height: f32,
    visible_height: f32,
    opacity: f32,
    interactive: bool,
}

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer>
    for ToastCollapseRevealer<'a, Message>
{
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
        Size::new(
            Length::Fixed(TOAST_WIDTH as f32),
            Length::Fixed(self.visible_height.max(0.0)),
        )
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        _limits: &layout::Limits,
    ) -> layout::Node {
        let width = TOAST_WIDTH as f32;
        let full_h = self.full_height.max(1.0);
        let child_limits = layout::Limits::new(Size::new(width, full_h), Size::new(width, full_h));
        let child_node =
            self.content
                .as_widget_mut()
                .layout(&mut tree.children[0], renderer, &child_limits);
        layout::Node::with_children(
            Size::new(width, self.visible_height.max(0.0)),
            vec![child_node],
        )
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        if !self.interactive {
            return;
        }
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
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        if !self.interactive {
            return;
        }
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
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if !self.interactive {
            return mouse::Interaction::None;
        }
        if let Some(child_layout) = layout.children().next() {
            self.content.as_widget().mouse_interaction(
                &tree.children[0],
                child_layout,
                cursor,
                viewport,
                renderer,
            )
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
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        let op = clamp_alpha(self.opacity);
        if self.visible_height < 0.5 || op <= 0.001 {
            return;
        }
        let Some(child_layout) = layout.children().next() else {
            return;
        };
        let bounds = layout.bounds();
        let Some(clip_bounds) = bounds.intersection(viewport) else {
            return;
        };

        if op < 0.999 || (self.visible_height - self.full_height).abs() > 0.5 {
            let child_style = renderer::Style {
                text_color: scale_color_alpha(renderer_style.text_color, op),
            };
            renderer.with_layer(clip_bounds, |clipped| {
                with_popup_opacity(op, || {
                    self.content.as_widget().draw(
                        &tree.children[0],
                        clipped,
                        theme,
                        &child_style,
                        child_layout,
                        cursor,
                        &clip_bounds,
                    );
                });
            });
        } else {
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
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        if !self.interactive {
            return None;
        }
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

impl<'a, Message: 'a> From<ToastCollapseRevealer<'a, Message>> for Element<'a, Message> {
    fn from(r: ToastCollapseRevealer<'a, Message>) -> Self {
        Element::new(r)
    }
}

// ==========================================
// 7. UNIT TESTS
// ==========================================

#[cfg(test)]
mod tests {
    use super::*;
    use iced_exwlshell::reexport::BlurOption;

    fn mk_record(id: u32, summary: &str) -> NotifRecord {
        NotifRecord {
            id,
            app_name: "Test".to_string(),
            app_icon: String::new(),
            summary: summary.to_string(),
            body: String::new(),
            actions: Vec::new(),
            urgency: Urgency::Normal,
            resident: false,
            icon_image: None,
            otp_code: None,
            timestamp_label: "12:00".to_string(),
        }
    }

    fn mk_incoming(id: u32, app: &str, summary: &str) -> IncomingNotification {
        IncomingNotification {
            id,
            replaces_id: 0,
            app_name: app.to_string(),
            app_icon: String::new(),
            summary: summary.to_string(),
            body: String::new(),
            actions: Vec::new(),
            urgency: Urgency::Normal,
            resident: false,
            transient: false,
            suppress_sound: true,
            icon_image: None,
            expire_timeout: 5000,
            timestamp_label: "12:00".to_string(),
        }
    }

    #[test]
    fn extracts_otp_codes_with_context() {
        assert_eq!(
            extract_otp_code("GitHub", "Your verification code is 482910."),
            Some("482910".to_string())
        );
        assert_eq!(
            extract_otp_code("Login OTP", "Use 123-456 to finish signing in"),
            Some("123456".to_string())
        );
        assert_eq!(
            extract_otp_code("Security code", "Enter 739 104 now"),
            Some("739104".to_string())
        );
        assert_eq!(
            extract_otp_code("2FA", "PIN: 4291"),
            Some("4291".to_string())
        );
    }

    #[test]
    fn ignores_non_otp_numbers() {
        assert_eq!(
            extract_otp_code("Calendar", "Meeting at 14:30 on 2026-12-02"),
            None
        );
        assert_eq!(extract_otp_code("Receipt", "Total paid: $1299"), None);
        assert_eq!(extract_otp_code("Git", "Commit 1234567 pushed"), None);
        assert_eq!(
            extract_otp_code("Verification status", "Updated on 2026-12-02 at 14:30"),
            None
        );
    }

    #[test]
    fn sanitizes_html_markup_and_entities() {
        let raw =
            "<b>Hello</b> &amp; <i>welcome</i><br><a href=\"https://example.com\">Verify &lt;now&gt;</a>";
        assert_eq!(
            sanitize_notification_body(raw),
            "Hello & welcome\nVerify <now>"
        );
    }

    #[test]
    fn validates_and_converts_image_data() {
        let rgb_padded = [10u8, 20, 30, 40, 50, 60, 0, 0];
        let (w, h, rgba) = image_data_to_rgba(2, 1, 8, false, 8, 3, &rgb_padded).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgba, vec![10, 20, 30, 255, 40, 50, 60, 255]);

        assert!(image_data_to_rgba(0, 10, 40, true, 8, 4, &[]).is_none());
        assert!(image_data_to_rgba(2, 2, 8, true, 8, 4, &[0u8; 4]).is_none());
        assert!(image_data_to_rgba(1024, 1024, 4096, true, 8, 4, &[]).is_none());
    }

    #[test]
    fn ring_buffer_caps_and_replaces_in_place() {
        let mut ring = VecDeque::new();
        push_history_ring(&mut ring, mk_record(1, "one"), 0, 3);
        push_history_ring(&mut ring, mk_record(2, "two"), 0, 3);
        push_history_ring(&mut ring, mk_record(3, "three"), 0, 3);
        push_history_ring(&mut ring, mk_record(4, "four"), 0, 3);
        assert_eq!(ring.len(), 3);
        assert_eq!(ring[0].id, 4);
        assert_eq!(ring[2].id, 2);

        push_history_ring(&mut ring, mk_record(2, "two-updated"), 2, 3);
        assert_eq!(ring.len(), 3);
        assert_eq!(ring[0].id, 2);
        assert_eq!(ring[0].summary, "two-updated");
    }

    #[test]
    fn corner_anchors_and_toast_gap_rects_leave_click_through_gaps() {
        let (anc_tr, m_tr, bot_tr) = corner_anchor_and_margin("top-right");
        assert_eq!(anc_tr, Anchor::Top | Anchor::Right);
        assert_eq!(m_tr.top, 16);
        assert_eq!(m_tr.right, 16);
        assert!(!bot_tr);

        let (anc_bl, m_bl, bot_bl) = corner_anchor_and_margin("bottom-left");
        assert_eq!(anc_bl, Anchor::Bottom | Anchor::Left);
        assert_eq!(m_bl.bottom, 16);
        assert_eq!(m_bl.left, 16);
        assert!(bot_bl);

        let mut st = NotificationsState::new();
        st.dnd = false;
        st.corner = "top-right".to_string();
        let _ = st.update(NotifMsg::BusEvent(NotifBusEvent::Incoming(mk_incoming(
            10,
            "AppA",
            "First",
        ))));
        let _ = st.update(NotifMsg::BusEvent(NotifBusEvent::Incoming(mk_incoming(
            11,
            "AppB",
            "Second",
        ))));

        let (total_h, rects) = st.toast_card_rects();
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[0].y, 0);
        assert_eq!(rects[1].y - (rects[0].y + rects[0].h), TOAST_GAP);
        assert_eq!(total_h as i32, rects[1].y + rects[1].h);

        let settings = toast_layer_settings("top-right", total_h, &rects, 16.0);
        assert_eq!(settings.layer, Layer::Overlay);
        assert_eq!(settings.keyboard_interactivity, KeyboardInteractivity::None);
        assert_eq!(settings.namespace.as_deref(), Some(NOTIF_TOAST_NAMESPACE));
        assert!(matches!(settings.blur_option, BlurOption::Region(ref r) if r.len() >= 2));
    }

    #[test]
    fn dnd_suppresses_toasts_while_keeping_history() {
        let mut st = NotificationsState::new();
        st.dnd = true;
        let (_t, act) = st.update(NotifMsg::BusEvent(NotifBusEvent::Incoming(mk_incoming(
            20,
            "Mail",
            "Verification code 123456",
        ))));
        assert_eq!(st.unread_count(), 1);
        assert!(st.live_toasts.is_empty());
        assert_eq!(
            act,
            NotifAction::BadgeChanged {
                unread: 1,
                dnd: true
            }
        );
    }

    #[test]
    fn hover_pauses_timeout_and_ignores_stale_generation() {
        let mut st = NotificationsState::new();
        st.dnd = false;
        let _ = st.update(NotifMsg::BusEvent(NotifBusEvent::Incoming(mk_incoming(
            30,
            "Chat",
            "Ping",
        ))));
        let win_id = Id::unique();
        st.toast_window_id = Some(win_id);

        // Hover bumps gen from 1 -> 2 and marks hovered=true
        let _ = st.update(NotifMsg::ToastHover(30, true));
        let (_t1, act1) = st.update(NotifMsg::ToastTimeout { id: 30, gen: 1 });
        assert_eq!(act1, NotifAction::None);
        assert_eq!(st.live_toasts.len(), 1);

        // Hover leave bumps gen -> 3
        let _ = st.update(NotifMsg::ToastHover(30, false));
        let (_t2, act2) = st.update(NotifMsg::ToastTimeout { id: 30, gen: 2 });
        assert_eq!(act2, NotifAction::None);
        assert_eq!(st.live_toasts.len(), 1);

        // Current gen=3 starts the exiting collapse and clears input regions immediately
        let (_t3, act3) = st.update(NotifMsg::ToastTimeout { id: 30, gen: 3 });
        assert!(st.is_animating());
        assert!(!st.has_live_toasts());
        assert!(matches!(
            act3,
            NotifAction::UpdateToastRegions {
                id,
                ref input_rects,
                ..
            } if id == win_id && input_rects.is_empty()
        ));

        // Step across 140ms (<= 50ms per frame per MotionValue::advance dt clamp)
        let mut now = Instant::now();
        let mut close_act = NotifAction::None;
        for step in [0u64, 45, 45, 45, 20] {
            now += Duration::from_millis(step);
            let act = st.tick_animations(now);
            if matches!(act, NotifAction::CloseToast(_)) {
                close_act = act;
            }
        }
        assert_eq!(close_act, NotifAction::CloseToast(win_id));
        assert!(st.live_toasts.is_empty());
        assert!(!st.is_animating());
    }

    #[test]
    fn dismiss_exits_smoothly_ignores_repeated_clicks_and_reflows_stack() {
        let mut st = NotificationsState::new();
        st.dnd = false;
        st.corner = "top-right".to_string();

        let _ = st.update(NotifMsg::BusEvent(NotifBusEvent::Incoming(mk_incoming(
            41,
            "AppA",
            "Bottom toast",
        ))));
        let win_id = Id::unique();
        st.toast_window_id = Some(win_id);
        let _ = st.update(NotifMsg::BusEvent(NotifBusEvent::Incoming(mk_incoming(
            42,
            "AppB",
            "Top toast",
        ))));

        let remaining_h = st.live_toasts[0].height;
        let full_top_h = st.live_toasts[1].height;
        let initial_total_h = remaining_h + TOAST_GAP as u32 + full_top_h;
        assert_eq!(st.last_toast_size.1, initial_total_h);

        // Dismiss top toast (id=42): enters exiting state instead of snapping
        let (_t, act) = st.update(NotifMsg::DismissToast(42));
        assert!(st.is_animating());
        assert_eq!(st.live_toasts.len(), 2);
        assert!(st.live_toasts[1].exiting);
        assert!(matches!(
            act,
            NotifAction::UpdateToastRegions {
                id,
                ref input_rects,
                ..
            } if id == win_id && input_rects.len() == 1
        ));

        // Repeated dismiss / body click / hover on already-exiting toast are no-ops
        assert_eq!(st.update(NotifMsg::DismissToast(42)).1, NotifAction::None);
        assert_eq!(st.update(NotifMsg::ClickToastBody(42)).1, NotifAction::None);
        assert_eq!(
            st.update(NotifMsg::ToastHover(42, true)).1,
            NotifAction::None
        );

        // Prime first tick, then advance mid-collapse (~45ms)
        let t0 = Instant::now();
        let _ = st.tick_animations(t0);
        let t1 = t0 + Duration::from_millis(45);
        let mid_act = st.tick_animations(t1);
        assert!(st.is_animating());
        assert_eq!(st.live_toasts.len(), 2);
        let mid_factor = st.live_toasts[1].collapse_factor();
        let mid_vis_h = st.live_toasts[1].visible_height();
        assert!(mid_factor > 0.0 && mid_factor < 1.0);
        assert!(mid_vis_h > 0.0 && mid_vis_h < full_top_h as f32);
        assert!(matches!(
            mid_act,
            NotifAction::UpdateToastRegions {
                id,
                ref input_rects,
                ..
            } if id == win_id && input_rects.len() == 1 && input_rects[0].y < (full_top_h as i32 + TOAST_GAP)
        ));

        // Complete collapse across remaining duration
        let mut final_act = NotifAction::None;
        let mut now = t1;
        for step in [45u64, 45, 20] {
            now += Duration::from_millis(step);
            let act = st.tick_animations(now);
            if act != NotifAction::None {
                final_act = act;
            }
        }
        assert!(!st.is_animating());
        assert_eq!(st.live_toasts.len(), 1);
        assert_eq!(st.live_toasts[0].record.id, 41);
        assert_eq!(
            final_act,
            NotifAction::UpdateToast {
                id: win_id,
                corner: "top-right".to_string(),
                height: remaining_h,
                input_rects: vec![ResolvedRect {
                    x: 0,
                    y: 0,
                    w: TOAST_WIDTH as i32,
                    h: remaining_h as i32,
                }],
                blur_rects: vec![ResolvedRect {
                    x: 0,
                    y: 0,
                    w: TOAST_WIDTH as i32,
                    h: remaining_h as i32,
                }],
            }
        );
    }

    #[test]
    fn multiple_simultaneous_and_staggered_collapsing_toasts() {
        let mut st = NotificationsState::new();
        st.dnd = false;
        st.corner = "top-right".to_string();

        for (id, app) in [(51, "App1"), (52, "App2"), (53, "App3")] {
            let _ = st.update(NotifMsg::BusEvent(NotifBusEvent::Incoming(mk_incoming(
                id, app, "Msg",
            ))));
            if st.toast_window_id.is_none() {
                st.toast_window_id = Some(Id::unique());
            }
        }
        let win_id = st.toast_window_id.unwrap();
        let survivor_h = st.live_toasts[0].height;

        // Dismiss toast 53 at t0
        let _ = st.update(NotifMsg::DismissToast(53));
        let t0 = Instant::now();
        let _ = st.tick_animations(t0);
        let t1 = t0 + Duration::from_millis(40);
        let _ = st.tick_animations(t1);

        // Dismiss toast 52 mid-flight at t1
        let _ = st.update(NotifMsg::DismissToast(52));
        assert!(st.is_animating());
        assert_eq!(st.live_toasts.iter().filter(|t| t.exiting).count(), 2);

        // Advance until toast 53 finishes (~100ms more) while toast 52 is still collapsing
        let t2 = t1 + Duration::from_millis(45);
        let _ = st.tick_animations(t2);
        let t3 = t2 + Duration::from_millis(45);
        let _ = st.tick_animations(t3);
        let t4 = t3 + Duration::from_millis(25);
        let _ = st.tick_animations(t4);

        assert!(st.live_toasts.iter().all(|t| t.record.id != 53));
        assert!(st.live_toasts.iter().any(|t| t.record.id == 52 && t.exiting));
        assert!(st.is_animating());

        // Finish toast 52 collapse
        let t5 = t4 + Duration::from_millis(45);
        let _ = st.tick_animations(t5);
        let t6 = t5 + Duration::from_millis(20);
        let settled_act = st.tick_animations(t6);

        assert!(!st.is_animating());
        assert_eq!(st.live_toasts.len(), 1);
        assert_eq!(st.live_toasts[0].record.id, 51);
        assert!(matches!(
            settled_act,
            NotifAction::UpdateToast { id, height, .. } if id == win_id && height == survivor_h
        ));
    }

    #[test]
    fn empty_stack_cleanup_and_zero_hz_idle_after_collapse() {
        let mut st = NotificationsState::new();
        st.dnd = false;
        st.corner = "top-right".to_string();

        let _ = st.update(NotifMsg::BusEvent(NotifBusEvent::Incoming(mk_incoming(
            61,
            "Mail",
            "Only toast",
        ))));
        let win_id = Id::unique();
        st.toast_window_id = Some(win_id);

        let (_t, dismiss_act) = st.update(NotifMsg::DismissToast(61));
        assert!(st.is_animating());
        assert!(!st.has_live_toasts());
        assert!(matches!(
            dismiss_act,
            NotifAction::UpdateToastRegions {
                id,
                ref input_rects,
                ..
            } if id == win_id && input_rects.is_empty()
        ));

        let mut now = Instant::now();
        let mut closed = false;
        for step in [0u64, 45, 45, 45, 20] {
            now += Duration::from_millis(step);
            if st.tick_animations(now) == NotifAction::CloseToast(win_id) {
                closed = true;
            }
        }
        assert!(closed);
        assert!(st.toast_window_id.is_none());
        assert!(st.live_toasts.is_empty());
        assert!(!st.is_animating());
        assert!(!st.has_live_toasts());
        assert_eq!(st.toast_surface_regions(), (0, Vec::new(), Vec::new()));
        assert_eq!(
            st.tick_animations(now + Duration::from_millis(16)),
            NotifAction::None
        );
    }
}
