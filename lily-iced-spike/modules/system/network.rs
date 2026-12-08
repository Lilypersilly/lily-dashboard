use iced::widget::{column, row, text, Space};
use iced::{Alignment, Element, Length, Task};
use std::collections::HashSet;
use std::process::Command;

use crate::chrome::spawn_blocking_task;
use crate::core::module::{zeroize_string, ModuleContext};
use crate::style::widgets::{
    fav_item_btn, icon_text, plan_close_btn, plan_fmt_btn, score_badge, section_header, subnote,
    sys_card, themed_input,
};
use crate::style::StyleTokens;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveConn {
    pub name: String,
    pub kind: String,
    pub device: String,
    pub ip: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiNet {
    pub in_use: bool,
    pub ssid: String,
    pub signal: u8,
    pub security: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedConn {
    pub name: String,
    pub kind: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkSnapshot {
    pub wifi_enabled: bool,
    pub has_wifi_device: bool,
    pub active: Vec<ActiveConn>,
    pub wifi_list: Vec<WifiNet>,
    pub saved_inactive: Vec<SavedConn>,
}

#[derive(Clone, Debug)]
pub enum NetworkMsg {
    Refresh(bool),
    SnapshotLoaded {
        gen: u64,
        snap: NetworkSnapshot,
    },
    Disconnect(String),
    ToggleWifiRadio,
    ScanWifi,
    ClickWifiNet {
        ssid: String,
        secured: bool,
        in_use: bool,
    },
    WifiPromptOrConnect {
        ssid: String,
        secured: bool,
        has_saved: bool,
    },
    WifiPwChanged(String),
    SubmitWifiPw,
    CancelWifiPw,
    ConnectSaved(String),
    ActionDone(String),
}

#[derive(Clone, Debug)]
pub struct NetworkState {
    pub snapshot: NetworkSnapshot,
    pub wifi_pw_target: Option<String>,
    pub wifi_pw_input: String,
    pub status_msg: Option<String>,
    in_flight: bool,
    gen: u64,
}

impl Default for NetworkState {
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkState {
    pub fn new() -> Self {
        Self {
            snapshot: NetworkSnapshot::default(),
            wifi_pw_target: None,
            wifi_pw_input: String::new(),
            status_msg: None,
            in_flight: false,
            gen: 1,
        }
    }

    pub fn invalidate(&mut self) {
        self.clear_password();
        self.in_flight = false;
        self.gen = self.gen.wrapping_add(1);
    }

    pub fn clear_password(&mut self) {
        zeroize_string(&mut self.wifi_pw_input);
        self.wifi_pw_target = None;
    }

    pub fn trigger_refresh(&mut self, rescan_wifi: bool) -> Task<NetworkMsg> {
        if self.in_flight && !rescan_wifi {
            return Task::none();
        }
        self.in_flight = true;
        let gen = self.gen;
        spawn_blocking_task(move || NetworkMsg::SnapshotLoaded {
            gen,
            snap: fetch_network_snapshot(rescan_wifi),
        })
    }

    pub fn quick_status_label(&self) -> String {
        if let Some(first) = self.snapshot.active.first() {
            let ip_part = if first.ip.is_empty() {
                String::new()
            } else {
                format!(" ({})", first.ip)
            };
            format!("Net: {}{}", first.name, ip_part)
        } else {
            "Net: Disconnected".to_string()
        }
    }

    pub fn update(&mut self, msg: NetworkMsg, ctx: &mut ModuleContext<'_>) -> Task<NetworkMsg> {
        match msg {
            NetworkMsg::Refresh(rescan) => self.trigger_refresh(rescan),
            NetworkMsg::SnapshotLoaded { gen, snap } => {
                if gen == self.gen {
                    self.in_flight = false;
                    self.snapshot = snap;
                    if self
                        .status_msg
                        .as_deref()
                        .is_some_and(|s| s == "Scanning Wi-Fi networks...")
                    {
                        self.status_msg = None;
                    }
                }
                Task::none()
            }
            NetworkMsg::Disconnect(cname) => {
                ctx.play_sound("button_click");
                self.status_msg = Some(format!("Disconnecting {}...", cname));
                spawn_blocking_task(move || {
                    let ok = Command::new("nmcli")
                        .args(["con", "down", &cname])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    let msg = if ok {
                        format!("Disconnected {}", cname)
                    } else {
                        format!("Failed to disconnect {}", cname)
                    };
                    NetworkMsg::ActionDone(msg)
                })
            }
            NetworkMsg::ToggleWifiRadio => {
                ctx.play_sound("button_click");
                let next = if self.snapshot.wifi_enabled {
                    "off"
                } else {
                    "on"
                };
                self.status_msg = Some(format!("Turning Wi-Fi {}...", next.to_uppercase()));
                spawn_blocking_task(move || {
                    let _ = Command::new("nmcli").args(["radio", "wifi", next]).status();
                    NetworkMsg::ActionDone(format!("Wi-Fi turned {}", next.to_uppercase()))
                })
            }
            NetworkMsg::ScanWifi => {
                ctx.play_sound("button_click");
                self.status_msg = Some("Scanning Wi-Fi networks...".to_string());
                self.trigger_refresh(true)
            }
            NetworkMsg::ClickWifiNet {
                ssid,
                secured,
                in_use,
            } => {
                if in_use {
                    return Task::none();
                }
                ctx.play_sound("button_click");
                spawn_blocking_task(move || {
                    let has_saved = Command::new("nmcli")
                        .args(["con", "show", &ssid])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    NetworkMsg::WifiPromptOrConnect {
                        ssid,
                        secured,
                        has_saved,
                    }
                })
            }
            NetworkMsg::WifiPromptOrConnect {
                ssid,
                secured,
                has_saved,
            } => {
                if has_saved || !secured {
                    self.status_msg = Some(format!("Connecting to {}...", ssid));
                    return spawn_blocking_task(move || {
                        let ok = if has_saved {
                            Command::new("nmcli")
                                .args(["con", "up", &ssid])
                                .status()
                                .map(|s| s.success())
                                .unwrap_or(false)
                        } else {
                            Command::new("nmcli")
                                .args(["dev", "wifi", "connect", &ssid])
                                .status()
                                .map(|s| s.success())
                                .unwrap_or(false)
                        };
                        let msg = if ok {
                            format!("Connected to {}", ssid)
                        } else {
                            format!("Failed to connect to {}", ssid)
                        };
                        NetworkMsg::ActionDone(msg)
                    });
                }
                self.clear_password();
                self.wifi_pw_target = Some(ssid);
                Task::none()
            }
            NetworkMsg::WifiPwChanged(val) => {
                self.wifi_pw_input = val;
                Task::none()
            }
            NetworkMsg::SubmitWifiPw => {
                let Some(ssid) = self.wifi_pw_target.take() else {
                    return Task::none();
                };
                ctx.play_sound("button_click");
                let mut pass = std::mem::take(&mut self.wifi_pw_input);
                self.status_msg = Some(format!("Connecting to {}...", ssid));
                spawn_blocking_task(move || {
                    let out = Command::new("nmcli")
                        .args(["dev", "wifi", "connect", &ssid, "password", &pass])
                        .output();
                    zeroize_string(&mut pass);
                    let msg = match out {
                        Ok(o) if o.status.success() => format!("Connected to {}", ssid),
                        Ok(o) => {
                            let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
                            format!("Failed: {}", err)
                        }
                        Err(e) => format!("Failed: {}", e),
                    };
                    NetworkMsg::ActionDone(msg)
                })
            }
            NetworkMsg::CancelWifiPw => {
                ctx.play_sound("button_click");
                self.clear_password();
                Task::none()
            }
            NetworkMsg::ConnectSaved(cname) => {
                ctx.play_sound("button_click");
                self.status_msg = Some(format!("Connecting {}...", cname));
                spawn_blocking_task(move || {
                    let ok = Command::new("nmcli")
                        .args(["con", "up", &cname])
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    let msg = if ok {
                        format!("Connected {}", cname)
                    } else {
                        format!("Failed to connect {}", cname)
                    };
                    NetworkMsg::ActionDone(msg)
                })
            }
            NetworkMsg::ActionDone(status) => {
                self.status_msg = Some(status);
                self.trigger_refresh(false)
            }
        }
    }

    pub fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, NetworkMsg> {
        let snap = &self.snapshot;
        let mut root = column![].spacing(10).width(Length::Fill);

        if let Some(ref msg) = self.status_msg {
            if !msg.is_empty() {
                root = root.push(subnote(tokens, msg.as_str()));
            }
        }

        // 1. ACTIVE CONNECTIONS
        root = root.push(section_header(tokens, "ACTIVE CONNECTIONS"));
        if snap.active.is_empty() {
            root = root.push(subnote(tokens, "No active network connections."));
        } else {
            for conn in &snap.active {
                let sub_text = if conn.ip.is_empty() {
                    format!("{} ({})", conn.kind, conn.device)
                } else {
                    format!("{}  •  {}", conn.device, conn.ip)
                };
                let info_col = column![
                    text(&conn.name)
                        .font(tokens.ui_font_bold())
                        .size(tokens.fs(15.0))
                        .color(tokens.accent2(1.0)),
                    subnote(tokens, sub_text),
                ]
                .spacing(2)
                .width(Length::Fill);

                let card_row = row![
                    info_col,
                    plan_close_btn(
                        tokens,
                        text("Disconnect").size(tokens.fs(11.0)),
                        NetworkMsg::Disconnect(conn.name.clone()),
                    ),
                ]
                .spacing(8)
                .align_y(Alignment::Center);

                root = root.push(sys_card(tokens, card_row));
            }
        }

        // 2. WI-FI SECTION
        if snap.has_wifi_device {
            let mut scan_btn = plan_close_btn(
                tokens,
                text("Scan").size(tokens.fs(11.0)),
                NetworkMsg::ScanWifi,
            );
            if !snap.wifi_enabled {
                scan_btn = scan_btn.disabled(true);
            }

            let wifi_hdr = row![
                section_header(tokens, "WI-FI"),
                Space::new().width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text(if snap.wifi_enabled {
                        "Wi-Fi: ON"
                    } else {
                        "Wi-Fi: OFF"
                    })
                    .size(tokens.fs(11.0)),
                    snap.wifi_enabled,
                    NetworkMsg::ToggleWifiRadio,
                ),
                scan_btn,
            ]
            .spacing(6)
            .align_y(Alignment::Center);
            root = root.push(wifi_hdr);

            if let Some(ref target_ssid) = self.wifi_pw_target {
                let pw_card = column![
                    text(format!("Password for {}:", target_ssid))
                        .font(tokens.ui_font_bold())
                        .size(tokens.fs(15.0))
                        .color(tokens.accent2(1.0)),
                    themed_input(
                        tokens,
                        "Enter Wi-Fi passphrase...",
                        &self.wifi_pw_input,
                        NetworkMsg::WifiPwChanged,
                    )
                    .secure(true)
                    .on_submit(NetworkMsg::SubmitWifiPw),
                    row![
                        plan_fmt_btn(
                            tokens,
                            text("Connect").size(tokens.fs(12.0)),
                            true,
                            NetworkMsg::SubmitWifiPw,
                        )
                        .width(Length::Fill),
                        plan_close_btn(
                            tokens,
                            text("Cancel").size(tokens.fs(12.0)),
                            NetworkMsg::CancelWifiPw,
                        ),
                    ]
                    .spacing(6),
                ]
                .spacing(6);
                root = root.push(sys_card(tokens, pw_card));
            }

            if snap.wifi_enabled {
                for net in snap.wifi_list.iter().take(12) {
                    let secured = !net.security.is_empty() && net.security != "--";
                    let sig_text = if net.in_use {
                        format!("{}% (ON)", net.signal)
                    } else {
                        format!("{}%", net.signal)
                    };
                    let mut inner = row![].spacing(6).align_y(Alignment::Center);
                    if secured {
                        inner = inner.push(icon_text(tokens, "", 12.0).color(tokens.fg_muted()));
                    }
                    inner = inner
                        .push(
                            text(&net.ssid)
                                .size(tokens.fs(13.0))
                                .color(tokens.fg_main())
                                .width(Length::Fill),
                        )
                        .push(score_badge(tokens, sig_text));

                    root = root.push(
                        fav_item_btn(
                            tokens,
                            inner,
                            net.in_use,
                            NetworkMsg::ClickWifiNet {
                                ssid: net.ssid.clone(),
                                secured,
                                in_use: net.in_use,
                            },
                        )
                        .width(Length::Fill),
                    );
                }
            }
        }

        // 3. SAVED PROFILES & VPNS
        if !snap.saved_inactive.is_empty() {
            root = root.push(section_header(tokens, "SAVED PROFILES & VPNS"));
            for conn in snap.saved_inactive.iter().take(10) {
                let inner = row![
                    text(&conn.name)
                        .size(tokens.fs(13.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                    score_badge(tokens, format!("{} ->", conn.kind)),
                ]
                .spacing(8)
                .align_y(Alignment::Center);

                root = root.push(
                    fav_item_btn(
                        tokens,
                        inner,
                        false,
                        NetworkMsg::ConnectSaved(conn.name.clone()),
                    )
                    .width(Length::Fill),
                );
            }
        }

        root.into()
    }
}

// =============================================================================
// NMCLI PARSERS & SNAPSHOT FETCHER
// =============================================================================

pub fn split_nmcli_terse(line: &str) -> Vec<String> {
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

pub fn parse_active_conns_raw(stdout: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let parts = split_nmcli_terse(line);
        if parts.len() >= 3 {
            let name = parts[0].clone();
            let kind = parts[1].clone();
            let device = parts[2].clone();
            if kind == "loopback" || name == "lo" {
                continue;
            }
            out.push((name, kind, device));
        }
    }
    out
}

pub fn parse_saved_conns(stdout: &str, active_names: &HashSet<String>) -> Vec<SavedConn> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let parts = split_nmcli_terse(line);
        if parts.len() >= 2 {
            let name = parts[0].clone();
            let kind = parts[1].clone();
            if kind == "loopback" || name == "lo" || active_names.contains(&name) {
                continue;
            }
            out.push(SavedConn { name, kind });
        }
    }
    out
}

pub fn parse_wifi_list(stdout: &str) -> Vec<WifiNet> {
    let mut seen = HashSet::new();
    let mut list = Vec::new();
    for line in stdout.lines() {
        let parts = split_nmcli_terse(line);
        if parts.len() >= 4 {
            let in_use = parts[0].trim() == "*";
            let ssid = parts[1].trim().to_string();
            if ssid.is_empty() || !seen.insert(ssid.clone()) {
                continue;
            }
            let signal = parts[2].trim().parse::<u8>().unwrap_or(0);
            let security = parts[3].trim().to_string();
            list.push(WifiNet {
                in_use,
                ssid,
                signal,
                security,
            });
        }
    }
    list.sort_by(|a, b| {
        b.in_use
            .cmp(&a.in_use)
            .then_with(|| b.signal.cmp(&a.signal))
    });
    list
}

pub fn fetch_device_ip(dev: &str) -> String {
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

pub fn fetch_network_snapshot(rescan_wifi: bool) -> NetworkSnapshot {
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

    let mut active_names = HashSet::new();
    if let Ok(out) = Command::new("nmcli")
        .args(["-t", "-f", "NAME,TYPE,DEVICE", "con", "show", "--active"])
        .output()
    {
        for (name, kind, device) in parse_active_conns_raw(&String::from_utf8_lossy(&out.stdout)) {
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

    if let Ok(out) = Command::new("nmcli")
        .args(["-t", "-f", "NAME,TYPE", "con", "show"])
        .output()
    {
        snap.saved_inactive =
            parse_saved_conns(&String::from_utf8_lossy(&out.stdout), &active_names);
    }

    if snap.has_wifi_device && snap.wifi_enabled {
        let rescan_val = if rescan_wifi { "yes" } else { "no" };
        if let Ok(out) = Command::new("nmcli")
            .args([
                "-t",
                "-f",
                "IN-USE,SSID,SIGNAL,SECURITY",
                "dev",
                "wifi",
                "list",
                "--rescan",
                rescan_val,
            ])
            .output()
        {
            snap.wifi_list = parse_wifi_list(&String::from_utf8_lossy(&out.stdout));
        }
    }

    snap
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nmcli_terse_with_escapes() {
        let fields = split_nmcli_terse(r"Home\:WiFi:802-11-wireless:wlan0");
        assert_eq!(fields, vec!["Home:WiFi", "802-11-wireless", "wlan0"]);
    }

    #[test]
    fn parses_active_saved_and_wifi_lists() {
        let active_raw = "lo:loopback:lo\nHomeNet:802-11-wireless:wlan0\nWorkVPN:wireguard:wg0\n";
        let active = parse_active_conns_raw(active_raw);
        assert_eq!(active.len(), 2);
        assert_eq!(active[0].0, "HomeNet");

        let mut active_set = HashSet::new();
        active_set.insert("HomeNet".to_string());
        let saved_raw = "HomeNet:802-11-wireless\nMullvad:wireguard\nlo:loopback\n";
        let saved = parse_saved_conns(saved_raw, &active_set);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].name, "Mullvad");

        let wifi_raw = "\
 :CafeWiFi:45:WPA2
*:HomeNet:82:WPA2
 :CafeWiFi:30:WPA2
 :OpenNet:70:--
";
        let nets = parse_wifi_list(wifi_raw);
        assert_eq!(nets.len(), 3);
        assert_eq!(nets[0].ssid, "HomeNet");
        assert!(nets[0].in_use);
        assert_eq!(nets[1].ssid, "OpenNet");
        assert_eq!(nets[2].ssid, "CafeWiFi");
    }
}
