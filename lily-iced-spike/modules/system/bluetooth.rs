use iced::widget::{column, container, row, text};
use iced::{alignment, Alignment, Element, Length, Task};
use std::process::Command;

use crate::chrome::spawn_blocking_task;
use crate::core::config;
use crate::core::module::ModuleContext;
use crate::style::widgets::{
    fav_item_btn, flat_section, icon_text, line_del_btn, score_badge, section_header, subnote,
};
use crate::style::StyleTokens;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BluetoothDevice {
    pub mac: String,
    pub name: String,
    pub icon: String,
    pub connected: bool,
    pub paired: bool,
    pub trusted: bool,
    pub battery: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BluetoothSnapshot {
    pub available: bool,
    pub powered: bool,
    pub discovering: bool,
    pub controller_name: String,
    pub devices: Vec<BluetoothDevice>,
}

impl Default for BluetoothSnapshot {
    fn default() -> Self {
        Self {
            available: config::bin_exists("bluetoothctl"),
            powered: false,
            discovering: false,
            controller_name: String::new(),
            devices: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum BluetoothMsg {
    Refresh,
    SnapshotLoaded {
        gen: u64,
        snap: BluetoothSnapshot,
    },
    TogglePower,
    StartScan,
    Disconnect {
        mac: String,
        name: String,
    },
    Connect {
        mac: String,
        name: String,
    },
    PairAndConnect {
        mac: String,
        name: String,
    },
    Forget {
        mac: String,
        name: String,
    },
    ActionDone(String),
}

#[derive(Clone, Debug)]
pub struct BluetoothState {
    pub snapshot: BluetoothSnapshot,
    pub status_msg: Option<String>,
    scanning_local: bool,
    in_flight: bool,
    gen: u64,
}

impl Default for BluetoothState {
    fn default() -> Self {
        Self::new()
    }
}

impl BluetoothState {
    pub fn new() -> Self {
        Self {
            snapshot: BluetoothSnapshot::default(),
            status_msg: None,
            scanning_local: false,
            in_flight: false,
            gen: 1,
        }
    }

    pub fn invalidate(&mut self) {
        self.in_flight = false;
        self.scanning_local = false;
        self.gen = self.gen.wrapping_add(1);
    }

    pub fn trigger_refresh(&mut self) -> Task<BluetoothMsg> {
        if self.in_flight {
            return Task::none();
        }
        self.in_flight = true;
        let gen = self.gen;
        spawn_blocking_task(move || BluetoothMsg::SnapshotLoaded {
            gen,
            snap: fetch_bluetooth_snapshot(),
        })
    }

    pub fn update(&mut self, msg: BluetoothMsg, ctx: &mut ModuleContext<'_>) -> Task<BluetoothMsg> {
        match msg {
            BluetoothMsg::Refresh => self.trigger_refresh(),
            BluetoothMsg::SnapshotLoaded { gen, snap } => {
                if gen == self.gen {
                    self.in_flight = false;
                    self.snapshot = snap;
                }
                Task::none()
            }
            BluetoothMsg::TogglePower => {
                ctx.play_sound("button_click");
                let next_on = !self.snapshot.powered;
                self.status_msg = Some(
                    if next_on {
                        "Powering Bluetooth on..."
                    } else {
                        "Powering Bluetooth off..."
                    }
                    .to_string(),
                );
                spawn_blocking_task(move || {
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
                    BluetoothMsg::ActionDone(msg)
                })
            }
            BluetoothMsg::StartScan => {
                if self.scanning_local || self.snapshot.discovering || !self.snapshot.powered {
                    return Task::none();
                }
                ctx.play_sound("button_click");
                self.scanning_local = true;
                self.status_msg =
                    Some("Scanning for nearby Bluetooth devices (8s)...".to_string());
                spawn_blocking_task(|| {
                    let _ = Command::new("bluetoothctl")
                        .args(["--timeout", "8", "scan", "on"])
                        .output();
                    BluetoothMsg::ActionDone("Bluetooth scan complete".to_string())
                })
            }
            BluetoothMsg::Disconnect { mac, name } => {
                ctx.play_sound("button_click");
                self.status_msg = Some(format!("Disconnecting {}...", name));
                spawn_blocking_task(move || {
                    let ok = Command::new("bluetoothctl")
                        .args(["disconnect", &mac])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    let msg = if ok {
                        format!("Disconnected {}", name)
                    } else {
                        format!("Failed to disconnect {}", name)
                    };
                    BluetoothMsg::ActionDone(msg)
                })
            }
            BluetoothMsg::Connect { mac, name } => {
                ctx.play_sound("button_click");
                self.status_msg = Some(format!("Connecting to {}...", name));
                spawn_blocking_task(move || {
                    let ok = Command::new("bluetoothctl")
                        .args(["connect", &mac])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    let msg = if ok {
                        format!("Connected to {}", name)
                    } else {
                        format!("Could not connect to {} (make sure it's awake)", name)
                    };
                    BluetoothMsg::ActionDone(msg)
                })
            }
            BluetoothMsg::PairAndConnect { mac, name } => {
                ctx.play_sound("button_click");
                self.status_msg = Some(format!("Pairing & connecting {}...", name));
                spawn_blocking_task(move || {
                    let _ = Command::new("bluetoothctl").args(["trust", &mac]).status();
                    let paired = Command::new("bluetoothctl")
                        .args(["pair", &mac])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    let conn = Command::new("bluetoothctl")
                        .args(["connect", &mac])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    let msg = if conn {
                        format!("Paired & connected {}", name)
                    } else if paired {
                        format!("Paired {} (click Connect to link)", name)
                    } else {
                        format!("Failed to pair {}", name)
                    };
                    BluetoothMsg::ActionDone(msg)
                })
            }
            BluetoothMsg::Forget { mac, name } => {
                ctx.play_sound("destructive_click");
                self.status_msg = Some(format!("Removing {}...", name));
                spawn_blocking_task(move || {
                    let _ = Command::new("bluetoothctl").args(["remove", &mac]).status();
                    BluetoothMsg::ActionDone(format!("Removed {}", name))
                })
            }
            BluetoothMsg::ActionDone(msg) => {
                self.scanning_local = false;
                self.status_msg = Some(msg);
                self.trigger_refresh()
            }
        }
    }

    pub fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, BluetoothMsg> {
        let snap = &self.snapshot;
        let mut root = column![].spacing(10).width(Length::Fill);

        if let Some(ref msg) = self.status_msg {
            if !msg.is_empty() {
                root = root.push(subnote(tokens, msg.as_str()));
            }
        }

        if !snap.available {
            let card = column![
                text("Requires bluetoothctl (bluez-utils)")
                    .size(tokens.fs(13.0))
                    .color(tokens.fg_main()),
                subnote(
                    tokens,
                    "Install with: sudo pacman -S bluez bluez-utils && sudo systemctl enable --now bluetooth",
                ),
            ]
            .spacing(6);
            root = root.push(flat_section(card));
            return root.into();
        }

        // Adapter header (Power + Scan)
        let scanning = self.scanning_local || snap.discovering;
        let mut scan_btn = fav_item_btn(
            tokens,
            container(
                text(if scanning { "Scanning..." } else { "Scan (8s)" })
                    .font(tokens.ui_font_bold())
                    .size(tokens.fs(12.0)),
            )
            .width(Length::Fill)
            .align_x(alignment::Horizontal::Center),
            false,
            BluetoothMsg::StartScan,
        )
        .width(Length::Fill);
        if !snap.powered || scanning {
            scan_btn = scan_btn.disabled(true);
        }

        let ctrl_card = column![
            row![
                icon_text(tokens, "󰂯", 15.0).color(tokens.accent2(0.95)),
                text(&snap.controller_name)
                    .font(tokens.ui_font_bold())
                    .size(tokens.fs(14.0))
                    .color(tokens.fg_main())
                    .width(Length::Fill),
                score_badge(tokens, if snap.powered { "ON" } else { "OFF" }),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            row![
                fav_item_btn(
                    tokens,
                    container(
                        text(if snap.powered { "Turn Off" } else { "Turn On" })
                            .font(tokens.ui_font_bold())
                            .size(tokens.fs(12.0)),
                    )
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center),
                    snap.powered,
                    BluetoothMsg::TogglePower,
                )
                .width(Length::Fill),
                scan_btn,
            ]
            .spacing(6),
        ]
        .spacing(8);
        root = root.push(flat_section(ctrl_card));

        if !snap.powered {
            root = root.push(subnote(
                tokens,
                "Bluetooth is powered off. Click Turn On to manage devices.",
            ));
            return root.into();
        }

        if snap.devices.is_empty() {
            root = root.push(subnote(
                tokens,
                "No paired or discovered devices yet. Click Scan (8s) to search.",
            ));
            return root.into();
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

        root = push_dev_list(root, tokens, "PAIRED & CONNECTED", &paired_devs);
        root = push_dev_list(root, tokens, "DISCOVERED NEARBY", &avail_devs);

        root.into()
    }
}

fn push_dev_list<'a>(
    mut root: iced::widget::Column<'a, BluetoothMsg>,
    tokens: &'a StyleTokens,
    title: &'static str,
    devs: &[&'a BluetoothDevice],
) -> iced::widget::Column<'a, BluetoothMsg> {
    if devs.is_empty() {
        return root;
    }
    root = root.push(section_header(tokens, title));
    for dev in devs {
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

        let top = row![
            icon_text(tokens, bt_device_glyph(&dev.icon), 16.0).color(tokens.accent2(0.95)),
            column![
                text(&dev.name)
                    .font(tokens.ui_font_bold())
                    .size(tokens.fs(13.0))
                    .color(tokens.fg_main()),
                subnote(tokens, sub_parts.join(" • ")),
            ]
            .spacing(1)
            .width(Length::Fill),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let mut act_row = row![].spacing(6).align_y(Alignment::Center);
        if dev.connected {
            act_row = act_row.push(
                fav_item_btn(
                    tokens,
                    container(
                        text("Disconnect")
                            .font(tokens.ui_font_bold())
                            .size(tokens.fs(12.0)),
                    )
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center),
                    false,
                    BluetoothMsg::Disconnect {
                        mac: dev.mac.clone(),
                        name: dev.name.clone(),
                    },
                )
                .width(Length::Fill),
            );
        } else if dev.paired {
            act_row = act_row.push(
                fav_item_btn(
                    tokens,
                    container(
                        text("Connect")
                            .font(tokens.ui_font_bold())
                            .size(tokens.fs(12.0)),
                    )
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center),
                    true,
                    BluetoothMsg::Connect {
                        mac: dev.mac.clone(),
                        name: dev.name.clone(),
                    },
                )
                .width(Length::Fill),
            );
        } else {
            act_row = act_row.push(
                fav_item_btn(
                    tokens,
                    container(
                        text("Pair & Connect")
                            .font(tokens.ui_font_bold())
                            .size(tokens.fs(12.0)),
                    )
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center),
                    true,
                    BluetoothMsg::PairAndConnect {
                        mac: dev.mac.clone(),
                        name: dev.name.clone(),
                    },
                )
                .width(Length::Fill),
            );
        }

        if dev.paired || dev.trusted {
            act_row = act_row.push(line_del_btn(
                tokens,
                "Forget",
                BluetoothMsg::Forget {
                    mac: dev.mac.clone(),
                    name: dev.name.clone(),
                },
            ));
        }

        let card = column![top, act_row].spacing(6);
        root = root.push(flat_section(card));
    }
    root
}

// =============================================================================
// BLUETOOTHCTL PARSERS & FETCHER
// =============================================================================

pub fn parse_bt_show(stdout: &str) -> (bool, bool, bool, String) {
    let mut has_controller = false;
    let mut powered = false;
    let mut discovering = false;
    let mut controller_name = "Bluetooth Adapter".to_string();

    for line in stdout.lines() {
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

    (has_controller, powered, discovering, controller_name)
}

pub fn parse_bt_devices_list(stdout: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let t = line.trim();
        let Some(rest) = t.strip_prefix("Device ") else {
            continue;
        };
        let mut parts = rest.splitn(2, ' ');
        let Some(mac) = parts.next() else {
            continue;
        };
        let fallback_name = parts.next().unwrap_or(mac).trim().to_string();
        out.push((mac.to_string(), fallback_name));
    }
    out
}

pub fn parse_bt_device_info(mac: &str, fallback_name: &str, info_out: &str) -> BluetoothDevice {
    let mut name = fallback_name.to_string();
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
            if let Some(start) = v.find('(') {
                if let Some(end) = v[start + 1..].find(')') {
                    if let Ok(pct) = v[start + 1..start + 1 + end].trim().parse::<u8>() {
                        battery = Some(pct);
                    }
                }
            }
        }
    }

    BluetoothDevice {
        mac: mac.to_string(),
        name,
        icon,
        connected,
        paired,
        trusted,
        battery,
    }
}

pub fn bt_device_glyph(icon: &str) -> &'static str {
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

pub fn fetch_bluetooth_snapshot() -> BluetoothSnapshot {
    if !config::bin_exists("bluetoothctl") {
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

    let (has_controller, powered, discovering, controller_name) = parse_bt_show(&show_out);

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
    for (mac, fallback_name) in parse_bt_devices_list(&dev_out) {
        let info_out = Command::new("bluetoothctl")
            .args(["info", &mac])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        devices.push(parse_bt_device_info(&mac, &fallback_name, &info_out));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bluetoothctl_show_devices_and_battery() {
        let show = "\
Controller AA:BB:CC:DD:EE:FF (public)
\tName: lily-arch
\tPowered: yes
\tDiscovering: no
";
        let (has_ctrl, powered, discovering, name) = parse_bt_show(show);
        assert!(has_ctrl);
        assert!(powered);
        assert!(!discovering);
        assert_eq!(name, "lily-arch");

        let devs = parse_bt_devices_list("Device 11:22:33:44:55:66 Sony WH-1000XM5\n");
        assert_eq!(devs.len(), 1);

        let info = "\
Device 11:22:33:44:55:66 (public)
\tAlias: WH-1000XM5
\tIcon: audio-headset
\tPaired: yes
\tTrusted: yes
\tConnected: yes
\tBattery Percentage: 0x50 (80)
";
        let parsed = parse_bt_device_info(&devs[0].0, &devs[0].1, info);
        assert_eq!(parsed.name, "WH-1000XM5");
        assert!(parsed.connected);
        assert!(parsed.paired);
        assert!(parsed.trusted);
        assert_eq!(parsed.battery, Some(80));
        assert_eq!(bt_device_glyph(&parsed.icon), "󰋋");
        assert_eq!(bt_device_glyph("input-mouse"), "󰍽");
    }
}
