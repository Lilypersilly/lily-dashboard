use gtk4::cairo::Region;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box, CssProvider, Label, Orientation, ProgressBar,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;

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
    pub fn from_args(args: &[String]) -> Result<Option<Self>, String> {
        let Some(index) = args.iter().position(|arg| arg == "--osd") else {
            return Ok(None);
        };
        let name = args
            .get(index + 1)
            .ok_or_else(|| "--osd requires volume, brightness, mic, or capslock".to_string())?;
        let kind = match name.to_ascii_lowercase().as_str() {
            "volume" => OsdKind::Volume,
            "brightness" => OsdKind::Brightness,
            "mic" | "microphone" => OsdKind::Microphone,
            "capslock" => OsdKind::CapsLock,
            _ => {
                return Err(format!(
                    "unknown OSD kind '{}'; use volume, brightness, mic, or capslock",
                    name
                ))
            }
        };
        let value = args
            .get(index + 2)
            .filter(|value| !value.starts_with("--"))
            .map(String::as_str);
        let request = match kind {
            OsdKind::Volume => {
                let level = match value {
                    Some(value) => parse_percentage(value)?,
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
                    Some(value) => parse_percentage(value)?,
                    None => read_brightness_percentage()?,
                },
                active: true,
            },
            OsdKind::Microphone => {
                let active = match value {
                    Some(value) => parse_microphone_active(value)?,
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
                    Some(value) => parse_toggle(value, "capslock")?,
                    None => read_caps_lock()?,
                };
                Self {
                    kind,
                    level: if enabled { 100 } else { 0 },
                    active: enabled,
                }
            }
        };
        Ok(Some(request))
    }

    fn title(self) -> &'static str {
        match self.kind {
            OsdKind::Volume => "Volume",
            OsdKind::Brightness => "Brightness",
            OsdKind::Microphone => "Microphone",
            OsdKind::CapsLock => "Caps Lock",
        }
    }

    fn value_label(self) -> String {
        match self.kind {
            OsdKind::Volume if !self.active => "MUTED".to_string(),
            OsdKind::Volume | OsdKind::Brightness => format!("{}%", self.level),
            OsdKind::Microphone if self.active => "ON".to_string(),
            OsdKind::Microphone => "MUTED".to_string(),
            OsdKind::CapsLock if self.active => "ON".to_string(),
            OsdKind::CapsLock => "OFF".to_string(),
        }
    }
}

pub struct OsdHandle {
    window: ApplicationWindow,
    title: Label,
    value: Label,
    level: ProgressBar,
    generation: Rc<Cell<u64>>,
}

pub fn show(app: &Application, handle: &Rc<RefCell<Option<OsdHandle>>>, request: OsdRequest) {
    let mut handle_ref = handle.borrow_mut();
    if handle_ref.is_none() {
        *handle_ref = Some(build_window(app));
    }
    let osd = handle_ref
        .as_mut()
        .expect("OSD window was just initialized");
    osd.title.set_label(request.title());
    osd.value.set_label(&request.value_label());
    osd.level.set_fraction(f64::from(request.level) / 100.0);
    osd.level.set_visible(matches!(
        request.kind,
        OsdKind::Volume | OsdKind::Brightness
    ));
    osd.window.present();

    let generation = osd.generation.get().wrapping_add(1);
    osd.generation.set(generation);
    let generation_slot = osd.generation.clone();
    let handle_slot = Rc::downgrade(handle);
    gtk4::glib::timeout_add_local_once(Duration::from_millis(1400), move || {
        if generation_slot.get() == generation {
            if let Some(handle_slot) = handle_slot.upgrade() {
                if let Some(osd) = handle_slot.borrow_mut().take() {
                    osd.window.close();
                }
            }
        }
    });
}

fn build_window(app: &Application) -> OsdHandle {
    let window = ApplicationWindow::builder()
        .application(app)
        .title("Lily OSD")
        .decorated(false)
        .resizable(false)
        .css_classes(["lily-osd-window"])
        .build();
    window.init_layer_shell();
    window.set_namespace("lily-osd");
    window.set_layer(Layer::Overlay);
    window.set_keyboard_mode(KeyboardMode::None);
    window.set_anchor(Edge::Bottom, true);
    window.set_margin(Edge::Bottom, 72);
    window.connect_realize(|window| {
        if let Some(surface) = window.surface() {
            surface.set_input_region(&Region::create());
        }
    });

    let card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .width_request(300)
        .css_classes(["lily-osd-card"])
        .build();
    let header = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(12)
        .build();
    let title = Label::builder()
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(["lily-osd-title"])
        .build();
    let value = Label::builder()
        .halign(Align::End)
        .css_classes(["lily-osd-value"])
        .build();
    header.append(&title);
    header.append(&value);
    let level = ProgressBar::builder()
        .show_text(false)
        .css_classes(["lily-osd-level"])
        .build();
    card.append(&header);
    card.append(&level);
    window.set_child(Some(&card));

    let css = CssProvider::new();
    css.load_from_string(
        "window.lily-osd-window { background-color: transparent; }\
         .lily-osd-card { background-color: @bg_main; border: 2px solid @accent; border-radius: 12px; padding: 12px 16px; }\
         .lily-osd-title { color: @fg_main; font-size: 15px; font-weight: bold; }\
         .lily-osd-value { color: @fg_main; font-size: 14px; }\
         progressbar.lily-osd-level trough { background-color: @bg_recessed; border: none; border-radius: 99px; min-height: 8px; }\
         progressbar.lily-osd-level progress { background-color: @accent; border: none; border-radius: 99px; min-height: 8px; }",
    );
    if let Some(display) = gtk4::gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &css,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    OsdHandle {
        window,
        title,
        value,
        level,
        generation: Rc::new(Cell::new(0)),
    }
}

fn parse_percentage(value: &str) -> Result<u8, String> {
    let raw = value.trim().trim_end_matches('%');
    let value = raw
        .parse::<u8>()
        .ok()
        .filter(|value| *value <= 100)
        .ok_or_else(|| "OSD percentage must be an integer from 0 to 100".to_string())?;
    Ok(value)
}

fn parse_toggle(value: &str, name: &str) -> Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "enabled" => Ok(true),
        "off" | "false" | "0" | "disabled" => Ok(false),
        _ => Err(format!(
            "OSD {} value must be on/off, true/false, or 1/0",
            name
        )),
    }
}

fn parse_microphone_active(value: &str) -> Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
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
        output if output.contains("yes") => Ok(true),
        output if output.contains("no") => Ok(false),
        _ => Err(format!("could not read mute state from pactl {}", command)),
    }
}

fn read_brightness_percentage() -> Result<u8, String> {
    let output = run_command("brightnessctl", &["-m"])?;
    let percentage = output
        .trim()
        .split(',')
        .nth(4)
        .and_then(|field| field.trim_end_matches('%').parse::<u8>().ok())
        .filter(|value| *value <= 100)
        .ok_or_else(|| "could not read brightness percentage from brightnessctl".to_string())?;
    Ok(percentage)
}

fn read_caps_lock() -> Result<bool, String> {
    let output = run_command("hyprctl", &["devices", "-j"])?;
    let devices: serde_json::Value = serde_json::from_str(&output)
        .map_err(|error| format!("could not parse `hyprctl devices -j`: {}", error))?;
    devices
        .get("keyboards")
        .and_then(serde_json::Value::as_array)
        .and_then(|keyboards| {
            keyboards.iter().find_map(|keyboard| {
                keyboard
                    .get("capsLock")
                    .and_then(serde_json::Value::as_bool)
            })
        })
        .ok_or_else(|| "Hyprland did not report a Caps Lock state".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
