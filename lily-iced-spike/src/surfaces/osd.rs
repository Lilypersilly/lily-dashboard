#![allow(dead_code)]

//! Click-through On-Screen Display (`lily-iced-osd`).
//!
//! Renders a bottom-anchored `Layer::Overlay` pill with `KeyboardInteractivity::None`
//! and `events_transparent = true` (empty `WlRegion`), displaying volume (`pactl`),
//! brightness (`brightnessctl`), microphone mute, or Caps Lock (`hyprctl devices -j`)
//! with a 1400 ms auto-dismiss timer and strictly `0 Hz` idle usage when hidden.

use std::process::Command;
use std::time::Duration;

use iced::widget::{column, progress_bar, row, text, Space};
use iced::window::Id;
use iced::{border, Alignment, Background, Border, Element, Length, Task, Theme};
use iced_exwlshell::reexport::{
    Anchor, KeyboardInteractivity, Layer, LayerSize, Margin, NewLayerShellSettings, OutputOption,
};

use crate::chrome::spawn_blocking_task;
use crate::core::blur;
use crate::core::layout::ResolvedRect;
use crate::style::StyleTokens;
use crate::surfaces::async_sleep;
use crate::widgets::smooth_bar;

pub const OSD_NAMESPACE: &str = "lily-iced-osd";
pub const OSD_WIDTH: u32 = 300;
pub const OSD_HEIGHT_BAR: u32 = 76;
pub const OSD_HEIGHT_TOGGLE: u32 = 54;
const AUTO_DISMISS_MS: u64 = 1400;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OsdKind {
    Volume,
    Brightness,
    Microphone,
    CapsLock,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OsdRequest {
    pub kind: OsdKind,
    pub level: u8,
    pub active: bool,
}

impl OsdRequest {
    pub fn resolve(kind_str: &str, value: Option<&str>) -> Result<Self, String> {
        let kind = match kind_str.trim().to_ascii_lowercase().as_str() {
            "volume" => OsdKind::Volume,
            "brightness" => OsdKind::Brightness,
            "mic" | "microphone" => OsdKind::Microphone,
            "capslock" => OsdKind::CapsLock,
            other => {
                return Err(format!(
                    "unknown OSD kind '{}'; use volume, brightness, mic, or capslock",
                    other
                ))
            }
        };
        let value = value.filter(|v| !v.starts_with("--"));
        let request = match kind {
            OsdKind::Volume => {
                let level = match value {
                    Some(v) => parse_percentage(v)?,
                    None => read_pactl_percentage("get-sink-volume", "@DEFAULT_SINK@")?,
                };
                let muted = if value.is_some() {
                    false
                } else {
                    read_pactl_mute("get-sink-mute", "@DEFAULT_SINK@")?
                };
                Self {
                    kind,
                    level: if muted { 0 } else { level },
                    active: !muted,
                }
            }
            OsdKind::Brightness => Self {
                kind,
                level: match value {
                    Some(v) => parse_percentage(v)?,
                    None => read_brightness_percentage()?,
                },
                active: true,
            },
            OsdKind::Microphone => {
                let active = match value {
                    Some(v) => parse_microphone_active(v)?,
                    None => !read_pactl_mute("get-source-mute", "@DEFAULT_SOURCE@")?,
                };
                Self {
                    kind,
                    level: if active { 100 } else { 0 },
                    active,
                }
            }
            OsdKind::CapsLock => {
                let enabled = match value {
                    Some(v) => parse_toggle(v, "capslock")?,
                    None => read_caps_lock()?,
                };
                Self {
                    kind,
                    level: if enabled { 100 } else { 0 },
                    active: enabled,
                }
            }
        };
        Ok(request)
    }

    pub fn from_args(args: &[String]) -> Result<Option<Self>, String> {
        let Some(index) = args.iter().position(|arg| arg == "--osd") else {
            return Ok(None);
        };
        let name = args
            .get(index + 1)
            .ok_or_else(|| "--osd requires volume, brightness, mic, or capslock".to_string())?;
        let value = args
            .get(index + 2)
            .filter(|value| !value.starts_with("--"))
            .map(String::as_str);
        Self::resolve(name, value).map(Some)
    }

    pub fn title(self) -> &'static str {
        match self.kind {
            OsdKind::Volume => "Volume",
            OsdKind::Brightness => "Brightness",
            OsdKind::Microphone => "Microphone",
            OsdKind::CapsLock => "Caps Lock",
        }
    }

    pub fn value_label(self) -> String {
        match self.kind {
            OsdKind::Volume if !self.active => "MUTED".to_string(),
            OsdKind::Volume | OsdKind::Brightness => format!("{}%", self.level),
            OsdKind::Microphone if self.active => "ON".to_string(),
            OsdKind::Microphone => "MUTED".to_string(),
            OsdKind::CapsLock if self.active => "ON".to_string(),
            OsdKind::CapsLock => "OFF".to_string(),
        }
    }

    pub fn shows_bar(self) -> bool {
        matches!(self.kind, OsdKind::Volume | OsdKind::Brightness)
    }

    pub fn preferred_height(self) -> u32 {
        if self.shows_bar() {
            OSD_HEIGHT_BAR
        } else {
            OSD_HEIGHT_TOGGLE
        }
    }
}

pub fn layer_settings(height: u32, blur_radius: f32) -> NewLayerShellSettings {
    NewLayerShellSettings {
        size: LayerSize::px(OSD_WIDTH, height),
        layer: Layer::Overlay,
        anchor: Anchor::Bottom,
        exclusive_zone: Some(0),
        margin: Some(Margin {
            top: 0,
            right: 0,
            bottom: 72,
            left: 0,
        }),
        keyboard_interactivity: KeyboardInteractivity::None,
        output_option: OutputOption::Active,
        events_transparent: true,
        namespace: Some(OSD_NAMESPACE.to_string()),
        blur_option: blur::blur_option_for_rects_with_radius(
            &[ResolvedRect {
                x: 0,
                y: 0,
                w: OSD_WIDTH as i32,
                h: height as i32,
            }],
            blur_radius,
        ),
    }
}

#[derive(Clone, Debug)]
pub enum OsdMsg {
    ResolveCli { kind: String, value: Option<String> },
    Resolved(Result<OsdRequest, String>),
    Show(OsdRequest),
    DismissTimeout(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OsdAction {
    None,
    Spawn { height: u32 },
    Resize { id: Id, height: u32 },
    Close(Id),
    Error(String),
}

#[derive(Default)]
pub struct OsdState {
    pub window_id: Option<Id>,
    pub request: Option<OsdRequest>,
    generation: u64,
    current_height: u32,
}

impl OsdState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_visible(&self) -> bool {
        self.window_id.is_some() && self.request.is_some()
    }

    pub fn handle_window_closed(&mut self) {
        self.window_id = None;
        self.request = None;
        self.current_height = 0;
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn update(&mut self, msg: OsdMsg) -> (Task<OsdMsg>, OsdAction) {
        match msg {
            OsdMsg::ResolveCli { kind, value } => {
                let task = spawn_blocking_task(move || {
                    OsdMsg::Resolved(OsdRequest::resolve(&kind, value.as_deref()))
                });
                (task, OsdAction::None)
            }
            OsdMsg::Resolved(Ok(req)) => self.update(OsdMsg::Show(req)),
            OsdMsg::Resolved(Err(err)) => {
                eprintln!("[lily-iced] --osd error: {}", err);
                (Task::none(), OsdAction::Error(err))
            }
            OsdMsg::Show(req) => {
                let height = req.preferred_height();
                self.request = Some(req);
                self.generation = self.generation.wrapping_add(1);
                let gen = self.generation;
                let timer_task = Task::perform(
                    async_sleep(Duration::from_millis(AUTO_DISMISS_MS)),
                    move |_| OsdMsg::DismissTimeout(gen),
                );
                let action = match self.window_id {
                    None => {
                        self.current_height = height;
                        OsdAction::Spawn { height }
                    }
                    Some(id) if self.current_height != height => {
                        self.current_height = height;
                        OsdAction::Resize { id, height }
                    }
                    Some(_) => OsdAction::None,
                };
                (timer_task, action)
            }
            OsdMsg::DismissTimeout(gen) => {
                if gen != self.generation {
                    return (Task::none(), OsdAction::None);
                }
                self.request = None;
                self.current_height = 0;
                if let Some(id) = self.window_id.take() {
                    (Task::none(), OsdAction::Close(id))
                } else {
                    (Task::none(), OsdAction::None)
                }
            }
        }
    }

    pub fn view_card(&self, tokens: &StyleTokens) -> Element<'_, OsdMsg> {
        let Some(req) = self.request else {
            return Space::new().width(Length::Fill).height(Length::Fill).into();
        };

        let header = row![
            text(req.title())
                .size(tokens.fs(15.0))
                .font(tokens.ui_font_bold())
                .color(tokens.fg_main())
                .width(Length::Fill),
            text(req.value_label())
                .size(tokens.fs(14.0))
                .font(tokens.mono_font_face())
                .color(tokens.fg_main()),
        ]
        .spacing(12)
        .align_y(Alignment::Center);

        let mut col = column![header].spacing(8).width(Length::Fill);

        if req.shows_bar() {
            let trough_bg = tokens.bg_recessed(1.0);
            let bar_fill = tokens.accent2(1.0);
            let radius = (6.0 * tokens.rounding_scale).max(0.0);
            let level = f32::from(req.level);
            col = col.push(
                smooth_bar(0.0..=100.0, level)
                    .key(req.kind as u8)
                    .girth(8.0)
                    .style(move |_theme: &Theme| progress_bar::Style {
                        background: Background::Color(trough_bg),
                        bar: Background::Color(bar_fill),
                        border: Border {
                            color: bar_fill,
                            width: 0.0,
                            radius: border::Radius::from(radius),
                        },
                    }),
            );
        }

        col.into()
    }
}

fn parse_percentage(value: &str) -> Result<u8, String> {
    let raw = value.trim().trim_end_matches('%');
    raw.parse::<u8>()
        .ok()
        .filter(|value| *value <= 100)
        .ok_or_else(|| "OSD percentage must be an integer from 0 to 100".to_string())
}

fn parse_toggle(value: &str, name: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "enabled" => Ok(true),
        "off" | "false" | "0" | "disabled" => Ok(false),
        _ => Err(format!(
            "OSD {} value must be on/off, true/false, or 1/0",
            name
        )),
    }
}

fn parse_microphone_active(value: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "enabled" | "unmuted" => Ok(true),
        "off" | "false" | "0" | "disabled" | "muted" => Ok(false),
        _ => Err("OSD mic value must be on/off, muted/unmuted, or 1/0".to_string()),
    }
}

fn run_command(program: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|error| format!("failed to run {}: {}", program, error))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("{} exited with status {}", program, output.status)
        } else {
            format!("{}: {}", program, stderr)
        });
    }
    String::from_utf8(output.stdout)
        .map_err(|error| format!("{} returned non-UTF-8 output: {}", program, error))
}

fn read_pactl_percentage(command: &str, target: &str) -> Result<u8, String> {
    let output = run_command("pactl", &[command, target])?;
    output
        .split_whitespace()
        .find_map(|token| {
            token
                .strip_suffix('%')
                .and_then(|value| value.parse::<u8>().ok())
                .filter(|value| *value <= 150)
        })
        .map(|value| value.min(100))
        .ok_or_else(|| format!("could not read a percentage from pactl {}", command))
}

fn read_pactl_mute(command: &str, target: &str) -> Result<bool, String> {
    let output = run_command("pactl", &[command, target])?;
    match output.to_ascii_lowercase().as_str() {
        out if out.contains("yes") => Ok(true),
        out if out.contains("no") => Ok(false),
        _ => Err(format!("could not read mute state from pactl {}", command)),
    }
}

fn read_brightness_percentage() -> Result<u8, String> {
    let output = run_command("brightnessctl", &["-m"])?;
    output
        .trim()
        .split(',')
        .nth(4)
        .and_then(|field| field.trim_end_matches('%').parse::<u8>().ok())
        .filter(|value| *value <= 100)
        .ok_or_else(|| "could not read brightness percentage from brightnessctl".to_string())
}

fn read_caps_lock() -> Result<bool, String> {
    let output = run_command("hyprctl", &["devices", "-j"])?;
    let devices: serde_json::Value = serde_json::from_str(&output)
        .map_err(|error| format!("could not parse `hyprctl devices -j`: {}", error))?;
    devices
        .get("keyboards")
        .and_then(serde_json::Value::as_array)
        .and_then(|keyboards| {
            keyboards
                .iter()
                .find_map(|keyboard| keyboard.get("capsLock").and_then(serde_json::Value::as_bool))
        })
        .ok_or_else(|| "Hyprland did not report a Caps Lock state".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced_exwlshell::reexport::BlurOption;

    fn args(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_string()).collect()
    }

    #[test]
    fn parses_numeric_osd_requests() {
        assert_eq!(
            OsdRequest::from_args(&args(&["--osd", "volume", "50%"])).unwrap(),
            Some(OsdRequest {
                kind: OsdKind::Volume,
                level: 50,
                active: true,
            })
        );
        assert!(OsdRequest::from_args(&args(&["--osd", "brightness", "120"])).is_err());
    }

    #[test]
    fn parses_toggle_osd_requests() {
        assert_eq!(
            OsdRequest::from_args(&args(&["--osd", "mic", "muted"])).unwrap(),
            Some(OsdRequest {
                kind: OsdKind::Microphone,
                level: 0,
                active: false,
            })
        );
        assert_eq!(
            OsdRequest::from_args(&args(&["--osd", "capslock", "on"])).unwrap(),
            Some(OsdRequest {
                kind: OsdKind::CapsLock,
                level: 100,
                active: true,
            })
        );
    }

    #[test]
    fn rejects_invalid_osd_arguments() {
        assert!(OsdRequest::from_args(&args(&["--osd"])).is_err());
        assert!(OsdRequest::from_args(&args(&["--osd", "unknown"])).is_err());
        assert!(OsdRequest::from_args(&args(&["--osd", "volume", "150"])).is_err());
        assert!(OsdRequest::from_args(&args(&["--osd", "mic", "maybe"])).is_err());
    }

    #[test]
    fn osd_labels_and_bar_visibility() {
        let vol_muted = OsdRequest {
            kind: OsdKind::Volume,
            level: 0,
            active: false,
        };
        assert_eq!(vol_muted.title(), "Volume");
        assert_eq!(vol_muted.value_label(), "MUTED");
        assert!(vol_muted.shows_bar());

        let bright = OsdRequest {
            kind: OsdKind::Brightness,
            level: 72,
            active: true,
        };
        assert_eq!(bright.title(), "Brightness");
        assert_eq!(bright.value_label(), "72%");
        assert!(bright.shows_bar());

        let caps = OsdRequest {
            kind: OsdKind::CapsLock,
            level: 0,
            active: false,
        };
        assert_eq!(caps.title(), "Caps Lock");
        assert_eq!(caps.value_label(), "OFF");
        assert!(!caps.shows_bar());
    }

    #[test]
    fn osd_layer_settings_are_click_through_overlay() {
        let settings = layer_settings(OSD_HEIGHT_BAR, 16.0);
        assert_eq!(settings.layer, Layer::Overlay);
        assert_eq!(settings.anchor, Anchor::Bottom);
        assert_eq!(settings.keyboard_interactivity, KeyboardInteractivity::None);
        assert!(settings.events_transparent);
        assert_eq!(settings.namespace.as_deref(), Some(OSD_NAMESPACE));
        assert_eq!(
            settings.margin,
            Some(Margin {
                top: 0,
                right: 0,
                bottom: 72,
                left: 0,
            })
        );
        assert!(matches!(settings.blur_option, BlurOption::Region(ref r) if !r.is_empty()));
    }

    #[test]
    fn osd_generation_dismiss_ignores_stale_timeout() {
        let mut st = OsdState::new();
        let req1 = OsdRequest::resolve("volume", Some("40")).unwrap();
        let (_t1, act1) = st.update(OsdMsg::Show(req1));
        assert_eq!(act1, OsdAction::Spawn { height: OSD_HEIGHT_BAR });
        let win_id = Id::unique();
        st.window_id = Some(win_id);

        let req2 = OsdRequest::resolve("capslock", Some("on")).unwrap();
        let (_t2, act2) = st.update(OsdMsg::Show(req2));
        assert_eq!(
            act2,
            OsdAction::Resize {
                id: win_id,
                height: OSD_HEIGHT_TOGGLE
            }
        );

        // Stale timeout for gen 1 is ignored.
        let (_t3, act3) = st.update(OsdMsg::DismissTimeout(1));
        assert_eq!(act3, OsdAction::None);
        assert!(st.is_visible());

        // Current timeout for gen 2 closes the window.
        let (_t4, act4) = st.update(OsdMsg::DismissTimeout(2));
        assert_eq!(act4, OsdAction::Close(win_id));
        assert!(!st.is_visible());
    }
}
