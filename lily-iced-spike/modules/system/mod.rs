// @dash-id: system
// @dash-title: System
// @dash-icon: 󰒓
// @dash-lifecycle: stateful

//! System tab and 400px slide-out detail pane.
//!
//! Batch 7 hosts Hardware & Connectivity (`Sound`, `Network`, `Bluetooth`, `Overview`)
//! and Batch 8 hosts Appearance, Display & Config (`Themes`, `Styling`, `Wallpapers`,
//! `Displays`, `Keybinds`, `Settings`) plus dynamic `@dash-system-tab` module settings.

use iced::widget::{column, container, row, stack, text, Space};
use iced::{Alignment, Color, Element, Length, Subscription, Task};
use std::collections::HashMap;
use std::process::Command;
use std::time::Duration;

use crate::core::audio_ctl;
use crate::core::config::{self, ToolsConfig};
use crate::core::events::{BusEvent, CoreEvent};
use crate::core::module::{
    DynTabModule, ErasedMsg, ModuleContext, ModuleKind, ModuleLifecycle, TabMeta, TabModule,
};
use crate::style::motion::scale_color_alpha;
use crate::style::widgets::{
    fav_item_btn, heading, icon_text, line_del_btn, plan_close_btn, recessed_card, score_badge,
    section_header, subnote, themed_scrollable,
};
use crate::style::{ActiveIndicator, StyleTokens};

pub mod audio;
pub mod bluetooth;
pub mod displays;
pub mod keybinds;
pub mod network;
pub mod overview;
pub mod settings;
pub mod styling;
pub mod themes;
pub mod wallpapers;

use audio::{AudioMsg, AudioState, AudioSubKey};
use bluetooth::{BluetoothMsg, BluetoothState};
use displays::{DisplaysMsg, DisplaysState};
use keybinds::{KeybindsMsg, KeybindsState};
use network::{NetworkMsg, NetworkState};
use overview::{OverviewMsg, OverviewState};
use settings::{SettingsMsg, SettingsState};
use styling::{StylingMsg, StylingState};
use themes::{ThemesMsg, ThemesState};
use wallpapers::{WallpapersMsg, WallpapersState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    RegionEditor,
    Monitor,
    Full,
    RegionOcr,
}

pub fn build_capture_command(mode: CaptureMode, tools: &ToolsConfig) -> String {
    match tools.screenshot_tool.as_str() {
        "lumine-capture" => match mode {
            CaptureMode::RegionEditor => "lumine-capture".to_string(),
            CaptureMode::Monitor => "lumine-capture -m".to_string(),
            CaptureMode::Full => "lumine-capture -f".to_string(),
            CaptureMode::RegionOcr => "lumine-capture -r ocr -t c".to_string(),
        },
        "hyprshot" => match mode {
            CaptureMode::RegionEditor | CaptureMode::RegionOcr => {
                "hyprshot -m region --clipboard-only".to_string()
            }
            CaptureMode::Monitor => "hyprshot -m output --clipboard-only".to_string(),
            CaptureMode::Full => "hyprshot -m output -m active --clipboard-only".to_string(),
        },
        "grimblast" => match mode {
            CaptureMode::RegionEditor | CaptureMode::RegionOcr => {
                "grimblast copy area".to_string()
            }
            CaptureMode::Monitor => "grimblast copy output".to_string(),
            CaptureMode::Full => "grimblast copy screen".to_string(),
        },
        "grim-slurp" => match mode {
            CaptureMode::RegionEditor | CaptureMode::RegionOcr => {
                "grim -g \"$(slurp)\" - | wl-copy".to_string()
            }
            CaptureMode::Monitor | CaptureMode::Full => "grim - | wl-copy".to_string(),
        },
        _ => match mode {
            CaptureMode::RegionEditor => tools.screenshot_region_cmd.clone(),
            CaptureMode::Monitor => tools.screenshot_monitor_cmd.clone(),
            CaptureMode::Full => tools.screenshot_full_cmd.clone(),
            CaptureMode::RegionOcr => tools.screenshot_ocr_cmd.clone(),
        },
    }
}

pub fn parse_hex_u8(raw: &str) -> Option<(u8, u8, u8)> {
    let clean = raw.trim().trim_start_matches('#');
    if clean.len() >= 6 {
        let r = u8::from_str_radix(&clean[0..2], 16).ok()?;
        let g = u8::from_str_radix(&clean[2..4], 16).ok()?;
        let b = u8::from_str_radix(&clean[4..6], 16).ok()?;
        return Some((r, g, b));
    }
    None
}

pub fn run_color_picker(tools: &ToolsConfig) -> Option<(u8, u8, u8)> {
    let picked_rgb: Option<(u8, u8, u8)> = match tools.color_picker_tool.as_str() {
        "hyprpicker" => Command::new("hyprpicker")
            .args(["-a", "-f", "hex"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| parse_hex_u8(&String::from_utf8_lossy(&o.stdout))),
        "custom" => {
            if tools.color_picker_cmd.trim().is_empty() {
                None
            } else {
                Command::new("sh")
                    .args(["-c", &tools.color_picker_cmd])
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .and_then(|o| parse_hex_u8(&String::from_utf8_lossy(&o.stdout)))
            }
        }
        _ => (|| {
            let slurp_out = Command::new("slurp").arg("-p").output().ok()?;
            if !slurp_out.status.success() {
                return None;
            }
            let geom = String::from_utf8_lossy(&slurp_out.stdout)
                .trim()
                .to_string();
            if geom.is_empty() {
                return None;
            }
            let grim_out = Command::new("grim")
                .args(["-g", &geom, "-t", "ppm", "-"])
                .output()
                .ok()?;
            if !grim_out.status.success()
                || !grim_out.stdout.starts_with(b"P6")
                || grim_out.stdout.len() < 3
            {
                return None;
            }
            let len = grim_out.stdout.len();
            Some((
                grim_out.stdout[len - 3],
                grim_out.stdout[len - 2],
                grim_out.stdout[len - 1],
            ))
        })(),
    };

    if let Some((r, g, b)) = picked_rgb {
        if tools.color_picker_tool == "builtin" {
            let hex = format!("#{:02x}{:02x}{:02x}", r, g, b);
            let rgb = format!("rgb({}, {}, {})", r, g, b);
            let _ = Command::new("wl-copy").args(["--", &hex]).status();
            let _ = Command::new("notify-send")
                .args([
                    "-a",
                    "Lily Dashboard",
                    "Color Picked (Copied)",
                    &format!("{}  •  {}", hex, rgb),
                ])
                .spawn();
        }
    }
    picked_rgb
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemSection {
    Sound,
    Network,
    Bluetooth,
    Themes,
    Styling,
    Wallpapers,
    Displays,
    Keybinds,
    Overview,
    Settings,
    ModuleTab(&'static str),
}

impl SystemSection {
    fn title(&self, module_tabs: &[RegisteredSystemTab]) -> String {
        match self {
            Self::Sound => "SOUND".to_string(),
            Self::Network => "NETWORK".to_string(),
            Self::Bluetooth => "BLUETOOTH".to_string(),
            Self::Themes => "THEME SWITCH".to_string(),
            Self::Styling => "STYLING".to_string(),
            Self::Wallpapers => "WALLPAPERS".to_string(),
            Self::Displays => "DISPLAYS".to_string(),
            Self::Keybinds => "KEYBINDS".to_string(),
            Self::Overview => "OVERVIEW & TOOLS".to_string(),
            Self::Settings => "SETTINGS".to_string(),
            Self::ModuleTab(id) => module_tabs
                .iter()
                .find(|t| t.module_id == *id)
                .map(|t| t.title.to_uppercase())
                .unwrap_or_else(|| id.to_uppercase()),
        }
    }
}

struct RegisteredSystemTab {
    module_id: &'static str,
    title: &'static str,
    icon: &'static str,
    builder: fn() -> Box<dyn DynTabModule>,
}

#[derive(Clone, Debug)]
pub enum SystemMsg {
    OpenSection(SystemSection),
    CloseDetail,
    RefreshActive,
    Audio(AudioMsg),
    Network(NetworkMsg),
    Bluetooth(BluetoothMsg),
    Themes(ThemesMsg),
    Styling(StylingMsg),
    Wallpapers(WallpapersMsg),
    Displays(DisplaysMsg),
    Keybinds(KeybindsMsg),
    Overview(OverviewMsg),
    Settings(SettingsMsg),
    ModuleTab(&'static str, ErasedMsg),
}

fn map_mod_tab_sub((id, msg): (&'static str, ErasedMsg)) -> SystemMsg {
    SystemMsg::ModuleTab(id, msg)
}

pub struct SystemTab {
    active_section: Option<SystemSection>,
    is_visible: bool,
    drawer_open: bool,
    initial_quick_fetched: bool,
    audio: AudioState,
    network: NetworkState,
    bluetooth: BluetoothState,
    themes: ThemesState,
    styling: StylingState,
    wallpapers: WallpapersState,
    displays: DisplaysState,
    keybinds: KeybindsState,
    overview: OverviewState,
    settings: SettingsState,
    registered_tabs: Vec<RegisteredSystemTab>,
    module_tabs: HashMap<&'static str, Box<dyn DynTabModule>>,
}

impl Default for SystemTab {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemTab {
    pub fn new() -> Self {
        let mut registered_tabs = Vec::new();
        for desc in crate::modules_gen::all_modules() {
            if desc.id == "system" {
                continue;
            }
            if desc.system_tab_title.is_some() || desc.build_system_tab.is_some() {
                if let Some(builder) = desc.build_system_tab.or(desc.build_tab) {
                    registered_tabs.push(RegisteredSystemTab {
                        module_id: desc.id,
                        title: desc.system_tab_title.unwrap_or(desc.title),
                        icon: desc.icon,
                        builder,
                    });
                }
            }
        }

        Self {
            active_section: None,
            is_visible: false,
            drawer_open: true,
            initial_quick_fetched: false,
            audio: AudioState::new(),
            network: NetworkState::new(),
            bluetooth: BluetoothState::new(),
            themes: ThemesState::new(),
            styling: StylingState::new(),
            wallpapers: WallpapersState::new(),
            displays: DisplaysState::new(),
            keybinds: KeybindsState::new(),
            overview: OverviewState::new(),
            settings: SettingsState::new(),
            registered_tabs,
            module_tabs: HashMap::new(),
        }
    }

    fn stop_active_streams(&mut self, ctx: &mut ModuleContext<'_>) -> Task<SystemMsg> {
        self.audio.invalidate();
        self.network.invalidate();
        self.bluetooth.invalidate();
        self.themes.invalidate();
        self.themes.revert_preview_if_active(ctx);
        self.styling.invalidate();
        self.wallpapers.invalidate();
        self.displays.invalidate();
        self.keybinds.invalidate();
        self.overview.invalidate();
        self.settings.invalidate();
        if let Some(SystemSection::ModuleTab(prev_id)) = self.active_section {
            if let Some(inst) = self.module_tabs.get_mut(prev_id) {
                return inst
                    .on_hide(ctx)
                    .map(move |m| SystemMsg::ModuleTab(prev_id, m));
            }
        }
        Task::none()
    }

    fn refresh_section(
        &mut self,
        sec: SystemSection,
        rescan_wifi: bool,
        ctx: &mut ModuleContext<'_>,
    ) -> Task<SystemMsg> {
        match sec {
            SystemSection::Sound => self.audio.trigger_refresh().map(SystemMsg::Audio),
            SystemSection::Network => self
                .network
                .trigger_refresh(rescan_wifi)
                .map(SystemMsg::Network),
            SystemSection::Bluetooth => self.bluetooth.trigger_refresh().map(SystemMsg::Bluetooth),
            SystemSection::Themes => self.themes.trigger_refresh().map(SystemMsg::Themes),
            SystemSection::Styling => {
                self.styling.sync_from_config();
                Task::none()
            }
            SystemSection::Wallpapers => self.wallpapers.trigger_refresh().map(SystemMsg::Wallpapers),
            SystemSection::Displays => self.displays.trigger_refresh().map(SystemMsg::Displays),
            SystemSection::Keybinds => self.keybinds.trigger_refresh().map(SystemMsg::Keybinds),
            SystemSection::Overview => self.overview.trigger_refresh().map(SystemMsg::Overview),
            SystemSection::Settings => self.settings.trigger_refresh().map(SystemMsg::Settings),
            SystemSection::ModuleTab(id) => {
                if !self.module_tabs.contains_key(id) {
                    if let Some(entry) = self.registered_tabs.iter().find(|e| e.module_id == id) {
                        let inst = (entry.builder)();
                        inst.register_search(ctx.search);
                        self.module_tabs.insert(id, inst);
                    }
                }
                if let Some(inst) = self.module_tabs.get_mut(id) {
                    inst.on_show(ctx)
                        .map(move |m| SystemMsg::ModuleTab(id, m))
                } else {
                    Task::none()
                }
            }
        }
    }

    fn view_category_btn<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        icon: &'a str,
        title: &'a str,
        desc: &'a str,
        section: SystemSection,
    ) -> Element<'a, SystemMsg> {
        let selected = self.active_section == Some(section);
        let sel_fg = tokens.on_selection_fg();
        let sel_sub = Color { a: 0.90, ..sel_fg };
        let row_content = row![
            icon_text(tokens, icon, 16.0)
                .color(if selected {
                    sel_fg
                } else {
                    tokens.contrast_accent2()
                })
                .width(Length::Fixed(24.0)),
            column![
                text(title)
                    .font(tokens.ui_font_bold())
                    .size(tokens.fs(15.0))
                    .color(if selected {
                        sel_fg
                    } else {
                        tokens.contrast_accent2()
                    }),
                text(desc)
                    .font(tokens.mono_font_face())
                    .size(tokens.fs(12.0))
                    .color(if selected {
                        sel_sub
                    } else {
                        tokens.subnote_color()
                    }),
            ]
            .spacing(1)
            .width(Length::Fill),
            if selected {
                text(">")
                    .font(tokens.mono_font_bold())
                    .size(tokens.fs(12.0))
                    .color(sel_fg)
                    .into()
            } else {
                score_badge(tokens, ">")
            },
        ]
        .spacing(10)
        .align_y(Alignment::Center);

        let ind_col = scale_color_alpha(sel_fg, 0.92);
        fav_item_btn(tokens, row_content, selected, SystemMsg::OpenSection(section))
            .active_indicator(ActiveIndicator::left_pill(ind_col, selected))
            .width(Length::Fill)
            .into()
    }

    fn view_detail_body<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, SystemMsg> {
        let Some(sec) = self.active_section else {
            return Space::new().width(0).height(0).into();
        };

        let body: Element<'a, SystemMsg> = match sec {
            SystemSection::Sound => self.audio.view(tokens).map(SystemMsg::Audio),
            SystemSection::Network => self.network.view(tokens).map(SystemMsg::Network),
            SystemSection::Bluetooth => self.bluetooth.view(tokens).map(SystemMsg::Bluetooth),
            SystemSection::Themes => self.themes.view(tokens).map(SystemMsg::Themes),
            SystemSection::Styling => self.styling.view(tokens).map(SystemMsg::Styling),
            SystemSection::Wallpapers => self.wallpapers.view(tokens).map(SystemMsg::Wallpapers),
            SystemSection::Displays => self.displays.view(tokens).map(SystemMsg::Displays),
            SystemSection::Keybinds => self.keybinds.view(tokens).map(SystemMsg::Keybinds),
            SystemSection::Overview => self.overview.view(tokens).map(SystemMsg::Overview),
            SystemSection::Settings => self.settings.view(tokens).map(SystemMsg::Settings),
            SystemSection::ModuleTab(id) => {
                if let Some(inst) = self.module_tabs.get(id) {
                    inst.view_system_tab(tokens)
                        .unwrap_or_else(|| inst.view(tokens))
                        .map(move |m| SystemMsg::ModuleTab(id, m))
                } else {
                    subnote(tokens, "Loading module settings...").into()
                }
            }
        };

        let scrolled = themed_scrollable(tokens, container(body).padding([2, 4]).width(Length::Fill))
            .height(Length::Fill)
            .width(Length::Fill);

        match sec {
            SystemSection::Sound => {
                if let Some(overlay) = self.audio.view_picker_overlay(tokens) {
                    return stack![scrolled, overlay.map(SystemMsg::Audio)].into();
                }
            }
            SystemSection::Wallpapers => {
                if let Some(overlay) = self.wallpapers.view_overlay(tokens) {
                    return stack![scrolled, overlay.map(SystemMsg::Wallpapers)].into();
                }
            }
            SystemSection::Styling => {
                if let Some(overlay) = self.styling.view_overlay(tokens) {
                    return stack![scrolled, overlay.map(SystemMsg::Styling)].into();
                }
            }
            _ => {}
        }

        scrolled.into()
    }
}

impl TabModule for SystemTab {
    type Message = SystemMsg;

    fn meta(&self) -> TabMeta {
        TabMeta {
            id: "system",
            title: "System",
            icon: "󰒓",
            lifecycle: ModuleLifecycle::Stateful,
            kind: ModuleKind::Tab,
            system_tab_title: None,
            has_detail_pane: self.active_section.is_some(),
        }
    }

    fn has_detail_pane(&self) -> bool {
        self.active_section.is_some()
    }

    fn on_show(&mut self, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.is_visible = true;
        self.drawer_open = ctx.drawer_open;
        let mut tasks = Vec::new();
        if !self.initial_quick_fetched {
            self.initial_quick_fetched = true;
            tasks.push(self.audio.trigger_refresh().map(SystemMsg::Audio));
            tasks.push(self.network.trigger_refresh(false).map(SystemMsg::Network));
        }
        if let Some(sec) = self.active_section {
            tasks.push(self.refresh_section(sec, false, ctx));
        }
        Task::batch(tasks)
    }

    fn on_hide(&mut self, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.is_visible = false;
        self.stop_active_streams(ctx)
    }

    fn shutdown(&mut self) {
        self.is_visible = false;
        self.audio.invalidate();
        self.network.invalidate();
        self.bluetooth.invalidate();
        self.themes.invalidate();
        self.styling.invalidate();
        self.wallpapers.shutdown();
        self.displays.invalidate();
        self.keybinds.invalidate();
        self.overview.invalidate();
        self.settings.invalidate();
        for inst in self.module_tabs.values_mut() {
            inst.shutdown();
        }
        audio_ctl::shutdown();
    }

    fn on_event(
        &mut self,
        event: &BusEvent,
        ctx: &mut ModuleContext<'_>,
    ) -> Task<Self::Message> {
        let mut tasks = Vec::new();
        self.styling.on_bus_event(event);
        if let BusEvent::Core(CoreEvent::DrawerToggled(open)) = event {
            self.drawer_open = *open;
            if !*open {
                tasks.push(self.stop_active_streams(ctx));
            } else if self.is_visible {
                if let Some(sec) = self.active_section {
                    tasks.push(self.refresh_section(sec, false, ctx));
                }
            }
        }
        for (&id, inst) in &mut self.module_tabs {
            tasks.push(
                inst.on_event(event, ctx)
                    .map(move |m| SystemMsg::ModuleTab(id, m)),
            );
        }
        Task::batch(tasks)
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.drawer_open = ctx.drawer_open;
        match msg {
            SystemMsg::OpenSection(sec) => {
                ctx.play_sound("button_click");
                let changed = self.active_section != Some(sec);
                let stop_task = self.stop_active_streams(ctx);
                self.active_section = Some(sec);
                if changed {
                    ctx.events.publish_custom("system.section_changed", "");
                }
                let ref_task = self.refresh_section(sec, false, ctx);
                Task::batch([stop_task, ref_task])
            }
            SystemMsg::CloseDetail => {
                ctx.play_sound("button_click");
                let stop_task = self.stop_active_streams(ctx);
                self.active_section = None;
                stop_task
            }
            SystemMsg::RefreshActive => {
                ctx.play_sound("button_click");
                if let Some(sec) = self.active_section {
                    self.refresh_section(sec, sec == SystemSection::Network, ctx)
                } else {
                    Task::none()
                }
            }
            SystemMsg::Audio(m) => self.audio.update(m, ctx).map(SystemMsg::Audio),
            SystemMsg::Network(m) => self.network.update(m, ctx).map(SystemMsg::Network),
            SystemMsg::Bluetooth(m) => self.bluetooth.update(m, ctx).map(SystemMsg::Bluetooth),
            SystemMsg::Themes(m) => self.themes.update(m, ctx).map(SystemMsg::Themes),
            SystemMsg::Styling(m) => self.styling.update(m, ctx).map(SystemMsg::Styling),
            SystemMsg::Wallpapers(m) => self.wallpapers.update(m, ctx).map(SystemMsg::Wallpapers),
            SystemMsg::Displays(m) => self.displays.update(m, ctx).map(SystemMsg::Displays),
            SystemMsg::Keybinds(m) => self.keybinds.update(m, ctx).map(SystemMsg::Keybinds),
            SystemMsg::Overview(m) => self.overview.update(m, ctx).map(SystemMsg::Overview),
            SystemMsg::Settings(SettingsMsg::OpenSystemSection(sec)) => {
                TabModule::update(self, SystemMsg::OpenSection(sec), ctx)
            }
            SystemMsg::Settings(m) => self.settings.update(m, ctx).map(SystemMsg::Settings),
            SystemMsg::ModuleTab(id, m) => {
                if let Some(inst) = self.module_tabs.get_mut(id) {
                    inst.update(m, ctx)
                        .map(move |next| SystemMsg::ModuleTab(id, next))
                } else {
                    Task::none()
                }
            }
        }
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        let mut cat_col = column![
            self.view_category_btn(
                tokens,
                "",
                "Sound",
                "Outputs, mics & app volumes",
                SystemSection::Sound,
            ),
            self.view_category_btn(
                tokens,
                "󰤨",
                "Network",
                "Connections, Wi-Fi & VPNs",
                SystemSection::Network,
            ),
            self.view_category_btn(
                tokens,
                "󰂯",
                "Bluetooth",
                "Devices, pairing & battery",
                SystemSection::Bluetooth,
            ),
            self.view_category_btn(
                tokens,
                "󰏘",
                "Themes",
                "Live desktop color palettes",
                SystemSection::Themes,
            ),
            self.view_category_btn(
                tokens,
                "󰉼",
                "Styling",
                "CSS styles, assets & UI sounds",
                SystemSection::Styling,
            ),
            self.view_category_btn(
                tokens,
                "󰸉",
                "Wallpapers",
                "Multi-monitor wallpaper picker",
                SystemSection::Wallpapers,
            ),
            self.view_category_btn(
                tokens,
                "󰍹",
                "Displays",
                "Monitors, refresh & focus",
                SystemSection::Displays,
            ),
            self.view_category_btn(
                tokens,
                "󰌌",
                "Keybinds",
                "Live Hyprland cheat sheet",
                SystemSection::Keybinds,
            ),
            self.view_category_btn(
                tokens,
                "󰍛",
                "Overview",
                "Stats, capture & quick tools",
                SystemSection::Overview,
            ),
            self.view_category_btn(
                tokens,
                "󰒓",
                "Settings",
                "Hyprland, apps, paths & tabs",
                SystemSection::Settings,
            ),
        ]
        .spacing(8)
        .width(Length::Fill);

        if !self.registered_tabs.is_empty() {
            cat_col = cat_col.push(Space::new().height(10));
            cat_col = cat_col.push(section_header(tokens, "MODULE SETTINGS"));
            for entry in &self.registered_tabs {
                cat_col = cat_col.push(self.view_category_btn(
                    tokens,
                    entry.icon,
                    entry.title,
                    "Module preferences",
                    SystemSection::ModuleTab(entry.module_id),
                ));
            }
        }

        let quick_card = recessed_card(
            tokens,
            column![
                section_header(tokens, "QUICK STATUS"),
                subnote(tokens, self.audio.quick_status_label()),
                subnote(tokens, self.network.quick_status_label()),
            ]
            .spacing(4),
        );

        column![
            section_header(tokens, "SYSTEM"),
            subnote(tokens, "Select a section to configure"),
            themed_scrollable(tokens, cat_col)
                .height(Length::Fill)
                .width(Length::Fill),
            quick_card,
        ]
        .spacing(8)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    fn view_detail<'a>(&'a self, tokens: &'a StyleTokens) -> Option<Element<'a, Self::Message>> {
        let sec = self.active_section?;
        let title_str = sec.title(&self.registered_tabs);

        let header = row![
            heading(tokens, title_str),
            Space::new().width(Length::Fill),
            plan_close_btn(
                tokens,
                text("Refresh")
                    .font(tokens.ui_font_bold())
                    .size(tokens.fs(12.0)),
                SystemMsg::RefreshActive,
            ),
            line_del_btn(tokens, "×", SystemMsg::CloseDetail),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let body = self.view_detail_body(tokens);

        Some(
            column![header, body]
                .spacing(10)
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
        )
    }

    fn view_standalone<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        let left = container(TabModule::view(self, tokens))
            .width(Length::Fixed(300.0))
            .height(Length::Fill);
        if let Some(detail) = TabModule::view_detail(self, tokens) {
            row![left, container(detail).width(Length::Fill).height(Length::Fill)]
                .spacing(12)
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else {
            TabModule::view(self, tokens)
        }
    }

    fn subscription(&self, drawer_open: bool) -> Subscription<Self::Message> {
        // ZERO-IDLE RULE: pause Overview stat polling and cancel Sound `pactl subscribe`
        // whenever the System tab is hidden or the drawer is closed.
        if !drawer_open || !self.is_visible {
            return Subscription::none();
        }
        match self.active_section {
            Some(SystemSection::Overview) => {
                iced::time::every(Duration::from_secs(2))
                    .map(|_| SystemMsg::Overview(OverviewMsg::Refresh))
            }
            Some(SystemSection::Sound) if config::bin_exists("pactl") => {
                Subscription::run_with(
                    AudioSubKey {
                        gen: self.audio.sub_gen,
                    },
                    audio::audio_subscribe_stream,
                )
                .map(SystemMsg::Audio)
            }
            Some(SystemSection::Keybinds) => {
                self.keybinds.subscription().map(SystemMsg::Keybinds)
            }
            Some(SystemSection::ModuleTab(id)) => {
                if let Some(inst) = self.module_tabs.get(id) {
                    inst.subscription(drawer_open)
                        .with(id)
                        .map(map_mod_tab_sub)
                } else {
                    Subscription::none()
                }
            }
            _ => Subscription::none(),
        }
    }
}

pub fn init() {
    audio_ctl::init();
}

pub fn build() -> Box<dyn DynTabModule> {
    Box::new(SystemTab::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_capture_commands_and_parses_hex_colors() {
        let mut tools = ToolsConfig::default();
        tools.screenshot_tool = "lumine-capture".to_string();
        assert_eq!(
            build_capture_command(CaptureMode::RegionEditor, &tools),
            "lumine-capture"
        );
        assert_eq!(
            build_capture_command(CaptureMode::Monitor, &tools),
            "lumine-capture -m"
        );
        assert_eq!(
            build_capture_command(CaptureMode::Full, &tools),
            "lumine-capture -f"
        );
        assert_eq!(
            build_capture_command(CaptureMode::RegionOcr, &tools),
            "lumine-capture -r ocr -t c"
        );

        tools.screenshot_tool = "grim-slurp".to_string();
        assert_eq!(
            build_capture_command(CaptureMode::RegionEditor, &tools),
            "grim -g \"$(slurp)\" - | wl-copy"
        );

        assert_eq!(parse_hex_u8("#ff8800\n"), Some((255, 136, 0)));
        assert_eq!(parse_hex_u8("1a2b3c"), Some((0x1a, 0x2b, 0x3c)));
        assert_eq!(parse_hex_u8("xyz"), None);
    }
}
