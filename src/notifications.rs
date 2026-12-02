//! Built-in Freedesktop Notification Daemon (`org.freedesktop.Notifications`)
//! and Actionable Notification Center (`lily-notifications` & `lily-notification-center`).
//!
//! Design & Performance Guarantees:
//! - Zero disk writes for notification history: kept strictly in a bounded RAM `VecDeque`.
//! - Zero polling: D-Bus worker blocks on an `mpsc::Receiver`, and tray/overview badges
//!   receive push callbacks only when state changes.
//! - `0 Hz` idle GPU overhead: toast overlay and Notification Center windows wrap cards in
//!   `shaders::wrap_floating_surface` and unmap (`set_visible(false)`) whenever idle/empty.
//! - Monochrome Nerd Font glyphs / plain text only (no color emojis).

use crate::config;
use crate::shaders::{wrap_floating_surface, FloatingSurfaceOpts};
use crate::sounds::{self, SoundEvent};
use gtk4::cairo::{RectangleInt, Region};
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, EventControllerKey,
    EventControllerMotion, GestureClick, Image, Label, Orientation, Overflow, Picture,
    PolicyType, ScrolledWindow, Widget,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zbus::dbus_interface;
use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::zvariant::{OwnedValue, Value};

const DBUS_NAME: &str = "org.freedesktop.Notifications";
const DBUS_PATH: &str = "/org/freedesktop/Notifications";
const MAX_IMAGE_DIM: i32 = 512;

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
    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Low,
            2 => Self::Critical,
            _ => Self::Normal,
        }
    }

    fn css_class(self) -> &'static str {
        match self {
            Self::Low => "urgency-low",
            Self::Normal => "urgency-normal",
            Self::Critical => "urgency-critical",
        }
    }
}

static STATUS: OnceLock<Mutex<NotifDaemonStatus>> = OnceLock::new();
static WORKER: OnceLock<Mutex<Option<DaemonWorkerHandle>>> = OnceLock::new();
static NEXT_ID: AtomicU32 = AtomicU32::new(1);
static DND_STATE: AtomicBool = AtomicBool::new(false);
static UNREAD_COUNT: AtomicU32 = AtomicU32::new(0);

struct DaemonWorkerHandle {
    cmd_tx: mpsc::Sender<WorkerCmd>,
    join: Option<std::thread::JoinHandle<()>>,
}

enum WorkerCmd {
    EmitClosed(u32, u32),
    EmitAction(u32, String),
    Stop,
}

fn status_lock() -> &'static Mutex<NotifDaemonStatus> {
    STATUS.get_or_init(|| Mutex::new(NotifDaemonStatus::Disabled))
}

fn worker_lock() -> &'static Mutex<Option<DaemonWorkerHandle>> {
    WORKER.get_or_init(|| Mutex::new(None))
}

fn set_status(next: NotifDaemonStatus) {
    if let Ok(mut g) = status_lock().lock() {
        *g = next;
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

#[allow(dead_code)]
pub fn unread_count() -> u32 {
    UNREAD_COUNT.load(Ordering::Acquire)
}

pub fn init(app: &Application) {
    let cfg = config::get();
    DND_STATE.store(cfg.notifications.dnd, Ordering::Release);
    let app_clone = app.clone();
    UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.app = Some(app_clone);
        st.dnd = cfg.notifications.dnd;
    });
    if cfg.tools.notification_daemon == "native" {
        start_worker();
    } else {
        set_status(NotifDaemonStatus::Disabled);
    }
}

pub fn sync_daemon_from_config() {
    let cfg = config::get();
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

    glib::MainContext::default().invoke(move || {
        UI_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            st.dnd = cfg.notifications.dnd;
            DND_STATE.store(st.dnd, Ordering::Release);
            if !want_native {
                clear_live_toasts_locked(&mut st, false);
                if let Some(ref c) = st.center_win {
                    c.window.set_visible(false);
                }
            } else {
                if let Some(ref tw) = st.toast_win {
                    apply_toast_corner(&tw.window, &cfg.notifications.corner);
                }
                if let Some(ref cw) = st.center_win {
                    apply_center_corner(&cw.window, &cfg.notifications.corner);
                }
            }
            notify_badges_locked(&st);
        });
    });
}

pub fn shutdown() {
    stop_worker(true);
    set_status(NotifDaemonStatus::Disabled);
    glib::MainContext::default().invoke(|| {
        UI_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            clear_live_toasts_locked(&mut st, false);
            if let Some(tw) = st.toast_win.take() {
                tw.window.close();
            }
            if let Some(cw) = st.center_win.take() {
                cw.window.close();
            }
        });
    });
}

pub fn toggle_dnd() -> bool {
    let next = !is_dnd();
    DND_STATE.store(next, Ordering::Release);
    config::update(|c| c.notifications.dnd = next);

    glib::MainContext::default().invoke(move || {
        UI_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            st.dnd = next;
            if next {
                clear_live_toasts_locked(&mut st, true);
            }
            if st.center_open {
                rebuild_center_contents(&mut st);
            }
            notify_badges_locked(&st);
        });
    });
    next
}

pub fn toggle_center() {
    glib::MainContext::default().invoke(|| {
        UI_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            if st.center_open {
                close_center_locked(&mut st);
            } else {
                open_center_locked(&mut st);
            }
        });
    });
}

#[allow(dead_code)]
pub fn open_center() {
    glib::MainContext::default().invoke(|| {
        UI_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            open_center_locked(&mut st);
        });
    });
}

#[allow(dead_code)]
pub fn close_center() {
    glib::MainContext::default().invoke(|| {
        UI_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            close_center_locked(&mut st);
        });
    });
}

#[allow(dead_code)]
pub fn clear_all() {
    glib::MainContext::default().invoke(|| {
        UI_STATE.with(|cell| {
            let mut st = cell.borrow_mut();
            clear_all_locked(&mut st);
        });
    });
}

pub fn register_badge_callback(cb: Rc<dyn Fn(u32, bool)>) {
    UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        cb(st.history.len() as u32, st.dnd);
        st.badge_callbacks.push(cb);
    });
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
        image_rgba: None,
        image_path: None,
        expire_timeout: -1,
    };
    glib::MainContext::default().invoke(move || {
        handle_incoming_notification(incoming);
    });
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

#[derive(Clone, Debug)]
struct IncomingNotification {
    id: u32,
    replaces_id: u32,
    app_name: String,
    app_icon: String,
    summary: String,
    body: String,
    actions: Vec<(String, String)>,
    urgency: Urgency,
    resident: bool,
    transient: bool,
    suppress_sound: bool,
    image_rgba: Option<(i32, i32, Vec<u8>)>,
    image_path: Option<String>,
    expire_timeout: i32,
}

struct NotificationsDbusService;

#[dbus_interface(name = "org.freedesktop.Notifications")]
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
        glib::MainContext::default().invoke(move || {
            handle_incoming_notification(parsed);
        });
        id
    }

    fn close_notification(&self, id: u32) {
        glib::MainContext::default().invoke(move || {
            close_notification_by_id(id, 3);
        });
    }

    #[dbus_interface(signal)]
    async fn notification_closed(
        ctxt: &zbus::SignalContext<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;

    #[dbus_interface(signal)]
    async fn action_invoked(
        ctxt: &zbus::SignalContext<'_>,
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
        .name("lily-notif-dbus".to_string())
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
    for item in arr.get() {
        let Some(b) = value_as_u8(item) else {
            return None;
        };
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
/// into tightly packed RGBA8 bytes for `gdk::MemoryTexture`.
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

    IncomingNotification {
        id,
        replaces_id,
        app_name: clean_app,
        app_icon: app_icon.trim().to_string(),
        summary: sanitize_notification_body(summary.trim()),
        body: sanitize_notification_body(body.trim()),
        actions: paired_actions,
        urgency,
        resident,
        transient,
        suppress_sound,
        image_rgba,
        image_path,
        expire_timeout,
    }
}

/// Converts Freedesktop HTML/markup notification bodies (`<b>`, `<br>`, `<a href=...>`, entities)
/// into clean plain text safe for GTK labels without markup-parser failures.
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

    // Collapse excessive blank lines while keeping meaningful line breaks.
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

/// Detects common 4–8 digit 2FA / OTP verification codes when verification context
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

#[derive(Clone)]
struct NotifRecord {
    id: u32,
    app_name: String,
    app_icon: String,
    summary: String,
    body: String,
    actions: Vec<(String, String)>,
    urgency: Urgency,
    resident: bool,
    image_rgba: Option<(i32, i32, Vec<u8>)>,
    image_path: Option<String>,
    otp_code: Option<String>,
    timestamp_label: String,
}

fn push_history_ring(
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

fn format_local_hhmm() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    if let Ok(dt) = glib::DateTime::from_unix_local(secs) {
        if let Ok(fmt) = dt.format("%H:%M") {
            return fmt.to_string();
        }
    }
    "--:--".to_string()
}

// ==========================================
// 5. GTK4 TOAST OVERLAY & NOTIFICATION CENTER
// ==========================================

struct LiveToast {
    id: u32,
    surface_widget: Widget,
    timeout_gen: Rc<RefCell<u64>>,
}

struct ToastOverlayWindow {
    window: ApplicationWindow,
    stack_box: GtkBox,
}

struct CenterWindow {
    window: ApplicationWindow,
    header_count_lbl: Label,
    dnd_btn: Button,
    body_box: GtkBox,
}

#[derive(Default)]
struct NotifUiState {
    app: Option<Application>,
    dnd: bool,
    history: VecDeque<NotifRecord>,
    live_toasts: Vec<LiveToast>,
    toast_win: Option<ToastOverlayWindow>,
    center_win: Option<CenterWindow>,
    center_open: bool,
    badge_callbacks: Vec<Rc<dyn Fn(u32, bool)>>,
}

thread_local! {
    static UI_STATE: RefCell<NotifUiState> = RefCell::new(NotifUiState::default());
}

fn notify_badges_locked(st: &NotifUiState) {
    let unread = st.history.len() as u32;
    UNREAD_COUNT.store(unread, Ordering::Release);
    DND_STATE.store(st.dnd, Ordering::Release);
    for cb in &st.badge_callbacks {
        cb(unread, st.dnd);
    }
}

fn is_app_muted(app_name: &str, muted_apps: &[String]) -> bool {
    let norm = app_name.trim().to_ascii_lowercase();
    !norm.is_empty()
        && muted_apps
            .iter()
            .any(|m| m.trim().eq_ignore_ascii_case(&norm))
}

fn handle_incoming_notification(incoming: IncomingNotification) {
    let cfg = config::get();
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
        image_rgba: incoming.image_rgba.clone(),
        image_path: incoming.image_path.clone(),
        otp_code: otp_code.clone(),
        timestamp_label: format_local_hhmm(),
    };

    let app_muted = is_app_muted(&record.app_name, &cfg.notifications.muted_apps);

    UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();

        if !incoming.transient {
            push_history_ring(
                &mut st.history,
                record.clone(),
                incoming.replaces_id,
                cfg.notifications.max_history,
            );
        }

        let suppress_popup = st.dnd || app_muted;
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

            show_or_replace_toast_locked(
                &mut st,
                &record,
                timeout_ms,
                &cfg.notifications.corner,
                cfg.notifications.max_visible_toasts,
            );
        }

        if st.center_open {
            rebuild_center_contents(&mut st);
        }
        notify_badges_locked(&st);
    });
}

fn ensure_toast_window_locked<'a>(
    st: &'a mut NotifUiState,
    corner: &str,
) -> Option<&'a ToastOverlayWindow> {
    if st.toast_win.is_none() {
        let app = st.app.as_ref()?.clone();
        let window = ApplicationWindow::builder()
            .application(&app)
            .title("Lily Notifications")
            .decorated(false)
            .resizable(false)
            .default_width(1)
            .default_height(1)
            .css_classes(["lily-notifications-window"])
            .build();
        window.init_layer_shell();
        window.set_namespace("lily-notifications");
        window.set_layer(Layer::Overlay);
        window.set_keyboard_mode(KeyboardMode::None);
        apply_toast_corner(&window, corner);

        let stack_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(10)
            .width_request(360)
            .vexpand(false)
            .build();
        window.set_child(Some(&stack_box));

        window.connect_map(|_| {
            schedule_toast_input_region_update();
        });

        st.toast_win = Some(ToastOverlayWindow { window, stack_box });
    }
    st.toast_win.as_ref()
}

fn apply_toast_corner(window: &ApplicationWindow, corner: &str) {
    let norm = corner.trim().to_ascii_lowercase();
    let is_bottom = norm.starts_with("bottom");
    let is_left = norm.ends_with("left");
    window.set_anchor(Edge::Top, !is_bottom);
    window.set_anchor(Edge::Bottom, is_bottom);
    window.set_anchor(Edge::Left, is_left);
    window.set_anchor(Edge::Right, !is_left);
    window.set_margin(Edge::Top, if is_bottom { 0 } else { 16 });
    window.set_margin(Edge::Bottom, if is_bottom { 16 } else { 0 });
    window.set_margin(Edge::Left, if is_left { 16 } else { 0 });
    window.set_margin(Edge::Right, if is_left { 0 } else { 16 });
}

fn apply_center_corner(window: &ApplicationWindow, corner: &str) {
    let norm = corner.trim().to_ascii_lowercase();
    let is_bottom = norm.starts_with("bottom");
    let is_left = norm.ends_with("left");
    window.set_anchor(Edge::Top, !is_bottom);
    window.set_anchor(Edge::Bottom, is_bottom);
    window.set_anchor(Edge::Left, is_left);
    window.set_anchor(Edge::Right, !is_left);
    window.set_margin(Edge::Top, if is_bottom { 0 } else { 16 });
    window.set_margin(Edge::Bottom, if is_bottom { 16 } else { 0 });
    window.set_margin(Edge::Left, if is_left { 16 } else { 0 });
    window.set_margin(Edge::Right, if is_left { 0 } else { 16 });
}

fn show_or_replace_toast_locked(
    st: &mut NotifUiState,
    record: &NotifRecord,
    timeout_ms: u32,
    corner: &str,
    max_visible: usize,
) {
    if let Some(pos) = st.live_toasts.iter().position(|t| t.id == record.id) {
        let old = st.live_toasts.remove(pos);
        *old.timeout_gen.borrow_mut() += 1;
        if let Some(ref tw) = st.toast_win {
            tw.stack_box.remove(&old.surface_widget);
        }
    }

    while st.live_toasts.len() >= max_visible.max(1) {
        let oldest = st.live_toasts.remove(0);
        *oldest.timeout_gen.borrow_mut() += 1;
        if let Some(ref tw) = st.toast_win {
            tw.stack_box.remove(&oldest.surface_widget);
        }
        send_worker_cmd(WorkerCmd::EmitClosed(oldest.id, 1));
    }

    let Some(win) = ensure_toast_window_locked(st, corner).map(|tw| tw.window.clone()) else {
        return;
    };

    let timeout_gen = Rc::new(RefCell::new(0u64));
    let hovered = Rc::new(RefCell::new(false));
    let card = build_notification_card(record, true);
    let surface = wrap_floating_surface(
        &win,
        &card,
        FloatingSurfaceOpts {
            clip_rounded: true,
            ..Default::default()
        },
    );

    // Hover-to-pause timeout
    let motion = EventControllerMotion::new();
    {
        let hov_e = hovered.clone();
        let gen_e = timeout_gen.clone();
        motion.connect_enter(move |_, _, _| {
            *hov_e.borrow_mut() = true;
            *gen_e.borrow_mut() += 1;
        });
    }
    {
        let hov_l = hovered.clone();
        let gen_l = timeout_gen.clone();
        let id = record.id;
        motion.connect_leave(move |_| {
            *hov_l.borrow_mut() = false;
            if timeout_ms > 0 {
                schedule_toast_timeout(id, timeout_ms, &gen_l, &hov_l);
            }
        });
    }
    surface.widget.add_controller(motion);

    // Click card body to invoke default action (if any) or dismiss
    let default_action = record
        .actions
        .iter()
        .find(|(k, _)| k == "default")
        .map(|(k, _)| k.clone());
    let click = GestureClick::builder().button(1).build();
    let click_id = record.id;
    let click_resident = record.resident;
    let click_default = default_action.clone();
    click.connect_pressed(move |_, _, _, _| {
        if let Some(ref key) = click_default {
            send_worker_cmd(WorkerCmd::EmitAction(click_id, key.clone()));
            if !click_resident {
                close_notification_by_id(click_id, 2);
            }
        } else {
            close_notification_by_id(click_id, 2);
        }
    });
    card.add_controller(click);

    if let Some(ref tw) = st.toast_win {
        if corner.trim().to_ascii_lowercase().starts_with("bottom") {
            tw.stack_box.append(&surface.widget);
        } else {
            tw.stack_box.prepend(&surface.widget);
        }
        tw.window.set_visible(true);
    }

    if timeout_ms > 0 {
        schedule_toast_timeout(record.id, timeout_ms, &timeout_gen, &hovered);
    }

    st.live_toasts.push(LiveToast {
        id: record.id,
        surface_widget: surface.widget,
        timeout_gen,
    });

    schedule_toast_input_region_update();
}

fn schedule_toast_timeout(
    id: u32,
    timeout_ms: u32,
    gen_rc: &Rc<RefCell<u64>>,
    hovered_rc: &Rc<RefCell<bool>>,
) {
    let my_gen = {
        let mut g = gen_rc.borrow_mut();
        *g += 1;
        *g
    };
    let gen_chk = gen_rc.clone();
    let hov_chk = hovered_rc.clone();
    glib::timeout_add_local_once(Duration::from_millis(timeout_ms as u64), move || {
        if *gen_chk.borrow() == my_gen && !*hov_chk.borrow() {
            close_notification_by_id(id, 1);
        }
    });
}

fn close_notification_by_id(id: u32, reason: u32) {
    let mut closed_toast = false;
    UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        if let Some(pos) = st.live_toasts.iter().position(|t| t.id == id) {
            let toast = st.live_toasts.remove(pos);
            *toast.timeout_gen.borrow_mut() += 1;
            if let Some(ref tw) = st.toast_win {
                tw.stack_box.remove(&toast.surface_widget);
                if st.live_toasts.is_empty() {
                    tw.window.set_visible(false);
                }
            }
            closed_toast = true;
        }
    });

    if closed_toast {
        send_worker_cmd(WorkerCmd::EmitClosed(id, reason));
        schedule_toast_input_region_update();
    }
}

fn clear_live_toasts_locked(st: &mut NotifUiState, emit_closed: bool) {
    let removed: Vec<LiveToast> = st.live_toasts.drain(..).collect();
    for t in removed {
        *t.timeout_gen.borrow_mut() += 1;
        if let Some(ref tw) = st.toast_win {
            tw.stack_box.remove(&t.surface_widget);
        }
        if emit_closed {
            send_worker_cmd(WorkerCmd::EmitClosed(t.id, 2));
        }
    }
    if let Some(ref tw) = st.toast_win {
        tw.window.set_visible(false);
    }
}

fn schedule_toast_input_region_update() {
    glib::idle_add_local_once(|| {
        UI_STATE.with(|cell| {
            let st = cell.borrow();
            let Some(ref tw) = st.toast_win else {
                return;
            };
            let Some(surface) = tw.window.surface() else {
                return;
            };
            let region = Region::create();
            for toast in &st.live_toasts {
                if let Some(bounds) = toast.surface_widget.compute_bounds(&tw.window) {
                    let x = bounds.x().floor() as i32;
                    let y = bounds.y().floor() as i32;
                    let w = bounds.width().ceil().max(1.0) as i32;
                    let h = bounds.height().ceil().max(1.0) as i32;
                    let _ = region.union_rectangle(&RectangleInt::new(x, y, w, h));
                }
            }
            surface.set_input_region(&region);
        });
    });
}

fn build_notification_card(record: &NotifRecord, is_toast: bool) -> GtkBox {
    let mut classes = if is_toast {
        vec![
            "layout-block".to_string(),
            "floating-surface".to_string(),
            "notif-toast".to_string(),
            record.urgency.css_class().to_string(),
        ]
    } else {
        vec![
            "notif-history-item".to_string(),
            record.urgency.css_class().to_string(),
        ]
    };
    if is_toast && record.default_action_present() {
        classes.push("clickable".to_string());
    }

    let card = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .css_classes(classes)
        .build();

    // Header row: App name + time + close button
    let hdr = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .build();
    let app_lbl = Label::builder()
        .label(&record.app_name)
        .halign(Align::Start)
        .hexpand(true)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes(["notif-app-lbl"])
        .build();
    let time_lbl = Label::builder()
        .label(&record.timestamp_label)
        .halign(Align::End)
        .css_classes(["notif-time-lbl"])
        .build();
    let close_btn = Button::builder()
        .label("×")
        .css_classes(["plan-line-del-btn"])
        .tooltip_text("Dismiss")
        .build();
    let close_id = record.id;
    close_btn.connect_clicked(move |_| {
        if is_toast {
            close_notification_by_id(close_id, 2);
        } else {
            dismiss_history_item(close_id);
        }
    });
    hdr.append(&app_lbl);
    hdr.append(&time_lbl);
    hdr.append(&close_btn);
    card.append(&hdr);

    // Content row: Optional icon/image + summary/body
    let content_row = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(10)
        .build();

    if let Some(icon_widget) = build_notif_icon_widget(record) {
        content_row.append(&icon_widget);
    }

    let text_col = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(3)
        .hexpand(true)
        .build();
    if !record.summary.is_empty() {
        let sum_lbl = Label::builder()
            .label(&record.summary)
            .halign(Align::Start)
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .css_classes(["notif-summary"])
            .build();
        text_col.append(&sum_lbl);
    }
    if !record.body.is_empty() {
        let body_lbl = Label::builder()
            .label(&record.body)
            .halign(Align::Start)
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .max_width_chars(44)
            .css_classes(["notif-body"])
            .build();
        text_col.append(&body_lbl);
    }
    content_row.append(&text_col);
    card.append(&content_row);

    // Actions & OTP row
    let visible_actions: Vec<&(String, String)> = record
        .actions
        .iter()
        .filter(|(k, _)| k != "default")
        .collect();
    if record.otp_code.is_some() || !visible_actions.is_empty() {
        let actions_row = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .margin_top(2)
            .build();

        if let Some(ref code) = record.otp_code {
            let otp_btn = Button::builder()
                .label(&format!("󰆏 Copy {}", code))
                .css_classes(["notif-otp-btn"])
                .tooltip_text("Copy verification code to clipboard")
                .build();
            let code_copy = code.clone();
            let btn_weak = otp_btn.downgrade();
            otp_btn.connect_clicked(move |btn| {
                let c = code_copy.clone();
                std::thread::spawn(move || {
                    let _ = Command::new("wl-copy").args(["--", &c]).spawn();
                });
                btn.set_label("󰄬 Copied");
                let bw = btn_weak.clone();
                let orig = format!("󰆏 Copy {}", code_copy);
                glib::timeout_add_local_once(Duration::from_millis(1400), move || {
                    if let Some(b) = bw.upgrade() {
                        b.set_label(&orig);
                    }
                });
            });
            actions_row.append(&otp_btn);
        }

        for (key, label) in visible_actions {
            let act_btn = Button::builder()
                .label(label)
                .css_classes(["notif-action-btn"])
                .build();
            let act_id = record.id;
            let act_key = key.clone();
            let act_resident = record.resident;
            act_btn.connect_clicked(move |_| {
                send_worker_cmd(WorkerCmd::EmitAction(act_id, act_key.clone()));
                if !act_resident {
                    if is_toast {
                        close_notification_by_id(act_id, 2);
                    } else {
                        dismiss_history_item(act_id);
                    }
                }
            });
            actions_row.append(&act_btn);
        }

        card.append(&actions_row);
    }

    card
}

impl NotifRecord {
    fn default_action_present(&self) -> bool {
        self.actions.iter().any(|(k, _)| k == "default")
    }
}

fn build_notif_icon_widget(record: &NotifRecord) -> Option<Widget> {
    if let Some((w, h, ref rgba)) = record.image_rgba {
        let stride = w * 4;
        let bytes = glib::Bytes::from(rgba);
        let tex = gdk::MemoryTexture::new(w, h, gdk::MemoryFormat::R8g8b8a8, &bytes, stride as usize);
        let pic = Picture::for_paintable(&tex);
        pic.set_can_shrink(true);
        pic.set_size_request(40, 40);
        let frame = GtkBox::builder()
            .width_request(40)
            .height_request(40)
            .valign(Align::Start)
            .overflow(Overflow::Hidden)
            .css_classes(["notif-icon-frame"])
            .build();
        frame.append(&pic);
        return Some(frame.upcast());
    }

    if let Some(ref path) = record.image_path {
        let p = std::path::Path::new(path);
        if p.is_file() {
            let pic = Picture::for_file(&gtk4::gio::File::for_path(p));
            pic.set_can_shrink(true);
            pic.set_size_request(40, 40);
            let frame = GtkBox::builder()
                .width_request(40)
                .height_request(40)
                .valign(Align::Start)
                .overflow(Overflow::Hidden)
                .css_classes(["notif-icon-frame"])
                .build();
            frame.append(&pic);
            return Some(frame.upcast());
        }
    }

    if !record.app_icon.is_empty() {
        let icon_p = std::path::Path::new(record.app_icon.strip_prefix("file://").unwrap_or(&record.app_icon));
        if icon_p.is_absolute() && icon_p.is_file() {
            let pic = Picture::for_file(&gtk4::gio::File::for_path(icon_p));
            pic.set_can_shrink(true);
            pic.set_size_request(36, 36);
            return Some(pic.upcast());
        }
        let img = Image::builder()
            .icon_name(&record.app_icon)
            .pixel_size(32)
            .valign(Align::Start)
            .build();
        return Some(img.upcast());
    }

    None
}

// ==========================================
// 6. ACTIONABLE NOTIFICATION CENTER OVERLAY
// ==========================================

fn ensure_center_window_locked(st: &mut NotifUiState) -> bool {
    if st.center_win.is_some() {
        return true;
    }
    let Some(app) = st.app.as_ref().cloned() else {
        return false;
    };
    let corner = config::get().notifications.corner;

    let window = ApplicationWindow::builder()
        .application(&app)
        .title("Lily Notification Center")
        .decorated(false)
        .resizable(false)
        .css_classes(["lily-notif-center-window"])
        .build();
    window.init_layer_shell();
    window.set_namespace("lily-notification-center");
    window.set_layer(Layer::Overlay);
    window.set_keyboard_mode(KeyboardMode::OnDemand);
    apply_center_corner(&window, &corner);

    let panel = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(10)
        .width_request(380)
        .css_classes(["layout-block", "floating-surface", "notif-center-card"])
        .build();

    let hdr = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let title_lbl = Label::builder()
        .label("󰂚 Notifications (0)")
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(["plan-h2"])
        .build();
    let dnd_btn = Button::builder()
        .label("󰂛 DND")
        .css_classes(["plan-fmt-btn"])
        .tooltip_text("Toggle Do Not Disturb")
        .build();
    dnd_btn.connect_clicked(|_| {
        toggle_dnd();
    });
    let clear_btn = Button::builder()
        .label("Clear")
        .css_classes(["plan-fmt-btn"])
        .tooltip_text("Clear all notification history")
        .build();
    clear_btn.connect_clicked(|_| {
        clear_all();
    });
    let close_btn = Button::builder()
        .label("×")
        .css_classes(["plan-line-del-btn"])
        .tooltip_text("Close Notification Center")
        .build();
    close_btn.connect_clicked(|_| {
        close_center();
    });
    hdr.append(&title_lbl);
    hdr.append(&dnd_btn);
    hdr.append(&clear_btn);
    hdr.append(&close_btn);
    panel.append(&hdr);

    let scroll = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .max_content_height(560)
        .propagate_natural_height(true)
        .build();
    let body_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .build();
    scroll.set_child(Some(&body_box));
    panel.append(&scroll);

    let key_ctrl = EventControllerKey::new();
    key_ctrl.connect_key_pressed(|_, key, _, _| {
        if key == gdk::Key::Escape {
            close_center();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    window.add_controller(key_ctrl);

    window.connect_close_request(|_| {
        close_center();
        glib::Propagation::Stop
    });

    let surface = wrap_floating_surface(
        &window,
        &panel,
        FloatingSurfaceOpts {
            clip_rounded: true,
            ..Default::default()
        },
    );
    window.set_child(Some(&surface.widget));

    st.center_win = Some(CenterWindow {
        window,
        header_count_lbl: title_lbl,
        dnd_btn,
        body_box,
    });
    true
}

fn open_center_locked(st: &mut NotifUiState) {
    if !ensure_center_window_locked(st) {
        return;
    }
    st.center_open = true;
    // Clear live popups when opening the center so they don't overlap it
    clear_live_toasts_locked(st, false);
    rebuild_center_contents(st);
    if let Some(ref cw) = st.center_win {
        crate::bind_window_to_active_monitor(&cw.window);
        cw.window.set_visible(true);
        cw.window.present();
    }
}

fn close_center_locked(st: &mut NotifUiState) {
    st.center_open = false;
    if let Some(ref cw) = st.center_win {
        cw.window.set_visible(false);
    }
}

fn clear_all_locked(st: &mut NotifUiState) {
    st.history.clear();
    clear_live_toasts_locked(st, true);
    if st.center_open {
        rebuild_center_contents(st);
    }
    notify_badges_locked(st);
}

fn dismiss_history_item(id: u32) {
    UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        if let Some(pos) = st.history.iter().position(|r| r.id == id) {
            st.history.remove(pos);
        }
        if st.center_open {
            rebuild_center_contents(&mut st);
        }
        notify_badges_locked(&st);
    });
    close_notification_by_id(id, 2);
}

fn clear_app_group(app_name: String) {
    let mut removed_ids = Vec::new();
    UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.history.retain(|r| {
            if r.app_name.eq_ignore_ascii_case(&app_name) {
                removed_ids.push(r.id);
                false
            } else {
                true
            }
        });
        if st.center_open {
            rebuild_center_contents(&mut st);
        }
        notify_badges_locked(&st);
    });
    for id in removed_ids {
        close_notification_by_id(id, 2);
    }
}

fn toggle_app_mute(app_name: String) {
    config::update(|c| {
        if let Some(pos) = c
            .notifications
            .muted_apps
            .iter()
            .position(|a| a.eq_ignore_ascii_case(&app_name))
        {
            c.notifications.muted_apps.remove(pos);
        } else {
            c.notifications.muted_apps.push(app_name.clone());
        }
    });
    UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.center_open {
            rebuild_center_contents(&mut st);
        }
    });
}

fn rebuild_center_contents(st: &mut NotifUiState) {
    let Some(ref cw) = st.center_win else {
        return;
    };
    let cfg = config::get();

    cw.header_count_lbl
        .set_label(&format!("󰂚 Notifications ({})", st.history.len()));
    if st.dnd {
        cw.dnd_btn.set_label("󰂛 DND: ON");
        cw.dnd_btn.add_css_class("active");
    } else {
        cw.dnd_btn.set_label("󰂚 DND: OFF");
        cw.dnd_btn.remove_css_class("active");
    }

    while let Some(child) = cw.body_box.first_child() {
        cw.body_box.remove(&child);
    }

    if st.history.is_empty() {
        let empty = Label::builder()
            .label(if st.dnd {
                "Do Not Disturb is active — no notifications"
            } else {
                "No notifications yet"
            })
            .halign(Align::Center)
            .css_classes(["notif-empty-lbl"])
            .build();
        cw.body_box.append(&empty);
        return;
    }

    // Group notifications by app_name in order of most recent notification
    let mut group_order: Vec<String> = Vec::new();
    let mut seen_groups: HashSet<String> = HashSet::new();
    let mut grouped: HashMap<String, Vec<NotifRecord>> = HashMap::new();
    for rec in &st.history {
        let key = rec.app_name.to_ascii_lowercase();
        if seen_groups.insert(key.clone()) {
            group_order.push(key.clone());
        }
        grouped.entry(key).or_default().push(rec.clone());
    }

    for key in group_order {
        let Some(items) = grouped.get(&key) else {
            continue;
        };
        let display_app = items
            .first()
            .map(|r| r.app_name.clone())
            .unwrap_or_else(|| "System".to_string());
        let muted = is_app_muted(&display_app, &cfg.notifications.muted_apps);

        let group_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(6)
            .css_classes(["notif-group-box"])
            .build();

        let ghdr = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .build();
        let gtitle = Label::builder()
            .label(&format!("{} ({})", display_app, items.len()))
            .halign(Align::Start)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(["notif-group-hdr"])
            .build();
        let mute_btn = Button::builder()
            .label(if muted { "󰂛 Muted" } else { "Mute" })
            .css_classes(if muted {
                vec!["plan-fmt-btn".to_string(), "active".to_string()]
            } else {
                vec!["plan-fmt-btn".to_string()]
            })
            .tooltip_text("Mute or unmute toast popups and sounds for this app")
            .build();
        let app_for_mute = display_app.clone();
        mute_btn.connect_clicked(move |_| {
            toggle_app_mute(app_for_mute.clone());
        });

        let clear_grp_btn = Button::builder()
            .label("×")
            .css_classes(["plan-line-del-btn"])
            .tooltip_text("Clear notifications from this app")
            .build();
        let app_for_clear = display_app.clone();
        clear_grp_btn.connect_clicked(move |_| {
            clear_app_group(app_for_clear.clone());
        });

        ghdr.append(&gtitle);
        ghdr.append(&mute_btn);
        ghdr.append(&clear_grp_btn);
        group_box.append(&ghdr);

        for item in items {
            let card = build_notification_card(item, false);
            group_box.append(&card);
        }

        cw.body_box.append(&group_box);
    }
}

// ==========================================
// 7. UNIT TESTS
// ==========================================

#[cfg(test)]
mod tests {
    use super::*;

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
            image_rgba: None,
            image_path: None,
            otp_code: None,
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
        let raw = "<b>Hello</b> &amp; <i>welcome</i><br><a href=\"https://example.com\">Verify &lt;now&gt;</a>";
        assert_eq!(sanitize_notification_body(raw), "Hello & welcome\nVerify <now>");
    }

    #[test]
    fn validates_and_converts_image_data() {
        // 2x1 RGB with rowstride 8 (padding bytes at end of row)
        let rgb_padded = [10u8, 20, 30, 40, 50, 60, 0, 0];
        let (w, h, rgba) = image_data_to_rgba(2, 1, 8, false, 8, 3, &rgb_padded).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgba, vec![10, 20, 30, 255, 40, 50, 60, 255]);

        // Reject invalid dimensions or truncated buffers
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
}
