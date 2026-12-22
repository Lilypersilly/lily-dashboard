// @dash-id: pacman
// @dash-title: Pacman
// @dash-icon: 󰏗
// @dash-lifecycle: stateful

//! Arch Linux `pacman` GUI wrapper (`Stateful` + 400px `view_detail`).
//!
//! Provides browsing and filtering of installed packages (All / Explicit / Orphans / Foreign),
//! repository search (`pacman -Ss`), update checking (`checkupdates` when available, falling
//! back to `pacman -Qu`), detailed package inspection (`-Qi` / `-Si`) with clickable dependency
//! chips and lazy file-list loading (`-Ql`), file ownership lookup (`-Qo`), pinning via
//! `ModuleStorage`, and safe `pkexec`-authenticated install, reinstall, remove, mark reason,
//! system upgrade (`-Syu`), orphan cleanup (`-Rns`), cache cleaning (`paccache` / `-Sc`), and
//! read-only file integrity verification (`-Qk`) with live streaming output.
//!
//! Strict `0 Hz` idle (`subscription()` returns `Subscription::none()`). Privileged `pkexec`
//! child processes are intentionally never SIGKILLed mid-transaction to avoid corrupting
//! `/var/lib/pacman/db.lck`.

use iced::alignment;
use iced::futures::SinkExt;
use iced::widget::{column, container, mouse_area, row, stack, text, Row, Space};
use iced::{Alignment, Element, Length, Subscription, Task};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::chrome::spawn_blocking_task;
use crate::core::bin_exists;
use crate::core::events::{BusEvent, CoreEvent};
use crate::core::module::{
    DynTabModule, ModuleContext, ModuleKind, ModuleLifecycle, TabMeta, TabModule,
};
use crate::core::storage::ModuleStorage;
use crate::style::widgets::{
    destructive_btn, fav_item_btn, heading, icon_text, line_del_btn, pill_badge, plan_fmt_btn,
    popover_card, primary_btn, recessed_card, score_badge, search_bar, section_header,
    subheading, subnote, sys_card, themed_scrollable, themed_scrollable_end,
};
use crate::style::StyleTokens;

pub const PACMAN_SEARCH_INPUT_ID: &str = "pacman-search-input";
const MAX_TX_LOG_LINES: usize = 500;
const UNFILTERED_DISPLAY_CAP: usize = 80;
const FILTERED_DISPLAY_CAP: usize = 150;
const MAX_DEP_CHIPS: usize = 48;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ViewMode {
    #[default]
    Installed,
    Repos,
    Updates,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum InstalledFilter {
    #[default]
    All,
    Explicit,
    Orphans,
    Foreign,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DetailPaneTab {
    #[default]
    Package,
    Output,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq, Eq)]
pub struct PacmanConfig {
    #[serde(default)]
    pub pinned_packages: BTreeSet<String>,
}

impl PacmanConfig {
    pub fn is_pinned(&self, name: &str) -> bool {
        self.pinned_packages.contains(name)
    }

    pub fn toggle_pin(&mut self, name: &str) -> bool {
        if self.pinned_packages.contains(name) {
            self.pinned_packages.remove(name);
            false
        } else {
            self.pinned_packages.insert(name.to_string());
            true
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPkg {
    pub name: String,
    pub version: String,
    pub description: String,
    pub groups: String,
    pub explicit: bool,
    pub foreign: bool,
    pub orphan: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoPkg {
    pub repo: String,
    pub name: String,
    pub version: String,
    pub groups: String,
    pub installed_tag: Option<String>,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatePkg {
    pub name: String,
    pub old_version: String,
    pub new_version: String,
    pub ignored: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageDetail {
    pub name: String,
    pub version: String,
    pub available_version: Option<String>,
    pub repo: String,
    pub description: String,
    pub url: String,
    pub licenses: String,
    pub groups: String,
    pub depends_on: Vec<String>,
    pub optional_deps: Vec<String>,
    pub required_by: Vec<String>,
    pub installed_size: String,
    pub download_size: String,
    pub packager: String,
    pub build_date: String,
    pub install_date: String,
    pub install_reason: String,
    pub is_installed: bool,
    pub is_explicit: bool,
}

impl PackageDetail {
    fn placeholder(name: &str, is_installed: bool) -> Self {
        Self {
            name: name.to_string(),
            version: "loading...".to_string(),
            available_version: None,
            repo: String::new(),
            description: String::new(),
            url: String::new(),
            licenses: String::new(),
            groups: String::new(),
            depends_on: Vec::new(),
            optional_deps: Vec::new(),
            required_by: Vec::new(),
            installed_size: String::new(),
            download_size: String::new(),
            packager: String::new(),
            build_date: String::new(),
            install_date: String::new(),
            install_reason: String::new(),
            is_installed,
            is_explicit: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowMenuTarget {
    pub name: String,
    pub version: String,
    pub repo: String,
    pub is_installed: bool,
    pub is_explicit: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PacmanAction {
    Install(String),
    Reinstall(String),
    Remove(String),
    RemoveWithDeps(String),
    MarkExplicit(String),
    MarkAsDep(String),
    SystemUpgrade,
    RemoveOrphans(Vec<String>),
    CleanCache,
    VerifyInstalled,
}

impl PacmanAction {
    pub fn title(&self) -> String {
        match self {
            Self::Install(p) => format!("Install {}", p),
            Self::Reinstall(p) => format!("Reinstall {}", p),
            Self::Remove(p) => format!("Remove {}", p),
            Self::RemoveWithDeps(p) => format!("Remove {} + deps", p),
            Self::MarkExplicit(p) => format!("Mark {} as explicit", p),
            Self::MarkAsDep(p) => format!("Mark {} as dependency", p),
            Self::SystemUpgrade => "Full system upgrade".to_string(),
            Self::RemoveOrphans(list) => format!("Remove {} orphan package(s)", list.len()),
            Self::CleanCache => "Clean package cache".to_string(),
            Self::VerifyInstalled => "Verify installed files".to_string(),
        }
    }

    pub fn is_destructive(&self) -> bool {
        matches!(
            self,
            Self::Remove(_) | Self::RemoveWithDeps(_) | Self::RemoveOrphans(_) | Self::CleanCache
        )
    }

    pub fn is_privileged(&self) -> bool {
        !matches!(self, Self::VerifyInstalled)
    }

    pub fn needs_confirmation(&self) -> bool {
        self.is_privileged()
    }

    pub fn build_command(&self) -> Result<(String, Vec<String>), String> {
        let check_pkg = |p: &str| -> Result<String, String> {
            if is_valid_pkg_name(p) {
                Ok(p.to_string())
            } else {
                Err(format!("Invalid package name: '{}'", p))
            }
        };

        let s = |v: &str| v.to_string();

        match self {
            Self::Install(p) => Ok((
                s("pkexec"),
                vec![s("pacman"), s("-S"), s("--noconfirm"), s("--"), check_pkg(p)?],
            )),
            Self::Reinstall(p) => Ok((
                s("pkexec"),
                vec![s("pacman"), s("-S"), s("--noconfirm"), s("--"), check_pkg(p)?],
            )),
            Self::Remove(p) => Ok((
                s("pkexec"),
                vec![s("pacman"), s("-R"), s("--noconfirm"), s("--"), check_pkg(p)?],
            )),
            Self::RemoveWithDeps(p) => Ok((
                s("pkexec"),
                vec![s("pacman"), s("-Rs"), s("--noconfirm"), s("--"), check_pkg(p)?],
            )),
            Self::MarkExplicit(p) => Ok((
                s("pkexec"),
                vec![
                    s("pacman"),
                    s("-D"),
                    s("--asexplicit"),
                    s("--"),
                    check_pkg(p)?,
                ],
            )),
            Self::MarkAsDep(p) => Ok((
                s("pkexec"),
                vec![s("pacman"), s("-D"), s("--asdeps"), s("--"), check_pkg(p)?],
            )),
            Self::SystemUpgrade => Ok((
                s("pkexec"),
                vec![s("pacman"), s("-Syu"), s("--noconfirm")],
            )),
            Self::RemoveOrphans(list) => {
                if list.is_empty() {
                    return Err("No orphan packages to remove.".to_string());
                }
                let mut args = vec![s("pacman"), s("-Rns"), s("--noconfirm"), s("--")];
                for p in list {
                    args.push(check_pkg(p)?);
                }
                Ok((s("pkexec"), args))
            }
            Self::CleanCache => {
                if bin_exists("paccache") {
                    Ok((s("pkexec"), vec![s("paccache"), s("-r")]))
                } else {
                    Ok((
                        s("pkexec"),
                        vec![s("pacman"), s("-Sc"), s("--noconfirm")],
                    ))
                }
            }
            Self::VerifyInstalled => Ok((s("pacman"), vec![s("-Qk")])),
        }
    }

    pub fn command_preview(&self) -> String {
        match self.build_command() {
            Ok((prog, args)) => {
                let mut parts = Vec::with_capacity(args.len() + 1);
                parts.push(prog);
                parts.extend(args);
                parts.join(" ")
            }
            Err(err) => err,
        }
    }
}

// =============================================================================
// VALIDATION & PURE PARSERS
// =============================================================================

pub fn is_valid_pkg_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('-') {
        return false;
    }
    name.bytes().all(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'_' | b'+' | b'-')
    })
}

pub fn strip_dep_constraint(dep: &str) -> &str {
    let trimmed = dep.trim();
    for sep in [">=", "<=", "=", ">", "<"] {
        if let Some((head, _)) = trimmed.split_once(sep) {
            return head.trim();
        }
    }
    trimmed
}

fn parse_name_list_set(stdout: &str) -> HashSet<String> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_header_groups(rest: &str) -> String {
    if let Some(start) = rest.find('(') {
        if let Some(end) = rest[start + 1..].find(')') {
            return rest[start + 1..start + 1 + end].trim().to_string();
        }
    }
    String::new()
}

fn parse_header_installed_tag(rest: &str) -> Option<String> {
    if let Some(start) = rest.find('[') {
        if let Some(end) = rest[start + 1..].find(']') {
            let tag = rest[start + 1..start + 1 + end].trim();
            if tag.starts_with("installed") {
                return Some(tag.to_string());
            }
        }
    }
    None
}

pub fn parse_pacman_qs(
    stdout: &str,
    explicit: &HashSet<String>,
    foreign: &HashSet<String>,
    orphans: &HashSet<String>,
) -> Vec<InstalledPkg> {
    let mut pkgs: Vec<InstalledPkg> = Vec::new();
    for line in stdout.lines() {
        if line.starts_with(char::is_whitespace) {
            if let Some(last) = pkgs.last_mut() {
                let desc = line.trim();
                if !desc.is_empty() {
                    if last.description.is_empty() {
                        last.description = desc.to_string();
                    } else {
                        last.description.push(' ');
                        last.description.push_str(desc);
                    }
                }
            }
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((repo_and_name, after_token)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let name = repo_and_name
            .split_once('/')
            .map(|(_, n)| n)
            .unwrap_or(repo_and_name);
        if name.is_empty() {
            continue;
        }
        let after_trim = after_token.trim_start();
        let (version, rest) = after_trim
            .split_once(char::is_whitespace)
            .unwrap_or((after_trim, ""));
        let groups = parse_header_groups(rest);
        pkgs.push(InstalledPkg {
            name: name.to_string(),
            version: version.to_string(),
            description: String::new(),
            groups,
            explicit: explicit.contains(name),
            foreign: foreign.contains(name),
            orphan: orphans.contains(name),
        });
    }
    pkgs
}

pub fn parse_pacman_ss(stdout: &str) -> Vec<RepoPkg> {
    let mut pkgs: Vec<RepoPkg> = Vec::new();
    for line in stdout.lines() {
        if line.starts_with(char::is_whitespace) {
            if let Some(last) = pkgs.last_mut() {
                let desc = line.trim();
                if !desc.is_empty() {
                    if last.description.is_empty() {
                        last.description = desc.to_string();
                    } else {
                        last.description.push(' ');
                        last.description.push_str(desc);
                    }
                }
            }
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((repo_and_name, after_token)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let Some((repo, name)) = repo_and_name.split_once('/') else {
            continue;
        };
        if repo.is_empty() || name.is_empty() {
            continue;
        }
        let after_trim = after_token.trim_start();
        let (version, rest) = after_trim
            .split_once(char::is_whitespace)
            .unwrap_or((after_trim, ""));
        let groups = parse_header_groups(rest);
        let installed_tag = parse_header_installed_tag(rest);
        pkgs.push(RepoPkg {
            repo: repo.to_string(),
            name: name.to_string(),
            version: version.to_string(),
            groups,
            installed_tag,
            description: String::new(),
        });
    }
    pkgs
}

pub fn parse_pacman_qu(stdout: &str) -> Vec<UpdatePkg> {
    let mut updates = Vec::new();
    for line in stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 4 && parts[2] == "->" {
            let ignored = parts.get(4..).is_some_and(|tail| {
                tail.iter()
                    .any(|tok| tok.eq_ignore_ascii_case("[ignored]"))
            });
            updates.push(UpdatePkg {
                name: parts[0].to_string(),
                old_version: parts[1].to_string(),
                new_version: parts[3].to_string(),
                ignored,
            });
        }
    }
    updates
}

pub fn parse_pacman_info(stdout: &str, is_installed: bool) -> Option<PackageDetail> {
    let mut detail = PackageDetail {
        name: String::new(),
        version: String::new(),
        available_version: None,
        repo: if is_installed {
            "local".to_string()
        } else {
            String::new()
        },
        description: String::new(),
        url: String::new(),
        licenses: String::new(),
        groups: String::new(),
        depends_on: Vec::new(),
        optional_deps: Vec::new(),
        required_by: Vec::new(),
        installed_size: String::new(),
        download_size: String::new(),
        packager: String::new(),
        build_date: String::new(),
        install_date: String::new(),
        install_reason: String::new(),
        is_installed,
        is_explicit: false,
    };

    let mut current_key = String::new();
    let mut raw_depends = Vec::new();
    let mut raw_required_by = Vec::new();

    for line in stdout.lines() {
        if line.trim().is_empty() {
            if !detail.name.is_empty() {
                break;
            }
            continue;
        }
        if line.starts_with(char::is_whitespace) {
            let val = line.trim();
            if !val.is_empty() && val != "None" {
                match current_key.as_str() {
                    "Depends On" => raw_depends.extend(val.split_whitespace().map(str::to_string)),
                    "Optional Deps" => detail.optional_deps.push(val.to_string()),
                    "Required By" => {
                        raw_required_by.extend(val.split_whitespace().map(str::to_string))
                    }
                    "Description" => {
                        detail.description.push(' ');
                        detail.description.push_str(val);
                    }
                    _ => {}
                }
            }
            continue;
        }

        let Some((key_raw, val_raw)) = line.split_once(':') else {
            continue;
        };
        let key = key_raw.trim();
        let val = val_raw.trim();
        current_key = key.to_string();

        let is_none = val.is_empty() || val == "None";
        match key {
            "Repository" => {
                if !is_none {
                    detail.repo = val.to_string();
                }
            }
            "Name" => detail.name = val.to_string(),
            "Version" => detail.version = val.to_string(),
            "Description" => detail.description = if is_none { String::new() } else { val.to_string() },
            "URL" => detail.url = if is_none { String::new() } else { val.to_string() },
            "Licenses" => detail.licenses = if is_none { String::new() } else { val.to_string() },
            "Groups" => detail.groups = if is_none { String::new() } else { val.to_string() },
            "Depends On" => {
                if !is_none {
                    raw_depends.extend(val.split_whitespace().map(str::to_string));
                }
            }
            "Optional Deps" => {
                if !is_none {
                    detail.optional_deps.push(val.to_string());
                }
            }
            "Required By" => {
                if !is_none {
                    raw_required_by.extend(val.split_whitespace().map(str::to_string));
                }
            }
            "Installed Size" => detail.installed_size = if is_none { String::new() } else { val.to_string() },
            "Download Size" => detail.download_size = if is_none { String::new() } else { val.to_string() },
            "Packager" => detail.packager = if is_none { String::new() } else { val.to_string() },
            "Build Date" => detail.build_date = if is_none { String::new() } else { val.to_string() },
            "Install Date" => detail.install_date = if is_none { String::new() } else { val.to_string() },
            "Install Reason" => {
                detail.install_reason = if is_none { String::new() } else { val.to_string() };
                detail.is_explicit = val.to_ascii_lowercase().contains("explicitly installed");
            }
            _ => {}
        }
    }

    if detail.name.is_empty() {
        return None;
    }

    detail.depends_on = raw_depends
        .into_iter()
        .filter(|s| !s.is_empty() && s != "None")
        .collect();
    detail.required_by = raw_required_by
        .into_iter()
        .filter(|s| !s.is_empty() && s != "None")
        .collect();

    Some(detail)
}

pub fn parse_pacman_ql(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            trimmed
                .split_once(char::is_whitespace)
                .map(|(_, path)| path.trim().to_string())
                .filter(|p| !p.is_empty())
        })
        .collect()
}

pub fn parse_pacman_qo(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some((_, tail)) = trimmed.split_once(" is owned by ") {
            let pkg = tail.split_whitespace().next()?;
            if !pkg.is_empty() {
                return Some(pkg.to_string());
            }
        }
    }
    None
}

// =============================================================================
// OFF-THREAD PACMAN BACKEND
// =============================================================================

fn pacman_ro_cmd() -> Command {
    let mut cmd = Command::new("pacman");
    cmd.env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn run_pacman_stdout(args: &[&str]) -> String {
    pacman_ro_cmd()
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default()
}

fn fetch_installed_packages() -> Vec<InstalledPkg> {
    let (qs_out, qeq_out, qmq_out, qdtq_out) = std::thread::scope(|s| {
        let h_qs = s.spawn(|| run_pacman_stdout(&["-Qs"]));
        let h_qeq = s.spawn(|| run_pacman_stdout(&["-Qeq"]));
        let h_qmq = s.spawn(|| run_pacman_stdout(&["-Qmq"]));
        let h_qdtq = s.spawn(|| run_pacman_stdout(&["-Qdtq"]));
        (
            h_qs.join().unwrap_or_default(),
            h_qeq.join().unwrap_or_default(),
            h_qmq.join().unwrap_or_default(),
            h_qdtq.join().unwrap_or_default(),
        )
    });

    let explicit = parse_name_list_set(&qeq_out);
    let foreign = parse_name_list_set(&qmq_out);
    let orphans = parse_name_list_set(&qdtq_out);
    let mut pkgs = parse_pacman_qs(&qs_out, &explicit, &foreign, &orphans);
    pkgs.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
    pkgs
}

fn search_repo_packages(query: &str) -> Result<Vec<RepoPkg>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let out = pacman_ro_cmd()
        .args(["-Ss", "--", q])
        .output()
        .map_err(|e| format!("Failed to run pacman -Ss: {}", e))?;

    let stdout = String::from_utf8_lossy(&out.stdout);
    if !stdout.trim().is_empty() {
        return Ok(parse_pacman_ss(&stdout));
    }
    // Exit code 1 means "no matches found" in pacman -Ss.
    if out.status.success() || matches!(out.status.code(), Some(1 | 2)) {
        return Ok(Vec::new());
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if stderr.is_empty() {
        format!("pacman -Ss failed (exit {:?})", out.status.code())
    } else {
        stderr
    })
}

fn fetch_updates() -> (Vec<UpdatePkg>, bool) {
    let used_checkupdates = bin_exists("checkupdates");
    let output = if used_checkupdates {
        Command::new("checkupdates")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
    } else {
        pacman_ro_cmd().args(["-Qu"]).output()
    };

    let Ok(out) = output else {
        return (Vec::new(), used_checkupdates);
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    if stdout.trim().is_empty() && matches!(out.status.code(), Some(0 | 1 | 2)) {
        return (Vec::new(), used_checkupdates);
    }
    (parse_pacman_qu(&stdout), used_checkupdates)
}

fn fetch_package_detail(name: &str, updates_hint: Option<String>) -> Result<PackageDetail, String> {
    if !is_valid_pkg_name(name) {
        return Err(format!("Invalid package name: '{}'", name));
    }
    let qi = pacman_ro_cmd()
        .args(["-Qi", "--", name])
        .output()
        .map_err(|e| format!("Failed to invoke pacman -Qi: {}", e))?;

    if qi.status.success() {
        let stdout = String::from_utf8_lossy(&qi.stdout);
        if let Some(mut detail) = parse_pacman_info(&stdout, true) {
            if let Ok(si) = pacman_ro_cmd().args(["-Si", "--", name]).output() {
                if si.status.success() {
                    let si_out = String::from_utf8_lossy(&si.stdout);
                    if let Some(sync_detail) = parse_pacman_info(&si_out, false) {
                        if !sync_detail.repo.is_empty() {
                            detail.repo = sync_detail.repo;
                        }
                        if !sync_detail.download_size.is_empty() {
                            detail.download_size = sync_detail.download_size;
                        }
                        if !sync_detail.version.is_empty() && sync_detail.version != detail.version
                        {
                            detail.available_version = Some(sync_detail.version);
                        }
                    }
                }
            }
            if detail.available_version.is_none() {
                detail.available_version = updates_hint;
            }
            return Ok(detail);
        }
    }

    let si = pacman_ro_cmd()
        .args(["-Si", "--", name])
        .output()
        .map_err(|e| format!("Failed to invoke pacman -Si: {}", e))?;
    if si.status.success() {
        let stdout = String::from_utf8_lossy(&si.stdout);
        if let Some(detail) = parse_pacman_info(&stdout, false) {
            return Ok(detail);
        }
    }

    Err(format!("Package '{}' not found.", name))
}

fn fetch_package_files(name: &str) -> Result<Vec<String>, String> {
    if !is_valid_pkg_name(name) {
        return Err(format!("Invalid package name: '{}'", name));
    }
    let out = pacman_ro_cmd()
        .args(["-Ql", "--", name])
        .output()
        .map_err(|e| format!("Failed to invoke pacman -Ql: {}", e))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("Could not list files for '{}'.", name)
        } else {
            stderr
        });
    }
    Ok(parse_pacman_ql(&String::from_utf8_lossy(&out.stdout)))
}

fn lookup_file_owner(path: &str) -> Result<String, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("Enter a file path to look up.".to_string());
    }
    let out = pacman_ro_cmd()
        .args(["-Qo", "--", trimmed])
        .output()
        .map_err(|e| format!("Failed to invoke pacman -Qo: {}", e))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if let Some(pkg) = parse_pacman_qo(&stdout) {
        return Ok(pkg);
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if stderr.is_empty() {
        format!("No package owns '{}'.", trimmed)
    } else {
        stderr
    })
}

fn copy_to_clipboard(content: &str) {
    if !bin_exists("wl-copy") {
        return;
    }
    if let Ok(mut child) = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(content.as_bytes());
        }
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

fn run_action_stream(
    gen: u64,
    action: PacmanAction,
    readonly_child_slot: Arc<Mutex<Option<Child>>>,
) -> Task<PacmanMsg> {
    let title = action.title();
    let is_privileged = action.is_privileged();
    let cmd_res = action.build_command();

    Task::stream(iced::stream::channel(
        64,
        move |mut output: iced::futures::channel::mpsc::Sender<PacmanMsg>| async move {
            let (tx, mut rx) = iced::futures::channel::mpsc::unbounded::<PacmanMsg>();
            std::thread::spawn(move || {
                let (prog, args) = match cmd_res {
                    Ok(pair) => pair,
                    Err(err) => {
                        let _ = tx.unbounded_send(PacmanMsg::TxLine { gen, line: err });
                        let _ = tx.unbounded_send(PacmanMsg::TxFinished {
                            gen,
                            exit_code: Some(1),
                            title,
                            is_privileged,
                        });
                        return;
                    }
                };

                let mut cmd = Command::new(&prog);
                cmd.args(&args)
                    .env("LC_ALL", "C")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());

                let mut child = match cmd.spawn() {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx.unbounded_send(PacmanMsg::TxLine {
                            gen,
                            line: format!("Failed to spawn {}: {}", prog, e),
                        });
                        let _ = tx.unbounded_send(PacmanMsg::TxFinished {
                            gen,
                            exit_code: None,
                            title,
                            is_privileged,
                        });
                        return;
                    }
                };

                let stdout = child.stdout.take();
                let stderr = child.stderr.take();

                // Only retain read-only child handles for safe cancellation.
                // Never SIGKILL privileged pkexec pacman mid-transaction.
                if !is_privileged {
                    if let Ok(mut slot) = readonly_child_slot.lock() {
                        *slot = Some(child);
                    }
                    let tx_out = tx.clone();
                    let h_out = stdout.map(|out| {
                        std::thread::spawn(move || {
                            for line in BufReader::new(out).lines().map_while(Result::ok) {
                                let _ = tx_out.unbounded_send(PacmanMsg::TxLine { gen, line });
                            }
                        })
                    });
                    let tx_err = tx.clone();
                    let h_err = stderr.map(|err| {
                        std::thread::spawn(move || {
                            for line in BufReader::new(err).lines().map_while(Result::ok) {
                                let _ = tx_err.unbounded_send(PacmanMsg::TxLine { gen, line });
                            }
                        })
                    });
                    if let Some(h) = h_out {
                        let _ = h.join();
                    }
                    if let Some(h) = h_err {
                        let _ = h.join();
                    }
                    let exit_code = readonly_child_slot
                        .lock()
                        .ok()
                        .and_then(|mut s| s.take())
                        .and_then(|mut c| c.wait().ok())
                        .and_then(|st| st.code());
                    let _ = tx.unbounded_send(PacmanMsg::TxFinished {
                        gen,
                        exit_code,
                        title,
                        is_privileged,
                    });
                } else {
                    let tx_out = tx.clone();
                    let h_out = stdout.map(|out| {
                        std::thread::spawn(move || {
                            for line in BufReader::new(out).lines().map_while(Result::ok) {
                                let _ = tx_out.unbounded_send(PacmanMsg::TxLine { gen, line });
                            }
                        })
                    });
                    let tx_err = tx.clone();
                    let h_err = stderr.map(|err| {
                        std::thread::spawn(move || {
                            for line in BufReader::new(err).lines().map_while(Result::ok) {
                                let _ = tx_err.unbounded_send(PacmanMsg::TxLine { gen, line });
                            }
                        })
                    });
                    if let Some(h) = h_out {
                        let _ = h.join();
                    }
                    if let Some(h) = h_err {
                        let _ = h.join();
                    }
                    let exit_code = child.wait().ok().and_then(|st| st.code());
                    let _ = tx.unbounded_send(PacmanMsg::TxFinished {
                        gen,
                        exit_code,
                        title,
                        is_privileged,
                    });
                }
            });

            use iced::futures::StreamExt;
            while let Some(msg) = rx.next().await {
                if output.send(msg).await.is_err() {
                    break;
                }
            }
        },
    ))
}

// =============================================================================
// MESSAGES & STATE
// =============================================================================

#[derive(Clone, Debug)]
pub enum PacmanMsg {
    SetMode(ViewMode),
    SetInstalledFilter(InstalledFilter),
    SetDetailTab(DetailPaneTab),
    SearchChanged(String),
    SubmitSearch,
    RefreshAll,
    RefreshUpdates,
    InstalledLoaded {
        gen: u64,
        pkgs: Vec<InstalledPkg>,
    },
    RepoSearchLoaded {
        gen: u64,
        result: Result<Vec<RepoPkg>, String>,
    },
    UpdatesLoaded {
        gen: u64,
        updates: Vec<UpdatePkg>,
        used_checkupdates: bool,
    },
    SelectPackage {
        name: String,
        is_installed: bool,
    },
    DetailLoaded {
        gen: u64,
        result: Result<PackageDetail, String>,
    },
    RefreshDetail,
    CloseDetail,
    LoadFiles,
    FilesLoaded {
        gen: u64,
        name: String,
        result: Result<Vec<String>, String>,
    },
    LookupOwner(String),
    OwnerResolved(Result<String, String>),
    TogglePin(String),
    OpenRowMenu(RowMenuTarget),
    CloseRowMenu,
    ToggleToolsMenu,
    CloseToolsMenu,
    RequestAction(PacmanAction),
    CancelConfirm,
    ConfirmAction,
    OpenTxPane,
    TxLine {
        gen: u64,
        line: String,
    },
    TxFinished {
        gen: u64,
        exit_code: Option<i32>,
        title: String,
        is_privileged: bool,
    },
    CancelReadonlyTx,
    ClearTxOutput,
    CopyTxOutput,
    ResetCopiedBadge(u64),
    Persisted,
}

pub struct PacmanTab {
    storage: ModuleStorage,
    cfg: PacmanConfig,
    pacman_available: bool,
    mode: ViewMode,
    installed_filter: InstalledFilter,
    detail_tab: DetailPaneTab,
    search_query: String,
    installed: Vec<InstalledPkg>,
    installed_loading: bool,
    installed_loaded_once: bool,
    repo_results: Vec<RepoPkg>,
    repo_loading: bool,
    repo_last_query: String,
    updates: Vec<UpdatePkg>,
    updates_loading: bool,
    updates_used_checkupdates: bool,
    selected_pkg: Option<String>,
    detail: Option<PackageDetail>,
    detail_loading: bool,
    detail_error: Option<String>,
    detail_files: Option<Vec<String>>,
    detail_files_loading: bool,
    detail_files_error: Option<String>,
    show_tx_pane: bool,
    tx_running: bool,
    tx_is_privileged: bool,
    tx_title: String,
    tx_cmd_preview: String,
    tx_logs: VecDeque<String>,
    tx_last_exit: Option<i32>,
    readonly_child: Arc<Mutex<Option<Child>>>,
    menu_target: Option<RowMenuTarget>,
    tools_menu_open: bool,
    confirm_action: Option<PacmanAction>,
    status_note: Option<String>,
    copied_feedback: bool,
    copy_gen: u64,
    installed_gen: u64,
    repo_gen: u64,
    updates_gen: u64,
    detail_gen: u64,
    files_gen: u64,
    tx_gen: u64,
    last_badge: Option<String>,
}

impl PacmanTab {
    pub fn new() -> Self {
        let storage = ModuleStorage::new("pacman", false);
        let cfg: PacmanConfig = storage.load().unwrap_or_default();
        Self {
            storage,
            cfg,
            pacman_available: bin_exists("pacman"),
            mode: ViewMode::Installed,
            installed_filter: InstalledFilter::All,
            detail_tab: DetailPaneTab::Package,
            search_query: String::new(),
            installed: Vec::new(),
            installed_loading: false,
            installed_loaded_once: false,
            repo_results: Vec::new(),
            repo_loading: false,
            repo_last_query: String::new(),
            updates: Vec::new(),
            updates_loading: false,
            updates_used_checkupdates: bin_exists("checkupdates"),
            selected_pkg: None,
            detail: None,
            detail_loading: false,
            detail_error: None,
            detail_files: None,
            detail_files_loading: false,
            detail_files_error: None,
            show_tx_pane: false,
            tx_running: false,
            tx_is_privileged: false,
            tx_title: String::new(),
            tx_cmd_preview: String::new(),
            tx_logs: VecDeque::new(),
            tx_last_exit: None,
            readonly_child: Arc::new(Mutex::new(None)),
            menu_target: None,
            tools_menu_open: false,
            confirm_action: None,
            status_note: None,
            copied_feedback: false,
            copy_gen: 0,
            installed_gen: 1,
            repo_gen: 1,
            updates_gen: 1,
            detail_gen: 1,
            files_gen: 1,
            tx_gen: 1,
            last_badge: None,
        }
    }

    fn sync_badge(&mut self, ctx: &mut ModuleContext<'_>) {
        let next = if self.tx_running {
            Some("...".to_string())
        } else if !self.updates.is_empty() {
            Some(self.updates.len().to_string())
        } else {
            None
        };
        if next != self.last_badge {
            self.last_badge = next.clone();
            ctx.events.publish(CoreEvent::SidebarBadgeChanged {
                tab_id: "pacman".to_string(),
                badge: next,
            });
        }
    }

    fn trigger_installed_scan(&mut self) -> Task<PacmanMsg> {
        self.installed_gen = self.installed_gen.wrapping_add(1);
        self.installed_loading = true;
        let gen = self.installed_gen;
        spawn_blocking_task(move || {
            let pkgs = fetch_installed_packages();
            PacmanMsg::InstalledLoaded { gen, pkgs }
        })
    }

    fn trigger_updates_scan(&mut self) -> Task<PacmanMsg> {
        self.updates_gen = self.updates_gen.wrapping_add(1);
        self.updates_loading = true;
        let gen = self.updates_gen;
        spawn_blocking_task(move || {
            let (updates, used_checkupdates) = fetch_updates();
            PacmanMsg::UpdatesLoaded {
                gen,
                updates,
                used_checkupdates,
            }
        })
    }

    fn trigger_repo_search(&mut self, query: String) -> Task<PacmanMsg> {
        let trimmed = query.trim().to_string();
        if trimmed.is_empty() {
            self.repo_results.clear();
            self.repo_last_query.clear();
            self.repo_loading = false;
            return Task::none();
        }
        self.repo_gen = self.repo_gen.wrapping_add(1);
        self.repo_loading = true;
        self.repo_last_query = trimmed.clone();
        let gen = self.repo_gen;
        spawn_blocking_task(move || {
            let result = search_repo_packages(&trimmed);
            PacmanMsg::RepoSearchLoaded { gen, result }
        })
    }

    fn trigger_detail_fetch(&mut self, name: String, is_installed: bool) -> Task<PacmanMsg> {
        self.detail_gen = self.detail_gen.wrapping_add(1);
        self.detail_loading = true;
        self.detail_error = None;
        self.detail = Some(PackageDetail::placeholder(&name, is_installed));
        self.detail_files = None;
        self.detail_files_loading = false;
        self.detail_files_error = None;
        let updates_hint = self
            .updates
            .iter()
            .find(|u| u.name == name)
            .map(|u| u.new_version.clone());
        let gen = self.detail_gen;
        spawn_blocking_task(move || {
            let result = fetch_package_detail(&name, updates_hint);
            PacmanMsg::DetailLoaded { gen, result }
        })
    }

    fn start_action(&mut self, action: PacmanAction, ctx: &mut ModuleContext<'_>) -> Task<PacmanMsg> {
        if self.tx_running {
            self.status_note = Some("Another pacman operation is already running.".to_string());
            return Task::none();
        }
        self.tx_gen = self.tx_gen.wrapping_add(1);
        let gen = self.tx_gen;
        self.tx_running = true;
        self.tx_is_privileged = action.is_privileged();
        self.tx_title = action.title();
        self.tx_cmd_preview = action.command_preview();
        self.tx_logs.clear();
        self.tx_last_exit = None;
        self.copied_feedback = false;
        self.show_tx_pane = true;
        self.detail_tab = DetailPaneTab::Output;
        self.status_note = Some(format!("Running: {}...", self.tx_title));
        self.sync_badge(ctx);
        run_action_stream(gen, action, Arc::clone(&self.readonly_child))
    }

    fn cancel_readonly_child(&self) {
        if let Ok(mut slot) = self.readonly_child.lock() {
            if let Some(mut child) = slot.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn orphan_names(&self) -> Vec<String> {
        self.installed
            .iter()
            .filter(|p| p.orphan)
            .map(|p| p.name.clone())
            .collect()
    }

    fn installed_counts(&self) -> (usize, usize, usize, usize) {
        let mut explicit = 0usize;
        let mut orphans = 0usize;
        let mut foreign = 0usize;
        for p in &self.installed {
            if p.explicit {
                explicit += 1;
            }
            if p.orphan {
                orphans += 1;
            }
            if p.foreign {
                foreign += 1;
            }
        }
        (self.installed.len(), explicit, orphans, foreign)
    }

    fn filtered_installed(&self) -> (Vec<&InstalledPkg>, Vec<&InstalledPkg>) {
        let q = self.search_query.trim().to_ascii_lowercase();
        let mut pinned = Vec::new();
        let mut others = Vec::new();
        for p in &self.installed {
            let filter_ok = match self.installed_filter {
                InstalledFilter::All => true,
                InstalledFilter::Explicit => p.explicit,
                InstalledFilter::Orphans => p.orphan,
                InstalledFilter::Foreign => p.foreign,
            };
            if !filter_ok {
                continue;
            }
            if !q.is_empty()
                && !p.name.to_ascii_lowercase().contains(&q)
                && !p.description.to_ascii_lowercase().contains(&q)
                && !p.groups.to_ascii_lowercase().contains(&q)
            {
                continue;
            }
            if self.cfg.is_pinned(&p.name) {
                pinned.push(p);
            } else {
                others.push(p);
            }
        }
        (pinned, others)
    }

    fn filtered_updates(&self) -> Vec<&UpdatePkg> {
        let q = self.search_query.trim().to_ascii_lowercase();
        self.updates
            .iter()
            .filter(|u| q.is_empty() || u.name.to_ascii_lowercase().contains(&q))
            .collect()
    }

    fn persist_config(&self) -> Task<PacmanMsg> {
        self.storage.save_debounced(&self.cfg, PacmanMsg::Persisted)
    }
}

impl Default for PacmanTab {
    fn default() -> Self {
        Self::new()
    }
}

impl TabModule for PacmanTab {
    type Message = PacmanMsg;

    fn meta(&self) -> TabMeta {
        TabMeta {
            id: "pacman",
            title: "Pacman",
            icon: "󰏗",
            lifecycle: ModuleLifecycle::Stateful,
            kind: ModuleKind::Tab,
            system_tab_title: None,
            has_detail_pane: true,
        }
    }

    fn has_detail_pane(&self) -> bool {
        self.selected_pkg.is_some() || self.show_tx_pane
    }

    fn badge(&self) -> Option<String> {
        self.last_badge.clone()
    }

    fn primary_input_id(&self, _search_first: bool) -> Option<&'static str> {
        Some(PACMAN_SEARCH_INPUT_ID)
    }

    fn on_show(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.pacman_available = bin_exists("pacman");
        if !self.pacman_available {
            return Task::none();
        }
        if !self.installed_loaded_once && !self.installed_loading {
            return Task::batch([
                self.trigger_installed_scan(),
                self.trigger_updates_scan(),
            ]);
        }
        Task::none()
    }

    fn on_hide(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.menu_target = None;
        self.tools_menu_open = false;
        self.confirm_action = None;
        Task::none()
    }

    fn shutdown(&mut self) {
        self.storage.flush();
        self.cancel_readonly_child();
    }

    fn on_event(
        &mut self,
        event: &BusEvent,
        _ctx: &mut ModuleContext<'_>,
    ) -> Task<Self::Message> {
        if let BusEvent::Core(CoreEvent::DrawerToggled(false)) = event {
            self.menu_target = None;
            self.tools_menu_open = false;
            self.confirm_action = None;
        }
        Task::none()
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        match msg {
            PacmanMsg::SetMode(mode) => {
                if self.mode != mode {
                    self.mode = mode;
                    self.menu_target = None;
                    self.tools_menu_open = false;
                    ctx.play_sound("button_click");
                }
                Task::none()
            }
            PacmanMsg::SetInstalledFilter(filter) => {
                self.installed_filter = filter;
                ctx.play_sound("button_click");
                Task::none()
            }
            PacmanMsg::SetDetailTab(tab) => {
                self.detail_tab = tab;
                ctx.play_sound("button_click");
                Task::none()
            }
            PacmanMsg::SearchChanged(q) => {
                self.search_query = q;
                Task::none()
            }
            PacmanMsg::SubmitSearch => {
                if self.mode == ViewMode::Repos {
                    ctx.play_sound("button_click");
                    self.trigger_repo_search(self.search_query.clone())
                } else if self.mode == ViewMode::Installed
                    && self.search_query.trim().starts_with('/')
                {
                    let path = self.search_query.trim().to_string();
                    ctx.play_sound("button_click");
                    self.status_note = Some(format!("Looking up owner of {}...", path));
                    spawn_blocking_task(move || PacmanMsg::OwnerResolved(lookup_file_owner(&path)))
                } else {
                    Task::none()
                }
            }
            PacmanMsg::RefreshAll => {
                self.pacman_available = bin_exists("pacman");
                if !self.pacman_available {
                    return Task::none();
                }
                ctx.play_sound("button_click");
                let mut tasks = vec![
                    self.trigger_installed_scan(),
                    self.trigger_updates_scan(),
                ];
                if self.mode == ViewMode::Repos && !self.repo_last_query.is_empty() {
                    tasks.push(self.trigger_repo_search(self.repo_last_query.clone()));
                }
                if let Some(name) = self.selected_pkg.clone() {
                    let is_inst = self.installed.iter().any(|p| p.name == name);
                    tasks.push(self.trigger_detail_fetch(name, is_inst));
                }
                Task::batch(tasks)
            }
            PacmanMsg::RefreshUpdates => {
                ctx.play_sound("button_click");
                self.trigger_updates_scan()
            }
            PacmanMsg::InstalledLoaded { gen, pkgs } => {
                if gen == self.installed_gen {
                    self.installed = pkgs;
                    self.installed_loading = false;
                    self.installed_loaded_once = true;
                }
                Task::none()
            }
            PacmanMsg::RepoSearchLoaded { gen, result } => {
                if gen == self.repo_gen {
                    self.repo_loading = false;
                    match result {
                        Ok(list) => {
                            let count = list.len();
                            self.repo_results = list;
                            self.status_note = Some(format!(
                                "Found {} repo package(s) for '{}'.",
                                count, self.repo_last_query
                            ));
                        }
                        Err(err) => {
                            self.repo_results.clear();
                            self.status_note = Some(err);
                        }
                    }
                }
                Task::none()
            }
            PacmanMsg::UpdatesLoaded {
                gen,
                updates,
                used_checkupdates,
            } => {
                if gen == self.updates_gen {
                    self.updates = updates;
                    self.updates_loading = false;
                    self.updates_used_checkupdates = used_checkupdates;
                    self.sync_badge(ctx);
                }
                Task::none()
            }
            PacmanMsg::SelectPackage { name, is_installed } => {
                let opening = !TabModule::has_detail_pane(self);
                self.menu_target = None;
                self.tools_menu_open = false;
                self.selected_pkg = Some(name.clone());
                self.detail_tab = DetailPaneTab::Package;
                ctx.play_sound(if opening { "pane_open" } else { "button_click" });
                let installed_flag =
                    is_installed || self.installed.iter().any(|p| p.name == name);
                self.trigger_detail_fetch(name, installed_flag)
            }
            PacmanMsg::DetailLoaded { gen, result } => {
                if gen == self.detail_gen {
                    self.detail_loading = false;
                    match result {
                        Ok(d) => {
                            self.detail = Some(d);
                            self.detail_error = None;
                        }
                        Err(err) => {
                            self.detail_error = Some(err);
                        }
                    }
                }
                Task::none()
            }
            PacmanMsg::RefreshDetail => {
                ctx.play_sound("button_click");
                if let Some(name) = self.selected_pkg.clone() {
                    let is_inst = self.installed.iter().any(|p| p.name == name);
                    self.trigger_detail_fetch(name, is_inst)
                } else {
                    Task::none()
                }
            }
            PacmanMsg::CloseDetail => {
                self.selected_pkg = None;
                self.detail = None;
                self.detail_error = None;
                self.detail_files = None;
                self.detail_files_loading = false;
                self.detail_files_error = None;
                self.show_tx_pane = false;
                ctx.play_sound("pane_close");
                Task::none()
            }
            PacmanMsg::LoadFiles => {
                let Some(name) = self.selected_pkg.clone() else {
                    return Task::none();
                };
                self.files_gen = self.files_gen.wrapping_add(1);
                let gen = self.files_gen;
                self.detail_files_loading = true;
                self.detail_files_error = None;
                ctx.play_sound("button_click");
                spawn_blocking_task(move || {
                    let result = fetch_package_files(&name);
                    PacmanMsg::FilesLoaded { gen, name, result }
                })
            }
            PacmanMsg::FilesLoaded { gen, name, result } => {
                if gen == self.files_gen
                    && self.selected_pkg.as_deref() == Some(name.as_str())
                {
                    self.detail_files_loading = false;
                    match result {
                        Ok(files) => {
                            self.detail_files = Some(files);
                            self.detail_files_error = None;
                        }
                        Err(err) => {
                            self.detail_files_error = Some(err);
                        }
                    }
                }
                Task::none()
            }
            PacmanMsg::LookupOwner(path) => {
                ctx.play_sound("button_click");
                self.status_note = Some(format!("Looking up owner of {}...", path));
                spawn_blocking_task(move || PacmanMsg::OwnerResolved(lookup_file_owner(&path)))
            }
            PacmanMsg::OwnerResolved(res) => match res {
                Ok(pkg) => {
                    self.status_note = Some(format!("Owned by '{}'.", pkg));
                    let opening = !TabModule::has_detail_pane(self);
                    self.selected_pkg = Some(pkg.clone());
                    self.detail_tab = DetailPaneTab::Package;
                    ctx.play_sound(if opening { "pane_open" } else { "button_click" });
                    self.trigger_detail_fetch(pkg, true)
                }
                Err(err) => {
                    self.status_note = Some(err);
                    Task::none()
                }
            },
            PacmanMsg::TogglePin(name) => {
                self.menu_target = None;
                let now_pinned = self.cfg.toggle_pin(&name);
                self.status_note = Some(if now_pinned {
                    format!("Pinned {}.", name)
                } else {
                    format!("Unpinned {}.", name)
                });
                ctx.play_sound("button_click");
                self.persist_config()
            }
            PacmanMsg::OpenRowMenu(target) => {
                self.tools_menu_open = false;
                self.menu_target = Some(target);
                Task::none()
            }
            PacmanMsg::CloseRowMenu => {
                self.menu_target = None;
                Task::none()
            }
            PacmanMsg::ToggleToolsMenu => {
                self.menu_target = None;
                self.tools_menu_open = !self.tools_menu_open;
                ctx.play_sound("button_click");
                Task::none()
            }
            PacmanMsg::CloseToolsMenu => {
                self.tools_menu_open = false;
                Task::none()
            }
            PacmanMsg::RequestAction(action) => {
                self.menu_target = None;
                self.tools_menu_open = false;
                if self.tx_running {
                    self.status_note =
                        Some("Another pacman operation is already running.".to_string());
                    return Task::none();
                }
                if let Err(err) = action.build_command() {
                    self.status_note = Some(err);
                    return Task::none();
                }
                if action.needs_confirmation() {
                    ctx.play_sound(if action.is_destructive() {
                        "destructive_click"
                    } else {
                        "button_click"
                    });
                    self.confirm_action = Some(action);
                    Task::none()
                } else {
                    ctx.play_sound("button_click");
                    self.start_action(action, ctx)
                }
            }
            PacmanMsg::CancelConfirm => {
                self.confirm_action = None;
                Task::none()
            }
            PacmanMsg::ConfirmAction => {
                let Some(action) = self.confirm_action.take() else {
                    return Task::none();
                };
                ctx.play_sound(if action.is_destructive() {
                    "destructive_click"
                } else {
                    "button_click"
                });
                self.start_action(action, ctx)
            }
            PacmanMsg::OpenTxPane => {
                self.tools_menu_open = false;
                self.menu_target = None;
                self.show_tx_pane = true;
                self.detail_tab = DetailPaneTab::Output;
                ctx.play_sound("pane_open");
                Task::none()
            }
            PacmanMsg::TxLine { gen, line } => {
                if gen == self.tx_gen {
                    if self.tx_logs.len() >= MAX_TX_LOG_LINES {
                        self.tx_logs.pop_front();
                    }
                    self.tx_logs.push_back(line);
                }
                Task::none()
            }
            PacmanMsg::TxFinished {
                gen,
                exit_code,
                title,
                is_privileged,
            } => {
                if gen != self.tx_gen {
                    return Task::none();
                }
                self.tx_running = false;
                self.tx_last_exit = exit_code;
                self.status_note = Some(match exit_code {
                    Some(0) => format!("Done: {}.", title),
                    Some(126) => "Authentication cancelled.".to_string(),
                    Some(code) => format!("{} exited with code {}.", title, code),
                    None => format!("{} ended (cancelled or terminated).", title),
                });
                self.sync_badge(ctx);

                if is_privileged {
                    let mut tasks = vec![
                        self.trigger_installed_scan(),
                        self.trigger_updates_scan(),
                    ];
                    if self.mode == ViewMode::Repos && !self.repo_last_query.is_empty() {
                        tasks.push(self.trigger_repo_search(self.repo_last_query.clone()));
                    }
                    if let Some(name) = self.selected_pkg.clone() {
                        let is_inst = self.installed.iter().any(|p| p.name == name);
                        tasks.push(self.trigger_detail_fetch(name, is_inst));
                    }
                    return Task::batch(tasks);
                }
                Task::none()
            }
            PacmanMsg::CancelReadonlyTx => {
                if self.tx_running && !self.tx_is_privileged {
                    self.cancel_readonly_child();
                    self.status_note = Some("Cancelling verification...".to_string());
                    ctx.play_sound("destructive_click");
                }
                Task::none()
            }
            PacmanMsg::ClearTxOutput => {
                if !self.tx_running {
                    self.tx_logs.clear();
                    self.tx_title.clear();
                    self.tx_cmd_preview.clear();
                    self.tx_last_exit = None;
                    self.show_tx_pane = false;
                    self.detail_tab = DetailPaneTab::Package;
                }
                Task::none()
            }
            PacmanMsg::CopyTxOutput => {
                let text = self
                    .tx_logs
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n");
                copy_to_clipboard(&text);
                self.copied_feedback = true;
                self.copy_gen = self.copy_gen.wrapping_add(1);
                let gen = self.copy_gen;
                self.status_note = Some("Copied output log to clipboard.".to_string());
                ctx.play_sound("button_click");
                spawn_blocking_task(move || {
                    std::thread::sleep(Duration::from_millis(1200));
                    PacmanMsg::ResetCopiedBadge(gen)
                })
            }
            PacmanMsg::ResetCopiedBadge(gen) => {
                if gen == self.copy_gen {
                    self.copied_feedback = false;
                }
                Task::none()
            }
            PacmanMsg::Persisted => Task::none(),
        }
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        if !self.pacman_available {
            return sys_card(
                tokens,
                column![
                    row![
                        icon_text(tokens, "󰀦", 14.0).color(tokens.accent2(1.0)),
                        subheading(tokens, "pacman not found"),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                    subnote(
                        tokens,
                        "This module wraps Arch Linux's `pacman` package manager, which is not available in PATH."
                    ),
                ]
                .spacing(6),
            )
            .into();
        }

        let (total_count, _exp_count, orphan_count, foreign_count) = self.installed_counts();

        let header_badge = if !self.updates.is_empty() {
            format!("{} upd", self.updates.len())
        } else {
            format!("{} pkg", total_count)
        };

        let mut upgrade_btn = plan_fmt_btn(
            tokens,
            text("Upgrade").size(tokens.fs(11.0)),
            !self.updates.is_empty(),
            PacmanMsg::RequestAction(PacmanAction::SystemUpgrade),
        );
        if self.tx_running {
            upgrade_btn = upgrade_btn.disabled(true);
        }

        let hdr_row = row![
            icon_text(tokens, "󰏗", 15.0).color(tokens.accent2(1.0)),
            section_header(tokens, "PACMAN"),
            pill_badge(tokens, header_badge),
            Space::new().width(Length::Fill),
            upgrade_btn,
            plan_fmt_btn(
                tokens,
                text("Tools").size(tokens.fs(11.0)),
                self.tools_menu_open,
                PacmanMsg::ToggleToolsMenu,
            ),
            line_del_btn(tokens, "Refresh", PacmanMsg::RefreshAll),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let mode_row = row![
            plan_fmt_btn(
                tokens,
                text(format!("Installed ({})", total_count)).size(tokens.fs(12.0)),
                self.mode == ViewMode::Installed,
                PacmanMsg::SetMode(ViewMode::Installed),
            )
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text("Repos").size(tokens.fs(12.0)),
                self.mode == ViewMode::Repos,
                PacmanMsg::SetMode(ViewMode::Repos),
            )
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text(format!("Updates ({})", self.updates.len())).size(tokens.fs(12.0)),
                self.mode == ViewMode::Updates,
                PacmanMsg::SetMode(ViewMode::Updates),
            )
            .width(Length::Fill),
        ]
        .spacing(6);

        let mut root_col = column![hdr_row, mode_row]
            .spacing(8)
            .width(Length::Fill)
            .height(Length::Fill);

        if self.mode == ViewMode::Installed {
            let sub_filters = row![
                plan_fmt_btn(
                    tokens,
                    text("All").size(tokens.fs(11.0)),
                    self.installed_filter == InstalledFilter::All,
                    PacmanMsg::SetInstalledFilter(InstalledFilter::All),
                )
                .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text("Explicit").size(tokens.fs(11.0)),
                    self.installed_filter == InstalledFilter::Explicit,
                    PacmanMsg::SetInstalledFilter(InstalledFilter::Explicit),
                )
                .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text(format!("Orphans ({})", orphan_count)).size(tokens.fs(11.0)),
                    self.installed_filter == InstalledFilter::Orphans,
                    PacmanMsg::SetInstalledFilter(InstalledFilter::Orphans),
                )
                .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text(format!("Foreign ({})", foreign_count)).size(tokens.fs(11.0)),
                    self.installed_filter == InstalledFilter::Foreign,
                    PacmanMsg::SetInstalledFilter(InstalledFilter::Foreign),
                )
                .width(Length::Fill),
            ]
            .spacing(5);
            root_col = root_col.push(sub_filters);

            if self.installed_filter == InstalledFilter::Orphans && orphan_count > 0 {
                let mut rm_orphans = destructive_btn(
                    tokens,
                    format!("Remove All Orphans (-Rns) [{}]", orphan_count),
                    PacmanMsg::RequestAction(PacmanAction::RemoveOrphans(self.orphan_names())),
                )
                .width(Length::Fill);
                if self.tx_running {
                    rm_orphans = rm_orphans.disabled(true);
                }
                root_col = root_col.push(rm_orphans);
            }
        } else if self.mode == ViewMode::Updates {
            let source_note = if self.updates_used_checkupdates {
                "Source: checkupdates (safe, does not touch local sync db)."
            } else {
                "Source: local sync db (pacman -Qu; install pacman-contrib for checkupdates)."
            };
            let mut upg_all = primary_btn(
                tokens,
                "Upgrade All (-Syu)",
                PacmanMsg::RequestAction(PacmanAction::SystemUpgrade),
            )
            .width(Length::Fill);
            if self.tx_running {
                upg_all = upg_all.disabled(true);
            }
            root_col = root_col.push(sys_card(
                tokens,
                column![
                    row![
                        plan_fmt_btn(
                            tokens,
                            text(if self.updates_loading {
                                "Checking..."
                            } else {
                                "Check Updates"
                            })
                            .size(tokens.fs(12.0)),
                            false,
                            PacmanMsg::RefreshUpdates,
                        )
                        .width(Length::Fill),
                        upg_all,
                    ]
                    .spacing(6),
                    subnote(tokens, source_note),
                ]
                .spacing(6),
            ));
        }

        let placeholder = match self.mode {
            ViewMode::Installed => "Filter installed or paste /path for -Qo...",
            ViewMode::Repos => "Search repositories (press Enter)...",
            ViewMode::Updates => "Filter available updates...",
        };
        let search_el = search_bar(
            tokens,
            placeholder,
            &self.search_query,
            Some(PACMAN_SEARCH_INPUT_ID),
            PacmanMsg::SearchChanged,
            Some(PacmanMsg::SubmitSearch),
        );
        if self.mode == ViewMode::Repos {
            root_col = root_col.push(
                row![
                    container(search_el).width(Length::Fill),
                    primary_btn(tokens, "Search", PacmanMsg::SubmitSearch),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            );
        } else {
            root_col = root_col.push(search_el);
        }

        let q_trim = self.search_query.trim();
        if self.mode == ViewMode::Installed && q_trim.starts_with('/') {
            root_col = root_col.push(
                plan_fmt_btn(
                    tokens,
                    text(format!("Who owns {}? (-Qo)", q_trim)).size(tokens.fs(12.0)),
                    false,
                    PacmanMsg::LookupOwner(q_trim.to_string()),
                )
                .width(Length::Fill),
            );
        }

        if (self.tx_running || !self.tx_logs.is_empty()) && !self.show_tx_pane {
            let banner_label = if self.tx_running {
                format!("Running: {}", self.tx_title)
            } else {
                format!("Last action: {}", self.tx_title)
            };
            root_col = root_col.push(recessed_card(
                tokens,
                row![
                    icon_text(tokens, if self.tx_running { "󰔟" } else { "󰄬" }, 13.0)
                        .color(tokens.accent2(1.0)),
                    text(banner_label)
                        .size(tokens.fs(12.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("View Output").size(tokens.fs(11.0)),
                        false,
                        PacmanMsg::OpenTxPane,
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            ));
        }

        if let Some(ref note) = self.status_note {
            root_col = root_col.push(subnote(tokens, note.as_str()));
        }

        let list_col = match self.mode {
            ViewMode::Installed => self.view_installed_list(tokens),
            ViewMode::Repos => self.view_repo_list(tokens),
            ViewMode::Updates => self.view_updates_list(tokens),
        };
        root_col = root_col.push(themed_scrollable(tokens, list_col).height(Length::Fill));

        let base: Element<'a, PacmanMsg> = root_col.into();

        // Inline stack! overlays (never xdg_popup). Priority: confirm > tools > row menu.
        if let Some(ref action) = self.confirm_action {
            return self.view_confirm_overlay(tokens, base, action);
        }
        if self.tools_menu_open {
            return self.view_tools_overlay(tokens, base, orphan_count);
        }
        if let Some(ref target) = self.menu_target {
            return self.view_row_menu_overlay(tokens, base, target);
        }
        base
    }

    fn view_detail<'a>(&'a self, tokens: &'a StyleTokens) -> Option<Element<'a, Self::Message>> {
        if !TabModule::has_detail_pane(self) {
            return None;
        }

        let has_pkg = self.selected_pkg.is_some();
        let has_tx = self.tx_running || !self.tx_logs.is_empty() || self.show_tx_pane;
        let show_tabs = has_pkg && has_tx;

        let active_tab = if show_tabs {
            self.detail_tab
        } else if has_pkg {
            DetailPaneTab::Package
        } else {
            DetailPaneTab::Output
        };

        let mut pane = column![].spacing(8).width(Length::Fill).height(Length::Fill);

        if show_tabs {
            pane = pane.push(
                row![
                    plan_fmt_btn(
                        tokens,
                        text("Package").size(tokens.fs(12.0)),
                        active_tab == DetailPaneTab::Package,
                        PacmanMsg::SetDetailTab(DetailPaneTab::Package),
                    )
                    .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text(if self.tx_running {
                            "Output ●"
                        } else {
                            "Output"
                        })
                        .size(tokens.fs(12.0)),
                        active_tab == DetailPaneTab::Output,
                        PacmanMsg::SetDetailTab(DetailPaneTab::Output),
                    )
                    .width(Length::Fill),
                ]
                .spacing(6),
            );
        }

        let body: Element<'a, PacmanMsg> = match active_tab {
            DetailPaneTab::Package => self.view_package_detail_body(tokens),
            DetailPaneTab::Output => self.view_tx_output_body(tokens),
        };

        Some(pane.push(body).into())
    }

    fn subscription(&self, _drawer_open: bool) -> Subscription<Self::Message> {
        // Strict 0 Hz idle: streaming transactions run inside Task::stream().
        Subscription::none()
    }
}

impl PacmanTab {
    fn view_installed_list<'a>(
        &'a self,
        tokens: &'a StyleTokens,
    ) -> iced::widget::Column<'a, PacmanMsg> {
        let mut col = column![].spacing(6);
        if self.installed_loading && self.installed.is_empty() {
            return col.push(
                container(subnote(tokens, "Loading installed packages..."))
                    .padding([18, 8])
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center),
            );
        }

        let (pinned, others) = self.filtered_installed();
        let selected_name = self.selected_pkg.as_deref();
        let cap = if self.search_query.trim().is_empty() {
            UNFILTERED_DISPLAY_CAP
        } else {
            FILTERED_DISPLAY_CAP
        };

        if !pinned.is_empty() {
            col = col.push(section_header(tokens, "PINNED PACKAGES"));
            for p in &pinned {
                let is_sel = selected_name == Some(p.name.as_str());
                col = col.push(self.view_installed_row(tokens, p, true, is_sel));
            }
        }

        if !others.is_empty() {
            if !pinned.is_empty() {
                col = col.push(Space::new().height(4));
            }
            let hdr = if others.len() > cap {
                format!(
                    "PACKAGES (SHOWING {} OF {} — SEARCH TO FILTER)",
                    cap,
                    others.len()
                )
            } else {
                format!("PACKAGES ({})", others.len())
            };
            col = col.push(section_header(tokens, &hdr));
            for p in others.into_iter().take(cap) {
                let is_sel = selected_name == Some(p.name.as_str());
                col = col.push(self.view_installed_row(tokens, p, false, is_sel));
            }
        } else if pinned.is_empty() {
            let msg = if self.search_query.trim().is_empty() {
                "No packages in this filter."
            } else {
                "No installed packages match your filter."
            };
            col = col.push(
                container(subnote(tokens, msg))
                    .padding([18, 8])
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center),
            );
        }

        col
    }

    fn view_installed_row<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        pkg: &'a InstalledPkg,
        pinned: bool,
        selected: bool,
    ) -> Element<'a, PacmanMsg> {
        let mut tags = Vec::new();
        if pinned {
            tags.push("PIN");
        }
        if pkg.orphan {
            tags.push("ORPHAN");
        } else if pkg.foreign {
            tags.push("FOREIGN");
        } else if pkg.explicit {
            tags.push("EXPL");
        }
        let badge = if tags.is_empty() {
            pkg.version.clone()
        } else {
            format!("{} • {}", tags.join(" "), pkg.version)
        };

        let glyph = if pkg.orphan {
            "󰀨"
        } else if pkg.foreign {
            "󰏗"
        } else if pkg.explicit {
            "●"
        } else {
            "○"
        };

        let sel_fg = tokens.on_selection_fg();
        let top_row = row![
            icon_text(tokens, glyph, 12.0).color(if selected {
                sel_fg
            } else if pkg.orphan {
                tokens.accent(1.0)
            } else if pkg.explicit {
                tokens.contrast_accent2()
            } else {
                tokens.fg_muted()
            }),
            text(&pkg.name).size(tokens.fs(13.0)).width(Length::Fill),
            if selected {
                text(badge)
                    .font(tokens.mono_font_bold())
                    .size(tokens.fs(11.0))
                    .color(sel_fg)
                    .into()
            } else {
                score_badge(tokens, badge)
            },
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let desc = if pkg.description.is_empty() {
            "No description.".to_string()
        } else {
            pkg.description.clone()
        };
        let sub_el: Element<'a, PacmanMsg> = if selected {
            text(desc)
                .size(tokens.fs(11.0))
                .color(iced::Color { a: 0.90, ..sel_fg })
                .into()
        } else {
            subnote(tokens, desc)
        };

        let btn = fav_item_btn(
            tokens,
            column![top_row, sub_el].spacing(2),
            selected,
            PacmanMsg::SelectPackage {
                name: pkg.name.clone(),
                is_installed: true,
            },
        )
        .width(Length::Fill);

        mouse_area(btn)
            .on_right_press(PacmanMsg::OpenRowMenu(RowMenuTarget {
                name: pkg.name.clone(),
                version: pkg.version.clone(),
                repo: if pkg.foreign {
                    "foreign".to_string()
                } else {
                    "local".to_string()
                },
                is_installed: true,
                is_explicit: pkg.explicit,
            }))
            .into()
    }

    fn view_repo_list<'a>(
        &'a self,
        tokens: &'a StyleTokens,
    ) -> iced::widget::Column<'a, PacmanMsg> {
        let mut col = column![].spacing(6);
        if self.repo_loading {
            return col.push(
                container(subnote(tokens, "Searching repositories..."))
                    .padding([18, 8])
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center),
            );
        }
        if self.repo_results.is_empty() {
            let msg = if self.repo_last_query.is_empty() {
                "Type a package name and press Enter or Search (pacman -Ss)."
            } else {
                "No repository packages matched your search."
            };
            return col.push(
                container(subnote(tokens, msg))
                    .padding([18, 8])
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center),
            );
        }

        let selected_name = self.selected_pkg.as_deref();
        let cap = FILTERED_DISPLAY_CAP;
        let hdr = if self.repo_results.len() > cap {
            format!(
                "REPOS (SHOWING {} OF {})",
                cap,
                self.repo_results.len()
            )
        } else {
            format!("REPOS ({})", self.repo_results.len())
        };
        col = col.push(section_header(tokens, &hdr));

        for pkg in self.repo_results.iter().take(cap) {
            let is_installed = pkg.installed_tag.is_some();
            let is_sel = selected_name == Some(pkg.name.as_str());
            let is_explicit = self
                .installed
                .iter()
                .find(|p| p.name == pkg.name)
                .map(|p| p.explicit)
                .unwrap_or(false);
            let sel_fg = tokens.on_selection_fg();
            let badge = if let Some(ref tag) = pkg.installed_tag {
                format!("{} • {}", pkg.repo, tag)
            } else {
                format!("{} • {}", pkg.repo, pkg.version)
            };

            let top_row = row![
                icon_text(tokens, if is_installed { "●" } else { "○" }, 12.0).color(if is_sel {
                    sel_fg
                } else if is_installed {
                    tokens.contrast_accent2()
                } else {
                    tokens.fg_muted()
                }),
                text(&pkg.name).size(tokens.fs(13.0)).width(Length::Fill),
                if is_sel {
                    text(badge)
                        .font(tokens.mono_font_bold())
                        .size(tokens.fs(11.0))
                        .color(sel_fg)
                        .into()
                } else {
                    score_badge(tokens, badge)
                },
            ]
            .spacing(6)
            .align_y(Alignment::Center);

            let sub_el: Element<'a, PacmanMsg> = if is_sel {
                text(&pkg.description)
                    .size(tokens.fs(11.0))
                    .color(iced::Color { a: 0.90, ..sel_fg })
                    .into()
            } else {
                subnote(tokens, &pkg.description)
            };

            let btn = fav_item_btn(
                tokens,
                column![top_row, sub_el].spacing(2),
                is_sel,
                PacmanMsg::SelectPackage {
                    name: pkg.name.clone(),
                    is_installed,
                },
            )
            .width(Length::Fill);

            col = col.push(
                mouse_area(btn).on_right_press(PacmanMsg::OpenRowMenu(RowMenuTarget {
                    name: pkg.name.clone(),
                    version: pkg.version.clone(),
                    repo: pkg.repo.clone(),
                    is_installed,
                    is_explicit,
                })),
            );
        }

        col
    }

    fn view_updates_list<'a>(
        &'a self,
        tokens: &'a StyleTokens,
    ) -> iced::widget::Column<'a, PacmanMsg> {
        let mut col = column![].spacing(6);
        if self.updates_loading && self.updates.is_empty() {
            return col.push(
                container(subnote(tokens, "Checking for updates..."))
                    .padding([18, 8])
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center),
            );
        }

        let items = self.filtered_updates();
        if items.is_empty() {
            let msg = if self.updates.is_empty() {
                "System appears up to date."
            } else {
                "No updates match your filter."
            };
            return col.push(
                container(subnote(tokens, msg))
                    .padding([18, 8])
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center),
            );
        }

        col = col.push(section_header(
            tokens,
            &format!("AVAILABLE UPDATES ({})", items.len()),
        ));
        let selected_name = self.selected_pkg.as_deref();
        for upd in items {
            let is_sel = selected_name == Some(upd.name.as_str());
            let sel_fg = tokens.on_selection_fg();
            let ver_str = if upd.ignored {
                format!("{} -> {} [ignored]", upd.old_version, upd.new_version)
            } else {
                format!("{} -> {}", upd.old_version, upd.new_version)
            };
            let content = row![
                icon_text(tokens, "󰚰", 12.0).color(if is_sel {
                    sel_fg
                } else {
                    tokens.contrast_accent2()
                }),
                text(&upd.name).size(tokens.fs(13.0)).width(Length::Fill),
                if is_sel {
                    text(ver_str)
                        .font(tokens.mono_font_bold())
                        .size(tokens.fs(11.0))
                        .color(sel_fg)
                        .into()
                } else {
                    score_badge(tokens, ver_str)
                },
            ]
            .spacing(6)
            .align_y(Alignment::Center);

            let btn = fav_item_btn(
                tokens,
                content,
                is_sel,
                PacmanMsg::SelectPackage {
                    name: upd.name.clone(),
                    is_installed: true,
                },
            )
            .width(Length::Fill);

            let is_explicit = self
                .installed
                .iter()
                .find(|p| p.name == upd.name)
                .map(|p| p.explicit)
                .unwrap_or(false);
            col = col.push(
                mouse_area(btn).on_right_press(PacmanMsg::OpenRowMenu(RowMenuTarget {
                    name: upd.name.clone(),
                    version: upd.new_version.clone(),
                    repo: "update".to_string(),
                    is_installed: true,
                    is_explicit,
                })),
            );
        }

        col
    }

    fn view_package_detail_body<'a>(
        &'a self,
        tokens: &'a StyleTokens,
    ) -> Element<'a, PacmanMsg> {
        let Some(pkg_name) = self.selected_pkg.as_deref() else {
            return subnote(tokens, "Select a package to inspect.");
        };

        let top_bar = row![
            container(heading(tokens, pkg_name)).width(Length::Fill),
            line_del_btn(tokens, "Refresh", PacmanMsg::RefreshDetail),
            line_del_btn(tokens, "×", PacmanMsg::CloseDetail),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        if let Some(ref err) = self.detail_error {
            return column![
                top_bar,
                sys_card(tokens, subnote(tokens, err.as_str())),
            ]
            .spacing(8)
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
        }

        let Some(ref detail) = self.detail else {
            return column![
                top_bar,
                sys_card(tokens, subnote(tokens, "Loading package info...")),
            ]
            .spacing(8)
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
        };

        let kv_row = |k: &'static str, v: String| -> Element<'a, PacmanMsg> {
            row![
                subnote(tokens, k),
                Space::new().width(Length::Fill),
                text(v)
                    .size(tokens.fs(11.0))
                    .color(tokens.accent2(0.95)),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into()
        };

        let mut meta_col = column![].spacing(4);
        if !detail.description.is_empty() {
            meta_col = meta_col.push(
                text(&detail.description)
                    .size(tokens.fs(12.0))
                    .color(tokens.fg_main()),
            );
        }
        meta_col = meta_col.push(kv_row("Version", detail.version.clone()));
        if let Some(ref avail) = detail.available_version {
            meta_col = meta_col.push(kv_row("Available", avail.clone()));
        }
        if !detail.repo.is_empty() {
            meta_col = meta_col.push(kv_row("Repository", detail.repo.clone()));
        }
        if !detail.download_size.is_empty() {
            meta_col = meta_col.push(kv_row("Download", detail.download_size.clone()));
        }
        if !detail.installed_size.is_empty() {
            meta_col = meta_col.push(kv_row("Installed Size", detail.installed_size.clone()));
        }
        if !detail.install_reason.is_empty() {
            meta_col = meta_col.push(kv_row("Reason", detail.install_reason.clone()));
        }
        if !detail.install_date.is_empty() {
            meta_col = meta_col.push(kv_row("Installed", detail.install_date.clone()));
        }
        if !detail.licenses.is_empty() {
            meta_col = meta_col.push(kv_row("Licenses", detail.licenses.clone()));
        }
        if !detail.url.is_empty() {
            meta_col = meta_col.push(
                text(&detail.url)
                    .size(tokens.fs(11.0))
                    .color(tokens.fg_muted()),
            );
        }

        let mut scroll_col = column![sys_card(tokens, meta_col)].spacing(8);

        // Actions
        let is_pinned = self.cfg.is_pinned(&detail.name);
        if detail.is_installed {
            let mut reinstall_btn = primary_btn(
                tokens,
                "Reinstall (-S)",
                PacmanMsg::RequestAction(PacmanAction::Reinstall(detail.name.clone())),
            )
            .width(Length::Fill);
            let mut rm_btn = destructive_btn(
                tokens,
                "Remove (-R)",
                PacmanMsg::RequestAction(PacmanAction::Remove(detail.name.clone())),
            )
            .width(Length::Fill);
            let mut rm_deps_btn = destructive_btn(
                tokens,
                "Remove + Deps (-Rs)",
                PacmanMsg::RequestAction(PacmanAction::RemoveWithDeps(detail.name.clone())),
            )
            .width(Length::Fill);
            let mut reason_btn = plan_fmt_btn(
                tokens,
                text(if detail.is_explicit {
                    "Mark as Dep"
                } else {
                    "Mark Explicit"
                })
                .size(tokens.fs(11.0)),
                false,
                PacmanMsg::RequestAction(if detail.is_explicit {
                    PacmanAction::MarkAsDep(detail.name.clone())
                } else {
                    PacmanAction::MarkExplicit(detail.name.clone())
                }),
            )
            .width(Length::Fill);
            if self.tx_running || self.detail_loading {
                reinstall_btn = reinstall_btn.disabled(true);
                rm_btn = rm_btn.disabled(true);
                rm_deps_btn = rm_deps_btn.disabled(true);
                reason_btn = reason_btn.disabled(true);
            }
            scroll_col = scroll_col
                .push(row![reinstall_btn, rm_btn].spacing(6))
                .push(
                    row![
                        rm_deps_btn,
                        reason_btn,
                        plan_fmt_btn(
                            tokens,
                            text(if is_pinned { "Pinned" } else { "Pin" }).size(tokens.fs(11.0)),
                            is_pinned,
                            PacmanMsg::TogglePin(detail.name.clone()),
                        ),
                    ]
                    .spacing(6),
                );
        } else {
            let mut inst_btn = primary_btn(
                tokens,
                "Install (-S)",
                PacmanMsg::RequestAction(PacmanAction::Install(detail.name.clone())),
            )
            .width(Length::Fill);
            if self.tx_running || self.detail_loading {
                inst_btn = inst_btn.disabled(true);
            }
            scroll_col = scroll_col.push(
                row![
                    inst_btn,
                    plan_fmt_btn(
                        tokens,
                        text(if is_pinned { "Pinned" } else { "Pin" }).size(tokens.fs(11.0)),
                        is_pinned,
                        PacmanMsg::TogglePin(detail.name.clone()),
                    ),
                ]
                .spacing(6),
            );
        }

        // Clickable Depends On chips
        if !detail.depends_on.is_empty() {
            let mut chips: Vec<Element<'a, PacmanMsg>> = Vec::new();
            for raw_dep in detail.depends_on.iter().take(MAX_DEP_CHIPS) {
                let target = strip_dep_constraint(raw_dep).to_string();
                let is_inst = self.installed.iter().any(|p| p.name == target);
                chips.push(
                    plan_fmt_btn(
                        tokens,
                        text(raw_dep.as_str()).size(tokens.fs(10.0)),
                        false,
                        PacmanMsg::SelectPackage {
                            name: target,
                            is_installed: is_inst,
                        },
                    )
                    .into(),
                );
            }
            scroll_col = scroll_col.push(sys_card(
                tokens,
                column![
                    section_header(
                        tokens,
                        &format!("DEPENDS ON ({})", detail.depends_on.len()),
                    ),
                    Row::with_children(chips).spacing(4).wrap(),
                ]
                .spacing(6),
            ));
        }

        // Clickable Required By chips
        if !detail.required_by.is_empty() {
            let mut chips: Vec<Element<'a, PacmanMsg>> = Vec::new();
            for raw_req in detail.required_by.iter().take(MAX_DEP_CHIPS) {
                let target = strip_dep_constraint(raw_req).to_string();
                let is_inst = self.installed.iter().any(|p| p.name == target);
                chips.push(
                    plan_fmt_btn(
                        tokens,
                        text(raw_req.as_str()).size(tokens.fs(10.0)),
                        false,
                        PacmanMsg::SelectPackage {
                            name: target,
                            is_installed: is_inst,
                        },
                    )
                    .into(),
                );
            }
            scroll_col = scroll_col.push(sys_card(
                tokens,
                column![
                    section_header(
                        tokens,
                        &format!("REQUIRED BY ({})", detail.required_by.len()),
                    ),
                    Row::with_children(chips).spacing(4).wrap(),
                ]
                .spacing(6),
            ));
        }

        // Optional Deps
        if !detail.optional_deps.is_empty() {
            let opt_text = detail.optional_deps.join("\n");
            scroll_col = scroll_col.push(sys_card(
                tokens,
                column![
                    section_header(
                        tokens,
                        &format!("OPTIONAL DEPS ({})", detail.optional_deps.len()),
                    ),
                    text(opt_text)
                        .size(tokens.fs(11.0))
                        .color(tokens.fg_muted()),
                ]
                .spacing(4),
            ));
        }

        // Lazy file list (-Ql)
        if detail.is_installed {
            let mut files_col = column![section_header(tokens, "PACKAGE FILES (-QL)")].spacing(6);
            if self.detail_files_loading {
                files_col = files_col.push(subnote(tokens, "Loading file list..."));
            } else if let Some(ref err) = self.detail_files_error {
                files_col = files_col.push(subnote(tokens, err.as_str()));
                files_col = files_col.push(plan_fmt_btn(
                    tokens,
                    text("Retry (-Ql)").size(tokens.fs(11.0)),
                    false,
                    PacmanMsg::LoadFiles,
                ));
            } else if let Some(ref files) = self.detail_files {
                let total = files.len();
                let preview = files
                    .iter()
                    .take(200)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n");
                let hdr = if total > 200 {
                    format!("Showing first 200 of {} files:", total)
                } else {
                    format!("{} files:", total)
                };
                files_col = files_col.push(subnote(tokens, hdr));
                files_col = files_col.push(
                    text(preview)
                        .font(tokens.mono_font_face())
                        .size(tokens.fs(10.0))
                        .color(tokens.fg_muted()),
                );
            } else {
                files_col = files_col.push(
                    plan_fmt_btn(
                        tokens,
                        text("Load Files (-Ql)").size(tokens.fs(11.0)),
                        false,
                        PacmanMsg::LoadFiles,
                    )
                    .width(Length::Fill),
                );
            }
            scroll_col = scroll_col.push(sys_card(tokens, files_col));
        }

        column![
            top_bar,
            themed_scrollable(tokens, scroll_col).height(Length::Fill),
        ]
        .spacing(8)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    fn view_tx_output_body<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, PacmanMsg> {
        let status_label = if self.tx_running {
            "RUNNING"
        } else if self.tx_last_exit == Some(0) {
            "OK"
        } else if self.tx_last_exit == Some(126) {
            "CANCELLED"
        } else if self.tx_last_exit.is_some() {
            "ERROR"
        } else {
            "IDLE"
        };

        let mut top_bar = row![
            container(heading(
                tokens,
                if self.tx_title.is_empty() {
                    "Output"
                } else {
                    self.tx_title.as_str()
                },
            ))
            .width(Length::Fill),
            pill_badge(tokens, status_label),
            plan_fmt_btn(
                tokens,
                text(if self.copied_feedback {
                    "Copied"
                } else {
                    "Copy"
                })
                .size(tokens.fs(11.0)),
                self.copied_feedback,
                PacmanMsg::CopyTxOutput,
            ),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        if self.tx_running && !self.tx_is_privileged {
            top_bar = top_bar.push(destructive_btn(
                tokens,
                "Cancel",
                PacmanMsg::CancelReadonlyTx,
            ));
        } else if !self.tx_running {
            top_bar = top_bar.push(line_del_btn(
                tokens,
                "Clear",
                PacmanMsg::ClearTxOutput,
            ));
        }
        top_bar = top_bar.push(line_del_btn(tokens, "×", PacmanMsg::CloseDetail));

        let cmd_card = recessed_card(
            tokens,
            text(if self.tx_cmd_preview.is_empty() {
                "No command run yet."
            } else {
                self.tx_cmd_preview.as_str()
            })
            .font(tokens.mono_font_face())
            .size(tokens.fs(11.0))
            .color(tokens.accent2(0.95)),
        );

        let log_text = if self.tx_logs.is_empty() {
            if self.tx_running {
                "Waiting for command output...".to_string()
            } else {
                "No output captured.".to_string()
            }
        } else {
            self.tx_logs
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        };

        let log_card = sys_card(
            tokens,
            themed_scrollable_end(
                tokens,
                container(
                    text(log_text)
                        .font(tokens.mono_font_face())
                        .size(tokens.fs(11.0))
                        .color(tokens.fg_muted()),
                )
                .padding([4, 2])
                .width(Length::Fill),
            )
            .height(Length::Fill),
        )
        .height(Length::Fill);

        column![top_bar, cmd_card, log_card]
            .spacing(8)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn view_confirm_overlay<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        base: Element<'a, PacmanMsg>,
        action: &'a PacmanAction,
    ) -> Element<'a, PacmanMsg> {
        let dismiss = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
            .on_press(PacmanMsg::CancelConfirm)
            .on_right_press(PacmanMsg::CancelConfirm);

        let confirm_btn: Element<'a, PacmanMsg> = if action.is_destructive() {
            destructive_btn(tokens, "Confirm", PacmanMsg::ConfirmAction)
                .width(Length::Fill)
                .into()
        } else {
            primary_btn(tokens, "Confirm", PacmanMsg::ConfirmAction)
                .width(Length::Fill)
                .into()
        };

        let card = popover_card(
            tokens,
            column![
                subheading(tokens, action.title()),
                subnote(tokens, "This will request authentication via pkexec."),
                recessed_card(
                    tokens,
                    text(action.command_preview())
                        .font(tokens.mono_font_face())
                        .size(tokens.fs(11.0))
                        .color(tokens.accent2(0.95)),
                ),
                row![
                    plan_fmt_btn(
                        tokens,
                        text("Cancel").size(tokens.fs(12.0)),
                        false,
                        PacmanMsg::CancelConfirm,
                    )
                    .width(Length::Fill),
                    confirm_btn,
                ]
                .spacing(6),
            ]
            .spacing(8),
            300.0,
        );

        let overlay = container(mouse_area(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Center)
            .align_y(alignment::Vertical::Center);

        stack![base, dismiss, overlay].into()
    }

    fn view_tools_overlay<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        base: Element<'a, PacmanMsg>,
        orphan_count: usize,
    ) -> Element<'a, PacmanMsg> {
        let dismiss = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
            .on_press(PacmanMsg::CloseToolsMenu)
            .on_right_press(PacmanMsg::CloseToolsMenu);

        let cache_label = if bin_exists("paccache") {
            "Clean Cache (paccache -r)"
        } else {
            "Clean Cache (pacman -Sc)"
        };

        let mut rm_orphans_btn = destructive_btn(
            tokens,
            format!("Remove Orphans (-Rns) [{}]", orphan_count),
            PacmanMsg::RequestAction(PacmanAction::RemoveOrphans(self.orphan_names())),
        )
        .width(Length::Fill);
        if orphan_count == 0 || self.tx_running {
            rm_orphans_btn = rm_orphans_btn.disabled(true);
        }

        let mut upg_btn = plan_fmt_btn(
            tokens,
            text("Full Upgrade (-Syu)").size(tokens.fs(12.0)),
            false,
            PacmanMsg::RequestAction(PacmanAction::SystemUpgrade),
        )
        .width(Length::Fill);
        let mut cache_btn = plan_fmt_btn(
            tokens,
            text(cache_label).size(tokens.fs(12.0)),
            false,
            PacmanMsg::RequestAction(PacmanAction::CleanCache),
        )
        .width(Length::Fill);
        let mut verify_btn = plan_fmt_btn(
            tokens,
            text("Verify Installed Files (-Qk)").size(tokens.fs(12.0)),
            false,
            PacmanMsg::RequestAction(PacmanAction::VerifyInstalled),
        )
        .width(Length::Fill);
        if self.tx_running {
            upg_btn = upg_btn.disabled(true);
            cache_btn = cache_btn.disabled(true);
            verify_btn = verify_btn.disabled(true);
        }

        let card = popover_card(
            tokens,
            column![
                section_header(tokens, "MAINTENANCE"),
                upg_btn,
                rm_orphans_btn,
                cache_btn,
                verify_btn,
                plan_fmt_btn(
                    tokens,
                    text("View Output Log").size(tokens.fs(12.0)),
                    false,
                    PacmanMsg::OpenTxPane,
                )
                .width(Length::Fill),
            ]
            .spacing(6),
            248.0,
        );

        let overlay = container(mouse_area(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Center)
            .align_y(alignment::Vertical::Center);

        stack![base, dismiss, overlay].into()
    }

    fn view_row_menu_overlay<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        base: Element<'a, PacmanMsg>,
        target: &'a RowMenuTarget,
    ) -> Element<'a, PacmanMsg> {
        let dismiss = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
            .on_press(PacmanMsg::CloseRowMenu)
            .on_right_press(PacmanMsg::CloseRowMenu);

        let is_pinned = self.cfg.is_pinned(&target.name);
        let mut col = column![
            subheading(tokens, &target.name),
            subnote(tokens, format!("{} • {}", target.repo, target.version)),
            Space::new().height(2),
            plan_fmt_btn(
                tokens,
                text("Inspect Details").size(tokens.fs(12.0)),
                false,
                PacmanMsg::SelectPackage {
                    name: target.name.clone(),
                    is_installed: target.is_installed,
                },
            )
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text(if is_pinned { "Unpin" } else { "Pin to Top" }).size(tokens.fs(12.0)),
                is_pinned,
                PacmanMsg::TogglePin(target.name.clone()),
            )
            .width(Length::Fill),
        ]
        .spacing(5);

        if target.is_installed {
            let mut reinstall = plan_fmt_btn(
                tokens,
                text("Reinstall (-S)").size(tokens.fs(12.0)),
                false,
                PacmanMsg::RequestAction(PacmanAction::Reinstall(target.name.clone())),
            )
            .width(Length::Fill);
            let mut reason = plan_fmt_btn(
                tokens,
                text(if target.is_explicit {
                    "Mark as Dep"
                } else {
                    "Mark Explicit"
                })
                .size(tokens.fs(12.0)),
                false,
                PacmanMsg::RequestAction(if target.is_explicit {
                    PacmanAction::MarkAsDep(target.name.clone())
                } else {
                    PacmanAction::MarkExplicit(target.name.clone())
                }),
            )
            .width(Length::Fill);
            let mut rm = destructive_btn(
                tokens,
                "Remove (-R)",
                PacmanMsg::RequestAction(PacmanAction::Remove(target.name.clone())),
            )
            .width(Length::Fill);
            let mut rm_deps = destructive_btn(
                tokens,
                "Remove + Deps (-Rs)",
                PacmanMsg::RequestAction(PacmanAction::RemoveWithDeps(target.name.clone())),
            )
            .width(Length::Fill);
            if self.tx_running {
                reinstall = reinstall.disabled(true);
                reason = reason.disabled(true);
                rm = rm.disabled(true);
                rm_deps = rm_deps.disabled(true);
            }
            col = col.push(reinstall).push(reason).push(rm).push(rm_deps);
        } else {
            let mut inst = primary_btn(
                tokens,
                "Install (-S)",
                PacmanMsg::RequestAction(PacmanAction::Install(target.name.clone())),
            )
            .width(Length::Fill);
            if self.tx_running {
                inst = inst.disabled(true);
            }
            col = col.push(inst);
        }

        let card = popover_card(tokens, col, 236.0);
        let overlay = container(mouse_area(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Center)
            .align_y(alignment::Vertical::Center);

        stack![base, dismiss, overlay].into()
    }
}

pub fn build() -> Box<dyn DynTabModule> {
    Box::new(PacmanTab::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_package_names_and_strips_dep_constraints() {
        assert!(is_valid_pkg_name("pacman"));
        assert!(is_valid_pkg_name("libstdc++-git"));
        assert!(is_valid_pkg_name("python-gobject"));
        assert!(is_valid_pkg_name("jdk@21"));
        assert!(is_valid_pkg_name("gcc-libs.x86_64"));

        assert!(!is_valid_pkg_name(""));
        assert!(!is_valid_pkg_name("-Syu"));
        assert!(!is_valid_pkg_name("--noconfirm"));
        assert!(!is_valid_pkg_name("foo;rm"));
        assert!(!is_valid_pkg_name("foo bar"));
        assert!(!is_valid_pkg_name("a/b"));

        assert_eq!(strip_dep_constraint("glibc>=2.38"), "glibc");
        assert_eq!(strip_dep_constraint("libcurl.so=4-64"), "libcurl.so");
        assert_eq!(strip_dep_constraint("foo<=1.0"), "foo");
        assert_eq!(strip_dep_constraint("bar>2"), "bar");
        assert_eq!(strip_dep_constraint("baz<3"), "baz");
        assert_eq!(strip_dep_constraint("bash"), "bash");
    }

    #[test]
    fn parses_pacman_qs_with_explicit_foreign_orphan_flags() {
        let out = "\
local/pacman 7.1.0-4 (base-devel)
    A library-based package manager
local/yay 12.4.2-1
    Yet another yogurt
local/go 2:1.27.5-1
    Core compiler tools for the Go programming language
";
        let explicit: HashSet<String> = ["yay".to_string()].into_iter().collect();
        let foreign: HashSet<String> = ["yay".to_string()].into_iter().collect();
        let orphans: HashSet<String> = ["go".to_string()].into_iter().collect();

        let pkgs = parse_pacman_qs(out, &explicit, &foreign, &orphans);
        assert_eq!(pkgs.len(), 3);
        assert_eq!(pkgs[0].name, "pacman");
        assert_eq!(pkgs[0].version, "7.1.0-4");
        assert_eq!(pkgs[0].groups, "base-devel");
        assert_eq!(pkgs[0].description, "A library-based package manager");
        assert!(!pkgs[0].explicit && !pkgs[0].foreign && !pkgs[0].orphan);

        assert_eq!(pkgs[1].name, "yay");
        assert!(pkgs[1].explicit && pkgs[1].foreign && !pkgs[1].orphan);

        assert_eq!(pkgs[2].name, "go");
        assert!(pkgs[2].orphan);
    }

    #[test]
    fn parses_pacman_ss_with_groups_and_installed_tags() {
        let out = "\
core/pacman 7.1.0-4 (base-devel) [installed]
    A library-based package manager with dependency support
extra/ripgrep 14.1.1-1 [installed: 14.1.0-1]
    A search tool that combines the usability of ag
extra/fd 10.2.0-1
    Simple, fast and user-friendly alternative to find
";
        let pkgs = parse_pacman_ss(out);
        assert_eq!(pkgs.len(), 3);
        assert_eq!(pkgs[0].repo, "core");
        assert_eq!(pkgs[0].name, "pacman");
        assert_eq!(pkgs[0].groups, "base-devel");
        assert_eq!(pkgs[0].installed_tag.as_deref(), Some("installed"));
        assert_eq!(
            pkgs[1].installed_tag.as_deref(),
            Some("installed: 14.1.0-1")
        );
        assert_eq!(pkgs[2].installed_tag, None);
    }

    #[test]
    fn parses_pacman_qu_updates_and_ignored() {
        let out = "\
linux 6.12.1-1 -> 6.12.2-1
mesa 1:24.2.7-1 -> 1:24.3.0-1 [ignored]
garbage line
";
        let updates = parse_pacman_qu(out);
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].name, "linux");
        assert_eq!(updates[0].old_version, "6.12.1-1");
        assert_eq!(updates[0].new_version, "6.12.2-1");
        assert!(!updates[0].ignored);
        assert!(updates[1].ignored);
    }

    #[test]
    fn parses_pacman_qi_and_si_multiline_fields() {
        let qi = "\
Name            : pacman
Version         : 7.1.0-4
Description     : A library-based package manager
URL             : https://www.archlinux.org/pacman/
Licenses        : GPL-2.0-or-later
Groups          : None
Depends On      : bash  coreutils
                  glibc  libarchive
Optional Deps   : base-devel: required to use makepkg [installed]
                  perl-locale-gettext: translation support
Required By     : base  yay
Installed Size  : 5.04 MiB
Install Date    : Fri Nov 20 15:48:10 2026
Install Reason  : Explicitly installed
";
        let detail = parse_pacman_info(qi, true).expect("should parse qi");
        assert_eq!(detail.name, "pacman");
        assert_eq!(detail.repo, "local");
        assert_eq!(detail.depends_on, vec!["bash", "coreutils", "glibc", "libarchive"]);
        assert_eq!(detail.optional_deps.len(), 2);
        assert_eq!(detail.required_by, vec!["base", "yay"]);
        assert_eq!(detail.installed_size, "5.04 MiB");
        assert!(detail.is_installed);
        assert!(detail.is_explicit);

        let si = "\
Repository      : core
Name            : pacman
Version         : 7.1.1-1
Download Size   : 969.97 KiB
Installed Size  : 5160.86 KiB
";
        let sdetail = parse_pacman_info(si, false).expect("should parse si");
        assert_eq!(sdetail.repo, "core");
        assert_eq!(sdetail.download_size, "969.97 KiB");
        assert!(!sdetail.is_installed);
    }

    #[test]
    fn parses_pacman_ql_and_qo() {
        let ql = "\
pacman /etc/
pacman /etc/makepkg.conf
pacman /usr/bin/pacman
";
        assert_eq!(
            parse_pacman_ql(ql),
            vec!["/etc/", "/etc/makepkg.conf", "/usr/bin/pacman"]
        );

        let qo = "/usr/bin/pacman is owned by pacman 7.1.0.r9.g54d9411-4\n";
        assert_eq!(parse_pacman_qo(qo).as_deref(), Some("pacman"));
        assert_eq!(parse_pacman_qo("error: No package owns /nope\n"), None);
    }

    #[test]
    fn builds_safe_pacman_commands_and_rejects_invalid_names() {
        assert_eq!(
            PacmanAction::Install("ripgrep".into()).build_command().unwrap(),
            (
                "pkexec".into(),
                vec!["pacman", "-S", "--noconfirm", "--", "ripgrep"]
                    .into_iter()
                    .map(String::from)
                    .collect(),
            )
        );
        assert_eq!(
            PacmanAction::RemoveWithDeps("foo".into())
                .build_command()
                .unwrap(),
            (
                "pkexec".into(),
                vec!["pacman", "-Rs", "--noconfirm", "--", "foo"]
                    .into_iter()
                    .map(String::from)
                    .collect(),
            )
        );
        assert_eq!(
            PacmanAction::VerifyInstalled.build_command().unwrap(),
            ("pacman".into(), vec!["-Qk".into()])
        );
        assert!(!PacmanAction::VerifyInstalled.is_privileged());
        assert!(!PacmanAction::VerifyInstalled.needs_confirmation());
        assert!(PacmanAction::SystemUpgrade.is_privileged());
        assert!(PacmanAction::SystemUpgrade.needs_confirmation());

        assert!(PacmanAction::Install("-Syu".into()).build_command().is_err());
        assert!(PacmanAction::Remove("a;b".into()).build_command().is_err());
        assert!(PacmanAction::RemoveOrphans(vec![]).build_command().is_err());
    }

    #[test]
    fn subscription_is_zero_hz_idle() {
        use iced::advanced::subscription::into_recipes;
        let tab = PacmanTab::new();
        assert!(into_recipes(TabModule::subscription(&tab, true)).is_empty());
        assert!(into_recipes(TabModule::subscription(&tab, false)).is_empty());
    }
}
