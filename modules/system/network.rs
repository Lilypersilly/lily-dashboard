use gtk4::prelude::*;
use gtk4::{Align, Box, Button, Entry, Label, Orientation};
use std::cell::RefCell;
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;

use super::{clear_box, SystemMsg};

#[derive(Clone, Debug)]
pub(super) struct ActiveConn {
    pub(super) name: String,
    kind: String,
    device: String,
    pub(super) ip: String,
}

#[derive(Clone, Debug)]
pub(super) struct WifiNet {
    in_use: bool,
    ssid: String,
    signal: u8,
    security: String,
}

#[derive(Clone, Debug)]
pub(super) struct SavedConn {
    name: String,
    kind: String,
}

#[derive(Clone, Debug, Default)]
pub(super) struct NetworkSnapshot {
    wifi_enabled: bool,
    has_wifi_device: bool,
    pub(super) active: Vec<ActiveConn>,
    wifi_list: Vec<WifiNet>,
    saved_inactive: Vec<SavedConn>,
}


pub(super) fn split_nmcli_terse(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == ':' {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    fields.push(cur);
    fields
}

pub(super) fn fetch_device_ip(dev: &str) -> String {
    if dev.is_empty() || dev == "--" {
        return String::new();
    }
    if let Ok(out) = Command::new("nmcli")
        .args(["-t", "-f", "IP4.ADDRESS", "dev", "show", dev])
        .output()
    {
        let stdout = String::from_utf8_lossy(&out.stdout);
        for line in stdout.lines() {
            if let Some((_, val)) = line.split_once(':') {
                let ip = val.split('/').next().unwrap_or(val).trim();
                if !ip.is_empty() {
                    return ip.to_string();
                }
            }
        }
    }
    String::new()
}

pub(super) fn fetch_network_snapshot(rescan_wifi: bool) -> NetworkSnapshot {
    let mut snap = NetworkSnapshot::default();

    if let Ok(out) = Command::new("nmcli").args(["radio", "wifi"]).output() {
        snap.wifi_enabled = String::from_utf8_lossy(&out.stdout)
            .trim()
            .eq_ignore_ascii_case("enabled");
    }

    if let Ok(out) = Command::new("nmcli")
        .args(["-t", "-f", "TYPE", "dev"])
        .output()
    {
        snap.has_wifi_device = String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|l| l.trim() == "wifi");
    }

    let mut active_names = std::collections::HashSet::new();
    if let Ok(out) = Command::new("nmcli")
        .args(["-t", "-f", "NAME,TYPE,DEVICE", "con", "show", "--active"])
        .output()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let parts = split_nmcli_terse(line);
            if parts.len() >= 3 {
                let name = parts[0].clone();
                let kind = parts[1].clone();
                let device = parts[2].clone();
                if kind == "loopback" || name == "lo" {
                    continue;
                }
                let ip = fetch_device_ip(&device);
                active_names.insert(name.clone());
                snap.active.push(ActiveConn {
                    name,
                    kind,
                    device,
                    ip,
                });
            }
        }
    }

    if let Ok(out) = Command::new("nmcli")
        .args(["-t", "-f", "NAME,TYPE", "con", "show"])
        .output()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let parts = split_nmcli_terse(line);
            if parts.len() >= 2 {
                let name = parts[0].clone();
                let kind = parts[1].clone();
                if kind == "loopback" || name == "lo" || active_names.contains(&name) {
                    continue;
                }
                snap.saved_inactive.push(SavedConn { name, kind });
            }
        }
    }

    if snap.has_wifi_device && snap.wifi_enabled {
        let mut args = vec![
            "-t",
            "-f",
            "IN-USE,SSID,SIGNAL,SECURITY",
            "dev",
            "wifi",
            "list",
        ];
        if rescan_wifi {
            args.push("--rescan");
            args.push("yes");
        } else {
            args.push("--rescan");
            args.push("no");
        }
        if let Ok(out) = Command::new("nmcli").args(&args).output() {
            let mut seen = std::collections::HashSet::new();
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let parts = split_nmcli_terse(line);
                if parts.len() >= 4 {
                    let in_use = parts[0].trim() == "*";
                    let ssid = parts[1].trim().to_string();
                    if ssid.is_empty() || !seen.insert(ssid.clone()) {
                        continue;
                    }
                    let signal = parts[2].trim().parse::<u8>().unwrap_or(0);
                    let security = parts[3].trim().to_string();
                    snap.wifi_list.push(WifiNet {
                        in_use,
                        ssid,
                        signal,
                        security,
                    });
                }
            }
            snap.wifi_list.sort_by(|a, b| {
                b.in_use
                    .cmp(&a.in_use)
                    .then_with(|| b.signal.cmp(&a.signal))
            });
        }
    }

    snap
}


pub(super) fn render_network_page(
    container: &Box,
    status_lbl: &Label,
    snap: &NetworkSnapshot,
    wifi_pw_target: &Rc<RefCell<Option<String>>>,
    refresh_cb: &Rc<dyn Fn(&str, bool)>,
    tx: &mpsc::Sender<SystemMsg>,
) {
    clear_box(container);

    // 1. ACTIVE CONNECTIONS
    let active_hdr = Label::builder()
        .label("ACTIVE CONNECTIONS")
        .halign(Align::Start)
        .css_classes(vec!["fav-group-header".to_string()])
        .build();
    container.append(&active_hdr);

    if snap.active.is_empty() {
        let empty = Label::builder()
            .label("No active network connections.")
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .build();
        container.append(&empty);
    } else {
        for conn in &snap.active {
            let card = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(8)
                .css_classes(vec!["plan-check-row".to_string()])
                .build();
            let col = Box::builder()
                .orientation(Orientation::Vertical)
                .spacing(2)
                .hexpand(true)
                .build();
            let name_lbl = Label::builder()
                .label(&conn.name)
                .halign(Align::Start)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes(vec!["plan-step".to_string()])
                .build();
            let sub_text = if conn.ip.is_empty() {
                format!("{} ({})", conn.kind, conn.device)
            } else {
                format!("{}  •  {}", conn.device, conn.ip)
            };
            let sub = Label::builder()
                .label(&sub_text)
                .halign(Align::Start)
                .css_classes(vec!["plan-subnote".to_string()])
                .build();
            col.append(&name_lbl);
            col.append(&sub);

            let disc_btn = Button::builder()
                .label("Disconnect")
                .css_classes(vec!["plan-close-btn".to_string()])
                .valign(Align::Center)
                .build();
            let cname = conn.name.clone();
            let tx_d = tx.clone();
            let st_d = status_lbl.clone();
            disc_btn.connect_clicked(move |_| {
                st_d.set_label(&format!("Disconnecting {}...", cname));
                st_d.set_visible(true);
                let name_bg = cname.clone();
                let tx_bg = tx_d.clone();
                std::thread::spawn(move || {
                    let ok = Command::new("nmcli")
                        .args(["con", "down", &name_bg])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    let msg = if ok {
                        format!("Disconnected {}", name_bg)
                    } else {
                        format!("Failed to disconnect {}", name_bg)
                    };
                    let _ = tx_bg.send(SystemMsg::NetworkAction(msg));
                });
            });

            card.append(&col);
            card.append(&disc_btn);
            container.append(&card);
        }
    }

    // 2. WI-FI SECTION (if Wi-Fi hardware is present)
    if snap.has_wifi_device {
        let wifi_hdr_row = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .margin_top(6)
            .build();
        let wifi_hdr = Label::builder()
            .label("WI-FI")
            .halign(Align::Start)
            .hexpand(true)
            .css_classes(vec!["fav-group-header".to_string()])
            .build();
        let wifi_toggle = Button::builder()
            .label(if snap.wifi_enabled { "Wi-Fi: ON" } else { "Wi-Fi: OFF" })
            .css_classes(if snap.wifi_enabled {
                vec!["plan-fmt-btn".to_string(), "active".to_string()]
            } else {
                vec!["plan-fmt-btn".to_string()]
            })
            .build();
        let scan_btn = Button::builder()
            .label("Scan")
            .css_classes(vec!["plan-close-btn".to_string()])
            .sensitive(snap.wifi_enabled)
            .build();

        let cur_on = snap.wifi_enabled;
        let tx_t = tx.clone();
        wifi_toggle.connect_clicked(move |_| {
            let next = if cur_on { "off" } else { "on" };
            let tx_bg = tx_t.clone();
            std::thread::spawn(move || {
                let _ = Command::new("nmcli").args(["radio", "wifi", next]).status();
                let _ = tx_bg.send(SystemMsg::NetworkAction(format!(
                    "Wi-Fi turned {}",
                    next.to_uppercase()
                )));
            });
        });

        let ref_s = refresh_cb.clone();
        let st_s = status_lbl.clone();
        scan_btn.connect_clicked(move |_| {
            st_s.set_label("Scanning Wi-Fi networks...");
            st_s.set_visible(true);
            ref_s("network", true);
        });

        wifi_hdr_row.append(&wifi_hdr);
        wifi_hdr_row.append(&wifi_toggle);
        wifi_hdr_row.append(&scan_btn);
        container.append(&wifi_hdr_row);

        // Inline password prompt if user clicked a secured Wi-Fi network
        if let Some(target_ssid) = wifi_pw_target.borrow().clone() {
            let pw_card = Box::builder()
                .orientation(Orientation::Vertical)
                .spacing(6)
                .css_classes(vec!["plan-check-row".to_string()])
                .build();
            let pw_lbl = Label::builder()
                .label(&format!("Password for {}:", target_ssid))
                .halign(Align::Start)
                .css_classes(vec!["plan-step".to_string()])
                .build();
            let pw_entry = Entry::builder()
                .placeholder_text("Enter Wi-Fi passphrase...")
                .visibility(false)
                .css_classes(vec!["fav-search".to_string()])
                .build();
            let btn_row = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .build();
            let conn_btn = Button::builder()
                .label("Connect")
                .css_classes(vec!["plan-fmt-btn".to_string(), "active".to_string()])
                .hexpand(true)
                .build();
            let cancel_btn = Button::builder()
                .label("Cancel")
                .css_classes(vec!["plan-close-btn".to_string()])
                .build();
            btn_row.append(&conn_btn);
            btn_row.append(&cancel_btn);
            pw_card.append(&pw_lbl);
            pw_card.append(&pw_entry);
            pw_card.append(&btn_row);
            container.append(&pw_card);

            let do_connect = {
                let ssid_c = target_ssid.clone();
                let entry_c = pw_entry.clone();
                let pw_slot = wifi_pw_target.clone();
                let tx_c = tx.clone();
                let st_c = status_lbl.clone();
                Rc::new(move || {
                    let pass = entry_c.text().to_string();
                    *pw_slot.borrow_mut() = None;
                    st_c.set_label(&format!("Connecting to {}...", ssid_c));
                    st_c.set_visible(true);
                    let ssid_bg = ssid_c.clone();
                    let tx_bg = tx_c.clone();
                    std::thread::spawn(move || {
                        let out = Command::new("nmcli")
                            .args(["dev", "wifi", "connect", &ssid_bg, "password", &pass])
                            .output();
                        let msg = match out {
                            Ok(o) if o.status.success() => format!("Connected to {}", ssid_bg),
                            Ok(o) => {
                                let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
                                format!("Failed: {}", err)
                            }
                            Err(e) => format!("Failed: {}", e),
                        };
                        let _ = tx_bg.send(SystemMsg::NetworkAction(msg));
                    });
                })
            };

            let dc_btn = do_connect.clone();
            conn_btn.connect_clicked(move |_| dc_btn());
            let dc_ent = do_connect.clone();
            pw_entry.connect_activate(move |_| dc_ent());

            let pw_cancel = wifi_pw_target.clone();
            let ref_cancel = refresh_cb.clone();
            cancel_btn.connect_clicked(move |_| {
                *pw_cancel.borrow_mut() = None;
                ref_cancel("network", false);
            });
        }

        if snap.wifi_enabled {
            for net in snap.wifi_list.iter().take(12) {
                let mut classes = vec!["fav-item-btn".to_string()];
                if net.in_use {
                    classes.push("pinned".to_string());
                }
                let btn = Button::builder()
                    .css_classes(classes)
                    .hexpand(true)
                    .build();
                let row = Box::builder()
                    .orientation(Orientation::Horizontal)
                    .spacing(8)
                    .build();
                let lock_str = if net.security.is_empty() || net.security == "--" {
                    ""
                } else {
                    " "
                };
                let lbl = Label::builder()
                    .label(&format!("{}{}", lock_str, net.ssid))
                    .halign(Align::Start)
                    .hexpand(true)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .css_classes(vec!["plan-body".to_string()])
                    .build();
                let sig = Label::builder()
                    .label(&if net.in_use {
                        format!("{}% (ON)", net.signal)
                    } else {
                        format!("{}%", net.signal)
                    })
                    .css_classes(vec!["fav-score-badge".to_string()])
                    .build();
                row.append(&lbl);
                row.append(&sig);
                btn.set_child(Some(&row));

                let ssid_c = net.ssid.clone();
                let secured = !net.security.is_empty() && net.security != "--";
                let in_use = net.in_use;
                let pw_slot = wifi_pw_target.clone();
                let tx_w = tx.clone();
                let ref_w = refresh_cb.clone();
                let st_w = status_lbl.clone();

                btn.connect_clicked(move |_| {
                    if in_use {
                        return;
                    }
                    // Try connecting with existing saved profile or open network first
                    let has_saved = Command::new("nmcli")
                        .args(["con", "show", &ssid_c])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    if has_saved || !secured {
                        st_w.set_label(&format!("Connecting to {}...", ssid_c));
                        st_w.set_visible(true);
                        let ssid_bg = ssid_c.clone();
                        let tx_bg = tx_w.clone();
                        std::thread::spawn(move || {
                            let ok = if has_saved {
                                Command::new("nmcli")
                                    .args(["con", "up", &ssid_bg])
                                    .status()
                                    .map(|s| s.success())
                                    .unwrap_or(false)
                            } else {
                                Command::new("nmcli")
                                    .args(["dev", "wifi", "connect", &ssid_bg])
                                    .status()
                                    .map(|s| s.success())
                                    .unwrap_or(false)
                            };
                            let msg = if ok {
                                format!("Connected to {}", ssid_bg)
                            } else {
                                format!("Failed to connect to {}", ssid_bg)
                            };
                            let _ = tx_bg.send(SystemMsg::NetworkAction(msg));
                        });
                    } else {
                        *pw_slot.borrow_mut() = Some(ssid_c.clone());
                        ref_w("network", false);
                    }
                });
                container.append(&btn);
            }
        }
    }

    // 3. SAVED PROFILES / VPNS
    if !snap.saved_inactive.is_empty() {
        let saved_hdr = Label::builder()
            .label("SAVED PROFILES & VPNS")
            .halign(Align::Start)
            .css_classes(vec!["fav-group-header".to_string()])
            .margin_top(6)
            .build();
        container.append(&saved_hdr);

        for conn in snap.saved_inactive.iter().take(10) {
            let btn = Button::builder()
                .css_classes(vec!["fav-item-btn".to_string()])
                .hexpand(true)
                .build();
            let row = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(8)
                .build();
            let lbl = Label::builder()
                .label(&conn.name)
                .halign(Align::Start)
                .hexpand(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes(vec!["plan-body".to_string()])
                .build();
            let badge = Label::builder()
                .label(&format!("{} ->", conn.kind))
                .css_classes(vec!["fav-score-badge".to_string()])
                .build();
            row.append(&lbl);
            row.append(&badge);
            btn.set_child(Some(&row));

            let cname = conn.name.clone();
            let tx_c = tx.clone();
            let st_c = status_lbl.clone();
            btn.connect_clicked(move |_| {
                st_c.set_label(&format!("Connecting {}...", cname));
                st_c.set_visible(true);
                let name_bg = cname.clone();
                let tx_bg = tx_c.clone();
                std::thread::spawn(move || {
                    let ok = Command::new("nmcli")
                        .args(["con", "up", &name_bg])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    let msg = if ok {
                        format!("Connected {}", name_bg)
                    } else {
                        format!("Failed to connect {}", name_bg)
                    };
                    let _ = tx_bg.send(SystemMsg::NetworkAction(msg));
                });
            });
            container.append(&btn);
        }
    }
}

