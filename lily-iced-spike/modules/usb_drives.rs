// @dash-id: usb
// @dash-title: USB Drives
// @dash-icon: 󱊟
// @dash-lifecycle: stateful
// @dash-hooks: init

//! Removable USB drive manager (`Stateful`) with mount, unmount, safe eject,
//! and UUID-based auto-mount.
//!
//! Uses `lsblk -J` for device discovery, `udisksctl` for passwordless mounting/ejecting,
//! and system D-Bus `org.freedesktop.UDisks2` signals (with `udevadm` fallback) strictly
//! while visible and open (`0 Hz` idle). All subprocesses are tracked and cancelled
//! cleanly on hide or shutdown.

use iced::alignment;
use iced::futures::{SinkExt, StreamExt};
use iced::widget::{column, container, mouse_area, row, stack, text, Space};
use iced::{stream, Alignment, Element, Length, Subscription, Task};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::chrome::spawn_blocking_task;
use crate::core::config;
use crate::core::events::{BusEvent, CoreEvent};
use crate::core::module::{
    DynTabModule, ModuleContext, ModuleKind, ModuleLifecycle, TabMeta, TabModule,
};
use crate::core::storage::write_atomic;
use crate::core::{bin_exists, lily_config_dir};
use crate::style::widgets::{
    destructive_btn, fav_item_btn, icon_text, line_del_btn, plan_fmt_btn, popover_card,
    score_badge, section_header, subnote, sys_card, themed_scrollable,
};
use crate::style::StyleTokens;

static AUTOMOUNT_ENABLED: AtomicBool = AtomicBool::new(true);
static IN_FLIGHT_AUTOMOUNT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static CONFIG_IO_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq, Eq)]
struct AutoMountEntry {
    #[serde(default)]
    label: String,
    #[serde(default)]
    model: String,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq, Eq)]
struct UsbConfig {
    /// Map of partition UUID -> display info for drives that should auto-mount on plug-in
    #[serde(default)]
    automount_uuids: BTreeMap<String, AutoMountEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbPartition {
    pub dev_path: String,
    pub parent_path: String,
    pub parent_model: String,
    pub label: String,
    pub uuid: String,
    pub size: String,
    pub fstype: String,
    pub mountpoint: String,
}

impl UsbPartition {
    pub fn display_name(&self) -> String {
        if !self.label.is_empty() {
            self.label.clone()
        } else if !self.parent_model.is_empty() {
            self.parent_model.clone()
        } else {
            self.dev_path
                .rsplit('/')
                .next()
                .unwrap_or(&self.dev_path)
                .to_string()
        }
    }

    pub fn is_mounted(&self) -> bool {
        !self.mountpoint.is_empty()
    }
}

// =============================================================================
// SUBPROCESS TRACKER (CLEAN CANCELLATION ON HIDE / SHUTDOWN)
// =============================================================================

pub struct SubprocessTracker {
    cancelled: AtomicBool,
    next_id: AtomicU64,
    active: Mutex<HashMap<u64, Arc<Mutex<Option<Child>>>>>,
}

impl SubprocessTracker {
    pub fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
            active: Mutex::new(HashMap::new()),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn cancel_all(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let slots: Vec<Arc<Mutex<Option<Child>>>> = self
            .active
            .lock()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default();
        for slot in slots {
            if let Ok(mut guard) = slot.lock() {
                if let Some(ref mut child) = *guard {
                    let _ = child.kill();
                }
            }
        }
    }
}

impl Default for SubprocessTracker {
    fn default() -> Self {
        Self::new()
    }
}

pub fn run_tracked_command(
    tracker: &SubprocessTracker,
    program: &str,
    args: &[&str],
) -> Result<Output, String> {
    if tracker.is_cancelled() {
        return Err("Cancelled".to_string());
    }

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to run {}: {}", program, e))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let id = tracker.next_id.fetch_add(1, Ordering::Relaxed);
    let slot = Arc::new(Mutex::new(Some(child)));
    if let Ok(mut map) = tracker.active.lock() {
        map.insert(id, Arc::clone(&slot));
    }

    if tracker.is_cancelled() {
        if let Ok(mut guard) = slot.lock() {
            if let Some(mut c) = guard.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        if let Ok(mut map) = tracker.active.lock() {
            map.remove(&id);
        }
        return Err("Cancelled".to_string());
    }

    let stderr_handle = std::thread::spawn(move || -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(mut err) = stderr_pipe {
            let _ = err.read_to_end(&mut buf);
        }
        buf
    });

    let mut stdout_buf = Vec::new();
    if let Some(mut out) = stdout_pipe {
        let _ = out.read_to_end(&mut stdout_buf);
    }
    let stderr_buf = stderr_handle.join().unwrap_or_default();

    let status_opt = slot
        .lock()
        .ok()
        .and_then(|mut guard| guard.take())
        .and_then(|mut c| c.wait().ok());

    if let Ok(mut map) = tracker.active.lock() {
        map.remove(&id);
    }

    if tracker.is_cancelled() {
        return Err("Cancelled".to_string());
    }

    let status = status_opt.ok_or_else(|| format!("{} terminated abnormally", program))?;
    Ok(Output {
        status,
        stdout: stdout_buf,
        stderr: stderr_buf,
    })
}

// =============================================================================
// CONFIG PERSISTENCE (~/.config/lily-dashboard/usb_automount.json)
// =============================================================================

fn config_path() -> PathBuf {
    let dir = lily_config_dir();
    let _ = fs::create_dir_all(&dir);
    dir.join("usb_automount.json")
}

fn load_config() -> UsbConfig {
    let _guard = CONFIG_IO_LOCK.get_or_init(|| Mutex::new(())).lock();
    let path = config_path();
    if let Ok(data) = fs::read_to_string(path) {
        if let Ok(cfg) = serde_json::from_str::<UsbConfig>(&data) {
            return cfg;
        }
    }
    UsbConfig::default()
}

fn save_config(cfg: &UsbConfig) {
    let _guard = CONFIG_IO_LOCK.get_or_init(|| Mutex::new(())).lock();
    if let Ok(json) = serde_json::to_vec_pretty(cfg) {
        write_atomic(&config_path(), &json, false);
    }
}

fn set_automount(uuid: &str, label: &str, model: &str, enabled: bool) {
    let mut cfg = load_config();
    if enabled {
        cfg.automount_uuids.insert(
            uuid.to_string(),
            AutoMountEntry {
                label: label.to_string(),
                model: model.to_string(),
            },
        );
    } else {
        cfg.automount_uuids.remove(uuid);
    }
    save_config(&cfg);
}

// =============================================================================
// LSBLK DISCOVERY & UDISKSCTL ACTIONS
// =============================================================================

fn val_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn val_bool(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0) != 0,
        Some(Value::String(s)) => s == "1" || s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn collect_mountable_children(
    node: &Value,
    parent_path: &str,
    parent_model: &str,
    out: &mut Vec<UsbPartition>,
) {
    let children = node.get("children").and_then(|c| c.as_array());
    if let Some(arr) = children {
        if !arr.is_empty() {
            for child in arr {
                collect_mountable_children(child, parent_path, parent_model, out);
            }
            return;
        }
    }

    let fstype = val_str(node.get("fstype"));
    if fstype.is_empty()
        || fstype.eq_ignore_ascii_case("swap")
        || fstype.eq_ignore_ascii_case("crypto_LUKS")
    {
        return;
    }

    let name = val_str(node.get("name"));
    let mut dev_path = val_str(node.get("path"));
    if dev_path.is_empty() && !name.is_empty() {
        dev_path = format!("/dev/{}", name);
    }
    if dev_path.is_empty() {
        return;
    }

    let label = val_str(node.get("label"));
    let uuid = val_str(node.get("uuid"));
    let size = val_str(node.get("size"));
    let mountpoint = val_str(node.get("mountpoint"));

    out.push(UsbPartition {
        dev_path,
        parent_path: parent_path.to_string(),
        parent_model: parent_model.to_string(),
        label,
        uuid,
        size,
        fstype,
        mountpoint,
    });
}

pub fn parse_lsblk_json(raw: &[u8]) -> Vec<UsbPartition> {
    let mut out = Vec::new();
    let Ok(root) = serde_json::from_slice::<Value>(raw) else {
        return out;
    };

    let Some(devices) = root.get("blockdevices").and_then(|d| d.as_array()) else {
        return out;
    };

    for dev in devices {
        let dev_type = val_str(dev.get("type"));
        if dev_type == "loop" || dev_type == "zram" || dev_type == "rom" {
            continue;
        }

        let tran = val_str(dev.get("tran"));
        let rm = val_bool(dev.get("rm"));
        let hotplug = val_bool(dev.get("hotplug"));

        let is_usb_or_removable = tran.eq_ignore_ascii_case("usb") || (rm && hotplug);
        if !is_usb_or_removable {
            continue;
        }

        let name = val_str(dev.get("name"));
        let mut parent_path = val_str(dev.get("path"));
        if parent_path.is_empty() && !name.is_empty() {
            parent_path = format!("/dev/{}", name);
        }
        let parent_model = val_str(dev.get("model"));

        collect_mountable_children(dev, &parent_path, &parent_model, &mut out);
    }

    out.sort_by(|a, b| {
        b.is_mounted().cmp(&a.is_mounted()).then_with(|| {
            a.display_name()
                .to_lowercase()
                .cmp(&b.display_name().to_lowercase())
        })
    });

    out
}

fn scan_usb_partitions_tracked(tracker: &SubprocessTracker) -> Result<Vec<UsbPartition>, String> {
    let output = run_tracked_command(
        tracker,
        "lsblk",
        &[
            "-J",
            "-o",
            "NAME,PATH,LABEL,UUID,SIZE,MOUNTPOINT,FSTYPE,TRAN,RM,HOTPLUG,TYPE,MODEL",
        ],
    )?;
    if !output.status.success() {
        return Ok(Vec::new());
    }
    Ok(parse_lsblk_json(&output.stdout))
}

pub fn clean_udisks_error(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((_, tail)) = trimmed.rsplit_once(": ") {
        tail.trim().to_string()
    } else if trimmed.is_empty() {
        "Unknown udisksctl error".to_string()
    } else {
        trimmed.to_string()
    }
}

fn mount_partition_tracked(
    dev_path: &str,
    name: &str,
    tracker: &SubprocessTracker,
) -> Result<String, String> {
    let out = run_tracked_command(
        tracker,
        "udisksctl",
        &["mount", "--no-user-interaction", "-b", dev_path],
    )?;

    if out.status.success() {
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if stdout.is_empty() {
            Ok(format!("Mounted {}", name))
        } else {
            Ok(stdout.trim_end_matches('.').to_string())
        }
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        Err(format!("Mount failed: {}", clean_udisks_error(&stderr)))
    }
}

fn unmount_partition_tracked(
    dev_path: &str,
    name: &str,
    tracker: &SubprocessTracker,
) -> Result<String, String> {
    let out = run_tracked_command(
        tracker,
        "udisksctl",
        &["unmount", "--no-user-interaction", "-b", dev_path],
    )?;

    if out.status.success() {
        Ok(format!("Unmounted {}", name))
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        Err(format!("Unmount failed: {}", clean_udisks_error(&stderr)))
    }
}

pub fn safe_eject_drive(
    parent_path: &str,
    display_name: &str,
    tracker: &SubprocessTracker,
) -> Result<String, String> {
    if tracker.is_cancelled() {
        return Err("Cancelled".to_string());
    }

    let current = scan_usb_partitions_tracked(tracker)?;
    if tracker.is_cancelled() {
        return Err("Cancelled".to_string());
    }

    for part in current {
        if part.parent_path == parent_path && part.is_mounted() {
            if tracker.is_cancelled() {
                return Err("Cancelled".to_string());
            }
            unmount_partition_tracked(&part.dev_path, &part.display_name(), tracker)?;
            if tracker.is_cancelled() {
                return Err("Cancelled".to_string());
            }
        }
    }

    if tracker.is_cancelled() {
        return Err("Cancelled".to_string());
    }

    let out = run_tracked_command(
        tracker,
        "udisksctl",
        &["power-off", "--no-user-interaction", "-b", parent_path],
    )?;

    if tracker.is_cancelled() {
        return Err("Cancelled".to_string());
    }

    if out.status.success() {
        let _ = Command::new("notify-send")
            .args([
                "-a",
                "Lily Dashboard",
                "USB Safely Ejected",
                &format!("{} is safe to unplug.", display_name),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        Ok(format!("Safely ejected {} — OK to unplug!", display_name))
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        Err(format!("Eject failed: {}", clean_udisks_error(&stderr)))
    }
}

fn run_automount_check_tracked(tracker: &SubprocessTracker, delay_ms: u64) -> Vec<UsbPartition> {
    if delay_ms > 0 {
        std::thread::sleep(Duration::from_millis(delay_ms));
    }
    if tracker.is_cancelled() {
        return Vec::new();
    }

    let parts = scan_usb_partitions_tracked(tracker).unwrap_or_default();
    if tracker.is_cancelled() || !AUTOMOUNT_ENABLED.load(Ordering::Relaxed) {
        return parts;
    }

    let cfg = load_config();
    if cfg.automount_uuids.is_empty() {
        return parts;
    }

    let in_flight = IN_FLIGHT_AUTOMOUNT.get_or_init(|| Mutex::new(HashSet::new()));
    let mut did_mount = false;

    for part in &parts {
        if tracker.is_cancelled() {
            break;
        }
        if part.is_mounted() || part.uuid.is_empty() {
            continue;
        }
        if !cfg.automount_uuids.contains_key(&part.uuid) {
            continue;
        }

        let acquired = in_flight
            .lock()
            .map(|mut set| set.insert(part.uuid.clone()))
            .unwrap_or(false);
        if !acquired {
            continue;
        }

        if let Ok(msg) = mount_partition_tracked(&part.dev_path, &part.display_name(), tracker) {
            did_mount = true;
            if !tracker.is_cancelled() {
                let _ = Command::new("notify-send")
                    .args(["-a", "Lily Dashboard", "USB Auto-Mounted", &msg])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
            }
        }

        if let Ok(mut set) = in_flight.lock() {
            set.remove(&part.uuid);
        }
    }

    if did_mount && !tracker.is_cancelled() {
        scan_usb_partitions_tracked(tracker).unwrap_or(parts)
    } else {
        parts
    }
}

fn open_folder(path_str: &str) {
    let owned = path_str.to_string();
    std::thread::spawn(move || {
        let _ = Command::new("xdg-open")
            .arg(&owned)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    });
}

fn copy_to_clipboard(text: String) {
    if !bin_exists("wl-copy") {
        return;
    }
    std::thread::spawn(move || {
        if let Ok(mut child) = Command::new("wl-copy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    });
}

// =============================================================================
// MODULE STATE & UI
// =============================================================================

#[derive(Clone, Debug)]
pub enum UsbMsg {
    Refresh,
    HotplugEvent { added: bool },
    Scanned(Result<Vec<UsbPartition>, String>),
    ActionFinished(Result<String, String>),

    RowLeftClicked(UsbPartition),
    OpenRowMenu(UsbPartition),
    CloseRowMenu,
    MenuOpenFolder(String),
    MenuMount(UsbPartition),
    MenuUnmount(UsbPartition),
    MenuToggleAutomount {
        part: UsbPartition,
        enable: bool,
    },
    MenuCopyPath(String),
    MenuSafeEject(UsbPartition),
    ForgetOfflineUuid {
        uuid: String,
        title: String,
    },
}

pub struct UsbDrivesTab {
    udisksctl_available: bool,
    partitions: Vec<UsbPartition>,
    config: UsbConfig,
    status: String,
    is_visible: bool,
    did_initial_automount: bool,
    row_menu: Option<UsbPartition>,
    tracker: Arc<SubprocessTracker>,
}

impl UsbDrivesTab {
    pub fn new() -> Self {
        Self {
            udisksctl_available: bin_exists("udisksctl"),
            partitions: Vec::new(),
            config: load_config(),
            status: String::new(),
            is_visible: false,
            did_initial_automount: false,
            row_menu: None,
            tracker: Arc::new(SubprocessTracker::new()),
        }
    }

    fn cancel_and_reset_tracker(&mut self) {
        self.tracker.cancel_all();
        self.tracker = Arc::new(SubprocessTracker::new());
    }

    fn spawn_scan_task(&self) -> Task<UsbMsg> {
        let tracker = Arc::clone(&self.tracker);
        spawn_blocking_task(move || scan_usb_partitions_tracked(&tracker)).map(UsbMsg::Scanned)
    }

    fn spawn_automount_and_scan_task(&self, delay_ms: u64) -> Task<UsbMsg> {
        let tracker = Arc::clone(&self.tracker);
        spawn_blocking_task(move || {
            let parts = run_automount_check_tracked(&tracker, delay_ms);
            if tracker.is_cancelled() {
                Err("Cancelled".to_string())
            } else {
                Ok(parts)
            }
        })
        .map(UsbMsg::Scanned)
    }
}

impl Default for UsbDrivesTab {
    fn default() -> Self {
        Self::new()
    }
}

impl TabModule for UsbDrivesTab {
    type Message = UsbMsg;

    fn meta(&self) -> TabMeta {
        TabMeta {
            id: "usb",
            title: "USB Drives",
            icon: "󱊟",
            lifecycle: ModuleLifecycle::Stateful,
            kind: ModuleKind::Tab,
            system_tab_title: None,
            has_detail_pane: false,
        }
    }

    fn on_show(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.is_visible = true;
        self.config = load_config();
        self.cancel_and_reset_tracker();
        if !self.did_initial_automount {
            self.did_initial_automount = true;
            self.spawn_automount_and_scan_task(200)
        } else {
            self.spawn_scan_task()
        }
    }

    fn on_hide(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.is_visible = false;
        self.row_menu = None;
        self.cancel_and_reset_tracker();
        Task::none()
    }

    fn on_event(
        &mut self,
        event: &BusEvent,
        _ctx: &mut ModuleContext<'_>,
    ) -> Task<Self::Message> {
        match event {
            BusEvent::Core(CoreEvent::DrawerToggled(false)) => {
                self.row_menu = None;
                self.cancel_and_reset_tracker();
                Task::none()
            }
            BusEvent::Core(CoreEvent::DrawerToggled(true)) => {
                if self.is_visible {
                    self.config = load_config();
                    self.cancel_and_reset_tracker();
                    self.spawn_scan_task()
                } else {
                    Task::none()
                }
            }
            BusEvent::Custom { topic, .. } if topic == "popovers:close" => {
                self.row_menu = None;
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        match msg {
            UsbMsg::Refresh => {
                ctx.play_sound("button_click");
                self.config = load_config();
                self.spawn_scan_task()
            }
            UsbMsg::HotplugEvent { added } => {
                if added {
                    self.spawn_automount_and_scan_task(600)
                } else {
                    self.spawn_scan_task()
                }
            }
            UsbMsg::Scanned(Ok(parts)) => {
                self.partitions = parts;
                self.config = load_config();
                Task::none()
            }
            UsbMsg::Scanned(Err(_)) => Task::none(),
            UsbMsg::ActionFinished(res) => {
                match res {
                    Ok(text) => {
                        self.status = text;
                        self.config = load_config();
                        return self.spawn_scan_task();
                    }
                    Err(err) if err == "Cancelled" => {
                        return Task::none();
                    }
                    Err(err) => {
                        self.status = err;
                        return self.spawn_scan_task();
                    }
                }
            }

            UsbMsg::RowLeftClicked(part) => {
                if part.is_mounted() {
                    open_folder(&part.mountpoint);
                    ctx.close_drawer();
                    Task::none()
                } else {
                    let dev = part.dev_path.clone();
                    let name = part.display_name();
                    self.status = format!("Mounting {}...", name);
                    let tracker = Arc::clone(&self.tracker);
                    spawn_blocking_task(move || mount_partition_tracked(&dev, &name, &tracker))
                        .map(UsbMsg::ActionFinished)
                }
            }
            UsbMsg::OpenRowMenu(part) => {
                self.row_menu = Some(part);
                ctx.play_sound("button_click");
                Task::none()
            }
            UsbMsg::CloseRowMenu => {
                self.row_menu = None;
                Task::none()
            }
            UsbMsg::MenuOpenFolder(mp) => {
                self.row_menu = None;
                open_folder(&mp);
                ctx.close_drawer();
                Task::none()
            }
            UsbMsg::MenuMount(part) => {
                self.row_menu = None;
                let dev = part.dev_path.clone();
                let name = part.display_name();
                self.status = format!("Mounting {}...", name);
                let tracker = Arc::clone(&self.tracker);
                spawn_blocking_task(move || mount_partition_tracked(&dev, &name, &tracker))
                    .map(UsbMsg::ActionFinished)
            }
            UsbMsg::MenuUnmount(part) => {
                self.row_menu = None;
                let dev = part.dev_path.clone();
                let name = part.display_name();
                self.status = format!("Unmounting {}...", name);
                let tracker = Arc::clone(&self.tracker);
                spawn_blocking_task(move || unmount_partition_tracked(&dev, &name, &tracker))
                    .map(UsbMsg::ActionFinished)
            }
            UsbMsg::MenuToggleAutomount { part, enable } => {
                self.row_menu = None;
                set_automount(&part.uuid, &part.label, &part.parent_model, enable);
                self.config = load_config();
                self.status = if enable {
                    format!("Auto-mount enabled for {} (UUID saved).", part.display_name())
                } else {
                    format!("Auto-mount disabled for {}.", part.display_name())
                };
                ctx.play_sound("button_click");
                Task::none()
            }
            UsbMsg::MenuCopyPath(target) => {
                self.row_menu = None;
                copy_to_clipboard(target.clone());
                self.status = format!("Copied: {}", target);
                ctx.play_sound("button_click");
                Task::none()
            }
            UsbMsg::MenuSafeEject(part) => {
                self.row_menu = None;
                let parent_dev = part.parent_path.clone();
                let eject_name = if !part.parent_model.is_empty() {
                    part.parent_model.clone()
                } else {
                    part.display_name()
                };
                self.status = format!("Ejecting {}...", eject_name);
                let tracker = Arc::clone(&self.tracker);
                spawn_blocking_task(move || safe_eject_drive(&parent_dev, &eject_name, &tracker))
                    .map(UsbMsg::ActionFinished)
            }
            UsbMsg::ForgetOfflineUuid { uuid, title } => {
                set_automount(&uuid, "", "", false);
                self.config = load_config();
                self.status = format!("Removed {} from auto-mount list.", title);
                ctx.play_sound("button_click");
                Task::none()
            }
        }
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        let hdr_row = row![
            section_header(tokens, "USB DRIVES"),
            Space::new().width(Length::Fill),
            line_del_btn(tokens, "Refresh", UsbMsg::Refresh),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let mut root_col = column![hdr_row]
            .spacing(8)
            .width(Length::Fill)
            .height(Length::Fill);

        if !self.udisksctl_available {
            root_col = root_col.push(sys_card(
                tokens,
                column![
                    row![
                        icon_text(tokens, "󰀦", 13.0).color(tokens.accent2(1.0)),
                        text("Missing dependency: udisks2 (udisksctl)")
                            .size(tokens.fs(12.0))
                            .color(tokens.fg_main()),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                    subnote(
                        tokens,
                        "Install via your package manager (e.g. sudo pacman -S udisks2).",
                    ),
                ]
                .spacing(3),
            ));
        }

        if !self.status.is_empty() {
            root_col = root_col.push(subnote(tokens, &self.status));
        }

        let mut list_col = column![section_header(tokens, "CONNECTED DRIVES")]
            .spacing(6)
            .width(Length::Fill);

        if self.partitions.is_empty() {
            list_col = list_col.push(
                container(
                    text("No USB drives detected.\nPlug in a USB drive to mount or manage it.")
                        .size(tokens.fs(11.0))
                        .color(tokens.fg_muted())
                        .align_x(alignment::Horizontal::Center),
                )
                .width(Length::Fill)
                .padding([16, 8])
                .align_x(alignment::Horizontal::Center),
            );
        } else {
            for part in &self.partitions {
                let is_auto = !part.uuid.is_empty()
                    && self.config.automount_uuids.contains_key(&part.uuid);
                list_col = list_col.push(self.view_drive_row(tokens, part, is_auto));
            }
        }

        let connected_uuids: HashSet<&str> = self
            .partitions
            .iter()
            .filter(|p| !p.uuid.is_empty())
            .map(|p| p.uuid.as_str())
            .collect();

        let offline_auto: Vec<(&String, &AutoMountEntry)> = self
            .config
            .automount_uuids
            .iter()
            .filter(|(u, _)| !connected_uuids.contains(u.as_str()))
            .collect();

        if !offline_auto.is_empty() {
            list_col = list_col.push(
                container(section_header(tokens, "AUTO-MOUNT (OFFLINE)")).padding(iced::Padding {
                    top: 6.0,
                    right: 0.0,
                    bottom: 0.0,
                    left: 0.0,
                }),
            );
            for (uuid, entry) in offline_auto {
                let title = if !entry.label.is_empty() {
                    entry.label.clone()
                } else if !entry.model.is_empty() {
                    entry.model.clone()
                } else {
                    "USB Drive".to_string()
                };
                list_col = list_col.push(
                    row![
                        icon_text(tokens, "󱊟", 13.0).color(tokens.fg_muted()),
                        column![
                            text(title.clone())
                                .size(tokens.fs(12.0))
                                .color(tokens.fg_main()),
                            subnote(tokens, format!("UUID: {}", uuid)),
                        ]
                        .spacing(1)
                        .width(Length::Fill),
                        line_del_btn(
                            tokens,
                            "×",
                            UsbMsg::ForgetOfflineUuid {
                                uuid: uuid.clone(),
                                title,
                            },
                        ),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                );
            }
        }

        root_col = root_col.push(
            themed_scrollable(tokens, list_col)
                .height(Length::Fill)
                .width(Length::Fill),
        );

        let base: Element<'a, UsbMsg> = root_col.into();

        if let Some(ref part) = self.row_menu {
            let is_auto = !part.uuid.is_empty()
                && self.config.automount_uuids.contains_key(&part.uuid);
            let dismiss = mouse_area(
                Space::new()
                    .width(Length::Fill)
                    .height(Length::Fill),
            )
            .on_press(UsbMsg::CloseRowMenu);

            let mut menu_col = column![row![
                text(part.display_name())
                    .size(tokens.fs(12.0))
                    .color(tokens.accent2(1.0))
                    .width(Length::Fill),
                line_del_btn(tokens, "×", UsbMsg::CloseRowMenu),
            ]
            .align_y(Alignment::Center)]
            .spacing(5);

            if part.is_mounted() {
                menu_col = menu_col
                    .push(
                        fav_item_btn(
                            tokens,
                            text("Open in File Manager").size(tokens.fs(12.0)),
                            false,
                            UsbMsg::MenuOpenFolder(part.mountpoint.clone()),
                        )
                        .width(Length::Fill),
                    )
                    .push(
                        fav_item_btn(
                            tokens,
                            text("Unmount").size(tokens.fs(12.0)),
                            false,
                            UsbMsg::MenuUnmount(part.clone()),
                        )
                        .width(Length::Fill),
                    );
            } else {
                menu_col = menu_col.push(
                    fav_item_btn(
                        tokens,
                        text("Mount").size(tokens.fs(12.0)),
                        false,
                        UsbMsg::MenuMount(part.clone()),
                    )
                    .width(Length::Fill),
                );
            }

            if !part.uuid.is_empty() {
                menu_col = menu_col.push(
                    fav_item_btn(
                        tokens,
                        text(if is_auto {
                            "Disable Auto-Mount"
                        } else {
                            "Enable Auto-Mount"
                        })
                        .size(tokens.fs(12.0)),
                        is_auto,
                        UsbMsg::MenuToggleAutomount {
                            part: part.clone(),
                            enable: !is_auto,
                        },
                    )
                    .width(Length::Fill),
                );
            }

            let copy_target = if part.is_mounted() {
                part.mountpoint.clone()
            } else {
                part.dev_path.clone()
            };
            menu_col = menu_col
                .push(
                    fav_item_btn(
                        tokens,
                        text(if part.is_mounted() {
                            "Copy Mount Path"
                        } else {
                            "Copy Device Path"
                        })
                        .size(tokens.fs(12.0)),
                        false,
                        UsbMsg::MenuCopyPath(copy_target),
                    )
                    .width(Length::Fill),
                )
                .push(
                    destructive_btn(
                        tokens,
                        "Safely Eject (Power Off)",
                        UsbMsg::MenuSafeEject(part.clone()),
                    )
                    .width(Length::Fill),
                );

            let card = popover_card(tokens, menu_col, 232.0);
            let overlay = container(mouse_area(card))
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(alignment::Horizontal::Center)
                .align_y(alignment::Vertical::Center);

            return stack![base, dismiss, overlay].into();
        }

        base
    }

    fn subscription(&self, drawer_open: bool) -> Subscription<Self::Message> {
        if !drawer_open || !self.is_visible {
            return Subscription::none();
        }
        Subscription::run(usb_hotplug_stream)
    }

    fn shutdown(&mut self) {
        self.is_visible = false;
        self.row_menu = None;
        self.cancel_and_reset_tracker();
    }
}

impl UsbDrivesTab {
    fn view_drive_row<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        part: &'a UsbPartition,
        is_automount: bool,
    ) -> Element<'a, UsbMsg> {
        let is_mounted = part.is_mounted();
        let badge_text = match (is_automount, is_mounted) {
            (true, true) => "[AUTO] MOUNTED",
            (true, false) => "[AUTO]",
            (false, true) => "MOUNTED",
            (false, false) => "Mount",
        };
        let sub_text = if is_mounted {
            format!(
                "{} • {} • {}",
                part.size,
                part.fstype.to_uppercase(),
                part.mountpoint
            )
        } else {
            format!(
                "{} • {} • {}",
                part.size,
                part.fstype.to_uppercase(),
                part.dev_path
            )
        };

        let btn = fav_item_btn(
            tokens,
            row![
                icon_text(tokens, if is_mounted { "󱊟" } else { "󰋊" }, 15.0)
                    .color(if is_mounted {
                        tokens.accent2(1.0)
                    } else {
                        tokens.fg_muted()
                    }),
                column![
                    row![
                        text(part.display_name())
                            .size(tokens.fs(12.0))
                            .color(tokens.fg_main())
                            .width(Length::Fill),
                        score_badge(tokens, badge_text),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                    subnote(tokens, sub_text),
                ]
                .spacing(2)
                .width(Length::Fill),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            is_mounted,
            UsbMsg::RowLeftClicked(part.clone()),
        )
        .width(Length::Fill);

        mouse_area(btn)
            .on_right_press(UsbMsg::OpenRowMenu(part.clone()))
            .into()
    }
}

struct KillChildOnDrop(Option<Child>);

impl Drop for KillChildOnDrop {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Event-driven hotplug watcher using system D-Bus `org.freedesktop.UDisks2` signals
/// with `udevadm monitor` fallback. Killed cleanly when the subscription drops.
fn usb_hotplug_stream() -> impl iced::futures::Stream<Item = UsbMsg> {
    stream::channel(
        16,
        |mut output: iced::futures::channel::mpsc::Sender<UsbMsg>| async move {
            if let Ok(conn) = zbus::Connection::system().await {
                if let Ok(builder) = zbus::MatchRule::builder()
                    .msg_type(zbus::message::Type::Signal)
                    .sender("org.freedesktop.UDisks2")
                {
                    let rule = builder.build();
                    if let Ok(mut msg_stream) =
                        zbus::MessageStream::for_match_rule(rule, &conn, Some(32)).await
                    {
                        while let Some(msg_res) = msg_stream.next().await {
                            let Ok(msg) = msg_res else {
                                continue;
                            };
                            let hdr = msg.header();
                            let path = hdr.path().map(|p| p.as_str()).unwrap_or("");
                            let member = hdr.member().map(|m| m.as_str()).unwrap_or("");
                            if path.starts_with("/org/freedesktop/UDisks2") {
                                let event = match member {
                                    "InterfacesAdded" => Some(UsbMsg::HotplugEvent { added: true }),
                                    "InterfacesRemoved" | "PropertiesChanged" => {
                                        Some(UsbMsg::HotplugEvent { added: false })
                                    }
                                    _ => None,
                                };
                                if let Some(ev) = event {
                                    if output.send(ev).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                        return;
                    }
                }
            }

            if bin_exists("udevadm") {
                let (async_tx, mut async_rx) =
                    iced::futures::channel::mpsc::channel::<UsbMsg>(16);
                let mut cmd = Command::new("udevadm");
                cmd.args(["monitor", "--udev", "--subsystem-match=block"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null());
                if let Ok(mut child) = cmd.spawn() {
                    let stdout = child.stdout.take();
                    let _guard = KillChildOnDrop(Some(child));
                    if let Some(out) = stdout {
                        std::thread::spawn(move || {
                            let reader = BufReader::new(out);
                            let mut tx = async_tx;
                            for line in reader.lines().map_while(Result::ok) {
                                if !line.contains("UDEV") {
                                    continue;
                                }
                                if line.contains(" add ") {
                                    let _ = tx.try_send(UsbMsg::HotplugEvent { added: true });
                                } else if line.contains(" remove ") || line.contains(" change ") {
                                    let _ = tx.try_send(UsbMsg::HotplugEvent { added: false });
                                }
                            }
                        });
                        while let Some(ev) = async_rx.next().await {
                            if output.send(ev).await.is_err() {
                                break;
                            }
                        }
                        return;
                    }
                }
            }

            iced::futures::future::pending::<()>().await;
        },
    )
}

pub fn init() {
    let loaded = config::get()
        .layout
        .sidebar_items
        .iter()
        .any(|x| x == "usb");
    AUTOMOUNT_ENABLED.store(loaded, Ordering::Relaxed);
}

pub fn build() -> Box<dyn DynTabModule> {
    Box::new(UsbDrivesTab::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lsblk_usb_and_skips_internal_and_loop() {
        let sample = br#"{
            "blockdevices": [
                {
                    "name": "nvme0n1",
                    "path": "/dev/nvme0n1",
                    "type": "disk",
                    "tran": "nvme",
                    "rm": false,
                    "hotplug": false,
                    "model": "NVMe SSD",
                    "children": [
                        { "name": "nvme0n1p1", "path": "/dev/nvme0n1p1", "fstype": "ext4", "mountpoint": "/", "size": "500G", "uuid": "root-uuid" }
                    ]
                },
                {
                    "name": "loop0",
                    "path": "/dev/loop0",
                    "type": "loop",
                    "tran": null,
                    "rm": true,
                    "hotplug": true,
                    "fstype": "squashfs",
                    "size": "50M"
                },
                {
                    "name": "sda",
                    "path": "/dev/sda",
                    "type": "disk",
                    "tran": "usb",
                    "rm": true,
                    "hotplug": true,
                    "model": "SanDisk Extreme",
                    "children": [
                        { "name": "sda1", "path": "/dev/sda1", "label": "BACKUP", "uuid": "USB-1111", "size": "64G", "fstype": "ext4", "mountpoint": null },
                        { "name": "sda2", "path": "/dev/sda2", "label": "EFI", "uuid": "USB-2222", "size": "512M", "fstype": "vfat", "mountpoint": "/run/media/lily/EFI" },
                        { "name": "sda3", "path": "/dev/sda3", "fstype": "swap", "size": "2G", "uuid": "USB-3333" }
                    ]
                }
            ]
        }"#;

        let parts = parse_lsblk_json(sample);
        assert_eq!(parts.len(), 2);
        // Mounted partition sorts first
        assert_eq!(parts[0].dev_path, "/dev/sda2");
        assert!(parts[0].is_mounted());
        assert_eq!(parts[1].dev_path, "/dev/sda1");
        assert!(!parts[1].is_mounted());
    }

    #[test]
    fn clean_udisks_error_strips_dbus_prefix() {
        assert_eq!(
            clean_udisks_error("Error mounting /dev/sda1: GDBus.Error:org.freedesktop.UDisks2.Error.Failed: Device is busy"),
            "Device is busy"
        );
        assert_eq!(clean_udisks_error("   "), "Unknown udisksctl error");
    }

    #[test]
    fn subprocess_tracker_cancels_running_process_and_safe_eject() {
        let tracker = Arc::new(SubprocessTracker::new());
        let tracker_bg = Arc::clone(&tracker);
        let handle = std::thread::spawn(move || {
            run_tracked_command(&tracker_bg, "sh", &["-c", "sleep 10"])
        });

        // Wait until the child is registered, then cancel immediately
        for _ in 0..50 {
            if !tracker.active.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        tracker.cancel_all();

        let res = handle.join().unwrap();
        assert_eq!(res.unwrap_err(), "Cancelled");
        assert!(tracker.active.lock().unwrap().is_empty());

        // Safe eject immediately aborts when tracker is already cancelled
        let eject_res = safe_eject_drive("/dev/sdz", "Test USB", &tracker);
        assert_eq!(eject_res.unwrap_err(), "Cancelled");
    }
}
