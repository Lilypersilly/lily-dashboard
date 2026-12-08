use iced::widget::{column, container, row, text, Space};
use iced::{border, Alignment, Background, Border, Color, Element, Length, Task};
use std::fs;
use std::process::Command;
use std::time::Duration;

use crate::chrome::spawn_blocking_task;
use crate::core::config::{self, ToolsConfig};
use crate::core::module::ModuleContext;
use crate::style::widgets::{
    fav_item_btn, icon_text, plan_fmt_btn, primary_btn, score_badge, section_header, subnote,
    sys_card,
};
use crate::style::StyleTokens;
use crate::widgets::smooth_bar;

use super::{build_capture_command, run_color_picker, CaptureMode};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverviewSnapshot {
    pub cpu_pct: f64,
    pub mem_used_gb: f64,
    pub mem_total_gb: f64,
    pub mem_frac: f64,
    pub uptime: String,
    pub gpu_name: String,
    pub gpu_temp: Option<u32>,
    pub gpu_util: Option<u32>,
    pub gpu_vram_used: Option<u32>,
    pub gpu_vram_total: Option<u32>,
    pub dnd_enabled: Option<bool>,
}

#[derive(Clone, Debug)]
pub enum OverviewMsg {
    Refresh,
    SnapshotLoaded {
        gen: u64,
        snap: OverviewSnapshot,
        next_cpu: Option<(u64, u64)>,
    },
    LaunchCapture(CaptureMode),
    LaunchColorPicker,
    ColorPicked(Option<(u8, u8, u8)>),
    CopyText(String),
    ToggleDnd,
    OpenNotifications,
    SuspendClick,
    DisarmSuspend(u64),
    ReloadHyprland,
    ToggleTools,
    ActionDone(Option<String>),
}

#[derive(Clone, Debug)]
pub struct OverviewState {
    pub snapshot: OverviewSnapshot,
    prev_cpu: Option<(u64, u64)>,
    last_picked_color: Option<(u8, u8, u8)>,
    suspend_armed: bool,
    suspend_arm_gen: u64,
    tools_open: bool,
    in_flight: bool,
    gen: u64,
    pub status_note: Option<String>,
}

impl Default for OverviewState {
    fn default() -> Self {
        Self::new()
    }
}

impl OverviewState {
    pub fn new() -> Self {
        Self {
            snapshot: OverviewSnapshot::default(),
            prev_cpu: read_cpu_times(),
            last_picked_color: None,
            suspend_armed: false,
            suspend_arm_gen: 0,
            tools_open: false,
            in_flight: false,
            gen: 1,
            status_note: None,
        }
    }

    pub fn invalidate(&mut self) {
        self.in_flight = false;
        self.suspend_armed = false;
        self.suspend_arm_gen = self.suspend_arm_gen.wrapping_add(1);
        self.gen = self.gen.wrapping_add(1);
    }

    pub fn trigger_refresh(&mut self) -> Task<OverviewMsg> {
        if self.in_flight {
            return Task::none();
        }
        self.in_flight = true;
        let gen = self.gen;
        let prev = self.prev_cpu;
        spawn_blocking_task(move || {
            let (snap, next_cpu) = fetch_overview_snapshot(prev);
            OverviewMsg::SnapshotLoaded {
                gen,
                snap,
                next_cpu,
            }
        })
    }

    pub fn update(
        &mut self,
        msg: OverviewMsg,
        ctx: &mut ModuleContext<'_>,
    ) -> Task<OverviewMsg> {
        match msg {
            OverviewMsg::Refresh => self.trigger_refresh(),
            OverviewMsg::SnapshotLoaded {
                gen,
                snap,
                next_cpu,
            } => {
                if gen == self.gen {
                    self.in_flight = false;
                    self.snapshot = snap;
                    if next_cpu.is_some() {
                        self.prev_cpu = next_cpu;
                    }
                }
                Task::none()
            }
            OverviewMsg::LaunchCapture(mode) => {
                ctx.play_sound("button_click");
                ctx.close_drawer();
                let tools = config::get().tools;
                spawn_blocking_task(move || {
                    std::thread::sleep(Duration::from_millis(380));
                    let shell_cmd = build_capture_command(mode, &tools);
                    if !shell_cmd.trim().is_empty() {
                        let _ = Command::new("sh").args(["-c", &shell_cmd]).spawn();
                    }
                    OverviewMsg::ActionDone(None)
                })
            }
            OverviewMsg::LaunchColorPicker => {
                ctx.play_sound("button_click");
                ctx.close_drawer();
                let tools = config::get().tools;
                spawn_blocking_task(move || {
                    std::thread::sleep(Duration::from_millis(380));
                    let picked = run_color_picker(&tools);
                    OverviewMsg::ColorPicked(picked)
                })
            }
            OverviewMsg::ColorPicked(rgb) => {
                if let Some((r, g, b)) = rgb {
                    self.last_picked_color = Some((r, g, b));
                    self.status_note = Some(format!("Picked #{:02x}{:02x}{:02x}", r, g, b));
                }
                Task::none()
            }
            OverviewMsg::CopyText(val) => {
                ctx.play_sound("button_click");
                let note = format!("Copied {}", val);
                spawn_blocking_task(move || {
                    let _ = Command::new("wl-copy").args(["--", &val]).spawn();
                    OverviewMsg::ActionDone(Some(note))
                })
            }
            OverviewMsg::ToggleDnd => {
                ctx.play_sound("button_click");
                let daemon = config::get().tools.notification_daemon;
                if daemon == "native" {
                    crate::surfaces::notifications::request_toggle_dnd();
                    let next = !crate::surfaces::notifications::is_dnd();
                    self.snapshot.dnd_enabled = Some(next);
                    self.status_note = Some(if next {
                        "DND enabled".to_string()
                    } else {
                        "DND disabled".to_string()
                    });
                    return Task::none();
                }
                spawn_blocking_task(move || {
                    match daemon.as_str() {
                        "swaync" => {
                            let _ = Command::new("swaync-client").arg("-d").status();
                        }
                        "dunst" => {
                            let _ = Command::new("dunstctl")
                                .args(["set-paused", "toggle"])
                                .status();
                        }
                        "mako" => {
                            let _ = Command::new("makoctl")
                                .args(["mode", "-t", "do-not-disturb"])
                                .status();
                        }
                        _ => {}
                    }
                    OverviewMsg::Refresh
                })
            }
            OverviewMsg::OpenNotifications => {
                ctx.play_sound("button_click");
                let daemon = config::get().tools.notification_daemon;
                if daemon == "native" {
                    crate::surfaces::notifications::request_toggle_center();
                    return Task::none();
                }
                spawn_blocking_task(move || {
                    match daemon.as_str() {
                        "swaync" => {
                            let _ = Command::new("swaync-client").arg("-t").spawn();
                        }
                        "dunst" => {
                            let _ = Command::new("dunstctl").arg("history-pop").spawn();
                        }
                        "mako" => {
                            let _ = Command::new("makoctl").arg("restore").spawn();
                        }
                        _ => {}
                    }
                    OverviewMsg::ActionDone(None)
                })
            }
            OverviewMsg::SuspendClick => {
                if self.suspend_armed {
                    ctx.play_sound("destructive_click");
                    self.suspend_armed = false;
                    self.suspend_arm_gen = self.suspend_arm_gen.wrapping_add(1);
                    return spawn_blocking_task(|| {
                        let _ = Command::new("systemctl").arg("suspend").spawn();
                        OverviewMsg::ActionDone(Some("Suspending system...".to_string()))
                    });
                }
                ctx.play_sound("button_click");
                self.suspend_armed = true;
                self.suspend_arm_gen = self.suspend_arm_gen.wrapping_add(1);
                let arm_gen = self.suspend_arm_gen;
                spawn_blocking_task(move || {
                    std::thread::sleep(Duration::from_secs(3));
                    OverviewMsg::DisarmSuspend(arm_gen)
                })
            }
            OverviewMsg::DisarmSuspend(arm_gen) => {
                if arm_gen == self.suspend_arm_gen {
                    self.suspend_armed = false;
                }
                Task::none()
            }
            OverviewMsg::ReloadHyprland => {
                ctx.play_sound("button_click");
                self.status_note = Some("Reloading Hyprland...".to_string());
                spawn_blocking_task(|| {
                    config::hypr_reload_preserving_overrides();
                    OverviewMsg::ActionDone(Some("Hyprland reloaded".to_string()))
                })
            }
            OverviewMsg::ToggleTools => {
                ctx.play_sound("button_click");
                self.tools_open = !self.tools_open;
                Task::none()
            }
            OverviewMsg::ActionDone(note) => {
                if let Some(n) = note {
                    self.status_note = Some(n);
                }
                Task::none()
            }
        }
    }

    pub fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, OverviewMsg> {
        let snap = &self.snapshot;
        let mut root = column![].spacing(10).width(Length::Fill);

        if let Some(ref note) = self.status_note {
            if !note.is_empty() {
                root = root.push(subnote(tokens, note.as_str()));
            }
        }

        // 1. LIVE METRICS CARD
        let mut metrics_col = column![
            row![
                text("CPU Usage")
                    .font(tokens.ui_font_bold())
                    .size(tokens.fs(15.0))
                    .color(tokens.accent2(1.0))
                    .width(Length::Fill),
                score_badge(tokens, format!("{:.0}%", snap.cpu_pct)),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            smooth_bar(0.0..=100.0, (snap.cpu_pct as f32).clamp(0.0, 100.0))
                .key("overview-cpu")
                .girth(10.0)
                .style(tokens.progress_style()),
            row![
                text("Memory")
                    .font(tokens.ui_font_bold())
                    .size(tokens.fs(15.0))
                    .color(tokens.accent2(1.0))
                    .width(Length::Fill),
                score_badge(
                    tokens,
                    format!("{:.1} / {:.1} GiB", snap.mem_used_gb, snap.mem_total_gb),
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            smooth_bar(0.0..=1.0, (snap.mem_frac as f32).clamp(0.0, 1.0))
                .key("overview-mem")
                .girth(10.0)
                .style(tokens.progress_style()),
        ]
        .spacing(7);

        if !snap.gpu_name.is_empty() {
            let gpu_v_str = format!(
                "{}%  •  {}°C",
                snap.gpu_util.unwrap_or(0),
                snap.gpu_temp.unwrap_or(0)
            );
            metrics_col = metrics_col.push(
                row![
                    text(&snap.gpu_name)
                        .font(tokens.ui_font_bold())
                        .size(tokens.fs(15.0))
                        .color(tokens.accent2(1.0))
                        .width(Length::Fill),
                    score_badge(tokens, gpu_v_str),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );

            if let (Some(used), Some(total)) = (snap.gpu_vram_used, snap.gpu_vram_total) {
                if total > 0 {
                    let frac = (used as f32 / total as f32).clamp(0.0, 1.0);
                    metrics_col = metrics_col
                        .push(subnote(tokens, format!("VRAM: {} / {} MiB", used, total)))
                        .push(
                            smooth_bar(0.0..=1.0, frac)
                                .key("overview-vram")
                                .girth(10.0)
                                .style(tokens.progress_style()),
                        );
                }
            }
        }

        if !snap.uptime.is_empty() {
            metrics_col = metrics_col.push(subnote(tokens, format!("Uptime: {}", snap.uptime)));
        }

        root = root.push(sys_card(tokens, metrics_col));

        // 2. CAPTURE & COLOR PICKER
        root = root.push(section_header(tokens, "CAPTURE & COLOR PICKER"));

        let cap_row1 = row![
            primary_btn(
                tokens,
                "Region",
                OverviewMsg::LaunchCapture(CaptureMode::RegionEditor),
            )
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                row![
                    icon_text(tokens, "󰍹", 13.0),
                    text("Monitor")
                        .font(tokens.ui_font_bold())
                        .size(tokens.fs(13.0)),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
                false,
                OverviewMsg::LaunchCapture(CaptureMode::Monitor),
            )
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                row![
                    icon_text(tokens, "󰹑", 13.0),
                    text("Full")
                        .font(tokens.ui_font_bold())
                        .size(tokens.fs(13.0)),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
                false,
                OverviewMsg::LaunchCapture(CaptureMode::Full),
            )
            .width(Length::Fill),
        ]
        .spacing(6);

        let cap_row2 = row![
            plan_fmt_btn(
                tokens,
                row![
                    icon_text(tokens, "󰗊", 13.0),
                    text("Region OCR")
                        .font(tokens.ui_font_bold())
                        .size(tokens.fs(13.0)),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
                false,
                OverviewMsg::LaunchCapture(CaptureMode::RegionOcr),
            )
            .width(Length::Fill),
            primary_btn(tokens, "Pick Color", OverviewMsg::LaunchColorPicker)
                .width(Length::Fill),
        ]
        .spacing(6);

        root = root.push(cap_row1).push(cap_row2);

        if let Some((r, g, b)) = self.last_picked_color {
            let hex = format!("#{:02x}{:02x}{:02x}", r, g, b);
            let rgb = format!("rgb({}, {}, {})", r, g, b);
            let swatch = container(Space::new().width(28).height(28)).style(move |_| {
                container::Style {
                    background: Some(Background::Color(Color::from_rgb8(r, g, b))),
                    border: Border {
                        color: Color::TRANSPARENT,
                        width: 0.0,
                        radius: border::Radius::from(7.0 * tokens.rounding_scale),
                    },
                    ..Default::default()
                }
            });
            let swatch_row = row![
                swatch,
                plan_fmt_btn(
                    tokens,
                    text(hex.clone())
                        .font(tokens.ui_font_bold())
                        .size(tokens.fs(12.0)),
                    false,
                    OverviewMsg::CopyText(hex),
                )
                .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text(rgb.clone())
                        .font(tokens.ui_font_bold())
                        .size(tokens.fs(12.0)),
                    false,
                    OverviewMsg::CopyText(rgb),
                )
                .width(Length::Fill),
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            root = root.push(sys_card(tokens, swatch_row));
        }

        // 3. QUICK CONTROLS
        root = root.push(section_header(tokens, "QUICK CONTROLS"));

        let dnd_on = snap.dnd_enabled.unwrap_or(false);
        let ctrl_row1 = row![
            plan_fmt_btn(
                tokens,
                text(if dnd_on { "DND: ON" } else { "DND: OFF" })
                    .font(tokens.ui_font_bold())
                    .size(tokens.fs(13.0)),
                dnd_on,
                OverviewMsg::ToggleDnd,
            )
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text("Notifications")
                    .font(tokens.ui_font_bold())
                    .size(tokens.fs(13.0)),
                false,
                OverviewMsg::OpenNotifications,
            )
            .width(Length::Fill),
        ]
        .spacing(8);

        let ctrl_row2 = row![
            plan_fmt_btn(
                tokens,
                if self.suspend_armed {
                    Element::from(
                        text("Sure? Suspend")
                            .font(tokens.ui_font_bold())
                            .size(tokens.fs(13.0)),
                    )
                } else {
                    row![
                        icon_text(tokens, "󰤄", 13.0),
                        text("Suspend")
                            .font(tokens.ui_font_bold())
                            .size(tokens.fs(13.0)),
                    ]
                    .spacing(5)
                    .align_y(Alignment::Center)
                    .into()
                },
                self.suspend_armed,
                OverviewMsg::SuspendClick,
            )
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                row![
                    icon_text(tokens, "󰑓", 13.0),
                    text("Reload Hyprland")
                        .font(tokens.ui_font_bold())
                        .size(tokens.fs(13.0)),
                ]
                .spacing(5)
                .align_y(Alignment::Center),
                false,
                OverviewMsg::ReloadHyprland,
            )
            .width(Length::Fill),
        ]
        .spacing(8);

        root = root.push(ctrl_row1).push(ctrl_row2);

        // 4. COLLAPSIBLE OPTIONAL TOOLS HEALTH CHECK
        let check_bin = config::bin_exists;
        let tool_checks: [(&str, bool, &str); 9] = [
            (
                "Clipboard",
                check_bin("wl-paste") && check_bin("wl-copy"),
                "wl-clipboard",
            ),
            (
                "Wallpaper",
                check_bin("swww") || check_bin("awww") || check_bin("hyprpaper"),
                "swww / awww / hyprpaper",
            ),
            (
                "Screenshots",
                check_bin("lumine-capture")
                    || check_bin("hyprshot")
                    || check_bin("grimblast")
                    || (check_bin("grim") && check_bin("slurp")),
                "lumine-capture / grim+slurp",
            ),
            ("Audio", check_bin("pactl"), "pipewire-pulse / libpulse"),
            ("Network", check_bin("nmcli"), "networkmanager"),
            ("Bluetooth", check_bin("bluetoothctl"), "bluez-utils"),
            (
                "USB Automount",
                check_bin("udisksctl") && check_bin("lsblk"),
                "udisks2",
            ),
            (
                "YouTube Music",
                check_bin("mpv") && check_bin("yt-dlp"),
                "mpv + yt-dlp",
            ),
            ("Cloud Drive", check_bin("rclone"), "rclone"),
        ];
        let ready_cnt = tool_checks.iter().filter(|t| t.1).count();

        let tools_hdr_row = row![
            text(if self.tools_open { "▾" } else { "▸" })
                .font(tokens.mono_font_bold())
                .size(tokens.fs(12.0))
                .color(tokens.accent2(0.95))
                .width(Length::Fixed(14.0)),
            container(section_header(tokens, "OPTIONAL TOOLS CHECK")).width(Length::Fill),
            score_badge(tokens, format!("{}/{} ready", ready_cnt, tool_checks.len())),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        root = root.push(
            fav_item_btn(tokens, tools_hdr_row, false, OverviewMsg::ToggleTools)
                .width(Length::Fill),
        );

        if self.tools_open {
            let mut tools_col = column![].spacing(5);
            for (feature, ok, pkg_hint) in tool_checks {
                let mark_color = if ok {
                    tokens.accent2(0.95)
                } else {
                    tokens.fg_muted()
                };
                let tr = row![
                    text(if ok { "✓" } else { "○" })
                        .size(tokens.fs(11.0))
                        .color(mark_color)
                        .width(Length::Fixed(14.0)),
                    text(feature)
                        .size(tokens.fs(12.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                    subnote(tokens, if ok { "Ready" } else { pkg_hint }),
                ]
                .spacing(6)
                .align_y(Alignment::Center);
                tools_col = tools_col.push(tr);
            }
            root = root.push(sys_card(tokens, tools_col));
        }

        root.into()
    }
}

pub fn parse_cpu_times(stat: &str) -> Option<(u64, u64)> {
    let line = stat.lines().next()?;
    let nums: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse::<u64>().ok())
        .collect();
    if nums.len() < 4 {
        return None;
    }
    let idle = nums[3] + nums.get(4).copied().unwrap_or(0);
    let total: u64 = nums.iter().sum();
    Some((idle, total))
}

pub fn read_cpu_times() -> Option<(u64, u64)> {
    let text = fs::read_to_string("/proc/stat").ok()?;
    parse_cpu_times(&text)
}

pub fn parse_meminfo(meminfo: &str) -> Option<(f64, f64, f64)> {
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    for line in meminfo.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    if total_kb == 0 {
        return None;
    }
    let used_kb = total_kb.saturating_sub(avail_kb);
    let total_gb = total_kb as f64 / (1024.0 * 1024.0);
    let used_gb = used_kb as f64 / (1024.0 * 1024.0);
    let frac = (used_kb as f64 / total_kb as f64).clamp(0.0, 1.0);
    Some((used_gb, total_gb, frac))
}

pub fn format_uptime_secs(secs: u64) -> String {
    let days = secs / 86400;
    let hrs = (secs % 86400) / 3600;
    let mins = (secs % 3600) / 60;
    if days > 0 {
        format!("{}d {}h {}m", days, hrs, mins)
    } else if hrs > 0 {
        format!("{}h {}m", hrs, mins)
    } else {
        format!("{}m", mins)
    }
}

pub fn parse_nvidia_smi_csv(stdout: &str) -> Option<(String, Option<u32>, Option<u32>, Option<u32>, Option<u32>)> {
    let first = stdout.lines().next()?;
    let parts: Vec<&str> = first.split(',').map(|s| s.trim()).collect();
    if parts.len() < 5 {
        return None;
    }
    Some((
        parts[0].to_string(),
        parts[1].parse().ok(),
        parts[2].parse().ok(),
        parts[3].parse().ok(),
        parts[4].parse().ok(),
    ))
}

fn read_dnd_status(tools: &ToolsConfig) -> Option<bool> {
    match tools.notification_daemon.as_str() {
        "native" => Some(crate::surfaces::notifications::is_dnd()),
        "swaync" => Command::new("swaync-client")
            .arg("-D")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().eq_ignore_ascii_case("true")),
        "dunst" => Command::new("dunstctl")
            .arg("is-paused")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().eq_ignore_ascii_case("true")),
        "mako" => Command::new("makoctl")
            .arg("mode")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .any(|l| l.trim().eq_ignore_ascii_case("do-not-disturb"))
            }),
        _ => None,
    }
}

pub fn fetch_overview_snapshot(
    prev_cpu: Option<(u64, u64)>,
) -> (OverviewSnapshot, Option<(u64, u64)>) {
    let mut snap = OverviewSnapshot::default();
    let next_cpu = read_cpu_times();

    if let Some((idle, total)) = next_cpu {
        if let Some((p_idle, p_total)) = prev_cpu {
            let dt = total.saturating_sub(p_total);
            let di = idle.saturating_sub(p_idle);
            if dt > 0 {
                snap.cpu_pct = ((dt.saturating_sub(di)) as f64 / dt as f64) * 100.0;
            }
        }
    }

    if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
        if let Some((used_gb, total_gb, frac)) = parse_meminfo(&meminfo) {
            snap.mem_used_gb = used_gb;
            snap.mem_total_gb = total_gb;
            snap.mem_frac = frac;
        }
    }

    if let Ok(up) = fs::read_to_string("/proc/uptime") {
        if let Some(secs_f) = up
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<f64>().ok())
        {
            snap.uptime = format_uptime_secs(secs_f as u64);
        }
    }

    if let Ok(out) = Command::new("nvidia-smi")
        .args([
            "--query-gpu=name,temperature.gpu,utilization.gpu,memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ])
        .output()
    {
        if out.status.success() {
            let line = String::from_utf8_lossy(&out.stdout);
            if let Some((name, temp, util, vram_used, vram_total)) = parse_nvidia_smi_csv(&line) {
                snap.gpu_name = name;
                snap.gpu_temp = temp;
                snap.gpu_util = util;
                snap.gpu_vram_used = vram_used;
                snap.gpu_vram_total = vram_total;
            }
        }
    }

    let tools = config::get().tools;
    snap.dnd_enabled = read_dnd_status(&tools);

    (snap, next_cpu)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_stat_and_meminfo() {
        let stat = "cpu  100 10 40 800 50 0 0 0 0 0\ncpu0 50 5 20 400 25 0 0 0 0 0\n";
        assert_eq!(parse_cpu_times(stat), Some((850, 1000)));

        let mem = "MemTotal:       16777216 kB\nMemFree:         2000000 kB\nMemAvailable:    8388608 kB\n";
        let (used, total, frac) = parse_meminfo(mem).unwrap();
        assert!((total - 16.0).abs() < 0.01);
        assert!((used - 8.0).abs() < 0.01);
        assert!((frac - 0.5).abs() < 0.01);
    }

    #[test]
    fn formats_uptime_and_nvidia_smi() {
        assert_eq!(format_uptime_secs(90060), "1d 1h 1m");
        assert_eq!(format_uptime_secs(3720), "1h 2m");
        assert_eq!(format_uptime_secs(300), "5m");

        let csv = "NVIDIA GeForce RTX 4080, 47, 18, 2048, 16384\n";
        let (name, temp, util, used, total) = parse_nvidia_smi_csv(csv).unwrap();
        assert_eq!(name, "NVIDIA GeForce RTX 4080");
        assert_eq!(temp, Some(47));
        assert_eq!(util, Some(18));
        assert_eq!(used, Some(2048));
        assert_eq!(total, Some(16384));
    }
}
