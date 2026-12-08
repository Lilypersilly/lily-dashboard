// @dash-id: drive
// @dash-title: Drive
// @dash-icon: 󰕒
// @dash-lifecycle: stateful

//! Cloud upload tab wrapping `rclone copy`.
//!
//! Lets the user pick a file or folder (or paste a path), set a remote
//! destination and optional bandwidth limit, stream live transfer progress into
//! a progress bar, and cancel in-flight `rclone` child processes cleanly.

use iced::futures::SinkExt;
use iced::widget::{
    column, progress_bar, row, text, Id as WidgetId, Space,
};
use iced::{stream, Alignment, Element, Length, Subscription, Task};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use crate::chrome::spawn_blocking_task;
use crate::core::bin_exists;
use crate::core::config;
use crate::core::events::{BusEvent, CoreEvent};
use crate::core::module::{
    DynTabModule, ModuleContext, ModuleKind, ModuleLifecycle, TabMeta, TabModule,
};
use crate::core::storage::ModuleStorage;
use crate::style::widgets::{
    destructive_btn, icon_text, plan_fmt_btn, primary_btn, section_header, subheading, subnote,
    sys_card, themed_input, themed_scrollable,
};
use crate::style::StyleTokens;

pub const DRIVE_REMOTE_INPUT_ID: &str = "drive-remote-input";

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct DrivePersisted {
    remote: String,
    bwlimit: String,
    local_path: String,
}

#[derive(Clone, Debug)]
pub enum DriveMsg {
    RemoteChanged(String),
    BwLimitChanged(String),
    LocalPathChanged(String),
    PickFile,
    PickFolder,
    PickerResult(Result<Option<String>, String>),
    ToggleUpload,
    UploadProgress {
        gen: u64,
        percent: Option<f32>,
        text: String,
    },
    UploadDone {
        gen: u64,
        ok: bool,
    },
    UploadError {
        gen: u64,
        err: String,
    },
    Persisted,
}

pub struct DriveTab {
    storage: ModuleStorage,
    rclone_available: bool,
    remote: String,
    bwlimit: String,
    local_path: String,
    progress: f32,
    status: String,
    is_uploading: bool,
    upload_gen: u64,
    active_child: Arc<Mutex<Option<Child>>>,
    last_badge: Option<String>,
}

impl DriveTab {
    pub fn new() -> Self {
        let storage = ModuleStorage::new("drive", false);
        let default_remote = config::get().paths.rclone_default_remote;
        let saved: DrivePersisted = storage.load().unwrap_or_default();
        let remote = if saved.remote.trim().is_empty() {
            default_remote
        } else {
            saved.remote
        };

        Self {
            storage,
            rclone_available: bin_exists("rclone"),
            remote,
            bwlimit: saved.bwlimit,
            local_path: saved.local_path,
            progress: 0.0,
            status: "Ready.".to_string(),
            is_uploading: false,
            upload_gen: 1,
            active_child: Arc::new(Mutex::new(None)),
            last_badge: None,
        }
    }

    pub fn shutdown(&self) {
        if let Ok(mut lock) = self.active_child.lock() {
            if let Some(mut child) = lock.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn persist_task(&self) -> Task<DriveMsg> {
        let data = DrivePersisted {
            remote: self.remote.clone(),
            bwlimit: self.bwlimit.clone(),
            local_path: self.local_path.clone(),
        };
        self.storage.save_debounced(&data, DriveMsg::Persisted)
    }

    fn sync_badge(&mut self, ctx: &mut ModuleContext<'_>) {
        let next = if self.is_uploading {
            Some(format!("{}%", self.progress.round() as u32))
        } else {
            None
        };
        if next != self.last_badge {
            self.last_badge = next.clone();
            ctx.events.publish(CoreEvent::SidebarBadgeChanged {
                tab_id: "drive".to_string(),
                badge: next,
            });
        }
    }
}

impl Default for DriveTab {
    fn default() -> Self {
        Self::new()
    }
}

impl TabModule for DriveTab {
    type Message = DriveMsg;

    fn meta(&self) -> TabMeta {
        TabMeta {
            id: "drive",
            title: "Drive",
            icon: "󰕒",
            lifecycle: ModuleLifecycle::Stateful,
            kind: ModuleKind::Tab,
            system_tab_title: None,
            has_detail_pane: false,
        }
    }

    fn shutdown(&mut self) {
        self.storage.flush();
        DriveTab::shutdown(self);
    }

    fn badge(&self) -> Option<String> {
        self.last_badge.clone()
    }

    fn primary_input_id(&self, _search_first: bool) -> Option<&'static str> {
        Some(DRIVE_REMOTE_INPUT_ID)
    }

    fn on_show(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.rclone_available = bin_exists("rclone");
        Task::none()
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        match msg {
            DriveMsg::RemoteChanged(v) => {
                self.remote = v;
                self.persist_task()
            }
            DriveMsg::BwLimitChanged(v) => {
                self.bwlimit = v;
                self.persist_task()
            }
            DriveMsg::LocalPathChanged(v) => {
                self.local_path = v;
                self.persist_task()
            }
            DriveMsg::PickFile => {
                ctx.play_sound("button_click");
                spawn_blocking_task(|| DriveMsg::PickerResult(open_picker(false)))
            }
            DriveMsg::PickFolder => {
                ctx.play_sound("button_click");
                spawn_blocking_task(|| DriveMsg::PickerResult(open_picker(true)))
            }
            DriveMsg::PickerResult(res) => match res {
                Ok(Some(path)) => {
                    self.local_path = path;
                    self.persist_task()
                }
                Ok(None) => Task::none(),
                Err(err) => {
                    self.status = err;
                    Task::none()
                }
            },
            DriveMsg::ToggleUpload => {
                if self.is_uploading {
                    self.upload_gen = self.upload_gen.wrapping_add(1);
                    if let Ok(mut lock) = self.active_child.lock() {
                        if let Some(mut child) = lock.take() {
                            let _ = child.kill();
                            let _ = child.wait();
                        }
                    }
                    self.is_uploading = false;
                    self.progress = 0.0;
                    self.status = "Upload cancelled.".to_string();
                    self.sync_badge(ctx);
                    ctx.play_sound("destructive_click");
                    return Task::none();
                }

                let local = self.local_path.trim().to_string();
                if local.is_empty() {
                    self.status = "Please select a file or folder first!".to_string();
                    return Task::none();
                }
                let src_path = Path::new(&local);
                if !src_path.exists() {
                    self.status = format!("Path does not exist: {}", local);
                    return Task::none();
                }
                let remote = self.remote.trim().to_string();
                if remote.is_empty() {
                    self.status = "Remote destination cannot be empty!".to_string();
                    return Task::none();
                }

                let dest_path = resolve_dest_path(&local, &remote, src_path.is_dir());
                let bwlimit = self.bwlimit.trim().to_string();

                self.upload_gen = self.upload_gen.wrapping_add(1);
                let gen = self.upload_gen;
                self.is_uploading = true;
                self.progress = 0.0;
                self.status = "Starting rclone...".to_string();
                self.sync_badge(ctx);
                ctx.play_sound("button_click");

                let child_ref = self.active_child.clone();
                Task::stream(stream::channel(
                    32,
                    move |mut output: iced::futures::channel::mpsc::Sender<DriveMsg>| async move {
                        let (tx, mut rx) = iced::futures::channel::mpsc::unbounded::<DriveMsg>();
                        std::thread::spawn(move || {
                            let mut cmd = Command::new("rclone");
                            cmd.args([
                                "copy",
                                &local,
                                &dest_path,
                                "-v",
                                "--stats",
                                "1s",
                                "--stats-one-line",
                                "--log-format",
                                "",
                            ]);
                            if !bwlimit.is_empty() {
                                cmd.args(["--bwlimit", &bwlimit]);
                            }
                            cmd.stderr(Stdio::piped()).stdout(Stdio::null());

                            match cmd.spawn() {
                                Ok(mut child) => {
                                    let stderr = child.stderr.take();
                                    if let Ok(mut lock) = child_ref.lock() {
                                        *lock = Some(child);
                                    }
                                    if let Some(err_stream) = stderr {
                                        let reader = BufReader::new(err_stream);
                                        for line in reader.lines().map_while(Result::ok) {
                                            let percent = parse_rclone_percent(&line);
                                            let _ = tx.unbounded_send(DriveMsg::UploadProgress {
                                                gen,
                                                percent,
                                                text: line.trim().to_string(),
                                            });
                                        }
                                    }
                                    if let Ok(mut lock) = child_ref.lock() {
                                        if let Some(mut proc) = lock.take() {
                                            let ok = proc.wait().map(|s| s.success()).unwrap_or(false);
                                            let _ = tx.unbounded_send(DriveMsg::UploadDone { gen, ok });
                                        }
                                    }
                                }
                                Err(e) => {
                                    let _ = tx.unbounded_send(DriveMsg::UploadError {
                                        gen,
                                        err: format!("Failed to start rclone: {}", e),
                                    });
                                }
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
            DriveMsg::UploadProgress { gen, percent, text } => {
                if gen != self.upload_gen {
                    return Task::none();
                }
                if let Some(p) = percent {
                    self.progress = p;
                }
                if !text.is_empty() {
                    self.status = text;
                }
                self.sync_badge(ctx);
                Task::none()
            }
            DriveMsg::UploadDone { gen, ok } => {
                if gen != self.upload_gen {
                    return Task::none();
                }
                self.is_uploading = false;
                if ok {
                    self.progress = 100.0;
                    self.status = "Upload Complete! ✓".to_string();
                } else {
                    self.status = "Upload failed or cancelled.".to_string();
                }
                self.sync_badge(ctx);
                Task::none()
            }
            DriveMsg::UploadError { gen, err } => {
                if gen != self.upload_gen {
                    return Task::none();
                }
                self.is_uploading = false;
                self.status = err;
                self.sync_badge(ctx);
                Task::none()
            }
            DriveMsg::Persisted => Task::none(),
        }
    }

    fn on_event(
        &mut self,
        _event: &BusEvent,
        _ctx: &mut ModuleContext<'_>,
    ) -> Task<Self::Message> {
        Task::none()
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        let mut col = column![].spacing(10);

        if !self.rclone_available {
            col = col.push(sys_card(
                tokens,
                column![
                    row![
                        icon_text(tokens, "󰀦", 13.0).color(tokens.accent2(1.0)),
                        text("Missing dependency: rclone").size(tokens.fs(13.0)),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                    subnote(
                        tokens,
                        "Install via your package manager (e.g. sudo pacman -S rclone) and run `rclone config`."
                    ),
                ]
                .spacing(4),
            ));
        }

        let trimmed_local = self.local_path.trim();
        let selected_label = if trimmed_local.is_empty() {
            "Selected: None".to_string()
        } else if Path::new(trimmed_local).is_dir() {
            format!("Selected Folder:\n{}", trimmed_local)
        } else {
            format!("Selected File:\n{}", trimmed_local)
        };

        let action_btn: Element<'a, DriveMsg> = if self.is_uploading {
            destructive_btn(tokens, "Cancel Upload", DriveMsg::ToggleUpload)
                .width(Length::Fill)
                .into()
        } else {
            primary_btn(tokens, "Start Upload", DriveMsg::ToggleUpload)
                .width(Length::Fill)
                .into()
        };

        let status_txt = if self.is_uploading {
            format!("{} ({:.0}%)", self.status, self.progress)
        } else {
            self.status.clone()
        };

        col = col
            .push(subheading(tokens, "Remote Destination:"))
            .push(
                themed_input(
                    tokens,
                    "e.g., gdrive:/Backups",
                    &self.remote,
                    DriveMsg::RemoteChanged,
                )
                .id(WidgetId::new(DRIVE_REMOTE_INPUT_ID)),
            )
            .push(subheading(tokens, "Bandwidth Limit:"))
            .push(themed_input(
                tokens,
                "e.g., 5M, 500K (Leave blank for unlimited)",
                &self.bwlimit,
                DriveMsg::BwLimitChanged,
            ))
            .push(subheading(tokens, "Local File or Folder:"))
            .push(themed_input(
                tokens,
                "/path/to/file-or-folder",
                &self.local_path,
                DriveMsg::LocalPathChanged,
            ))
            .push(
                row![
                    plan_fmt_btn(
                        tokens,
                        text("Select File").size(tokens.fs(12.0)),
                        false,
                        DriveMsg::PickFile,
                    )
                    .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("Select Folder").size(tokens.fs(12.0)),
                        false,
                        DriveMsg::PickFolder,
                    )
                    .width(Length::Fill),
                ]
                .spacing(8),
            )
            .push(sys_card(
                tokens,
                column![
                    text(selected_label)
                        .size(tokens.fs(11.0))
                        .color(tokens.fg_muted())
                        .width(Length::Fill),
                    progress_bar(0.0..=100.0, self.progress)
                        .girth(8)
                        .style(tokens.progress_style()),
                    row![
                        Space::new().width(Length::Fill),
                        subnote(tokens, status_txt),
                        Space::new().width(Length::Fill),
                    ],
                ]
                .spacing(8),
            ))
            .push(action_btn);

        column![
            section_header(tokens, "RCLONE CLOUD UPLOAD"),
            themed_scrollable(tokens, col).height(Length::Fill),
        ]
        .spacing(10)
        .height(Length::Fill)
        .into()
    }

    fn subscription(&self, _drawer_open: bool) -> Subscription<Self::Message> {
        Subscription::none()
    }
}

pub fn resolve_dest_path(local: &str, remote: &str, is_dir: bool) -> String {
    if is_dir {
        let folder_name = Path::new(local)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let sep = if remote.ends_with('/') || remote.ends_with(':') {
            ""
        } else {
            "/"
        };
        format!("{}{}{}", remote, sep, folder_name)
    } else {
        remote.to_string()
    }
}

pub fn parse_rclone_percent(line: &str) -> Option<f32> {
    let mut percent = None;
    for part in line.split(',') {
        let p = part.trim();
        if p.ends_with('%') {
            if let Ok(pct) = p.trim_end_matches('%').parse::<f32>() {
                percent = Some(pct.clamp(0.0, 100.0));
            }
        }
    }
    percent
}

fn open_picker(folder: bool) -> Result<Option<String>, String> {
    if bin_exists("zenity") {
        let mut args = vec!["--file-selection"];
        if folder {
            args.push("--directory");
        }
        let out = Command::new("zenity")
            .args(args)
            .output()
            .map_err(|e| format!("zenity error: {}", e))?;
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return Ok((!p.is_empty()).then_some(p));
        }
        return Ok(None);
    }
    if bin_exists("kdialog") {
        let flag = if folder {
            "--getexistingdirectory"
        } else {
            "--getopenfilename"
        };
        let out = Command::new("kdialog")
            .arg(flag)
            .output()
            .map_err(|e| format!("kdialog error: {}", e))?;
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return Ok((!p.is_empty()).then_some(p));
        }
        return Ok(None);
    }
    Err("No zenity/kdialog picker installed — paste path directly above.".to_string())
}

pub fn build() -> Box<dyn DynTabModule> {
    Box::new(DriveTab::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_folder_and_file_destinations() {
        assert_eq!(
            resolve_dest_path("/home/u/Photos", "gdrive:/Backups", true),
            "gdrive:/Backups/Photos"
        );
        assert_eq!(
            resolve_dest_path("/home/u/Photos", "gdrive:/Backups/", true),
            "gdrive:/Backups/Photos"
        );
        assert_eq!(
            resolve_dest_path("/home/u/Photos", "gdrive:", true),
            "gdrive:Photos"
        );
        assert_eq!(
            resolve_dest_path("/home/u/archive.tar.zst", "gdrive:/Backups", false),
            "gdrive:/Backups"
        );
    }

    #[test]
    fn parses_rclone_progress_percentages() {
        assert_eq!(
            parse_rclone_percent("Transferred: 120 MiB / 240 MiB, 50%, 10 MiB/s, ETA 12s"),
            Some(50.0)
        );
        assert_eq!(parse_rclone_percent("100%"), Some(100.0));
        assert_eq!(parse_rclone_percent("Starting transfer..."), None);
    }
}
