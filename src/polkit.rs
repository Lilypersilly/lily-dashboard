//! Built-in Freedesktop Polkit Authentication Agent (`lily-polkit`).
//!
//! Registers `org.freedesktop.PolicyKit1.AuthenticationAgent` on the system bus,
//! verifies credentials via systemd socket-activated `/run/polkit/agent-helper.socket`
//! (with classic setuid `polkit-agent-helper-1` fallback), and renders a centered
//! `gtk4-layer-shell` modal prompt styled with the active Lily Dashboard theme.

use crate::config;
use crate::shaders::{wrap_floating_surface, FloatingSurfaceOpts};
use crate::sounds::{self, SoundEvent};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, DropDown, Entry,
    EventControllerKey, Label, Orientation, PasswordEntry, StringList,
};
use gtk4_layer_shell::{KeyboardMode, Layer, LayerShell};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::future::Future;
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::pin::Pin;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
use zbus::dbus_interface;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const AGENT_OBJECT_PATH: &str = "/com/lily/dashboard/PolkitAgent";
const HELPER_SOCKET_PATH: &str = "/run/polkit/agent-helper.socket";
const HELPER_BIN_CANDIDATES: &[&str] = &[
    "/usr/lib/polkit-1/polkit-agent-helper-1",
    "/usr/libexec/polkit-agent-helper-1",
    "/usr/lib/policykit-1/polkit-agent-helper-1",
];

// ==========================================
// 1. PUBLIC API & GLOBAL STATE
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

static STATUS: OnceLock<Mutex<PolkitStatus>> = OnceLock::new();
static AGENT_CONTROLLER: OnceLock<Mutex<Option<AgentWorkerHandle>>> = OnceLock::new();
static SESSION_GEN_COUNTER: AtomicU64 = AtomicU64::new(1);

fn status_lock() -> &'static Mutex<PolkitStatus> {
    STATUS.get_or_init(|| Mutex::new(PolkitStatus::Disabled))
}

fn controller_lock() -> &'static Mutex<Option<AgentWorkerHandle>> {
    AGENT_CONTROLLER.get_or_init(|| Mutex::new(None))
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

pub fn init(app: &Application) {
    let app_clone = app.clone();
    UI_STATE.with(|cell| {
        cell.borrow_mut().app = Some(app_clone);
    });
    if config::get().tools.polkit_agent {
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
        glib::MainContext::default().invoke(cancel_all_ui_requests);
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
    cancel_all_ui_requests();
}

fn start_worker() {
    stop_worker(true);
    set_status(PolkitStatus::Starting);
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let join = std::thread::Builder::new()
        .name("lily-polkit-agent".to_string())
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

// ==========================================
// 2. ONESHOT & D-BUS AUTHENTICATION AGENT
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
#[dbus_error(prefix = "org.freedesktop.PolicyKit1.Error")]
enum PolkitDbusError {
    #[dbus_error(zbus_error)]
    ZBus(zbus::Error),
    Cancelled(String),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IdentityOption {
    uid: u32,
    username: String,
    display_name: String,
}

#[derive(Clone)]
struct AuthRequest {
    action_id: String,
    message: String,
    details: Vec<(String, String)>,
    cookie: String,
    identities: Vec<IdentityOption>,
    responder: OneshotHandle<AuthOutcome>,
}

struct PolkitAgentService {
    pending: Arc<Mutex<HashMap<String, OneshotHandle<AuthOutcome>>>>,
}

#[dbus_interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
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

        glib::MainContext::default().invoke(move || {
            enqueue_auth_request(req);
        });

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
        glib::MainContext::default().invoke(move || {
            cancel_auth_request(&cookie);
        });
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

    if let Ok(session_path) = mgr.call::<_, _, OwnedObjectPath>("GetSessionByPID", &(std::process::id(),)) {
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
// 3. POLKIT-AGENT-HELPER-1 PAM TRANSPORT
// ==========================================

#[derive(Clone, Debug, PartialEq, Eq)]
enum HelperEvent {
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
            .name("lily-polkit-helper".to_string())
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
            .name("lily-polkit-helper".to_string())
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

        // Zeroize sensitive password bytes immediately after writing to the pipe/socket.
        response_bytes.fill(0);
        std::hint::black_box(&response_bytes);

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
                    glib::MainContext::default().invoke(move || {
                        handle_helper_event(gen, ev);
                    });
                    if saw_terminal {
                        return;
                    }
                }
            }
            Err(_) => break,
        }
    }

    if !saw_terminal && !cancelled.load(Ordering::SeqCst) {
        glib::MainContext::default().invoke(move || {
            handle_helper_event(gen, HelperEvent::Eof);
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
// 4. CENTERED LAYER-SHELL MODAL UI (`lily-polkit`)
// ==========================================

struct ActiveDialog {
    request: AuthRequest,
    selected_idx: usize,
    helper: Option<HelperSession>,
    echo_mode: bool,
    last_error_msg: Option<String>,
    window: ApplicationWindow,
    prompt_lbl: Label,
    pw_entry: PasswordEntry,
    text_entry: Entry,
    info_lbl: Label,
    error_lbl: Label,
    auth_btn: Button,
    cancel_btn: Button,
}

impl ActiveDialog {
    fn current_identity(&self) -> Option<&IdentityOption> {
        self.request.identities.get(self.selected_idx)
    }

    fn set_echo_mode(&mut self, echo: bool) {
        self.echo_mode = echo;
        self.pw_entry.set_visible(!echo);
        self.text_entry.set_visible(echo);
        self.pw_entry.set_sensitive(!echo);
        self.text_entry.set_sensitive(echo);
        self.auth_btn.set_label("Authenticate");
        self.auth_btn.set_sensitive(true);
        if echo {
            self.text_entry.grab_focus();
        } else {
            self.pw_entry.grab_focus();
        }
    }

    fn set_busy(&self, busy: bool) {
        self.pw_entry.set_sensitive(!busy && !self.echo_mode);
        self.text_entry.set_sensitive(!busy && self.echo_mode);
        self.auth_btn.set_sensitive(!busy);
        self.auth_btn.set_label(if busy {
            "Authenticating..."
        } else {
            "Authenticate"
        });
    }

    fn clear_inputs(&self) {
        self.pw_entry.set_text("");
        self.text_entry.set_text("");
    }
}

#[derive(Default)]
struct PolkitUiState {
    app: Option<Application>,
    active: Option<ActiveDialog>,
    queue: VecDeque<AuthRequest>,
}

impl PolkitUiState {
    fn take_all_for_cancel(&mut self) -> (Option<ActiveDialog>, Vec<AuthRequest>) {
        let active = self.active.take();
        let queued: Vec<AuthRequest> = self.queue.drain(..).collect();
        (active, queued)
    }
}

thread_local! {
    static UI_STATE: RefCell<PolkitUiState> = RefCell::new(PolkitUiState::default());
}

/// Closes an `ActiveDialog` strictly outside any `UI_STATE` `RefCell` borrow, since
/// `window.close()` synchronously fires `connect_close_request` -> `cancel_auth_request`.
fn close_dialog_outside_borrow(dlg: ActiveDialog, outcome: AuthOutcome) {
    if !matches!(outcome, AuthOutcome::Success) {
        if let Some(helper) = dlg.helper.as_ref() {
            helper.cancel();
        }
    }
    dlg.clear_inputs();
    dlg.request.responder.resolve(outcome);
    dlg.window.close();
}

fn enqueue_auth_request(req: AuthRequest) {
    let should_present = UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.queue.push_back(req);
        st.active.is_none()
    });
    if should_present {
        present_next_request();
    }
}

fn cancel_auth_request(cookie: &str) {
    let taken_dlg = UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.queue.retain(|r| r.cookie != cookie);
        if st
            .active
            .as_ref()
            .map(|active| active.request.cookie == cookie)
            .unwrap_or(false)
        {
            st.active.take()
        } else {
            None
        }
    });
    if let Some(dlg) = taken_dlg {
        close_dialog_outside_borrow(dlg, AuthOutcome::Cancelled);
        present_next_request();
    }
}

fn cancel_all_ui_requests() {
    let (active, queued) = UI_STATE.with(|cell| cell.borrow_mut().take_all_for_cancel());
    if let Some(dlg) = active {
        close_dialog_outside_borrow(dlg, AuthOutcome::Cancelled);
    }
    for req in queued {
        req.responder.resolve(AuthOutcome::Cancelled);
    }
}

fn present_next_request() {
    let (app_opt, next_req) = UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.active.is_some() {
            return (None, None);
        }
        (st.app.clone(), st.queue.pop_front())
    });

    let Some(req) = next_req else {
        return;
    };
    let Some(app) = app_opt else {
        req.responder
            .resolve(AuthOutcome::Failed("Dashboard UI unavailable".to_string()));
        return;
    };

    let dialog = build_polkit_dialog(&app, req);
    dialog.window.present();
    dialog.pw_entry.grab_focus();
    sounds::play(SoundEvent::PaneOpen);

    UI_STATE.with(|cell| {
        cell.borrow_mut().active = Some(dialog);
    });

    start_helper_for_active();
}

fn build_polkit_dialog(app: &Application, req: AuthRequest) -> ActiveDialog {
    let window = ApplicationWindow::builder()
        .application(app)
        .title("Lily Polkit Authentication")
        .decorated(false)
        .resizable(false)
        .css_classes(["lily-polkit-window"])
        .build();
    window.init_layer_shell();
    window.set_namespace("lily-polkit");
    window.set_layer(Layer::Overlay);
    window.set_keyboard_mode(KeyboardMode::Exclusive);
    crate::bind_window_to_active_monitor(&window);

    let card = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(12)
        .width_request(420)
        .css_classes(["layout-block", "floating-surface", "polkit-card", "sys-card"])
        .build();

    // Header row
    let header = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(10)
        .build();
    let icon_lbl = Label::builder()
        .label("󰌾")
        .css_classes(["polkit-icon"])
        .build();
    let title_lbl = Label::builder()
        .label("Authentication Required")
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(["polkit-title"])
        .build();
    let close_btn = Button::builder()
        .label("×")
        .css_classes(["plan-close-btn"])
        .build();
    close_btn.connect_clicked(|_| finish_active_cancel());
    header.append(&icon_lbl);
    header.append(&title_lbl);
    header.append(&close_btn);
    card.append(&header);

    // Primary Polkit message
    let msg_text = if req.message.trim().is_empty() {
        "Authentication is required to perform this privileged action.".to_string()
    } else {
        req.message.clone()
    };
    let msg_lbl = Label::builder()
        .label(&msg_text)
        .wrap(true)
        .xalign(0.0)
        .css_classes(["polkit-message"])
        .build();
    card.append(&msg_lbl);

    // Action ID + optional collapsible details
    let action_lbl = Label::builder()
        .label(&req.action_id)
        .wrap(true)
        .xalign(0.0)
        .css_classes(["polkit-action-id"])
        .build();
    card.append(&action_lbl);

    if !req.details.is_empty() {
        let details_toggle = Button::builder()
            .label("▸ Details")
            .halign(Align::Start)
            .css_classes(["plan-fmt-btn"])
            .build();
        let details_box = GtkBox::builder()
            .orientation(Orientation::Vertical)
            .spacing(4)
            .visible(false)
            .css_classes(["polkit-details-box"])
            .build();
        for (k, v) in &req.details {
            let row = GtkBox::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .build();
            let k_lbl = Label::builder()
                .label(&format!("{}:", k))
                .halign(Align::Start)
                .css_classes(["polkit-detail-key"])
                .build();
            let v_lbl = Label::builder()
                .label(v)
                .halign(Align::Start)
                .hexpand(true)
                .wrap(true)
                .xalign(0.0)
                .css_classes(["polkit-detail-val"])
                .build();
            row.append(&k_lbl);
            row.append(&v_lbl);
            details_box.append(&row);
        }
        let details_box_c = details_box.clone();
        details_toggle.connect_clicked(move |btn| {
            let next = !details_box_c.is_visible();
            details_box_c.set_visible(next);
            btn.set_label(if next { "▾ Details" } else { "▸ Details" });
        });
        card.append(&details_toggle);
        card.append(&details_box);
    }

    // Identity display / selector
    if req.identities.len() == 1 {
        let id = &req.identities[0];
        let id_pill = Label::builder()
            .label(&format!("User: {}", id.display_name))
            .halign(Align::Start)
            .xalign(0.0)
            .css_classes(["polkit-identity-pill"])
            .build();
        card.append(&id_pill);
    } else {
        let names: Vec<&str> = req
            .identities
            .iter()
            .map(|id| id.display_name.as_str())
            .collect();
        let model = StringList::new(&names);
        let dropdown = DropDown::new(Some(model), gtk4::Expression::NONE);
        dropdown.set_selected(0);
        dropdown.connect_selected_notify(|dd| {
            let idx = dd.selected() as usize;
            switch_active_identity(idx);
        });
        let id_row = GtkBox::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .build();
        let id_lbl = Label::builder()
            .label("User:")
            .css_classes(["polkit-prompt-lbl"])
            .build();
        dropdown.set_hexpand(true);
        id_row.append(&id_lbl);
        id_row.append(&dropdown);
        card.append(&id_row);
    }

    // Info & Error banners
    let info_lbl = Label::builder()
        .wrap(true)
        .xalign(0.0)
        .visible(false)
        .css_classes(["polkit-info"])
        .build();
    let error_lbl = Label::builder()
        .wrap(true)
        .xalign(0.0)
        .visible(false)
        .css_classes(["polkit-error"])
        .build();
    card.append(&info_lbl);
    card.append(&error_lbl);

    // Prompt + inputs
    let prompt_lbl = Label::builder()
        .label("Password:")
        .halign(Align::Start)
        .xalign(0.0)
        .css_classes(["polkit-prompt-lbl"])
        .build();
    card.append(&prompt_lbl);

    let pw_entry = PasswordEntry::builder()
        .show_peek_icon(true)
        .placeholder_text("Enter password...")
        .hexpand(true)
        .css_classes(["fav-search", "polkit-entry"])
        .build();
    let text_entry = Entry::builder()
        .placeholder_text("Enter response...")
        .hexpand(true)
        .visible(false)
        .sensitive(false)
        .css_classes(["fav-search", "polkit-entry"])
        .build();

    pw_entry.connect_activate(|_| submit_active_response());
    text_entry.connect_activate(|_| submit_active_response());

    let entry_box = GtkBox::builder()
        .orientation(Orientation::Vertical)
        .spacing(0)
        .build();
    entry_box.append(&pw_entry);
    entry_box.append(&text_entry);
    card.append(&entry_box);

    // Footer actions
    let footer = GtkBox::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .halign(Align::End)
        .build();
    let cancel_btn = Button::builder()
        .label("Cancel")
        .css_classes(["plan-close-btn"])
        .build();
    let auth_btn = Button::builder()
        .label("Authenticate")
        .sensitive(false)
        .css_classes(["primary-btn"])
        .build();
    cancel_btn.connect_clicked(|_| finish_active_cancel());
    auth_btn.connect_clicked(|_| submit_active_response());
    footer.append(&cancel_btn);
    footer.append(&auth_btn);
    card.append(&footer);

    // Escape key closes and cancels
    let key_ctrl = EventControllerKey::new();
    key_ctrl.connect_key_pressed(|_, key, _, _| {
        if key == gtk4::gdk::Key::Escape {
            finish_active_cancel();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    window.add_controller(key_ctrl);

    let cookie_close = req.cookie.clone();
    window.connect_close_request(move |_| {
        cancel_auth_request(&cookie_close);
        glib::Propagation::Proceed
    });

    let surface = wrap_floating_surface(
        &window,
        &card,
        FloatingSurfaceOpts {
            clip_rounded: true,
            ..Default::default()
        },
    );
    window.set_child(Some(&surface.widget));

    ActiveDialog {
        request: req,
        selected_idx: 0,
        helper: None,
        echo_mode: false,
        last_error_msg: None,
        window,
        prompt_lbl,
        pw_entry,
        text_entry,
        info_lbl,
        error_lbl,
        auth_btn,
        cancel_btn,
    }
}

fn start_helper_for_active() {
    let start_info: Option<(String, String)> = UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        let dlg = st.active.as_mut()?;
        if let Some(old) = dlg.helper.take() {
            old.cancel();
        }
        dlg.clear_inputs();
        dlg.set_busy(true);
        dlg.auth_btn.set_label("Connecting...");
        let username = dlg.current_identity()?.username.clone();
        let cookie = dlg.request.cookie.clone();
        Some((username, cookie))
    });

    let Some((username, cookie)) = start_info else {
        return;
    };

    match HelperSession::start(&username, &cookie) {
        Ok(session) => {
            UI_STATE.with(|cell| {
                if let Some(dlg) = cell.borrow_mut().active.as_mut() {
                    if dlg.request.cookie == cookie {
                        dlg.helper = Some(session);
                    }
                }
            });
        }
        Err(err) => {
            UI_STATE.with(|cell| {
                if let Some(dlg) = cell.borrow_mut().active.as_mut() {
                    if dlg.request.cookie == cookie {
                        dlg.error_lbl.set_label(&err);
                        dlg.error_lbl.set_visible(true);
                        dlg.auth_btn.set_label("Retry");
                        dlg.auth_btn.set_sensitive(false);
                        dlg.cancel_btn.grab_focus();
                    }
                }
            });
        }
    }
}

fn switch_active_identity(new_idx: usize) {
    let changed = UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(dlg) = st.active.as_mut() else {
            return false;
        };
        if new_idx >= dlg.request.identities.len() || dlg.selected_idx == new_idx {
            return false;
        }
        dlg.selected_idx = new_idx;
        dlg.last_error_msg = None;
        dlg.error_lbl.set_visible(false);
        dlg.info_lbl.set_visible(false);
        true
    });
    if changed {
        start_helper_for_active();
    }
}

fn submit_active_response() {
    sounds::play(SoundEvent::ButtonClick);
    let send_result: Option<Result<(), String>> = UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        let dlg = st.active.as_mut()?;
        if !dlg.auth_btn.is_sensitive() {
            return None;
        }
        let mut raw_bytes = if dlg.echo_mode {
            let s = dlg.text_entry.text();
            let bytes = s.as_str().as_bytes().to_vec();
            dlg.text_entry.set_text("");
            bytes
        } else {
            let s = dlg.pw_entry.text();
            let bytes = s.as_str().as_bytes().to_vec();
            dlg.pw_entry.set_text("");
            bytes
        };
        dlg.error_lbl.set_visible(false);
        dlg.set_busy(true);

        if let Some(helper) = dlg.helper.as_ref() {
            let res = helper.send_response(raw_bytes);
            Some(res)
        } else {
            raw_bytes.fill(0);
            std::hint::black_box(&raw_bytes);
            Some(Err("Authentication helper is not running".to_string()))
        }
    });

    if let Some(Err(err)) = send_result {
        UI_STATE.with(|cell| {
            if let Some(dlg) = cell.borrow_mut().active.as_mut() {
                dlg.error_lbl.set_label(&err);
                dlg.error_lbl.set_visible(true);
                dlg.set_echo_mode(dlg.echo_mode);
            }
        });
    }
}

fn finish_active_cancel() {
    sounds::play(SoundEvent::PaneClose);
    let taken_dlg = UI_STATE.with(|cell| cell.borrow_mut().active.take());
    if let Some(dlg) = taken_dlg {
        close_dialog_outside_borrow(dlg, AuthOutcome::Cancelled);
        present_next_request();
    }
}

fn handle_helper_event(gen: u64, ev: HelperEvent) {
    enum PostAction {
        None,
        FinishSuccess(Option<ActiveDialog>),
        RestartHelper,
    }

    let action = UI_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(dlg) = st.active.as_mut() else {
            return PostAction::None;
        };
        let Some(helper) = dlg.helper.as_ref() else {
            return PostAction::None;
        };
        if helper.gen != gen {
            return PostAction::None;
        }

        match ev {
            HelperEvent::Prompt { text, echo } => {
                dlg.prompt_lbl.set_label(&text);
                dlg.set_echo_mode(echo);
                PostAction::None
            }
            HelperEvent::InfoMsg(msg) => {
                if !msg.trim().is_empty() {
                    dlg.info_lbl.set_label(&msg);
                    dlg.info_lbl.set_visible(true);
                }
                PostAction::None
            }
            HelperEvent::ErrorMsg(msg) => {
                if !msg.trim().is_empty() {
                    dlg.last_error_msg = Some(msg.clone());
                    dlg.error_lbl.set_label(&msg);
                    dlg.error_lbl.set_visible(true);
                }
                PostAction::None
            }
            HelperEvent::Success => {
                sounds::play(SoundEvent::ButtonClick);
                PostAction::FinishSuccess(st.active.take())
            }
            HelperEvent::Failure | HelperEvent::Eof => {
                let err_msg = dlg
                    .last_error_msg
                    .take()
                    .unwrap_or_else(|| "Authentication failed. Please try again.".to_string());
                dlg.error_lbl.set_label(&err_msg);
                dlg.error_lbl.set_visible(true);
                dlg.clear_inputs();
                PostAction::RestartHelper
            }
        }
    });

    match action {
        PostAction::None => {}
        PostAction::FinishSuccess(dlg_opt) => {
            if let Some(dlg) = dlg_opt {
                close_dialog_outside_borrow(dlg, AuthOutcome::Success);
            }
            present_next_request();
        }
        PostAction::RestartHelper => start_helper_for_active(),
    }
}

// ==========================================
// 5. UNIT TESTS
// ==========================================

#[cfg(test)]
mod tests {
    use super::*;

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
            Some(HelperEvent::ErrorMsg("Sorry, try again.\nLine 2".to_string()))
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
            // Second resolve is a no-op
            tx_bg.resolve(99u32);
        });
        let val = futures_lite_block_on(rx);
        j.join().unwrap();
        assert_eq!(val, 42);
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
