// @dash-id: system
// @dash-title: System
// @dash-lifecycle: stateful
//! System tab and 400px slide-out detail pane.
//!
//! Hosts Sound (`pactl`), Network (`nmcli`), Themes (`theme-switch`), Wallpapers
//! (`swww` with paired vertical crops and RAM-only thumbnails), Displays (`hyprctl`),
//! Keybinds (live parser for `~/.config/hypr/binds.lua`), and Overview (CPU/RAM/GPU
//! stats, `lumine-capture` screenshots, and a `slurp`+`grim` screen color picker).

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Box, Button, Entry, FlowBox, Label, Orientation, Picture, PolicyType, Scale,
    ScrolledWindow, SelectionMode, Stack, StackTransitionType, Widget,
};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::process::Command;
use std::rc::Rc;
use std::sync::{mpsc, Mutex};
use std::time::Duration;

const MAX_WALL_THUMBS: usize = 48;

pub(super) static LAST_PICKED_COLOR: Mutex<Option<(u8, u8, u8)>> = Mutex::new(None);

#[derive(Clone, Copy, Debug)]
pub enum CaptureMode {
    RegionEditor,
    Monitor,
    Full,
    RegionOcr,
}

/// Closes the dashboard drawer, waits for the 350ms slide-out animation, then runs
/// the configured screenshot tool (`lumine-capture`, `hyprshot`, `grimblast`, `grim-slurp`, or custom).
pub fn launch_capture(mode: CaptureMode, close_drawer: &Rc<dyn Fn()>) {
    close_drawer();
    let tools = crate::config::get().tools;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(380));
        let shell_cmd: String = match tools.screenshot_tool.as_str() {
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
                CaptureMode::RegionEditor => tools.screenshot_region_cmd,
                CaptureMode::Monitor => tools.screenshot_monitor_cmd,
                CaptureMode::Full => tools.screenshot_full_cmd,
                CaptureMode::RegionOcr => tools.screenshot_ocr_cmd,
            },
        };
        if !shell_cmd.trim().is_empty() {
            let _ = Command::new("sh").args(["-c", &shell_cmd]).spawn();
        }
    });
}

/// Wayland color picker: uses built-in `slurp -p` + `grim -t ppm -` + `wl-copy`,
/// `hyprpicker`, or a custom command from `config.json`.
#[allow(dead_code)]
pub fn launch_color_picker(close_drawer: &Rc<dyn Fn()>) {
    launch_color_picker_inner(close_drawer, None);
}

fn launch_color_picker_inner(
    close_drawer: &Rc<dyn Fn()>,
    on_picked: Option<mpsc::Sender<SystemMsg>>,
) {
    close_drawer();
    let tools = crate::config::get().tools;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(380));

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

        let Some((r, g, b)) = picked_rgb else {
            return;
        };
        let hex = format!("#{:02x}{:02x}{:02x}", r, g, b);
        let rgb = format!("rgb({}, {}, {})", r, g, b);

        if let Ok(mut guard) = LAST_PICKED_COLOR.lock() {
            *guard = Some((r, g, b));
        }

        if tools.color_picker_tool == "builtin" {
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

        if let Some(tx) = on_picked {
            let _ = tx.send(SystemMsg::ColorPicked);
        }
    });
}

fn parse_hex_u8(raw: &str) -> Option<(u8, u8, u8)> {
    let clean = raw.trim().trim_start_matches('#');
    if clean.len() >= 6 {
        let r = u8::from_str_radix(&clean[0..2], 16).ok()?;
        let g = u8::from_str_radix(&clean[2..4], 16).ok()?;
        let b = u8::from_str_radix(&clean[4..6], 16).ok()?;
        return Some((r, g, b));
    }
    None
}

pub struct SystemUi {
    pub list_view: Box,
    pub detail_view: Box,
    open_default_cb: Rc<dyn Fn()>,
    close_panel_cb: Rc<dyn Fn()>,
}

impl SystemUi {
    pub fn open_panel(&self) {
        (self.open_default_cb)();
    }

    pub fn close_panel(&self) {
        (self.close_panel_cb)();
    }
}

mod audio;
mod bluetooth;
mod displays;
mod keybinds;
mod network;
mod overview;
mod settings;
mod styling;
mod themes;
mod wallpapers;

thread_local! {
    pub(super) static SYSTEM_OPEN_SECTION_CB: RefCell<Option<Rc<dyn Fn(&str)>>> =
        const { RefCell::new(None) };
}

enum SystemMsg {
    Audio(audio::AudioSnapshot),
    Network(network::NetworkSnapshot),
    NetworkAction(String),
    Bluetooth(bluetooth::BluetoothSnapshot),
    BluetoothAction(String),
    Displays(Vec<displays::MonitorInfo>),
    Keybinds(Vec<keybinds::KeybindEntry>),
    Overview(overview::OverviewSnapshot),
    ColorPicked,
    Themes(Vec<crate::themes::ThemeDefinition>),
    ThemeApplied(String),
    Wallpapers(Vec<wallpapers::WallpaperEntry>),
    WallpaperThumb {
        path: String,
        bytes: glib::Bytes,
        has_alpha: bool,
        rowstride: usize,
        width: i32,
        height: i32,
    },
    WallpaperApplied(String),
}

pub(super) fn parse_hex_rgb(hex: &str) -> (f64, f64, f64) {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() >= 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&clean[0..2], 16),
            u8::from_str_radix(&clean[2..4], 16),
            u8::from_str_radix(&clean[4..6], 16),
        ) {
            return (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
        }
    }
    (0.5, 0.5, 0.5)
}

pub fn build_system_ui(
    close_drawer: Rc<dyn Fn()>,
    reload_theme: Rc<dyn Fn()>,
    apply_tabs: Rc<dyn Fn()>,
    ctx: &crate::module_api::ModuleContext,
) -> SystemUi {
    let (tx, rx) = mpsc::channel::<SystemMsg>();

    // --- LEFT MENU (inside main stack, 288px) ---
    let list_view = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .hexpand(true)
        .vexpand(true)
        .build();

    let hdr = Label::builder()
        .label("SYSTEM")
        .halign(Align::Start)
        .css_classes(vec!["fav-group-header".to_string()])
        .build();
    list_view.append(&hdr);

    let sub_lbl = Label::builder()
        .label("Select a section to configure")
        .halign(Align::Start)
        .css_classes(vec!["plan-subnote".to_string()])
        .margin_bottom(4)
        .build();
    list_view.append(&sub_lbl);

    let make_cat_btn = |icon: &str, title: &str, desc: &str| -> Button {
        let btn = Button::builder()
            .css_classes(vec!["fav-item-btn".to_string()])
            .hexpand(true)
            .build();
        let row = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .margin_top(4)
            .margin_bottom(4)
            .build();
        let icon_lbl = Label::builder()
            .label(icon)
            .css_classes(vec!["power-btn-lbl".to_string()])
            .width_request(22)
            .build();
        let text_col = Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(1)
            .hexpand(true)
            .build();
        let title_lbl = Label::builder()
            .label(title)
            .halign(Align::Start)
            .css_classes(vec!["plan-step".to_string()])
            .build();
        let desc_lbl = Label::builder()
            .label(desc)
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .build();
        text_col.append(&title_lbl);
        text_col.append(&desc_lbl);

        let arrow = Label::builder()
            .label(">")
            .css_classes(vec!["fav-score-badge".to_string()])
            .valign(Align::Center)
            .build();

        row.append(&icon_lbl);
        row.append(&text_col);
        row.append(&arrow);
        btn.set_child(Some(&row));
        btn
    };

    let sound_cat_btn = make_cat_btn("", "Sound", "Outputs, mics & app volumes");
    let net_cat_btn = make_cat_btn("󰤨", "Network", "Connections, Wi-Fi & VPNs");
    let bt_cat_btn = make_cat_btn("󰂯", "Bluetooth", "Devices, pairing & battery");
    let theme_cat_btn = make_cat_btn("󰏘", "Themes", "Live desktop color palettes");
    let style_cat_btn = make_cat_btn("󰉼", "Styling", "CSS styles, assets & UI sounds");
    let wall_cat_btn = make_cat_btn("󰸉", "Wallpapers", "Multi-monitor wallpaper picker");
    let disp_cat_btn = make_cat_btn("󰍹", "Displays", "Monitors, refresh & focus");
    let kbd_cat_btn = make_cat_btn("󰌌", "Keybinds", "Live Hyprland cheat sheet");
    let over_cat_btn = make_cat_btn("󰍛", "Overview", "Stats, capture & quick tools");
    let sett_cat_btn = make_cat_btn("󰒓", "Settings", "Hyprland, apps, paths & tabs");

    let cat_list = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .build();
    cat_list.append(&sound_cat_btn);
    cat_list.append(&net_cat_btn);
    cat_list.append(&bt_cat_btn);
    cat_list.append(&theme_cat_btn);
    cat_list.append(&style_cat_btn);
    cat_list.append(&wall_cat_btn);
    cat_list.append(&disp_cat_btn);
    cat_list.append(&kbd_cat_btn);
    cat_list.append(&over_cat_btn);
    cat_list.append(&sett_cat_btn);

    let module_settings_header = Label::builder()
        .label("MODULE SETTINGS")
        .halign(Align::Start)
        .css_classes(vec!["fav-group-header".to_string()])
        .margin_top(10)
        .build();
    cat_list.append(&module_settings_header);
    let mut has_module_settings = false;
    let mut module_settings_buttons: Vec<(
        Button,
        &str,
        fn(&crate::module_api::ModuleContext) -> Widget,
    )> = Vec::new();
    for desc in crate::modules_gen::all_modules() {
        if let Some(builder) = desc.build_system_tab {
            has_module_settings = true;
            let title = desc.system_tab_title.unwrap_or(desc.title);
            let button = make_cat_btn("󰒓", title, "Module preferences");
            cat_list.append(&button);
            module_settings_buttons.push((button, desc.id, builder));
        }
    }
    module_settings_header.set_visible(has_module_settings);

    let cat_scroll = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .overlay_scrolling(true)
        .propagate_natural_height(false)
        .hexpand(true)
        .vexpand(true)
        .child(&cat_list)
        .build();
    list_view.append(&cat_scroll);

    let quick_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();
    let quick_hdr = Label::builder()
        .label("QUICK STATUS")
        .halign(Align::Start)
        .css_classes(vec!["fav-group-header".to_string()])
        .build();
    let quick_audio_lbl = Label::builder()
        .label("Audio: ...")
        .halign(Align::Start)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes(vec!["plan-subnote".to_string()])
        .build();
    let quick_net_lbl = Label::builder()
        .label("Net: ...")
        .halign(Align::Start)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .css_classes(vec!["plan-subnote".to_string()])
        .build();
    quick_card.append(&quick_hdr);
    quick_card.append(&quick_audio_lbl);
    quick_card.append(&quick_net_lbl);
    list_view.append(&quick_card);

    // --- RIGHT SLIDE-OUT DETAIL PANE (400px, attached to dash_box) ---
    let detail_view = Box::builder()
        .orientation(Orientation::Vertical)
        .css_classes(vec!["plan-detail-pane".to_string()])
        .width_request(400)
        .vexpand(true)
        .visible(false)
        .build();

    let detail_header = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .margin_top(12)
        .margin_start(14)
        .margin_end(14)
        .margin_bottom(6)
        .build();

    let detail_title = Label::builder()
        .label("SOUND")
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(vec!["plan-h1".to_string()])
        .build();

    let detail_refresh_btn = Button::builder()
        .label("Refresh")
        .css_classes(vec!["plan-close-btn".to_string()])
        .build();

    let detail_close_btn = Button::builder()
        .label("×")
        .css_classes(vec!["plan-line-del-btn".to_string()])
        .tooltip_text("Close System panel")
        .build();

    detail_header.append(&detail_title);
    detail_header.append(&detail_refresh_btn);
    detail_header.append(&detail_close_btn);
    detail_view.append(&detail_header);

    let detail_stack = Stack::new();
    let evict_slot: Rc<RefCell<Option<Rc<dyn Fn(Option<&str>)>>>> = Rc::new(RefCell::new(None));
    for (button, module_id, builder) in module_settings_buttons {
        let detail_stack = detail_stack.clone();
        let detail_title = detail_title.clone();
        let detail_view = detail_view.clone();
        let evict_s = evict_slot.clone();
        let ctx = ctx.clone();
        let title = crate::modules_gen::all_modules()
            .into_iter()
            .find(|d| d.id == module_id)
            .and_then(|d| d.system_tab_title.or(Some(d.title)))
            .unwrap_or(module_id)
            .to_string();
        button.connect_clicked(move |_| {
            let evict_cb = evict_s.borrow().clone();
            if let Some(evict) = evict_cb {
                evict(None);
            }
            let name = format!("module-setting:{}", module_id);
            if detail_stack.child_by_name(&name).is_none() {
                let widget = builder(&ctx);
                let scroll = ScrolledWindow::builder()
                    .hscrollbar_policy(PolicyType::Never)
                    .vscrollbar_policy(PolicyType::Automatic)
                    .overlay_scrolling(true)
                    .hexpand(true)
                    .vexpand(true)
                    .child(&widget)
                    .build();
                detail_stack.add_named(&scroll, Some(&name));
            }
            detail_title.set_label(&title.to_uppercase());
            detail_stack.set_visible_child_name(&name);
            detail_view.set_visible(true);
        });
    }
    detail_stack.set_transition_type(StackTransitionType::SlideLeftRight);
    detail_stack.set_transition_duration(180);
    detail_stack.set_hexpand(true);
    detail_stack.set_vexpand(true);
    detail_view.append(&detail_stack);

    let make_scroll_page = || -> (ScrolledWindow, Box) {
        let sc = ScrolledWindow::builder()
            .hscrollbar_policy(PolicyType::Never)
            .vscrollbar_policy(PolicyType::Automatic)
            .hexpand(true)
            .vexpand(true)
            .build();
        let inner = Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(10)
            .margin_top(6)
            .margin_bottom(14)
            .margin_start(14)
            .margin_end(14)
            .build();
        sc.set_child(Some(&inner));
        crate::module_api::attach_viewport_culler(&sc, &inner);
        (sc, inner)
    };

    // PAGE 1: SOUND
    let (sound_scroll, sound_box) = make_scroll_page();
    detail_stack.add_named(&sound_scroll, Some("sound"));

    // PAGE 2: NETWORK
    let (net_scroll, net_box) = make_scroll_page();
    let net_status_lbl = Label::builder()
        .label("")
        .halign(Align::Start)
        .wrap(true)
        .css_classes(vec!["plan-subnote".to_string()])
        .visible(false)
        .build();
    let net_content_box = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(10)
        .build();
    net_box.append(&net_status_lbl);
    net_box.append(&net_content_box);
    detail_stack.add_named(&net_scroll, Some("network"));

    // PAGE 2b: BLUETOOTH
    let (bt_scroll, bt_box) = make_scroll_page();
    let bt_status_lbl = Label::builder()
        .label("")
        .halign(Align::Start)
        .wrap(true)
        .css_classes(vec!["plan-subnote".to_string()])
        .visible(false)
        .build();
    let bt_content_box = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(10)
        .build();
    bt_box.append(&bt_status_lbl);
    bt_box.append(&bt_content_box);
    detail_stack.add_named(&bt_scroll, Some("bluetooth"));

    // PAGE 3: THEMES
    let (theme_scroll, theme_box) = make_scroll_page();
    let theme_status_lbl = Label::builder()
        .label("")
        .halign(Align::Start)
        .wrap(true)
        .css_classes(vec!["plan-subnote".to_string()])
        .visible(false)
        .build();
    let theme_content_box = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .build();
    theme_box.append(&theme_status_lbl);
    theme_box.append(&theme_content_box);
    detail_stack.add_named(&theme_scroll, Some("themes"));

    // PAGE 3b: STYLING (CSS style packages, image/sound assets, UI event bindings & volume)
    let (style_scroll, style_box) = make_scroll_page();
    detail_stack.add_named(&style_scroll, Some("styling"));

    // PAGE 4: WALLPAPERS
    let (wall_scroll, wall_box) = make_scroll_page();
    let wall_status_lbl = Label::builder()
        .label("")
        .halign(Align::Start)
        .wrap(true)
        .css_classes(vec!["plan-subnote".to_string()])
        .visible(false)
        .build();
    let wall_content_box = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .build();
    wall_box.append(&wall_status_lbl);
    wall_box.append(&wall_content_box);
    detail_stack.add_named(&wall_scroll, Some("wallpapers"));

    // PAGE 5: DISPLAYS
    let (disp_scroll, disp_box) = make_scroll_page();
    detail_stack.add_named(&disp_scroll, Some("displays"));

    // PAGE 6: KEYBINDS (live .lua / .conf viewer + editor with Key Recorder)
    let kbd_page = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .margin_top(6)
        .margin_start(14)
        .margin_end(14)
        .margin_bottom(10)
        .hexpand(true)
        .vexpand(true)
        .build();
    let kbd_top_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let kbd_search = Entry::builder()
        .placeholder_text("Search keybinds, keys, or apps...")
        .css_classes(vec!["fav-search".to_string()])
        .hexpand(true)
        .build();
    let kbd_add_toggle_btn = Button::builder()
        .label("+ Add")
        .css_classes(vec!["primary-btn".to_string()])
        .tooltip_text("Add a new Hyprland keybind (.lua or .conf)")
        .build();
    kbd_top_row.append(&kbd_search);
    kbd_top_row.append(&kbd_add_toggle_btn);

    // Collapsible Add Keybind card
    let kbd_add_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .css_classes(vec!["plan-check-row".to_string()])
        .visible(false)
        .build();

    let kbd_key_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let kbd_mods_entry = Entry::builder()
        .text("SUPER")
        .placeholder_text("Mods (SUPER SHIFT)")
        .css_classes(vec!["fav-search".to_string()])
        .hexpand(true)
        .build();
    let kbd_key_entry = Entry::builder()
        .placeholder_text("Key (K, Return)")
        .width_chars(10)
        .css_classes(vec!["fav-search".to_string()])
        .build();
    let kbd_rec_btn = Button::builder()
        .label("󰌌 Rec")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Click then press a key combo to record it")
        .build();
    kbd_key_row.append(&kbd_mods_entry);
    kbd_key_row.append(&kbd_key_entry);
    kbd_key_row.append(&kbd_rec_btn);

    let kbd_recording = Rc::new(Cell::new(false));
    {
        let rec_flag = kbd_recording.clone();
        kbd_rec_btn.connect_clicked(move |b| {
            let next = !rec_flag.get();
            rec_flag.set(next);
            if next {
                b.set_label("Press...");
                b.add_css_class("active");
            } else {
                b.set_label("󰌌 Rec");
                b.remove_css_class("active");
            }
        });
    }
    {
        let rec_flag = kbd_recording.clone();
        let rec_b = kbd_rec_btn.clone();
        let mods_e = kbd_mods_entry.clone();
        let key_e = kbd_key_entry.clone();
        let key_ctrl = gtk4::EventControllerKey::new();
        key_ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
        key_ctrl.connect_key_pressed(move |_, keyval, _, state| {
            if !rec_flag.get() {
                return glib::Propagation::Proceed;
            }
            let Some(kname) = keyval.name() else {
                return glib::Propagation::Stop;
            };
            let ks = kname.as_str();
            // Ignore bare modifier presses until the actual key is struck
            if matches!(
                ks,
                "Super_L"
                    | "Super_R"
                    | "Shift_L"
                    | "Shift_R"
                    | "Control_L"
                    | "Control_R"
                    | "Alt_L"
                    | "Alt_R"
                    | "Meta_L"
                    | "Meta_R"
            ) {
                return glib::Propagation::Stop;
            }
            let mut m = Vec::new();
            if state.contains(gtk4::gdk::ModifierType::SUPER_MASK) {
                m.push("SUPER");
            }
            if state.contains(gtk4::gdk::ModifierType::CONTROL_MASK) {
                m.push("CTRL");
            }
            if state.contains(gtk4::gdk::ModifierType::ALT_MASK) {
                m.push("ALT");
            }
            if state.contains(gtk4::gdk::ModifierType::SHIFT_MASK) {
                m.push("SHIFT");
            }
            let norm_key = if ks.len() == 1 {
                ks.to_uppercase()
            } else {
                ks.to_string()
            };
            mods_e.set_text(&m.join(" "));
            key_e.set_text(&norm_key);
            rec_flag.set(false);
            rec_b.set_label("󰌌 Rec");
            rec_b.remove_css_class("active");
            glib::Propagation::Stop
        });
        kbd_add_card.add_controller(key_ctrl);
    }

    let kbd_action_kind = Rc::new(RefCell::new("exec".to_string()));
    let kbd_act_flow = FlowBox::builder()
        .selection_mode(SelectionMode::None)
        .column_spacing(5)
        .row_spacing(5)
        .max_children_per_line(3)
        .build();
    let kbd_param_entry = Entry::builder()
        .placeholder_text("Command (e.g. kitty, firefox)...")
        .css_classes(vec!["fav-search".to_string()])
        .build();
    let kbd_act_btns: Rc<RefCell<Vec<(&'static str, Button)>>> = Rc::new(RefCell::new(Vec::new()));
    let act_presets: &[(&str, &str, &str)] = &[
        ("exec", "Run Cmd", "Command (e.g. kitty, firefox)..."),
        ("killactive", "Close Win", ""),
        ("togglefloating", "Float", ""),
        ("fullscreen", "Fullscreen", ""),
        (
            "workspace",
            "Workspace",
            "Workspace number or name (e.g. 1)...",
        ),
        (
            "custom",
            "Custom",
            "Raw Hyprlua expr or classic dispatcher, param...",
        ),
    ];
    for &(ak, albl, ph) in act_presets {
        let b = Button::builder()
            .label(albl)
            .css_classes(if ak == "exec" {
                vec!["plan-fmt-btn".to_string(), "active".to_string()]
            } else {
                vec!["plan-fmt-btn".to_string()]
            })
            .build();
        let kind_c = kbd_action_kind.clone();
        let all_b = kbd_act_btns.clone();
        let pe = kbd_param_entry.clone();
        b.connect_clicked(move |_| {
            *kind_c.borrow_mut() = ak.to_string();
            for (k, ob) in all_b.borrow().iter() {
                if *k == ak {
                    ob.add_css_class("active");
                } else {
                    ob.remove_css_class("active");
                }
            }
            if ph.is_empty() {
                pe.set_visible(false);
            } else {
                pe.set_placeholder_text(Some(ph));
                pe.set_visible(true);
            }
        });
        kbd_act_btns.borrow_mut().push((ak, b.clone()));
        kbd_act_flow.insert(&b, -1);
    }

    let kbd_save_btn = Button::builder()
        .label("Save & Reload Hyprland")
        .css_classes(vec!["primary-btn".to_string()])
        .build();
    let kbd_status_lbl = Label::builder()
        .label("")
        .halign(Align::Start)
        .wrap(true)
        .css_classes(vec!["plan-subnote".to_string()])
        .visible(false)
        .build();

    kbd_add_card.append(&kbd_key_row);
    kbd_add_card.append(&kbd_act_flow);
    kbd_add_card.append(&kbd_param_entry);
    kbd_add_card.append(&kbd_save_btn);
    kbd_add_card.append(&kbd_status_lbl);

    {
        let card = kbd_add_card.clone();
        kbd_add_toggle_btn.connect_clicked(move |b| {
            let next = !card.is_visible();
            card.set_visible(next);
            b.set_label(if next { "Close" } else { "+ Add" });
        });
    }

    let kbd_scroll = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .build();
    let kbd_list_box = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .margin_bottom(8)
        .build();
    kbd_scroll.set_child(Some(&kbd_list_box));
    crate::module_api::attach_viewport_culler(&kbd_scroll, &kbd_list_box);

    // Unified 3-Category Bar inside Keybinds: Hyprland | Dashboard | Vim
    let kbd_cat_bar = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .homogeneous(true)
        .build();
    let kbd_tab_hypr = Button::builder()
        .label("Hyprland")
        .css_classes(vec!["plan-fmt-btn".to_string(), "active".to_string()])
        .tooltip_text("System-wide Hyprland keybinds (.lua / .conf)")
        .build();
    let kbd_tab_dash = Button::builder()
        .label("Dashboard")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Esc, Ctrl/Alt+1..9 tab jump, and direct --tab CLI binds")
        .build();
    let kbd_tab_vim = Button::builder()
        .label("Vim")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Modal Vim navigation toggle & custom Normal-mode binds")
        .build();
    kbd_cat_bar.append(&kbd_tab_hypr);
    kbd_cat_bar.append(&kbd_tab_dash);
    kbd_cat_bar.append(&kbd_tab_vim);

    let kbd_sub_stack = Stack::new();
    kbd_sub_stack.set_hhomogeneous(false);
    kbd_sub_stack.set_hexpand(true);
    kbd_sub_stack.set_vexpand(true);

    let kbd_hypr_page = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .hexpand(true)
        .vexpand(true)
        .build();
    kbd_hypr_page.append(&kbd_top_row);
    kbd_hypr_page.append(&kbd_add_card);
    kbd_hypr_page.append(&kbd_scroll);

    let kbd_dash_scroll = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .build();
    let kbd_dash_box = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .margin_bottom(8)
        .build();
    kbd_dash_scroll.set_child(Some(&kbd_dash_box));
    crate::module_api::attach_viewport_culler(&kbd_dash_scroll, &kbd_dash_box);

    let kbd_vim_scroll = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .build();
    let kbd_vim_box = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .margin_bottom(8)
        .build();
    kbd_vim_scroll.set_child(Some(&kbd_vim_box));
    crate::module_api::attach_viewport_culler(&kbd_vim_scroll, &kbd_vim_box);

    kbd_sub_stack.add_named(&kbd_hypr_page, Some("hypr"));
    kbd_sub_stack.add_named(&kbd_dash_scroll, Some("dash"));
    kbd_sub_stack.add_named(&kbd_vim_scroll, Some("vim"));

    for (name, btn) in [
        ("hypr", kbd_tab_hypr.clone()),
        ("dash", kbd_tab_dash.clone()),
        ("vim", kbd_tab_vim.clone()),
    ] {
        let stk = kbd_sub_stack.clone();
        let all_t = [
            kbd_tab_hypr.clone(),
            kbd_tab_dash.clone(),
            kbd_tab_vim.clone(),
        ];
        btn.connect_clicked(move |clicked| {
            for b in &all_t {
                b.remove_css_class("active");
            }
            clicked.add_css_class("active");
            stk.set_visible_child_name(name);
        });
    }

    kbd_page.append(&kbd_cat_bar);
    kbd_page.append(&kbd_sub_stack);
    detail_stack.add_named(&kbd_page, Some("keybinds"));

    // PAGE 7: OVERVIEW
    let (over_scroll, over_box) = make_scroll_page();
    detail_stack.add_named(&over_scroll, Some("overview"));

    // PAGE 8: SETTINGS (Hyprland live sliders, apps/tools, paths, visible tabs)
    let (sett_scroll, sett_box) = make_scroll_page();
    detail_stack.add_named(&sett_scroll, Some("settings"));

    // Shared active section tracking
    let active_section: Rc<RefCell<String>> = Rc::new(RefCell::new("sound".to_string()));
    let cpu_state: Rc<RefCell<Option<(u64, u64)>>> = Rc::new(RefCell::new(None));
    let wifi_pw_target: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let keybinds_cache: Rc<RefCell<Vec<keybinds::KeybindEntry>>> =
        Rc::new(RefCell::new(Vec::new()));
    let last_overview_snap: Rc<RefCell<Option<overview::OverviewSnapshot>>> =
        Rc::new(RefCell::new(None));
    let wall_thumb_cache: Rc<RefCell<HashMap<String, gtk4::gdk::Texture>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let wall_thumb_order: Rc<RefCell<VecDeque<String>>> = Rc::new(RefCell::new(VecDeque::new()));
    let wall_img_slots: Rc<RefCell<HashMap<String, Picture>>> =
        Rc::new(RefCell::new(HashMap::new()));

    let evict_pages: Rc<dyn Fn(Option<&str>)> = {
        let sb = sound_box.clone();
        let nb = net_content_box.clone();
        let bb = bt_content_box.clone();
        let tb = theme_content_box.clone();
        let stb = style_box.clone();
        let wb = wall_content_box.clone();
        let ws = wall_img_slots.clone();
        let wc = wall_thumb_cache.clone();
        let wo = wall_thumb_order.clone();
        let db = disp_box.clone();
        let kl = kbd_list_box.clone();
        let kd = kbd_dash_box.clone();
        let kv = kbd_vim_box.clone();
        let kc = keybinds_cache.clone();
        let ob = over_box.clone();
        let os = last_overview_snap.clone();
        let seb = sett_box.clone();
        Rc::new(move |keep: Option<&str>| {
            if keep != Some("sound") {
                clear_box(&sb);
            }
            if keep != Some("network") {
                clear_box(&nb);
            }
            if keep != Some("bluetooth") {
                clear_box(&bb);
            }
            if keep != Some("themes") {
                clear_box(&tb);
            }
            if keep != Some("styling") {
                clear_box(&stb);
            }
            if keep != Some("wallpapers") {
                clear_box(&wb);
                ws.borrow_mut().clear();
                wc.borrow_mut().clear();
                wo.borrow_mut().clear();
            }
            if keep != Some("displays") {
                clear_box(&db);
            }
            if keep != Some("keybinds") {
                clear_box(&kl);
                clear_box(&kd);
                clear_box(&kv);
                kc.borrow_mut().clear();
            }
            if keep != Some("overview") {
                clear_box(&ob);
                *os.borrow_mut() = None;
            }
            if keep != Some("settings") {
                clear_box(&seb);
                settings::clear_sections_reg();
            }
        })
    };
    *evict_slot.borrow_mut() = Some(evict_pages.clone());

    let cat_buttons = vec![
        ("sound", sound_cat_btn.clone()),
        ("network", net_cat_btn.clone()),
        ("bluetooth", bt_cat_btn.clone()),
        ("themes", theme_cat_btn.clone()),
        ("styling", style_cat_btn.clone()),
        ("wallpapers", wall_cat_btn.clone()),
        ("displays", disp_cat_btn.clone()),
        ("keybinds", kbd_cat_btn.clone()),
        ("overview", over_cat_btn.clone()),
        ("settings", sett_cat_btn.clone()),
    ];

    let trigger_refresh: Rc<dyn Fn(&str, bool)> = {
        let tx_ref = tx.clone();
        let cpu_ref = cpu_state.clone();
        let sett_box_ref = sett_box.clone();
        let style_box_ref = style_box.clone();
        let kbd_dash_ref = kbd_dash_box.clone();
        let kbd_vim_ref = kbd_vim_box.clone();
        let reload_theme_ref = reload_theme.clone();
        let apply_tabs_ref = apply_tabs.clone();
        Rc::new(move |section: &str, rescan_wifi: bool| {
            let tx_bg = tx_ref.clone();
            match section {
                "settings" => {
                    settings::render_settings_page(
                        &sett_box_ref,
                        &reload_theme_ref,
                        &apply_tabs_ref,
                    );
                }
                "styling" => {
                    styling::render_styling_page(&style_box_ref, &reload_theme_ref);
                }
                "sound" => {
                    std::thread::spawn(move || {
                        let _ = tx_bg.send(SystemMsg::Audio(audio::fetch_audio_snapshot()));
                    });
                }
                "network" => {
                    std::thread::spawn(move || {
                        let _ = tx_bg.send(SystemMsg::Network(network::fetch_network_snapshot(
                            rescan_wifi,
                        )));
                    });
                }
                "bluetooth" => {
                    std::thread::spawn(move || {
                        let _ =
                            tx_bg.send(SystemMsg::Bluetooth(bluetooth::fetch_bluetooth_snapshot()));
                    });
                }
                "themes" => {
                    std::thread::spawn(move || {
                        let _ = tx_bg.send(SystemMsg::Themes(crate::themes::list_all_themes()));
                    });
                }
                "wallpapers" => {
                    std::thread::spawn(move || {
                        let _ = tx_bg.send(SystemMsg::Wallpapers(
                            wallpapers::fetch_wallpapers_snapshot(),
                        ));
                    });
                }
                "displays" => {
                    std::thread::spawn(move || {
                        let _ =
                            tx_bg.send(SystemMsg::Displays(displays::fetch_displays_snapshot()));
                    });
                }
                "keybinds" => {
                    keybinds::render_dashboard_binds_tab(&kbd_dash_ref, &apply_tabs_ref, &tx_ref);
                    keybinds::render_vim_binds_tab(&kbd_vim_ref, &apply_tabs_ref);
                    std::thread::spawn(move || {
                        let _ =
                            tx_bg.send(SystemMsg::Keybinds(keybinds::fetch_keybinds_snapshot()));
                    });
                }
                "overview" => {
                    let prev = *cpu_ref.borrow();
                    let tx_ov = tx_bg;
                    std::thread::spawn(move || {
                        let mut p = prev;
                        let snap = overview::fetch_overview_snapshot(&mut p);
                        let _ = tx_ov.send(SystemMsg::Overview(snap));
                    });
                    // Prime cpu_state on main thread too so deltas advance cleanly
                    if let Some(cur) = overview::read_cpu_times() {
                        *cpu_ref.borrow_mut() = Some(cur);
                    }
                }
                _ => {}
            }
        })
    };

    let open_section: Rc<dyn Fn(&str)> = {
        let detail_v = detail_view.clone();
        let d_stack = detail_stack.clone();
        let d_title = detail_title.clone();
        let active_s = active_section.clone();
        let cats = cat_buttons.clone();
        let refresh = trigger_refresh.clone();
        let evict = evict_pages.clone();
        Rc::new(move |sec: &str| {
            *active_s.borrow_mut() = sec.to_string();
            evict(Some(sec));
            d_stack.set_visible_child_name(sec);
            d_title.set_label(match sec {
                "sound" => "SOUND",
                "network" => "NETWORK",
                "bluetooth" => "BLUETOOTH",
                "themes" => "THEME SWITCH",
                "styling" => "STYLING",
                "wallpapers" => "WALLPAPERS",
                "displays" => "DISPLAYS",
                "keybinds" => "KEYBINDS",
                "overview" => "OVERVIEW & TOOLS",
                "settings" => "SETTINGS",
                _ => "SYSTEM",
            });
            for (name, btn) in &cats {
                if *name == sec {
                    btn.add_css_class("pinned");
                } else {
                    btn.remove_css_class("pinned");
                }
            }
            detail_v.set_visible(true);
            refresh(sec, false);
        })
    };

    {
        let open_s = open_section.clone();
        SYSTEM_OPEN_SECTION_CB.with(|slot| {
            *slot.borrow_mut() = Some(open_s);
        });
    }
    {
        let open_s = open_section.clone();
        sound_cat_btn.connect_clicked(move |_| open_s("sound"));
    }
    {
        let open_s = open_section.clone();
        net_cat_btn.connect_clicked(move |_| open_s("network"));
    }
    {
        let open_s = open_section.clone();
        bt_cat_btn.connect_clicked(move |_| open_s("bluetooth"));
    }
    {
        let open_s = open_section.clone();
        theme_cat_btn.connect_clicked(move |_| open_s("themes"));
    }
    {
        let open_s = open_section.clone();
        style_cat_btn.connect_clicked(move |_| open_s("styling"));
    }
    {
        let open_s = open_section.clone();
        wall_cat_btn.connect_clicked(move |_| open_s("wallpapers"));
    }
    {
        let open_s = open_section.clone();
        disp_cat_btn.connect_clicked(move |_| open_s("displays"));
    }
    {
        let open_s = open_section.clone();
        kbd_cat_btn.connect_clicked(move |_| open_s("keybinds"));
    }
    {
        let open_s = open_section.clone();
        over_cat_btn.connect_clicked(move |_| open_s("overview"));
    }
    {
        let open_s = open_section.clone();
        sett_cat_btn.connect_clicked(move |_| open_s("settings"));
    }

    // Save new Keybind handler (.lua or .conf)
    {
        let me = kbd_mods_entry.clone();
        let ke = kbd_key_entry.clone();
        let ak = kbd_action_kind.clone();
        let pe = kbd_param_entry.clone();
        let st = kbd_status_lbl.clone();
        let ref_k = trigger_refresh.clone();
        kbd_save_btn.connect_clicked(move |_| {
            let mods = me.text().to_string();
            let key = ke.text().to_string();
            let kind = ak.borrow().clone();
            let param = pe.text().to_string();
            match keybinds::append_keybind_to_file(&mods, &key, &kind, &param) {
                Ok(msg) => {
                    ke.set_text("");
                    pe.set_text("");
                    st.set_label(&msg);
                    st.set_visible(true);
                    ref_k("keybinds", false);
                }
                Err(err) => {
                    st.set_label(&err);
                    st.set_visible(true);
                }
            }
        });
    }

    // Live search filtering for Keybinds
    {
        let kbd_cache_f = keybinds_cache.clone();
        let kbd_box_f = kbd_list_box.clone();
        let ref_k = trigger_refresh.clone();
        kbd_search.connect_changed(move |entry| {
            let query = entry.text().to_string();
            keybinds::render_keybinds_page(&kbd_box_f, &kbd_cache_f.borrow(), &query, &ref_k);
        });
    }

    {
        let detail_close = detail_view.clone();
        let evict_c = evict_pages.clone();
        detail_close_btn.connect_clicked(move |_| {
            detail_close.set_visible(false);
            evict_c(None);
            crate::module_api::trim_heap_memory();
        });
    }

    {
        let active_r = active_section.clone();
        let refresh_r = trigger_refresh.clone();
        detail_refresh_btn.connect_clicked(move |_| {
            let cur = active_r.borrow().clone();
            refresh_r(&cur, cur == "network");
        });
    }

    // Populate quick status summary once on initial build
    {
        let tx_init = tx.clone();
        std::thread::spawn(move || {
            let _ = tx_init.send(SystemMsg::Audio(audio::fetch_audio_snapshot()));
            let _ = tx_init.send(SystemMsg::Network(network::fetch_network_snapshot(false)));
        });
    }

    // Live periodic refresh ONLY while the slide-out detail panel is visible on Overview
    {
        let list_weak = list_view.downgrade();
        let detail_vis = detail_view.clone();
        let active_tick = active_section.clone();
        let refresh_tick = trigger_refresh.clone();
        glib::timeout_add_seconds_local(2, move || {
            if list_weak.upgrade().is_none() {
                return glib::ControlFlow::Break;
            }
            if detail_vis.is_visible() {
                let sec = active_tick.borrow().clone();
                if sec == "overview" {
                    refresh_tick("overview", false);
                }
            }
            glib::ControlFlow::Continue
        });
    }

    // Message receiver loop
    let list_weak_rx = list_view.downgrade();
    let detail_view_r = detail_view.clone();
    let detail_stack_r = detail_stack.clone();
    let evict_pages_r = evict_pages.clone();
    let sound_box_r = sound_box.clone();
    let net_box_r = net_content_box.clone();
    let net_status_r = net_status_lbl.clone();
    let bt_box_r = bt_content_box.clone();
    let bt_status_r = bt_status_lbl.clone();
    let theme_box_r = theme_content_box.clone();
    let theme_status_r = theme_status_lbl.clone();
    let wall_box_r = wall_content_box.clone();
    let wall_status_r = wall_status_lbl.clone();
    let wall_cache_r = wall_thumb_cache.clone();
    let wall_order_r = wall_thumb_order.clone();
    let wall_slots_r = wall_img_slots.clone();
    let disp_box_r = disp_box.clone();
    let kbd_box_r = kbd_list_box.clone();
    let kbd_search_r = kbd_search.clone();
    let kbd_cache_r = keybinds_cache.clone();
    let over_box_r = over_box.clone();
    let last_ov_r = last_overview_snap.clone();
    let close_for_ui = close_drawer.clone();
    let reload_theme_ui = reload_theme.clone();
    let quick_audio_r = quick_audio_lbl.clone();
    let quick_net_r = quick_net_lbl.clone();
    let refresh_for_ui = trigger_refresh.clone();
    let tx_for_ui = tx.clone();
    let wifi_pw_r = wifi_pw_target.clone();
    let suspend_armed = Rc::new(Cell::new(false));

    glib::timeout_add_local(Duration::from_millis(100), move || {
        if list_weak_rx.upgrade().is_none() {
            SYSTEM_OPEN_SECTION_CB.with(|slot| *slot.borrow_mut() = None);
            evict_pages_r(None);
            return glib::ControlFlow::Break;
        }
        let is_section_open = |sec: &str| {
            detail_view_r.is_visible()
                && detail_stack_r.visible_child_name().as_deref() == Some(sec)
        };
        while let Ok(msg) = rx.try_recv() {
            match msg {
                SystemMsg::Audio(snap) => {
                    if let Some(def) = snap.sinks.iter().find(|s| s.is_default) {
                        let mute_tag = if def.muted { " [MUTED]" } else { "" };
                        quick_audio_r.set_label(&format!(
                            "Audio: {:.0}%{} - {}",
                            def.volume_pct, mute_tag, def.description
                        ));
                    } else {
                        quick_audio_r.set_label("Audio: No output device");
                    }
                    if is_section_open("sound") {
                        audio::render_sound_page(&sound_box_r, &snap, &refresh_for_ui);
                    }
                }
                SystemMsg::Network(snap) => {
                    if let Some(first) = snap.active.first() {
                        let ip_part = if first.ip.is_empty() {
                            String::new()
                        } else {
                            format!(" ({})", first.ip)
                        };
                        quick_net_r.set_label(&format!("Net: {}{}", first.name, ip_part));
                    } else {
                        quick_net_r.set_label("Net: Disconnected");
                    }
                    if is_section_open("network") {
                        network::render_network_page(
                            &net_box_r,
                            &net_status_r,
                            &snap,
                            &wifi_pw_r,
                            &refresh_for_ui,
                            &tx_for_ui,
                        );
                    }
                }
                SystemMsg::NetworkAction(status) => {
                    net_status_r.set_label(&status);
                    net_status_r.set_visible(true);
                    refresh_for_ui("network", false);
                }
                SystemMsg::Bluetooth(snap) => {
                    if is_section_open("bluetooth") {
                        bluetooth::render_bluetooth_page(
                            &bt_box_r,
                            &bt_status_r,
                            &snap,
                            &tx_for_ui,
                        );
                    }
                }
                SystemMsg::BluetoothAction(status) => {
                    bt_status_r.set_label(&status);
                    bt_status_r.set_visible(true);
                    refresh_for_ui("bluetooth", false);
                }
                SystemMsg::Themes(themes) => {
                    if is_section_open("themes") {
                        themes::render_themes_page(
                            &theme_box_r,
                            &theme_status_r,
                            &themes,
                            &tx_for_ui,
                            &reload_theme_ui,
                        );
                    }
                }
                SystemMsg::ThemeApplied(status) => {
                    theme_status_r.set_label(&status);
                    theme_status_r.set_visible(true);
                    reload_theme_ui();
                    refresh_for_ui("themes", false);
                }
                SystemMsg::Wallpapers(walls) => {
                    if is_section_open("wallpapers") {
                        wallpapers::render_wallpapers_page(
                            &wall_box_r,
                            &wall_status_r,
                            &walls,
                            &wall_cache_r,
                            &wall_slots_r,
                            &tx_for_ui,
                        );
                    }
                }
                SystemMsg::WallpaperThumb {
                    path,
                    bytes,
                    has_alpha,
                    rowstride,
                    width,
                    height,
                } => {
                    if !is_section_open("wallpapers") {
                        continue;
                    }
                    let fmt = if has_alpha {
                        gtk4::gdk::MemoryFormat::R8g8b8a8
                    } else {
                        gtk4::gdk::MemoryFormat::R8g8b8
                    };
                    let mem_tex =
                        gtk4::gdk::MemoryTexture::new(width, height, fmt, &bytes, rowstride);
                    let tex: gtk4::gdk::Texture = mem_tex.upcast();
                    {
                        let mut cache = wall_cache_r.borrow_mut();
                        let mut order = wall_order_r.borrow_mut();
                        if !cache.contains_key(&path) {
                            while cache.len() >= MAX_WALL_THUMBS {
                                if let Some(old_key) = order.pop_front() {
                                    cache.remove(&old_key);
                                } else {
                                    break;
                                }
                            }
                            order.push_back(path.clone());
                        }
                        cache.insert(path.clone(), tex.clone());
                    }
                    if let Some(img) = wall_slots_r.borrow().get(&path) {
                        img.set_paintable(Some(&tex));
                    }
                }
                SystemMsg::WallpaperApplied(status) => {
                    wall_status_r.set_label(&status);
                    wall_status_r.set_visible(true);
                    if crate::config::get().wallpaper_theme_sync != "off" {
                        reload_theme_ui();
                    }
                    refresh_for_ui("wallpapers", false);
                }
                SystemMsg::Displays(monitors) => {
                    if is_section_open("displays") {
                        displays::render_displays_page(
                            &disp_box_r,
                            &monitors,
                            &refresh_for_ui,
                            &reload_theme_ui,
                        );
                    }
                }
                SystemMsg::Keybinds(binds) => {
                    if is_section_open("keybinds") {
                        *kbd_cache_r.borrow_mut() = binds;
                        let q = kbd_search_r.text().to_string();
                        keybinds::render_keybinds_page(
                            &kbd_box_r,
                            &kbd_cache_r.borrow(),
                            &q,
                            &refresh_for_ui,
                        );
                    }
                }
                SystemMsg::Overview(snap) => {
                    if is_section_open("overview") {
                        *last_ov_r.borrow_mut() = Some(snap.clone());
                        overview::render_overview_page(
                            &over_box_r,
                            &snap,
                            &suspend_armed,
                            &refresh_for_ui,
                            &close_for_ui,
                            &tx_for_ui,
                        );
                    }
                }
                SystemMsg::ColorPicked => {
                    if is_section_open("overview") {
                        if let Some(snap) = last_ov_r.borrow().as_ref() {
                            overview::render_overview_page(
                                &over_box_r,
                                snap,
                                &suspend_armed,
                                &refresh_for_ui,
                                &close_for_ui,
                                &tx_for_ui,
                            );
                        }
                    }
                }
            }
        }
        glib::ControlFlow::Continue
    });

    let open_default_cb: Rc<dyn Fn()> = {
        let active_cur = active_section.clone();
        let open_s = open_section.clone();
        Rc::new(move || {
            let sec = active_cur.borrow().clone();
            open_s(&sec);
        })
    };

    let close_panel_cb: Rc<dyn Fn()> = {
        let evict_h = evict_pages.clone();
        Rc::new(move || {
            evict_h(None);
            crate::module_api::trim_heap_memory();
        })
    };

    SystemUi {
        list_view,
        detail_view,
        open_default_cb,
        close_panel_cb,
    }
}

pub(super) fn clear_box(b: &Box) {
    while let Some(child) = b.first_child() {
        b.remove(&child);
    }
}

pub(super) fn attach_apply_on_release(scale: &Scale, on_commit: Rc<dyn Fn()>) {
    let is_pressed = Rc::new(Cell::new(false));
    let debounce_gen = Rc::new(Cell::new(0u64));

    let legacy = gtk4::EventControllerLegacy::new();
    legacy.set_propagation_phase(gtk4::PropagationPhase::Capture);
    {
        let ip = is_pressed.clone();
        let cb = on_commit.clone();
        legacy.connect_event(move |_, ev| {
            match ev.event_type() {
                gtk4::gdk::EventType::ButtonPress => {
                    ip.set(true);
                }
                gtk4::gdk::EventType::ButtonRelease => {
                    if ip.get() {
                        ip.set(false);
                        cb();
                    }
                }
                _ => {}
            }
            glib::Propagation::Proceed
        });
    }
    scale.add_controller(legacy);

    let ip_v = is_pressed.clone();
    let dg_v = debounce_gen.clone();
    let cb_v = on_commit;
    scale.connect_value_changed(move |_| {
        if !ip_v.get() {
            let next = dg_v.get().wrapping_add(1);
            dg_v.set(next);
            let dg_chk = dg_v.clone();
            let ip_chk = ip_v.clone();
            let cb_run = cb_v.clone();
            glib::timeout_add_local_once(Duration::from_millis(300), move || {
                if dg_chk.get() == next && !ip_chk.get() {
                    cb_run();
                }
            });
        }
    });
}

/// Disables mouse-wheel / touchpad scroll handling on a `gtk4::Scale` so
/// scroll events bubble cleanly to enclosing `ScrolledWindow` containers
/// instead of accidentally modifying slider values while scrolling.
pub(super) fn disable_scale_scroll(scale: &Scale) {
    fn strip_scroll(widget: &Widget) {
        let controllers = widget.observe_controllers();
        let count = controllers.n_items();
        for i in 0..count {
            if let Some(obj) = controllers.item(i) {
                if let Ok(scroll_ctrl) = obj.downcast::<gtk4::EventControllerScroll>() {
                    scroll_ctrl.set_propagation_phase(gtk4::PropagationPhase::None);
                }
            }
        }
        let mut child = widget.first_child();
        while let Some(c) = child {
            let next = c.next_sibling();
            strip_scroll(&c);
            child = next;
        }
    }
    strip_scroll(scale.upcast_ref());
}

pub fn build(ctx: &crate::module_api::ModuleContext) -> crate::module_api::ModuleHandle {
    let ui = std::rc::Rc::new(build_system_ui(
        ctx.close_drawer.clone(),
        ctx.reload_theme.clone(),
        ctx.apply_tabs.clone(),
        ctx,
    ));
    let ui_show = ui.clone();
    let ui_hide = ui.clone();
    crate::module_api::ModuleHandle {
        widget: ui.list_view.clone().upcast(),
        detail_pane: Some(ui.detail_view.clone().upcast()),
        on_show: Some(std::rc::Rc::new(move || ui_show.open_panel())),
        on_hide: Some(std::rc::Rc::new(move || ui_hide.close_panel())),
    }
}
