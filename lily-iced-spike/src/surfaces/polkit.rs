#![allow(dead_code)]

//! Built-in Freedesktop Polkit Authentication Agent (`lily-iced-polkit`).
//!
//! Registers `org.freedesktop.PolicyKit1.AuthenticationAgent` on the system bus
//! via `zbus 5`, verifies credentials via systemd socket-activated
//! `/run/polkit/agent-helper.socket` (with classic setuid `polkit-agent-helper-1`
//! fallback), strictly zeroizes password buffers on every edit, submit, cancel,
//! failure, and drop, and renders a centered `Layer::Overlay` modal with
//! `KeyboardInteractivity::Exclusive` and an inline `stack!` identity selector.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::future::Future;
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::pin::Pin;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{compiler_fence, AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};

use iced::futures::channel::mpsc as futures_mpsc;
use iced::widget::{
    column, container, mouse_area, row, stack, text, text_input, Id as WidgetId, Space,
};
use iced::window::Id;
use iced::{
    border, stream, Alignment, Background, Border, Color, Element, Length, Subscription, Task,
};
use iced_exwlshell::reexport::{
    Anchor, KeyboardInteractivity, Layer, LayerSize, NewLayerShellSettings, OutputOption,
};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::core::blur;
use crate::core::config;
use crate::core::layout::ResolvedRect;
use crate::core::module::wrap_popover_with_style_shaders;
use crate::core::sounds::{self, SoundEvent};
use crate::shader::{BackdropShader, OverlayShader};
use crate::style::frame::StyledFrame;
use crate::style::widgets::{icon_text, line_del_btn, plan_fmt_btn, primary_btn, themed_scrollable};
use crate::style::PopupEntrance;
use crate::style::StyleTokens;

pub const POLKIT_NAMESPACE: &str = "lily-iced-polkit";
pub const POLKIT_WIDTH: u32 = 420;
pub const POLKIT_INPUT_ID: &str = "lily-polkit-input";

const AGENT_OBJECT_PATH: &str = "/com/lily/dashboard/PolkitAgent";
const HELPER_SOCKET_PATH: &str = "/run/polkit/agent-helper.socket";
const HELPER_BIN_CANDIDATES: &[&str] = &[
    "/usr/lib/polkit-1/polkit-agent-helper-1",
    "/usr/libexec/polkit-agent-helper-1",
    "/usr/lib/policykit-1/polkit-agent-helper-1",
];

// ==========================================
// 1. STRICT MEMORY ZEROIZATION HELPERS
// ==========================================

/// Volatile-zeroizes a byte slice so the compiler cannot elide clearing secrets.
pub fn zeroize_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: `b` is a valid mutable reference to an element inside `buf`.
        unsafe {
            std::ptr::write_volatile(b as *mut u8, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
    std::hint::black_box(buf);
}

#[derive(Default)]
struct SecretString(String);

impl SecretString {
    fn as_str(&self) -> &str {
        self.0.as_str()
    }

    fn replace(&mut self, next: String) {
        self.clear();
        self.0 = next;
    }

    fn take_bytes(&mut self) -> Vec<u8> {
        let bytes = self.0.as_bytes().to_vec();
        self.clear();
        bytes
    }

    fn clear(&mut self) {
        // SAFETY: overwriting UTF-8 bytes with 0x00 keeps valid ASCII NUL bytes
        // before immediately truncating length to 0.
        unsafe {
            zeroize_bytes(self.0.as_bytes_mut());
        }
        self.0.clear();
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        self.clear();
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretString([REDACTED])")
    }
}

// ==========================================
// 2. PUBLIC API & GLOBAL CONTROLLER STATE
// ==========================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolkitStatus {
    Disabled,
    Starting,
    Active { session_id: String },
    Conflict(String),
    Error(String),
}

struct AgentWorkerHandle {
    stop_tx: mpsc::Sender<()>,
    join: Option<std::thread::JoinHandle<()>>,
}

#[derive(Clone)]
pub enum PolkitBusEvent {
    Enqueue(AuthRequest),
    CancelCookie(String),
    CancelAll,
    Helper { gen: u64, event: HelperEvent },
}

impl std::fmt::Debug for PolkitBusEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Enqueue(r) => f
                .debug_struct("Enqueue")
                .field("action_id", &r.action_id)
                .field("cookie", &r.cookie)
                .finish(),
            Self::CancelCookie(c) => f.debug_tuple("CancelCookie").field(c).finish(),
            Self::CancelAll => f.write_str("CancelAll"),
            Self::Helper { gen, event } => f
                .debug_struct("Helper")
                .field("gen", gen)
                .field("event", event)
                .finish(),
        }
    }
}

#[derive(Default)]
struct BusDispatch {
    tx: Option<futures_mpsc::UnboundedSender<PolkitBusEvent>>,
    backlog: VecDeque<PolkitBusEvent>,
}

static STATUS: OnceLock<Mutex<PolkitStatus>> = OnceLock::new();
static AGENT_CONTROLLER: OnceLock<Mutex<Option<AgentWorkerHandle>>> = OnceLock::new();
static BUS_DISPATCH: OnceLock<Mutex<BusDispatch>> = OnceLock::new();
static SESSION_GEN_COUNTER: AtomicU64 = AtomicU64::new(1);

fn status_lock() -> &'static Mutex<PolkitStatus> {
    STATUS.get_or_init(|| Mutex::new(PolkitStatus::Disabled))
}

fn controller_lock() -> &'static Mutex<Option<AgentWorkerHandle>> {
    AGENT_CONTROLLER.get_or_init(|| Mutex::new(None))
}

fn bus_dispatch_lock() -> &'static Mutex<BusDispatch> {
    BUS_DISPATCH.get_or_init(|| Mutex::new(BusDispatch::default()))
}

fn emit_bus_event(ev: PolkitBusEvent) {
    if let Ok(mut guard) = bus_dispatch_lock().lock() {
        if let Some(ref tx) = guard.tx {
            if tx.unbounded_send(ev.clone()).is_ok() {
                return;
            }
        }
        if guard.backlog.len() >= 64 {
            guard.backlog.pop_front();
        }
        guard.backlog.push_back(ev);
    }
}

fn set_status(next: PolkitStatus) {
    if let Ok(mut guard) = status_lock().lock() {
        *guard = next;
    }
}

pub fn status() -> PolkitStatus {
    status_lock()
        .lock()
        .map(|g| g.clone())
        .unwrap_or(PolkitStatus::Disabled)
}

pub fn status_summary() -> String {
    match status() {
        PolkitStatus::Disabled => "Disabled".to_string(),
        PolkitStatus::Starting => "Registering with PolicyKit...".to_string(),
        PolkitStatus::Active { session_id } => {
            if session_id.is_empty() {
                "Active (process subject)".to_string()
            } else {
                format!("Active (session {})", session_id)
            }
        }
        PolkitStatus::Conflict(msg) => format!("Conflict: {}", msg),
        PolkitStatus::Error(msg) => format!("Error: {}", msg),
    }
}

pub fn init(enabled: bool) {
    if enabled {
        start_worker();
    } else {
        set_status(PolkitStatus::Disabled);
    }
}

pub fn set_enabled(enabled: bool) {
    if enabled {
        start_worker();
    } else {
        stop_worker(true);
        set_status(PolkitStatus::Disabled);
        emit_bus_event(PolkitBusEvent::CancelAll);
    }
}

pub fn retry_registration() {
    if !config::get().tools.polkit_agent {
        return;
    }
    stop_worker(true);
    start_worker();
}

pub fn shutdown() {
    stop_worker(true);
    set_status(PolkitStatus::Disabled);
    emit_bus_event(PolkitBusEvent::CancelAll);
}

fn start_worker() {
    stop_worker(true);
    set_status(PolkitStatus::Starting);
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let join = std::thread::Builder::new()
        .name("lily-iced-polkit-agent".to_string())
        .spawn(move || run_agent_worker(stop_rx))
        .ok();
    if let Ok(mut guard) = controller_lock().lock() {
        *guard = Some(AgentWorkerHandle { stop_tx, join });
    }
}

fn stop_worker(wait_briefly: bool) {
    let handle = controller_lock().lock().ok().and_then(|mut g| g.take());
    if let Some(mut h) = handle {
        let _ = h.stop_tx.send(());
        if wait_briefly {
            if let Some(j) = h.join.take() {
                let _ = j.join();
            }
        }
    }
}

/// Event-driven subscription delivering Polkit D-Bus & PAM helper events at `0 Hz` idle.
pub fn subscription() -> Subscription<PolkitMsg> {
    Subscription::run(polkit_event_stream).map(PolkitMsg::BusEvent)
}

fn polkit_event_stream() -> impl iced::futures::Stream<Item = PolkitBusEvent> {
    stream::channel(
        32,
        |mut output: iced::futures::channel::mpsc::Sender<PolkitBusEvent>| async move {
            use iced::futures::{SinkExt, StreamExt};
            let (tx, mut rx) = futures_mpsc::unbounded::<PolkitBusEvent>();
            let backlog: Vec<PolkitBusEvent> = {
                let mut guard = bus_dispatch_lock()
                    .lock()
                    .expect("polkit bus dispatch mutex poisoned");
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

// ==========================================
// 3. ONESHOT & D-BUS AUTHENTICATION AGENT
// ==========================================

#[derive(Clone, Debug)]
enum AuthOutcome {
    Success,
    Cancelled,
    Failed(String),
}

struct OneshotState<T> {
    value: Option<T>,
    waker: Option<Waker>,
}

#[derive(Clone)]
struct OneshotHandle<T> {
    state: Arc<Mutex<OneshotState<T>>>,
}

impl<T> OneshotHandle<T> {
    fn new() -> (Self, OneshotReceiver<T>) {
        let state = Arc::new(Mutex::new(OneshotState {
            value: None,
            waker: None,
        }));
        (
            Self {
                state: Arc::clone(&state),
            },
            OneshotReceiver { state },
        )
    }

    fn resolve(&self, val: T) {
        if let Ok(mut guard) = self.state.lock() {
            if guard.value.is_none() {
                guard.value = Some(val);
                if let Some(w) = guard.waker.take() {
                    w.wake();
                }
            }
        }
    }
}

struct OneshotReceiver<T> {
    state: Arc<Mutex<OneshotState<T>>>,
}

impl<T> Future for OneshotReceiver<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut guard = self.state.lock().expect("oneshot mutex poisoned");
        if let Some(val) = guard.value.take() {
            Poll::Ready(val)
        } else {
            guard.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

#[derive(zbus::DBusError, Debug)]
#[zbus(prefix = "org.freedesktop.PolicyKit1.Error", impl_display = true)]
enum PolkitDbusError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Cancelled(String),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityOption {
    pub uid: u32,
    pub username: String,
    pub display_name: String,
}

#[derive(Clone)]
pub struct AuthRequest {
    pub action_id: String,
    pub message: String,
    pub details: Vec<(String, String)>,
    pub cookie: String,
    pub identities: Vec<IdentityOption>,
    responder: OneshotHandle<AuthOutcome>,
}

struct PolkitAgentService {
    pending: Arc<Mutex<HashMap<String, OneshotHandle<AuthOutcome>>>>,
}

#[zbus::interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl PolkitAgentService {
    async fn begin_authentication(
        &self,
        action_id: String,
        message: String,
        _icon_name: String,
        details: HashMap<String, String>,
        cookie: String,
        identities: Vec<(String, HashMap<String, OwnedValue>)>,
    ) -> Result<(), PolkitDbusError> {
        let resolved_identities = resolve_identities(&identities);
        if resolved_identities.is_empty() {
            return Err(PolkitDbusError::Failed(
                "No valid UNIX user identity provided for authentication".to_string(),
            ));
        }

        let mut sorted_details: Vec<(String, String)> = details.into_iter().collect();
        sorted_details.sort_by(|a, b| a.0.cmp(&b.0));

        let (tx, rx) = OneshotHandle::new();
        if let Ok(mut map) = self.pending.lock() {
            if let Some(prev) = map.insert(cookie.clone(), tx.clone()) {
                prev.resolve(AuthOutcome::Cancelled);
            }
        }

        let req = AuthRequest {
            action_id,
            message,
            details: sorted_details,
            cookie: cookie.clone(),
            identities: resolved_identities,
            responder: tx,
        };

        emit_bus_event(PolkitBusEvent::Enqueue(req));

        let outcome = rx.await;
        if let Ok(mut map) = self.pending.lock() {
            map.remove(&cookie);
        }

        match outcome {
            AuthOutcome::Success => Ok(()),
            AuthOutcome::Cancelled => Err(PolkitDbusError::Cancelled(
                "Authentication dialog was dismissed by the user".to_string(),
            )),
            AuthOutcome::Failed(msg) => Err(PolkitDbusError::Failed(msg)),
        }
    }

    async fn cancel_authentication(&self, cookie: String) -> Result<(), PolkitDbusError> {
        if let Ok(mut map) = self.pending.lock() {
            if let Some(tx) = map.remove(&cookie) {
                tx.resolve(AuthOutcome::Cancelled);
            }
        }
        emit_bus_event(PolkitBusEvent::CancelCookie(cookie));
        Ok(())
    }
}

enum SubjectInfo {
    Session {
        session_id: String,
    },
    Process {
        pid: u32,
        start_time: u64,
        uid: i32,
    },
}

impl SubjectInfo {
    fn to_dbus_tuple(&self) -> (&'static str, HashMap<&'static str, Value<'_>>) {
        let mut map = HashMap::new();
        match self {
            SubjectInfo::Session { session_id } => {
                map.insert("session-id", Value::from(session_id.as_str()));
                ("unix-session", map)
            }
            SubjectInfo::Process {
                pid,
                start_time,
                uid,
            } => {
                map.insert("pid", Value::from(*pid));
                map.insert("start-time", Value::from(*start_time));
                map.insert("uid", Value::from(*uid));
                ("unix-process", map)
            }
        }
    }

    fn session_label(&self) -> String {
        match self {
            SubjectInfo::Session { session_id } => session_id.clone(),
            SubjectInfo::Process { .. } => String::new(),
        }
    }
}

fn run_agent_worker(stop_rx: mpsc::Receiver<()>) {
    let conn = match zbus::blocking::Connection::system() {
        Ok(c) => c,
        Err(err) => {
            set_status(PolkitStatus::Error(format!(
                "System D-Bus connection failed: {}",
                err
            )));
            return;
        }
    };

    let pending: Arc<Mutex<HashMap<String, OneshotHandle<AuthOutcome>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let service = PolkitAgentService {
        pending: Arc::clone(&pending),
    };

    if let Err(err) = conn.object_server().at(AGENT_OBJECT_PATH, service) {
        set_status(PolkitStatus::Error(format!(
            "Failed to export D-Bus agent object: {}",
            err
        )));
        return;
    }

    let subject = resolve_polkit_subject(&conn);
    let locale = detect_locale();

    let authority = match zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.PolicyKit1",
        "/org/freedesktop/PolicyKit1/Authority",
        "org.freedesktop.PolicyKit1.Authority",
    ) {
        Ok(p) => p,
        Err(err) => {
            set_status(PolkitStatus::Error(format!(
                "PolicyKit Authority proxy failed: {}",
                err
            )));
            return;
        }
    };

    let reg_result: zbus::Result<()> = authority.call(
        "RegisterAuthenticationAgent",
        &(subject.to_dbus_tuple(), locale.as_str(), AGENT_OBJECT_PATH),
    );

    if let Err(err) = reg_result {
        let msg = err.to_string();
        if msg.to_ascii_lowercase().contains("already exists") {
            set_status(PolkitStatus::Conflict(
                "Another Polkit agent is already registered".to_string(),
            ));
        } else {
            set_status(PolkitStatus::Error(format!("Registration failed: {}", msg)));
        }
        return;
    }

    set_status(PolkitStatus::Active {
        session_id: subject.session_label(),
    });

    // Block on channel with 0% CPU until disabled or dashboard shuts down.
    let _ = stop_rx.recv();

    if let Ok(mut map) = pending.lock() {
        for (_, tx) in map.drain() {
            tx.resolve(AuthOutcome::Cancelled);
        }
    }

    let _: zbus::Result<()> = authority.call(
        "UnregisterAuthenticationAgent",
        &(subject.to_dbus_tuple(), AGENT_OBJECT_PATH),
    );
}

fn resolve_polkit_subject(conn: &zbus::blocking::Connection) -> SubjectInfo {
    if let Ok(sid) = std::env::var("XDG_SESSION_ID") {
        let trimmed = sid.trim();
        if !trimmed.is_empty() {
            return SubjectInfo::Session {
                session_id: trimmed.to_string(),
            };
        }
    }

    if let Some(sid) = query_logind_session_id(conn) {
        return SubjectInfo::Session { session_id: sid };
    }

    if let Ok(raw) = fs::read_to_string("/proc/self/sessionid") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && trimmed != "4294967295" {
            return SubjectInfo::Session {
                session_id: trimmed.to_string(),
            };
        }
    }

    SubjectInfo::Process {
        pid: std::process::id(),
        start_time: read_proc_start_time().unwrap_or(0),
        uid: current_uid() as i32,
    }
}

fn query_logind_session_id(conn: &zbus::blocking::Connection) -> Option<String> {
    let mgr = zbus::blocking::Proxy::new(
        conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .ok()?;

    if let Ok(session_path) =
        mgr.call::<_, _, OwnedObjectPath>("GetSessionByPID", &(std::process::id(),))
    {
        if let Ok(sess_proxy) = zbus::blocking::Proxy::new(
            conn,
            "org.freedesktop.login1",
            session_path.as_str(),
            "org.freedesktop.login1.Session",
        ) {
            if let Ok(id) = sess_proxy.get_property::<String>("Id") {
                if !id.is_empty() {
                    return Some(id);
                }
            }
        }
    }

    let my_uid = current_uid();
    let sessions: Vec<(String, u32, String, String, OwnedObjectPath)> =
        mgr.call("ListSessions", &()).ok()?;

    let mut fallback: Option<String> = None;
    let mut graphical_fallback: Option<String> = None;

    for (sid, uid, _user, _seat, obj_path) in sessions {
        if uid != my_uid {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(sid.clone());
        }
        let Ok(sess_proxy) = zbus::blocking::Proxy::new(
            conn,
            "org.freedesktop.login1",
            obj_path.as_str(),
            "org.freedesktop.login1.Session",
        ) else {
            continue;
        };
        let sess_type = sess_proxy
            .get_property::<String>("Type")
            .unwrap_or_default();
        let active = sess_proxy.get_property::<bool>("Active").unwrap_or(false);
        let is_graphical = matches!(sess_type.as_str(), "wayland" | "x11");
        if is_graphical && active {
            return Some(sid);
        }
        if is_graphical && graphical_fallback.is_none() {
            graphical_fallback = Some(sid);
        }
    }

    graphical_fallback.or(fallback)
}

fn detect_locale() -> String {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "en_US.UTF-8".to_string()
}

fn current_uid() -> u32 {
    if let Ok(status) = fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                if let Some(uid_str) = rest.split_whitespace().next() {
                    if let Ok(uid) = uid_str.parse::<u32>() {
                        return uid;
                    }
                }
            }
        }
    }
    1000
}

fn read_proc_start_time() -> Option<u64> {
    let raw = fs::read_to_string("/proc/self/stat").ok()?;
    let rparen = raw.rfind(')')?;
    let after = raw.get(rparen + 1..)?.trim();
    // After `(comm)`, field 3 (state) is index 0; field 22 (starttime) is index 19.
    after.split_whitespace().nth(19)?.parse::<u64>().ok()
}

fn resolve_identities(raw: &[(String, HashMap<String, OwnedValue>)]) -> Vec<IdentityOption> {
    let passwd_map = load_passwd_map();
    let mut out: Vec<IdentityOption> = Vec::new();
    let mut seen_uids: Vec<u32> = Vec::new();

    for (kind, details) in raw {
        if kind != "unix-user" {
            continue;
        }
        let Some(uid_val) = details.get("uid") else {
            continue;
        };
        let Some(uid) = extract_uid(uid_val) else {
            continue;
        };
        if seen_uids.contains(&uid) {
            continue;
        }
        seen_uids.push(uid);

        let resolved = passwd_map
            .get(&uid)
            .cloned()
            .or_else(|| lookup_getent_passwd(uid));
        if let Some((username, gecos)) = resolved {
            let display_name = if gecos.is_empty() || gecos == username {
                username.clone()
            } else {
                format!("{} ({})", gecos, username)
            };
            out.push(IdentityOption {
                uid,
                username,
                display_name,
            });
        }
    }

    let me = current_uid();
    if let Some(pos) = out.iter().position(|id| id.uid == me) {
        if pos > 0 {
            let preferred = out.remove(pos);
            out.insert(0, preferred);
        }
    }

    out
}

fn extract_uid(val: &OwnedValue) -> Option<u32> {
    if let Ok(u) = u32::try_from(val.clone()) {
        return Some(u);
    }
    if let Ok(i) = i32::try_from(val.clone()) {
        return u32::try_from(i).ok();
    }
    if let Ok(u) = u64::try_from(val.clone()) {
        return u32::try_from(u).ok();
    }
    None
}

fn parse_passwd_line(line: &str) -> Option<(u32, String, String)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let mut parts = trimmed.split(':');
    let username = parts.next()?.trim();
    let _pw = parts.next()?;
    let uid_str = parts.next()?.trim();
    let _gid = parts.next()?;
    let gecos_raw = parts.next().unwrap_or("");
    if username.is_empty() {
        return None;
    }
    let uid = uid_str.parse::<u32>().ok()?;
    let gecos = gecos_raw.split(',').next().unwrap_or("").trim().to_string();
    Some((uid, username.to_string(), gecos))
}

fn load_passwd_map() -> HashMap<u32, (String, String)> {
    let mut map = HashMap::new();
    if let Ok(content) = fs::read_to_string("/etc/passwd") {
        for line in content.lines() {
            if let Some((uid, username, gecos)) = parse_passwd_line(line) {
                map.entry(uid).or_insert((username, gecos));
            }
        }
    }
    map
}

fn lookup_getent_passwd(uid: u32) -> Option<(String, String)> {
    let out = Command::new("getent")
        .args(["passwd", &uid.to_string()])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout);
    let (_, username, gecos) = parse_passwd_line(&line)?;
    Some((username, gecos))
}

// ==========================================
// 4. POLKIT-AGENT-HELPER-1 PAM TRANSPORT
// ==========================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelperEvent {
    Prompt { text: String, echo: bool },
    ErrorMsg(String),
    InfoMsg(String),
    Success,
    Failure,
    Eof,
}

enum HelperTransport {
    Socket(Mutex<UnixStream>),
    Child {
        stdin: Mutex<Option<ChildStdin>>,
        child: Arc<Mutex<Option<Child>>>,
    },
}

struct HelperSession {
    gen: u64,
    cancelled: Arc<AtomicBool>,
    transport: HelperTransport,
}

impl HelperSession {
    fn start(username: &str, cookie: &str) -> Result<Self, String> {
        let gen = SESSION_GEN_COUNTER.fetch_add(1, Ordering::Relaxed);
        let cancelled = Arc::new(AtomicBool::new(false));

        if Path::new(HELPER_SOCKET_PATH).exists() {
            match Self::start_socket(gen, Arc::clone(&cancelled), username, cookie) {
                Ok(session) => return Ok(session),
                Err(_socket_err) => {
                    // Fall back cleanly to setuid helper if socket activation is disabled.
                }
            }
        }

        Self::start_setuid(gen, cancelled, username, cookie)
    }

    fn start_socket(
        gen: u64,
        cancelled: Arc<AtomicBool>,
        username: &str,
        cookie: &str,
    ) -> Result<Self, String> {
        let mut stream = UnixStream::connect(HELPER_SOCKET_PATH)
            .map_err(|e| format!("Cannot connect to {}: {}", HELPER_SOCKET_PATH, e))?;
        let handshake = format!("{}\n{}\n", username, cookie);
        stream
            .write_all(handshake.as_bytes())
            .and_then(|_| stream.flush())
            .map_err(|e| format!("Helper socket handshake failed: {}", e))?;

        let reader_stream = stream
            .try_clone()
            .map_err(|e| format!("Failed to clone helper socket: {}", e))?;
        let cancelled_bg = Arc::clone(&cancelled);
        std::thread::Builder::new()
            .name("lily-iced-polkit-helper".to_string())
            .spawn(move || {
                read_helper_lines(BufReader::new(reader_stream), gen, cancelled_bg);
            })
            .map_err(|e| format!("Failed to spawn helper reader thread: {}", e))?;

        Ok(Self {
            gen,
            cancelled,
            transport: HelperTransport::Socket(Mutex::new(stream)),
        })
    }

    fn start_setuid(
        gen: u64,
        cancelled: Arc<AtomicBool>,
        username: &str,
        cookie: &str,
    ) -> Result<Self, String> {
        let bin = HELPER_BIN_CANDIDATES
            .iter()
            .find(|p| Path::new(p).is_file())
            .copied()
            .ok_or_else(|| "polkit-agent-helper-1 binary not found".to_string())?;

        let mut child = Command::new(bin)
            .arg(username)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Failed to spawn {}: {}", bin, e))?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Missing helper stdin pipe".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Missing helper stdout pipe".to_string())?;

        let init_line = format!("{}\n", cookie);
        if let Err(e) = stdin.write_all(init_line.as_bytes()).and_then(|_| stdin.flush()) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Failed writing cookie to helper: {}", e));
        }

        let child_arc = Arc::new(Mutex::new(Some(child)));
        let child_bg = Arc::clone(&child_arc);
        let cancelled_bg = Arc::clone(&cancelled);
        std::thread::Builder::new()
            .name("lily-iced-polkit-helper".to_string())
            .spawn(move || {
                read_helper_lines(BufReader::new(stdout), gen, cancelled_bg);
                if let Ok(mut guard) = child_bg.lock() {
                    if let Some(mut c) = guard.take() {
                        let _ = c.wait();
                    }
                }
            })
            .map_err(|e| format!("Failed to spawn helper reader thread: {}", e))?;

        Ok(Self {
            gen,
            cancelled,
            transport: HelperTransport::Child {
                stdin: Mutex::new(Some(stdin)),
                child: child_arc,
            },
        })
    }

    fn send_response(&self, mut response_bytes: Vec<u8>) -> Result<(), String> {
        response_bytes.retain(|&b| b != b'\n' && b != b'\r');
        response_bytes.push(b'\n');

        let write_res = match &self.transport {
            HelperTransport::Socket(stream_lock) => {
                let mut stream = stream_lock
                    .lock()
                    .map_err(|_| "Helper socket mutex poisoned".to_string())?;
                stream
                    .write_all(&response_bytes)
                    .and_then(|_| stream.flush())
                    .map_err(|e| format!("Failed writing response to helper: {}", e))
            }
            HelperTransport::Child { stdin, .. } => {
                let mut guard = stdin
                    .lock()
                    .map_err(|_| "Helper stdin mutex poisoned".to_string())?;
                if let Some(pipe) = guard.as_mut() {
                    pipe.write_all(&response_bytes)
                        .and_then(|_| pipe.flush())
                        .map_err(|e| format!("Failed writing response to helper: {}", e))
                } else {
                    Err("Helper stdin is already closed".to_string())
                }
            }
        };

        zeroize_bytes(&mut response_bytes);
        write_res
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        match &self.transport {
            HelperTransport::Socket(stream_lock) => {
                if let Ok(stream) = stream_lock.lock() {
                    let _ = stream.shutdown(Shutdown::Both);
                }
            }
            HelperTransport::Child { stdin, child } => {
                if let Ok(mut guard) = stdin.lock() {
                    drop(guard.take());
                }
                if let Ok(mut guard) = child.lock() {
                    if let Some(mut c) = guard.take() {
                        let _ = c.kill();
                        let _ = c.wait();
                    }
                }
            }
        }
    }
}

impl Drop for HelperSession {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn read_helper_lines<R: BufRead>(mut reader: R, gen: u64, cancelled: Arc<AtomicBool>) {
    let mut line = String::new();
    let mut saw_terminal = false;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                if cancelled.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(ev) = parse_helper_line(&line) {
                    if matches!(ev, HelperEvent::Success | HelperEvent::Failure) {
                        saw_terminal = true;
                    }
                    emit_bus_event(PolkitBusEvent::Helper { gen, event: ev });
                    if saw_terminal {
                        return;
                    }
                }
            }
            Err(_) => break,
        }
    }

    if !saw_terminal && !cancelled.load(Ordering::SeqCst) {
        emit_bus_event(PolkitBusEvent::Helper {
            gen,
            event: HelperEvent::Eof,
        });
    }
}

fn parse_helper_line(raw: &str) -> Option<HelperEvent> {
    let trimmed = raw.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "SUCCESS" {
        return Some(HelperEvent::Success);
    }
    if trimmed == "FAILURE" {
        return Some(HelperEvent::Failure);
    }

    let (prefix, rest) = match trimmed.split_once(' ') {
        Some((p, r)) => (p, r.trim_start()),
        None => (trimmed, ""),
    };
    let msg = unescape_g_strescape(rest);

    match prefix {
        "PAM_PROMPT_ECHO_OFF" => {
            let trimmed_msg = msg.trim();
            let text = if trimmed_msg.is_empty() {
                "Password:".to_string()
            } else {
                trimmed_msg.to_string()
            };
            Some(HelperEvent::Prompt { text, echo: false })
        }
        "PAM_PROMPT_ECHO_ON" => {
            let trimmed_msg = msg.trim();
            let text = if trimmed_msg.is_empty() {
                "Input:".to_string()
            } else {
                trimmed_msg.to_string()
            };
            Some(HelperEvent::Prompt { text, echo: true })
        }
        "PAM_ERROR_MSG" => Some(HelperEvent::ErrorMsg(msg)),
        "PAM_TEXT_INFO" => Some(HelperEvent::InfoMsg(msg)),
        _ => None,
    }
}

/// Unescapes GLib's `g_strescape` format (`\n`, `\t`, `\r`, `\b`, `\f`, `\\`, `\"`, `\ooo`).
fn unescape_g_strescape(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'n' => {
                    out.push(b'\n');
                    i += 2;
                }
                b't' => {
                    out.push(b'\t');
                    i += 2;
                }
                b'r' => {
                    out.push(b'\r');
                    i += 2;
                }
                b'b' => {
                    out.push(0x08);
                    i += 2;
                }
                b'f' => {
                    out.push(0x0c);
                    i += 2;
                }
                b'\\' => {
                    out.push(b'\\');
                    i += 2;
                }
                b'"' => {
                    out.push(b'"');
                    i += 2;
                }
                d1 @ b'0'..=b'3'
                    if i + 3 < bytes.len()
                        && (b'0'..=b'7').contains(&bytes[i + 2])
                        && (b'0'..=b'7').contains(&bytes[i + 3]) =>
                {
                    let val =
                        ((d1 - b'0') << 6) | ((bytes[i + 2] - b'0') << 3) | (bytes[i + 3] - b'0');
                    out.push(val);
                    i += 4;
                }
                other => {
                    out.push(other);
                    i += 2;
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

// ==========================================
// 5. CENTERED LAYER-SHELL MODAL STATE & UI
// ==========================================

pub fn layer_settings(height: u32, blur_radius: f32) -> NewLayerShellSettings {
    NewLayerShellSettings {
        size: LayerSize::px(POLKIT_WIDTH, height),
        layer: Layer::Overlay,
        anchor: Anchor::empty(),
        exclusive_zone: Some(0),
        margin: None,
        keyboard_interactivity: KeyboardInteractivity::Exclusive,
        output_option: OutputOption::Active,
        events_transparent: false,
        namespace: Some(POLKIT_NAMESPACE.to_string()),
        blur_option: blur::blur_option_for_rects_with_radius(
            &[ResolvedRect {
                x: 0,
                y: 0,
                w: POLKIT_WIDTH as i32,
                h: height as i32,
            }],
            blur_radius,
        ),
    }
}

struct ActiveDialog {
    request: AuthRequest,
    selected_idx: usize,
    identity_menu_open: bool,
    details_expanded: bool,
    helper: Option<HelperSession>,
    echo_mode: bool,
    show_password: bool,
    busy: bool,
    connecting: bool,
    helper_failed: bool,
    prompt_text: String,
    info_msg: Option<String>,
    error_msg: Option<String>,
    last_error_msg: Option<String>,
    input: SecretString,
}

impl ActiveDialog {
    fn new(request: AuthRequest) -> Self {
        Self {
            request,
            selected_idx: 0,
            identity_menu_open: false,
            details_expanded: false,
            helper: None,
            echo_mode: false,
            show_password: false,
            busy: true,
            connecting: true,
            helper_failed: false,
            prompt_text: "Password:".to_string(),
            info_msg: None,
            error_msg: None,
            last_error_msg: None,
            input: SecretString::default(),
        }
    }

    fn current_identity(&self) -> Option<&IdentityOption> {
        self.request.identities.get(self.selected_idx)
    }

    fn start_helper(&mut self) {
        if let Some(old) = self.helper.take() {
            old.cancel();
        }
        self.input.clear();
        self.busy = true;
        self.connecting = true;
        self.helper_failed = false;

        let Some(username) = self.current_identity().map(|id| id.username.clone()) else {
            self.busy = false;
            self.connecting = false;
            self.helper_failed = true;
            self.error_msg = Some("No UNIX user identity available".to_string());
            return;
        };
        let cookie = self.request.cookie.clone();
        match HelperSession::start(&username, &cookie) {
            Ok(session) => {
                self.helper = Some(session);
            }
            Err(err) => {
                self.busy = false;
                self.connecting = false;
                self.helper_failed = true;
                self.error_msg = Some(err);
            }
        }
    }

    fn finish(mut self, outcome: AuthOutcome) {
        if !matches!(outcome, AuthOutcome::Success) {
            if let Some(helper) = self.helper.take() {
                helper.cancel();
            }
        }
        self.input.clear();
        self.request.responder.resolve(outcome);
    }
}

fn compute_dialog_height(dlg: &ActiveDialog) -> u32 {
    let mut h: u32 = 278;
    let msg_len = dlg.request.message.trim().len();
    if msg_len > 48 {
        let extra_lines = ((msg_len - 48) / 46).min(5) as u32 + 1;
        h += extra_lines * 18;
    }
    if !dlg.request.details.is_empty() {
        h += 34;
        if dlg.details_expanded {
            let rows = dlg.request.details.len().min(5) as u32;
            h += 24 + rows * 20;
        }
    }
    if dlg.info_msg.is_some() {
        h += 44;
    }
    if dlg.error_msg.is_some() {
        h += 44;
    }
    if dlg.identity_menu_open {
        let extra = (dlg.request.identities.len().saturating_mul(32) as u32).min(150);
        h = h.max(250 + extra);
    }
    let scale = crate::core::config::get().font_scale.clamp(1.0, 1.50);
    ((h as f64) * scale).round().clamp(280.0, 760.0) as u32
}

#[derive(Clone, Debug)]
pub enum PolkitMsg {
    BusEvent(PolkitBusEvent),
    InputChanged(String),
    ToggleShowPassword,
    ToggleDetails,
    ToggleIdentityMenu,
    CloseIdentityMenu,
    SelectIdentity(usize),
    Submit,
    RetryHelper,
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolkitAction {
    None,
    Spawn { height: u32 },
    Resize { id: Id, height: u32 },
    ResizeAndFocus { id: Id, height: u32 },
    FocusInput,
    Close(Id),
}

#[derive(Default)]
pub struct PolkitState {
    pub window_id: Option<Id>,
    active: Option<ActiveDialog>,
    queue: VecDeque<AuthRequest>,
    current_height: u32,
}

impl PolkitState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub fn handle_window_closed(&mut self) -> PolkitAction {
        self.window_id = None;
        self.current_height = 0;
        if let Some(dlg) = self.active.take() {
            dlg.finish(AuthOutcome::Cancelled);
        }
        self.present_next_action()
    }

    pub fn cancel_all(&mut self) -> PolkitAction {
        if let Some(dlg) = self.active.take() {
            dlg.finish(AuthOutcome::Cancelled);
        }
        for req in self.queue.drain(..) {
            req.responder.resolve(AuthOutcome::Cancelled);
        }
        self.current_height = 0;
        if let Some(id) = self.window_id.take() {
            PolkitAction::Close(id)
        } else {
            PolkitAction::None
        }
    }

    fn present_next_action(&mut self) -> PolkitAction {
        if self.active.is_some() {
            return PolkitAction::None;
        }
        let Some(req) = self.queue.pop_front() else {
            self.current_height = 0;
            return if let Some(id) = self.window_id.take() {
                PolkitAction::Close(id)
            } else {
                PolkitAction::None
            };
        };

        let mut dlg = ActiveDialog::new(req);
        dlg.start_helper();
        let height = compute_dialog_height(&dlg);
        self.active = Some(dlg);
        sounds::play(SoundEvent::PaneOpen);

        match self.window_id {
            None => {
                self.current_height = height;
                PolkitAction::Spawn { height }
            }
            Some(id) if self.current_height != height => {
                self.current_height = height;
                PolkitAction::Resize { id, height }
            }
            Some(_) => PolkitAction::None,
        }
    }

    fn sync_window_height_with_focus(&mut self, focus_input: bool) -> PolkitAction {
        let Some(dlg) = self.active.as_ref() else {
            return PolkitAction::None;
        };
        let next_h = compute_dialog_height(dlg);
        if let Some(id) = self.window_id {
            if self.current_height != next_h {
                self.current_height = next_h;
                return if focus_input {
                    PolkitAction::ResizeAndFocus { id, height: next_h }
                } else {
                    PolkitAction::Resize { id, height: next_h }
                };
            }
        }
        if focus_input {
            PolkitAction::FocusInput
        } else {
            PolkitAction::None
        }
    }

    fn sync_window_height(&mut self) -> PolkitAction {
        self.sync_window_height_with_focus(false)
    }

    pub fn update(&mut self, msg: PolkitMsg) -> (Task<PolkitMsg>, PolkitAction) {
        let action = match msg {
            PolkitMsg::BusEvent(ev) => match ev {
                PolkitBusEvent::Enqueue(req) => {
                    self.queue.push_back(req);
                    self.present_next_action()
                }
                PolkitBusEvent::CancelCookie(cookie) => {
                    self.queue.retain(|r| r.cookie != cookie);
                    if self
                        .active
                        .as_ref()
                        .is_some_and(|d| d.request.cookie == cookie)
                    {
                        if let Some(dlg) = self.active.take() {
                            dlg.finish(AuthOutcome::Cancelled);
                        }
                        self.present_next_action()
                    } else {
                        PolkitAction::None
                    }
                }
                PolkitBusEvent::CancelAll => self.cancel_all(),
                PolkitBusEvent::Helper { gen, event } => {
                    enum Post {
                        None,
                        FocusPrompt,
                        Success,
                        Restart,
                    }
                    let post = if let Some(dlg) = self.active.as_mut() {
                        if dlg.helper.as_ref().is_some_and(|h| h.gen == gen) {
                            match event {
                                HelperEvent::Prompt { text, echo } => {
                                    dlg.prompt_text = text;
                                    dlg.echo_mode = echo;
                                    dlg.busy = false;
                                    dlg.connecting = false;
                                    dlg.helper_failed = false;
                                    Post::FocusPrompt
                                }
                                HelperEvent::InfoMsg(info) => {
                                    if !info.trim().is_empty() {
                                        dlg.info_msg = Some(info);
                                    }
                                    Post::None
                                }
                                HelperEvent::ErrorMsg(err) => {
                                    if !err.trim().is_empty() {
                                        dlg.last_error_msg = Some(err.clone());
                                        dlg.error_msg = Some(err);
                                    }
                                    Post::None
                                }
                                HelperEvent::Success => {
                                    sounds::play(SoundEvent::ButtonClick);
                                    Post::Success
                                }
                                HelperEvent::Failure | HelperEvent::Eof => {
                                    let err = dlg.last_error_msg.take().unwrap_or_else(|| {
                                        "Authentication failed. Please try again.".to_string()
                                    });
                                    dlg.error_msg = Some(err);
                                    dlg.input.clear();
                                    Post::Restart
                                }
                            }
                        } else {
                            Post::None
                        }
                    } else {
                        Post::None
                    };

                    match post {
                        Post::None => self.sync_window_height(),
                        Post::FocusPrompt => self.sync_window_height_with_focus(true),
                        Post::Success => {
                            if let Some(dlg) = self.active.take() {
                                dlg.finish(AuthOutcome::Success);
                            }
                            self.present_next_action()
                        }
                        Post::Restart => {
                            if let Some(dlg) = self.active.as_mut() {
                                dlg.start_helper();
                            }
                            self.sync_window_height()
                        }
                    }
                }
            },
            PolkitMsg::InputChanged(val) => {
                if let Some(dlg) = self.active.as_mut() {
                    dlg.input.replace(val);
                }
                PolkitAction::None
            }
            PolkitMsg::ToggleShowPassword => {
                if let Some(dlg) = self.active.as_mut() {
                    dlg.show_password = !dlg.show_password;
                }
                PolkitAction::None
            }
            PolkitMsg::ToggleDetails => {
                if let Some(dlg) = self.active.as_mut() {
                    dlg.details_expanded = !dlg.details_expanded;
                    dlg.identity_menu_open = false;
                }
                self.sync_window_height()
            }
            PolkitMsg::ToggleIdentityMenu => {
                if let Some(dlg) = self.active.as_mut() {
                    dlg.identity_menu_open = !dlg.identity_menu_open;
                }
                self.sync_window_height()
            }
            PolkitMsg::CloseIdentityMenu => {
                if let Some(dlg) = self.active.as_mut() {
                    dlg.identity_menu_open = false;
                }
                self.sync_window_height()
            }
            PolkitMsg::SelectIdentity(idx) => {
                if let Some(dlg) = self.active.as_mut() {
                    dlg.identity_menu_open = false;
                    if idx < dlg.request.identities.len() && dlg.selected_idx != idx {
                        dlg.selected_idx = idx;
                        dlg.last_error_msg = None;
                        dlg.error_msg = None;
                        dlg.info_msg = None;
                        dlg.start_helper();
                    }
                }
                self.sync_window_height()
            }
            PolkitMsg::Submit => {
                if let Some(dlg) = self.active.as_mut() {
                    if dlg.busy || dlg.connecting || dlg.helper_failed {
                        return (Task::none(), PolkitAction::None);
                    }
                    sounds::play(SoundEvent::ButtonClick);
                    let mut raw_bytes = dlg.input.take_bytes();
                    dlg.error_msg = None;
                    dlg.busy = true;
                    if let Some(helper) = dlg.helper.as_ref() {
                        if let Err(err) = helper.send_response(raw_bytes) {
                            dlg.error_msg = Some(err);
                            dlg.busy = false;
                        }
                    } else {
                        zeroize_bytes(&mut raw_bytes);
                        dlg.error_msg = Some("Authentication helper is not running".to_string());
                        dlg.busy = false;
                    }
                }
                self.sync_window_height()
            }
            PolkitMsg::RetryHelper => {
                if let Some(dlg) = self.active.as_mut() {
                    dlg.error_msg = None;
                    dlg.start_helper();
                }
                self.sync_window_height()
            }
            PolkitMsg::Cancel => {
                sounds::play(SoundEvent::PaneClose);
                if let Some(dlg) = self.active.take() {
                    dlg.finish(AuthOutcome::Cancelled);
                }
                self.present_next_action()
            }
        };

        (Task::none(), action)
    }

    pub fn view_card<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        shaders_active: bool,
        backdrop: Option<&BackdropShader>,
        overlay: Option<&OverlayShader>,
    ) -> Element<'a, PolkitMsg> {
        let Some(dlg) = self.active.as_ref() else {
            return Space::new().width(Length::Fill).height(Length::Fill).into();
        };

        let header = row![
            icon_text(tokens, "󰌾", 19.0).color(tokens.accent2(1.0)),
            text("Authentication Required")
                .size(tokens.fs(16.0))
                .font(tokens.ui_font_bold())
                .color(tokens.fg_main())
                .width(Length::Fill),
            line_del_btn(tokens, "×", PolkitMsg::Cancel),
        ]
        .spacing(10)
        .align_y(Alignment::Center);

        let msg_text = if dlg.request.message.trim().is_empty() {
            "Authentication is required to perform this privileged action.".to_string()
        } else {
            dlg.request.message.clone()
        };

        let mut col = column![
            header,
            text(msg_text).size(tokens.fs(14.0)).color(tokens.fg_main()),
            text(&dlg.request.action_id)
                .size(tokens.fs(11.0))
                .font(tokens.mono_font_face())
                .color(tokens.fg_muted()),
        ]
        .spacing(12)
        .width(Length::Fill);

        if !dlg.request.details.is_empty() {
            let toggle_label = if dlg.details_expanded {
                "▾ Details"
            } else {
                "▸ Details"
            };
            col = col.push(plan_fmt_btn(
                tokens,
                text(toggle_label).size(tokens.fs(11.0)),
                dlg.details_expanded,
                PolkitMsg::ToggleDetails,
            ));

            if dlg.details_expanded {
                let mut details_col = column![].spacing(4).width(Length::Fill);
                for (k, v) in &dlg.request.details {
                    details_col = details_col.push(
                        row![
                            text(format!("{}:", k))
                                .size(tokens.fs(11.0))
                                .font(tokens.mono_font_face())
                                .color(tokens.accent2(1.0)),
                            text(v)
                                .size(tokens.fs(11.0))
                                .font(tokens.mono_font_face())
                                .color(tokens.fg_main())
                                .width(Length::Fill),
                        ]
                        .spacing(6),
                    );
                }
                let bg = tokens.bg_recessed(0.92);
                let border_col = tokens.accent(0.35);
                let radius = (8.0 * tokens.rounding_scale).max(0.0);
                col = col.push(
                    container(themed_scrollable(tokens, details_col).height(Length::Fixed(104.0)))
                        .padding([8, 10])
                        .width(Length::Fill)
                        .style(move |_| container::Style {
                            background: Some(Background::Color(bg)),
                            border: Border {
                                color: border_col,
                                width: 1.0,
                                radius: border::Radius::from(radius),
                            },
                            ..Default::default()
                        }),
                );
            }
        }

        // Identity display / inline selector
        if dlg.request.identities.len() == 1 {
            let id = &dlg.request.identities[0];
            let pill_bg = tokens.fg_alpha(0.08);
            let radius = (8.0 * tokens.rounding_scale).max(0.0);
            col = col.push(
                container(
                    text(format!("User: {}", id.display_name))
                        .size(tokens.fs(13.0))
                        .color(tokens.accent2(1.0)),
                )
                .padding([5, 10])
                .style(move |_| container::Style {
                    background: Some(Background::Color(pill_bg)),
                    border: Border {
                        radius: border::Radius::from(radius),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
            );
        } else {
            let current_name = dlg
                .current_identity()
                .map(|id| id.display_name.as_str())
                .unwrap_or("Select user");
            let arrow = if dlg.identity_menu_open { "▴" } else { "▾" };
            col = col.push(
                row![
                    text("User:")
                        .size(tokens.fs(13.0))
                        .color(tokens.fg_muted()),
                    plan_fmt_btn(
                        tokens,
                        row![
                            text(current_name)
                                .size(tokens.fs(12.0))
                                .color(tokens.fg_main())
                                .width(Length::Fill),
                            text(arrow)
                                .size(tokens.fs(11.0))
                                .color(tokens.accent2(1.0)),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                        dlg.identity_menu_open,
                        PolkitMsg::ToggleIdentityMenu,
                    )
                    .width(Length::Fill),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
        }

        if let Some(ref info) = dlg.info_msg {
            let bg = tokens.accent(0.15);
            let border_col = tokens.accent(0.35);
            let radius = tokens.button_radius.min(8.0);
            col = col.push(
                container(text(info).size(tokens.fs(12.0)).color(tokens.fg_main()))
                    .padding([6, 10])
                    .width(Length::Fill)
                    .style(move |_| container::Style {
                        background: Some(Background::Color(bg)),
                        border: Border {
                            color: border_col,
                            width: 1.0,
                            radius: border::Radius::from(radius),
                        },
                        ..Default::default()
                    }),
            );
        }

        if let Some(ref err) = dlg.error_msg {
            let bg = Color::from_rgba(0.953, 0.545, 0.659, 0.16);
            let border_col = Color::from_rgba(0.953, 0.545, 0.659, 0.45);
            let fg = Color::from_rgb8(0xf3, 0x8b, 0xa8);
            let radius = tokens.button_radius.min(8.0);
            col = col.push(
                container(text(err).size(tokens.fs(12.0)).color(fg))
                    .padding([6, 10])
                    .width(Length::Fill)
                    .style(move |_| container::Style {
                        background: Some(Background::Color(bg)),
                        border: Border {
                            color: border_col,
                            width: 1.0,
                            radius: border::Radius::from(radius),
                        },
                        ..Default::default()
                    }),
            );
        }

        col = col.push(
            text(&dlg.prompt_text)
                .size(tokens.fs(13.0))
                .color(tokens.fg_muted()),
        );

        let placeholder = if dlg.echo_mode {
            "Enter response..."
        } else {
            "Enter password..."
        };
        let mut input_widget = text_input(placeholder, dlg.input.as_str())
            .id(WidgetId::new(POLKIT_INPUT_ID))
            .secure(!dlg.echo_mode && !dlg.show_password)
            .padding([7, 10])
            .size(tokens.fs(14.0))
            .width(Length::Fill)
            .style(tokens.input_style());
        if !dlg.busy && !dlg.connecting && !dlg.helper_failed {
            input_widget = input_widget
                .on_input(PolkitMsg::InputChanged)
                .on_submit(PolkitMsg::Submit);
        }

        let mut input_row = row![input_widget].spacing(6).align_y(Alignment::Center);
        if !dlg.echo_mode {
            let peek_glyph = if dlg.show_password { "󰈉" } else { "󰈈" };
            input_row = input_row.push(plan_fmt_btn(
                tokens,
                icon_text(tokens, peek_glyph, 13.0),
                dlg.show_password,
                PolkitMsg::ToggleShowPassword,
            ));
        }
        col = col.push(input_row);

        let action_btn: Element<'_, PolkitMsg> = if dlg.helper_failed {
            primary_btn(tokens, "Retry", PolkitMsg::RetryHelper).into()
        } else if dlg.connecting || dlg.busy {
            let busy_label = if dlg.connecting {
                "Connecting..."
            } else {
                "Authenticating..."
            };
            let (mut busy_style, _, _) = tokens.primary_btn_frame_styles();
            busy_style.opacity *= 0.55;
            let busy_fg = busy_style
                .text_color
                .unwrap_or_else(|| tokens.bg_contrast(1.0));
            StyledFrame::new(
                text(busy_label)
                    .size(tokens.fs(12.0))
                    .font(tokens.ui_font_bold())
                    .color(busy_fg),
            )
            .padding([6, 12])
            .style(busy_style)
            .into()
        } else {
            primary_btn(tokens, "Authenticate", PolkitMsg::Submit).into()
        };

        let footer = row![
            Space::new().width(Length::Fill),
            line_del_btn(tokens, "Cancel", PolkitMsg::Cancel),
            action_btn,
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        col = col.push(footer);

        if dlg.identity_menu_open && dlg.request.identities.len() > 1 {
            let mut list_col = column![].spacing(4).width(Length::Fill);
            for (idx, id) in dlg.request.identities.iter().enumerate() {
                let selected = idx == dlg.selected_idx;
                list_col = list_col.push(
                    plan_fmt_btn(
                        tokens,
                        text(&id.display_name)
                            .size(tokens.fs(12.0))
                            .width(Length::Fill),
                        selected,
                        PolkitMsg::SelectIdentity(idx),
                    )
                    .width(Length::Fill),
                );
            }
            let menu_card = wrap_popover_with_style_shaders(
                themed_scrollable(tokens, list_col)
                    .height(Length::Shrink)
                    .into(),
                tokens.context_menu_frame_style(),
                8,
                310.0,
                11,
                shaders_active,
                tokens,
                backdrop,
                overlay,
            );
            let dismiss_layer = mouse_area(
                container(Space::new().width(Length::Fill).height(Length::Fill))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(container::transparent),
            )
            .on_press(PolkitMsg::CloseIdentityMenu);
            let menu_layer = container(PopupEntrance::new(9, menu_card))
                .padding(iced::Padding {
                    top: 132.0,
                    left: 52.0,
                    right: 12.0,
                    bottom: 8.0,
                })
                .width(Length::Fill)
                .height(Length::Fill)
                .style(container::transparent);

            stack![col, dismiss_layer, menu_layer]
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else {
            col.into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced_exwlshell::reexport::BlurOption;

    #[test]
    fn parses_helper_protocol_lines() {
        assert_eq!(
            parse_helper_line("PAM_PROMPT_ECHO_OFF Password: \n"),
            Some(HelperEvent::Prompt {
                text: "Password:".to_string(),
                echo: false
            })
        );
        assert_eq!(
            parse_helper_line("PAM_PROMPT_ECHO_OFF\n"),
            Some(HelperEvent::Prompt {
                text: "Password:".to_string(),
                echo: false
            })
        );
        assert_eq!(
            parse_helper_line("PAM_PROMPT_ECHO_ON Verification code: \n"),
            Some(HelperEvent::Prompt {
                text: "Verification code:".to_string(),
                echo: true
            })
        );
        assert_eq!(
            parse_helper_line("PAM_ERROR_MSG Sorry, try again.\\nLine 2\n"),
            Some(HelperEvent::ErrorMsg(
                "Sorry, try again.\nLine 2".to_string()
            ))
        );
        assert_eq!(
            parse_helper_line("PAM_TEXT_INFO Touch\\040token\\tnow\n"),
            Some(HelperEvent::InfoMsg("Touch token\tnow".to_string()))
        );
        assert_eq!(parse_helper_line("SUCCESS\n"), Some(HelperEvent::Success));
        assert_eq!(parse_helper_line("FAILURE\n"), Some(HelperEvent::Failure));
        assert_eq!(parse_helper_line("   \n"), None);
    }

    #[test]
    fn unescapes_glib_strescape_sequences() {
        assert_eq!(
            unescape_g_strescape(r#"Hello\nWorld\t\"quote\"\\slash\041"#),
            "Hello\nWorld\t\"quote\"\\slash!"
        );
    }

    #[test]
    fn parses_etc_passwd_entries() {
        assert_eq!(
            parse_passwd_line("lily:x:1000:1000:Lily User,,,:/home/lily:/bin/zsh"),
            Some((1000, "lily".to_string(), "Lily User".to_string()))
        );
        assert_eq!(
            parse_passwd_line("root:x:0:0::/root:/bin/bash"),
            Some((0, "root".to_string(), String::new()))
        );
        assert_eq!(parse_passwd_line("# comment"), None);
        assert_eq!(parse_passwd_line(""), None);
    }

    #[test]
    fn oneshot_resolves_concurrently() {
        let (tx, rx) = OneshotHandle::new();
        let tx_bg = tx.clone();
        let j = std::thread::spawn(move || {
            tx_bg.resolve(42u32);
            tx_bg.resolve(99u32);
        });
        let val = futures_lite_block_on(rx);
        j.join().unwrap();
        assert_eq!(val, 42);
    }

    #[test]
    fn secret_string_zeroizes_on_take_clear_and_replace() {
        let mut s = SecretString::default();
        s.replace("supersecret123".to_string());
        assert_eq!(s.as_str(), "supersecret123");
        let mut taken = s.take_bytes();
        assert_eq!(taken, b"supersecret123");
        assert_eq!(s.as_str(), "");
        zeroize_bytes(&mut taken);
        assert!(taken.iter().all(|&b| b == 0));

        s.replace("another_secret".to_string());
        s.clear();
        assert!(s.as_str().is_empty());
    }

    #[test]
    fn polkit_layer_settings_are_centered_exclusive_overlay() {
        let settings = layer_settings(320, 16.0);
        assert_eq!(settings.layer, Layer::Overlay);
        assert_eq!(settings.anchor, Anchor::empty());
        assert_eq!(
            settings.keyboard_interactivity,
            KeyboardInteractivity::Exclusive
        );
        assert!(!settings.events_transparent);
        assert_eq!(settings.namespace.as_deref(), Some(POLKIT_NAMESPACE));
        assert!(matches!(settings.blur_option, BlurOption::Region(ref r) if !r.is_empty()));
    }

    fn futures_lite_block_on<F: Future>(fut: F) -> F::Output {
        use std::sync::Condvar;

        struct ThreadNotify {
            ready: Mutex<bool>,
            cv: Condvar,
        }
        impl std::task::Wake for ThreadNotify {
            fn wake(self: Arc<Self>) {
                if let Ok(mut g) = self.ready.lock() {
                    *g = true;
                    self.cv.notify_one();
                }
            }
        }

        let notify = Arc::new(ThreadNotify {
            ready: Mutex::new(false),
            cv: Condvar::new(),
        });
        let waker = Waker::from(Arc::clone(&notify));
        let mut cx = Context::from_waker(&waker);
        let mut fut = std::pin::pin!(fut);

        loop {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(v) => return v,
                Poll::Pending => {
                    let mut g = notify.ready.lock().unwrap();
                    while !*g {
                        g = notify.cv.wait(g).unwrap();
                    }
                    *g = false;
                }
            }
        }
    }
}
