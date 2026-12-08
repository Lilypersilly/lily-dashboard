#![allow(dead_code)]

//! PipeWire Filter-Chain 6-Band Equalizer & Per-App Sink Auto-Router.
//!
//! - Manages an opt-in PipeWire `libpipewire-module-filter-chain` virtual sink
//!   (`lily-eq-sink` -> `lily-eq-output`) using a tmpfs config file (`$XDG_RUNTIME_DIR`)
//!   with zero SSD wear, and updates biquad band gains live via `pw-cli set-param`.
//! - Runs an event-driven `pactl subscribe` watcher thread (0% idle CPU, spawned only
//!   when at least one enabled `AppAudioRoute` exists) to move matching streams
//!   automatically to their configured target sink.

use crate::core::config::{self, AppAudioRoute, EQ_BAND_FREQS};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

pub const EQ_SINK_NAME: &str = "lily-eq-sink";
pub const EQ_OUTPUT_NAME: &str = "lily-eq-output";

#[derive(Clone, Copy, Debug)]
pub struct EqPreset {
    pub key: &'static str,
    pub label: &'static str,
    pub gains_db: [f64; 6],
}

pub const BUILTIN_PRESETS: &[EqPreset] = &[
    EqPreset {
        key: "flat",
        label: "Flat",
        gains_db: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    },
    EqPreset {
        key: "bass_boost",
        label: "Bass Boost",
        gains_db: [6.0, 4.0, 0.5, -0.5, 0.0, 1.0],
    },
    EqPreset {
        key: "vocal",
        label: "Vocal",
        gains_db: [-2.0, -1.0, 2.5, 4.5, 3.0, 0.5],
    },
    EqPreset {
        key: "night_mode",
        label: "Night Mode",
        gains_db: [-4.5, -1.5, 1.5, 3.0, 1.0, -3.5],
    },
    EqPreset {
        key: "clarity",
        label: "Clarity",
        gains_db: [0.0, 0.0, 0.5, 2.0, 4.0, 5.5],
    },
    EqPreset {
        key: "v_shape",
        label: "V-Shape",
        gains_db: [5.0, 2.5, -2.0, -1.5, 2.5, 4.5],
    },
];

#[derive(Clone, Debug, Default)]
pub struct EqRuntimeStatus {
    pub running: bool,
    pub available: bool,
    pub node_id: Option<u32>,
    pub target_sink: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubscribeAction {
    New,
    Change,
    Remove,
}

#[derive(Default)]
struct EqManagerState {
    child: Option<Child>,
    node_id: Option<u32>,
    active_target: String,
}

#[derive(Default)]
struct RouterState {
    running: bool,
    child: Option<Arc<Mutex<Option<Child>>>>,
    handle: Option<JoinHandle<()>>,
}

static EQ_STATE: OnceLock<Mutex<EqManagerState>> = OnceLock::new();
static ROUTER_STATE: OnceLock<Mutex<RouterState>> = OnceLock::new();
static ROUTER_STOP: AtomicBool = AtomicBool::new(false);

fn eq_lock() -> &'static Mutex<EqManagerState> {
    EQ_STATE.get_or_init(|| Mutex::new(EqManagerState::default()))
}

fn router_lock() -> &'static Mutex<RouterState> {
    ROUTER_STATE.get_or_init(|| Mutex::new(RouterState::default()))
}

pub fn eq_tools_available() -> bool {
    config::bin_exists("pipewire") && config::bin_exists("pw-cli")
}

pub fn eq_conf_path() -> PathBuf {
    if let Ok(rt) = std::env::var("XDG_RUNTIME_DIR") {
        let p = PathBuf::from(rt.trim());
        if !rt.trim().is_empty() && p.is_dir() {
            return p.join("lily-dashboard-eq.conf");
        }
    }
    PathBuf::from("/tmp/lily-dashboard-eq.conf")
}

fn sanitize_spa_string(raw: &str) -> String {
    raw.chars()
        .filter(|&c| !matches!(c, '"' | '\\' | '\n' | '\r' | '{' | '}'))
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn render_filter_chain_conf(gains_db: &[f64; 6], target_sink: Option<&str>) -> String {
    let mut g = [0.0f64; 6];
    for (i, val) in gains_db.iter().enumerate() {
        g[i] = if val.is_finite() {
            val.clamp(-12.0, 12.0)
        } else {
            0.0
        };
    }

    let safe_target = target_sink
        .map(sanitize_spa_string)
        .filter(|s| !s.is_empty() && s != EQ_SINK_NAME);

    let target_line = if let Some(t) = safe_target {
        format!("                target.object    = \"{}\"\n", t)
    } else {
        String::new()
    };

    format!(
        r#"# Lily Dashboard PipeWire 6-band Parametric Equalizer (ephemeral tmpfs config)
context.properties = {{
    log.level = 0
}}

context.spa-libs = {{
    audio.convert.* = audioconvert/libspa-audioconvert
    support.*       = support/libspa-support
}}

context.modules = [
    {{ name = libpipewire-module-rt
        flags = [ ifexists nofail ]
    }}
    {{ name = libpipewire-module-protocol-native }}
    {{ name = libpipewire-module-client-node }}
    {{ name = libpipewire-module-adapter }}
    {{ name = libpipewire-module-filter-chain
        args = {{
            node.description = "Lily Equalizer Sink"
            media.name       = "Lily Equalizer Sink"
            filter.graph = {{
                nodes = [
                    {{
                        type  = builtin
                        name  = eq_band_1
                        label = bq_lowshelf
                        control = {{ "Freq" = {f0:.1} "Q" = 0.707 "Gain" = {g0:.2} }}
                    }}
                    {{
                        type  = builtin
                        name  = eq_band_2
                        label = bq_peaking
                        control = {{ "Freq" = {f1:.1} "Q" = 1.0 "Gain" = {g1:.2} }}
                    }}
                    {{
                        type  = builtin
                        name  = eq_band_3
                        label = bq_peaking
                        control = {{ "Freq" = {f2:.1} "Q" = 1.0 "Gain" = {g2:.2} }}
                    }}
                    {{
                        type  = builtin
                        name  = eq_band_4
                        label = bq_peaking
                        control = {{ "Freq" = {f3:.1} "Q" = 1.0 "Gain" = {g3:.2} }}
                    }}
                    {{
                        type  = builtin
                        name  = eq_band_5
                        label = bq_peaking
                        control = {{ "Freq" = {f4:.1} "Q" = 1.0 "Gain" = {g4:.2} }}
                    }}
                    {{
                        type  = builtin
                        name  = eq_band_6
                        label = bq_highshelf
                        control = {{ "Freq" = {f5:.1} "Q" = 0.707 "Gain" = {g5:.2} }}
                    }}
                ]
                links = [
                    {{ output = "eq_band_1:Out" input = "eq_band_2:In" }}
                    {{ output = "eq_band_2:Out" input = "eq_band_3:In" }}
                    {{ output = "eq_band_3:Out" input = "eq_band_4:In" }}
                    {{ output = "eq_band_4:Out" input = "eq_band_5:In" }}
                    {{ output = "eq_band_5:Out" input = "eq_band_6:In" }}
                ]
            }}
            audio.channels = 2
            audio.position = [ FL FR ]
            capture.props = {{
                node.name        = "{eq_sink}"
                node.description = "Lily Equalizer Sink"
                media.class      = Audio/Sink
            }}
            playback.props = {{
                node.name        = "{eq_out}"
                node.description = "Lily Equalizer Output"
                node.passive     = true
{target_line}            }}
        }}
    }}
]
"#,
        f0 = EQ_BAND_FREQS[0],
        f1 = EQ_BAND_FREQS[1],
        f2 = EQ_BAND_FREQS[2],
        f3 = EQ_BAND_FREQS[3],
        f4 = EQ_BAND_FREQS[4],
        f5 = EQ_BAND_FREQS[5],
        g0 = g[0],
        g1 = g[1],
        g2 = g[2],
        g3 = g[3],
        g4 = g[4],
        g5 = g[5],
        eq_sink = EQ_SINK_NAME,
        eq_out = EQ_OUTPUT_NAME,
        target_line = target_line,
    )
}

pub fn format_pw_eq_props(gains_db: &[f64; 6]) -> String {
    let mut parts = Vec::with_capacity(6);
    for (idx, val) in gains_db.iter().enumerate() {
        let clamped = if val.is_finite() {
            val.clamp(-12.0, 12.0)
        } else {
            0.0
        };
        parts.push(format!("\"eq_band_{}:Gain\" {:.2}", idx + 1, clamped));
    }
    format!("{{ params = [ {} ] }}", parts.join(" "))
}

pub fn parse_pw_dump_eq_node_id(json_bytes: &[u8]) -> Option<u32> {
    let Ok(arr) = serde_json::from_slice::<Vec<Value>>(json_bytes) else {
        return None;
    };
    for obj in arr {
        let ty = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if ty != "PipeWire:Interface:Node" {
            continue;
        }
        let node_name = obj
            .get("info")
            .and_then(|i| i.get("props"))
            .and_then(|p| p.get("node.name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if node_name == EQ_SINK_NAME {
            if let Some(id) = obj.get("id").and_then(|v| v.as_u64()) {
                return u32::try_from(id).ok();
            }
        }
    }
    None
}

fn lookup_eq_node_id() -> Option<u32> {
    let out = Command::new("pw-dump").output().ok()?;
    if !out.status.success() {
        return None;
    }
    parse_pw_dump_eq_node_id(&out.stdout)
}

fn list_sink_names() -> Vec<String> {
    let Ok(out) = Command::new("pactl")
        .args(["-f", "json", "list", "sinks"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let Ok(arr) = serde_json::from_slice::<Vec<Value>>(&out.stdout) else {
        return Vec::new();
    };
    arr.into_iter()
        .filter_map(|item| {
            item.get("name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty())
        })
        .collect()
}

fn get_default_sink_name() -> String {
    Command::new("pactl")
        .arg("get-default-sink")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn pick_physical_target_sink(preferred: &str) -> Option<String> {
    let sinks = list_sink_names();
    let pref = preferred.trim();
    if !pref.is_empty() && pref != EQ_SINK_NAME && sinks.iter().any(|s| s == pref) {
        return Some(pref.to_string());
    }
    let def = get_default_sink_name();
    if !def.is_empty() && def != EQ_SINK_NAME && sinks.iter().any(|s| s == &def) {
        return Some(def);
    }
    sinks.into_iter().find(|s| s != EQ_SINK_NAME)
}

fn move_unpinned_streams_to(target_sink: &str, only_from_sink: Option<&str>) {
    let sinks_out = Command::new("pactl")
        .args(["-f", "json", "list", "sinks"])
        .output()
        .ok();
    let mut sink_idx_by_name = std::collections::HashMap::new();
    if let Some(o) = sinks_out {
        if let Ok(arr) = serde_json::from_slice::<Vec<Value>>(&o.stdout) {
            for item in arr {
                if let (Some(idx), Some(name)) = (
                    item.get("index").and_then(|v| v.as_u64()),
                    item.get("name").and_then(|v| v.as_str()),
                ) {
                    sink_idx_by_name.insert(name.to_string(), idx);
                }
            }
        }
    }

    let only_from_idx = only_from_sink.and_then(|n| sink_idx_by_name.get(n).copied());
    let routes = config::get().audio.app_routes;

    let Ok(out) = Command::new("pactl")
        .args(["-f", "json", "list", "sink-inputs"])
        .output()
    else {
        return;
    };
    let Ok(arr) = serde_json::from_slice::<Vec<Value>>(&out.stdout) else {
        return;
    };

    for item in arr {
        let Some(id) = item.get("index").and_then(|v| v.as_u64()) else {
            continue;
        };
        let sink_idx = item.get("sink").and_then(|v| v.as_u64());
        if let Some(req_from) = only_from_idx {
            if sink_idx != Some(req_from) {
                continue;
            }
        }
        let props = item.get("properties");
        let node_name = props
            .and_then(|p| p.get("node.name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if node_name == EQ_OUTPUT_NAME {
            continue;
        }
        let app_binary = props
            .and_then(|p| p.get("application.process.binary"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let app_name = props
            .and_then(|p| p.get("application.name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if find_matching_route(&routes, app_binary, app_name).is_some() {
            continue;
        }
        let _ = Command::new("pactl")
            .args(["move-sink-input", &id.to_string(), target_sink])
            .status();
    }
}

fn is_eq_running_locked(st: &mut EqManagerState) -> bool {
    if let Some(child) = st.child.as_mut() {
        match child.try_wait() {
            Ok(None) => return true,
            Ok(Some(_)) | Err(_) => {
                st.child = None;
                st.node_id = None;
            }
        }
    }
    false
}

fn start_eq_process_internal() -> Result<(), String> {
    if !eq_tools_available() {
        return Err("PipeWire (`pipewire` / `pw-cli`) not found in PATH.".to_string());
    }

    let cfg = config::get().audio.eq;
    let target = pick_physical_target_sink(&cfg.target_sink);
    let conf_text = render_filter_chain_conf(&cfg.gains_db, target.as_deref());
    let conf_path = eq_conf_path();
    fs::write(&conf_path, conf_text)
        .map_err(|e| format!("Failed to write {}: {}", conf_path.display(), e))?;

    {
        let mut st = eq_lock().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut old) = st.child.take() {
            let _ = old.kill();
            let _ = old.wait();
        }
        st.node_id = None;
        st.active_target = target.clone().unwrap_or_default();

        let child = Command::new("pipewire")
            .arg("-c")
            .arg(&conf_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Failed to launch pipewire filter-chain: {}", e))?;
        st.child = Some(child);
    }

    // Wait briefly for `lily-eq-sink` node registration in PipeWire, cache node ID, and activate sink.
    for _ in 0..20 {
        if let Some(nid) = lookup_eq_node_id() {
            let still_running = {
                let mut st = eq_lock().lock().unwrap_or_else(|e| e.into_inner());
                let alive = is_eq_running_locked(&mut st);
                if alive {
                    st.node_id = Some(nid);
                }
                alive
            };
            if still_running {
                let _ = Command::new("pactl")
                    .args(["set-default-sink", EQ_SINK_NAME])
                    .status();
                move_unpinned_streams_to(EQ_SINK_NAME, None);
                let latest = config::get().audio.eq.gains_db;
                let _ = apply_eq_gains_live(latest);
                return Ok(());
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    Ok(())
}

fn stop_eq_process_internal() {
    let fallback_target = {
        let mut st = eq_lock().lock().unwrap_or_else(|e| e.into_inner());
        let saved = config::get().audio.eq.target_sink;
        let cand = if !saved.trim().is_empty() && saved != EQ_SINK_NAME {
            Some(saved)
        } else if !st.active_target.is_empty() && st.active_target != EQ_SINK_NAME {
            Some(st.active_target.clone())
        } else {
            pick_physical_target_sink("")
        };
        if let Some(mut child) = st.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        st.node_id = None;
        st.active_target.clear();
        cand
    };

    if let Some(target) = fallback_target {
        if get_default_sink_name() == EQ_SINK_NAME {
            let _ = Command::new("pactl")
                .args(["set-default-sink", &target])
                .status();
        }
        move_unpinned_streams_to(&target, Some(EQ_SINK_NAME));
    }

    let conf_path = eq_conf_path();
    let _ = fs::remove_file(conf_path);
}

pub fn init() {
    let cfg = config::get().audio;
    if cfg.eq.enabled {
        std::thread::Builder::new()
            .name("lily-eq-init".to_string())
            .spawn(|| {
                let _ = start_eq_process_internal();
            })
            .ok();
    }
    ensure_router_synced();
}

pub fn shutdown() {
    stop_router();
    stop_eq_process_internal();
}

pub fn set_eq_enabled(enabled: bool) -> Result<(), String> {
    if enabled && !eq_tools_available() {
        return Err("PipeWire (`pipewire` / `pw-cli`) is not available.".to_string());
    }
    config::update(|c| {
        c.audio.eq.enabled = enabled;
    });
    if enabled {
        start_eq_process_internal()
    } else {
        stop_eq_process_internal();
        Ok(())
    }
}

pub fn set_eq_target_sink(sink_name: &str) -> Result<(), String> {
    let trimmed = sink_name.trim();
    if trimmed.is_empty() || trimmed == EQ_SINK_NAME {
        return Err("Target sink must be a physical non-EQ output device.".to_string());
    }
    let cfg = config::update(|c| {
        c.audio.eq.target_sink = trimmed.to_string();
    });
    if cfg.audio.eq.enabled {
        stop_eq_process_internal();
        start_eq_process_internal()?;
    }
    Ok(())
}

pub fn apply_eq_gains_live(gains_db: [f64; 6]) -> Result<(), String> {
    let (running, cached_id) = {
        let mut st = eq_lock().lock().unwrap_or_else(|e| e.into_inner());
        let run = is_eq_running_locked(&mut st);
        (run, st.node_id)
    };
    if !running {
        return Ok(());
    }
    let mut node_id = cached_id.or_else(lookup_eq_node_id);
    let Some(nid) = node_id else {
        return Err("EQ node not registered in PipeWire yet.".to_string());
    };

    let payload = format_pw_eq_props(&gains_db);
    let ok = Command::new("pw-cli")
        .args(["set-param", &nid.to_string(), "Props", &payload])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if ok {
        let mut st = eq_lock().lock().unwrap_or_else(|e| e.into_inner());
        st.node_id = Some(nid);
        return Ok(());
    }

    node_id = lookup_eq_node_id();
    if let Some(fresh_id) = node_id {
        let retry_ok = Command::new("pw-cli")
            .args(["set-param", &fresh_id.to_string(), "Props", &payload])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if retry_ok {
            let mut st = eq_lock().lock().unwrap_or_else(|e| e.into_inner());
            st.node_id = Some(fresh_id);
            return Ok(());
        }
    }

    Err("Failed to update PipeWire EQ parameters via pw-cli.".to_string())
}

pub fn eq_runtime_status() -> EqRuntimeStatus {
    let mut st = eq_lock().lock().unwrap_or_else(|e| e.into_inner());
    let running = is_eq_running_locked(&mut st);
    let target = if !st.active_target.is_empty() {
        st.active_target.clone()
    } else {
        config::get().audio.eq.target_sink
    };
    EqRuntimeStatus {
        running,
        available: eq_tools_available(),
        node_id: st.node_id,
        target_sink: target,
    }
}

// ==========================================
// PER-APP SINK AUTO-ROUTER (`pactl subscribe`)
// ==========================================

pub fn normalize_app_binary(raw: &str) -> String {
    let trimmed = raw.trim();
    let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
    base.trim().to_lowercase()
}

pub fn find_matching_route(
    routes: &[AppAudioRoute],
    app_binary: &str,
    app_name: &str,
) -> Option<AppAudioRoute> {
    let bin_norm = normalize_app_binary(app_binary);
    let name_norm = app_name.trim().to_lowercase();

    if !bin_norm.is_empty() {
        if let Some(r) = routes.iter().find(|r| {
            r.enabled
                && !r.target_sink.trim().is_empty()
                && normalize_app_binary(&r.app_binary) == bin_norm
        }) {
            return Some(r.clone());
        }
    }
    if !name_norm.is_empty() {
        if let Some(r) = routes.iter().find(|r| {
            r.enabled
                && !r.target_sink.trim().is_empty()
                && normalize_app_binary(&r.app_binary) == name_norm
        }) {
            return Some(r.clone());
        }
    }
    None
}

pub fn parse_pactl_subscribe_sink_input(line: &str) -> Option<(SubscribeAction, u64)> {
    let lower = line.trim().to_ascii_lowercase();
    let idx_marker = lower.find("on sink-input #")?;
    let id_part = lower[idx_marker + "on sink-input #".len()..].trim();
    let digits: String = id_part.chars().take_while(|c| c.is_ascii_digit()).collect();
    let id = digits.parse::<u64>().ok()?;

    let action = if lower.contains("'new'") {
        SubscribeAction::New
    } else if lower.contains("'change'") {
        SubscribeAction::Change
    } else if lower.contains("'remove'") {
        SubscribeAction::Remove
    } else {
        return None;
    };

    Some((action, id))
}

fn route_stream_by_id(id: u64, routed_streams: &mut HashSet<u64>) {
    let routes = config::get().audio.app_routes;
    if !routes.iter().any(|r| r.enabled) {
        return;
    }

    let sinks = list_sink_names();
    let Ok(sinks_out) = Command::new("pactl")
        .args(["-f", "json", "list", "sinks"])
        .output()
    else {
        return;
    };
    let mut sink_idx_by_name = std::collections::HashMap::new();
    if let Ok(arr) = serde_json::from_slice::<Vec<Value>>(&sinks_out.stdout) {
        for item in arr {
            if let (Some(idx), Some(name)) = (
                item.get("index").and_then(|v| v.as_u64()),
                item.get("name").and_then(|v| v.as_str()),
            ) {
                sink_idx_by_name.insert(name.to_string(), idx);
            }
        }
    }

    let Ok(out) = Command::new("pactl")
        .args(["-f", "json", "list", "sink-inputs"])
        .output()
    else {
        return;
    };
    let Ok(arr) = serde_json::from_slice::<Vec<Value>>(&out.stdout) else {
        return;
    };

    for item in arr {
        if item.get("index").and_then(|v| v.as_u64()) != Some(id) {
            continue;
        }
        let props = item.get("properties");
        let node_name = props
            .and_then(|p| p.get("node.name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if node_name == EQ_OUTPUT_NAME {
            return;
        }
        let app_binary = props
            .and_then(|p| p.get("application.process.binary"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let app_name = props
            .and_then(|p| p.get("application.name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let Some(rule) = find_matching_route(&routes, app_binary, app_name) else {
            return;
        };
        if !sinks.iter().any(|s| s == &rule.target_sink) {
            return;
        }
        let cur_sink_idx = item.get("sink").and_then(|v| v.as_u64());
        let target_idx = sink_idx_by_name.get(&rule.target_sink).copied();
        if cur_sink_idx.is_some() && cur_sink_idx == target_idx {
            routed_streams.insert(id);
            return;
        }
        let ok = Command::new("pactl")
            .args(["move-sink-input", &id.to_string(), &rule.target_sink])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            routed_streams.insert(id);
        }
        return;
    }
}

pub fn apply_all_routes_now() -> usize {
    let routes = config::get().audio.app_routes;
    if !routes.iter().any(|r| r.enabled) {
        return 0;
    }
    let Ok(sinks_out) = Command::new("pactl")
        .args(["-f", "json", "list", "sinks"])
        .output()
    else {
        return 0;
    };
    let mut sink_idx_by_name = std::collections::HashMap::new();
    if let Ok(arr) = serde_json::from_slice::<Vec<Value>>(&sinks_out.stdout) {
        for item in arr {
            if let (Some(idx), Some(name)) = (
                item.get("index").and_then(|v| v.as_u64()),
                item.get("name").and_then(|v| v.as_str()),
            ) {
                sink_idx_by_name.insert(name.to_string(), idx);
            }
        }
    }

    let Ok(out) = Command::new("pactl")
        .args(["-f", "json", "list", "sink-inputs"])
        .output()
    else {
        return 0;
    };
    let Ok(arr) = serde_json::from_slice::<Vec<Value>>(&out.stdout) else {
        return 0;
    };

    let mut moved = 0usize;
    for item in arr {
        let Some(id) = item.get("index").and_then(|v| v.as_u64()) else {
            continue;
        };
        let props = item.get("properties");
        let node_name = props
            .and_then(|p| p.get("node.name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if node_name == EQ_OUTPUT_NAME {
            continue;
        }
        let app_binary = props
            .and_then(|p| p.get("application.process.binary"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let app_name = props
            .and_then(|p| p.get("application.name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let Some(rule) = find_matching_route(&routes, app_binary, app_name) else {
            continue;
        };
        let Some(&target_idx) = sink_idx_by_name.get(&rule.target_sink) else {
            continue;
        };
        let cur_sink_idx = item.get("sink").and_then(|v| v.as_u64());
        if cur_sink_idx == Some(target_idx) {
            continue;
        }
        let ok = Command::new("pactl")
            .args(["move-sink-input", &id.to_string(), &rule.target_sink])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            moved += 1;
        }
    }
    moved
}

fn router_loop() {
    let mut routed_streams: HashSet<u64> = HashSet::new();
    while !ROUTER_STOP.load(Ordering::Acquire) {
        if !config::get().audio.app_routes.iter().any(|r| r.enabled) {
            break;
        }
        let Ok(mut child) = Command::new("pactl")
            .arg("subscribe")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            std::thread::sleep(Duration::from_secs(2));
            continue;
        };

        let stdout = child.stdout.take();
        let child_slot = Arc::new(Mutex::new(Some(child)));
        {
            let mut st = router_lock().lock().unwrap_or_else(|e| e.into_inner());
            st.child = Some(Arc::clone(&child_slot));
        }

        if let Some(stdout) = stdout {
            let reader = BufReader::new(stdout);
            for line_res in reader.lines() {
                if ROUTER_STOP.load(Ordering::Acquire) {
                    break;
                }
                let Ok(line) = line_res else {
                    break;
                };
                if let Some((action, id)) = parse_pactl_subscribe_sink_input(&line) {
                    match action {
                        SubscribeAction::New => {
                            routed_streams.remove(&id);
                            route_stream_by_id(id, &mut routed_streams);
                        }
                        SubscribeAction::Change => {
                            if !routed_streams.contains(&id) {
                                route_stream_by_id(id, &mut routed_streams);
                            }
                        }
                        SubscribeAction::Remove => {
                            routed_streams.remove(&id);
                        }
                    }
                }
            }
        }

        {
            let mut st = router_lock().lock().unwrap_or_else(|e| e.into_inner());
            st.child = None;
        }
        if let Ok(mut guard) = child_slot.lock() {
            if let Some(mut c) = guard.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }

        if ROUTER_STOP.load(Ordering::Acquire) {
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
    }

    let mut st = router_lock().lock().unwrap_or_else(|e| e.into_inner());
    st.running = false;
    st.child = None;
}

pub fn ensure_router_synced() {
    let has_enabled = config::get().audio.app_routes.iter().any(|r| r.enabled);
    if !has_enabled {
        stop_router();
        return;
    }
    if !config::bin_exists("pactl") {
        return;
    }
    let mut st = router_lock().lock().unwrap_or_else(|e| e.into_inner());
    if st.running {
        return;
    }
    ROUTER_STOP.store(false, Ordering::Release);
    st.running = true;
    st.handle = std::thread::Builder::new()
        .name("lily-audio-router".to_string())
        .spawn(router_loop)
        .ok();
    if st.handle.is_none() {
        st.running = false;
    }
}

pub fn stop_router() {
    ROUTER_STOP.store(true, Ordering::Release);
    let (child_slot, handle) = {
        let mut st = router_lock().lock().unwrap_or_else(|e| e.into_inner());
        st.running = false;
        (st.child.take(), st.handle.take())
    };
    if let Some(slot) = child_slot {
        if let Ok(mut guard) = slot.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
    if let Some(h) = handle {
        let _ = h.join();
    }
}

pub fn upsert_app_route(app_binary: &str, target_sink: &str, target_label: &str) {
    let bin = normalize_app_binary(app_binary);
    let sink = target_sink.trim().to_string();
    if bin.is_empty() || sink.is_empty() {
        return;
    }
    let label = if target_label.trim().is_empty() {
        sink.clone()
    } else {
        target_label.trim().to_string()
    };

    config::update(|c| {
        if let Some(existing) = c
            .audio
            .app_routes
            .iter_mut()
            .find(|r| normalize_app_binary(&r.app_binary) == bin)
        {
            existing.app_binary = bin.clone();
            existing.target_sink = sink.clone();
            existing.target_label = label.clone();
            existing.enabled = true;
        } else {
            c.audio.app_routes.push(AppAudioRoute {
                app_binary: bin.clone(),
                target_sink: sink.clone(),
                target_label: label.clone(),
                enabled: true,
            });
        }
    });

    ensure_router_synced();
    std::thread::spawn(|| {
        let _ = apply_all_routes_now();
    });
}

pub fn remove_app_route(app_binary: &str) {
    let bin = normalize_app_binary(app_binary);
    config::update(|c| {
        c.audio
            .app_routes
            .retain(|r| normalize_app_binary(&r.app_binary) != bin);
    });
    ensure_router_synced();
}

pub fn toggle_app_route(app_binary: &str, enabled: bool) {
    let bin = normalize_app_binary(app_binary);
    config::update(|c| {
        if let Some(r) = c
            .audio
            .app_routes
            .iter_mut()
            .find(|r| normalize_app_binary(&r.app_binary) == bin)
        {
            r.enabled = enabled;
        }
    });
    ensure_router_synced();
    if enabled {
        std::thread::spawn(|| {
            let _ = apply_all_routes_now();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_filter_chain_conf_and_blocks_self_loop() {
        let gains = [6.0, 2.0, 0.0, -3.5, 4.0, 15.0];
        let conf_loop = render_filter_chain_conf(&gains, Some(EQ_SINK_NAME));
        assert!(conf_loop.contains("node.name        = \"lily-eq-sink\""));
        assert!(conf_loop.contains("node.name        = \"lily-eq-output\""));
        assert!(!conf_loop.contains("target.object"));
        assert!(conf_loop.contains("\"Gain\" = 12.00"));

        let conf_target =
            render_filter_chain_conf(&gains, Some("alsa_output.pci-0000_00_1f.3.analog-stereo"));
        assert!(conf_target
            .contains("target.object    = \"alsa_output.pci-0000_00_1f.3.analog-stereo\""));
    }

    #[test]
    fn formats_pw_eq_props_with_clamped_gains() {
        let props = format_pw_eq_props(&[15.0, -18.0, 0.0, 2.5, f64::NAN, -3.25]);
        assert_eq!(
            props,
            "{ params = [ \"eq_band_1:Gain\" 12.00 \"eq_band_2:Gain\" -12.00 \"eq_band_3:Gain\" 0.00 \"eq_band_4:Gain\" 2.50 \"eq_band_5:Gain\" 0.00 \"eq_band_6:Gain\" -3.25 ] }"
        );
    }

    #[test]
    fn parses_pw_dump_node_id() {
        let dump = br#"[
            { "id": 12, "type": "PipeWire:Interface:Client" },
            {
                "id": 77,
                "type": "PipeWire:Interface:Node",
                "info": { "props": { "node.name": "alsa_output.default" } }
            },
            {
                "id": 143,
                "type": "PipeWire:Interface:Node",
                "info": { "props": { "node.name": "lily-eq-sink" } }
            }
        ]"#;
        assert_eq!(parse_pw_dump_eq_node_id(dump), Some(143));
        assert_eq!(parse_pw_dump_eq_node_id(b"[]"), None);
    }

    #[test]
    fn parses_pactl_subscribe_sink_input_events() {
        assert_eq!(
            parse_pactl_subscribe_sink_input("Event 'new' on sink-input #42"),
            Some((SubscribeAction::New, 42))
        );
        assert_eq!(
            parse_pactl_subscribe_sink_input("Event 'change' on sink-input #109"),
            Some((SubscribeAction::Change, 109))
        );
        assert_eq!(
            parse_pactl_subscribe_sink_input("Event 'remove' on sink-input #7"),
            Some((SubscribeAction::Remove, 7))
        );
        assert_eq!(
            parse_pactl_subscribe_sink_input("Event 'change' on sink #3"),
            None
        );
    }

    #[test]
    fn matches_app_routes_case_insensitively_and_skips_disabled() {
        let routes = vec![
            AppAudioRoute {
                app_binary: "firefox".into(),
                target_sink: "sink.headphones".into(),
                target_label: "Headphones".into(),
                enabled: false,
            },
            AppAudioRoute {
                app_binary: "Discord".into(),
                target_sink: "sink.chat".into(),
                target_label: "Chat".into(),
                enabled: true,
            },
        ];

        assert!(find_matching_route(&routes, "/usr/lib/firefox/firefox", "Firefox").is_none());
        let matched = find_matching_route(&routes, "/usr/bin/discord", "Discord").unwrap();
        assert_eq!(matched.target_sink, "sink.chat");
    }
}
