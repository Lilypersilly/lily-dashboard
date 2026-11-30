use gtk4::prelude::*;
use gtk4::{Align, Box, Button, Label, Orientation};
use std::process::Command;
use std::sync::mpsc;

use super::{clear_box, SystemMsg};

#[derive(Clone, Debug)]
pub(super) struct BluetoothDevice {
    mac: String,
    name: String,
    icon: String,
    connected: bool,
    paired: bool,
    trusted: bool,
    battery: Option<u8>,
}

#[derive(Clone, Debug)]
pub(super) struct BluetoothSnapshot {
    available: bool,
    powered: bool,
    discovering: bool,
    controller_name: String,
    devices: Vec<BluetoothDevice>,
}

pub(super) fn fetch_bluetooth_snapshot() -> BluetoothSnapshot {
    if !crate::config::bin_exists("bluetoothctl") {
        return BluetoothSnapshot {
            available: false,
            powered: false,
            discovering: false,
            controller_name: String::new(),
            devices: Vec::new(),
        };
    }

    let show_out = Command::new("bluetoothctl")
        .arg("show")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();

    let mut powered = false;
    let mut discovering = false;
    let mut controller_name = "Bluetooth Adapter".to_string();
    let mut has_controller = false;
    for line in show_out.lines() {
        let t = line.trim();
        if t.starts_with("Controller ") {
            has_controller = true;
        } else if let Some(v) = t.strip_prefix("Name:") {
            controller_name = v.trim().to_string();
        } else if let Some(v) = t.strip_prefix("Powered:") {
            powered = v.trim().eq_ignore_ascii_case("yes");
        } else if let Some(v) = t.strip_prefix("Discovering:") {
            discovering = v.trim().eq_ignore_ascii_case("yes");
        }
    }

    if !has_controller {
        return BluetoothSnapshot {
            available: true,
            powered: false,
            discovering: false,
            controller_name: "No Bluetooth controller found".to_string(),
            devices: Vec::new(),
        };
    }

    let dev_out = Command::new("bluetoothctl")
        .arg("devices")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();

    let mut devices = Vec::new();
    for line in dev_out.lines() {
        let t = line.trim();
        let Some(rest) = t.strip_prefix("Device ") else {
            continue;
        };
        let mut parts = rest.splitn(2, ' ');
        let Some(mac) = parts.next() else {
            continue;
        };
        let fallback_name = parts.next().unwrap_or(mac).trim().to_string();

        let info_out = Command::new("bluetoothctl")
            .args(["info", mac])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();

        let mut name = fallback_name;
        let mut icon = String::new();
        let mut connected = false;
        let mut paired = false;
        let mut trusted = false;
        let mut battery: Option<u8> = None;

        for il in info_out.lines() {
            let it = il.trim();
            if let Some(v) = it.strip_prefix("Alias:") {
                let a = v.trim();
                if !a.is_empty() {
                    name = a.to_string();
                }
            } else if let Some(v) = it.strip_prefix("Icon:") {
                icon = v.trim().to_string();
            } else if let Some(v) = it.strip_prefix("Connected:") {
                connected = v.trim().eq_ignore_ascii_case("yes");
            } else if let Some(v) = it.strip_prefix("Paired:") {
                paired = v.trim().eq_ignore_ascii_case("yes");
            } else if let Some(v) = it.strip_prefix("Trusted:") {
                trusted = v.trim().eq_ignore_ascii_case("yes");
            } else if let Some(v) = it.strip_prefix("Battery Percentage:") {
                // e.g. "0x50 (80)"
                if let Some(start) = v.find('(') {
                    if let Some(end) = v[start + 1..].find(')') {
                        if let Ok(pct) = v[start + 1..start + 1 + end].trim().parse::<u8>() {
                            battery = Some(pct);
                        }
                    }
                }
            }
        }

        devices.push(BluetoothDevice {
            mac: mac.to_string(),
            name,
            icon,
            connected,
            paired,
            trusted,
            battery,
        });
    }

    devices.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.paired.cmp(&a.paired))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    BluetoothSnapshot {
        available: true,
        powered,
        discovering,
        controller_name,
        devices,
    }
}

pub(super) fn bt_device_glyph(icon: &str) -> &'static str {
    if icon.contains("headset") || icon.contains("headphone") || icon.contains("audio-card") {
        "󰋋"
    } else if icon.contains("mouse") {
        "󰍽"
    } else if icon.contains("keyboard") {
        "󰌌"
    } else if icon.contains("speaker") {
        "󰓃"
    } else if icon.contains("gaming") || icon.contains("joystick") {
        "󰖺"
    } else if icon.contains("phone") {
        "󰄜"
    } else {
        "󰂯"
    }
}

pub(super) fn render_bluetooth_page(
    container: &Box,
    status_lbl: &Label,
    snap: &BluetoothSnapshot,
    tx: &mpsc::Sender<SystemMsg>,
) {
    clear_box(container);

    if !snap.available {
        let card = Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(6)
            .css_classes(vec!["sys-card".to_string()])
            .build();
        card.append(
            &Label::builder()
                .label("Requires bluetoothctl (bluez-utils)")
                .halign(Align::Start)
                .css_classes(vec!["plan-h2".to_string()])
                .build(),
        );
        card.append(
            &Label::builder()
                .label("Install with: sudo pacman -S bluez bluez-utils && sudo systemctl enable --now bluetooth")
                .halign(Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
        container.append(&card);
        return;
    }

    // Adapter header card (Power + Scan)
    let ctrl_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .css_classes(vec!["sys-card".to_string()])
        .build();

    let ctrl_top = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .build();
    let ctrl_lbl = Label::builder()
        .label(&format!("󰂯  {}", snap.controller_name))
        .halign(Align::Start)
        .hexpand(true)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes(vec!["plan-body".to_string()])
        .build();
    let pwr_state_lbl = Label::builder()
        .label(if snap.powered { "ON" } else { "OFF" })
        .css_classes(vec!["fav-score-badge".to_string()])
        .build();
    ctrl_top.append(&ctrl_lbl);
    ctrl_top.append(&pwr_state_lbl);
    ctrl_card.append(&ctrl_top);

    let ctrl_btns = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();

    let pwr_btn = Button::builder()
        .label(if snap.powered { "Turn Off" } else { "Turn On" })
        .css_classes(if snap.powered {
            vec!["fav-item-btn".to_string(), "pinned".to_string()]
        } else {
            vec!["fav-item-btn".to_string()]
        })
        .hexpand(true)
        .build();
    {
        let next_on = !snap.powered;
        let tx_c = tx.clone();
        let st_c = status_lbl.clone();
        pwr_btn.connect_clicked(move |_| {
            st_c.set_label(if next_on {
                "Powering Bluetooth on..."
            } else {
                "Powering Bluetooth off..."
            });
            st_c.set_visible(true);
            let tx_bg = tx_c.clone();
            std::thread::spawn(move || {
                let arg = if next_on { "on" } else { "off" };
                let ok = Command::new("bluetoothctl")
                    .args(["power", arg])
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                let msg = if ok {
                    format!("Bluetooth turned {}", arg)
                } else {
                    format!(
                        "Failed to turn Bluetooth {} (is bluetooth.service running?)",
                        arg
                    )
                };
                let _ = tx_bg.send(SystemMsg::BluetoothAction(msg));
            });
        });
    }

    let scan_btn = Button::builder()
        .label(if snap.discovering {
            "Scanning..."
        } else {
            "Scan (8s)"
        })
        .css_classes(vec!["fav-item-btn".to_string()])
        .sensitive(snap.powered && !snap.discovering)
        .hexpand(true)
        .build();
    {
        let tx_c = tx.clone();
        let st_c = status_lbl.clone();
        scan_btn.connect_clicked(move |b| {
            b.set_sensitive(false);
            b.set_label("Scanning...");
            st_c.set_label("Scanning for nearby Bluetooth devices (8s)...");
            st_c.set_visible(true);
            let tx_bg = tx_c.clone();
            std::thread::spawn(move || {
                let _ = Command::new("bluetoothctl")
                    .args(["--timeout", "8", "scan", "on"])
                    .output();
                let _ = tx_bg.send(SystemMsg::BluetoothAction(
                    "Bluetooth scan complete".to_string(),
                ));
            });
        });
    }

    ctrl_btns.append(&pwr_btn);
    ctrl_btns.append(&scan_btn);
    ctrl_card.append(&ctrl_btns);
    container.append(&ctrl_card);

    if !snap.powered {
        container.append(
            &Label::builder()
                .label("Bluetooth is powered off. Click Turn On to manage devices.")
                .halign(Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
        return;
    }

    if snap.devices.is_empty() {
        container.append(
            &Label::builder()
                .label("No paired or discovered devices yet. Click Scan (8s) to search.")
                .halign(Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
        return;
    }

    let paired_devs: Vec<&BluetoothDevice> = snap
        .devices
        .iter()
        .filter(|d| d.paired || d.connected)
        .collect();
    let avail_devs: Vec<&BluetoothDevice> = snap
        .devices
        .iter()
        .filter(|d| !d.paired && !d.connected)
        .collect();

    let render_dev_list = |title: &str, devs: &[&BluetoothDevice]| {
        if devs.is_empty() {
            return;
        }
        container.append(
            &Label::builder()
                .label(title)
                .halign(Align::Start)
                .css_classes(vec!["fav-group-header".to_string()])
                .margin_top(4)
                .build(),
        );
        for dev in devs {
            let mut cls = vec!["sys-card".to_string()];
            if dev.connected {
                cls.push("pinned".to_string());
            }
            let card = Box::builder()
                .orientation(Orientation::Vertical)
                .spacing(6)
                .css_classes(cls)
                .build();

            let top = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(8)
                .build();
            let glyph = Label::builder()
                .label(bt_device_glyph(&dev.icon))
                .css_classes(vec!["plan-h2".to_string()])
                .build();
            let info_col = Box::builder()
                .orientation(Orientation::Vertical)
                .spacing(1)
                .hexpand(true)
                .build();
            let name_lbl = Label::builder()
                .label(&dev.name)
                .halign(Align::Start)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes(vec!["plan-body".to_string()])
                .build();
            let mut sub_parts = Vec::new();
            if dev.connected {
                sub_parts.push("Connected".to_string());
            } else if dev.paired {
                sub_parts.push("Paired".to_string());
            } else {
                sub_parts.push("Available".to_string());
            }
            if let Some(pct) = dev.battery {
                sub_parts.push(format!("󰥈 {}%", pct));
            }
            sub_parts.push(dev.mac.clone());
            let sub_lbl = Label::builder()
                .label(&sub_parts.join(" • "))
                .halign(Align::Start)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes(vec!["plan-subnote".to_string()])
                .build();
            info_col.append(&name_lbl);
            info_col.append(&sub_lbl);

            top.append(&glyph);
            top.append(&info_col);
            card.append(&top);

            let act_row = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .build();

            if dev.connected {
                let disc_btn = Button::builder()
                    .label("Disconnect")
                    .css_classes(vec!["fav-item-btn".to_string()])
                    .hexpand(true)
                    .build();
                let mac = dev.mac.clone();
                let dname = dev.name.clone();
                let tx_c = tx.clone();
                let st_c = status_lbl.clone();
                disc_btn.connect_clicked(move |_| {
                    st_c.set_label(&format!("Disconnecting {}...", dname));
                    st_c.set_visible(true);
                    let m = mac.clone();
                    let n = dname.clone();
                    let tx_bg = tx_c.clone();
                    std::thread::spawn(move || {
                        let ok = Command::new("bluetoothctl")
                            .args(["disconnect", &m])
                            .status()
                            .map(|s| s.success())
                            .unwrap_or(false);
                        let msg = if ok {
                            format!("Disconnected {}", n)
                        } else {
                            format!("Failed to disconnect {}", n)
                        };
                        let _ = tx_bg.send(SystemMsg::BluetoothAction(msg));
                    });
                });
                act_row.append(&disc_btn);
            } else if dev.paired {
                let conn_btn = Button::builder()
                    .label("Connect")
                    .css_classes(vec!["fav-item-btn".to_string(), "pinned".to_string()])
                    .hexpand(true)
                    .build();
                let mac = dev.mac.clone();
                let dname = dev.name.clone();
                let tx_c = tx.clone();
                let st_c = status_lbl.clone();
                conn_btn.connect_clicked(move |_| {
                    st_c.set_label(&format!("Connecting to {}...", dname));
                    st_c.set_visible(true);
                    let m = mac.clone();
                    let n = dname.clone();
                    let tx_bg = tx_c.clone();
                    std::thread::spawn(move || {
                        let ok = Command::new("bluetoothctl")
                            .args(["connect", &m])
                            .status()
                            .map(|s| s.success())
                            .unwrap_or(false);
                        let msg = if ok {
                            format!("Connected to {}", n)
                        } else {
                            format!("Could not connect to {} (make sure it's awake)", n)
                        };
                        let _ = tx_bg.send(SystemMsg::BluetoothAction(msg));
                    });
                });
                act_row.append(&conn_btn);
            } else {
                let pair_btn = Button::builder()
                    .label("Pair & Connect")
                    .css_classes(vec!["fav-item-btn".to_string(), "pinned".to_string()])
                    .hexpand(true)
                    .build();
                let mac = dev.mac.clone();
                let dname = dev.name.clone();
                let tx_c = tx.clone();
                let st_c = status_lbl.clone();
                pair_btn.connect_clicked(move |_| {
                    st_c.set_label(&format!("Pairing & connecting {}...", dname));
                    st_c.set_visible(true);
                    let m = mac.clone();
                    let n = dname.clone();
                    let tx_bg = tx_c.clone();
                    std::thread::spawn(move || {
                        let _ = Command::new("bluetoothctl").args(["trust", &m]).status();
                        let paired = Command::new("bluetoothctl")
                            .args(["pair", &m])
                            .status()
                            .map(|s| s.success())
                            .unwrap_or(false);
                        let conn = Command::new("bluetoothctl")
                            .args(["connect", &m])
                            .status()
                            .map(|s| s.success())
                            .unwrap_or(false);
                        let msg = if conn {
                            format!("Paired & connected {}", n)
                        } else if paired {
                            format!("Paired {} (click Connect to link)", n)
                        } else {
                            format!("Failed to pair {}", n)
                        };
                        let _ = tx_bg.send(SystemMsg::BluetoothAction(msg));
                    });
                });
                act_row.append(&pair_btn);
            }

            if dev.paired || dev.trusted {
                let rem_btn = Button::builder()
                    .label("Forget")
                    .css_classes(vec!["plan-line-del-btn".to_string()])
                    .tooltip_text("Remove / unpair device")
                    .build();
                let mac = dev.mac.clone();
                let dname = dev.name.clone();
                let tx_c = tx.clone();
                let st_c = status_lbl.clone();
                rem_btn.connect_clicked(move |_| {
                    st_c.set_label(&format!("Removing {}...", dname));
                    st_c.set_visible(true);
                    let m = mac.clone();
                    let n = dname.clone();
                    let tx_bg = tx_c.clone();
                    std::thread::spawn(move || {
                        let _ = Command::new("bluetoothctl").args(["remove", &m]).status();
                        let _ = tx_bg.send(SystemMsg::BluetoothAction(format!("Removed {}", n)));
                    });
                });
                act_row.append(&rem_btn);
            }

            card.append(&act_row);
            container.append(&card);
        }
    };

    render_dev_list("PAIRED & CONNECTED", &paired_devs);
    render_dev_list("DISCOVERED NEARBY", &avail_devs);
}
