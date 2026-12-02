//! Modular drop-in loader, SHA-256 trust verifier, `Cargo.toml` Dashpendencies merger,
//! and `src/modules_gen.rs` code generator.
//!
//! When the user clicks **Reload Dashboard**:
//! 1. Scans `<repo>/modules/*.rs` and `<repo>/modules/<name>/mod.rs` folder modules.
//! 2. Computes SHA-256 of every `.rs` file (or recursive `.rs` tree for folder modules) and
//!    compares against `OFFICIAL_MODULE_HASHES` and `~/.config/lily-dashboard/trusted_modules.json`.
//! 3. If any untrusted or modified third-party module is found, the caller presents a
//!    confirmation dialog requiring the user to type `I am not an idiot.` before compiling.
//! 4. Once trusted, generates `src/modules_gen.rs`, merges `// Dashpendencies:` into the
//!    fenced block of `Cargo.toml`, and builds (rolling back on compile failure).

use gtk4::glib;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

pub const CONFIRM_PHRASE: &str = "I am not an idiot.";
pub const CONFIRM_PHRASE_PERMANENT: &str = "I am not an idiot. I am smart!";
const TRUST_ALL_KEY: &str = "__trust_all__";
const DEP_START: &str = "# --- BEGIN MODULE DEPENDENCIES (managed by lily-dashboard) ---";
const DEP_END: &str = "# --- END MODULE DEPENDENCIES ---";

/// Core dependencies already present in Cargo.toml that modules must not duplicate.
const CORE_CRATES: &[&str] = &[
    "gtk4",
    "gtk4-layer-shell",
    "serde",
    "serde_json",
    "sha2",
    "zbus",
];

/// Built-in SHA-256 safe list for official authored modules shipped with lily-dashboard.
/// Populated for each release; any third-party or modified module triggers the trust gate.
pub const OFFICIAL_MODULE_HASHES: &[(&str, &str)] = &[
    (
        "calendar.rs",
        "717002a3de6b3a3f916dc1bdc7f10e35002ce18e865b377d538caa0c5261ca33",
    ),
    (
        "clipboard.rs",
        "c99d7bd70283c989a34720db2a3127b7829433eff347e58b5ee6a13247576428",
    ),
    (
        "drive.rs",
        "f3aa835830a2e6b8790f57df13695a9d2817b90b6cb0c8a3393b1cd5b0403bff",
    ),
    (
        "favorites.rs",
        "37a23ba084c412ec085f2c9bda0c7d507b9d51cec6eb9bd4efaa68257265af08",
    ),
    (
        "launcher.rs",
        "4e5461b305ee9cbbc6fb9dde04602b48873cefeab46b566acdf070ff2e04a5b0",
    ),
    (
        "locker.rs",
        "175c2224715fc512e43480c20fd97c0f9f0ab5295210e40e5b1b8daadfa00102",
    ),
    (
        "music.rs",
        "420161808ca5926e6b6aa3d7af1e14805016c7dcfd07cd7985b0d259f1d68b2e",
    ),
    (
        "passwords.rs",
        "2df87fe52821d95cccb398eac826689ce05a0f37d401c97b461e05e16c81d43a",
    ),
    (
        "plans.rs",
        "3810ff979dd51667089243bfad274b06ec6491c04dddd51b5afe17130e19547b",
    ),
    (
        "scicalc.rs",
        "f68aca522f0de245938dd46ee5c3c05dbe776143fee890abe41be2047f335593",
    ),
    (
        "services.rs",
        "0fbd691f45c6bbdcb49995999a4264494d9945c94dd0b4a47a422ad50f3e4848",
    ),
    (
        "system/mod.rs",
        "1b03eca2db548634509396422ec620a4bc95d90bce3ecd49e604e8c786439c38",
    ),
    (
        "tasks.rs",
        "f5b54095008b3c3038995680c70273108d05a23c5347632412a6e7770903f380",
    ),
    (
        "timers.rs",
        "11027981c465fda7ab8a341118e329e328fc2640854e3ad2086cfa4f4c90b2c3",
    ),
    (
        "usb_drives.rs",
        "a988aea0e95290cb92ce6f6dd359e5f2db5714a6977260d52c5e62f18fb79589",
    ),
];

#[derive(Clone, Debug)]
pub struct ScannedModule {
    pub file_name: String,
    pub mod_ident: String,
    pub id: String,
    pub title: String,
    pub lifecycle: String,
    pub kind: String,
    pub has_system_tab: bool,
    pub system_tab_title: String,
    pub has_init: bool,
    pub has_shutdown: bool,
    pub has_visibility: bool,
    pub has_drawer_state: bool,
    pub has_search: bool,
    pub dashpendencies: Vec<(String, String)>,
    pub sha256: String,
    #[allow(dead_code)]
    pub is_official: bool,
    pub is_trusted: bool,
}

#[derive(Clone, Debug)]
pub struct ModuleScanResult {
    pub modules: Vec<ScannedModule>,
    pub untrusted: Vec<ScannedModule>,
}

pub struct SyncBackup {
    cargo_toml: String,
    modules_gen_rs: Option<String>,
}

fn trusted_file_path() -> PathBuf {
    let dir = glib::user_config_dir().join("lily-dashboard");
    let _ = fs::create_dir_all(&dir);
    dir.join("trusted_modules.json")
}

fn load_trusted_hashes() -> HashMap<String, String> {
    fs::read_to_string(trusted_file_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn trust_modules(mods: &[ScannedModule]) {
    let mut map = load_trusted_hashes();
    for m in mods {
        map.insert(m.file_name.clone(), m.sha256.clone());
    }
    if let Ok(json) = serde_json::to_string_pretty(&map) {
        let _ = fs::write(trusted_file_path(), json);
    }
}

pub fn trust_all_permanently() {
    let mut map = load_trusted_hashes();
    map.insert(TRUST_ALL_KEY.to_string(), "true".to_string());
    if let Ok(json) = serde_json::to_string_pretty(&map) {
        let _ = fs::write(trusted_file_path(), json);
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{:02x}", b));
    }
    out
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
    let mut hasher = Sha256::new();
    for (rel, full_path) in files {
        let bytes = fs::read(&full_path)?;
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(&bytes);
        hasher.update(b"\0");
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{:02x}", b));
    }
    Ok(out)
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
fn parse_dashpendencies_line(raw: &str) -> Vec<(String, String)> {
    let mut items = Vec::new();
    // Split on top-level commas (ignoring commas inside `{ ... }` or `[ ... ]`)
    let mut depth = 0i32;
    let mut start = 0usize;
    let bytes = raw.as_bytes();
    for i in 0..=bytes.len() {
        let at_end = i == bytes.len();
        if !at_end {
            match bytes[i] {
                b'{' | b'[' => depth += 1,
                b'}' | b']' => depth = (depth - 1).max(0),
                _ => {}
            }
        }
        if at_end || (bytes[i] == b',' && depth == 0) {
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
                // Shorthand: `notify 6.1`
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

pub fn scan_modules(repo_path: &Path) -> ModuleScanResult {
    let mod_dir = repo_path.join("modules");
    let trusted_map = load_trusted_hashes();
    let trust_all = trusted_map
        .get(TRUST_ALL_KEY)
        .map(|v| v == "true")
        .unwrap_or(false);
    let mut modules = Vec::new();

    let parse_module_meta = |entry_content: &str,
                             stem: &str,
                             extra_sources: &[String]|
     -> (
        String,
        String,
        String,
        String,
        bool,
        String,
        bool,
        bool,
        bool,
        bool,
        bool,
        bool,
        Vec<(String, String)>,
    ) {
        let mut id = sanitize_ident(stem);
        let mut title = title_case(stem);
        let mut lifecycle = "stateful".to_string();
        let mut kind = "tab".to_string();
        let mut has_system_tab = false;
        let mut system_tab_title = String::new();
        let mut has_init = false;
        let mut has_shutdown = false;
        let mut has_visibility = false;
        let mut has_drawer_state = false;
        let mut has_search = false;
        let mut is_headless = false;
        let mut dashpendencies = Vec::new();

        // Only scan top 40 lines for metadata header comments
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
            } else if let Some(v) = c.strip_prefix("@dash-lifecycle:") {
                let s = v.trim().to_lowercase();
                if matches!(s.as_str(), "stateless" | "stateful" | "visible_only") {
                    lifecycle = s;
                }
            } else if let Some(v) = c.strip_prefix("@dash-kind:") {
                let s = v.trim().to_lowercase();
                if matches!(s.as_str(), "overlay" | "shell") {
                    kind = s;
                }
            } else if let Some(v) = c.strip_prefix("@dash-headless:") {
                if matches!(v.trim().to_lowercase().as_str(), "true" | "1" | "yes") {
                    is_headless = true;
                    kind = "overlay".to_string();
                }
            } else if let Some(v) = c.strip_prefix("@dash-system-tab:") {
                has_system_tab = true;
                system_tab_title = v.trim().to_string();
            } else if c == "@dash-hooks: system_tab" {
                has_system_tab = true;
            } else if let Some(v) = c.strip_prefix("@dash-hooks:") {
                for h in v.split(',').map(|x| x.trim().to_lowercase()) {
                    match h.as_str() {
                        "init" => has_init = true,
                        "shutdown" => has_shutdown = true,
                        "visibility" => has_visibility = true,
                        "drawer_state" => has_drawer_state = true,
                        "search" => has_search = true,
                        "system_tab" => has_system_tab = true,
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

        (
            id,
            title,
            lifecycle,
            kind,
            has_system_tab,
            system_tab_title,
            has_init,
            has_shutdown,
            has_visibility,
            has_drawer_state,
            has_search,
            is_headless,
            dashpendencies,
        )
    };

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

        let mut seen_idents = std::collections::HashSet::new();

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
            for (rel, full) in rs_files {
                if rel != "mod.rs" {
                    if let Ok(b) = fs::read(&full) {
                        extra_sources.push(String::from_utf8_lossy(&b).to_string());
                    }
                }
            }

            let content = String::from_utf8_lossy(&entry_bytes);
            let (
                id,
                title,
                lifecycle,
                kind,
                has_system_tab,
                system_tab_title,
                has_init,
                has_shutdown,
                has_visibility,
                has_drawer_state,
                has_search,
                _is_headless,
                dashpendencies,
            ) = parse_module_meta(&content, &dir_name, &extra_sources);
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
                id,
                title,
                lifecycle,
                kind,
                has_system_tab,
                system_tab_title,
                has_init,
                has_shutdown,
                has_visibility,
                has_drawer_state,
                has_search,
                dashpendencies,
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
            let (
                id,
                title,
                lifecycle,
                kind,
                has_system_tab,
                system_tab_title,
                has_init,
                has_shutdown,
                has_visibility,
                has_drawer_state,
                has_search,
                _is_headless,
                dashpendencies,
            ) = parse_module_meta(&content, &stem, &[]);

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
                id,
                title,
                lifecycle,
                kind,
                has_system_tab,
                system_tab_title,
                has_init,
                has_shutdown,
                has_visibility,
                has_drawer_state,
                has_search,
                dashpendencies,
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

/// Writes `src/modules_gen.rs` and updates the fenced module dependencies block in `Cargo.toml`.
/// Returns a `SyncBackup` so the caller can restore both files if `cargo build` fails.
pub fn sync_modules_to_repo(
    repo_path: &Path,
    modules: &[ScannedModule],
) -> Result<SyncBackup, String> {
    let cargo_path = repo_path.join("Cargo.toml");
    let gen_path = repo_path.join("src").join("modules_gen.rs");

    let old_cargo =
        fs::read_to_string(&cargo_path).map_err(|e| format!("Failed to read Cargo.toml: {}", e))?;
    let old_gen = fs::read_to_string(&gen_path).ok();

    // 1. Generate src/modules_gen.rs
    let mut gen = String::from(
        "// AUTO-GENERATED by lily-dashboard module loader from `modules/*.rs` & `modules/<name>/mod.rs`.\n\
         // Do not edit by hand — drop `.rs` files or `<name>/mod.rs` folders in `modules/` and press Reload Dashboard.\n\n\
         use crate::module_api::{ModuleDescriptor, ModuleLifecycle, ModuleKind};\n\n",
    );

    for m in modules {
        gen.push_str(&format!(
            "#[path = \"../modules/{}\"]\npub mod {};\n",
            m.file_name, m.mod_ident
        ));
        if m.has_system_tab && m.file_name.ends_with("/mod.rs") {
            let sibling = repo_path
                .join("modules")
                .join(&m.mod_ident)
                .join("system_tab.rs");
            if sibling.is_file() {
                gen.push_str(&format!(
                    "#[path = \"../modules/{}/system_tab.rs\"]\npub mod {}_system_tab;\n",
                    m.mod_ident, m.mod_ident
                ));
            }
        }
    }

    gen.push_str("\npub fn all_modules() -> Vec<ModuleDescriptor> {\n    vec![\n");
    for m in modules {
        let lc = match m.lifecycle.as_str() {
            "stateless" => "ModuleLifecycle::Stateless",
            "visible_only" => "ModuleLifecycle::VisibleOnly",
            _ => "ModuleLifecycle::Stateful",
        };
        let init_expr = if m.has_init {
            format!("Some({}::init)", m.mod_ident)
        } else {
            "None".to_string()
        };
        let shut_expr = if m.has_shutdown {
            format!("Some({}::shutdown)", m.mod_ident)
        } else {
            "None".to_string()
        };
        let vis_expr = if m.has_visibility {
            format!("Some({}::set_enabled)", m.mod_ident)
        } else {
            "None".to_string()
        };
        let kind_expr = match m.kind.as_str() {
            "overlay" => "ModuleKind::Overlay",
            "shell" => "ModuleKind::Shell",
            _ => "ModuleKind::Tab",
        };
        let build_expr = if m.kind == "shell" {
            "crate::module_api::shell_placeholder_build".to_string()
        } else {
            format!("{}::build", m.mod_ident)
        };
        let build_shell_expr = if m.kind == "shell" {
            format!("Some({}::build_shell)", m.mod_ident)
        } else {
            "None".to_string()
        };
        let system_expr = if m.has_system_tab {
            format!("Some({}::build_system_tab)", m.mod_ident)
        } else {
            "None".to_string()
        };
        let system_title_expr = if m.system_tab_title.is_empty() {
            "None".to_string()
        } else {
            format!("Some({:?})", m.system_tab_title)
        };
        let drawer_expr = if m.has_drawer_state {
            format!("Some({}::on_drawer_state)", m.mod_ident)
        } else {
            "None".to_string()
        };
        let search_expr = if m.has_search {
            format!("Some({}::register_search)", m.mod_ident)
        } else {
            "None".to_string()
        };
        gen.push_str(&format!(
            "        ModuleDescriptor {{\n\
             \x20           id: {:?},\n\
             \x20           title: {:?},\n\
             \x20           lifecycle: {},\n\
             \x20           kind: {},\n\
             \x20           build_system_tab: {},\n\
             \x20           system_tab_title: {},\n\
             \x20           build: {},\n\
             \x20           build_shell: {},\n\
             \x20           init: {},\n\
             \x20           search: {},\n\
             \x20           shutdown: {},\n\
             \x20           on_visibility: {},\n\
             \x20           on_drawer_state: {},\n\
             \x20       }},\n",
            m.id,
            m.title,
            lc,
            kind_expr,
            system_expr,
            system_title_expr,
            build_expr,
            build_shell_expr,
            init_expr,
            search_expr,
            shut_expr,
            vis_expr,
            drawer_expr
        ));
    }
    gen.push_str("    ]\n}\n");

    fs::write(&gen_path, &gen).map_err(|e| format!("Failed to write src/modules_gen.rs: {}", e))?;

    // 2. Merge Dashpendencies into Cargo.toml fenced block
    let mut deps: BTreeMap<String, String> = BTreeMap::new();
    for m in modules {
        for (k, v) in &m.dashpendencies {
            if !CORE_CRATES.contains(&k.as_str()) {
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

    let new_cargo =
        if let (Some(s_idx), Some(e_idx)) = (old_cargo.find(DEP_START), old_cargo.find(DEP_END)) {
            let end_after = e_idx + DEP_END.len();
            format!(
                "{}{}{}",
                &old_cargo[..s_idx],
                dep_block,
                &old_cargo[end_after..]
            )
        } else {
            format!("{}\n{}\n", old_cargo.trim_end(), dep_block)
        };

    if new_cargo != old_cargo {
        fs::write(&cargo_path, &new_cargo)
            .map_err(|e| format!("Failed to update Cargo.toml: {}", e))?;
    }

    Ok(SyncBackup {
        cargo_toml: old_cargo,
        modules_gen_rs: old_gen,
    })
}

pub fn restore_backup(repo_path: &Path, backup: &SyncBackup) {
    let _ = fs::write(repo_path.join("Cargo.toml"), &backup.cargo_toml);
    let gen_path = repo_path.join("src").join("modules_gen.rs");
    if let Some(ref prev) = backup.modules_gen_rs {
        let _ = fs::write(&gen_path, prev);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_search_hook_is_scanned() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
        let result = scan_modules(repo);
        let clipboard = result
            .modules
            .iter()
            .find(|module| module.id == "clipboard")
            .expect("clipboard module should be scanned");
        assert!(clipboard.has_search);
        assert!(clipboard.is_official);
        let launcher = result
            .modules
            .iter()
            .find(|module| module.id == "run")
            .expect("Run module should be scanned");
        assert!(launcher.is_official);
    }

    #[test]
    fn official_system_folder_module_is_scanned_and_trusted() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
        let res = scan_modules(repo);
        assert!(
            !res.modules.iter().any(|m| m.id == "example"),
            "modules/example should not be loaded as an active module"
        );
        let sys = res
            .modules
            .iter()
            .find(|m| m.id == "system")
            .expect("system folder module should be scanned");
        assert_eq!(sys.file_name, "system/mod.rs");
        assert!(
            sys.is_official,
            "system/mod.rs hash must match OFFICIAL_MODULE_HASHES (got {})",
            sys.sha256
        );
        assert!(sys.is_trusted, "official system module should be trusted");
    }

    #[test]
    fn shell_kind_module_scans_and_generates_descriptor() {
        let tmp = std::env::temp_dir().join(format!(
            "lily_shell_loader_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("modules")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(
            tmp.join("Cargo.toml"),
            "[package]\nname = \"test\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(
            tmp.join("modules/orbital_shell.rs"),
            "// @dash-id: orbital_shell\n\
             // @dash-title: Orbital Shell\n\
             // @dash-kind: shell\n\
             pub fn build_shell(_ctx: &crate::module_api::ShellContext) -> crate::module_api::ShellHandle {\n\
                 crate::module_api::ShellHandle::new(Vec::new())\n\
             }\n",
        )
        .unwrap();

        let res = scan_modules(&tmp);
        let shell_mod = res
            .modules
            .iter()
            .find(|m| m.id == "orbital_shell")
            .expect("shell module should be scanned");
        assert_eq!(shell_mod.kind, "shell");
        assert!(!shell_mod.is_official);

        let _backup = sync_modules_to_repo(&tmp, &res.modules).expect("sync should succeed");
        let generated = fs::read_to_string(tmp.join("src/modules_gen.rs")).unwrap();
        assert!(generated.contains("kind: ModuleKind::Shell,"));
        assert!(generated.contains("build: crate::module_api::shell_placeholder_build,"));
        assert!(generated.contains("build_shell: Some(orbital_shell::build_shell),"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
