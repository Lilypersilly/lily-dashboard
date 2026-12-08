#![allow(dead_code)]
//! Modular drop-in loader, SHA-256 trust verifier, `Cargo.toml` Dashpendencies merger,
//! `src/modules_gen.rs` code generator, and Reload Dashboard build-and-exec pipeline.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::core::config::{self, AppConfig};
use crate::core::dbus::RELOAD_ENV_VAR;
use crate::core::storage::write_atomic;
use crate::core::{lily_config_dir, sha256_hex, xdg_data_dir};

pub const CONFIRM_PHRASE: &str = "I am not an idiot.";
pub const CONFIRM_PHRASE_PERMANENT: &str = "I am not an idiot. I am smart!";
pub const RELOAD_LOG_PATH: &str = "/tmp/lily-reload.log";
pub const DEFAULT_FALLBACK_PEAK_RSS_KIB: u64 = 1_536 * 1024;
pub const MIN_CACHEABLE_PEAK_RSS_KIB: u64 = 16 * 1024;
pub const INITIAL_BUILD_PROGRESS: f32 = 0.04;
pub const MAX_COMPILING_PROGRESS: f32 = 0.96;
const TRUST_ALL_KEY: &str = "__trust_all__";
const DEP_START: &str = "# --- BEGIN MODULE DEPENDENCIES (managed by lily-dashboard) ---";
const DEP_END: &str = "# --- END MODULE DEPENDENCIES ---";

/// Core dependencies already present in Cargo.toml that modules must not duplicate.
const CORE_CRATES: &[&str] = &[
    "iced",
    "iced_exwlshell",
    "bytemuck",
    "serde",
    "serde_json",
    "notify",
    "souvlaki",
    "zbus",
    "naga",
];

/// Built-in SHA-256 safe list for official authored modules shipped with `lily-iced-spike`.
/// Recompute whenever any official module under `modules/` changes.
pub const OFFICIAL_MODULE_HASHES: &[(&str, &str)] = &[
    (
        "calendar.rs",
        "b6a34b898e96edf03ba860f00cd969a1d31d4799a7f90329d2a01c92a0265bab",
    ),
    (
        "clipboard.rs",
        "b4121024d899ba09d45f5c0da11235efa95f0e58074c3e46678359b77e71fd6d",
    ),
    (
        "drive.rs",
        "62a736b929ca25d5684691f57ff65ab07fe104afe8ac43ef444e57d01baf0af5",
    ),
    (
        "favorites.rs",
        "ebb3e32cfe2f3b5efc0a2f6816c3479220fa66ed92e612594a17c6947a386bf2",
    ),
    (
        "launcher.rs",
        "9fcb9721f39b1a258948e0747fb4826bfa26b14fda6e4a22cbccdf990ed8bb42",
    ),
    (
        "locker.rs",
        "cfbd146ffda4a745cb52dfe17c827bcac6a89f394186ce874e2d757619f26dd6",
    ),
    (
        "music.rs",
        "3e922859b187a1fb1bab40dad321f0e5112bc0f32abf1851d66f9b54e19636a3",
    ),
    (
        "passwords.rs",
        "35720337be5090ac7c849b2256e9000189ffcc2d6d93498a50e04de764f1dd48",
    ),
    (
        "plans.rs",
        "6aac746d02bd9b40ba1a2a60d5efa038b4530eeb7705cd71062c2c55851b5332",
    ),
    (
        "scicalc.rs",
        "d51f3a5066fd94f276d6f22330825262ec20f0508722da3563e2e97809ae54b1",
    ),
    (
        "services.rs",
        "b72267ba9c24128e69c660161e0560514171e52f19d9aa68c421b0441e4def4a",
    ),
    (
        "system/mod.rs",
        "a8dc647de5488d2d0b6201b2127b03b2f4bc919f53415c4cfe48f78a3f6ab221",
    ),
    (
        "tasks.rs",
        "6643eeec3d17f4a352ccef5d113387463d322783bcb777369ae6e674e6a2d82b",
    ),
    (
        "timers.rs",
        "0f844ece106754035183114c36867f36185ae0215585253c14b4261bef2c4bbe",
    ),
    (
        "usb_drives.rs",
        "289c85e2d40a3ddad341d3c1ac95033b7508b169d780b4f125e55fe15209f644",
    ),
];

#[derive(Clone, Debug)]
pub struct ScannedModule {
    pub file_name: String,
    pub mod_ident: String,
    pub id: String,
    pub title: String,
    pub icon: String,
    pub lifecycle: String,
    pub kind: String,
    pub is_headless: bool,
    pub has_system_tab: bool,
    pub system_tab_title: String,
    pub has_build_system_tab: bool,
    pub has_sibling_system_tab: bool,
    pub has_search: bool,
    pub has_init: bool,
    pub dashpendencies: Vec<(String, String)>,
    pub sha256: String,
    pub is_official: bool,
    pub is_trusted: bool,
}

#[derive(Clone, Debug)]
pub struct ModuleScanResult {
    pub modules: Vec<ScannedModule>,
    pub untrusted: Vec<ScannedModule>,
}

#[derive(Clone, Debug)]
pub struct SyncBackup {
    cargo_toml: String,
    cargo_lock: Option<String>,
    modules_gen_rs: Option<String>,
}

pub fn trusted_file_path() -> PathBuf {
    let dir = lily_config_dir();
    let _ = fs::create_dir_all(&dir);
    dir.join("trusted_modules.json")
}

pub fn load_trusted_hashes() -> HashMap<String, String> {
    load_trusted_hashes_from(&trusted_file_path())
}

pub fn load_trusted_hashes_from(path: &Path) -> HashMap<String, String> {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn trust_modules(mods: &[ScannedModule]) {
    trust_modules_at(&trusted_file_path(), mods);
}

pub fn trust_modules_at(path: &Path, mods: &[ScannedModule]) {
    let mut map = load_trusted_hashes_from(path);
    for m in mods {
        map.insert(m.file_name.clone(), m.sha256.clone());
    }
    if let Ok(json) = serde_json::to_vec_pretty(&map) {
        write_atomic(path, &json, true);
    }
}

pub fn trust_all_permanently() {
    trust_all_permanently_at(&trusted_file_path());
}

pub fn trust_all_permanently_at(path: &Path) {
    let mut map = load_trusted_hashes_from(path);
    map.insert(TRUST_ALL_KEY.to_string(), "true".to_string());
    if let Ok(json) = serde_json::to_vec_pretty(&map) {
        write_atomic(path, &json, true);
    }
}

fn collect_rs_files_sorted(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect_rs_files_sorted(root, &path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
    Ok(())
}

pub fn hash_module_dir(dir: &Path) -> std::io::Result<String> {
    let mut files = Vec::new();
    collect_rs_files_sorted(dir, dir, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut combined = Vec::new();
    for (rel, full_path) in files {
        let bytes = fs::read(&full_path)?;
        combined.extend_from_slice(rel.as_bytes());
        combined.push(0);
        combined.extend_from_slice(&bytes);
        combined.push(0);
    }
    Ok(sha256_hex(&combined))
}

fn sanitize_ident(stem: &str) -> String {
    let mut out = String::new();
    for (i, c) in stem.chars().enumerate() {
        let ch = if c.is_ascii_alphanumeric() || c == '_' {
            c.to_ascii_lowercase()
        } else {
            '_'
        };
        if i == 0 && ch.is_ascii_digit() {
            out.push('_');
        }
        out.push(ch);
    }
    if out.is_empty() {
        "custom_mod".to_string()
    } else {
        out
    }
}

fn title_case(stem: &str) -> String {
    stem.split(|c| c == '_' || c == '-')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parses a `// Dashpendencies: ...` line into `(crate_name, toml_value)` pairs.
/// Supports:
/// - `reqwest = "0.12", chrono = "0.4"`
/// - `souvlaki = { version = "0.7", default-features = false, features = ["use_zbus"] }`
/// - Shorthand: `notify 6.1` -> `("notify", "\"6.1\"")`
pub fn parse_dashpendencies_line(raw: &str) -> Vec<(String, String)> {
    let mut items = Vec::new();
    let mut depth = 0i32;
    let mut in_quotes = false;
    let mut escaped = false;
    let mut start = 0usize;
    let bytes = raw.as_bytes();
    for i in 0..=bytes.len() {
        let at_end = i == bytes.len();
        if !at_end {
            let b = bytes[i];
            if escaped {
                escaped = false;
            } else if in_quotes {
                if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_quotes = false;
                }
            } else {
                match b {
                    b'"' => in_quotes = true,
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => depth = (depth - 1).max(0),
                    _ => {}
                }
            }
        }
        if at_end || (bytes[i] == b',' && depth == 0 && !in_quotes) {
            let chunk = raw[start..i].trim();
            start = i + 1;
            if chunk.is_empty() {
                continue;
            }
            if let Some((name, val)) = chunk.split_once('=') {
                let n = name.trim();
                let v = val.trim();
                if !n.is_empty() && !v.is_empty() {
                    let formatted = if v.starts_with('"') || v.starts_with('{') {
                        v.to_string()
                    } else {
                        format!("\"{}\"", v.trim_matches('"'))
                    };
                    items.push((n.to_string(), formatted));
                }
            } else {
                let mut parts = chunk.split_whitespace();
                if let (Some(n), Some(v)) = (parts.next(), parts.next()) {
                    let formatted = if v.starts_with('"') || v.starts_with('{') {
                        v.to_string()
                    } else {
                        format!("\"{}\"", v.trim_matches('"'))
                    };
                    items.push((n.to_string(), formatted));
                }
            }
        }
    }
    items
}

struct ParsedMeta {
    id: String,
    title: String,
    icon: String,
    lifecycle: String,
    kind: String,
    is_headless: bool,
    has_system_tab: bool,
    system_tab_title: String,
    has_build_system_tab: bool,
    has_search: bool,
    has_init: bool,
    dashpendencies: Vec<(String, String)>,
}

fn parse_module_meta(entry_content: &str, stem: &str, extra_sources: &[String]) -> ParsedMeta {
    let mut id = sanitize_ident(stem);
    let mut title = title_case(stem);
    let mut icon = "󰀻".to_string();
    let mut lifecycle = "stateful".to_string();
    let mut kind = "tab".to_string();
    let mut is_headless = false;
    let mut has_system_tab = false;
    let mut system_tab_title = String::new();
    let mut has_search = false;
    let mut has_init = false;
    let mut dashpendencies = Vec::new();

    for line in entry_content.lines().take(40) {
        let t = line.trim();
        let Some(comment) = t.strip_prefix("//") else {
            continue;
        };
        let c = comment.trim();
        if let Some(v) = c.strip_prefix("@dash-id:") {
            let s = v.trim();
            if !s.is_empty() {
                id = s.to_string();
            }
        } else if let Some(v) = c.strip_prefix("@dash-title:") {
            let s = v.trim();
            if !s.is_empty() {
                title = s.to_string();
            }
        } else if let Some(v) = c.strip_prefix("@dash-icon:") {
            let s = v.trim();
            if !s.is_empty() {
                icon = s.to_string();
            }
        } else if let Some(v) = c.strip_prefix("@dash-lifecycle:") {
            let s = v.trim().to_ascii_lowercase();
            if matches!(s.as_str(), "stateless" | "stateful" | "visible_only") {
                lifecycle = s;
            }
        } else if let Some(v) = c.strip_prefix("@dash-kind:") {
            let s = v.trim().to_ascii_lowercase();
            if matches!(s.as_str(), "tab" | "overlay" | "shell" | "theme") {
                kind = s;
            }
        } else if let Some(v) = c.strip_prefix("@dash-headless:") {
            if matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes") {
                is_headless = true;
                kind = "overlay".to_string();
            }
        } else if let Some(v) = c.strip_prefix("@dash-system-tab:") {
            has_system_tab = true;
            system_tab_title = v.trim().to_string();
        } else if let Some(v) = c.strip_prefix("@dash-hooks:") {
            for h in v.split(',').map(|x| x.trim().to_ascii_lowercase()) {
                match h.as_str() {
                    "search" => has_search = true,
                    "system_tab" => has_system_tab = true,
                    "init" => has_init = true,
                    _ => {}
                }
            }
        } else if let Some(v) = c
            .strip_prefix("Dashpendencies:")
            .or_else(|| c.strip_prefix("dashpendencies:"))
            .or_else(|| c.strip_prefix("@dash-deps:"))
        {
            dashpendencies.extend(parse_dashpendencies_line(v));
        }
    }

    for extra in extra_sources {
        for line in extra.lines().take(40) {
            let t = line.trim();
            let Some(comment) = t.strip_prefix("//") else {
                continue;
            };
            let c = comment.trim();
            if let Some(v) = c
                .strip_prefix("Dashpendencies:")
                .or_else(|| c.strip_prefix("dashpendencies:"))
                .or_else(|| c.strip_prefix("@dash-deps:"))
            {
                dashpendencies.extend(parse_dashpendencies_line(v));
            }
        }
    }

    let has_build_system_tab = entry_content.contains("pub fn build_system_tab");
    if entry_content.contains("pub fn register_search") {
        has_search = true;
    }
    if entry_content.contains("pub fn init(") {
        has_init = true;
    }

    ParsedMeta {
        id,
        title,
        icon,
        lifecycle,
        kind,
        is_headless,
        has_system_tab,
        system_tab_title,
        has_build_system_tab,
        has_search,
        has_init,
        dashpendencies,
    }
}

pub fn scan_modules(repo_path: &Path) -> ModuleScanResult {
    scan_modules_with_trust_path(repo_path, &trusted_file_path())
}

pub fn scan_modules_with_trust_path(repo_path: &Path, trust_path: &Path) -> ModuleScanResult {
    let mod_dir = repo_path.join("modules");
    let trusted_map = load_trusted_hashes_from(trust_path);
    let trust_all = trusted_map
        .get(TRUST_ALL_KEY)
        .map(|v| v == "true")
        .unwrap_or(false);
    let mut modules = Vec::new();

    if let Ok(rd) = fs::read_dir(&mod_dir) {
        let mut dir_mods: Vec<(String, PathBuf)> = Vec::new();
        let mut file_mods: Vec<(String, PathBuf)> = Vec::new();
        for entry in rd.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().map(|s| s.to_string_lossy().to_string()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            if path.is_dir() {
                if name != "example" && path.join("mod.rs").is_file() {
                    dir_mods.push((name, path));
                }
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") && name != "mod.rs" {
                file_mods.push((name, path));
            }
        }

        dir_mods.sort_by(|a, b| a.0.cmp(&b.0));
        file_mods.sort_by(|a, b| a.0.cmp(&b.0));

        let mut seen_idents = HashSet::new();

        for (dir_name, dir_path) in dir_mods {
            let entry_path = dir_path.join("mod.rs");
            let Ok(entry_bytes) = fs::read(&entry_path) else {
                continue;
            };
            let Ok(sha256) = hash_module_dir(&dir_path) else {
                continue;
            };
            let mod_ident = sanitize_ident(&dir_name);
            if !seen_idents.insert(mod_ident.clone()) {
                continue;
            }

            let mut rs_files = Vec::new();
            let _ = collect_rs_files_sorted(&dir_path, &dir_path, &mut rs_files);
            let mut extra_sources = Vec::new();
            let mut has_sibling_system_tab = false;
            for (rel, full) in rs_files {
                if rel != "mod.rs" {
                    if let Ok(b) = fs::read(&full) {
                        let s = String::from_utf8_lossy(&b).to_string();
                        if rel == "system_tab.rs" && s.contains("pub fn build_system_tab") {
                            has_sibling_system_tab = true;
                        }
                        extra_sources.push(s);
                    }
                }
            }

            let content = String::from_utf8_lossy(&entry_bytes);
            let meta = parse_module_meta(&content, &dir_name, &extra_sources);
            let file_name = format!("{}/mod.rs", dir_name);

            let is_official = OFFICIAL_MODULE_HASHES
                .iter()
                .any(|&(f, h)| f == file_name && h == sha256);
            let is_user_trusted = trusted_map
                .get(&file_name)
                .map(|h| h == &sha256)
                .unwrap_or(false);
            let is_trusted = trust_all || is_official || is_user_trusted;

            modules.push(ScannedModule {
                file_name,
                mod_ident,
                id: meta.id,
                title: meta.title,
                icon: meta.icon,
                lifecycle: meta.lifecycle,
                kind: meta.kind,
                is_headless: meta.is_headless,
                has_system_tab: meta.has_system_tab,
                system_tab_title: meta.system_tab_title,
                has_build_system_tab: meta.has_build_system_tab,
                has_sibling_system_tab,
                has_search: meta.has_search,
                has_init: meta.has_init,
                dashpendencies: meta.dashpendencies,
                sha256,
                is_official,
                is_trusted,
            });
        }

        for (file_name, path) in file_mods {
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "mod".to_string());
            let mod_ident = sanitize_ident(&stem);
            if !seen_idents.insert(mod_ident.clone()) {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let sha256 = sha256_hex(&bytes);
            let content = String::from_utf8_lossy(&bytes);
            let meta = parse_module_meta(&content, &stem, &[]);

            let is_official = OFFICIAL_MODULE_HASHES
                .iter()
                .any(|&(f, h)| f == file_name && h == sha256);
            let is_user_trusted = trusted_map
                .get(&file_name)
                .map(|h| h == &sha256)
                .unwrap_or(false);
            let is_trusted = trust_all || is_official || is_user_trusted;

            modules.push(ScannedModule {
                file_name,
                mod_ident,
                id: meta.id,
                title: meta.title,
                icon: meta.icon,
                lifecycle: meta.lifecycle,
                kind: meta.kind,
                is_headless: meta.is_headless,
                has_system_tab: meta.has_system_tab,
                system_tab_title: meta.system_tab_title,
                has_build_system_tab: meta.has_build_system_tab,
                has_sibling_system_tab: false,
                has_search: meta.has_search,
                has_init: meta.has_init,
                dashpendencies: meta.dashpendencies,
                sha256,
                is_official,
                is_trusted,
            });
        }
    }

    modules.sort_by(|a, b| a.file_name.cmp(&b.file_name));
    let untrusted = modules.iter().filter(|m| !m.is_trusted).cloned().collect();
    ModuleScanResult { modules, untrusted }
}

pub fn generate_modules_gen_rs(modules: &[ScannedModule]) -> String {
    let mut gen = String::from(
        "#![allow(dead_code, unused_imports)]\n\
         // AUTO-GENERATED by lily-iced-spike module loader from `modules/*.rs` & `modules/<name>/mod.rs`.\n\
         // Do not edit by hand — drop `.rs` files or `<name>/mod.rs` folders in `modules/` and press Reload Dashboard.\n\n\
         use crate::core::module::{ModuleDescriptor, ModuleKind, ModuleLifecycle};\n\n",
    );

    for m in modules {
        gen.push_str(&format!(
            "#[path = \"../modules/{}\"]\npub mod {};\n",
            m.file_name, m.mod_ident
        ));
        if m.has_system_tab && m.has_sibling_system_tab {
            gen.push_str(&format!(
                "#[path = \"../modules/{}/system_tab.rs\"]\npub mod {}_system_tab;\n",
                m.mod_ident, m.mod_ident
            ));
        }
    }

    gen.push_str("\npub fn all_modules() -> Vec<ModuleDescriptor> {\n    vec![\n");
    for m in modules {
        let lc = match m.lifecycle.as_str() {
            "stateless" => "ModuleLifecycle::Stateless",
            "visible_only" => "ModuleLifecycle::VisibleOnly",
            _ => "ModuleLifecycle::Stateful",
        };
        let kind_expr = match m.kind.as_str() {
            "overlay" => "ModuleKind::Overlay",
            "shell" => "ModuleKind::Shell",
            "theme" => "ModuleKind::Theme",
            _ => "ModuleKind::Tab",
        };
        let system_title_expr = if m.has_system_tab {
            let t = if m.system_tab_title.is_empty() {
                m.title.as_str()
            } else {
                m.system_tab_title.as_str()
            };
            format!("Some({:?})", t)
        } else {
            "None".to_string()
        };
        let build_tab_expr = if m.kind == "tab" {
            format!("Some({}::build)", m.mod_ident)
        } else {
            "None".to_string()
        };
        let build_overlay_expr = if m.kind == "overlay" {
            format!("Some({}::build)", m.mod_ident)
        } else {
            "None".to_string()
        };
        let build_shell_expr = if m.kind == "shell" {
            format!("Some({}::build_shell)", m.mod_ident)
        } else {
            "None".to_string()
        };
        let build_theme_expr = if m.kind == "theme" {
            format!("Some({}::build_theme)", m.mod_ident)
        } else {
            "None".to_string()
        };
        let build_system_expr = if m.has_system_tab && m.has_sibling_system_tab {
            format!("Some({}_system_tab::build_system_tab)", m.mod_ident)
        } else if m.has_system_tab && m.has_build_system_tab {
            format!("Some({}::build_system_tab)", m.mod_ident)
        } else {
            "None".to_string()
        };
        let search_expr = if m.has_search {
            format!("Some({}::register_search)", m.mod_ident)
        } else {
            "None".to_string()
        };
        let init_expr = if m.has_init {
            format!("Some({}::init)", m.mod_ident)
        } else {
            "None".to_string()
        };

        gen.push_str(&format!(
            "        ModuleDescriptor {{\n\
             \x20           id: {:?},\n\
             \x20           title: {:?},\n\
             \x20           icon: {:?},\n\
             \x20           lifecycle: {},\n\
             \x20           kind: {},\n\
             \x20           is_headless: {},\n\
             \x20           system_tab_title: {},\n\
             \x20           build_tab: {},\n\
             \x20           build_overlay: {},\n\
             \x20           build_shell: {},\n\
             \x20           build_theme: {},\n\
             \x20           build_system_tab: {},\n\
             \x20           register_search: {},\n\
             \x20           init: {},\n\
             \x20       }},\n",
            m.id,
            m.title,
            m.icon,
            lc,
            kind_expr,
            m.is_headless,
            system_title_expr,
            build_tab_expr,
            build_overlay_expr,
            build_shell_expr,
            build_theme_expr,
            build_system_expr,
            search_expr,
            init_expr,
        ));
    }
    gen.push_str("    ]\n}\n");
    gen
}

fn existing_deps_outside_fence(old_cargo: &str) -> HashSet<String> {
    let mut outside = String::with_capacity(old_cargo.len());
    if let (Some(s_idx), Some(e_idx)) = (old_cargo.find(DEP_START), old_cargo.find(DEP_END)) {
        outside.push_str(&old_cargo[..s_idx]);
        outside.push_str(&old_cargo[e_idx + DEP_END.len()..]);
    } else {
        outside.push_str(old_cargo);
    }

    let mut existing = HashSet::new();
    let mut in_deps = false;
    for raw in outside.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_deps = line == "[dependencies]";
            continue;
        }
        if in_deps {
            if let Some((k, _)) = line.split_once('=') {
                let name = k.trim().trim_matches('"');
                if !name.is_empty() {
                    existing.insert(name.to_string());
                }
            }
        }
    }
    existing
}

pub fn merge_dashpendencies_into_cargo_toml(old_cargo: &str, modules: &[ScannedModule]) -> String {
    let existing = existing_deps_outside_fence(old_cargo);
    let mut deps: BTreeMap<String, String> = BTreeMap::new();
    for m in modules {
        for (k, v) in &m.dashpendencies {
            if !CORE_CRATES.contains(&k.as_str()) && !existing.contains(k.as_str()) {
                deps.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }

    let mut dep_block = String::new();
    dep_block.push_str(DEP_START);
    dep_block.push('\n');
    for (k, v) in &deps {
        dep_block.push_str(&format!("{} = {}\n", k, v));
    }
    dep_block.push_str(DEP_END);

    if let (Some(s_idx), Some(e_idx)) = (old_cargo.find(DEP_START), old_cargo.find(DEP_END)) {
        let end_after = e_idx + DEP_END.len();
        return format!(
            "{}{}{}",
            &old_cargo[..s_idx],
            dep_block,
            &old_cargo[end_after..]
        );
    }

    // Insert inside `[dependencies]` right before the next `[section]` header (e.g. `[profile.release]`).
    if let Some(deps_pos) = old_cargo.find("[dependencies]") {
        let after_deps = deps_pos + "[dependencies]".len();
        let tail = &old_cargo[after_deps..];
        let mut offset = 0usize;
        let mut next_section_offset = None;
        for line in tail.split_inclusive('\n') {
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                next_section_offset = Some(after_deps + offset);
                break;
            }
            offset += line.len();
        }
        if let Some(sec_idx) = next_section_offset {
            let before = old_cargo[..sec_idx].trim_end();
            let after = old_cargo[sec_idx..].trim_start_matches('\n');
            return format!("{}\n{}\n\n{}", before, dep_block, after);
        }
    }

    format!("{}\n{}\n", old_cargo.trim_end(), dep_block)
}

/// Writes `src/modules_gen.rs` and updates the fenced module dependencies block in `Cargo.toml`.
/// Returns a `SyncBackup` so the caller can restore `Cargo.toml`, `Cargo.lock`, and `src/modules_gen.rs`
/// if `cargo build` fails.
pub fn sync_modules_to_repo(
    repo_path: &Path,
    modules: &[ScannedModule],
) -> Result<SyncBackup, String> {
    let cargo_path = repo_path.join("Cargo.toml");
    let lock_path = repo_path.join("Cargo.lock");
    let gen_path = repo_path.join("src").join("modules_gen.rs");

    let old_cargo =
        fs::read_to_string(&cargo_path).map_err(|e| format!("Failed to read Cargo.toml: {}", e))?;
    let old_lock = fs::read_to_string(&lock_path).ok();
    let old_gen = fs::read_to_string(&gen_path).ok();

    let gen = generate_modules_gen_rs(modules);
    if old_gen.as_deref() != Some(gen.as_str()) {
        fs::write(&gen_path, &gen)
            .map_err(|e| format!("Failed to write src/modules_gen.rs: {}", e))?;
    }

    let new_cargo = merge_dashpendencies_into_cargo_toml(&old_cargo, modules);
    if new_cargo != old_cargo {
        if let Err(err) = fs::write(&cargo_path, &new_cargo) {
            if let Some(ref prev_gen) = old_gen {
                let _ = fs::write(&gen_path, prev_gen);
            }
            return Err(format!("Failed to update Cargo.toml: {}", err));
        }
    }

    Ok(SyncBackup {
        cargo_toml: old_cargo,
        cargo_lock: old_lock,
        modules_gen_rs: old_gen,
    })
}

pub fn restore_backup(repo_path: &Path, backup: &SyncBackup) {
    let _ = fs::write(repo_path.join("Cargo.toml"), &backup.cargo_toml);
    let lock_path = repo_path.join("Cargo.lock");
    match &backup.cargo_lock {
        Some(prev) => {
            let _ = fs::write(&lock_path, prev);
        }
        None => {
            let _ = fs::remove_file(&lock_path);
        }
    }
    let gen_path = repo_path.join("src").join("modules_gen.rs");
    if let Some(ref prev) = backup.modules_gen_rs {
        let _ = fs::write(&gen_path, prev);
    } else {
        let _ = fs::remove_file(&gen_path);
    }
}

fn is_spike_repo(dir: &Path) -> bool {
    let cargo = dir.join("Cargo.toml");
    let Ok(raw) = fs::read_to_string(cargo) else {
        return false;
    };
    raw.contains("name = \"lily-iced-spike\"")
}

/// Resolves the `lily-iced-spike` source repository directory from `cfg.paths.source_repo_dir`
/// (accepting either the spike dir directly or a parent repo containing `lily-iced-spike/`),
/// falling back to `current_exe()` ancestors or `CARGO_MANIFEST_DIR`.
pub fn resolve_spike_repo_dir(cfg: &AppConfig) -> Option<PathBuf> {
    let configured = cfg.paths.source_repo_dir.trim();
    if !configured.is_empty() {
        let expanded = config::expand_path(configured);
        if is_spike_repo(&expanded) {
            return Some(expanded);
        }
        let nested = expanded.join("lily-iced-spike");
        if is_spike_repo(&nested) {
            return Some(nested);
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            if is_spike_repo(anc) {
                return Some(anc.to_path_buf());
            }
            let nested = anc.join("lily-iced-spike");
            if is_spike_repo(&nested) {
                return Some(nested);
            }
        }
    }

    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    if is_spike_repo(manifest) {
        return Some(manifest.to_path_buf());
    }

    None
}

/// Syncs `src/modules_gen.rs` and `Cargo.toml`, runs `cargo build --release` in `repo_dir`,
/// logs output to `/tmp/lily-reload.log`, and rolls back on failure.
pub fn sync_and_build_release(
    repo_dir: &Path,
    modules: &[ScannedModule],
) -> Result<PathBuf, String> {
    let pid_slot = Arc::new(AtomicU32::new(0));
    sync_and_build_release_with_pid(repo_dir, modules, pid_slot)
}

/// Syncs `src/modules_gen.rs` and `Cargo.toml`, spawns `cargo build --release` in `repo_dir`
/// while publishing the root cargo PID to `pid_slot` for live `/proc` RSS progress tracking,
/// logs output to `/tmp/lily-reload.log`, and rolls back on failure.
pub fn sync_and_build_release_with_pid(
    repo_dir: &Path,
    modules: &[ScannedModule],
    pid_slot: Arc<AtomicU32>,
) -> Result<PathBuf, String> {
    pid_slot.store(0, Ordering::Release);
    let backup = sync_modules_to_repo(repo_dir, modules)?;
    let child = match Command::new("cargo")
        .args(["build", "--release"])
        .current_dir(repo_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(err) => {
            let log = format!(
                "=== lily-iced-spike Reload Build ===\nrepo: {}\nerror spawning cargo: {}\n",
                repo_dir.display(),
                err
            );
            let _ = fs::write(RELOAD_LOG_PATH, log);
            restore_backup(repo_dir, &backup);
            return Err(format!("Failed to invoke cargo ({}); see {}", err, RELOAD_LOG_PATH));
        }
    };

    pid_slot.store(child.id(), Ordering::Release);
    let wait_res = child.wait_with_output();
    pid_slot.store(0, Ordering::Release);

    let output = match wait_res {
        Ok(out) => out,
        Err(err) => {
            let log = format!(
                "=== lily-iced-spike Reload Build ===\nrepo: {}\nerror waiting on cargo: {}\n",
                repo_dir.display(),
                err
            );
            let _ = fs::write(RELOAD_LOG_PATH, log);
            restore_backup(repo_dir, &backup);
            return Err(format!("Failed waiting on cargo ({}); see {}", err, RELOAD_LOG_PATH));
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mod_list: Vec<&str> = modules.iter().map(|m| m.file_name.as_str()).collect();
    let log = format!(
        "=== lily-iced-spike Reload Build ===\nrepo: {}\nmodules: {:?}\nexit: {:?}\n--- STDOUT ---\n{}\n--- STDERR ---\n{}\n",
        repo_dir.display(),
        mod_list,
        output.status.code(),
        stdout,
        stderr
    );
    let _ = fs::write(RELOAD_LOG_PATH, &log);

    let bin_path = repo_dir.join("target").join("release").join("lily-iced-spike");
    if output.status.success() && bin_path.is_file() {
        Ok(bin_path)
    } else {
        restore_backup(repo_dir, &backup);
        let tail = stderr
            .lines()
            .rev()
            .find(|l| l.contains("error"))
            .or_else(|| stderr.lines().last())
            .unwrap_or("cargo build --release failed");
        Err(format!("Build failed ({}) — see {}", tail.trim(), RELOAD_LOG_PATH))
    }
}

// ==========================================
// RAM-BASED RELOAD PROGRESS TRACKING
// ==========================================

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
struct ReloadPeakCache {
    peak_rss_kib: u64,
}

pub fn reload_peak_cache_path() -> PathBuf {
    xdg_data_dir()
        .join("lily-dashboard")
        .join("iced_reload_peak_rss.json")
}

pub fn load_cached_peak_rss_kib_from(path: &Path) -> Option<u64> {
    let raw = fs::read_to_string(path).ok()?;
    let parsed: ReloadPeakCache = serde_json::from_str(&raw).ok()?;
    (parsed.peak_rss_kib >= MIN_CACHEABLE_PEAK_RSS_KIB).then_some(parsed.peak_rss_kib)
}

pub fn save_cached_peak_rss_kib_to(path: &Path, peak_kib: u64) -> Result<(), String> {
    if peak_kib < MIN_CACHEABLE_PEAK_RSS_KIB {
        return Ok(());
    }
    let payload = serde_json::to_string_pretty(&ReloadPeakCache {
        peak_rss_kib: peak_kib,
    })
    .map_err(|e| e.to_string())?;
    write_atomic(path, payload.as_bytes(), false);
    Ok(())
}

pub fn load_cached_peak_rss_kib() -> Option<u64> {
    load_cached_peak_rss_kib_from(&reload_peak_cache_path())
}

pub fn save_cached_peak_rss_kib(peak_kib: u64) {
    let _ = save_cached_peak_rss_kib_to(&reload_peak_cache_path(), peak_kib);
}

pub fn parse_proc_status_vm_rss_kib(status_text: &str) -> Option<u64> {
    for line in status_text.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let num_str = rest.split_whitespace().next()?;
            return num_str.parse::<u64>().ok();
        }
    }
    None
}

pub fn parse_proc_status_ppid(status_text: &str) -> Option<u32> {
    for line in status_text.lines() {
        if let Some(rest) = line.strip_prefix("PPid:") {
            let num_str = rest.split_whitespace().next()?;
            return num_str.parse::<u32>().ok();
        }
    }
    None
}

pub fn parse_proc_statm_rss_kib(statm_text: &str, page_size_bytes: u64) -> Option<u64> {
    let resident_pages = statm_text.split_whitespace().nth(1)?.parse::<u64>().ok()?;
    Some(resident_pages.saturating_mul(page_size_bytes) / 1024)
}

pub fn parse_proc_children_list(children_text: &str) -> Vec<u32> {
    children_text
        .split_whitespace()
        .filter_map(|tok| tok.parse::<u32>().ok())
        .collect()
}

fn read_pid_rss_kib(proc_root: &Path, pid: u32) -> u64 {
    let pid_dir = proc_root.join(pid.to_string());
    if let Ok(status) = fs::read_to_string(pid_dir.join("status")) {
        if let Some(rss) = parse_proc_status_vm_rss_kib(&status) {
            return rss;
        }
    }
    if let Ok(statm) = fs::read_to_string(pid_dir.join("statm")) {
        if let Some(rss) = parse_proc_statm_rss_kib(&statm, 4096) {
            return rss;
        }
    }
    0
}

fn read_task_children(proc_root: &Path, pid: u32) -> Option<Vec<u32>> {
    let task_dir = proc_root.join(pid.to_string()).join("task");
    let entries = fs::read_dir(task_dir).ok()?;
    let mut found_children_file = false;
    let mut kids = Vec::new();
    for entry in entries.flatten() {
        let ch_path = entry.path().join("children");
        if ch_path.is_file() {
            found_children_file = true;
            if let Ok(raw) = fs::read_to_string(&ch_path) {
                kids.extend(parse_proc_children_list(&raw));
            }
        }
    }
    found_children_file.then_some(kids)
}

/// Sums resident memory (KiB) across `root_pid` and all descendant processes under `proc_root`.
/// Uses `/proc/<pid>/task/*/children` when present, falling back to a single `/proc/<pid>/status`
/// PPID scan + BFS on kernels built without `CONFIG_PROC_CHILDREN`.
pub fn collect_process_tree_rss_kib_in(proc_root: &Path, root_pid: u32) -> u64 {
    if root_pid == 0 || !proc_root.join(root_pid.to_string()).is_dir() {
        return 0;
    }

    if let Some(root_kids) = read_task_children(proc_root, root_pid) {
        let mut total_kib = 0u64;
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        visited.insert(root_pid);
        total_kib = total_kib.saturating_add(read_pid_rss_kib(proc_root, root_pid));
        for kid in root_kids {
            if visited.insert(kid) {
                queue.push_back(kid);
            }
        }
        while let Some(pid) = queue.pop_front() {
            if !proc_root.join(pid.to_string()).is_dir() {
                continue;
            }
            total_kib = total_kib.saturating_add(read_pid_rss_kib(proc_root, pid));
            if let Some(kids) = read_task_children(proc_root, pid) {
                for kid in kids {
                    if visited.insert(kid) {
                        queue.push_back(kid);
                    }
                }
            }
        }
        return total_kib;
    }

    let Ok(entries) = fs::read_dir(proc_root) else {
        return 0;
    };
    let mut children_map: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut rss_map: HashMap<u32, u64> = HashMap::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let pid_dir = entry.path();
        if let Ok(status) = fs::read_to_string(pid_dir.join("status")) {
            if let Some(ppid) = parse_proc_status_ppid(&status) {
                children_map.entry(ppid).or_default().push(pid);
            }
            if let Some(rss) = parse_proc_status_vm_rss_kib(&status) {
                rss_map.insert(pid, rss);
                continue;
            }
        }
        if let Ok(statm) = fs::read_to_string(pid_dir.join("statm")) {
            if let Some(rss) = parse_proc_statm_rss_kib(&statm, 4096) {
                rss_map.insert(pid, rss);
            }
        }
    }

    let mut total_kib = 0u64;
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    visited.insert(root_pid);
    queue.push_back(root_pid);
    while let Some(pid) = queue.pop_front() {
        if let Some(&rss) = rss_map.get(&pid) {
            total_kib = total_kib.saturating_add(rss);
        }
        if let Some(kids) = children_map.get(&pid) {
            for &kid in kids {
                if visited.insert(kid) {
                    queue.push_back(kid);
                }
            }
        }
    }
    total_kib
}

pub fn collect_process_tree_rss_kib(root_pid: u32) -> u64 {
    collect_process_tree_rss_kib_in(Path::new("/proc"), root_pid)
}

#[derive(Debug, Clone)]
pub struct ReloadProgressTracker {
    pub cached_peak_kib: Option<u64>,
    pub current_rss_kib: u64,
    pub observed_peak_kib: u64,
    pub progress: f32,
    pub finished: bool,
    pub failed: bool,
}

impl Default for ReloadProgressTracker {
    fn default() -> Self {
        Self::new(None)
    }
}

impl ReloadProgressTracker {
    pub fn new(cached_peak_kib: Option<u64>) -> Self {
        Self {
            cached_peak_kib: cached_peak_kib.filter(|&k| k >= MIN_CACHEABLE_PEAK_RSS_KIB),
            current_rss_kib: 0,
            observed_peak_kib: 0,
            progress: INITIAL_BUILD_PROGRESS,
            finished: false,
            failed: false,
        }
    }

    /// Updates RSS telemetry and computes a strictly monotonic, clamped `[0.04..=0.96]`
    /// progress fraction while compiling.
    pub fn sample(&mut self, rss_kib: u64, elapsed_secs: f32) -> f32 {
        if self.finished || self.failed {
            return self.progress;
        }
        self.current_rss_kib = rss_kib;
        self.observed_peak_kib = self.observed_peak_kib.max(rss_kib);
        let t = elapsed_secs.max(0.0);
        let span = MAX_COMPILING_PROGRESS - INITIAL_BUILD_PROGRESS;

        let raw = if let Some(peak) = self.cached_peak_kib {
            let rss_ratio = (self.observed_peak_kib as f64 / peak as f64).clamp(0.0, 1.0) as f32;
            let time_creep = (1.0 - (-t / 45.0).exp()) * 0.05;
            INITIAL_BUILD_PROGRESS + (rss_ratio * 0.95 + time_creep).min(1.0) * span
        } else {
            let rss_curve =
                1.0 - (-(self.observed_peak_kib as f32 / DEFAULT_FALLBACK_PEAK_RSS_KIB as f32) * 1.65).exp();
            let time_curve = 1.0 - (-t / 35.0).exp();
            INITIAL_BUILD_PROGRESS + (rss_curve * 0.80 + time_curve * 0.20) * span
        };

        self.progress = self
            .progress
            .max(raw.clamp(INITIAL_BUILD_PROGRESS, MAX_COMPILING_PROGRESS))
            .min(MAX_COMPILING_PROGRESS);
        self.progress
    }

    pub fn mark_finished(&mut self) -> Option<u64> {
        self.finished = true;
        self.progress = 1.0;
        (self.observed_peak_kib >= MIN_CACHEABLE_PEAK_RSS_KIB).then_some(self.observed_peak_kib)
    }

    pub fn mark_failed(&mut self) {
        self.failed = true;
    }

    pub fn format_label(&self) -> String {
        if self.failed {
            return "Build failed".to_string();
        }
        if self.finished {
            return "Done 100%".to_string();
        }
        let pct = (self.progress * 100.0).round().clamp(0.0, 99.0) as u32;
        if self.current_rss_kib >= 1024 {
            let mib = self.current_rss_kib / 1024;
            format!("{}% • {}M", pct, mib)
        } else {
            format!("Building {}%", pct)
        }
    }
}

/// Replaces the current process image with `binary` via `exec` on Unix, passing `LILY_ICED_RELOAD=1`
/// so the new process skips single-instance forwarding and binds D-Bus cleanly.
pub fn exec_replace_process(binary: &Path, args: &[&str]) -> Result<(), String> {
    let mut cmd = Command::new(binary);
    cmd.args(args).env(RELOAD_ENV_VAR, "1");

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        Err(format!("exec {} failed: {}", binary.display(), err))
    }
    #[cfg(not(unix))]
    {
        cmd.spawn()
            .map(|_| ())
            .map_err(|e| format!("spawn {} failed: {}", binary.display(), e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "lily_iced_loader_{}_{}_{}",
            label,
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn official_migrated_modules_scan_and_match_hashes() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
        let trust_file = temp_dir("official_trust").join("trusted_modules.json");
        let res = scan_modules_with_trust_path(repo, &trust_file);

        for expected_id in [
            "calendar",
            "clipboard",
            "drive",
            "favs",
            "run",
            "locker",
            "music",
            "passwords",
            "plans",
            "scicalc",
            "services",
            "system",
            "tasks",
            "timers",
            "usb",
        ] {
            let found = res
                .modules
                .iter()
                .find(|m| m.id == expected_id)
                .unwrap_or_else(|| panic!("missing official module {}", expected_id));
            assert!(
                found.is_official,
                "{} hash {} must match OFFICIAL_MODULE_HASHES",
                found.file_name, found.sha256
            );
            assert!(found.is_trusted);
        }

        let launcher = res.modules.iter().find(|m| m.id == "run").unwrap();
        assert!(launcher.has_search);
        assert_eq!(launcher.lifecycle, "stateless");

        let clipboard = res.modules.iter().find(|m| m.id == "clipboard").unwrap();
        assert!(clipboard.has_search);
        assert_eq!(clipboard.lifecycle, "stateless");

        let favs = res.modules.iter().find(|m| m.id == "favs").unwrap();
        assert_eq!(favs.lifecycle, "visible_only");
        assert!(favs.dashpendencies.iter().any(|(k, _)| k == "notify"));

        let music = res.modules.iter().find(|m| m.id == "music").unwrap();
        assert!(music.has_search);
        assert!(music
            .dashpendencies
            .iter()
            .any(|(k, _)| k == "souvlaki"));

        let calendar = res.modules.iter().find(|m| m.id == "calendar").unwrap();
        assert_eq!(calendar.lifecycle, "stateless");

        let plans = res.modules.iter().find(|m| m.id == "plans").unwrap();
        assert_eq!(plans.lifecycle, "stateful");

        let scicalc = res.modules.iter().find(|m| m.id == "scicalc").unwrap();
        assert_eq!(scicalc.lifecycle, "stateful");

        let locker = res.modules.iter().find(|m| m.id == "locker").unwrap();
        assert_eq!(locker.lifecycle, "stateful");
        assert!(locker.has_init);
        for dep in ["aead", "aes-gcm", "argon2", "hkdf", "sha2"] {
            assert!(
                locker.dashpendencies.iter().any(|(k, _)| k == dep),
                "locker missing dashpendency {}",
                dep
            );
        }

        let passwords = res.modules.iter().find(|m| m.id == "passwords").unwrap();
        assert_eq!(passwords.lifecycle, "stateless");
        assert!(passwords.has_init);

        let usb = res.modules.iter().find(|m| m.id == "usb").unwrap();
        assert_eq!(usb.lifecycle, "stateful");
        assert!(usb.has_init);

        let tasks = res.modules.iter().find(|m| m.id == "tasks").unwrap();
        assert_eq!(tasks.lifecycle, "stateful");

        let services = res.modules.iter().find(|m| m.id == "services").unwrap();
        assert_eq!(services.lifecycle, "stateful");

        let system = res.modules.iter().find(|m| m.id == "system").unwrap();
        assert_eq!(system.lifecycle, "stateful");
        assert!(system.has_init);

        assert!(res.untrusted.is_empty());

        let _ = fs::remove_dir_all(trust_file.parent().unwrap());
    }

    #[test]
    fn scans_all_module_kinds_and_generates_modules_gen() {
        let repo = temp_dir("all_kinds");
        let trust_file = repo.join("trusted_modules.json");
        fs::create_dir_all(repo.join("modules/custom_folder/sub")).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"lily-iced-spike\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\niced = \"0.14.0\"\n\n[profile.release]\nlto = \"thin\"\n",
        )
        .unwrap();

        fs::write(
            repo.join("modules/hud_overlay.rs"),
            "// @dash-id: hud_overlay\n// @dash-title: HUD Overlay\n// @dash-kind: overlay\n// @dash-hooks: search\n",
        )
        .unwrap();
        fs::write(
            repo.join("modules/daemon_hook.rs"),
            "// @dash-id: daemon_hook\n// @dash-headless: true\n// @dash-system-tab: Daemon Hook\npub fn build_system_tab() {}\n",
        )
        .unwrap();
        fs::write(
            repo.join("modules/orbital_shell.rs"),
            "// @dash-id: orbital_shell\n// @dash-title: Orbital Shell\n// @dash-kind: shell\n",
        )
        .unwrap();
        fs::write(
            repo.join("modules/neon_pack.rs"),
            "// @dash-id: neon_pack\n// @dash-title: Neon Pack\n// @dash-kind: theme\n",
        )
        .unwrap();
        fs::write(
            repo.join("modules/custom_folder/mod.rs"),
            "// @dash-id: custom_folder\n// @dash-lifecycle: visible_only\n// @dash-system-tab: Folder Tab\n",
        )
        .unwrap();
        fs::write(
            repo.join("modules/custom_folder/system_tab.rs"),
            "pub fn build_system_tab() {}\n",
        )
        .unwrap();
        fs::write(
            repo.join("modules/custom_folder/sub/helper.rs"),
            "// Dashpendencies: chrono = \"0.4\"\npub fn helper() {}\n",
        )
        .unwrap();

        let res1 = scan_modules_with_trust_path(&repo, &trust_file);
        assert_eq!(res1.modules.len(), 5);
        assert_eq!(res1.untrusted.len(), 5);

        let folder_hash_before = res1
            .modules
            .iter()
            .find(|m| m.id == "custom_folder")
            .unwrap()
            .sha256
            .clone();
        fs::write(
            repo.join("modules/custom_folder/sub/helper.rs"),
            "// Dashpendencies: chrono = \"0.4\"\npub fn helper() { let _ = 1; }\n",
        )
        .unwrap();
        let res2 = scan_modules_with_trust_path(&repo, &trust_file);
        let folder_mod = res2.modules.iter().find(|m| m.id == "custom_folder").unwrap();
        assert_ne!(folder_hash_before, folder_mod.sha256);
        assert!(folder_mod
            .dashpendencies
            .iter()
            .any(|(k, v)| k == "chrono" && v == "\"0.4\""));

        let _backup = sync_modules_to_repo(&repo, &res2.modules).unwrap();
        let gen = fs::read_to_string(repo.join("src/modules_gen.rs")).unwrap();
        assert!(gen.contains("kind: ModuleKind::Overlay,"));
        assert!(gen.contains("build_overlay: Some(hud_overlay::build),"));
        assert!(gen.contains("register_search: Some(hud_overlay::register_search),"));
        assert!(gen.contains("is_headless: true,"));
        assert!(gen.contains("build_system_tab: Some(daemon_hook::build_system_tab),"));
        assert!(gen.contains("kind: ModuleKind::Shell,"));
        assert!(gen.contains("build_shell: Some(orbital_shell::build_shell),"));
        assert!(gen.contains("kind: ModuleKind::Theme,"));
        assert!(gen.contains("build_theme: Some(neon_pack::build_theme),"));
        assert!(gen.contains("lifecycle: ModuleLifecycle::VisibleOnly,"));
        assert!(gen.contains("pub mod custom_folder_system_tab;"));
        assert!(gen.contains("build_system_tab: Some(custom_folder_system_tab::build_system_tab),"));

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn dashpendencies_parse_merge_and_rollback() {
        let parsed = parse_dashpendencies_line(
            "reqwest = \"0.12\", souvlaki = { version = \"0.7\", features = [\"use_zbus\"] }, notify 6.1",
        );
        assert_eq!(
            parsed,
            vec![
                ("reqwest".to_string(), "\"0.12\"".to_string()),
                (
                    "souvlaki".to_string(),
                    "{ version = \"0.7\", features = [\"use_zbus\"] }".to_string()
                ),
                ("notify".to_string(), "\"6.1\"".to_string()),
            ]
        );

        let repo = temp_dir("deps_rollback");
        fs::create_dir_all(repo.join("modules")).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        let orig_cargo = "[package]\nname = \"lily-iced-spike\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\niced = \"0.14.0\"\n\n[profile.release]\nlto = \"thin\"\n";
        let orig_gen = "// original modules_gen\n";
        fs::write(repo.join("Cargo.toml"), orig_cargo).unwrap();
        fs::write(repo.join("src/modules_gen.rs"), orig_gen).unwrap();
        fs::write(
            repo.join("modules/net_mod.rs"),
            "// @dash-id: net_mod\n// Dashpendencies: reqwest = \"0.12\", serde_json = \"1.0\"\n",
        )
        .unwrap();

        let scan = scan_modules_with_trust_path(&repo, &repo.join("trusted.json"));
        let backup = sync_modules_to_repo(&repo, &scan.modules).unwrap();

        let updated_cargo = fs::read_to_string(repo.join("Cargo.toml")).unwrap();
        let dep_pos = updated_cargo.find("reqwest = \"0.12\"").unwrap();
        let profile_pos = updated_cargo.find("[profile.release]").unwrap();
        assert!(
            dep_pos < profile_pos,
            "managed dependencies must be inserted before [profile.release]"
        );
        assert!(
            !updated_cargo.contains("serde_json = \"1.0\""),
            "core crates must be deduplicated"
        );

        // Simulate cargo creating Cargo.lock before build failure
        fs::write(repo.join("Cargo.lock"), "# temporary lock\n").unwrap();
        restore_backup(&repo, &backup);

        assert_eq!(fs::read_to_string(repo.join("Cargo.toml")).unwrap(), orig_cargo);
        assert_eq!(
            fs::read_to_string(repo.join("src/modules_gen.rs")).unwrap(),
            orig_gen
        );
        assert!(
            !repo.join("Cargo.lock").exists(),
            "newly created Cargo.lock must be removed on rollback"
        );

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn trust_persistence_and_invalidation() {
        let repo = temp_dir("trust_flow");
        let trust_file = repo.join("trusted_modules.json");
        fs::create_dir_all(repo.join("modules")).unwrap();
        fs::write(repo.join("modules/third_party.rs"), "// @dash-id: tp\n").unwrap();

        let scan1 = scan_modules_with_trust_path(&repo, &trust_file);
        assert_eq!(scan1.untrusted.len(), 1);

        trust_modules_at(&trust_file, &scan1.untrusted);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&trust_file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let scan2 = scan_modules_with_trust_path(&repo, &trust_file);
        assert!(scan2.untrusted.is_empty());

        // Modifying the file invalidates the stored hash
        fs::write(
            repo.join("modules/third_party.rs"),
            "// @dash-id: tp\npub fn changed() {}\n",
        )
        .unwrap();
        let scan3 = scan_modules_with_trust_path(&repo, &trust_file);
        assert_eq!(scan3.untrusted.len(), 1);

        trust_all_permanently_at(&trust_file);
        let scan4 = scan_modules_with_trust_path(&repo, &trust_file);
        assert!(scan4.untrusted.is_empty());

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn empty_modules_dir_scans_and_generates_cleanly() {
        let repo = temp_dir("empty_mods");
        fs::create_dir_all(repo.join("modules")).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"lily-iced-spike\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();

        let scan = scan_modules_with_trust_path(&repo, &repo.join("trusted.json"));
        assert!(scan.modules.is_empty());
        assert!(scan.untrusted.is_empty());

        let _backup = sync_modules_to_repo(&repo, &scan.modules).unwrap();
        let gen = fs::read_to_string(repo.join("src/modules_gen.rs")).unwrap();
        assert!(gen.contains("pub fn all_modules() -> Vec<ModuleDescriptor> {\n    vec![\n    ]\n}"));

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn shell_module_folder_scan_trust_and_codegen() {
        let repo = temp_dir("shell_folder_codegen");
        let trust_file = repo.join("trusted_modules.json");
        fs::create_dir_all(repo.join("modules/prism_shell")).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"lily-iced-spike\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\niced = \"0.14.0\"\n",
        )
        .unwrap();

        fs::write(
            repo.join("modules/prism_shell/mod.rs"),
            "// @dash-id: prism_shell\n\
             // @dash-title: Prism Shell\n\
             // @dash-icon: 󰕮\n\
             // @dash-kind: shell\n\
             // @dash-system-tab: Prism Shell\n\
             // @dash-hooks: search, init\n\
             // Dashpendencies: palette_rs = \"0.2\"\n\
             pub fn init() {}\n\
             pub fn register_search(_reg: &crate::core::module::SearchRegistry) {}\n\
             pub fn build_shell() -> Box<dyn crate::core::module::DynShellModule> { unreachable!() }\n",
        )
        .unwrap();
        fs::write(
            repo.join("modules/prism_shell/system_tab.rs"),
            "pub fn build_system_tab() -> Box<dyn crate::core::module::DynTabModule> { unreachable!() }\n",
        )
        .unwrap();

        let scan1 = scan_modules_with_trust_path(&repo, &trust_file);
        assert_eq!(scan1.modules.len(), 1);
        assert_eq!(scan1.untrusted.len(), 1);
        let shell_mod = &scan1.modules[0];
        assert_eq!(shell_mod.id, "prism_shell");
        assert_eq!(shell_mod.title, "Prism Shell");
        assert_eq!(shell_mod.kind, "shell");
        assert!(shell_mod.has_system_tab);
        assert!(shell_mod.has_sibling_system_tab);
        assert!(shell_mod.has_search);
        assert!(shell_mod.has_init);
        assert!(!shell_mod.is_trusted);

        trust_modules_at(&trust_file, &scan1.untrusted);
        let scan2 = scan_modules_with_trust_path(&repo, &trust_file);
        assert!(scan2.untrusted.is_empty());
        assert!(scan2.modules[0].is_trusted);

        let _backup = sync_modules_to_repo(&repo, &scan2.modules).unwrap();
        let gen = fs::read_to_string(repo.join("src/modules_gen.rs")).unwrap();
        assert!(gen.contains("pub mod prism_shell;"));
        assert!(gen.contains("pub mod prism_shell_system_tab;"));
        assert!(gen.contains("kind: ModuleKind::Shell,"));
        assert!(gen.contains("build_tab: None,"));
        assert!(gen.contains("build_shell: Some(prism_shell::build_shell),"));
        assert!(gen.contains("build_system_tab: Some(prism_shell_system_tab::build_system_tab),"));
        assert!(gen.contains("register_search: Some(prism_shell::register_search),"));
        assert!(gen.contains("init: Some(prism_shell::init),"));

        let cargo = fs::read_to_string(repo.join("Cargo.toml")).unwrap();
        assert!(cargo.contains("palette_rs = \"0.2\""));

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn parses_proc_status_statm_and_children_lists() {
        let status = "Name:\trustc\nPPid:\t4200\nVmSize:\t102400 kB\nVmRSS:\t 51200 kB\n";
        assert_eq!(parse_proc_status_ppid(status), Some(4200));
        assert_eq!(parse_proc_status_vm_rss_kib(status), Some(51200));
        assert_eq!(parse_proc_statm_rss_kib("25600 12800 1000 1 0 10 0", 4096), Some(51200));
        assert_eq!(parse_proc_children_list("4201  4202\n4203 "), vec![4201, 4202, 4203]);
    }

    #[test]
    fn collects_process_tree_rss_via_ppid_and_children_paths() {
        let proc_ppid = temp_dir("proc_ppid");
        // Tree: 100 (cargo, 20000 KiB) -> 101 (rustc, 80000 KiB), 102 (cc, 10000 KiB via statm)
        // Plus unrelated 200 (99999 KiB) and PPID cycle guard 101 -> 103 -> 101
        for (pid, ppid, rss_opt, statm_opt) in [
            (100u32, 1u32, Some(20_000u64), None),
            (101, 100, Some(80_000), None),
            (102, 100, None, Some("5000 2500 0 0 0 0 0")), // 2500 pages * 4 KiB = 10000 KiB
            (103, 101, Some(5_000), None),
            (200, 1, Some(99_999), None),
        ] {
            let d = proc_ppid.join(pid.to_string());
            fs::create_dir_all(&d).unwrap();
            let mut status = format!("PPid:\t{}\n", ppid);
            if let Some(rss) = rss_opt {
                status.push_str(&format!("VmRSS:\t{} kB\n", rss));
            }
            fs::write(d.join("status"), status).unwrap();
            if let Some(st) = statm_opt {
                fs::write(d.join("statm"), st).unwrap();
            }
        }
        assert_eq!(collect_process_tree_rss_kib_in(&proc_ppid, 100), 115_000);
        assert_eq!(collect_process_tree_rss_kib_in(&proc_ppid, 999), 0);
        let _ = fs::remove_dir_all(&proc_ppid);

        let proc_kids = temp_dir("proc_children");
        for (pid, rss, kids) in [
            (300u32, 12_000u64, "301 302"),
            (301, 48_000, "300"), // back-edge cycle test
            (302, 6_000, ""),
            (400, 77_000, ""),
        ] {
            let d = proc_kids.join(pid.to_string());
            let td = d.join("task").join(pid.to_string());
            fs::create_dir_all(&td).unwrap();
            fs::write(d.join("status"), format!("PPid:\t1\nVmRSS:\t{} kB\n", rss)).unwrap();
            fs::write(td.join("children"), kids).unwrap();
        }
        assert_eq!(collect_process_tree_rss_kib_in(&proc_kids, 300), 66_000);
        let _ = fs::remove_dir_all(&proc_kids);
    }

    #[test]
    fn reload_progress_tracker_is_monotonic_clamped_and_handles_first_run() {
        let mut first_run = ReloadProgressTracker::new(None);
        assert_eq!(first_run.progress, INITIAL_BUILD_PROGRESS);
        let p1 = first_run.sample(256 * 1024, 2.0);
        let p2 = first_run.sample(512 * 1024, 5.0);
        let p3 = first_run.sample(64 * 1024, 6.0); // RSS drop must not go backward
        assert!(p1 > INITIAL_BUILD_PROGRESS);
        assert!(p2 >= p1);
        assert!(p3 >= p2);
        assert!(p3 <= MAX_COMPILING_PROGRESS);

        let mut cached = ReloadProgressTracker::new(Some(1_000 * 1024));
        let c1 = cached.sample(500 * 1024, 4.0);
        let c2 = cached.sample(2_000 * 1024, 12.0); // overshoot still clamped below 1.0
        assert!(c1 > 0.40 && c1 < 0.70);
        assert!(c2 <= MAX_COMPILING_PROGRESS);
        assert!(cached.format_label().contains("M"));
        assert_eq!(cached.mark_finished(), Some(2_000 * 1024));
        assert_eq!(cached.progress, 1.0);
        assert_eq!(cached.format_label(), "Done 100%");
    }

    #[test]
    fn cached_peak_rss_persists_and_ignores_tiny_values() {
        let dir = temp_dir("peak_cache");
        let cache_file = dir.join("iced_reload_peak_rss.json");

        assert_eq!(load_cached_peak_rss_kib_from(&cache_file), None);
        save_cached_peak_rss_kib_to(&cache_file, 4 * 1024).unwrap();
        assert_eq!(load_cached_peak_rss_kib_from(&cache_file), None);

        save_cached_peak_rss_kib_to(&cache_file, 940 * 1024).unwrap();
        assert_eq!(load_cached_peak_rss_kib_from(&cache_file), Some(940 * 1024));

        let _ = fs::remove_dir_all(&dir);
    }
}
