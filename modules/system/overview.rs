use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, Box, Button, DrawingArea, Label, Orientation, ProgressBar};
use std::cell::Cell;
use std::fs;
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use super::{
    clear_box, launch_capture, launch_color_picker_inner, CaptureMode, SystemMsg, LAST_PICKED_COLOR,
};

thread_local! {
    static OVERVIEW_TOOLS_OPEN: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Debug, Default)]
pub(super) struct OverviewSnapshot {
    cpu_pct: f64,
    mem_used_gb: f64,
    mem_total_gb: f64,
    mem_frac: f64,
    uptime: String,
    gpu_name: String,
    gpu_temp: Option<u32>,
    gpu_util: Option<u32>,
    gpu_vram_used: Option<u32>,
    gpu_vram_total: Option<u32>,
    dnd_enabled: Option<bool>,
}

pub(super) fn read_cpu_times() -> Option<(u64, u64)> {
    let text = fs::read_to_string("/proc/stat").ok()?;
    let line = text.lines().next()?;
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

pub(super) fn fetch_overview_snapshot(prev_cpu: &mut Option<(u64, u64)>) -> OverviewSnapshot {
    let mut snap = OverviewSnapshot::default();

    if let Some((idle, total)) = read_cpu_times() {
        if let Some((p_idle, p_total)) = *prev_cpu {
            let dt = total.saturating_sub(p_total);
            let di = idle.saturating_sub(p_idle);
            if dt > 0 {
                snap.cpu_pct = ((dt.saturating_sub(di)) as f64 / dt as f64) * 100.0;
            }
        }
        *prev_cpu = Some((idle, total));
    }

    if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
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
        if total_kb > 0 {
            let used_kb = total_kb.saturating_sub(avail_kb);
            snap.mem_total_gb = total_kb as f64 / (1024.0 * 1024.0);
            snap.mem_used_gb = used_kb as f64 / (1024.0 * 1024.0);
            snap.mem_frac = (used_kb as f64 / total_kb as f64).clamp(0.0, 1.0);
        }
    }

    if let Ok(up) = fs::read_to_string("/proc/uptime") {
        if let Some(secs_f) = up
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<f64>().ok())
        {
            let secs = secs_f as u64;
            let days = secs / 86400;
            let hrs = (secs % 86400) / 3600;
            let mins = (secs % 3600) / 60;
            snap.uptime = if days > 0 {
                format!("{}d {}h {}m", days, hrs, mins)
            } else if hrs > 0 {
                format!("{}h {}m", hrs, mins)
            } else {
                format!("{}m", mins)
            };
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
            if let Some(first) = line.lines().next() {
                let parts: Vec<&str> = first.split(',').map(|s| s.trim()).collect();
                if parts.len() >= 5 {
                    snap.gpu_name = parts[0].to_string();
                    snap.gpu_temp = parts[1].parse().ok();
                    snap.gpu_util = parts[2].parse().ok();
                    snap.gpu_vram_used = parts[3].parse().ok();
                    snap.gpu_vram_total = parts[4].parse().ok();
                }
            }
        }
    }

    match crate::config::get().tools.notification_daemon.as_str() {
        "native" => {
            snap.dnd_enabled = Some(crate::notifications::is_dnd());
        }
        "swaync" => {
            if let Ok(out) = Command::new("swaync-client").arg("-D").output() {
                if out.status.success() {
                    let txt = String::from_utf8_lossy(&out.stdout).trim().to_lowercase();
                    snap.dnd_enabled = Some(txt == "true");
                }
            }
        }
        _ => {}
    }

    snap
}

pub(super) fn render_overview_page(
    container: &Box,
    snap: &OverviewSnapshot,
    suspend_armed: &Rc<Cell<bool>>,
    refresh_cb: &Rc<dyn Fn(&str, bool)>,
    close_drawer: &Rc<dyn Fn()>,
    tx: &mpsc::Sender<SystemMsg>,
) {
    clear_box(container);

    // 1. LIVE METRICS CARD
    let sys_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    let cpu_row = Box::builder().orientation(Orientation::Horizontal).build();
    let cpu_k = Label::builder()
        .label("CPU Usage")
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(vec!["plan-step".to_string()])
        .build();
    let cpu_v = Label::builder()
        .label(&format!("{:.0}%", snap.cpu_pct))
        .css_classes(vec!["fav-score-badge".to_string()])
        .build();
    cpu_row.append(&cpu_k);
    cpu_row.append(&cpu_v);
    let cpu_bar = ProgressBar::builder()
        .fraction((snap.cpu_pct / 100.0).clamp(0.0, 1.0))
        .css_classes(vec!["drive-progress".to_string()])
        .build();

    let mem_row = Box::builder().orientation(Orientation::Horizontal).build();
    let mem_k = Label::builder()
        .label("Memory")
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(vec!["plan-step".to_string()])
        .build();
    let mem_v = Label::builder()
        .label(&format!(
            "{:.1} / {:.1} GiB",
            snap.mem_used_gb, snap.mem_total_gb
        ))
        .css_classes(vec!["fav-score-badge".to_string()])
        .build();
    mem_row.append(&mem_k);
    mem_row.append(&mem_v);
    let mem_bar = ProgressBar::builder()
        .fraction(snap.mem_frac)
        .css_classes(vec!["drive-progress".to_string()])
        .build();

    sys_card.append(&cpu_row);
    sys_card.append(&cpu_bar);
    sys_card.append(&mem_row);
    sys_card.append(&mem_bar);

    if !snap.gpu_name.is_empty() {
        let gpu_row = Box::builder()
            .orientation(Orientation::Horizontal)
            .margin_top(2)
            .build();
        let gpu_k = Label::builder()
            .label(&snap.gpu_name)
            .halign(Align::Start)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(vec!["plan-step".to_string()])
            .build();
        let gpu_v_str = format!(
            "{}%  •  {}°C",
            snap.gpu_util.unwrap_or(0),
            snap.gpu_temp.unwrap_or(0)
        );
        let gpu_v = Label::builder()
            .label(&gpu_v_str)
            .css_classes(vec!["fav-score-badge".to_string()])
            .build();
        gpu_row.append(&gpu_k);
        gpu_row.append(&gpu_v);
        sys_card.append(&gpu_row);

        if let (Some(used), Some(total)) = (snap.gpu_vram_used, snap.gpu_vram_total) {
            if total > 0 {
                let vram_lbl = Label::builder()
                    .label(&format!("VRAM: {} / {} MiB", used, total))
                    .halign(Align::Start)
                    .css_classes(vec!["plan-subnote".to_string()])
                    .build();
                let vram_bar = ProgressBar::builder()
                    .fraction((used as f64 / total as f64).clamp(0.0, 1.0))
                    .css_classes(vec!["drive-progress".to_string()])
                    .build();
                sys_card.append(&vram_lbl);
                sys_card.append(&vram_bar);
            }
        }
    }

    if !snap.uptime.is_empty() {
        let up_lbl = Label::builder()
            .label(&format!("Uptime: {}", snap.uptime))
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .margin_top(2)
            .build();
        sys_card.append(&up_lbl);
    }

    container.append(&sys_card);

    // 2. CAPTURE & COLOR PICKER
    let cap_hdr = Label::builder()
        .label("CAPTURE & COLOR PICKER")
        .halign(Align::Start)
        .css_classes(vec!["fav-group-header".to_string()])
        .margin_top(6)
        .build();
    container.append(&cap_hdr);

    let cap_row1 = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .homogeneous(true)
        .build();

    let cap_region_btn = Button::builder()
        .label("󰩭 Region")
        .css_classes(vec!["primary-btn".to_string()])
        .tooltip_text("Capture region / editor (lumine-capture)")
        .build();
    {
        let close_c = close_drawer.clone();
        cap_region_btn.connect_clicked(move |_| {
            launch_capture(CaptureMode::RegionEditor, &close_c);
        });
    }

    let cap_mon_btn = Button::builder()
        .label("󰍹 Monitor")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Capture active monitor (lumine-capture -m)")
        .build();
    {
        let close_c = close_drawer.clone();
        cap_mon_btn.connect_clicked(move |_| {
            launch_capture(CaptureMode::Monitor, &close_c);
        });
    }

    let cap_full_btn = Button::builder()
        .label("󰹑 Full")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Capture all monitors (lumine-capture -f)")
        .build();
    {
        let close_c = close_drawer.clone();
        cap_full_btn.connect_clicked(move |_| {
            launch_capture(CaptureMode::Full, &close_c);
        });
    }

    cap_row1.append(&cap_region_btn);
    cap_row1.append(&cap_mon_btn);
    cap_row1.append(&cap_full_btn);
    container.append(&cap_row1);

    let cap_row2 = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .homogeneous(true)
        .build();

    let cap_ocr_btn = Button::builder()
        .label("󰗊 Region OCR")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Drag region to OCR text straight to clipboard")
        .build();
    {
        let close_c = close_drawer.clone();
        cap_ocr_btn.connect_clicked(move |_| {
            launch_capture(CaptureMode::RegionOcr, &close_c);
        });
    }

    let pick_color_btn = Button::builder()
        .label("󰈊 Pick Color")
        .css_classes(vec!["primary-btn".to_string()])
        .tooltip_text("Pick any screen pixel and copy #hex to clipboard")
        .build();
    {
        let close_c = close_drawer.clone();
        let tx_c = tx.clone();
        pick_color_btn.connect_clicked(move |_| {
            launch_color_picker_inner(&close_c, Some(tx_c.clone()));
        });
    }

    cap_row2.append(&cap_ocr_btn);
    cap_row2.append(&pick_color_btn);
    container.append(&cap_row2);

    if let Ok(guard) = LAST_PICKED_COLOR.lock() {
        if let Some((r, g, b)) = *guard {
            let hex = format!("#{:02x}{:02x}{:02x}", r, g, b);
            let rgb = format!("rgb({}, {}, {})", r, g, b);
            let swatch_row = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(8)
                .css_classes(vec!["plan-check-row".to_string()])
                .build();

            let swatch = DrawingArea::builder()
                .content_width(28)
                .content_height(28)
                .valign(Align::Center)
                .build();
            let (rf, gf, bf) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
            swatch.set_draw_func(move |_, cr, w, h| {
                let rad = 7.0;
                let wf = w as f64;
                let hf = h as f64;
                cr.new_sub_path();
                cr.arc(wf - rad, rad, rad, -std::f64::consts::FRAC_PI_2, 0.0);
                cr.arc(wf - rad, hf - rad, rad, 0.0, std::f64::consts::FRAC_PI_2);
                cr.arc(
                    rad,
                    hf - rad,
                    rad,
                    std::f64::consts::FRAC_PI_2,
                    std::f64::consts::PI,
                );
                cr.arc(
                    rad,
                    rad,
                    rad,
                    std::f64::consts::PI,
                    3.0 * std::f64::consts::FRAC_PI_2,
                );
                cr.close_path();
                cr.set_source_rgb(rf, gf, bf);
                let _ = cr.fill();
            });

            let hex_btn = Button::builder()
                .label(&hex)
                .css_classes(vec!["plan-fmt-btn".to_string()])
                .tooltip_text("Click to copy hex")
                .hexpand(true)
                .build();
            let hex_copy = hex.clone();
            hex_btn.connect_clicked(move |_| {
                let _ = Command::new("wl-copy").args(["--", &hex_copy]).spawn();
            });

            let rgb_btn = Button::builder()
                .label(&rgb)
                .css_classes(vec!["plan-fmt-btn".to_string()])
                .tooltip_text("Click to copy RGB")
                .hexpand(true)
                .build();
            let rgb_copy = rgb.clone();
            rgb_btn.connect_clicked(move |_| {
                let _ = Command::new("wl-copy").args(["--", &rgb_copy]).spawn();
            });

            swatch_row.append(&swatch);
            swatch_row.append(&hex_btn);
            swatch_row.append(&rgb_btn);
            container.append(&swatch_row);
        }
    }

    // 3. QUICK CONTROLS
    let ctrl_hdr = Label::builder()
        .label("QUICK CONTROLS")
        .halign(Align::Start)
        .css_classes(vec!["fav-group-header".to_string()])
        .margin_top(6)
        .build();
    container.append(&ctrl_hdr);

    let row1 = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .homogeneous(true)
        .build();

    let dnd_on = snap.dnd_enabled.unwrap_or(false);
    let dnd_btn = Button::builder()
        .label(if dnd_on { "DND: ON" } else { "DND: OFF" })
        .css_classes(if dnd_on {
            vec!["plan-fmt-btn".to_string(), "active".to_string()]
        } else {
            vec!["plan-fmt-btn".to_string()]
        })
        .build();
    let ref_dnd = refresh_cb.clone();
    dnd_btn.connect_clicked(move |_| {
        match crate::config::get().tools.notification_daemon.as_str() {
            "native" => {
                let _ = crate::notifications::toggle_dnd();
            }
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
        ref_dnd("overview", false);
    });

    let notif_btn = Button::builder()
        .label("Notifications")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .build();
    notif_btn.connect_clicked(move |_| {
        match crate::config::get().tools.notification_daemon.as_str() {
            "native" => crate::notifications::toggle_center(),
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
    });

    row1.append(&dnd_btn);
    row1.append(&notif_btn);
    container.append(&row1);

    let row2 = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .homogeneous(true)
        .build();

    let is_susp_armed = suspend_armed.get();
    let suspend_btn = Button::builder()
        .label(if is_susp_armed {
            "Sure? Suspend"
        } else {
            "󰤄 Suspend"
        })
        .css_classes(if is_susp_armed {
            vec!["plan-fmt-btn".to_string(), "active".to_string()]
        } else {
            vec!["plan-fmt-btn".to_string()]
        })
        .build();
    let susp_arm = suspend_armed.clone();
    let ref_susp = refresh_cb.clone();
    suspend_btn.connect_clicked(move |btn| {
        if susp_arm.get() {
            susp_arm.set(false);
            let _ = Command::new("systemctl").arg("suspend").spawn();
            return;
        }
        susp_arm.set(true);
        btn.set_label("Sure? Suspend");
        btn.add_css_class("active");
        let arm_r = susp_arm.clone();
        let ref_r = ref_susp.clone();
        glib::timeout_add_local_once(Duration::from_secs(3), move || {
            if arm_r.get() {
                arm_r.set(false);
                ref_r("overview", false);
            }
        });
    });

    let hypr_reload_btn = Button::builder()
        .label("󰑓 Reload Hyprland")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .build();
    hypr_reload_btn.connect_clicked(move |_| {
        crate::config::hypr_reload_preserving_overrides();
    });

    row2.append(&suspend_btn);
    row2.append(&hypr_reload_btn);
    container.append(&row2);

    // 4. COLLAPSIBLE OPTIONAL TOOLS HEALTH CHECK
    let check_bin = crate::config::bin_exists;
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
    let tools_open = OVERVIEW_TOOLS_OPEN.with(|c| c.get());

    let tools_hdr_btn = Button::builder()
        .css_classes(vec!["fav-item-btn".to_string()])
        .hexpand(true)
        .margin_top(6)
        .build();
    let tools_hdr_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let tools_chev = Label::builder()
        .label(if tools_open { "▾" } else { "▸" })
        .css_classes(vec!["fav-score-badge".to_string()])
        .width_request(12)
        .build();
    tools_hdr_row.append(&tools_chev);
    tools_hdr_row.append(
        &Label::builder()
            .label("OPTIONAL TOOLS CHECK")
            .halign(Align::Start)
            .hexpand(true)
            .css_classes(vec!["fav-group-header".to_string()])
            .build(),
    );
    tools_hdr_row.append(
        &Label::builder()
            .label(&format!("{}/{} ready", ready_cnt, tool_checks.len()))
            .halign(Align::End)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );
    tools_hdr_btn.set_child(Some(&tools_hdr_row));

    let tools_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .visible(tools_open)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    for (feature, ok, pkg_hint) in tool_checks {
        let tr = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .tooltip_text(&format!("Package / binary: {}", pkg_hint))
            .build();
        tr.append(
            &Label::builder()
                .label(if ok { "✓" } else { "○" })
                .css_classes(vec![if ok {
                    "fav-score-badge".to_string()
                } else {
                    "plan-subnote".to_string()
                }])
                .width_request(14)
                .build(),
        );
        tr.append(
            &Label::builder()
                .label(feature)
                .halign(Align::Start)
                .hexpand(true)
                .css_classes(vec!["plan-body".to_string()])
                .build(),
        );
        tr.append(
            &Label::builder()
                .label(if ok { "Ready" } else { pkg_hint })
                .halign(Align::End)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
        tools_card.append(&tr);
    }

    {
        let tc = tools_card.clone();
        let ch = tools_chev.clone();
        tools_hdr_btn.connect_clicked(move |_| {
            let next = !tc.is_visible();
            OVERVIEW_TOOLS_OPEN.with(|c| c.set(next));
            tc.set_visible(next);
            ch.set_label(if next { "▾" } else { "▸" });
        });
    }

    container.append(&tools_hdr_btn);
    container.append(&tools_card);
}
