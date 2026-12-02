//! Entry point and main layer-shell window for Lily Dashboard.
//!
//! Sets up the left-edge slide-out drawer, dynamic pointer input region (click-through
//! when closed), live CSS reloading from `~/.config/theme-switch/current.conf`,
//! lazy/stateless tab lifecycle management, sidebar footer widgets, and top-bar
//! quick capture/color-picker actions.

#![allow(deprecated)]

mod audio_ctl;
mod config;
mod layout;
mod media_popout;
mod module_api;
mod module_loader;
mod modules_gen;
mod notifications;
mod osd;
mod polkit;
mod session;
mod shaders;
mod sounds;
mod stickies;
mod switcher;
mod themes;
mod tray;
mod weather;

use gtk4::cairo::{RectangleInt, Region};
use gtk4::prelude::*;
use gtk4::{
    gdk, glib, Application, ApplicationWindow, Box, Button, CssProvider, EventControllerKey,
    EventControllerMotion, GestureClick, Label, Orientation, Overflow, Stack,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

const APP_ID: &str = "com.lily.dashboard";
const BASE_DASH_WIDTH: i32 = 400;
const EXTENDED_PANE_WIDTH: i32 = 400;
const TOTAL_DASH_WIDTH: i32 = BASE_DASH_WIDTH + EXTENDED_PANE_WIDTH;
const TRIGGER_WIDTH: i32 = 56;

#[derive(Clone)]
struct DashHandle {
    toggle: Rc<dyn Fn()>,
    set_open: Rc<dyn Fn(bool)>,
    switch_tab: Rc<dyn Fn(&str)>,
    active_tab: Rc<dyn Fn() -> Option<String>>,
    set_shell: Rc<dyn Fn(&str) -> Result<String, String>>,
    is_open: Rc<Cell<bool>>,
    reload_theme: Rc<dyn Fn()>,
}

fn main() {
    module_api::configure_allocator();

    // Let Hyprland's native GPU layer_rule blur handle our surfaces instead of
    // GTK 4.24's ext-background-effect-v1 / CSS backdrop-filter (which lags during slide).
    let disable_iface = "ext_background_effect_manager_v1";
    let new_val = match std::env::var("GDK_WAYLAND_DISABLE") {
        Ok(existing) if !existing.is_empty() => {
            if existing.split(',').any(|s| s.trim() == disable_iface) {
                existing
            } else {
                format!("{},{}", existing, disable_iface)
            }
        }
        _ => disable_iface.to_string(),
    };
    #[allow(unused_unsafe)]
    unsafe {
        std::env::set_var("GDK_WAYLAND_DISABLE", new_val);
        // Default to GTK's GL renderer when unset: GTK 4.24's Vulkan swapchain can cap
        // gtk4-layer-shell surfaces to 60 Hz on NVIDIA+Wayland and copies GL FBOs across
        // Vulkan; `gl` unlocks native monitor refresh (e.g. 144 Hz) and shares GL directly.
        if std::env::var_os("GSK_RENDERER").is_none() {
            std::env::set_var("GSK_RENDERER", "gl");
        }
        // Skip GTK4 Vulkan ICD / Mesa LLVM probing when using the GL renderer.
        let renderer = std::env::var("GSK_RENDERER").unwrap_or_default();
        if !renderer.eq_ignore_ascii_case("vulkan") {
            let gdk_disable = match std::env::var("GDK_DISABLE") {
                Ok(existing) if !existing.is_empty() => {
                    if existing.split(',').any(|s| s.trim() == "vulkan") {
                        existing
                    } else {
                        format!("{},vulkan", existing)
                    }
                }
                _ => "vulkan".to_string(),
            };
            std::env::set_var("GDK_DISABLE", gdk_disable);
        }
    }

    let app = Application::builder()
        .application_id(APP_ID)
        .flags(gtk4::gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    let reload_theme_slot: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
    let reload_theme_startup = reload_theme_slot.clone();
    app.connect_startup(move |_| {
        config::ensure_bundled_fonts();
        config::ensure_builtin_styles();
        sounds::reload_active_pack();
        module_api::register_sound_player(sounds::play_by_name);
        module_api::register_event_pulse_hook(shaders::trigger_event_pulse);
        let reload_cb = init_theme();
        *reload_theme_startup.borrow_mut() = Some(reload_cb);
    });
    app.connect_shutdown(|_| {
        switcher::shutdown();
        audio_ctl::shutdown();
        polkit::shutdown();
        notifications::shutdown();
        OVERLAY_HANDLES_GLOBAL.with(|slot| slot.borrow_mut().clear());
        if let Some(hook) = SHUTDOWN_HOOK_GLOBAL.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
        for m in modules_gen::all_modules() {
            if let Some(shut) = m.shutdown {
                shut();
            }
        }
    });

    // Store the dashboard handle so re-running `lily-dashboard` (or `lily-dashboard --tab clipboard`)
    // controls the already-running instance over D-Bus instead of spawning a second window!
    let existing_handle: Rc<RefCell<Option<DashHandle>>> = Rc::new(RefCell::new(None));
    let ensure_initialized: Rc<dyn Fn(&Application) -> DashHandle> = {
        let handle_slot = existing_handle.clone();
        let reload_theme_act = reload_theme_slot.clone();
        Rc::new(move |app: &Application| {
            if let Some(h) = handle_slot.borrow().as_ref() {
                return h.clone();
            }

            // Apply saved Hyprland live overrides on startup if the user opted in
            let startup_cfg = config::get();
            if startup_cfg.hyprland.apply_on_startup {
                config::apply_hyprland_settings(&startup_cfg.hyprland);
            } else if startup_cfg.hyprland.active_border_mode != "config" {
                config::apply_hyprland_border_config(&startup_cfg.hyprland);
            }

            session::init_session_tracker();
            for m in modules_gen::all_modules() {
                if let Some(init_fn) = m.init {
                    init_fn();
                }
            }
            let media_handle = media_popout::init_media_popout(app);
            let stickies_handle = stickies::init_stickies(app);
            audio_ctl::init();
            switcher::init(app);
            polkit::init(app);
            notifications::init(app);

            let reload_theme = reload_theme_act
                .borrow()
                .clone()
                .unwrap_or_else(|| Rc::new(|| {}));
            let h = build_ui(app, media_handle, stickies_handle, reload_theme);
            *handle_slot.borrow_mut() = Some(h.clone());
            h
        })
    };

    {
        let ensure_a = ensure_initialized.clone();
        let slot_a = existing_handle.clone();
        app.connect_activate(move |app| {
            let was_running = slot_a.borrow().is_some();
            let h = ensure_a(app);
            if was_running {
                (h.toggle)();
            }
        });
    }

    {
        let ensure_c = ensure_initialized.clone();
        let slot_c = existing_handle.clone();
        let osd_slot: Rc<RefCell<Option<osd::OsdHandle>>> = Rc::new(RefCell::new(None));
        let osd_slot_c = osd_slot.clone();
        app.connect_command_line(move |app, cmdline| {
            let args: Vec<String> = cmdline
                .arguments()
                .into_iter()
                .skip(1)
                .map(|s| s.to_string_lossy().to_string())
                .collect();

            if args.iter().any(|a| a == "--help" || a == "-h") {
                println!(
                    "lily-dashboard — Wayland slide-out sidebar for Hyprland\n\n\
                     USAGE:\n  lily-dashboard [OPTIONS]\n\n\
                     OPTIONS:\n\
                       --toggle             Toggle dashboard open/closed (default when already running)\n\
                       --open               Open the dashboard drawer\n\
                       --close              Close the dashboard drawer\n\
                       --tab <id>           Open directly to a tab (or toggle closed if already on it)\n\
                                            IDs: run, favs, clipboard, plans, calendar, timers,\n\
                                                 music, drive, passwords, locker, system\n\
                       --shell <id|default> Switch active `@dash-kind: shell` override (or restore default)\n\
                       --theme <key>        Apply a theme globally by key or name\n\
                       --dash-only          With --theme, apply to Lily Dashboard only\n\
                       --osd <kind> [value] Show volume, brightness, mic, or capslock status\n\
                       --notifications      Toggle the Notification Center\n\
                       --dnd                Toggle Do Not Disturb\n\
                       --switcher [dir]     Open/cycle the Alt+Tab window switcher (next, prev, close)\n\
                       --switcher-prev      Cycle backward in the Alt+Tab window switcher\n\
                       -h, --help           Show this help"
                );
                return 0.into();
            }

            match osd::OsdRequest::from_args(&args) {
                Ok(Some(request)) => {
                    osd::show(app, &osd_slot_c, request);
                    return 0.into();
                }
                Ok(None) => {}
                Err(error) => {
                    eprintln!("lily-dashboard: {}", error);
                    return 2.into();
                }
            }

            let was_running = slot_c.borrow().is_some();
            let h = ensure_c(app);

            let mut target_tab: Option<String> = None;
            let mut target_shell: Option<String> = None;
            let mut target_theme: Option<String> = None;
            let mut dash_only = false;
            let mut want_open = false;
            let mut want_close = false;
            let mut want_toggle = false;
            let mut want_notifications = false;
            let mut want_dnd = false;
            let mut switcher_action: Option<switcher::SwitcherAction> = None;

            let mut i = 0;
            while i < args.len() {
                match args[i].as_str() {
                    "--tab" | "-t" => {
                        if let Some(v) = args.get(i + 1) {
                            target_tab = Some(v.to_lowercase());
                            i += 1;
                        }
                    }
                    "--shell" => {
                        if let Some(v) = args.get(i + 1) {
                            target_shell = Some(v.clone());
                            i += 1;
                        }
                    }
                    "--theme" => {
                        if let Some(v) = args.get(i + 1) {
                            target_theme = Some(v.clone());
                            i += 1;
                        }
                    }
                    "--dash-only" => dash_only = true,
                    "--open" => want_open = true,
                    "--close" => want_close = true,
                    "--toggle" => want_toggle = true,
                    "--notifications" => want_notifications = true,
                    "--dnd" => want_dnd = true,
                    "--switcher" => {
                        let sub = args.get(i + 1).map(|s| s.as_str());
                        switcher_action = Some(match sub {
                            Some("prev") => {
                                i += 1;
                                switcher::SwitcherAction::Prev
                            }
                            Some("close") => {
                                i += 1;
                                switcher::SwitcherAction::Close
                            }
                            Some("next") => {
                                i += 1;
                                switcher::SwitcherAction::Next
                            }
                            _ => switcher::SwitcherAction::Next,
                        });
                    }
                    "--switcher-prev" => {
                        switcher_action = Some(switcher::SwitcherAction::Prev);
                    }
                    _ => {}
                }
                i += 1;
            }

            if let Some(action) = switcher_action {
                switcher::trigger(app, action);
                return 0.into();
            }

            if want_dnd {
                match config::get().tools.notification_daemon.as_str() {
                    "native" => {
                        let _ = notifications::toggle_dnd();
                    }
                    "swaync" => {
                        let _ = std::process::Command::new("swaync-client")
                            .args(["-d", "-sw"])
                            .spawn();
                    }
                    "dunst" => {
                        let _ = std::process::Command::new("dunstctl")
                            .args(["set-paused", "toggle"])
                            .spawn();
                    }
                    "mako" => {
                        let _ = std::process::Command::new("makoctl")
                            .args(["mode", "-t", "do-not-disturb"])
                            .spawn();
                    }
                    _ => {}
                }
                if !want_notifications
                    && target_tab.is_none()
                    && target_shell.is_none()
                    && target_theme.is_none()
                    && !want_open
                    && !want_close
                    && !want_toggle
                {
                    return 0.into();
                }
            }

            if want_notifications {
                match config::get().tools.notification_daemon.as_str() {
                    "native" => notifications::toggle_center(),
                    "swaync" => {
                        let _ = std::process::Command::new("swaync-client")
                            .args(["-t", "-sw"])
                            .spawn();
                    }
                    "dunst" => {
                        let _ = std::process::Command::new("dunstctl")
                            .arg("history-pop")
                            .spawn();
                    }
                    "mako" => {
                        let _ = std::process::Command::new("makoctl")
                            .arg("restore")
                            .spawn();
                    }
                    _ => {}
                }
                return 0.into();
            }

            if let Some(shell_id) = target_shell {
                if let Err(err) = (h.set_shell)(&shell_id) {
                    eprintln!("lily-dashboard: {}", err);
                    return 2.into();
                }
                if target_tab.is_none() && !want_open && !want_close && !want_toggle {
                    return 0.into();
                }
            }

            if let Some(t_query) = target_theme {
                let q = t_query.to_lowercase();
                if let Some(def) = themes::list_all_themes()
                    .into_iter()
                    .find(|t| t.key.to_lowercase() == q || t.name.to_lowercase() == q)
                {
                    if dash_only {
                        themes::apply_dash_only(&def);
                        (h.reload_theme)();
                    } else {
                        let rel = h.reload_theme.clone();
                        let (tx, rx) = std::sync::mpsc::channel::<()>();
                        std::thread::spawn(move || {
                            let _ = themes::apply_global(&def);
                            let _ = tx.send(());
                        });
                        glib::timeout_add_local(Duration::from_millis(80), move || {
                            if rx.try_recv().is_ok() {
                                rel();
                                glib::ControlFlow::Break
                            } else {
                                glib::ControlFlow::Continue
                            }
                        });
                    }
                }
                return 0.into();
            }

            if let Some(tab) = target_tab {
                let norm = match tab.as_str() {
                    "favorites" => "favs",
                    other => other,
                };
                let already_open = h.is_open.get();
                let cur_tab = (h.active_tab)();
                if already_open && cur_tab.as_deref() == Some(norm) {
                    (h.set_open)(false);
                } else {
                    (h.switch_tab)(norm);
                    if !already_open {
                        (h.set_open)(true);
                    }
                }
                return 0.into();
            }

            if want_open {
                if !h.is_open.get() {
                    (h.set_open)(true);
                }
            } else if want_close {
                if h.is_open.get() {
                    (h.set_open)(false);
                }
            } else if want_toggle || was_running {
                (h.toggle)();
            }

            0.into()
        });
    }

    app.run();
}

/// Scopes top-level CSS rules from a homemade `.css` theme under `scope_prefix` (e.g.
/// `.css-scope-cyber-scanner`) so its button in Settings -> CSS STYLE renders a live preview
/// of itself even while another CSS style is active.
fn scope_css_for_preview(scope_prefix: &str, raw_css: &str) -> String {
    // Strip /* ... */ block comments first
    let mut cleaned = String::with_capacity(raw_css.len());
    let bytes = raw_css.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            cleaned.push(bytes[i] as char);
            i += 1;
        }
    }

    let mut out = String::new();
    let mut rest = cleaned.as_str();
    while let Some(open_idx) = rest.find('{') {
        let header = rest[..open_idx].trim();
        let after_open = &rest[open_idx + 1..];
        // Find matching closing brace (handles nested @keyframes blocks cleanly)
        let mut depth = 1usize;
        let mut close_idx = None;
        for (idx, ch) in after_open.char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close_idx = Some(idx);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(c_idx) = close_idx else {
            break;
        };
        let body = &after_open[..c_idx];
        rest = &after_open[c_idx + 1..];

        // Skip @define-color lines that may precede the selector
        let sel_header = header.rsplit(';').next().unwrap_or(header).trim();
        if sel_header.is_empty() {
            continue;
        }
        if sel_header.starts_with("@keyframes") {
            out.push_str(&format!("{} {{{}}}\n", sel_header, body));
            continue;
        }
        if sel_header.starts_with('@') {
            continue;
        }
        // Only keep rules that can actually style the preview Button (`button`, `.plan-fmt-btn`, `label`),
        // skipping heavy container/control rules (`stack`, `viewport`, `entry`, `scale`, etc.) so custom
        // theme previews don't bloat global selector matching.
        let scoped: Vec<String> = sel_header
            .split(',')
            .map(|s| s.trim())
            .filter(|s| {
                !s.is_empty()
                    && (s.contains("plan-fmt-btn")
                        || s.starts_with("button")
                        || s.starts_with("label"))
            })
            .map(|s| format!("{} {}", scope_prefix, s))
            .collect();
        if !scoped.is_empty() {
            // Strip `infinite` from preview button animations so inactive theme cards in Settings
            // never keep ticking infinite shadow/gradient @keyframes in the background!
            let safe_body: String = body
                .split(';')
                .map(|decl| {
                    let d = decl.trim();
                    if d.starts_with("animation") && d.contains("infinite") {
                        ""
                    } else {
                        decl
                    }
                })
                .filter(|s| !s.trim().is_empty())
                .collect::<Vec<_>>()
                .join(";");
            out.push_str(&format!("{} {{{};}}\n", scoped.join(", "), safe_body));
        }
    }
    out
}

fn init_theme() -> Rc<dyn Fn()> {
    let display = gdk::Display::default().expect("Could not connect to a display.");
    let provider = CssProvider::new();
    gtk4::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk4::STYLE_PROVIDER_PRIORITY_USER + 1,
    );

    // Separate provider above base dashboard CSS so our hairline scrollbars
    // beat ~/.config/gtk-4.0/gtk.css without interfering with dynamic_offset_provider
    let scrollbar_provider = CssProvider::new();
    gtk4::style_context_add_provider_for_display(
        &display,
        &scrollbar_provider,
        gtk4::STYLE_PROVIDER_PRIORITY_USER + 2,
    );

    // User-editable CSS style theme provider (`~/.config/lily-dashboard/styles/<name>/<name>.css`)
    let user_css_provider = CssProvider::new();
    gtk4::style_context_add_provider_for_display(
        &display,
        &user_css_provider,
        gtk4::STYLE_PROVIDER_PRIORITY_USER + 3,
    );

    // Structural performance guard provider above user CSS:
    // 1. Keeps internal non-scrolling layout-clamp wrappers (`sidebar_clamp`, `stack_clamp`)
    //    transparent so `viewport` rules in user CSS don't render 2× redundant full-screen shaders.
    // 2. Freezes animations & transitions inside `.dash-hibernated` while the drawer is closed
    //    offscreen so infinite `@keyframes` cost 0% GPU/CPU when closed.
    // 3. Strips offscreen gradients/shadows/animations on `.lily-offscreen` rows (>320px outside
    //    scroll viewports) without changing widget dimensions or scroll height.
    let perf_guard_provider = CssProvider::new();
    perf_guard_provider.load_from_string(
        r#"
        scrolledwindow.internal-layout-clamp,
        scrolledwindow.internal-layout-clamp > viewport {
            background: none;
            background-color: transparent;
            background-image: none;
            border: none;
            box-shadow: none;
        }
        .dash-hibernated,
        .dash-hibernated * {
            animation: none;
            transition: none;
        }
        .lily-offscreen,
        .lily-offscreen * {
            background-image: none;
            box-shadow: none;
            text-shadow: none;
            animation: none;
            transition: none;
        }
        "#,
    );
    gtk4::style_context_add_provider_for_display(
        &display,
        &perf_guard_provider,
        gtk4::STYLE_PROVIDER_PRIORITY_USER + 4,
    );

    let update_css: Rc<dyn Fn()> = {
        let provider = provider.clone();
        let scrollbar_provider = scrollbar_provider.clone();
        let user_css_provider = user_css_provider.clone();
        Rc::new(move || {
            let cfg = config::get();
            let map = config::resolve_theme_colors(&cfg);

            macro_rules! get_c {
                ($k:expr, $fallback:expr) => {
                    map.get($k).map(|s| s.as_str()).unwrap_or($fallback)
                };
            }

            // Map the generic theme variables to the dashboard's semantic roles
            let bg_main = get_c!("bg_main", "1c161e");
            let bg_pill = get_c!("bg_pill", get_c!("bg_dark", "2a202d"));
            let bg_recessed = get_c!("bg_recessed", get_c!("bg_dark", "141016"));
            let bg_contrast = get_c!("bg_contrast", get_c!("bg_dark", "110d13"));

            let is_light_bg = {
                let clean = bg_main.trim_start_matches('#');
                if clean.len() >= 6 {
                    let r = u8::from_str_radix(&clean[0..2], 16).unwrap_or(28) as f64;
                    let g = u8::from_str_radix(&clean[2..4], 16).unwrap_or(22) as f64;
                    let b = u8::from_str_radix(&clean[4..6], 16).unwrap_or(30) as f64;
                    (0.299 * r + 0.587 * g + 0.114 * b) > 140.0
                } else {
                    false
                }
            };
            if let Some(settings) = gtk4::Settings::default() {
                settings.set_gtk_application_prefer_dark_theme(!is_light_bg);
            }

            let fg_main = get_c!("fg_main", "fee4ff");
            let fg_muted = get_c!("fg_muted", get_c!("fg_dim", "a884a6"));

            let accent1 = get_c!("accent", get_c!("accent1", "e975ca"));
            let accent2 = get_c!("magenta", get_c!("accent2", "ffc2ff"));
            let selection = get_c!("selection", get_c!("accent1", "bf40a1"));

            let hex_to_rgba = |hex: &str, alpha: f32| -> String {
                let clean = hex.trim_start_matches('#');
                if clean.len() >= 6 {
                    if let (Ok(r), Ok(g), Ok(b)) = (
                        u8::from_str_radix(&clean[0..2], 16),
                        u8::from_str_radix(&clean[2..4], 16),
                        u8::from_str_radix(&clean[4..6], 16),
                    ) {
                        return format!("rgba({}, {}, {}, {:.2})", r, g, b, alpha);
                    }
                }
                format!("rgba(128, 128, 128, {:.2})", alpha)
            };
            let blend_hex_rgba =
                |base_hex: &str, tint_hex: &str, tint_weight: f32, alpha: f32| -> String {
                    let parse_rgb = |h: &str| -> (f32, f32, f32) {
                        let c = h.trim_start_matches('#');
                        if c.len() >= 6 {
                            if let (Ok(r), Ok(g), Ok(b)) = (
                                u8::from_str_radix(&c[0..2], 16),
                                u8::from_str_radix(&c[2..4], 16),
                                u8::from_str_radix(&c[4..6], 16),
                            ) {
                                return (r as f32, g as f32, b as f32);
                            }
                        }
                        (28.0, 22.0, 30.0)
                    };
                    let (br, bg, bb) = parse_rgb(base_hex);
                    let (tr, tg, tb) = parse_rgb(tint_hex);
                    let w = tint_weight.clamp(0.0, 1.0);
                    let r = (br * (1.0 - w) + tr * w).round().clamp(0.0, 255.0) as u8;
                    let g = (bg * (1.0 - w) + tg * w).round().clamp(0.0, 255.0) as u8;
                    let b = (bb * (1.0 - w) + tb * w).round().clamp(0.0, 255.0) as u8;
                    format!("rgba({}, {}, {}, {:.2})", r, g, b, alpha)
                };

            let glass_a = cfg.hyprland.glass_opacity.clamp(0.30, 1.0) as f32;
            let sticky_tint_0 = blend_hex_rgba(bg_main, "e975ca", 0.14, glass_a);
            let sticky_tint_1 = blend_hex_rgba(bg_main, "f9e2af", 0.22, glass_a);
            let sticky_tint_2 = blend_hex_rgba(bg_main, "89b4fa", 0.22, glass_a);
            let sticky_tint_3 = blend_hex_rgba(bg_main, "a6e3a1", 0.22, glass_a);
            let sticky_tint_4 = blend_hex_rgba(bg_main, "cba6f7", 0.22, glass_a);
            let recessed_a = (glass_a + 0.07).min(1.0);
            let bg_main_glass = hex_to_rgba(bg_main, glass_a);
            let bg_recessed_glass = hex_to_rgba(bg_recessed, recessed_a);
            let bg_pill_glass = hex_to_rgba(bg_pill, recessed_a);
            let accent1_15 = hex_to_rgba(accent1, 0.15);
            let accent1_24 = hex_to_rgba(accent1, 0.24);
            let accent1_35 = hex_to_rgba(accent1, 0.35);
            let accent1_38 = hex_to_rgba(accent1, 0.38);
            let accent1_55 = hex_to_rgba(accent1, 0.55);
            let accent2_28 = hex_to_rgba(accent2, 0.28);
            let accent2_70 = hex_to_rgba(accent2, 0.70);
            let fg_main_04 = hex_to_rgba(fg_main, 0.04);
            let fg_main_06 = hex_to_rgba(fg_main, 0.06);
            let fg_main_08 = hex_to_rgba(fg_main, 0.08);
            let fg_main_15 = hex_to_rgba(fg_main, 0.15);
            let bg_contrast_65 = hex_to_rgba(bg_contrast, 0.65);
            let bg_contrast_88 = hex_to_rgba(bg_contrast, 0.88);

            // Mathematically normalized corner rounding (t in [0.0, 1.0]):
            // 1.0 = exact current max radii (matching Hyprland's max rounding proportionally)
            // 0.0 = 0px sharp corners everywhere
            let r_scale = cfg.hyprland.rounding_scale.clamp(0.0, 1.0);
            let sr = |max_px: f64| -> i32 { (max_px * r_scale).round() as i32 };
            let r_outer = sr(16.0);
            let r_lg = sr(12.0);
            let r_md = sr(10.0);
            let r_sm = sr(9.0);
            let r_xs = sr(8.0);
            let r_xxs = sr(7.0);
            let r_bar = sr(6.0);
            let r_chk = sr(5.0);
            let r_sliv = sr(4.0);

            let ui_font = if cfg.ui_font.trim().is_empty() {
                "Josefin Sans".to_string()
            } else {
                cfg.ui_font.trim().replace('\'', "")
            };
            let mono_font = if cfg.mono_font.trim().is_empty() {
                "MesloLGL Nerd Font".to_string()
            } else {
                cfg.mono_font.trim().replace('\'', "")
            };

            let metrics = current_dash_metrics(&cfg);
            let fs_scale = (cfg.font_scale.clamp(0.75, 1.35) * metrics.ui_scale).clamp(0.72, 1.35);
            let sf = |base: f64| -> i32 { (base * fs_scale).round().max(8.0) as i32 };
            let fs_11 = sf(11.0);
            let fs_12 = sf(12.0);
            let fs_13 = sf(13.0);
            let fs_14 = sf(14.0);
            let fs_15 = sf(15.0);
            let fs_16 = sf(16.0);
            let fs_19 = sf(19.0);

            let sp = |px: f64| -> i32 { (px * metrics.ui_scale).round().max(1.0) as i32 };
            let pad_nav_v = sp(6.0);
            let pad_nav_h = sp(10.0);
            let pad_fav_v = sp(6.0);
            let pad_fav_h = sp(8.0);
            let pad_row_v = sp(6.0);
            let pad_row_h = sp(10.0);
            let pad_pwr_v = sp(5.0);
            let pwr_min_h = sp(28.0).max(20);

            let is_right = cfg.layout.side == "right";
            let anim_ms = cfg.layout.anim_duration_ms;
            let trig_h = metrics.trig_h;
            let dash_edge_css = if is_right {
                format!("border-right: none; border-top-left-radius: {r_outer}px; border-bottom-left-radius: {r_outer}px;")
            } else {
                format!("border-left: none; border-top-right-radius: {r_outer}px; border-bottom-right-radius: {r_outer}px;")
            };
            let trig_edge_css = if is_right {
                format!("border-right: none; border-top-left-radius: 100px; border-bottom-left-radius: 100px; min-height: {trig_h}px; transform: translateX(36px);")
            } else {
                format!("border-left: none; border-top-right-radius: 100px; border-bottom-right-radius: 100px; min-height: {trig_h}px; transform: translateX(-36px);")
            };
            let closed_tx = if is_right { "415px" } else { "-415px" };
            let panel_min_w = (metrics.panel_w - 2).max(300);
            let detail_min_w = metrics.detail_w;

            let sidebar_border_css = if is_right {
                format!("border-left: 1px solid #{accent1}; border-right: none;")
            } else {
                format!("border-right: 1px solid #{accent1}; border-left: none;")
            };
            let detail_border_css = if is_right {
                format!("border-right: 2px solid #{selection}; border-left: none;")
            } else {
                format!("border-left: 2px solid #{selection}; border-right: none;")
            };

            let css = format!(
                r#"
                window {{ background-color: transparent; }}
                button {{ background-image: none; text-shadow: none; -gtk-icon-shadow: none; }}
                .drawer-container {{ transform: translateX({closed_tx}); transition: transform {anim_ms}ms cubic-bezier(0.25, 0.8, 0.25, 1); }}
                .drawer-container.open {{ transform: translateX(0px); }}
                
                .dash-box {{ background-color: {bg_main_glass}; border: 2px solid #{accent1}; {dash_edge_css} min-width: {panel_min_w}px; }}
                .sidebar-column {{ background-color: {bg_recessed_glass}; {sidebar_border_css} }}
                
                .sidebar-nav-btn {{ background-color: transparent; border: none; border-radius: {r_md}px; padding: {pad_nav_v}px {pad_nav_h}px; margin: 1px 4px; box-shadow: none; transition: background-color 0.18s ease, color 0.18s ease; }}
                .sidebar-nav-btn:hover {{ background-color: {accent1_15}; }}
                .sidebar-nav-btn.selected {{ background-color: {fg_main_06}; }}
                .sidebar-nav-btn label {{ color: #{fg_muted}; font-family: '{ui_font}', sans-serif; font-size: {fs_15}px; font-weight: bold; }}
                .sidebar-nav-btn.selected label {{ color: #{fg_main}; }}
                .sidebar-nav-btn label.sidebar-tab-badge {{ color: #{accent2}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; font-weight: bold; }}
                .sidebar-stateful-pip {{ min-width: 6px; min-height: 6px; border-radius: 99px; margin-left: 2px; background-color: {fg_main_15}; border: 1px solid {fg_main_15}; opacity: 0.55; transition: background-color 0.18s ease, border-color 0.18s ease, opacity 0.18s ease; }}
                .sidebar-stateful-pip.loaded {{ background-color: #{accent2}; border-color: #{accent1}; opacity: 1.0; }}
                .sidebar-sep {{ background-color: {accent1_35}; min-height: 1px; margin: 4px 10px; }}
                .sidebar-folder-btn {{ background-color: transparent; border: none; border-radius: {r_md}px; padding: 5px 8px; margin: 2px 4px 1px 4px; box-shadow: none; transition: background-color 0.16s ease; }}
                .sidebar-folder-btn:hover {{ background-color: {accent1_15}; }}
                .sidebar-folder-btn label {{ color: #{accent2}; font-family: '{ui_font}', sans-serif; font-size: {fs_13}px; font-weight: bold; letter-spacing: 0.3px; }}
                .sidebar-folder-btn.has-active {{ background-color: {accent1_15}; }}
                .sidebar-folder-btn.has-active label {{ color: #{fg_main}; }}
                .sidebar-folder-children {{ margin-left: 9px; border-left: 1.5px solid {accent1_35}; padding-left: 2px; margin-bottom: 2px; }}
                .sidebar-folder-children .sidebar-nav-btn {{ padding: 5px 8px; margin: 1px 4px 1px 2px; }}
                .sidebar-folder-children .sidebar-nav-btn label {{ font-size: {fs_14}px; }}
                
                .fav-item-btn, .music-item-album, .music-item-playlist {{ background-color: transparent; border: none; border-radius: {r_lg}px; padding: {pad_fav_v}px {pad_fav_h}px; transition: background-color 0.15s ease; box-shadow: none; }}
                .fav-item-btn:hover, .music-item-album:hover, .music-item-playlist:hover {{ background-color: {accent1_15}; }}
                .fav-item-btn.pinned, .music-item-album.pinned, .music-item-playlist.pinned {{ background-color: #{selection}; border: none; }}
                
                .music-art-frame {{ background-color: transparent; border: none; border-radius: {r_xs}px; min-width: 36px; min-height: 36px; box-shadow: 0px 2px 5px rgba(0, 0, 0, 0.15); }}
                .music-kind-tab-song {{ background-color: #89b4fa; border-radius: 99px; min-width: 3px; min-height: 28px; }}
                .music-kind-tab-playlist {{ background-color: #fab387; border-radius: 99px; min-width: 3px; min-height: 28px; }}
                .music-kind-tab-album {{ background-color: #a6e3a1; border-radius: 99px; min-width: 3px; min-height: 28px; }}
                
                .fav-search {{ background-color: {bg_contrast_65}; border: 1px solid transparent; border-radius: {r_md}px; color: #{fg_main}; font-family: '{ui_font}', sans-serif; font-size: {fs_14}px; padding: 7px 12px; transition: background-color 0.16s ease, border-color 0.16s ease; }}
                .fav-search:focus {{ background-color: {bg_contrast_88}; border-color: {accent1_55}; }}
                
                .fav-group-header {{ color: #{accent2}; font-weight: bold; font-size: {fs_13}px; font-family: '{mono_font}', monospace; margin-left: 4px; letter-spacing: 1px; }}
                .fav-score-badge {{ color: #{accent2}; font-family: '{mono_font}', monospace; font-size: {fs_12}px; font-weight: bold; }}
                
                .plan-fmt-btn, .plan-close-btn {{ background-color: {fg_main_08}; border: 1px solid transparent; border-radius: {r_md}px; padding: 6px 11px; color: #{fg_main}; font-family: '{ui_font}', '{mono_font}', sans-serif; font-weight: bold; box-shadow: none; transition: background-color 0.16s ease, color 0.16s ease; }}
                .plan-fmt-btn label, .plan-close-btn label {{ color: #{fg_main}; font-family: '{ui_font}', '{mono_font}', sans-serif; font-size: {fs_14}px; font-weight: bold; }}
                .plan-fmt-btn:hover, .plan-close-btn:hover {{ background-color: {fg_main_15}; }}
                .plan-fmt-btn.active, .plan-close-btn.active {{ background-color: {accent1_24}; border-color: transparent; color: #{accent2}; }}
                .plan-fmt-btn.active label, .plan-close-btn.active label {{ color: #{accent2}; }}
                .plan-fmt-btn.active:hover, .plan-close-btn.active:hover {{ background-color: {accent1_38}; }}

                .primary-btn {{ background-color: {accent1_24}; border: 1px solid transparent; border-radius: {r_md}px; padding: 7px 14px; color: #{accent2}; font-family: '{ui_font}', '{mono_font}', sans-serif; font-weight: bold; box-shadow: none; transition: background-color 0.16s ease, color 0.16s ease; }}
                .primary-btn label {{ color: #{accent2}; font-family: '{ui_font}', '{mono_font}', sans-serif; font-size: {fs_14}px; font-weight: bold; }}
                .primary-btn:hover {{ background-color: {accent1_38}; color: #{fg_main}; }}
                .primary-btn:hover label {{ color: #{fg_main}; }}
                .primary-btn.active {{ background-color: rgba(243, 139, 168, 0.22); color: #f38ba8; }}
                .primary-btn.active label {{ color: #f38ba8; }}
                .primary-btn.active:hover {{ background-color: rgba(243, 139, 168, 0.34); }}
                
                .session-restore-btn {{ background-color: {fg_main_08}; border: 1px solid transparent; border-radius: {r_md}px; padding: 7px 6px; margin: 4px 8px; box-shadow: none; transition: background-color 0.16s ease; }}
                .session-restore-btn:hover {{ background-color: {fg_main_15}; }}
                .session-restore-lbl {{ color: #{accent2}; font-size: {fs_12}px; font-weight: bold; }}

                .power-btn {{ background-color: {fg_main_08}; border: 1px solid transparent; border-radius: {r_md}px; padding: {pad_pwr_v}px 1px; min-width: 0; min-height: {pwr_min_h}px; box-shadow: none; transition: background-color 0.16s ease; }}
                .power-btn:hover {{ background-color: {fg_main_15}; }}
                .power-btn-lbl {{ color: #{accent2}; font-family: '{mono_font}', '{ui_font}', sans-serif; font-size: {fs_14}px; font-weight: bold; }}
                .power-btn.active {{ background-color: {accent1_24}; }}
                .power-btn.active:hover {{ background-color: {accent1_38}; }}
                .power-btn.armed {{ background-color: rgba(243, 139, 168, 0.24); border-color: transparent; }}
                .power-btn.armed .power-btn-lbl {{ color: #f38ba8; font-family: '{ui_font}', sans-serif; font-size: {fs_11}px; }}

                .sidebar-footer-btn {{ background-color: transparent; border: none; border-radius: {r_bar}px; padding: 2px 3px; margin: 0px; min-height: 0px; min-width: 0px; box-shadow: none; transition: background-color 0.15s ease; }}
                .sidebar-footer-btn:hover {{ background-color: {accent1_15}; }}
                .sidebar-weather-lbl {{ color: #{accent2}; font-family: '{ui_font}', '{mono_font}', sans-serif; font-size: {fs_13}px; font-weight: bold; }}
                .sidebar-clock-lbl {{ color: #{fg_main}; font-family: '{mono_font}', '{ui_font}', sans-serif; font-size: {fs_12}px; font-weight: bold; }}
                .sidebar-reload-lbl {{ color: #{fg_main}; font-family: '{ui_font}', sans-serif; font-size: {fs_11}px; font-weight: bold; }}
                .reload-morph-btn {{ border: 1px solid transparent; transition: background-color 0.22s ease, border-color 0.22s ease, border-radius 0.22s ease, padding 0.22s ease, min-height 0.22s ease; }}
                .reload-morph-btn.reloading {{ background-color: {bg_contrast_65}; border: 1px solid {accent1_35}; border-radius: {r_md}px; padding: 0px; min-height: 22px; }}
                .reload-morph-btn.reloading:hover {{ background-color: {bg_contrast_65}; }}
                .reload-morph-btn.reload-done {{ border-color: #{accent2}; }}
                .reload-morph-btn.reload-failed {{ background-color: rgba(243, 139, 168, 0.22); border: 1px solid rgba(243, 139, 168, 0.55); border-radius: {r_md}px; padding: 0px; min-height: 22px; }}
                .reload-morph-btn.reload-failed:hover {{ background-color: rgba(243, 139, 168, 0.22); }}
                .reload-morph-overlay {{ border-radius: {r_md}px; }}
                progressbar.reload-progress-bar {{ opacity: 0.0; min-height: 0px; min-width: 0px; transition: opacity 0.22s ease; }}
                progressbar.reload-progress-bar > trough {{ min-height: 0px; min-width: 0px; background-color: transparent; border: none; padding: 0px; }}
                progressbar.reload-progress-bar > trough > progress {{ min-height: 0px; min-width: 0px; background-color: transparent; border: none; padding: 0px; }}
                .reload-morph-btn.reloading progressbar.reload-progress-bar,
                .reload-morph-btn.reload-failed progressbar.reload-progress-bar {{ opacity: 1.0; min-height: 22px; }}
                .reload-morph-btn.reloading progressbar.reload-progress-bar > trough,
                .reload-morph-btn.reload-failed progressbar.reload-progress-bar > trough {{ background-color: transparent; border: none; border-radius: {r_md}px; min-height: 22px; padding: 0px; }}
                .reload-morph-btn.reloading progressbar.reload-progress-bar > trough > progress {{ background-image: linear-gradient(90deg, {accent1_38}, {accent1_55}); background-color: {accent1_55}; border: none; border-radius: {r_md}px; min-height: 22px; }}
                .reload-morph-btn.reload-done progressbar.reload-progress-bar > trough > progress {{ background-image: linear-gradient(90deg, {accent1_55}, #{accent2}); background-color: #{accent2}; }}
                .reload-morph-btn.reload-failed progressbar.reload-progress-bar > trough > progress {{ background-image: none; background-color: rgba(243, 139, 168, 0.38); border: none; border-radius: {r_md}px; min-height: 22px; }}
                .reload-morph-btn.reloading .sidebar-reload-lbl {{ font-family: '{mono_font}', '{ui_font}', sans-serif; font-size: {fs_11}px; padding: 0px 6px; color: #{fg_main}; text-shadow: 0px 1px 2px rgba(0, 0, 0, 0.45); }}
                .reload-morph-btn.reload-failed .sidebar-reload-lbl {{ color: #f38ba8; padding: 0px 6px; }}

                .sidebar-status-lbl {{ color: #{fg_muted}; font-family: '{mono_font}', '{ui_font}', sans-serif; font-size: {fs_11}px; font-weight: bold; }}
                .sidebar-status-lbl.bat-low {{ color: #f38ba8; }}
                .notif-unread .sidebar-status-lbl {{ color: #{accent2}; }}

                .ws-top-bar {{ background-color: {bg_recessed_glass}; border-bottom: 1px solid {accent1_35}; padding: 6px 10px; }}
                .ws-pill-btn {{ background-color: {fg_main_08}; border: 1px solid transparent; border-radius: {r_md}px; padding: 2px 9px; min-width: 24px; min-height: 22px; box-shadow: none; transition: all 0.15s ease; }}
                .ws-pill-btn label {{ color: #{fg_muted}; font-family: '{mono_font}', sans-serif; font-size: {fs_12}px; font-weight: bold; }}
                .ws-pill-btn:hover {{ background-color: {fg_main_15}; }}
                .ws-pill-btn.active {{ background-color: {accent1_24}; border-color: transparent; }}
                .ws-pill-btn.active label {{ color: #{accent2}; }}
                .ws-preview-map {{ border-radius: {r_xs}px; }}
                .top-tool-btn {{ background-color: {fg_main_08}; border: 1px solid transparent; border-radius: {r_sm}px; padding: 2px 7px; min-width: 24px; min-height: 22px; box-shadow: none; transition: background-color 0.15s ease; }}
                .top-tool-btn label {{ color: #{accent2}; font-family: '{mono_font}', sans-serif; font-size: {fs_13}px; }}
                .top-tool-btn:hover {{ background-color: {fg_main_15}; }}
                .kbd-pill {{ background-color: {fg_main_08}; border-radius: {r_xxs}px; padding: 3px 8px; color: #{accent2}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; font-weight: bold; }}
                .vim-mode-pill {{ background-color: {accent1_24}; border: 1px solid {accent1_55}; border-radius: {r_sm}px; padding: 2px 7px; color: #{accent2}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; font-weight: bold; }}
                .vim-mode-pill.insert {{ background-color: #{selection}; border-color: #{accent2}; color: #{fg_main}; }}
                .vim-enabled button:focus,
                .vim-enabled .fav-item-btn:focus,
                .vim-enabled .sidebar-nav-btn:focus,
                .vim-enabled .sidebar-folder-btn:focus,
                .vim-enabled .plan-fmt-btn:focus,
                .vim-enabled .plan-close-btn:focus,
                .vim-enabled .primary-btn:focus,
                .vim-enabled .fav-hide-btn:focus,
                .vim-enabled .plan-delete-menu-btn:focus,
                .vim-enabled .power-btn:focus,
                .vim-enabled .session-restore-btn:focus,
                .vim-enabled .wall-tile-btn:focus {{
                    outline: 2px solid #{accent2};
                    outline-offset: -2px;
                    background-color: {accent1_24};
                }}

                .wall-tile-btn {{ background-color: {fg_main_08}; border: 1px solid transparent; border-radius: {r_md}px; padding: 4px; box-shadow: none; transition: all 0.15s ease; }}
                .wall-tile-btn:hover {{ background-color: {fg_main_15}; }}
                .wall-tile-btn.active {{ border: 2px solid #{accent2}; background-color: {accent1_24}; }}

                .tray-icon-btn {{ background-color: transparent; border: 1px solid transparent; border-radius: {r_xxs}px; padding: 2px; min-width: 22px; min-height: 22px; box-shadow: none; transition: background-color 0.15s ease; }}
                .tray-icon-btn:hover {{ background-color: {fg_main_15}; }}

                .media-edge-sliver {{ background-color: #{accent2}; border-radius: {r_sliv}px; opacity: 0.85; transition: all 0.18s ease; }}
                .media-edge-sliver.paused {{ background-color: #{accent1}; opacity: 0.55; }}
                .media-edge-sliver.active {{ opacity: 0.35; }}
                .media-popout-pill {{ background-color: {bg_main_glass}; border: 2px solid #{accent1}; border-radius: {r_outer}px; padding: 6px 12px; transition: background-color 0.15s ease; }}
                .media-popout-pill:hover {{ background-color: {bg_pill_glass}; }}
                .media-pill-lbl {{ color: #{fg_main}; font-family: '{ui_font}', sans-serif; font-size: {fs_13}px; font-weight: bold; }}
                .media-popout-card {{ background-color: {bg_main_glass}; border: 2px solid #{accent1}; border-radius: {r_outer}px; padding: 12px 14px; }}
                .media-popout-title {{ color: #{fg_main}; font-family: '{ui_font}', sans-serif; font-size: {fs_15}px; font-weight: bold; }}
                .media-art-box {{ background-color: #{bg_recessed}; border: 1px solid #{selection}; border-radius: {r_md}px; }}

                calendar.lily-calendar {{ background-color: #{bg_recessed}; border: 1px solid #{accent1}; border-radius: {r_lg}px; color: #{fg_main}; padding: 4px; font-family: '{ui_font}', sans-serif; font-size: {fs_13}px; }}
                calendar.lily-calendar > header {{ color: #{accent2}; font-weight: bold; border-bottom: 1px solid #{selection}; padding-bottom: 4px; }}
                calendar.lily-calendar > grid > label.day-name {{ color: #{fg_muted}; font-weight: bold; }}
                calendar.lily-calendar > grid > label.day-number {{ border-radius: {r_xs}px; padding: 3px; }}
                calendar.lily-calendar > grid > label.day-number:selected {{ background-color: #{accent2}; color: #{bg_contrast}; font-weight: bold; }}
                calendar.lily-calendar > grid > label.day-number.today {{ border: 1px solid #{accent1}; font-weight: bold; }}
                calendar.lily-calendar > grid > label.day-number.other-month {{ opacity: 0.35; }}
                
                label {{ color: #{fg_main}; font-family: '{ui_font}', '{mono_font}', sans-serif; font-size: {fs_16}px; }}
                entry {{ background-color: #{bg_recessed}; color: #{fg_main}; caret-color: #{accent2}; border: 1px solid {accent1_35}; border-radius: {r_sm}px; padding: 6px 10px; font-family: '{ui_font}', sans-serif; font-size: {fs_14}px; box-shadow: none; }}
                entry:focus-within {{ border-color: #{accent1}; outline: none; box-shadow: none; }}
                entry > text > placeholder {{ color: #{fg_muted}; }}
                
                .trigger-wrapper {{ min-width: 50px; min-height: {trig_h}px; }}
                .trigger-wrapper.edge-horizontal {{ min-width: 0px; min-height: 0px; }}
                .trigger-btn {{ background-color: #{bg_pill}; border: 2px solid #{accent1}; {trig_edge_css} min-width: 50px; padding: 0; transition-property: transform, background-color; transition-duration: 0.2s; transition-timing-function: cubic-bezier(0.25, 0.8, 0.25, 1); }}
                .trigger-btn.edge-left {{ border-left: none; border-right: 2px solid #{accent1}; border-top: 2px solid #{accent1}; border-bottom: 2px solid #{accent1}; border-radius: 0px 100px 100px 0px; min-width: 50px; min-height: {trig_h}px; transform: translateX(-36px); }}
                .trigger-btn.edge-right {{ border-right: none; border-left: 2px solid #{accent1}; border-top: 2px solid #{accent1}; border-bottom: 2px solid #{accent1}; border-radius: 100px 0px 0px 100px; min-width: 50px; min-height: {trig_h}px; transform: translateX(36px); }}
                .trigger-btn.edge-top {{ border-top: none; border-bottom: 2px solid #{accent1}; border-left: 2px solid #{accent1}; border-right: 2px solid #{accent1}; border-radius: 0px 0px 100px 100px; min-width: {trig_h}px; min-height: 50px; transform: translateY(-36px); }}
                .trigger-btn.edge-bottom {{ border-bottom: none; border-top: 2px solid #{accent1}; border-left: 2px solid #{accent1}; border-right: 2px solid #{accent1}; border-radius: 100px 100px 0px 0px; min-width: {trig_h}px; min-height: 50px; transform: translateY(36px); }}
                .trigger-btn.edge-floating {{ border: 2px solid #{accent1}; border-radius: 100px; min-width: 0px; min-height: 0px; transform: none; }}
                .trigger-btn.peeking, .trigger-btn.riding {{ background-color: #{selection}; transform: translateX(0px); }}
                .trigger-btn.edge-left.riding {{ background-color: #{selection}; transform: translateX(-38px); }}
                .trigger-btn.edge-right.riding {{ background-color: #{selection}; transform: translateX(38px); }}
                .trigger-btn.edge-top.riding {{ background-color: #{selection}; transform: translateY(-38px); }}
                .trigger-btn.edge-bottom.riding {{ background-color: #{selection}; transform: translateY(38px); }}
                .trigger-btn.edge-top.peeking,
                .trigger-btn.edge-bottom.peeking {{ transform: translateY(0px); }}

                .layout-drawer-stage {{ transition: transform {anim_ms}ms cubic-bezier(0.25, 0.8, 0.25, 1), opacity {anim_ms}ms ease; }}
                .layout-block {{ background-color: {bg_main_glass}; border: 2px solid #{accent1}; border-radius: {r_outer}px; }}
                .layout-block.slot-tab-list {{ background-color: {bg_recessed_glass}; padding: 2px 4px; }}
                .layout-block.slot-workspaces,
                .layout-block.slot-tray,
                .layout-block.slot-weather,
                .layout-block.slot-power-row,
                .layout-block.slot-reload {{ background-color: {bg_recessed_glass}; border-radius: {r_lg}px; padding: 3px 6px; }}
                .layout-block.slot-detail-pane {{ background-color: {bg_main_glass}; border: 2px solid #{selection}; border-radius: {r_outer}px; }}
                .layout-block.slot-workspaces .ws-top-bar {{ background-color: transparent; border-bottom: none; padding: 2px 4px; }}
                .layout-block.slot-detail-pane .plan-detail-pane {{ background-color: transparent; border: none; min-width: 0px; }}
                .layout-block.slot-power-row .power-btn {{ min-width: 24px; min-height: 24px; padding: 3px 4px; }}
                .layout-block.slot-reload .sidebar-footer-btn {{ padding: 4px 10px; }}
                .layout-block.slot-reload .reload-morph-btn.reloading,
                .layout-block.slot-reload .reload-morph-btn.reload-failed {{ padding: 0px; }}
                .sidebar-nav-horizontal .sidebar-nav-btn {{ padding: 4px 10px; margin: 2px 2px; }}
                .sidebar-nav-horizontal .sidebar-folder-btn {{ padding: 4px 8px; margin: 2px 2px; }}
                .sidebar-sep-vertical {{ background-color: {accent1_35}; min-width: 1px; margin: 6px 4px; }}
                
                popover.fav-popover > contents {{ background-color: {bg_main_glass}; border: 1px solid {accent1_35}; border-radius: {r_lg}px; padding: 6px; }}
                popover.fav-popover.floating-surface > contents {{ background-color: {bg_main_glass}; border: 1.5px solid {accent1_55}; border-radius: {r_lg}px; padding: 6px; }}
                tooltip, tooltip.background {{ background-color: #{bg_pill}; color: #{fg_main}; border: 1px solid {accent1_35}; border-radius: {r_sm}px; padding: 4px 8px; box-shadow: 0 4px 12px rgba(0, 0, 0, 0.25); }}
                tooltip label {{ color: #{fg_main}; font-size: {fs_13}px; }}
                window.trust-dialog-win {{ background-color: #{bg_main}; color: #{fg_main}; border: 1.5px solid #{accent1}; border-radius: {r_lg}px; }}
                .trust-dialog-box {{ background-color: #{bg_main}; padding: 18px; }}
                .fav-hide-btn {{ background-color: {fg_main_08}; border: none; border-radius: {r_sm}px; padding: 6px 12px; color: #{fg_main}; box-shadow: none; transition: background-color 0.15s ease; }}
                .fav-hide-btn:hover {{ background-color: {fg_main_15}; }}
                
                .plan-detail-pane {{ background-color: {bg_main_glass}; {detail_border_css} min-width: {detail_min_w}px; }}
                .plan-divider {{ background-color: #{selection}; border-radius: 1px; }}
                .plan-h1 {{ color: #{accent2}; font-weight: bold; font-size: {fs_19}px; }}
                .plan-h2 {{ color: #{accent2}; font-weight: bold; font-size: {fs_16}px; }}
                .plan-step {{ color: #{accent2}; font-weight: bold; font-size: {fs_15}px; }}
                .plan-body {{ color: #{fg_main}; font-size: {fs_14}px; }}
                .plan-subnote {{ color: #{accent2}; font-family: '{mono_font}', monospace; font-size: {fs_12}px; }}
                .plan-checked-text {{ opacity: 0.55; text-decoration: line-through; }}
                .plan-check-row {{ background-color: #{bg_recessed}; border: 1px solid #{selection}; border-radius: {r_md}px; padding: {pad_row_v}px {pad_row_h}px; }}
                checkbutton.plan-checkbox > check {{ background-color: #{bg_pill}; border: 2px solid #{accent1}; border-radius: {r_chk}px; min-width: 18px; min-height: 18px; }}
                checkbutton.plan-checkbox:checked > check {{ background-color: #{accent2}; border-color: #{accent2}; color: #{bg_main}; }}
                
                .plan-composer-dock {{ background-color: {bg_recessed_glass}; border-top: 1px solid {accent1_35}; padding: 10px 14px; }}
                .plan-delete-menu-btn {{ background-color: rgba(243, 139, 168, 0.14); border: none; border-radius: {r_sm}px; padding: 6px 12px; color: #f38ba8; font-weight: bold; box-shadow: none; transition: background-color 0.15s ease; }}
                .plan-delete-menu-btn:hover {{ background-color: rgba(243, 139, 168, 0.26); }}
                .plan-line-del-btn {{ background-color: transparent; border: 1px solid transparent; border-radius: {r_xxs}px; padding: 0px 5px; color: #{fg_muted}; font-family: '{ui_font}', sans-serif; font-size: {fs_14}px; font-weight: bold; min-width: 24px; min-height: 24px; box-shadow: none; transition: background-color 0.15s ease, border-color 0.15s ease, color 0.15s ease; }}
                .plan-line-del-btn label {{ color: #{fg_muted}; font-size: {fs_14}px; font-weight: bold; }}
                .plan-line-del-btn:hover {{ background-color: rgba(243, 139, 168, 0.16); border-color: rgba(243, 139, 168, 0.42); color: #f38ba8; }}
                .plan-line-del-btn:hover label {{ color: #f38ba8; }}
                
                .plan-drag-handle {{ color: #{accent2}; font-family: '{mono_font}', monospace; font-size: {fs_13}px; font-weight: bold; padding: 2px 4px; opacity: 0.7; }}
                .plan-edit-row {{ border: 1px solid transparent; border-radius: {r_xs}px; padding: 2px 4px; transition: background-color 0.1s ease, border-color 0.1s ease; }}
                .plan-edit-row:hover {{ background-color: #{bg_recessed}; }}
                .plan-edit-row.dragging {{ opacity: 0.4; }}
                .plan-edit-row.drop-target {{ border: 2px dashed #{accent2}; background-color: #{bg_pill}; }}
                
                scale.music-seek {{ padding: 2px 0px; }}
                scale.music-seek > trough {{ background-color: {fg_main_08}; border: none; border-radius: {r_bar}px; min-height: 6px; }}
                scale.music-seek > trough > highlight {{ background-color: #{accent2}; border-radius: {r_bar}px; }}
                scale.music-seek > trough > slider {{ background-color: #{bg_main}; border: 2px solid #{accent2}; border-radius: 50%; min-width: 12px; min-height: 12px; margin: -4px 0px; }}
                
                progressbar.drive-progress > trough {{ background-color: {fg_main_08}; border: none; border-radius: {r_bar}px; min-height: 10px; }}
                progressbar.drive-progress > trough > progress {{ background-color: #{accent2}; border-radius: {r_bar}px; min-height: 10px; }}

                window.lily-sticky-window {{ background-color: transparent; }}
                .floating-surface-clip {{ border-radius: {r_outer}px; }}
                .floating-surface {{ background-color: {bg_main_glass}; border: 2px solid #{accent1}; border-radius: {r_outer}px; color: #{fg_main}; }}

                .sticky-card {{ background-color: {bg_main_glass}; border: 1px solid {accent1_55}; border-radius: {r_lg}px; }}
                .sticky-tint-0 {{ background-color: {sticky_tint_0}; border-color: rgba(233, 117, 202, 0.55); }}
                .sticky-tint-1 {{ background-color: {sticky_tint_1}; border-color: rgba(249, 226, 175, 0.55); }}
                .sticky-tint-2 {{ background-color: {sticky_tint_2}; border-color: rgba(137, 180, 250, 0.55); }}
                .sticky-tint-3 {{ background-color: {sticky_tint_3}; border-color: rgba(166, 227, 161, 0.55); }}
                .sticky-tint-4 {{ background-color: {sticky_tint_4}; border-color: rgba(203, 166, 247, 0.55); }}
                .sticky-header {{ background-color: {bg_recessed_glass}; border-bottom: 1px solid {accent1_35}; border-top-left-radius: {r_lg}px; border-top-right-radius: {r_lg}px; padding: 4px 6px; }}
                .sticky-mini-btn {{ background-color: {fg_main_08}; border: 1px solid transparent; border-radius: {r_xxs}px; padding: 2px 7px; min-width: 22px; min-height: 22px; color: #{fg_main}; box-shadow: none; transition: background-color 0.15s ease; }}
                .sticky-mini-btn label {{ font-family: '{mono_font}', '{ui_font}', sans-serif; font-size: {fs_11}px; font-weight: bold; color: #{fg_main}; }}
                .sticky-mini-btn:hover {{ background-color: {fg_main_15}; }}
                .sticky-mini-btn.active {{ background-color: {accent1_24}; }}
                .sticky-mini-btn.active label {{ color: #{accent2}; }}
                .sticky-dot-0 label {{ color: #e975ca; }}
                .sticky-dot-1 label {{ color: #f9e2af; }}
                .sticky-dot-2 label {{ color: #89b4fa; }}
                .sticky-dot-3 label {{ color: #a6e3a1; }}
                .sticky-dot-4 label {{ color: #cba6f7; }}
                .sticky-ink-0 label {{ color: #fee4ff; }}
                .sticky-ink-1 label {{ color: #e975ca; }}
                .sticky-ink-2 label {{ color: #89b4fa; }}
                .sticky-ink-3 label {{ color: #a6e3a1; }}
                .sticky-ink-4 label {{ color: #fab387; }}
                textview.sticky-text, textview.sticky-text text {{ background-color: transparent; color: #{fg_main}; font-family: '{ui_font}', sans-serif; font-size: {fs_14}px; }}

                window.lily-polkit-window {{ background-color: transparent; }}
                .polkit-card {{ background-color: {bg_main_glass}; border: 2px solid #{accent1}; border-radius: {r_outer}px; padding: 18px 20px; }}
                .polkit-icon {{ color: #{accent2}; font-family: '{mono_font}', sans-serif; font-size: {fs_19}px; font-weight: bold; }}
                .polkit-title {{ color: #{fg_main}; font-family: '{ui_font}', sans-serif; font-size: {fs_16}px; font-weight: bold; }}
                .polkit-message {{ color: #{fg_main}; font-family: '{ui_font}', sans-serif; font-size: {fs_14}px; }}
                .polkit-action-id {{ color: #{fg_muted}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; }}
                .polkit-details-box {{ background-color: {bg_recessed_glass}; border: 1px solid {accent1_35}; border-radius: {r_md}px; padding: 8px 10px; }}
                .polkit-detail-key {{ color: #{accent2}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; font-weight: bold; }}
                .polkit-detail-val {{ color: #{fg_main}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; }}
                .polkit-identity-pill {{ background-color: {fg_main_08}; border-radius: {r_sm}px; padding: 5px 10px; color: #{accent2}; font-family: '{ui_font}', sans-serif; font-size: {fs_13}px; font-weight: bold; }}
                .polkit-prompt-lbl {{ color: #{fg_muted}; font-family: '{ui_font}', sans-serif; font-size: {fs_13}px; font-weight: bold; }}
                .polkit-info {{ background-color: {accent1_15}; border: 1px solid {accent1_35}; border-radius: {r_sm}px; padding: 6px 10px; color: #{fg_main}; font-family: '{ui_font}', sans-serif; font-size: {fs_12}px; }}
                .polkit-error {{ background-color: rgba(243, 139, 168, 0.16); border: 1px solid rgba(243, 139, 168, 0.45); border-radius: {r_sm}px; padding: 6px 10px; color: #f38ba8; font-family: '{ui_font}', sans-serif; font-size: {fs_12}px; font-weight: bold; }}
                .polkit-entry {{ font-family: '{ui_font}', sans-serif; font-size: {fs_14}px; }}

                window.lily-osd-window {{ background-color: transparent; }}
                .osd-card, .lily-osd-card {{ background-color: {bg_main_glass}; border: 2px solid #{accent1}; border-radius: {r_outer}px; padding: 12px 16px; }}
                .lily-osd-title {{ color: #{fg_main}; font-family: '{ui_font}', sans-serif; font-size: {fs_15}px; font-weight: bold; }}
                .lily-osd-value {{ color: #{fg_main}; font-family: '{mono_font}', monospace; font-size: {fs_14}px; }}
                progressbar.lily-osd-level > trough {{ background-color: #{bg_recessed}; border: none; border-radius: {r_bar}px; min-height: 8px; }}
                progressbar.lily-osd-level > trough > progress {{ background-color: #{accent2}; border: none; border-radius: {r_bar}px; min-height: 8px; }}

                window.lily-notifications-window, window.lily-notif-center-window {{ background-color: transparent; }}
                .notif-toast {{ background-color: {bg_main_glass}; border: 2px solid #{accent1}; border-radius: {r_outer}px; padding: 12px 14px; }}
                .notif-toast.urgency-low {{ border-color: {accent1_38}; }}
                .notif-toast.urgency-normal {{ border-color: #{accent1}; }}
                .notif-toast.urgency-critical {{ border-color: #f38ba8; }}
                .notif-app-lbl {{ color: #{fg_muted}; font-family: '{ui_font}', sans-serif; font-size: {fs_11}px; font-weight: bold; }}
                .notif-time-lbl {{ color: #{fg_muted}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; }}
                .notif-summary {{ color: #{fg_main}; font-family: '{ui_font}', sans-serif; font-size: {fs_14}px; font-weight: bold; }}
                .notif-body {{ color: #{fg_main}; font-family: '{ui_font}', sans-serif; font-size: {fs_13}px; opacity: 0.90; }}
                .notif-icon-frame {{ border-radius: {r_sm}px; }}
                .notif-action-btn {{ background-color: {fg_main_08}; border: 1px solid {accent1_35}; border-radius: {r_sm}px; padding: 4px 10px; color: #{fg_main}; font-family: '{ui_font}', sans-serif; font-size: {fs_12}px; font-weight: bold; }}
                .notif-action-btn:hover {{ background-color: {accent1_24}; border-color: #{accent2}; }}
                .notif-otp-btn {{ background-color: {accent1_24}; border: 1px solid #{accent2}; border-radius: {r_sm}px; padding: 4px 10px; color: #{accent2}; font-family: '{mono_font}', monospace; font-size: {fs_12}px; font-weight: bold; }}
                .notif-otp-btn:hover {{ background-color: {accent1_38}; }}
                .notif-center-card {{ background-color: {bg_main_glass}; border: 2px solid #{accent1}; border-radius: {r_outer}px; padding: 14px; }}
                .notif-group-box {{ background-color: {bg_recessed_glass}; border: 1px solid {accent1_35}; border-radius: {r_lg}px; padding: 8px 10px; }}
                .notif-group-hdr {{ color: #{accent2}; font-family: '{ui_font}', sans-serif; font-size: {fs_12}px; font-weight: bold; }}
                .notif-history-item {{ background-color: {fg_main_04}; border: 1px solid {accent1_15}; border-radius: {r_md}px; padding: 8px 10px; }}
                .notif-history-item.urgency-critical {{ border-color: rgba(243, 139, 168, 0.65); }}
                .notif-empty-lbl {{ color: #{fg_muted}; font-family: '{ui_font}', sans-serif; font-size: {fs_13}px; padding: 28px 12px; }}

                window.lily-switcher-window {{ background-color: transparent; }}
                .switcher-card {{ background-color: {bg_main_glass}; border: 2px solid #{accent1}; border-radius: {r_outer}px; padding: 14px 16px; }}
                .switcher-title {{ color: #{fg_main}; font-family: '{ui_font}', sans-serif; font-size: {fs_15}px; font-weight: bold; }}
                .switcher-count-pill {{ background-color: {fg_main_08}; border-radius: {r_sm}px; padding: 2px 8px; color: #{accent2}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; font-weight: bold; }}
                .switcher-filter-entry {{ font-family: '{ui_font}', sans-serif; font-size: {fs_13}px; }}
                .switcher-tile {{ background-color: {bg_recessed_glass}; border: 1px solid {accent1_15}; border-radius: {r_lg}px; padding: 10px 12px; box-shadow: none; transition: background-color 0.12s ease, border-color 0.12s ease; }}
                .switcher-tile:hover {{ background-color: {fg_main_08}; border-color: {accent1_38}; }}
                .switcher-tile.selected {{ background-color: {accent1_24}; border: 2px solid #{accent2}; }}
                .switcher-tile-title {{ color: #{fg_main}; font-family: '{ui_font}', sans-serif; font-size: {fs_13}px; font-weight: bold; }}
                .switcher-tile-class {{ color: #{fg_muted}; font-family: '{ui_font}', sans-serif; font-size: {fs_11}px; font-weight: bold; }}
                .switcher-ws-badge {{ background-color: {fg_main_08}; border-radius: {r_xxs}px; padding: 1px 5px; color: #{fg_muted}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; }}
                .switcher-active-badge {{ background-color: {accent1_24}; border-radius: {r_xxs}px; padding: 1px 5px; color: #{accent2}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; font-weight: bold; }}
                .switcher-index-badge {{ color: #{accent2}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; font-weight: bold; opacity: 0.85; }}
                .switcher-icon-fallback {{ color: #{accent2}; font-family: '{mono_font}', sans-serif; font-size: {fs_19}px; }}
                .switcher-hint-lbl {{ color: #{fg_muted}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; opacity: 0.85; }}

                .eq-rack {{ background-color: {bg_recessed_glass}; border: 1px solid {accent1_24}; border-radius: {r_md}px; padding: 10px 8px 8px 6px; }}
                .eq-ruler-col {{ padding-right: 5px; border-right: 1px solid {fg_main_06}; }}
                .eq-ruler-unit {{ color: #{fg_muted}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; opacity: 0.65; }}
                .eq-ruler-tick {{ color: #{fg_muted}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; opacity: 0.55; }}
                .eq-ruler-tick.eq-ruler-zero {{ color: #{accent2}; opacity: 0.85; font-weight: bold; }}
                .eq-band-col {{ border-radius: {r_xs}px; padding: 2px 1px; transition: background-color 0.14s ease; }}
                .eq-band-col:hover {{ background-color: {fg_main_04}; }}
                .eq-band-label {{ color: #{fg_muted}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; font-weight: bold; }}
                .eq-db-badge {{ color: #{fg_muted}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; font-weight: bold; background-color: {fg_main_04}; border-radius: {r_sliv}px; padding: 1px 4px; }}
                .eq-db-badge.active {{ color: #{accent2}; background-color: {accent1_15}; }}
                scale.eq-fader {{ padding: 6px 8px; }}
                scale.eq-fader > trough {{ background-color: {bg_main_glass}; border: 1px solid {accent1_24}; border-radius: {r_sliv}px; min-width: 8px; min-height: 124px; }}
                scale.eq-fader > trough > highlight {{ background-image: linear-gradient(to top, {accent1_55}, #{accent2}); border-radius: {r_sliv}px; min-width: 6px; }}
                scale.eq-fader > trough > slider {{ background-color: #{bg_pill}; border: 2px solid #{accent2}; border-radius: {r_sliv}px; min-width: 20px; min-height: 10px; margin: 0px -7px; box-shadow: none; transition: background-color 0.12s ease, border-color 0.12s ease; }}
                scale.eq-fader:hover > trough > slider {{ background-color: #{accent2}; border-color: #{fg_main}; }}
                scale.eq-fader > marks > mark > indicator {{ background-color: {accent1_38}; min-width: 5px; min-height: 1px; }}
                .audio-route-chip {{ background-color: {fg_main_06}; border: 1px solid {accent1_15}; border-radius: {r_sm}px; padding: 2px 7px; color: #{fg_main}; font-family: '{mono_font}', monospace; font-size: {fs_11}px; }}
                "#
            );

            // Expose active palette as GTK @define-color variables so user CSS files in
            // `~/.config/lily-dashboard/themes/css/` automatically adapt to Dark/Light/custom themes!
            let palette_vars_css = format!(
                "@define-color bg_main #{bg_main};\n\
                 @define-color bg_pill #{bg_pill};\n\
                 @define-color bg_recessed #{bg_recessed};\n\
                 @define-color bg_contrast #{bg_contrast};\n\
                 @define-color fg_main #{fg_main};\n\
                 @define-color fg_muted #{fg_muted};\n\
                 @define-color accent #{accent1};\n\
                 @define-color accent2 #{accent2};\n\
                 @define-color selection #{selection};\n\
                 @define-color accent_15 {accent1_15};\n\
                 @define-color accent_24 {accent1_24};\n\
                 @define-color accent_38 {accent1_38};\n\
                 @define-color accent_55 {accent1_55};\n\
                 @define-color fg_04 {fg_main_04};\n\
                 @define-color fg_06 {fg_main_06};\n\
                 @define-color fg_08 {fg_main_08};\n\
                 @define-color fg_15 {fg_main_15};\n"
            );

            let pill_rad = if r_scale > 0.01 { 999 } else { 0 };
            let preview_css = format!(
                r#"
                .btn-preview-tonal {{ background-color: {fg_main_08}; border: 1px solid transparent; border-radius: {r_md}px; padding: 6px 11px; color: #{fg_main}; box-shadow: none; }}
                .btn-preview-tonal.active {{ background-color: {accent1_24}; }}
                .btn-preview-tonal.active label {{ color: #{accent2}; }}
                .btn-preview-outlined {{ background-color: {fg_main_04}; border: 1px solid {accent1_38}; border-radius: {r_md}px; padding: 6px 11px; color: #{fg_main}; box-shadow: none; }}
                .btn-preview-outlined:hover, .btn-preview-outlined.active {{ background-color: {accent1_24}; border-color: #{accent2}; }}
                .btn-preview-outlined.active label {{ color: #{accent2}; }}
                .btn-preview-pill {{ background-color: {fg_main_08}; border: 1px solid transparent; border-radius: {pill_rad}px; padding: 6px 13px; color: #{fg_main}; box-shadow: none; }}
                .btn-preview-pill.active {{ background-color: {accent1_24}; border: 1px solid {accent1_55}; }}
                .btn-preview-pill.active label {{ color: #{accent2}; }}
                .btn-preview-solid {{ background-color: #{accent2}; border: 1px solid #{accent2}; border-radius: {r_md}px; padding: 6px 11px; color: #{bg_contrast}; box-shadow: none; }}
                .btn-preview-solid label {{ color: #{bg_contrast}; }}
                .btn-preview-solid:hover {{ background-color: #{accent1}; }}
                .btn-preview-neon {{ background-color: #{bg_recessed}; border: 1px solid #{accent2}; border-radius: {r_md}px; padding: 6px 11px; color: #{accent2}; box-shadow: 0px 0px 9px {accent1_55}; }}
                .btn-preview-neon label {{ color: #{accent2}; }}
                .btn-preview-ghost {{ background-color: transparent; border: none; border-bottom: 2px solid {accent1_55}; border-radius: {r_chk}px {r_chk}px 2px 2px; padding: 6px 11px; color: #{fg_main}; box-shadow: none; }}
                .btn-preview-ghost.active {{ background-color: {fg_main_06}; border-bottom-color: #{accent2}; }}
                .btn-preview-ghost.active label {{ color: #{accent2}; }}
                "#
            );

            // Auto-generate scoped live self-previews for every homemade `.css` theme
            // so custom styles preview themselves right in Settings -> CSS STYLE!
            let mut custom_previews = String::new();
            for (k, _) in config::list_css_themes() {
                if matches!(
                    k.as_str(),
                    "tonal" | "outlined" | "pill" | "solid" | "neon" | "ghost"
                ) {
                    continue;
                }
                let raw = config::load_css_theme_source(&k);
                let scope_cls: String = k
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() {
                            c.to_ascii_lowercase()
                        } else {
                            '-'
                        }
                    })
                    .collect();
                custom_previews.push_str(&scope_css_for_preview(
                    &format!(".css-scope-{}", scope_cls),
                    &raw,
                ));
            }

            let full_css = format!("{}\n{}\n{}", palette_vars_css, css, preview_css);
            provider.load_from_string(&full_css);

            // Load active CSS style theme file from `~/.config/lily-dashboard/themes/css/<name>.css`
            // plus scoped live self-previews for homemade themes at the same USER+2 priority
            // so custom preview buttons always win over whichever stock style is active!
            // `.lily-settled` suppresses 1-shot mount animations on already-settled/offscreen rows
            // during scroll/filter while preserving `:hover` and `.active`/`.selected`/`.pinned` animations!
            let raw_style = config::load_css_theme_source(&cfg.button_style);
            let settled_guard = ".lily-settled:not(:hover):not(.active):not(.selected):not(.pinned):not(.armed), \
                                 .lily-settled *:not(:hover):not(.active):not(.selected):not(.pinned):not(.armed) { animation: none; }";
            let user_style_css = format!(
                "{}\n{}\n{}\n{}",
                palette_vars_css, raw_style, settled_guard, custom_previews
            );
            user_css_provider.load_from_string(&user_style_css);

            // Force every toplevel layer-shell window (dashboard, media popout, stickies)
            // to repaint immediately on Wayland even when not hovered/clicked.
            for w in gtk4::Window::list_toplevels() {
                w.queue_draw();
            }

            let scrollbar_css = format!(
                r#"
                scrolledwindow > scrollbar, scrolledwindow > scrollbar > range, scrolledwindow > scrollbar > range > trough,
                scrollbar, scrollbar > range, scrollbar > range > trough {{ background-color: transparent; border: none; margin: 0px; padding: 0px; min-width: 0px; min-height: 0px; box-shadow: none; }}
                scrolledwindow > scrollbar.vertical > range > trough > slider,
                scrollbar.vertical.overlay-indicator:not(.dragging):not(.hovering) > range > trough > slider,
                scrollbar.vertical > range > trough > slider {{ min-width: 2px; min-height: 24px; margin: 2px 0px; padding: 0px; border: none; border-radius: 99px; background-color: {accent2_28}; box-shadow: none; transition: background-color 0.15s ease, min-width 0.15s ease; }}
                scrolledwindow > scrollbar.vertical.hovering > range > trough > slider,
                scrolledwindow > scrollbar.vertical:hover > range > trough > slider,
                scrolledwindow > scrollbar.vertical > range > trough > slider:hover,
                scrolledwindow > scrollbar.vertical > range > trough > slider:active,
                scrollbar.vertical.hovering > range > trough > slider,
                scrollbar.vertical:hover > range > trough > slider,
                scrollbar.vertical > range > trough > slider:hover,
                scrollbar.vertical > range > trough > slider:active {{ min-width: 4px; background-color: {accent2_70}; }}
                scrolledwindow > scrollbar.horizontal > range > trough > slider,
                scrollbar.horizontal.overlay-indicator:not(.dragging):not(.hovering) > range > trough > slider,
                scrollbar.horizontal > range > trough > slider {{ min-height: 2px; min-width: 24px; margin: 0px 2px; padding: 0px; border: none; border-radius: 99px; background-color: {accent2_28}; box-shadow: none; transition: background-color 0.15s ease, min-height 0.15s ease; }}
                scrolledwindow > scrollbar.horizontal.hovering > range > trough > slider,
                scrolledwindow > scrollbar.horizontal:hover > range > trough > slider,
                scrolledwindow > scrollbar.horizontal > range > trough > slider:hover,
                scrolledwindow > scrollbar.horizontal > range > trough > slider:active,
                scrollbar.horizontal.hovering > range > trough > slider,
                scrollbar.horizontal:hover > range > trough > slider,
                scrollbar.horizontal > range > trough > slider:hover,
                scrollbar.horizontal > range > trough > slider:active {{ min-height: 4px; background-color: {accent2_70}; }}
                "#
            );
            scrollbar_provider.load_from_string(&scrollbar_css);
            sounds::reload_active_pack();
            module_api::update_theme_palette(bg_main, bg_pill, fg_main, accent1, accent2, selection);
            shaders::update_palette(bg_main, bg_pill, fg_main, accent1, accent2, selection);
            shaders::reload_if_changed();
            if let Some(bus) = MODULE_EVENTS_GLOBAL.with(|slot| slot.borrow().clone()) {
                bus.publish(module_api::CoreEvent::ThemeChanged);
                bus.publish(module_api::CoreEvent::StyleReloaded);
            }
            if layout::reload_if_changed() {
                let already_rebuilding = IN_LAYOUT_REBUILD.with(|c| c.get());
                if !already_rebuilding {
                    if let Some(cb) = LAYOUT_REBUILD_GLOBAL.with(|slot| slot.borrow().clone()) {
                        cb();
                    }
                }
            }
        })
    };

    // Load immediately on startup
    update_css();

    // Watch external theme file if configured
    let watch_path = config::expand_path(&config::get().paths.theme_conf_file);
    let file = gtk4::gio::File::for_path(&watch_path);
    if let Ok(monitor) = file.monitor_file(
        gtk4::gio::FileMonitorFlags::NONE,
        gtk4::gio::Cancellable::NONE,
    ) {
        let cb = update_css.clone();
        monitor.connect_changed(move |_, _, _, event| {
            if event == gtk4::gio::FileMonitorEvent::ChangesDoneHint
                || event == gtk4::gio::FileMonitorEvent::Created
            {
                cb();
            }
        });
        std::boxed::Box::leak(std::boxed::Box::new(monitor));
    }

    // Watch `~/.config/lily-dashboard/styles/` recursively (CSS, .sounds, assets/) for live hot-reload
    {
        use notify::{EventKind, RecursiveMode, Watcher};
        let styles_root = config::styles_dir();
        let (tx_st, rx_st) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let mut watcher =
                match notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                    if let Ok(ev) = res {
                        if matches!(
                            ev.kind,
                            EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                        ) {
                            let _ = tx_st.send(());
                        }
                    }
                }) {
                    Ok(w) => w,
                    Err(_) => return,
                };
            if watcher
                .watch(&styles_root, RecursiveMode::Recursive)
                .is_ok()
            {
                loop {
                    std::thread::sleep(Duration::from_secs(3600));
                }
            }
        });

        let cb_st = update_css.clone();
        let mut pending_deadline: Option<std::time::Instant> = None;
        glib::timeout_add_local(Duration::from_millis(120), move || {
            let mut got_event = false;
            while rx_st.try_recv().is_ok() {
                got_event = true;
            }
            if got_event {
                pending_deadline = Some(std::time::Instant::now() + Duration::from_millis(120));
            }
            if let Some(dl) = pending_deadline {
                if std::time::Instant::now() >= dl {
                    pending_deadline = None;
                    cb_st();
                }
            }
            glib::ControlFlow::Continue
        });
    }

    update_css
}

#[derive(Clone, Copy, Debug)]
struct DashMetrics {
    ui_scale: f64,
    panel_w: i32,
    sidebar_w: i32,
    stack_w: i32,
    detail_w: i32,
    win_w: i32,
    margin_top: i32,
    margin_bottom: i32,
    trig_h: i32,
}

fn current_dash_metrics(cfg: &config::AppConfig) -> DashMetrics {
    let (mon_w, mon_h) = ACTIVE_MON_LOGICAL_SIZE.with(|c| c.get());
    let ui_scale = if mon_h > 0 && mon_h < 960 {
        (mon_h as f64 / 960.0).clamp(0.78, 1.0)
    } else {
        1.0
    };
    let panel_w = ((cfg.layout.panel_width.clamp(340, 560) as f64) * ui_scale)
        .round()
        .clamp(310.0, 560.0) as i32;
    let panel_w = panel_w.min((mon_w - TRIGGER_WIDTH - 16).max(300));
    let sidebar_w = (126.0 * ui_scale).round().clamp(100.0, 126.0) as i32;
    let stack_w = (panel_w - sidebar_w - 4).max(196);
    let desired_detail = ((EXTENDED_PANE_WIDTH as f64) * ui_scale)
        .round()
        .clamp(280.0, EXTENDED_PANE_WIDTH as f64) as i32;
    let max_detail = (mon_w - panel_w - TRIGGER_WIDTH - 8).max(240);
    let detail_w = desired_detail.min(max_detail).max(240);
    let win_w = (panel_w + detail_w + TRIGGER_WIDTH).min(mon_w.max(360));
    let margin_top = if mon_h > 0 && mon_h < 900 { 4 } else { 8 };
    let margin_bottom = if mon_h > 0 && mon_h < 900 { 6 } else { 12 };
    let base_trig_h = match cfg.layout.trigger_size.as_str() {
        "small" => 72,
        "large" => 140,
        _ => 100,
    };
    let trig_h = ((base_trig_h as f64) * ui_scale).round().clamp(56.0, 140.0) as i32;

    DashMetrics {
        ui_scale,
        panel_w,
        sidebar_w,
        stack_w,
        detail_w,
        win_w,
        margin_top,
        margin_bottom,
        trig_h,
    }
}

fn sync_module_monitor_info(connector: Option<&str>, w: i32, h: i32, scale: f64) {
    let conn = connector
        .map(|s| s.to_string())
        .unwrap_or_else(|| APPLIED_GDK_MON.with(|slot| slot.borrow().clone()));
    let info = module_api::MonitorInfo {
        logical_width: w,
        logical_height: h,
        scale_factor: scale.max(1.0),
        connector: conn,
    };
    let changed = MODULE_MONITOR_GLOBAL.with(|slot| {
        if let Some(rc) = slot.borrow().as_ref() {
            let mut g = rc.borrow_mut();
            let diff = g.logical_width != info.logical_width
                || g.logical_height != info.logical_height
                || (g.scale_factor - info.scale_factor).abs() > 0.01
                || g.connector != info.connector;
            *g = info.clone();
            diff
        } else {
            false
        }
    });
    if changed {
        if let Some(bus) = MODULE_EVENTS_GLOBAL.with(|slot| slot.borrow().clone()) {
            bus.publish(module_api::CoreEvent::MonitorChanged);
        }
        let cb = ACTIVE_SHELL_GLOBAL.with(|slot| {
            slot.borrow()
                .as_ref()
                .and_then(|st| st.handle.on_monitor_changed.clone())
        });
        if let Some(cb) = cb {
            cb(&info);
        }
    }
}

fn set_active_monitor_logical_size(w: i32, h: i32) -> bool {
    if w < 320 || h < 320 {
        return false;
    }
    ACTIVE_MON_LOGICAL_SIZE.with(|c| {
        let (pw, ph) = c.get();
        if (w - pw).abs() > 2 || (h - ph).abs() > 2 {
            c.set((w, h));
            true
        } else {
            false
        }
    })
}

fn trigger_responsive_rescale() {
    let theme_cb = THEME_RELOAD_GLOBAL.with(|slot| slot.borrow().clone());
    if let Some(cb) = theme_cb {
        cb();
    }
    let layout_cb = LAYOUT_REBUILD_GLOBAL.with(|slot| slot.borrow().clone());
    if let Some(cb) = layout_cb {
        cb();
    }
}

fn sync_active_monitor_geometry_now() {
    let applied = APPLIED_GDK_MON.with(|slot| slot.borrow().clone());
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let gdk_monitors = display.monitors();
    for i in 0..gdk_monitors.n_items() {
        if let Some(mon) = gdk_monitors.item(i).and_downcast::<gdk::Monitor>() {
            let matches = if applied.is_empty() {
                i == 0
            } else {
                mon.connector().map(|c| c == applied).unwrap_or(false)
            };
            if matches {
                let g = mon.geometry();
                let conn = mon.connector().map(|c| c.to_string());
                let scale = mon.scale_factor() as f64;
                let size_changed = set_active_monitor_logical_size(g.width(), g.height());
                sync_module_monitor_info(conn.as_deref(), g.width(), g.height(), scale);
                if size_changed {
                    trigger_responsive_rescale();
                }
                break;
            }
        }
    }
}

fn trigger_rect_for_layout(res: &layout::ResolvedLayout) -> Option<layout::ResolvedRect> {
    let tb = res.blocks.get(&layout::SlotId::Trigger)?;
    if !tb.visible {
        return None;
    }
    let (mon_w, mon_h) = ACTIVE_MON_LOGICAL_SIZE.with(|c| c.get());
    let hit = match tb.dock_edge {
        Some(layout::DockEdge::Left) => {
            layout::ResolvedRect { x: 0, y: tb.rect.y, w: 14, h: tb.rect.h.max(24) }
        }
        Some(layout::DockEdge::Right) => layout::ResolvedRect {
            x: (mon_w - 14).max(0),
            y: tb.rect.y,
            w: 14,
            h: tb.rect.h.max(24),
        },
        Some(layout::DockEdge::Top) => {
            layout::ResolvedRect { x: tb.rect.x, y: 0, w: tb.rect.w.max(24), h: 14 }
        }
        Some(layout::DockEdge::Bottom) => layout::ResolvedRect {
            x: tb.rect.x,
            y: (mon_h - 14).max(0),
            w: tb.rect.w.max(24),
            h: 14,
        },
        None => tb.rect,
    };
    Some(hit)
}

fn compute_custom_hitbox_sig(is_open: bool) -> Vec<(layout::SlotId, i32, i32, i32, i32)> {
    ACTIVE_RESOLVED_LAYOUT.with(|slot| {
        let borrow = slot.borrow();
        let Some(res) = borrow.as_ref() else {
            return Vec::new();
        };
        if res.is_classic_sidebar {
            return Vec::new();
        }
        let mut out = Vec::new();
        for block in res.blocks.values() {
            if block.slot == layout::SlotId::Trigger || !block.visible {
                continue;
            }
            if is_open || block.always_visible {
                let mut w = block.rect.w;
                let mut h = block.rect.h;
                SLOT_WRAPPERS_GLOBAL.with(|wraps_slot| {
                    if let Some(wraps) = wraps_slot.borrow().as_ref() {
                        if let Some(wrap) = wraps.get(&block.slot) {
                            w = w.max(wrap.width());
                            h = h.max(wrap.height());
                        }
                    }
                });
                out.push((block.slot, block.rect.x, block.rect.y, w, h));
            }
        }
        out.sort_by_key(|item| (item.1, item.2, item.3, item.4));
        out
    })
}

fn update_input_region(window: &ApplicationWindow, is_open: bool, dash_width: i32) {
    if let Some(surface) = window.surface() {
        let custom_region = ACTIVE_RESOLVED_LAYOUT.with(|slot| {
            let borrow = slot.borrow();
            let res = borrow.as_ref()?;
            if res.is_classic_sidebar {
                return None;
            }
            let region = Region::create();
            if let Some(trig_hit) = trigger_rect_for_layout(res) {
                let _ = region.union_rectangle(&trig_hit.to_cairo());
            }
            for block in res.blocks.values() {
                if block.slot == layout::SlotId::Trigger || !block.visible {
                    continue;
                }
                if is_open || block.always_visible {
                    let mut rect = block.rect;
                    SLOT_WRAPPERS_GLOBAL.with(|wraps_slot| {
                        if let Some(wraps) = wraps_slot.borrow().as_ref() {
                            if let Some(wrap) = wraps.get(&block.slot) {
                                rect.w = rect.w.max(wrap.width());
                                rect.h = rect.h.max(wrap.height());
                            }
                        }
                    });
                    let pad = RectangleInt::new(
                        (rect.x - 2).max(0),
                        (rect.y - 2).max(0),
                        rect.w.max(1) + 4,
                        rect.h.max(1) + 4,
                    );
                    let _ = region.union_rectangle(&pad);
                }
            }
            Some(region)
        });
        if let Some(region) = custom_region {
            surface.set_input_region(&region);
            return;
        }

        let cfg = config::get();
        let metrics = current_dash_metrics(&cfg);
        let is_right = cfg.layout.side == "right";
        let trig_h = metrics.trig_h;
        let mon_h = ACTIVE_MON_LOGICAL_SIZE.with(|c| c.get().1);
        let height = if window.height() > 0 {
            window.height()
        } else {
            (mon_h - metrics.margin_top - metrics.margin_bottom).max(400)
        };
        let win_w = if window.width() > 0 {
            window.width()
        } else {
            metrics.win_w
        };
        let region = if !is_open {
            let y = match cfg.layout.trigger_align.as_str() {
                "top" => 16,
                "bottom" => (height - trig_h - 16).max(0),
                _ => ((height - trig_h) / 2).max(0),
            };
            let x = if is_right { (win_w - 10).max(0) } else { 0 };
            Region::create_rectangle(&RectangleInt::new(x, y, 10, (trig_h + 12).max(1)))
        } else {
            let base_w = metrics.panel_w;
            let w = if dash_width > 0 { dash_width } else { base_w };
            let total_w = (w + TRIGGER_WIDTH).max(1);
            let x = if is_right {
                (win_w - total_w).max(0)
            } else {
                0
            };
            Region::create_rectangle(&RectangleInt::new(x, 0, total_w, height.max(1)))
        };
        surface.set_input_region(&region);
    }
}

pub fn trigger_layout_rebuild() {
    layout::force_reload();
    if let Some(cb) = LAYOUT_REBUILD_GLOBAL.with(|slot| slot.borrow().clone()) {
        cb();
    }
    if let Some(cb) = THEME_RELOAD_GLOBAL.with(|slot| slot.borrow().clone()) {
        cb();
    }
}

struct ActiveShellState {
    id: String,
    handle: module_api::ShellHandle,
}

thread_local! {
    static FOCUSED_HYPR_MON: RefCell<String> = const { RefCell::new(String::new()) };
    static APPLIED_GDK_MON: RefCell<String> = const { RefCell::new(String::new()) };
    static ACTIVE_MON_LOGICAL_SIZE: Cell<(i32, i32)> = const { Cell::new((1920, 1080)) };
    static MONITOR_GEOM_HOOKED: RefCell<std::collections::HashSet<String>> = RefCell::new(std::collections::HashSet::new());
    static LAYOUT_REBUILD_GLOBAL: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
    static THEME_RELOAD_GLOBAL: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
    static ACTIVE_RESOLVED_LAYOUT: RefCell<Option<layout::ResolvedLayout>> = const { RefCell::new(None) };
    static SLOT_WRAPPERS_GLOBAL: RefCell<Option<Rc<std::collections::HashMap<layout::SlotId, Box>>>> = const { RefCell::new(None) };
    static TAB_LIST_HORIZONTAL: Cell<bool> = const { Cell::new(false) };
    static IN_LAYOUT_REBUILD: Cell<bool> = const { Cell::new(false) };
    static MODULE_EVENTS_GLOBAL: RefCell<Option<module_api::EventBus>> = const { RefCell::new(None) };
    static MODULE_MONITOR_GLOBAL: RefCell<Option<Rc<RefCell<module_api::MonitorInfo>>>> = const { RefCell::new(None) };
    static ACTIVE_SHELL_GLOBAL: RefCell<Option<ActiveShellState>> = const { RefCell::new(None) };
    static SHUTDOWN_HOOK_GLOBAL: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
    static OVERLAY_HANDLES_GLOBAL: RefCell<Vec<module_api::ModuleHandle>> = const { RefCell::new(Vec::new()) };
}

fn query_focused_monitor_fast() -> Option<String> {
    use std::io::{Read, Write};
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/1000".to_string());
    let sock_path = format!("{}/hypr/{}/.socket.sock", runtime, sig);
    let mut stream = std::os::unix::net::UnixStream::connect(&sock_path).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(40)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(40)));
    stream.write_all(b"j/monitors").ok()?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).ok()?;
    let json = serde_json::from_slice::<serde_json::Value>(&buf).ok()?;
    json.as_array()?
        .iter()
        .find(|m| m.get("focused").and_then(|f| f.as_bool()).unwrap_or(false))
        .and_then(|m| m.get("name"))
        .and_then(|n| n.as_str())
        .map(|s| s.to_string())
}

fn resolve_target_monitor_name(target: Option<&str>) -> Option<String> {
    if let Some(t) = target {
        if !t.is_empty() {
            FOCUSED_HYPR_MON.with(|slot| *slot.borrow_mut() = t.to_string());
        }
    }

    let pinned = config::get().layout.pinned_monitor;
    if !pinned.trim().is_empty() {
        Some(pinned)
    } else if let Some(t) = target.filter(|s| !s.is_empty()) {
        Some(t.to_string())
    } else {
        let cached = FOCUSED_HYPR_MON.with(|slot| slot.borrow().clone());
        if !cached.is_empty() {
            Some(cached)
        } else {
            let queried = query_focused_monitor_fast();
            if let Some(ref m) = queried {
                FOCUSED_HYPR_MON.with(|slot| *slot.borrow_mut() = m.clone());
            }
            queried
        }
    }
}

fn resolve_gdk_monitor(target: Option<&str>) -> Option<gdk::Monitor> {
    let display = gdk::Display::default()?;
    let gdk_monitors = display.monitors();
    if let Some(target_name) = resolve_target_monitor_name(target) {
        for i in 0..gdk_monitors.n_items() {
            if let Some(mon) = gdk_monitors.item(i).and_downcast::<gdk::Monitor>() {
                if mon.connector().map(|c| c == target_name).unwrap_or(false) {
                    return Some(mon);
                }
            }
        }
    }
    gdk_monitors.item(0).and_downcast::<gdk::Monitor>()
}

fn bind_window_to_monitor(window: &ApplicationWindow, target: Option<&str>) {
    if let Some(mon) = resolve_gdk_monitor(target) {
        window.set_monitor(&mon);
    }
}

pub(crate) fn bind_window_to_active_monitor(window: &ApplicationWindow) {
    bind_window_to_monitor(window, None);
}

fn move_to_monitor(window: &ApplicationWindow, target: Option<&str>) {
    let Some(target_name) = resolve_target_monitor_name(target) else {
        return;
    };

    let Some(display) = gdk::Display::default() else {
        return;
    };
    let gdk_monitors = display.monitors();

    // Skip `window.set_monitor` when already bound to this connector — re-setting the same
    // monitor on a Wayland layer-shell surface triggers an unnecessary configure/repaint cycle!
    let already_applied = APPLIED_GDK_MON.with(|slot| *slot.borrow() == target_name);
    if already_applied {
        for i in 0..gdk_monitors.n_items() {
            if let Some(mon) = gdk_monitors.item(i).and_downcast::<gdk::Monitor>() {
                if mon.connector().map(|c| c == target_name).unwrap_or(false) {
                    let g = mon.geometry();
                    let scale = mon.scale_factor() as f64;
                    let size_changed = set_active_monitor_logical_size(g.width(), g.height());
                    sync_module_monitor_info(Some(&target_name), g.width(), g.height(), scale);
                    if size_changed {
                        trigger_responsive_rescale();
                    }
                    break;
                }
            }
        }
        return;
    }

    for i in 0..gdk_monitors.n_items() {
        if let Some(mon) = gdk_monitors.item(i).and_downcast::<gdk::Monitor>() {
            if let Some(conn) = mon.connector() {
                if conn == target_name {
                    let conn_str = conn.to_string();
                    let need_hook =
                        MONITOR_GEOM_HOOKED.with(|set| set.borrow_mut().insert(conn_str.clone()));
                    if need_hook {
                        let hook_conn = conn_str.clone();
                        mon.connect_geometry_notify(move |m| {
                            let is_active =
                                APPLIED_GDK_MON.with(|slot| *slot.borrow() == hook_conn);
                            if is_active {
                                let g = m.geometry();
                                let scale = m.scale_factor() as f64;
                                let size_changed =
                                    set_active_monitor_logical_size(g.width(), g.height());
                                sync_module_monitor_info(
                                    Some(&hook_conn),
                                    g.width(),
                                    g.height(),
                                    scale,
                                );
                                if size_changed {
                                    trigger_responsive_rescale();
                                }
                            }
                        });
                    }
                    APPLIED_GDK_MON.with(|slot| *slot.borrow_mut() = target_name.clone());
                    let g = mon.geometry();
                    let scale = mon.scale_factor() as f64;
                    let changed = set_active_monitor_logical_size(g.width(), g.height());
                    sync_module_monitor_info(Some(&target_name), g.width(), g.height(), scale);
                    window.set_monitor(&mon);
                    if changed {
                        trigger_responsive_rescale();
                    }
                    break;
                }
            }
        }
    }
}

fn clear_fixed(fx: &gtk4::Fixed) {
    while let Some(c) = fx.first_child() {
        fx.remove(&c);
    }
}

fn restore_stack_into_main_panel(slots: &ShellSlots) {
    if slots.stack.parent().as_ref() != Some(slots.main_panel.upcast_ref()) {
        module_api::detach_widget(slots.stack.upcast_ref());
        slots.main_panel.set_child(Some(&slots.stack));
    }
}

fn teardown_active_shell(slots: &ShellSlots) {
    let taken = ACTIVE_SHELL_GLOBAL.with(|slot| slot.borrow_mut().take());
    let Some(state) = taken else {
        return;
    };
    shaders::clear_shell_host();
    for win in &state.handle.windows {
        module_api::popdown_all_popovers(win.upcast_ref());
    }
    if let Some(ref cb) = state.handle.on_teardown {
        cb();
    }
    module_api::detach_widget(slots.trigger.upcast_ref());
    module_api::detach_widget(slots.tab_list.upcast_ref());
    module_api::detach_widget(slots.main_panel.upcast_ref());
    module_api::detach_widget(slots.detail_host.upcast_ref());
    module_api::detach_widget(slots.workspaces.upcast_ref());
    module_api::detach_widget(slots.tray.upcast_ref());
    module_api::detach_widget(slots.weather.upcast_ref());
    module_api::detach_widget(slots.power_row.upcast_ref());
    module_api::detach_widget(slots.reload_btn.upcast_ref());
    restore_stack_into_main_panel(slots);
    for win in state.handle.windows {
        win.set_visible(false);
        glib::idle_add_local_once(move || {
            win.close();
        });
    }
}

fn attach_standard_sound_hooks(
    win: &ApplicationWindow,
    is_open: Rc<Cell<bool>>,
    hibernated_check: Rc<dyn Fn() -> bool>,
    mouse_sync: Option<Rc<dyn Fn(f64, f64)>>,
    on_click_extra: Option<Rc<dyn Fn()>>,
) {
    fn find_interactive_widget(root: &gtk4::Widget, x: f64, y: f64) -> Option<gtk4::Widget> {
        let mut cur = root.pick(x, y, gtk4::PickFlags::DEFAULT);
        while let Some(w) = cur {
            if w == *root {
                break;
            }
            if w.is::<Button>() || w.is::<gtk4::CheckButton>() || w.is::<gtk4::Switch>() {
                if w.is_sensitive() && w.is_visible() {
                    return Some(w);
                }
                return None;
            }
            cur = w.parent();
        }
        None
    }

    let last_hovered: Rc<RefCell<Option<glib::WeakRef<gtk4::Widget>>>> =
        Rc::new(RefCell::new(None));
    let hover_motion = EventControllerMotion::new();
    {
        let win_m = win.clone();
        let open_m = is_open.clone();
        let hib_m = hibernated_check;
        let lh_m = last_hovered.clone();
        hover_motion.connect_motion(move |_, x, y| {
            if !open_m.get() || hib_m() {
                return;
            }
            if let Some(ref sync) = mouse_sync {
                sync(x, y);
            }
            let hit = find_interactive_widget(win_m.upcast_ref(), x, y);
            let mut slot = lh_m.borrow_mut();
            match hit {
                Some(w) => {
                    let same = slot
                        .as_ref()
                        .and_then(|wr| wr.upgrade())
                        .map(|prev| prev == w)
                        .unwrap_or(false);
                    if !same {
                        *slot = Some(w.downgrade());
                        sounds::play(sounds::SoundEvent::ButtonHover);
                    }
                }
                None => {
                    *slot = None;
                }
            }
        });
    }
    {
        let lh_l = last_hovered;
        hover_motion.connect_leave(move |_| {
            *lh_l.borrow_mut() = None;
        });
    }
    win.add_controller(hover_motion);

    let click_snd = GestureClick::builder()
        .button(1)
        .propagation_phase(gtk4::PropagationPhase::Capture)
        .build();
    let win_c = win.clone();
    let open_c = is_open;
    click_snd.connect_pressed(move |_, _, x, y| {
        if !open_c.get() {
            return;
        }
        shaders::trigger_event_pulse();
        if let Some(ref extra) = on_click_extra {
            extra();
        }
        let Some(w) = find_interactive_widget(win_c.upcast_ref(), x, y) else {
            return;
        };
        if w.has_css_class("sidebar-nav-btn") || w.has_css_class("trigger-btn") {
            return;
        }
        if w.has_css_class("plan-delete-menu-btn")
            || w.has_css_class("plan-line-del-btn")
            || (w.has_css_class("power-btn") && w.has_css_class("armed"))
        {
            sounds::play(sounds::SoundEvent::DestructiveClick);
        } else {
            sounds::play(sounds::SoundEvent::ButtonClick);
        }
    });
    win.add_controller(click_snd);
}

fn attach_standard_keybinds(
    win: &ApplicationWindow,
    is_open: Rc<Cell<bool>>,
    close_cb: Rc<dyn Fn()>,
    switch_tab_cb: Rc<dyn Fn(&str)>,
) {
    let key_controller = EventControllerKey::new();
    key_controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
    key_controller.connect_key_pressed(move |_, key, _, mods| {
        if !is_open.get() {
            return glib::Propagation::Proceed;
        }
        let bcfg = config::get().bindings;
        if bcfg.tab_jump_enabled {
            let want_mod = if bcfg.tab_jump_mod.eq_ignore_ascii_case("alt") {
                mods.contains(gdk::ModifierType::ALT_MASK)
            } else {
                mods.contains(gdk::ModifierType::CONTROL_MASK)
            };
            if want_mod {
                let digit = match key {
                    gdk::Key::_1 => Some(0usize),
                    gdk::Key::_2 => Some(1),
                    gdk::Key::_3 => Some(2),
                    gdk::Key::_4 => Some(3),
                    gdk::Key::_5 => Some(4),
                    gdk::Key::_6 => Some(5),
                    gdk::Key::_7 => Some(6),
                    gdk::Key::_8 => Some(7),
                    gdk::Key::_9 => Some(8),
                    _ => None,
                };
                if let Some(idx) = digit {
                    let loaded_tabs: Vec<String> = config::get()
                        .layout
                        .sidebar_items
                        .into_iter()
                        .filter(|it| config::is_sidebar_tab_id(it))
                        .collect();
                    if let Some(tab_id) = loaded_tabs.get(idx) {
                        switch_tab_cb(tab_id);
                        return glib::Propagation::Stop;
                    }
                }
            }
        }
        if key == gdk::Key::Escape && bcfg.esc_to_close {
            close_cb();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    win.add_controller(key_controller);
}

fn has_visible_child(bx: &Box) -> bool {
    let mut c = bx.first_child();
    while let Some(ch) = c {
        if ch.get_visible() {
            return true;
        }
        c = ch.next_sibling();
    }
    false
}

#[derive(Clone)]
struct ShellSlots {
    trigger: Box,
    trigger_btn: Button,
    tab_list: gtk4::ScrolledWindow,
    main_panel: gtk4::ScrolledWindow,
    stack: Stack,
    detail_host: Box,
    workspaces: Box,
    tray: Box,
    weather: Box,
    power_row: Box,
    reload_btn: Button,
}

fn build_ui(
    app: &Application,
    media_handle: media_popout::MediaPopoutHandle,
    stickies_handle: stickies::StickiesHandle,
    reload_theme: Rc<dyn Fn()>,
) -> DashHandle {
    let window = ApplicationWindow::builder()
        .application(app)
        .title("Lily Dashboard")
        .build();

    window.set_size_request(TOTAL_DASH_WIDTH + TRIGGER_WIDTH, -1);

    window.init_layer_shell();
    window.set_namespace("lily-dashboard");
    window.set_layer(Layer::Top);
    window.set_keyboard_mode(KeyboardMode::None);

    window.set_anchor(Edge::Left, true);
    window.set_anchor(Edge::Right, false);
    window.set_anchor(Edge::Top, true);
    window.set_anchor(Edge::Bottom, true);

    window.set_margin(Edge::Top, 8);
    window.set_margin(Edge::Bottom, 12);

    let drawer_container = Box::builder()
        .orientation(Orientation::Horizontal)
        .css_classes(vec!["drawer-container".to_string()])
        .halign(gtk4::Align::Start)
        .build();

    let dash_box = Box::builder()
        .orientation(Orientation::Horizontal)
        .css_classes(vec!["dash-box".to_string(), "dash-hibernated".to_string()])
        .width_request(400)
        .overflow(Overflow::Hidden)
        .build();

    // Dynamically adjust closed translateX offset & Wayland input hitbox ONLY when layout
    // or surface dimensions actually change (4-frame self-terminating burst -> 0 Hz idle frame clock!).
    let dynamic_offset_provider = CssProvider::new();
    gtk4::style_context_add_provider_for_display(
        &gdk::Display::default().expect("Could not connect to a display."),
        &dynamic_offset_provider,
        gtk4::STYLE_PROVIDER_PRIORITY_USER + 2,
    );

    let stack = Stack::new();
    stack.set_hhomogeneous(false);
    stack.set_vhomogeneous(false);
    stack.set_size_request(288, -1);
    stack.set_hexpand(false);
    stack.set_vexpand(true);

    let sidebar_column = Box::builder()
        .orientation(Orientation::Vertical)
        .css_classes(vec!["sidebar-column".to_string()])
        .vexpand(true)
        .build();

    let sidebar_clamp = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::External) // <-- NEVER stretches parent!
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .overlay_scrolling(true)
        .propagate_natural_width(false) // <-- Locks width strictly!
        .propagate_natural_height(false)
        .min_content_width(126)
        .max_content_width(126)
        .width_request(126)
        .has_frame(false)
        .hexpand(false)
        .vexpand(true)
        .css_classes(vec!["internal-layout-clamp".to_string()])
        .child(&sidebar_column)
        .build();

    // Dynamic sidebar navigation rebuilt from `config.layout.sidebar_items`
    // (supports tabs, "---" separators, and collapsible "folder:<Name>" .. "/folder" groups)
    let sidebar_nav = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(1)
        .margin_top(4)
        .margin_bottom(4)
        .build();

    let sidebar_nav_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .overlay_scrolling(true)
        .propagate_natural_height(false)
        .has_frame(false)
        .vexpand(true)
        .child(&sidebar_nav)
        .build();
    module_api::attach_viewport_culler(&sidebar_nav_scroll, &sidebar_nav);

    let nav_buttons_rc: Rc<RefCell<Vec<(String, Button)>>> = Rc::new(RefCell::new(Vec::new()));
    let nav_folders_rc: Rc<RefCell<Vec<(Button, Box, Vec<String>)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let nav_badges_state: Rc<RefCell<std::collections::HashMap<String, String>>> =
        Rc::new(RefCell::new(std::collections::HashMap::new()));
    let nav_badge_lbls_rc: Rc<RefCell<std::collections::HashMap<String, Label>>> =
        Rc::new(RefCell::new(std::collections::HashMap::new()));
    let nav_pips_rc: Rc<RefCell<std::collections::HashMap<String, Box>>> =
        Rc::new(RefCell::new(std::collections::HashMap::new()));
    let loaded_handles: Rc<RefCell<std::collections::HashMap<String, module_api::ModuleHandle>>> =
        Rc::new(RefCell::new(std::collections::HashMap::new()));
    let popover_guard = Rc::new(Cell::new(0usize));
    let kill_tab_slot: Rc<RefCell<Option<Rc<dyn Fn(&str, bool)>>>> = Rc::new(RefCell::new(None));

    let sync_tab_pip_states: Rc<dyn Fn()> = {
        let handles_p = loaded_handles.clone();
        let nbtns_p = nav_buttons_rc.clone();
        let npips_p = nav_pips_rc.clone();
        Rc::new(move || {
            let handles = handles_p.borrow();
            for (id, btn) in nbtns_p.borrow().iter() {
                if handles.contains_key(id) {
                    btn.add_css_class("loaded");
                    btn.remove_css_class("unloaded");
                } else {
                    btn.remove_css_class("loaded");
                    btn.add_css_class("unloaded");
                }
            }
            for (id, pip) in npips_p.borrow().iter() {
                if handles.contains_key(id) {
                    pip.add_css_class("loaded");
                    pip.remove_css_class("unloaded");
                    pip.set_tooltip_text(Some("Stateful tab (running)"));
                } else {
                    pip.remove_css_class("loaded");
                    pip.add_css_class("unloaded");
                    pip.set_tooltip_text(Some("Stateful tab (idle)"));
                }
            }
        })
    };

    {
        let st_b = nav_badges_state.clone();
        let lbls_b = nav_badge_lbls_rc.clone();
        module_api::register_sidebar_badge_cb(Rc::new(move |tab_id: &str, badge: Option<&str>| {
            let clean = badge
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let changed = {
                let mut map = st_b.borrow_mut();
                match clean {
                    Some(ref txt) => {
                        let diff = map.get(tab_id).map(|s| s.as_str()) != Some(txt.as_str());
                        map.insert(tab_id.to_string(), txt.clone());
                        diff
                    }
                    None => map.remove(tab_id).is_some(),
                }
            };
            match clean {
                Some(ref txt) => {
                    if let Some(lbl) = lbls_b.borrow().get(tab_id) {
                        lbl.set_label(txt);
                        lbl.set_visible(true);
                    }
                }
                None => {
                    if let Some(lbl) = lbls_b.borrow().get(tab_id) {
                        lbl.set_label("");
                        lbl.set_visible(false);
                    }
                }
            }
            if changed {
                if let Some(bus) = MODULE_EVENTS_GLOBAL.with(|slot| slot.borrow().clone()) {
                    let tab_id_ev = tab_id.to_string();
                    glib::idle_add_local_once(move || {
                        bus.publish(module_api::CoreEvent::SidebarBadgeChanged {
                            tab_id: tab_id_ev,
                            badge: clean,
                        });
                    });
                }
            }
        }));
    }

    let rebuild_sidebar_nav: Rc<dyn Fn()> = {
        let snav = sidebar_nav.clone();
        let stk = stack.clone();
        let nbtns = nav_buttons_rc.clone();
        let nfolds = nav_folders_rc.clone();
        let nbadges = nav_badges_state.clone();
        let nblbls = nav_badge_lbls_rc.clone();
        let npips = nav_pips_rc.clone();
        let handles_nav = loaded_handles.clone();
        let guard_nav = popover_guard.clone();
        let kill_slot_nav = kill_tab_slot.clone();
        Rc::new(move || {
            module_api::cleanup_popovers(snav.upcast_ref());
            while let Some(c) = snav.first_child() {
                snav.remove(&c);
            }
            nbtns.borrow_mut().clear();
            nfolds.borrow_mut().clear();
            nblbls.borrow_mut().clear();
            npips.borrow_mut().clear();

            let cfg = config::get();
            let active_name = stk.visible_child_name().map(|s| s.to_string());
            let compiled = modules_gen::all_modules();
            let is_horiz = TAB_LIST_HORIZONTAL.with(|c| c.get());
            snav.set_orientation(if is_horiz {
                Orientation::Horizontal
            } else {
                Orientation::Vertical
            });
            snav.set_spacing(if is_horiz { 3 } else { 1 });
            if is_horiz {
                snav.add_css_class("sidebar-nav-horizontal");
                snav.set_margin_top(0);
                snav.set_margin_bottom(0);
                snav.set_margin_start(4);
                snav.set_margin_end(4);
                snav.set_valign(gtk4::Align::Center);
            } else {
                snav.remove_css_class("sidebar-nav-horizontal");
                snav.set_margin_top(4);
                snav.set_margin_bottom(4);
                snav.set_margin_start(0);
                snav.set_margin_end(0);
                snav.set_valign(gtk4::Align::Fill);
            }

            let mut cur_folder: Option<(String, Button, Label, Box, Vec<String>, Option<gtk4::Popover>)> =
                None;
            let flush_folder = |cur: &mut Option<(String, Button, Label, Box, Vec<String>, Option<gtk4::Popover>)>,
                                nfolds_ref: &Rc<RefCell<Vec<(Button, Box, Vec<String>)>>>,
                                active: Option<&str>| {
                if let Some((_fname, fbtn, _flbl, fbox, child_ids, pop_opt)) = cur.take() {
                    let is_collapsed = if pop_opt.is_some() {
                        true
                    } else {
                        !fbox.is_visible()
                    };
                    let contains_active = active
                        .map(|a| child_ids.iter().any(|cid| cid == a))
                        .unwrap_or(false);
                    if is_collapsed && contains_active {
                        fbtn.add_css_class("has-active");
                    } else {
                        fbtn.remove_css_class("has-active");
                    }
                    nfolds_ref.borrow_mut().push((fbtn, fbox, child_ids));
                }
            };

            for item in &cfg.layout.sidebar_items {
                if let Some(raw_fname) = item.strip_prefix("folder:") {
                    flush_folder(&mut cur_folder, &nfolds, active_name.as_deref());
                    let fname = if raw_fname.trim().is_empty() {
                        "Folder".to_string()
                    } else {
                        raw_fname.trim().to_string()
                    };
                    if is_horiz {
                        let flbl = Label::builder()
                            .label(&format!("▾ {}", fname))
                            .halign(gtk4::Align::Center)
                            .ellipsize(gtk4::pango::EllipsizeMode::None)
                            .build();
                        let fbtn = Button::builder()
                            .child(&flbl)
                            .css_classes(vec!["sidebar-folder-btn".to_string()])
                            .tooltip_text(&fname)
                            .build();
                        let fbox = Box::builder()
                            .orientation(Orientation::Vertical)
                            .spacing(2)
                            .build();
                        let pop = gtk4::Popover::builder()
                            .css_classes(vec!["fav-popover".to_string()])
                            .position(gtk4::PositionType::Bottom)
                            .autohide(true)
                            .child(&fbox)
                            .build();
                        pop.set_parent(&fbtn);
                        let gm = guard_nav.clone();
                        pop.connect_map(move |_| gm.set(gm.get() + 1));
                        let gu = guard_nav.clone();
                        pop.connect_unmap(move |_| {
                            let g = gu.clone();
                            glib::timeout_add_local_once(Duration::from_millis(150), move || {
                                g.set(g.get().saturating_sub(1));
                            });
                        });
                        let pop_c = pop.clone();
                        fbtn.connect_clicked(move |_| {
                            if pop_c.is_visible() {
                                pop_c.popdown();
                            } else {
                                pop_c.popup();
                            }
                        });
                        snav.append(&fbtn);
                        cur_folder = Some((fname, fbtn, flbl, fbox, Vec::new(), Some(pop)));
                    } else {
                        let is_collapsed = cfg.layout.collapsed_folders.iter().any(|f| f == &fname);
                        let arrow = if is_collapsed { "▸" } else { "▾" };
                        let flbl = Label::builder()
                            .label(&format!("{} {}", arrow, fname))
                            .halign(gtk4::Align::Start)
                            .hexpand(true)
                            .ellipsize(gtk4::pango::EllipsizeMode::End)
                            .build();
                        let fbtn = Button::builder()
                            .child(&flbl)
                            .css_classes(vec!["sidebar-folder-btn".to_string()])
                            .tooltip_text(&fname)
                            .build();
                        let fbox = Box::builder()
                            .orientation(Orientation::Vertical)
                            .spacing(1)
                            .visible(!is_collapsed)
                            .css_classes(vec!["sidebar-folder-children".to_string()])
                            .build();

                        {
                            let fbox_c = fbox.clone();
                            let flbl_c = flbl.clone();
                            let fname_c = fname.clone();
                            let stk_c = stk.clone();
                            let nfolds_c = nfolds.clone();
                            fbtn.connect_clicked(move |btn| {
                                let next_vis = !fbox_c.is_visible();
                                fbox_c.set_visible(next_vis);
                                flbl_c.set_label(&format!(
                                    "{} {}",
                                    if next_vis { "▾" } else { "▸" },
                                    fname_c
                                ));
                                config::update(|c| {
                                    c.layout.collapsed_folders.retain(|x| x != &fname_c);
                                    if !next_vis {
                                        c.layout.collapsed_folders.push(fname_c.clone());
                                    }
                                });
                                let cur_act = stk_c.visible_child_name().map(|s| s.to_string());
                                let has_act = nfolds_c
                                    .borrow()
                                    .iter()
                                    .find(|(b, _, _)| b == btn)
                                    .map(|(_, _, ids)| {
                                        cur_act
                                            .as_deref()
                                            .map(|a| ids.iter().any(|cid| cid == a))
                                            .unwrap_or(false)
                                    })
                                    .unwrap_or(false);
                                if !next_vis && has_act {
                                    btn.add_css_class("has-active");
                                } else {
                                    btn.remove_css_class("has-active");
                                }
                            });
                        }

                        snav.append(&fbtn);
                        snav.append(&fbox);
                        cur_folder = Some((fname, fbtn, flbl, fbox, Vec::new(), None));
                    }
                } else if item == "/folder" {
                    flush_folder(&mut cur_folder, &nfolds, active_name.as_deref());
                } else if item == "---" {
                    let in_folder_box = cur_folder.is_some();
                    let sep = if is_horiz && !in_folder_box {
                        Box::builder()
                            .orientation(Orientation::Vertical)
                            .width_request(1)
                            .height_request(18)
                            .valign(gtk4::Align::Center)
                            .css_classes(vec!["sidebar-sep-vertical".to_string()])
                            .build()
                    } else {
                        Box::builder()
                            .orientation(Orientation::Horizontal)
                            .height_request(1)
                            .css_classes(vec!["sidebar-sep".to_string()])
                            .build()
                    };
                    if let Some((_, _, _, ref fbox, _, _)) = cur_folder {
                        fbox.append(&sep);
                    } else {
                        snav.append(&sep);
                    }
                } else if let Some(desc) = compiled
                    .iter()
                    .find(|m| m.id == item.as_str() && m.kind == module_api::ModuleKind::Tab)
                {
                    let is_stateful = desc.lifecycle == module_api::ModuleLifecycle::Stateful;
                    let is_loaded = handles_nav.borrow().contains_key(desc.id);

                    let btn_row = Box::builder()
                        .orientation(Orientation::Horizontal)
                        .spacing(4)
                        .halign(if is_horiz {
                            gtk4::Align::Center
                        } else {
                            gtk4::Align::Fill
                        })
                        .build();
                    let lbl = Label::builder()
                        .label(desc.title)
                        .halign(if is_horiz {
                            gtk4::Align::Center
                        } else {
                            gtk4::Align::Start
                        })
                        .hexpand(!is_horiz)
                        .ellipsize(if is_horiz {
                            gtk4::pango::EllipsizeMode::None
                        } else {
                            gtk4::pango::EllipsizeMode::End
                        })
                        .build();
                    let cur_badge = nbadges.borrow().get(desc.id).cloned();
                    let badge_lbl = Label::builder()
                        .label(cur_badge.as_deref().unwrap_or(""))
                        .halign(gtk4::Align::End)
                        .valign(gtk4::Align::Center)
                        .visible(cur_badge.is_some())
                        .css_classes(vec!["sidebar-tab-badge".to_string()])
                        .build();
                    btn_row.append(&lbl);
                    btn_row.append(&badge_lbl);
                    nblbls.borrow_mut().insert(desc.id.to_string(), badge_lbl);

                    if is_stateful {
                        let mut pip_classes = vec!["sidebar-stateful-pip".to_string()];
                        pip_classes.push(if is_loaded { "loaded" } else { "unloaded" }.to_string());
                        let pip = Box::builder()
                            .valign(gtk4::Align::Center)
                            .halign(gtk4::Align::End)
                            .css_classes(pip_classes)
                            .tooltip_text(if is_loaded {
                                "Stateful tab (running)"
                            } else {
                                "Stateful tab (idle)"
                            })
                            .build();
                        btn_row.append(&pip);
                        npips.borrow_mut().insert(desc.id.to_string(), pip);
                    }

                    let mut classes = vec!["sidebar-nav-btn".to_string()];
                    if is_stateful {
                        classes.push("stateful".to_string());
                    }
                    classes.push(if is_loaded { "loaded" } else { "unloaded" }.to_string());
                    if active_name.as_deref() == Some(desc.id) {
                        classes.push("selected".to_string());
                    }
                    let btn = Button::builder()
                        .child(&btn_row)
                        .css_classes(classes)
                        .build();
                    {
                        let stack_click = stk.clone();
                        let id_s = desc.id.to_string();
                        let h_click = handles_nav.clone();
                        let ks_click = kill_slot_nav.clone();
                        btn.connect_clicked(move |_| {
                            if stack_click.visible_child_name().as_deref() == Some(id_s.as_str())
                                && !h_click.borrow().contains_key(&id_s)
                            {
                                let cb = ks_click.borrow().clone();
                                if let Some(kill_fn) = cb {
                                    kill_fn(&id_s, true);
                                }
                            } else {
                                stack_click.set_visible_child_name(&id_s);
                            }
                        });
                    }
                    {
                        let rc = GestureClick::builder().button(3).build();
                        let id_rc = desc.id.to_string();
                        let title_rc = desc.title.to_string();
                        let h_rc = handles_nav.clone();
                        let ks_rc = kill_slot_nav.clone();
                        let stk_rc = stk.clone();
                        let guard_rc = guard_nav.clone();
                        let btn_weak = btn.downgrade();
                        rc.connect_pressed(move |_, _, _, _| {
                            let Some(parent_btn) = btn_weak.upgrade() else {
                                return;
                            };
                            let loaded_now = h_rc.borrow().contains_key(&id_rc);
                            let pop = gtk4::Popover::builder()
                                .css_classes(vec!["fav-popover".to_string()])
                                .position(if config::get().layout.side == "right" {
                                    gtk4::PositionType::Left
                                } else {
                                    gtk4::PositionType::Right
                                })
                                .autohide(true)
                                .build();
                            pop.set_parent(&parent_btn);
                            pop.connect_closed(|p| {
                                let pw = p.downgrade();
                                glib::idle_add_local_once(move || {
                                    if let Some(p) = pw.upgrade() {
                                        p.set_child(None::<&gtk4::Widget>);
                                        if p.parent().is_some() {
                                            p.unparent();
                                        }
                                    }
                                });
                            });
                            let gm = guard_rc.clone();
                            pop.connect_map(move |_| gm.set(gm.get() + 1));
                            let gu = guard_rc.clone();
                            pop.connect_unmap(move |_| {
                                let g = gu.clone();
                                glib::timeout_add_local_once(
                                    Duration::from_millis(150),
                                    move || {
                                        g.set(g.get().saturating_sub(1));
                                    },
                                );
                            });

                            let menu_box = Box::builder()
                                .orientation(Orientation::Vertical)
                                .spacing(4)
                                .build();
                            let status_txt = if loaded_now {
                                format!("{} · Running", title_rc)
                            } else if is_stateful {
                                format!("{} · Idle", title_rc)
                            } else {
                                format!("{} · Stateless", title_rc)
                            };
                            menu_box.append(
                                &Label::builder()
                                    .label(&status_txt)
                                    .halign(gtk4::Align::Start)
                                    .margin_start(4)
                                    .margin_end(4)
                                    .css_classes(vec!["plan-subnote".to_string()])
                                    .build(),
                            );

                            if loaded_now {
                                let kill_btn = Button::builder()
                                    .label("Kill Tab")
                                    .css_classes(vec!["plan-delete-menu-btn".to_string()])
                                    .build();
                                {
                                    let p = pop.clone();
                                    let id_k = id_rc.clone();
                                    let ks = ks_rc.clone();
                                    kill_btn.connect_clicked(move |_| {
                                        p.popdown();
                                        module_api::play_sound("destructive_click");
                                        let id_k = id_k.clone();
                                        let ks = ks.clone();
                                        glib::idle_add_local_once(move || {
                                            let cb = ks.borrow().clone();
                                            if let Some(kill_fn) = cb {
                                                kill_fn(&id_k, false);
                                            }
                                        });
                                    });
                                }
                                let restart_btn = Button::builder()
                                    .label("Restart Tab")
                                    .css_classes(vec!["fav-item-btn".to_string()])
                                    .build();
                                {
                                    let p = pop.clone();
                                    let id_r = id_rc.clone();
                                    let ks = ks_rc.clone();
                                    restart_btn.connect_clicked(move |_| {
                                        p.popdown();
                                        let id_r = id_r.clone();
                                        let ks = ks.clone();
                                        glib::idle_add_local_once(move || {
                                            let cb = ks.borrow().clone();
                                            if let Some(kill_fn) = cb {
                                                kill_fn(&id_r, true);
                                            }
                                        });
                                    });
                                }
                                menu_box.append(&kill_btn);
                                menu_box.append(&restart_btn);
                            } else {
                                let open_btn = Button::builder()
                                    .label("Open Tab")
                                    .css_classes(vec!["fav-item-btn".to_string()])
                                    .build();
                                {
                                    let p = pop.clone();
                                    let id_o = id_rc.clone();
                                    let st = stk_rc.clone();
                                    let ks = ks_rc.clone();
                                    open_btn.connect_clicked(move |_| {
                                        p.popdown();
                                        let id_o = id_o.clone();
                                        let st = st.clone();
                                        let ks = ks.clone();
                                        glib::idle_add_local_once(move || {
                                            if st.visible_child_name().as_deref()
                                                == Some(id_o.as_str())
                                            {
                                                let cb = ks.borrow().clone();
                                                if let Some(kill_fn) = cb {
                                                    kill_fn(&id_o, true);
                                                }
                                            } else {
                                                st.set_visible_child_name(&id_o);
                                            }
                                        });
                                    });
                                }
                                menu_box.append(&open_btn);
                            }

                            pop.set_child(Some(&menu_box));
                            pop.popup();
                        });
                        btn.add_controller(rc);
                    }
                    if let Some((_, _, _, ref fbox, ref mut child_ids, ref pop_opt)) = cur_folder {
                        fbox.append(&btn);
                        child_ids.push(desc.id.to_string());
                        if let Some(pop) = pop_opt {
                            let pop_close = pop.clone();
                            btn.connect_clicked(move |_| {
                                pop_close.popdown();
                            });
                        }
                    } else {
                        snav.append(&btn);
                    }
                    nbtns.borrow_mut().push((desc.id.to_string(), btn));
                }
            }
            flush_folder(&mut cur_folder, &nfolds, active_name.as_deref());
        })
    };

    let power_rebuild_slot: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
    let apply_tab_visibility: Rc<dyn Fn()> = {
        let rebuild_nav = rebuild_sidebar_nav.clone();
        let pwr_slot = power_rebuild_slot.clone();
        Rc::new(move || {
            let items = config::get().layout.sidebar_items;
            rebuild_nav();
            for m in modules_gen::all_modules() {
                if let Some(vis_fn) = m.on_visibility {
                    vis_fn(items.iter().any(|it| it == m.id));
                }
            }
            if let Some(rebuild_pwr) = pwr_slot.borrow().as_ref() {
                rebuild_pwr();
            }
            if !IN_LAYOUT_REBUILD.with(|c| c.get()) {
                if let Some(cb) = LAYOUT_REBUILD_GLOBAL.with(|slot| slot.borrow().clone()) {
                    cb();
                }
            }
        })
    };
    apply_tab_visibility();

    const RELOAD_IDLE_TOOLTIP: &str = "Rebuild (if source repo configured) and restart Lily Dashboard";

    let reload_lbl = Label::builder()
        .label("Reload Dashboard")
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::Center)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .max_width_chars(18)
        .css_classes(vec!["sidebar-reload-lbl".to_string()])
        .build();

    let reload_bar = gtk4::ProgressBar::builder()
        .fraction(0.0)
        .hexpand(true)
        .vexpand(true)
        .halign(gtk4::Align::Fill)
        .valign(gtk4::Align::Fill)
        .can_target(false)
        .css_classes(vec!["reload-progress-bar".to_string()])
        .build();

    let reload_overlay = gtk4::Overlay::builder()
        .hexpand(true)
        .overflow(Overflow::Hidden)
        .css_classes(vec!["reload-morph-overlay".to_string()])
        .build();
    reload_overlay.set_child(Some(&reload_bar));
    reload_overlay.add_overlay(&reload_lbl);
    reload_overlay.set_measure_overlay(&reload_lbl, true);

    let reload_btn = Button::builder()
        .child(&reload_overlay)
        .halign(gtk4::Align::Start)
        .css_classes(vec![
            "sidebar-footer-btn".to_string(),
            "reload-morph-btn".to_string(),
        ])
        .tooltip_text(RELOAD_IDLE_TOOLTIP)
        .build();

    let is_reloading = Rc::new(Cell::new(false));
    let app_for_reload = app.clone();
    let lbl_for_reload = reload_lbl.clone();
    let bar_for_reload = reload_bar.clone();
    let reloading_for_click = is_reloading.clone();
    let win_for_reload = window.clone();
    reload_btn.connect_clicked(move |btn| {
        if reloading_for_click.get() {
            return;
        }

        let repo_dir_str = config::get().paths.source_repo_dir;
        let repo_path = config::expand_path(&repo_dir_str);
        let can_build = !repo_dir_str.trim().is_empty() && repo_path.join("Cargo.toml").is_file();

        if !can_build {
            // Prebuilt binary install: morph briefly then restart the current executable cleanly
            if let Ok(exe) = std::env::current_exe() {
                reloading_for_click.set(true);
                btn.set_halign(gtk4::Align::Fill);
                btn.remove_css_class("reload-failed");
                btn.add_css_class("reloading");
                btn.add_css_class("reload-done");
                lbl_for_reload.set_halign(gtk4::Align::Center);
                lbl_for_reload.set_label("Restarting...");
                bar_for_reload.set_fraction(1.0);
                let app_q = app_for_reload.clone();
                let exe_str = exe.to_string_lossy().replace('\'', "'\\''");
                glib::timeout_add_local_once(Duration::from_millis(180), move || {
                    let _ = std::process::Command::new("sh")
                        .arg("-c")
                        .arg(format!("sleep 0.2 && '{}' &", exe_str))
                        .spawn();
                    app_q.quit();
                });
            }
            return;
        }

        enum ReloadProgressMsg {
            Phase {
                stage: String,
                detail: String,
                target_frac: f64,
                creep_cap: Option<f64>,
                reset_floor: bool,
            },
            Done(std::path::PathBuf),
            Failed(String),
        }

        let start_build: Rc<dyn Fn(Vec<module_loader::ScannedModule>)> = {
            let btn_b = btn.clone();
            let lbl_b = lbl_for_reload.clone();
            let bar_b = bar_for_reload.clone();
            let reloading_b = reloading_for_click.clone();
            let app_b = app_for_reload.clone();
            let repo_b = repo_path.clone();
            Rc::new(move |scanned_mods: Vec<module_loader::ScannedModule>| {
                let prev_halign = btn_b.halign();
                reloading_b.set(true);
                btn_b.set_halign(gtk4::Align::Fill);
                btn_b.remove_css_class("reload-failed");
                btn_b.remove_css_class("reload-done");
                btn_b.add_css_class("reloading");
                lbl_b.set_halign(gtk4::Align::Center);
                lbl_b.set_label("4% · Syncing");
                bar_b.set_fraction(0.04);

                let (tx, rx) = std::sync::mpsc::channel::<ReloadProgressMsg>();
                let repo_bg = repo_b.clone();

                std::thread::spawn(move || {
                    use std::io::{BufRead, BufReader};
                    use std::process::{Command, Stdio};
                    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
                    use std::sync::Arc;

                    let lock_packages = std::fs::read_to_string(repo_bg.join("Cargo.lock"))
                        .map(|s| s.lines().filter(|l| *l == "[[package]]").count())
                        .unwrap_or(0)
                        .max(1);

                    let backup = match module_loader::sync_modules_to_repo(&repo_bg, &scanned_mods) {
                        Ok(b) => b,
                        Err(e) => {
                            let _ = std::fs::write("/tmp/lily-reload.log", &e);
                            let _ = tx.send(ReloadProgressMsg::Failed(e));
                            return;
                        }
                    };

                    let _ = tx.send(ReloadProgressMsg::Phase {
                        stage: "Cargo".to_string(),
                        detail: "Starting release build...".to_string(),
                        target_frac: 0.08,
                        creep_cap: Some(0.14),
                        reset_floor: false,
                    });

                    let run_cargo_streaming = |offline: bool| -> Result<(bool, Vec<String>), String> {
                        let mut cmd = Command::new("cargo");
                        cmd.args([
                            "build",
                            "--release",
                            "--message-format=json-render-diagnostics",
                        ]);
                        if offline {
                            cmd.arg("--offline");
                        }
                        cmd.current_dir(&repo_bg)
                            .stdout(Stdio::piped())
                            .stderr(Stdio::piped());

                        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
                        let stdout = child
                            .stdout
                            .take()
                            .ok_or_else(|| "Missing cargo stdout pipe".to_string())?;
                        let stderr = child
                            .stderr
                            .take()
                            .ok_or_else(|| "Missing cargo stderr pipe".to_string())?;

                        let compiling_self = Arc::new(AtomicBool::new(false));
                        let artifacts_seen = Arc::new(AtomicUsize::new(0));
                        let compiled_deps = Arc::new(AtomicUsize::new(0));

                        let tx_err = tx.clone();
                        let self_err = Arc::clone(&compiling_self);
                        let seen_err = Arc::clone(&artifacts_seen);
                        let deps_err = Arc::clone(&compiled_deps);
                        let stderr_handle = std::thread::spawn(move || -> Vec<String> {
                            let mut lines = Vec::new();
                            let mut downloads = 0usize;
                            let reader = BufReader::new(stderr);
                            for line in reader.lines().map_while(Result::ok) {
                                let trimmed = line.trim();
                                if trimmed.starts_with("Updating ") || trimmed.starts_with("Locking ") {
                                    let _ = tx_err.send(ReloadProgressMsg::Phase {
                                        stage: "Resolve".to_string(),
                                        detail: trimmed.to_string(),
                                        target_frac: 0.12,
                                        creep_cap: Some(0.18),
                                        reset_floor: false,
                                    });
                                } else if trimmed.starts_with("Downloading ") {
                                    downloads += 1;
                                    let frac = (0.12 + (downloads as f64) * 0.015).min(0.24);
                                    let _ = tx_err.send(ReloadProgressMsg::Phase {
                                        stage: format!("Fetch {}", downloads),
                                        detail: trimmed.to_string(),
                                        target_frac: frac,
                                        creep_cap: Some(0.26),
                                        reset_floor: false,
                                    });
                                } else if let Some(rest) = trimmed.strip_prefix("Compiling ") {
                                    let crate_name = rest.split_whitespace().next().unwrap_or("crate");
                                    if crate_name == "lily-dashboard" {
                                        self_err.store(true, Ordering::Relaxed);
                                        let base = if deps_err.load(Ordering::Relaxed) > 0 {
                                            0.80
                                        } else {
                                            0.30
                                        };
                                        let _ = tx_err.send(ReloadProgressMsg::Phase {
                                            stage: "Compile".to_string(),
                                            detail: "Compiling & linking lily-dashboard (release)".to_string(),
                                            target_frac: base,
                                            creep_cap: Some(0.95),
                                            reset_floor: false,
                                        });
                                    } else {
                                        let seen = seen_err.load(Ordering::Relaxed);
                                        let denom = lock_packages.max(seen).max(1) as f64;
                                        let frac = 0.16 + 0.62 * (seen as f64 / denom).clamp(0.0, 1.0);
                                        let _ = tx_err.send(ReloadProgressMsg::Phase {
                                            stage: crate_name.to_string(),
                                            detail: trimmed.to_string(),
                                            target_frac: frac,
                                            creep_cap: Some((frac + 0.04).min(0.79)),
                                            reset_floor: false,
                                        });
                                    }
                                } else if trimmed.starts_with("Finished ") {
                                    let _ = tx_err.send(ReloadProgressMsg::Phase {
                                        stage: "Finish".to_string(),
                                        detail: trimmed.to_string(),
                                        target_frac: 0.98,
                                        creep_cap: Some(0.99),
                                        reset_floor: false,
                                    });
                                }
                                lines.push(line);
                            }
                            lines
                        });

                        let reader = BufReader::new(stdout);
                        for line in reader.lines().map_while(Result::ok) {
                            let Ok(val) = serde_json::from_str::<serde_json::Value>(&line) else {
                                continue;
                            };
                            match val.get("reason").and_then(|r| r.as_str()) {
                                Some("compiler-artifact") => {
                                    let seen = artifacts_seen.fetch_add(1, Ordering::Relaxed) + 1;
                                    let fresh = val
                                        .get("fresh")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(false);
                                    let target_name = val
                                        .get("target")
                                        .and_then(|t| t.get("name"))
                                        .and_then(|n| n.as_str())
                                        .unwrap_or("");
                                    if !fresh && target_name != "lily-dashboard" {
                                        compiled_deps.fetch_add(1, Ordering::Relaxed);
                                    }
                                    if target_name == "lily-dashboard" {
                                        let _ = tx.send(ReloadProgressMsg::Phase {
                                            stage: "Ready".to_string(),
                                            detail: "Built lily-dashboard binary".to_string(),
                                            target_frac: 0.98,
                                            creep_cap: Some(0.99),
                                            reset_floor: false,
                                        });
                                    } else if !compiling_self.load(Ordering::Relaxed) {
                                        let denom = lock_packages.max(seen).max(1) as f64;
                                        let ratio = (seen as f64 / denom).clamp(0.0, 1.0);
                                        if !fresh {
                                            let frac = 0.16 + 0.62 * ratio;
                                            let stage_name = if target_name.is_empty() {
                                                "Build".to_string()
                                            } else {
                                                target_name.to_string()
                                            };
                                            let _ = tx.send(ReloadProgressMsg::Phase {
                                                stage: stage_name.clone(),
                                                detail: format!(
                                                    "Compiled {} ({}/{})",
                                                    stage_name,
                                                    seen,
                                                    lock_packages.max(seen)
                                                ),
                                                target_frac: frac,
                                                creep_cap: Some((frac + 0.04).min(0.79)),
                                                reset_floor: false,
                                            });
                                        } else if seen == 1 || seen % 15 == 0 {
                                            let frac = 0.10 + 0.18 * ratio;
                                            let _ = tx.send(ReloadProgressMsg::Phase {
                                                stage: "Deps".to_string(),
                                                detail: format!(
                                                    "Verified {}/{} cached crates",
                                                    seen,
                                                    lock_packages.max(seen)
                                                ),
                                                target_frac: frac,
                                                creep_cap: Some(0.28),
                                                reset_floor: false,
                                            });
                                        }
                                    }
                                }
                                Some("build-finished") => {
                                    if val.get("success").and_then(|v| v.as_bool()) == Some(true) {
                                        let _ = tx.send(ReloadProgressMsg::Phase {
                                            stage: "Restart".to_string(),
                                            detail: "Build succeeded".to_string(),
                                            target_frac: 1.0,
                                            creep_cap: None,
                                            reset_floor: false,
                                        });
                                    }
                                }
                                _ => {}
                            }
                        }

                        let stderr_lines = stderr_handle.join().unwrap_or_default();
                        let status = child.wait().map_err(|e| e.to_string())?;
                        Ok((status.success(), stderr_lines))
                    };

                    let target_bin = repo_bg.join("target/release/lily-dashboard");
                    let fail_with_lines = |lines: &[String], first_err: Option<&str>| {
                        module_loader::restore_backup(&repo_bg, &backup);
                        let stderr = if lines.is_empty() {
                            first_err.unwrap_or("Build failed").to_string()
                        } else {
                            lines.join("\n")
                        };
                        let _ = std::fs::write("/tmp/lily-reload.log", &stderr);
                        let last = stderr
                            .lines()
                            .rev()
                            .find(|l| !l.trim().is_empty())
                            .unwrap_or("See /tmp/lily-reload.log")
                            .to_string();
                        ReloadProgressMsg::Failed(last)
                    };

                    let msg = match run_cargo_streaming(false) {
                        Ok((true, _)) => ReloadProgressMsg::Done(target_bin),
                        Ok((false, lines))
                            if lines.iter().any(|l| {
                                l.contains("error[E") || l.contains("aborting due to")
                            }) =>
                        {
                            fail_with_lines(&lines, None)
                        }
                        first => {
                            let first_err = first.as_ref().err().cloned();
                            let _ = tx.send(ReloadProgressMsg::Phase {
                                stage: "Offline".to_string(),
                                detail: "Retrying with --offline".to_string(),
                                target_frac: 0.12,
                                creep_cap: Some(0.25),
                                reset_floor: true,
                            });
                            match run_cargo_streaming(true) {
                                Ok((true, _)) => ReloadProgressMsg::Done(target_bin),
                                Ok((false, lines)) => fail_with_lines(&lines, first_err.as_deref()),
                                Err(e) => {
                                    module_loader::restore_backup(&repo_bg, &backup);
                                    let msg = format!(
                                        "Failed to invoke cargo ({:?}): {}",
                                        first_err, e
                                    );
                                    let _ = std::fs::write("/tmp/lily-reload.log", &msg);
                                    ReloadProgressMsg::Failed(msg)
                                }
                            }
                        }
                    };
                    let _ = tx.send(msg);
                });

                let app_quit = app_b.clone();
                let lbl_status = lbl_b.clone();
                let bar_status = bar_b.clone();
                let btn_status = btn_b.clone();
                let reloading_done = reloading_b.clone();

                let mut displayed_frac = 0.04_f64;
                let mut target_frac = 0.06_f64;
                let mut creep_cap = Some(0.10_f64);
                let mut stage = "Syncing".to_string();
                let mut detail = "Syncing modules...".to_string();
                let started = std::time::Instant::now();

                glib::timeout_add_local(Duration::from_millis(40), move || {
                    while let Ok(msg) = rx.try_recv() {
                        match msg {
                            ReloadProgressMsg::Phase {
                                stage: s,
                                detail: d,
                                target_frac: tf,
                                creep_cap: cc,
                                reset_floor,
                            } => {
                                stage = s;
                                detail = d;
                                creep_cap = cc;
                                if reset_floor {
                                    target_frac = tf;
                                    displayed_frac = displayed_frac.min(tf);
                                } else {
                                    target_frac = target_frac.max(tf);
                                }
                            }
                            ReloadProgressMsg::Done(bin_path) => {
                                bar_status.set_fraction(1.0);
                                btn_status.add_css_class("reload-done");
                                lbl_status.set_label("100% · Restart");
                                btn_status.set_tooltip_text(Some(
                                    "Build complete — restarting Lily Dashboard",
                                ));
                                let app_q = app_quit.clone();
                                glib::timeout_add_local_once(
                                    Duration::from_millis(220),
                                    move || {
                                        let bin_str =
                                            bin_path.to_string_lossy().replace('\'', "'\\''");
                                        let _ = std::process::Command::new("sh")
                                            .arg("-c")
                                            .arg(format!("sleep 0.2 && '{}' &", bin_str))
                                            .spawn();
                                        app_q.quit();
                                    },
                                );
                                return glib::ControlFlow::Break;
                            }
                            ReloadProgressMsg::Failed(err_line) => {
                                btn_status.remove_css_class("reloading");
                                btn_status.add_css_class("reload-failed");
                                bar_status.set_fraction(1.0);
                                lbl_status.set_label("Build failed");
                                btn_status.set_tooltip_text(Some(&format!(
                                    "Build failed (log: /tmp/lily-reload.log): {}",
                                    err_line
                                )));
                                let lbl_reset = lbl_status.clone();
                                let bar_reset = bar_status.clone();
                                let btn_reset = btn_status.clone();
                                let rel_reset = reloading_done.clone();
                                glib::timeout_add_local_once(
                                    Duration::from_millis(2800),
                                    move || {
                                        btn_reset.remove_css_class("reload-failed");
                                        bar_reset.set_fraction(0.0);
                                        lbl_reset.set_halign(gtk4::Align::Start);
                                        lbl_reset.set_label("Reload Dashboard");
                                        btn_reset.set_halign(prev_halign);
                                        btn_reset.set_tooltip_text(Some(RELOAD_IDLE_TOOLTIP));
                                        rel_reset.set(false);
                                    },
                                );
                                return glib::ControlFlow::Break;
                            }
                        }
                    }

                    displayed_frac += (target_frac - displayed_frac) * 0.24;
                    if let Some(cap) = creep_cap {
                        if displayed_frac < cap {
                            displayed_frac += (cap - displayed_frac) * 0.008;
                        }
                    }
                    let clamped = displayed_frac.clamp(0.0, 1.0);
                    let display_stage = if stage == "Compile" && clamped >= 0.72 {
                        "Link"
                    } else {
                        stage.as_str()
                    };
                    bar_status.set_fraction(clamped);
                    lbl_status.set_label(&format!(
                        "{}% · {}",
                        (clamped * 100.0).round() as u32,
                        display_stage
                    ));
                    btn_status.set_tooltip_text(Some(&format!(
                        "{} ({:.1}s)",
                        detail,
                        started.elapsed().as_secs_f64()
                    )));
                    glib::ControlFlow::Continue
                });
            })
        };

        let scan = module_loader::scan_modules(&repo_path);
        if scan.untrusted.is_empty() {
            start_build(scan.modules);
            return;
        }

        // Third-party / modified module trust gate!
        let dlg = gtk4::Window::builder()
            .title("Third-Party Module Warning")
            .modal(true)
            .default_width(480)
            .resizable(false)
            .css_classes(vec!["trust-dialog-win".to_string()])
            .build();
        if win_for_reload.is_visible() {
            dlg.set_transient_for(Some(&win_for_reload));
        } else {
            let shell_parent = ACTIVE_SHELL_GLOBAL.with(|slot| {
                slot.borrow().as_ref().and_then(|st| {
                    st.handle
                        .windows
                        .iter()
                        .find(|w| w.is_visible())
                        .cloned()
                })
            });
            if let Some(ref sp) = shell_parent {
                dlg.set_transient_for(Some(sp));
            }
        }
        let vbox = Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(10)
            .css_classes(vec!["trust-dialog-box".to_string()])
            .build();

        vbox.append(
            &Label::builder()
                .label("Warning: You are about to load a third-party module")
                .halign(gtk4::Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-h1".to_string()])
                .build(),
        );
        vbox.append(
            &Label::builder()
                .label("These are raw Rust code and therefore have access to your entire PC (at compile time and runtime). Only continue if you have read and trust the source code:")
                .halign(gtk4::Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-body".to_string()])
                .build(),
        );

        let list_card = Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(6)
            .css_classes(vec!["sys-card".to_string()])
            .build();
        for um in &scan.untrusted {
            let deps_txt = if um.dashpendencies.is_empty() {
                "no extra crates".to_string()
            } else {
                um.dashpendencies
                    .iter()
                    .map(|(k, v)| format!("{} = {}", k, v))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let kind_tag = if um.kind == "tab" {
                String::new()
            } else {
                format!(" [{}]", um.kind)
            };
            list_card.append(
                &Label::builder()
                    .label(&format!(
                        "• modules/{}{}  [{}…]\n  deps: {}",
                        um.file_name,
                        kind_tag,
                        &um.sha256[..12.min(um.sha256.len())],
                        deps_txt
                    ))
                    .halign(gtk4::Align::Start)
                    .wrap(true)
                    .xalign(0.0)
                    .css_classes(vec!["plan-subnote".to_string()])
                    .build(),
            );
        }
        vbox.append(&list_card);

        vbox.append(
            &Label::builder()
                .label(&format!(
                    "To continue, write:  {}  and press Enter.\n(Or write \"{}\" to disable this warning permanently.)",
                    module_loader::CONFIRM_PHRASE,
                    module_loader::CONFIRM_PHRASE_PERMANENT
                ))
                .halign(gtk4::Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-body".to_string()])
                .build(),
        );

        let phrase_entry = gtk4::Entry::builder()
            .placeholder_text(module_loader::CONFIRM_PHRASE)
            .hexpand(true)
            .build();
        let err_lbl = Label::builder()
            .label("")
            .halign(gtk4::Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .visible(false)
            .build();
        vbox.append(&phrase_entry);
        vbox.append(&err_lbl);

        let btn_row = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .halign(gtk4::Align::End)
            .build();
        let cancel_btn = Button::builder()
            .label("Cancel")
            .css_classes(vec!["fav-item-btn".to_string()])
            .build();
        let confirm_btn = Button::builder()
            .label("Trust & Rebuild")
            .css_classes(vec!["primary-btn".to_string()])
            .build();

        let dlg_cancel = dlg.clone();
        cancel_btn.connect_clicked(move |_| dlg_cancel.close());

        let do_confirm: Rc<dyn Fn()> = {
            let pe = phrase_entry.clone();
            let el = err_lbl.clone();
            let dlg_c = dlg.clone();
            let untrusted = scan.untrusted.clone();
            let all_mods = scan.modules.clone();
            let sb = start_build.clone();
            Rc::new(move || {
                let typed = pe.text().trim().to_string();
                let perm = typed == module_loader::CONFIRM_PHRASE_PERMANENT;
                if perm || typed == module_loader::CONFIRM_PHRASE {
                    if perm {
                        module_loader::trust_all_permanently();
                    } else {
                        module_loader::trust_modules(&untrusted);
                    }
                    config::update(|c| {
                        for um in &untrusted {
                            if um.kind == "tab" && !c.layout.sidebar_items.iter().any(|x| x == &um.id)
                            {
                                c.layout.sidebar_items.push(um.id.clone());
                            }
                        }
                    });
                    dlg_c.close();
                    sb(all_mods.clone());
                } else {
                    el.set_label(&format!(
                        "Exact phrase required: {}",
                        module_loader::CONFIRM_PHRASE
                    ));
                    el.set_visible(true);
                }
            })
        };
        {
            let dc = do_confirm.clone();
            confirm_btn.connect_clicked(move |_| dc());
        }
        {
            let dc = do_confirm.clone();
            phrase_entry.connect_activate(move |_| dc());
        }

        btn_row.append(&cancel_btn);
        btn_row.append(&confirm_btn);
        vbox.append(&btn_row);
        dlg.set_child(Some(&vbox));
        dlg.present();
        phrase_entry.grab_focus();
    });

    // 3-button Session row: Load | Save | Auto-save toggle (OFF by default to avoid SSD wear)
    let session_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(4)
        .homogeneous(true)
        .margin_start(8)
        .margin_end(8)
        .margin_top(4)
        .margin_bottom(2)
        .build();

    let sess_load_lbl = Label::builder()
        .label("󰦛")
        .css_classes(vec!["power-btn-lbl".to_string()])
        .build();
    let sess_load_btn = Button::builder()
        .child(&sess_load_lbl)
        .css_classes(vec!["power-btn".to_string()])
        .tooltip_text("Load saved session")
        .build();
    {
        let lbl_fb = sess_load_lbl.clone();
        sess_load_btn.connect_clicked(move |_| {
            let count = session::restore_previous_session();
            if count > 0 {
                lbl_fb.set_label(&format!("{}✓", count));
            } else {
                lbl_fb.set_label("–");
            }
            let lbl_reset = lbl_fb.clone();
            glib::timeout_add_local_once(Duration::from_millis(1400), move || {
                lbl_reset.set_label("󰦛");
            });
        });
    }

    let sess_save_lbl = Label::builder()
        .label("󰆓")
        .css_classes(vec!["power-btn-lbl".to_string()])
        .build();
    let sess_save_btn = Button::builder()
        .child(&sess_save_lbl)
        .css_classes(vec!["power-btn".to_string()])
        .tooltip_text("Save current session now")
        .build();
    {
        let lbl_fb = sess_save_lbl.clone();
        sess_save_btn.connect_clicked(move |_| {
            let count = session::save_session_now();
            if count > 0 {
                lbl_fb.set_label(&format!("{}✓", count));
            } else {
                lbl_fb.set_label("–");
            }
            let lbl_reset = lbl_fb.clone();
            glib::timeout_add_local_once(Duration::from_millis(1400), move || {
                lbl_reset.set_label("󰆓");
            });
        });
    }

    let auto_on_init = session::is_auto_save_enabled();
    let sess_auto_lbl = Label::builder()
        .label("󰁪")
        .css_classes(vec!["power-btn-lbl".to_string()])
        .build();
    let sess_auto_btn = Button::builder()
        .child(&sess_auto_lbl)
        .css_classes(if auto_on_init {
            vec!["power-btn".to_string(), "active".to_string()]
        } else {
            vec!["power-btn".to_string()]
        })
        .tooltip_text(if auto_on_init {
            "Auto-save session: ON (saves every 30s on layout change)"
        } else {
            "Auto-save session: OFF (manual save only)"
        })
        .build();
    sess_auto_btn.connect_clicked(move |btn| {
        let next = !session::is_auto_save_enabled();
        session::set_auto_save_enabled(next);
        if next {
            btn.add_css_class("active");
            btn.set_tooltip_text(Some(
                "Auto-save session: ON (saves every 30s on layout change)",
            ));
        } else {
            btn.remove_css_class("active");
            btn.set_tooltip_text(Some("Auto-save session: OFF (manual save only)"));
        }
    });

    session_row.append(&sess_load_btn);
    session_row.append(&sess_save_btn);
    session_row.append(&sess_auto_btn);

    // Modular 1–3 button Power row (Shutdown, Reboot, Log Out, Suspend, Lock, or Dropdown Menu)
    let power_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(4)
        .homogeneous(true)
        .margin_start(6)
        .margin_end(6)
        .margin_top(2)
        .margin_bottom(14)
        .build();

    let rebuild_power_row: Rc<dyn Fn()> = {
        let p_row = power_row.clone();
        let p_guard = popover_guard.clone();
        Rc::new(move || {
            while let Some(child) = p_row.first_child() {
                p_row.remove(&child);
            }

            let pcfg = config::get().power;
            let count = pcfg.count.clamp(1, 3);
            let armed_slot: Rc<Cell<Option<usize>>> = Rc::new(Cell::new(None));
            let armed_gen: Rc<Cell<u64>> = Rc::new(Cell::new(0));
            let slot_widgets: Rc<RefCell<Vec<(Button, Label, &'static str)>>> =
                Rc::new(RefCell::new(Vec::new()));

            let action_meta = |act: &str| -> (&'static str, &'static str, bool) {
                match act {
                    "shutdown" => ("", "Power Off (click again to confirm)", true),
                    "reboot" => ("󰜉", "Reboot (click again to confirm)", true),
                    "logout" => ("󰍃", "Log Out (click again to confirm)", true),
                    "suspend" => ("󰤄", "Suspend", false),
                    "lock" => ("󰌾", "Lock Screen", false),
                    "menu" => (" ▾", "Power Menu", false),
                    _ => ("", "Power Off (click again to confirm)", true),
                }
            };

            for idx in 0..count {
                let act = pcfg.slots[idx].clone();
                let (icon, tip, needs_confirm) = action_meta(&act);
                let lbl = Label::builder()
                    .label(icon)
                    .css_classes(vec!["power-btn-lbl".to_string()])
                    .build();
                let btn = Button::builder()
                    .child(&lbl)
                    .css_classes(vec!["power-btn".to_string()])
                    .tooltip_text(tip)
                    .build();

                slot_widgets
                    .borrow_mut()
                    .push((btn.clone(), lbl.clone(), icon));

                if act == "menu" {
                    let guard_m = p_guard.clone();
                    let pcfg_m = pcfg.clone();
                    let btn_weak = btn.downgrade();
                    btn.connect_clicked(move |_| {
                        let Some(parent_btn) = btn_weak.upgrade() else {
                            return;
                        };
                        let pop = gtk4::Popover::builder()
                            .css_classes(vec!["fav-popover".to_string()])
                            .autohide(true)
                            .build();
                        pop.set_parent(&parent_btn);
                        pop.connect_closed(|p| {
                            let pw = p.downgrade();
                            glib::idle_add_local_once(move || {
                                if let Some(p) = pw.upgrade() {
                                    p.unparent();
                                }
                            });
                        });
                        let gm = guard_m.clone();
                        pop.connect_map(move |_| gm.set(gm.get() + 1));
                        let gu = guard_m.clone();
                        pop.connect_unmap(move |_| {
                            let g = gu.clone();
                            glib::timeout_add_local_once(Duration::from_millis(150), move || {
                                g.set(g.get().saturating_sub(1));
                            });
                        });

                        let menu_box = Box::builder()
                            .orientation(Orientation::Vertical)
                            .spacing(4)
                            .build();

                        let items: &[(&str, &str, bool, bool)] = &[
                            ("lock", "󰌾  Lock", pcfg_m.menu_lock, false),
                            ("suspend", "󰤄  Suspend", pcfg_m.menu_suspend, false),
                            ("logout", "󰍃  Log Out", pcfg_m.menu_logout, true),
                            ("reboot", "󰜉  Reboot", pcfg_m.menu_reboot, true),
                            ("shutdown", "  Shutdown", pcfg_m.menu_shutdown, true),
                        ];

                        let mut added = 0;
                        for &(act_key, title, enabled, destructive) in items {
                            if !enabled {
                                continue;
                            }
                            added += 1;
                            let item_btn = Button::builder()
                                .label(title)
                                .css_classes(vec![if destructive {
                                    "plan-delete-menu-btn".to_string()
                                } else {
                                    "fav-hide-btn".to_string()
                                }])
                                .build();
                            let armed_item = Rc::new(Cell::new(false));
                            let pop_w = pop.downgrade();
                            item_btn.connect_clicked(move |b| {
                                if destructive && !armed_item.get() {
                                    armed_item.set(true);
                                    b.set_label(&format!("Sure? {}", title));
                                    let ai = armed_item.clone();
                                    let br = b.clone();
                                    glib::timeout_add_local_once(
                                        Duration::from_secs(3),
                                        move || {
                                            if ai.get() {
                                                ai.set(false);
                                                br.set_label(title);
                                            }
                                        },
                                    );
                                    return;
                                }
                                if let Some(p) = pop_w.upgrade() {
                                    p.popdown();
                                }
                                config::run_power_action(act_key);
                            });
                            menu_box.append(&item_btn);
                        }

                        if added == 0 {
                            menu_box.append(
                                &Label::builder()
                                    .label("No menu actions enabled")
                                    .css_classes(vec!["plan-subnote".to_string()])
                                    .margin_top(4)
                                    .margin_bottom(4)
                                    .build(),
                            );
                        }

                        pop.set_child(Some(&menu_box));
                        pop.popup();
                    });
                } else if needs_confirm {
                    let armed_c = armed_slot.clone();
                    let gen_c = armed_gen.clone();
                    let all_w = slot_widgets.clone();
                    let act_s = act.clone();
                    let my_btn = btn.clone();
                    let my_lbl = lbl.clone();
                    btn.connect_clicked(move |_| {
                        if armed_c.get() == Some(idx) {
                            armed_c.set(None);
                            my_lbl.set_label(icon);
                            my_btn.remove_css_class("armed");
                            config::run_power_action(&act_s);
                            return;
                        }
                        armed_c.set(Some(idx));
                        let my_gen = gen_c.get().wrapping_add(1);
                        gen_c.set(my_gen);

                        for (i, (ob, ol, oicon)) in all_w.borrow().iter().enumerate() {
                            if i == idx {
                                ol.set_label("Sure?");
                                ob.add_css_class("armed");
                            } else {
                                ol.set_label(oicon);
                                ob.remove_css_class("armed");
                            }
                        }

                        let ar = armed_c.clone();
                        let gr = gen_c.clone();
                        let br = my_btn.clone();
                        let lr = my_lbl.clone();
                        glib::timeout_add_local_once(Duration::from_secs(3), move || {
                            if gr.get() == my_gen && ar.get() == Some(idx) {
                                ar.set(None);
                                lr.set_label(icon);
                                br.remove_css_class("armed");
                            }
                        });
                    });
                } else {
                    let act_s = act.clone();
                    btn.connect_clicked(move |_| {
                        config::run_power_action(&act_s);
                    });
                }

                p_row.append(&btn);
            }
        })
    };
    *power_rebuild_slot.borrow_mut() = Some(rebuild_power_row.clone());
    rebuild_power_row();

    // Create the weather tab AND the compact sidebar weather button
    let (weather_page, weather_sidebar_btn) = weather::build_weather_ui(&stack);

    // Add to stack using `add_named`.
    // Using `add_named` (no title provided) tells GTK to intentionally HIDE it from the default text sidebar list!
    stack.add_named(&weather_page, Some("weather"));

    let weather_clock_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(4)
        .build();

    let format_now = || {
        glib::DateTime::now_local()
            .ok()
            .and_then(|dt| dt.format("%H:%M").ok())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "--:--".to_string())
    };
    let format_today_tip = || {
        let date_str = glib::DateTime::now_local()
            .ok()
            .and_then(|dt| dt.format("%a %d %b %Y").ok())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let cfg = config::get();
        if cfg.tools.clock_click_mode == "custom" && !cfg.tools.clock_click_cmd.trim().is_empty() {
            format!(
                "{}\nLeft-click: Custom clock action | Right-click: Open Calendar",
                date_str
            )
        } else {
            format!("{}\nClick: Open Calendar", date_str)
        }
    };

    let clock_lbl = Label::builder()
        .label(&format_now())
        .css_classes(vec!["sidebar-clock-lbl".to_string()])
        .build();

    let clock_btn = Button::builder()
        .child(&clock_lbl)
        .halign(gtk4::Align::End)
        .hexpand(true)
        .valign(gtk4::Align::Center)
        .css_classes(vec!["sidebar-footer-btn".to_string()])
        .tooltip_text(&format_today_tip())
        .build();

    // Left-click clock: run configured custom command or open built-in Calendar tab
    {
        let stack_clk = stack.clone();
        clock_btn.connect_clicked(move |_| {
            let cfg = config::get();
            if cfg.tools.clock_click_mode == "custom"
                && !cfg.tools.clock_click_cmd.trim().is_empty()
            {
                let _ = std::process::Command::new("sh")
                    .args(["-c", &cfg.tools.clock_click_cmd])
                    .spawn();
            } else {
                stack_clk.set_visible_child_name("calendar");
            }
        });
    }

    // Right-click clock: jump straight to the Calendar tab
    {
        let stack_cal = stack.clone();
        let rc_cal = GestureClick::builder().button(3).build();
        rc_cal.connect_pressed(move |_, _, _, _| {
            stack_cal.set_visible_child_name("calendar");
        });
        clock_btn.add_controller(rc_cal);
    }

    let clock_tick_lbl = clock_lbl.clone();
    let clock_tick_btn = clock_btn.clone();
    glib::timeout_add_seconds_local(5, move || {
        clock_tick_lbl.set_label(&format_now());
        clock_tick_btn.set_tooltip_text(Some(&format_today_tip()));
        glib::ControlFlow::Continue
    });

    weather_clock_row.append(&weather_sidebar_btn);
    weather_clock_row.append(&clock_btn);

    let footer_box = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(2)
        .margin_start(6)
        .margin_end(6)
        .margin_bottom(8)
        .build();
    footer_box.append(&weather_clock_row);
    footer_box.append(&reload_btn);

    // Waybar replacements inside sidebar: Tray + Mouse Battery/Notifications
    let workspaces_widget = tray::build_workspaces_widget();
    let tray_widget = tray::build_system_tray();
    let status_strip = tray::build_status_strip();
    let tray_group = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(2)
        .build();
    tray_group.append(&tray_widget);
    tray_group.append(&status_strip);

    let power_group = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(2)
        .build();
    power_group.append(&session_row);
    power_group.append(&power_row);

    let detail_host = Box::builder()
        .orientation(Orientation::Horizontal)
        .vexpand(true)
        .visible(false)
        .build();

    let custom_root = gtk4::Fixed::new();
    let drawer_stage = gtk4::Fixed::builder()
        .css_classes(vec!["dash-hibernated".to_string()])
        .build();
    let custom_backdrop_slot = Box::builder()
        .orientation(Orientation::Horizontal)
        .can_target(false)
        .visible(false)
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::Start)
        .build();
    let custom_overlay_slot = Box::builder()
        .orientation(Orientation::Horizontal)
        .can_target(false)
        .visible(false)
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::Start)
        .build();
    let custom_shader_overlay = gtk4::Overlay::builder()
        .hexpand(true)
        .vexpand(true)
        .build();
    custom_shader_overlay.set_child(Some(&custom_backdrop_slot));
    custom_shader_overlay.add_overlay(&drawer_stage);
    custom_shader_overlay.set_measure_overlay(&drawer_stage, true);
    custom_shader_overlay.add_overlay(&custom_overlay_slot);
    custom_shader_overlay.set_measure_overlay(&custom_overlay_slot, false);
    let custom_grade_bin = shaders::ColorGradeBin::new();
    custom_grade_bin.set_hexpand(true);
    custom_grade_bin.set_vexpand(true);
    custom_grade_bin.set_allow_post_process(true);
    custom_grade_bin.set_child(Some(&custom_shader_overlay));

    let drawer_stage_anim = Box::builder()
        .orientation(Orientation::Horizontal)
        .css_classes(vec!["layout-drawer-stage".to_string()])
        .build();
    drawer_stage_anim.append(&custom_grade_bin);

    let mut slot_wrappers_map: std::collections::HashMap<layout::SlotId, Box> =
        std::collections::HashMap::new();
    for &sid in layout::SlotId::ALL {
        if sid == layout::SlotId::Trigger {
            continue;
        }
        let wrap = Box::builder()
            .orientation(Orientation::Vertical)
            .overflow(Overflow::Hidden)
            .css_classes(vec![
                "layout-block".to_string(),
                sid.css_class().to_string(),
            ])
            .build();
        slot_wrappers_map.insert(sid, wrap);
    }
    let slot_wrappers = Rc::new(slot_wrappers_map);
    SLOT_WRAPPERS_GLOBAL.with(|slot| *slot.borrow_mut() = Some(slot_wrappers.clone()));
    let detail_block_allowed = Rc::new(Cell::new(true));

    // Add everything to the sidebar column in order (module list scrolls; bottom chrome stays pinned!)
    sidebar_column.append(&sidebar_nav_scroll);
    sidebar_column.append(&tray_group);
    sidebar_column.append(&power_group);
    sidebar_column.append(&footer_box);

    let is_hovered = Rc::new(Cell::new(false));
    let is_open = Rc::new(Cell::new(false));
    let is_closing = Rc::new(Cell::new(false));

    let trigger_wrapper = Box::builder()
        .css_classes(vec!["trigger-wrapper".to_string()])
        .valign(gtk4::Align::Center)
        .build();

    let trigger_btn = Button::builder()
        .css_classes(vec!["trigger-btn".to_string()])
        .valign(gtk4::Align::Center)
        .can_target(false)
        .build();

    trigger_wrapper.append(&trigger_btn);

    let set_open_slot: Rc<RefCell<Option<Rc<dyn Fn(bool)>>>> = Rc::new(RefCell::new(None));
    let close_drawer_cb: Rc<dyn Fn()> = {
        let so_c = set_open_slot.clone();
        let btn_c = trigger_btn.clone();
        let open_c = is_open.clone();
        Rc::new(move || {
            if let Some(cb) = so_c.borrow().clone() {
                cb(false);
            } else if open_c.get() {
                btn_c.emit_clicked();
            }
        })
    };

    // Quick Capture, Color Picker & optional Vim Mode pill on the right side of the top bar
    let vim_mode_badge = Label::builder()
        .label("NRM")
        .css_classes(vec!["vim-mode-pill".to_string()])
        .valign(gtk4::Align::Center)
        .tooltip_text("Vim Mode: NRM (Normal) / INS (Insert — Esc to exit)")
        .visible(false)
        .build();
    {
        let top_tools = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(5)
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::Center)
            .build();

        let sticky_btn = Button::builder()
            .label("󰠮")
            .css_classes(vec!["top-tool-btn".to_string()])
            .tooltip_text("New Sticky Note (only visible while dashboard is open)")
            .build();
        let stickies_new = stickies_handle.clone();
        sticky_btn.connect_clicked(move |_| {
            stickies_new.new_sticky();
        });

        let cap_btn = Button::builder()
            .label("󰄀")
            .css_classes(vec!["top-tool-btn".to_string()])
            .tooltip_text("Screenshot\nLeft-click: Region / Editor  •  Right-click: Active Monitor")
            .build();
        let close_cap_l = close_drawer_cb.clone();
        cap_btn.connect_clicked(move |_| {
            module_api::launch_capture(module_api::CaptureMode::RegionEditor, &close_cap_l);
        });
        let cap_rc = GestureClick::builder().button(3).build();
        let close_cap_r = close_drawer_cb.clone();
        cap_rc.connect_pressed(move |_, _, _, _| {
            module_api::launch_capture(module_api::CaptureMode::Monitor, &close_cap_r);
        });
        cap_btn.add_controller(cap_rc);

        let picker_btn = Button::builder()
            .label("󰈊")
            .css_classes(vec!["top-tool-btn".to_string()])
            .tooltip_text("Color Picker (copies #hex to clipboard)")
            .build();
        let close_pick = close_drawer_cb.clone();
        picker_btn.connect_clicked(move |_| {
            module_api::launch_color_picker(&close_pick);
        });

        top_tools.append(&vim_mode_badge);
        top_tools.append(&sticky_btn);
        top_tools.append(&cap_btn);
        top_tools.append(&picker_btn);
        workspaces_widget.append(&top_tools);
    }

    // ==========================================
    // DYNAMIC MODULAR TAB REGISTRY (`modules/*.rs`)
    // ==========================================
    let compiled_modules = modules_gen::all_modules();
    let module_slots: Rc<std::collections::HashMap<String, Box>> = {
        let mut map = std::collections::HashMap::new();
        for desc in &compiled_modules {
            if desc.kind != module_api::ModuleKind::Tab {
                continue;
            }
            let slot = Box::builder()
                .orientation(Orientation::Vertical)
                .hexpand(true)
                .vexpand(true)
                .build();
            stack.add_titled(&slot, Some(desc.id), desc.title);
            map.insert(desc.id.to_string(), slot);
        }
        if map.is_empty() {
            let empty_box = Box::builder()
                .orientation(Orientation::Vertical)
                .spacing(8)
                .valign(gtk4::Align::Center)
                .margin_start(16)
                .margin_end(16)
                .build();
            empty_box.append(
                &Label::builder()
                    .label("No modules installed")
                    .css_classes(vec!["plan-h2".to_string()])
                    .build(),
            );
            empty_box.append(
                &Label::builder()
                    .label("Drop `.rs` modules into `modules/` and click Reload Dashboard.")
                    .wrap(true)
                    .css_classes(vec!["plan-subnote".to_string()])
                    .build(),
            );
            stack.add_titled(&empty_box, Some("empty"), "Empty");
        }
        Rc::new(map)
    };

    let switch_tab_cb: Rc<dyn Fn(&str)> = {
        let stk_sw = stack.clone();
        Rc::new(move |id: &str| {
            let handled = ACTIVE_SHELL_GLOBAL
                .with(|slot| {
                    slot.borrow()
                        .as_ref()
                        .and_then(|st| st.handle.on_switch_tab.clone())
                })
                .map(|cb| cb(id))
                .unwrap_or(false);
            if !handled {
                stk_sw.set_visible_child_name(id);
            }
        })
    };

    let module_events = module_api::EventBus::new();
    MODULE_EVENTS_GLOBAL.with(|slot| *slot.borrow_mut() = Some(module_events.clone()));
    let module_monitor = Rc::new(RefCell::new(module_api::MonitorInfo::default()));
    MODULE_MONITOR_GLOBAL.with(|slot| *slot.borrow_mut() = Some(module_monitor.clone()));
    let module_ctx = module_api::ModuleContext {
        popover_guard: popover_guard.clone(),
        close_drawer: close_drawer_cb.clone(),
        reload_theme: reload_theme.clone(),
        apply_tabs: apply_tab_visibility.clone(),
        switch_tab: switch_tab_cb.clone(),
        events: module_events.clone(),
        search: module_api::SearchRegistry::default(),
        storages: Rc::new(RefCell::new(std::collections::HashMap::new())),
        play_sound: Rc::new(|name: &str| module_api::play_sound(name)),
        monitor: module_monitor,
    };
    let tab_search_items: Vec<(String, String)> = compiled_modules
        .iter()
        .filter(|module| module.kind == module_api::ModuleKind::Tab)
        .map(|module| (module.id.to_string(), module.title.to_string()))
        .collect();
    module_ctx.register_search_provider(module_api::SearchProvider::new(
        "dashboard-tabs",
        "Dashboard",
        ["tab"],
        move |query| {
            let query = query.trim().to_lowercase();
            if query.is_empty() {
                return Vec::new();
            }
            let visible_tabs = config::get().layout.sidebar_items;
            let mut results: Vec<_> = tab_search_items
                .iter()
                .filter(|(id, _)| visible_tabs.iter().any(|visible_id| visible_id == id))
                .filter_map(|(id, title)| {
                    let id_lower = id.to_lowercase();
                    let title_lower = title.to_lowercase();
                    let score = if title_lower == query || id_lower == query {
                        1100
                    } else if title_lower.starts_with(&query) || id_lower.starts_with(&query) {
                        850
                    } else if title_lower.contains(&query) || id_lower.contains(&query) {
                        600
                    } else {
                        return None;
                    };
                    Some(
                        module_api::SearchResult::new(title.clone(), id.clone())
                            .subtitle(format!("Open {} tab", title))
                            .score(score),
                    )
                })
                .collect();
            results.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
            results
        },
        {
            let switch_tab = module_ctx.switch_tab.clone();
            move |action_id| switch_tab(action_id)
        },
    ));
    for descriptor in &compiled_modules {
        if let Some(register_search) = descriptor.search {
            register_search(&module_ctx);
        }
    }

    // Event-driven 4-frame geometry burst synchronizer (replaces permanent VSync tick loops so
    // GdkFrameClock rests at 0 Hz whenever the dashboard is idle or closed).
    let schedule_geometry_sync: Rc<dyn Fn()> = {
        let burst_active = Rc::new(Cell::new(false));
        let burst_frames = Rc::new(Cell::new(0u8));
        let last_dash_width = Rc::new(Cell::new(0));
        let last_side_right = Rc::new(Cell::new(config::get().layout.side == "right"));
        let last_win_height = Rc::new(Cell::new(0));
        let last_hitbox_width = Rc::new(Cell::new(0));
        let last_hitbox_open = Rc::new(Cell::new(false));

        let win_g = window.clone();
        let db_g = dash_box.clone();
        let dh_g = detail_host.clone();
        let dw_g = slot_wrappers.get(&layout::SlotId::DetailPane).cloned();
        let d_allow_g = detail_block_allowed.clone();
        let open_g = is_open.clone();
        let dyn_prov = dynamic_offset_provider.clone();
        let last_detail_vis = Rc::new(Cell::new(false));
        let last_custom_sig: Rc<RefCell<Vec<(layout::SlotId, i32, i32, i32, i32)>>> =
            Rc::new(RefCell::new(Vec::new()));

        Rc::new(move || {
            if ACTIVE_SHELL_GLOBAL.with(|slot| slot.borrow().is_some()) {
                return;
            }
            burst_frames.set(5);
            if burst_active.get() {
                return;
            }
            burst_active.set(true);

            let ba = burst_active.clone();
            let bf = burst_frames.clone();
            let ldw = last_dash_width.clone();
            let lsr = last_side_right.clone();
            let lwh = last_win_height.clone();
            let lhw = last_hitbox_width.clone();
            let lho = last_hitbox_open.clone();
            let ldv = last_detail_vis.clone();
            let lcs = last_custom_sig.clone();
            let db = db_g.clone();
            let dh = dh_g.clone();
            let dw = dw_g.clone();
            let d_allow = d_allow_g.clone();
            let op = open_g.clone();
            let dp = dyn_prov.clone();

            win_g.add_tick_callback(move |win, _| {
                if ACTIVE_SHELL_GLOBAL.with(|slot| slot.borrow().is_some()) {
                    ba.set(false);
                    return glib::ControlFlow::Break;
                }
                let w = db.width();
                let h = win.height();
                let is_right = config::get().layout.side == "right";
                let open_now = op.get();
                let det_vis = dh.get_visible();
                let is_custom = ACTIVE_RESOLVED_LAYOUT.with(|slot| {
                    slot.borrow()
                        .as_ref()
                        .map(|r| !r.is_classic_sidebar)
                        .unwrap_or(false)
                });

                if is_custom {
                    let show_det = det_vis && d_allow.get();
                    if let Some(ref det_wrap) = dw {
                        if det_wrap.get_visible() != show_det {
                            det_wrap.set_visible(show_det);
                        }
                    }
                    ACTIVE_RESOLVED_LAYOUT.with(|slot| {
                        if let Some(ref mut res) = *slot.borrow_mut() {
                            if let Some(b) = res.blocks.get_mut(&layout::SlotId::DetailPane) {
                                b.visible = show_det;
                            }
                        }
                    });
                } else if w > 0 && (w != ldw.get() || is_right != lsr.get()) {
                    ldw.set(w);
                    lsr.set(is_right);
                    let push_back = w + 10;
                    let closed_val = if is_right {
                        format!("{}px", push_back)
                    } else {
                        format!("-{}px", push_back)
                    };
                    dp.load_from_string(&format!(
                        ".drawer-container {{ transform: translateX({}); }}
                         .drawer-container.open {{ transform: translateX(0px); }}",
                        closed_val
                    ));
                }

                let cur_custom_sig = if is_custom {
                    compute_custom_hitbox_sig(open_now)
                } else {
                    Vec::new()
                };
                let custom_sig_changed = is_custom && cur_custom_sig != *lcs.borrow();

                if h > 0
                    && (h != lwh.get()
                        || w != lhw.get()
                        || open_now != lho.get()
                        || det_vis != ldv.get()
                        || custom_sig_changed)
                {
                    lwh.set(h);
                    lhw.set(w);
                    lho.set(open_now);
                    ldv.set(det_vis);
                    if is_custom {
                        *lcs.borrow_mut() = cur_custom_sig;
                    }
                    if let Some(app_win) = win.downcast_ref::<ApplicationWindow>() {
                        update_input_region(app_win, open_now, w);
                    }
                }

                let rem = bf.get().saturating_sub(1);
                bf.set(rem);
                if rem == 0 {
                    ba.set(false);
                    glib::ControlFlow::Break
                } else {
                    glib::ControlFlow::Continue
                }
            });
        })
    };

    let build_tab_into_slot: Rc<dyn Fn(&str)> = {
        let slots_b = module_slots.clone();
        let handles_b = loaded_handles.clone();
        let ctx_b = module_ctx.clone();
        let mods_b = compiled_modules.clone();
        let dh_b = detail_host.clone();
        let dw_b = slot_wrappers.get(&layout::SlotId::DetailPane).cloned();
        let d_allow_b = detail_block_allowed.clone();
        let win_b = window.clone();
        let sb_b = sidebar_nav_scroll.clone();
        let stk_b = stack.clone();
        let geom_b = schedule_geometry_sync.clone();
        let open_b = is_open.clone();
        let sync_pips_b = sync_tab_pip_states.clone();
        Rc::new(move |active_id: &str| {
            let Some(desc) = mods_b
                .iter()
                .find(|m| m.id == active_id && m.kind == module_api::ModuleKind::Tab)
            else {
                return;
            };
            let needs_build = !handles_b.borrow().contains_key(active_id);
            if needs_build {
                let handle = (desc.build)(&ctx_b);
                if let Some(slot) = slots_b.get(active_id) {
                    slot.append(&handle.widget);
                }
                if let Some(ref dp) = handle.detail_pane {
                    let g_dp = geom_b.clone();
                    let open_dp_snd = open_b.clone();
                    let dh_vis = dh_b.clone();
                    let dw_vis = dw_b.clone();
                    let d_allow_vis = d_allow_b.clone();
                    let prev_dp_vis = Cell::new(dp.get_visible());
                    dp.connect_visible_notify(move |pane| {
                        let vis = pane.get_visible();
                        let any_vis = has_visible_child(&dh_vis);
                        dh_vis.set_visible(any_vis);
                        let is_custom = ACTIVE_RESOLVED_LAYOUT.with(|slot| {
                            slot.borrow()
                                .as_ref()
                                .map(|r| !r.is_classic_sidebar)
                                .unwrap_or(false)
                        });
                        if is_custom {
                            let show_det = any_vis && d_allow_vis.get();
                            if let Some(ref det_wrap) = dw_vis {
                                if det_wrap.get_visible() != show_det {
                                    det_wrap.set_visible(show_det);
                                }
                            }
                            ACTIVE_RESOLVED_LAYOUT.with(|slot| {
                                if let Some(ref mut res) = *slot.borrow_mut() {
                                    if let Some(b) = res.blocks.get_mut(&layout::SlotId::DetailPane)
                                    {
                                        b.visible = show_det;
                                    }
                                }
                            });
                        }
                        if vis != prev_dp_vis.get() {
                            prev_dp_vis.set(vis);
                            if open_dp_snd.get() {
                                sounds::play(if vis {
                                    sounds::SoundEvent::PaneOpen
                                } else {
                                    sounds::SoundEvent::PaneClose
                                });
                            }
                        }
                        g_dp();
                    });
                    dp.set_hexpand(true);
                    dh_b.append(dp);
                    let is_shell = ACTIVE_SHELL_GLOBAL.with(|slot| slot.borrow().is_some());
                    if is_shell {
                        dp.set_width_request(-1);
                        dp.set_vexpand(true);
                    } else {
                        let custom_det_w = ACTIVE_RESOLVED_LAYOUT.with(|slot| {
                            slot.borrow()
                                .as_ref()
                                .filter(|r| !r.is_classic_sidebar)
                                .and_then(|r| r.blocks.get(&layout::SlotId::DetailPane))
                                .map(|b| b.rect.w)
                        });
                        dp.set_width_request(
                            custom_det_w
                                .unwrap_or_else(|| current_dash_metrics(&config::get()).detail_w),
                        );
                    }
                    if dp.get_visible() {
                        dh_b.set_visible(true);
                    }
                }
                handles_b.borrow_mut().insert(active_id.to_string(), handle);
            }
            let show_cb_opt = handles_b
                .borrow()
                .get(active_id)
                .and_then(|h| h.on_show.clone());
            if let Some(show_cb) = show_cb_opt {
                show_cb();
            }
            sync_pips_b();
            let vcfg = config::get().bindings.vim;
            if vcfg.enabled
                && vcfg.start_in_normal
                && ACTIVE_SHELL_GLOBAL.with(|slot| slot.borrow().is_none())
            {
                let w_n = win_b.clone();
                let s_n = stk_b.clone();
                let sb_n = sb_b.clone();
                glib::idle_add_local_once(move || {
                    vim_exit_insert_to_normal(&w_n, &s_n, sb_n.upcast_ref());
                });
            }
        })
    };

    let kill_tab_cb: Rc<dyn Fn(&str, bool)> = {
        let slots_k = module_slots.clone();
        let handles_k = loaded_handles.clone();
        let mods_k = compiled_modules.clone();
        let dh_k = detail_host.clone();
        let stk_k = stack.clone();
        let geom_k = schedule_geometry_sync.clone();
        let sync_pips_k = sync_tab_pip_states.clone();
        let build_slot_k = build_tab_into_slot.clone();
        Rc::new(move |tab_id: &str, reopen: bool| {
            let removed = handles_k.borrow_mut().remove(tab_id);
            if let Some(h) = removed {
                if let Some(ref hide_cb) = h.on_hide {
                    hide_cb();
                }
                if let Some(ref dp) = h.detail_pane {
                    dp.set_visible(false);
                    dh_k.remove(dp);
                }
                dh_k.set_visible(has_visible_child(&dh_k));
                if let Some(slot) = slots_k.get(tab_id) {
                    module_api::popdown_all_popovers(slot.upcast_ref());
                    while let Some(child) = slot.first_child() {
                        slot.remove(&child);
                    }
                }
                module_api::set_sidebar_badge(tab_id, None);
                module_api::trim_heap_memory();
            }

            if reopen {
                if stk_k.visible_child_name().as_deref() == Some(tab_id) {
                    build_slot_k(tab_id);
                } else {
                    stk_k.set_visible_child_name(tab_id);
                }
            } else if stk_k.visible_child_name().as_deref() == Some(tab_id) {
                let sidebar_ids: Vec<String> = config::get()
                    .layout
                    .sidebar_items
                    .into_iter()
                    .filter(|it| config::is_sidebar_tab_id(it) && it != tab_id)
                    .collect();
                let fallback = sidebar_ids
                    .iter()
                    .find(|id| {
                        mods_k
                            .iter()
                            .find(|m| m.id == id.as_str())
                            .map(|m| m.lifecycle == module_api::ModuleLifecycle::Stateless)
                            .unwrap_or(false)
                    })
                    .cloned()
                    .or_else(|| {
                        let h = handles_k.borrow();
                        sidebar_ids
                            .iter()
                            .find(|id| h.contains_key(id.as_str()))
                            .cloned()
                    })
                    .or_else(|| sidebar_ids.first().cloned());

                if let Some(target_id) = fallback {
                    stk_k.set_visible_child_name(&target_id);
                } else {
                    if stk_k.child_by_name("empty").is_none() {
                        let empty_box = Box::builder()
                            .orientation(Orientation::Vertical)
                            .spacing(8)
                            .valign(gtk4::Align::Center)
                            .margin_start(16)
                            .margin_end(16)
                            .build();
                        empty_box.append(
                            &Label::builder()
                                .label("Tab stopped")
                                .css_classes(vec!["plan-h2".to_string()])
                                .build(),
                        );
                        empty_box.append(
                            &Label::builder()
                                .label("Click any tab in the sidebar to start it again.")
                                .wrap(true)
                                .css_classes(vec!["plan-subnote".to_string()])
                                .build(),
                        );
                        stk_k.add_named(&empty_box, Some("empty"));
                    }
                    stk_k.set_visible_child_name("empty");
                }
            }

            sync_pips_k();
            geom_k();
        })
    };
    *kill_tab_slot.borrow_mut() = Some(kill_tab_cb.clone());

    let dh_for_mods = detail_host.clone();
    let nav_buttons_sync = nav_buttons_rc.clone();
    let nav_folders_sync = nav_folders_rc.clone();
    let slots_sync = module_slots.clone();
    let handles_sync = loaded_handles.clone();
    let mods_sync = compiled_modules.clone();
    let geom_for_mods = schedule_geometry_sync.clone();
    let open_for_mods = is_open.clone();
    let sync_pips_notify = sync_tab_pip_states.clone();
    let build_slot_notify = build_tab_into_slot.clone();
    let prev_tab_snd: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

    stack.connect_visible_child_name_notify(move |stk| {
        let current = stk.visible_child_name();
        let name = current.as_deref();
        if let Some(n) = name {
            let mut prev = prev_tab_snd.borrow_mut();
            if open_for_mods.get() && prev.as_deref() != Some(n) {
                sounds::play(sounds::SoundEvent::TabSwitch);
            }
            *prev = Some(n.to_string());
        }

        let mut active_btn_widget: Option<gtk4::Widget> = None;
        for (id, btn) in nav_buttons_sync.borrow().iter() {
            if name == Some(id.as_str()) {
                btn.add_css_class("selected");
                if btn.is_mapped() {
                    active_btn_widget = Some(btn.clone().upcast());
                }
            } else {
                btn.remove_css_class("selected");
            }
        }
        for (fbtn, fbox, child_ids) in nav_folders_sync.borrow().iter() {
            let is_collapsed = !fbox.is_visible();
            let contains_active = name
                .map(|a| child_ids.iter().any(|cid| cid == a))
                .unwrap_or(false);
            if is_collapsed && contains_active {
                fbtn.add_css_class("has-active");
                active_btn_widget = Some(fbtn.clone().upcast());
            } else {
                fbtn.remove_css_class("has-active");
            }
        }
        if let Some(ref w) = active_btn_widget {
            vim_scroll_into_view(w);
        }

        // Hide inactive detail panes, invoke on_hide, and unload stateless modules.
        // Drop the `loaded_handles` borrow BEFORE mutating widget visibility or calling `on_hide`
        // so listeners (e.g. `detail_host` visible notify -> `ctx.tabs()`) never double-borrow.
        let mut panes_to_hide: Vec<gtk4::Widget> = Vec::new();
        let mut hide_cbs: Vec<Rc<dyn Fn()>> = Vec::new();
        let mut stateless_cleanups: Vec<(&'static str, Option<gtk4::Widget>)> = Vec::new();
        {
            let mut handles = handles_sync.borrow_mut();
            let mut to_remove = Vec::new();
            for desc in &mods_sync {
                if name == Some(desc.id) {
                    continue;
                }
                if let Some(h) = handles.get(desc.id) {
                    if let Some(ref dp) = h.detail_pane {
                        panes_to_hide.push(dp.clone());
                    }
                    if let Some(ref hide_cb) = h.on_hide {
                        hide_cbs.push(hide_cb.clone());
                    }
                    if desc.lifecycle == module_api::ModuleLifecycle::Stateless {
                        stateless_cleanups.push((desc.id, h.detail_pane.clone()));
                        to_remove.push(desc.id.to_string());
                    }
                }
            }
            for id in to_remove {
                handles.remove(&id);
            }
        }
        for dp in panes_to_hide {
            dp.set_visible(false);
        }
        for hide_cb in hide_cbs {
            hide_cb();
        }
        for (mod_id, dp_opt) in &stateless_cleanups {
            if let Some(slot) = slots_sync.get(*mod_id) {
                module_api::popdown_all_popovers(slot.upcast_ref());
                while let Some(child) = slot.first_child() {
                    slot.remove(&child);
                }
            }
            if let Some(ref dp) = dp_opt {
                dh_for_mods.remove(dp);
            }
        }
        if !stateless_cleanups.is_empty() {
            module_api::trim_heap_memory();
        }
        dh_for_mods.set_visible(has_visible_child(&dh_for_mods));
        sync_pips_notify();

        // Build active module lazily on demand and invoke on_show
        if let Some(active_id) = name {
            build_slot_notify(active_id);
            if let Some(bus) = MODULE_EVENTS_GLOBAL.with(|slot| slot.borrow().clone()) {
                bus.publish(module_api::CoreEvent::TabChanged(active_id.to_string()));
            }
        }
        shaders::trigger_event_pulse();
        geom_for_mods();
    });

    let stack_clamp = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .overlay_scrolling(true)
        .propagate_natural_width(false)
        .propagate_natural_height(false)
        .min_content_width(288)
        .max_content_width(288)
        .width_request(288)
        .has_frame(false)
        .hexpand(false)
        .vexpand(true)
        .css_classes(vec!["internal-layout-clamp".to_string()])
        .child(&stack)
        .build();

    let main_col = Box::builder()
        .orientation(Orientation::Vertical)
        .width_request(398)
        .vexpand(true)
        .build();

    let body_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .vexpand(true)
        .build();

    body_row.append(&sidebar_clamp);
    body_row.append(&stack_clamp);

    main_col.append(&workspaces_widget);
    main_col.append(&body_row);

    let dash_content_box = Box::builder()
        .orientation(Orientation::Horizontal)
        .hexpand(true)
        .vexpand(true)
        .build();
    dash_content_box.append(&main_col);
    dash_content_box.append(&detail_host);

    let classic_backdrop_slot = Box::builder()
        .orientation(Orientation::Horizontal)
        .hexpand(true)
        .vexpand(true)
        .can_target(false)
        .visible(false)
        .build();
    let classic_overlay_slot = Box::builder()
        .orientation(Orientation::Horizontal)
        .hexpand(true)
        .vexpand(true)
        .can_target(false)
        .visible(false)
        .build();
    let classic_shader_overlay = gtk4::Overlay::builder()
        .hexpand(true)
        .vexpand(true)
        .build();
    classic_shader_overlay.set_child(Some(&classic_backdrop_slot));
    classic_shader_overlay.add_overlay(&dash_content_box);
    classic_shader_overlay.set_measure_overlay(&dash_content_box, true);
    classic_shader_overlay.add_overlay(&classic_overlay_slot);
    classic_shader_overlay.set_measure_overlay(&classic_overlay_slot, false);

    let classic_grade_bin = shaders::ColorGradeBin::new();
    classic_grade_bin.set_hexpand(true);
    classic_grade_bin.set_vexpand(true);
    classic_grade_bin.set_allow_post_process(true);
    classic_grade_bin.set_child(Some(&classic_shader_overlay));
    dash_box.append(&classic_grade_bin);

    shaders::attach_hosts(
        &window,
        classic_grade_bin,
        classic_backdrop_slot,
        classic_overlay_slot,
        custom_grade_bin,
        custom_backdrop_slot,
        custom_overlay_slot,
    );

    let shell_slots = ShellSlots {
        trigger: trigger_wrapper.clone(),
        trigger_btn: trigger_btn.clone(),
        tab_list: sidebar_nav_scroll.clone(),
        main_panel: stack_clamp.clone(),
        stack: stack.clone(),
        detail_host: detail_host.clone(),
        workspaces: workspaces_widget.clone(),
        tray: tray_group.clone(),
        weather: weather_clock_row.clone(),
        power_row: power_group.clone(),
        reload_btn: reload_btn.clone(),
    };

    // Default to the user's configured default tab (or first installed tab module, or "empty")
    let startup_tab = config::get().layout.default_tab;
    let chosen_tab = if compiled_modules
        .iter()
        .any(|m| m.kind == module_api::ModuleKind::Tab && m.id == startup_tab.as_str())
    {
        startup_tab
    } else if let Some(first) = compiled_modules
        .iter()
        .find(|m| m.kind == module_api::ModuleKind::Tab)
    {
        first.id.to_string()
    } else {
        "empty".to_string()
    };
    stack.set_visible_child_name(&chosen_tab);

    let unload_stateless_tabs: Rc<dyn Fn()> = {
        let slots_u = module_slots.clone();
        let handles_u = loaded_handles.clone();
        let mods_u = compiled_modules.clone();
        let dh_u = detail_host.clone();
        let sync_pips_u = sync_tab_pip_states.clone();
        Rc::new(move || {
            let mut panes_to_hide: Vec<gtk4::Widget> = Vec::new();
            let mut hide_cbs: Vec<Rc<dyn Fn()>> = Vec::new();
            let mut cleanups: Vec<(&'static str, Option<gtk4::Widget>)> = Vec::new();
            {
                let mut handles = handles_u.borrow_mut();
                let mut to_remove = Vec::new();
                for desc in &mods_u {
                    if desc.lifecycle != module_api::ModuleLifecycle::Stateless {
                        continue;
                    }
                    if let Some(h) = handles.get(desc.id) {
                        if let Some(ref dp) = h.detail_pane {
                            panes_to_hide.push(dp.clone());
                        }
                        if let Some(ref hide_cb) = h.on_hide {
                            hide_cbs.push(hide_cb.clone());
                        }
                        cleanups.push((desc.id, h.detail_pane.clone()));
                        to_remove.push(desc.id.to_string());
                    }
                }
                for id in to_remove {
                    handles.remove(&id);
                }
            }
            if cleanups.is_empty() {
                return;
            }
            for dp in panes_to_hide {
                dp.set_visible(false);
            }
            for hide_cb in hide_cbs {
                hide_cb();
            }
            for (mod_id, dp_opt) in cleanups {
                if let Some(slot) = slots_u.get(mod_id) {
                    module_api::popdown_all_popovers(slot.upcast_ref());
                    while let Some(child) = slot.first_child() {
                        slot.remove(&child);
                    }
                }
                if let Some(ref dp) = dp_opt {
                    dh_u.remove(dp);
                }
            }
            dh_u.set_visible(has_visible_child(&dh_u));
            sync_pips_u();
            module_api::trim_heap_memory();
        })
    };

    let shell_slide_gen = Rc::new(Cell::new(0u64));
    let set_open_cb: Rc<dyn Fn(bool)> = {
        let btn_o = trigger_btn.clone();
        let open_o = is_open.clone();
        let media_o = media_handle.clone();
        let stickies_o = stickies_handle.clone();
        let events_o = module_events.clone();
        let stk_o = stack.clone();
        let handles_o = loaded_handles.clone();
        let build_slot_o = build_tab_into_slot.clone();
        let unload_o = unload_stateless_tabs.clone();
        let sgen_o = shell_slide_gen.clone();
        Rc::new(move |next_open: bool| {
            let shell_active = ACTIVE_SHELL_GLOBAL.with(|slot| slot.borrow().is_some());
            if !shell_active {
                if open_o.get() != next_open {
                    btn_o.emit_clicked();
                }
                return;
            }
            if open_o.get() == next_open {
                return;
            }
            let cur_gen = sgen_o.get().wrapping_add(1);
            sgen_o.set(cur_gen);
            let anim_ms = config::get().layout.anim_duration_ms.max(16);

            open_o.set(next_open);
            sounds::play(if next_open {
                sounds::SoundEvent::DashOpen
            } else {
                sounds::SoundEvent::DashClose
            });
            media_o.set_dashboard_open(next_open);
            stickies_o.set_dashboard_open(next_open);
            events_o.publish(module_api::CoreEvent::DrawerToggled(next_open));
            for desc in modules_gen::all_modules() {
                if let Some(cb) = desc.on_drawer_state {
                    cb(next_open);
                }
            }
            if next_open {
                shaders::set_drawer_transition(true, anim_ms);
                shaders::trigger_event_pulse();
                if let Some(cur) = stk_o.visible_child_name() {
                    build_slot_o(cur.as_str());
                }
            } else {
                let shell_wins: Vec<gtk4::Window> = ACTIVE_SHELL_GLOBAL.with(|slot| {
                    slot.borrow()
                        .as_ref()
                        .map(|st| st.handle.windows.clone())
                        .unwrap_or_default()
                });
                for w in &shell_wins {
                    module_api::popdown_all_popovers(w.upcast_ref());
                }
                let mut panes_to_hide: Vec<gtk4::Widget> = Vec::new();
                let mut hide_cbs: Vec<Rc<dyn Fn()>> = Vec::new();
                for h in handles_o.borrow().values() {
                    if let Some(ref dp) = h.detail_pane {
                        if dp.get_visible() {
                            panes_to_hide.push(dp.clone());
                        }
                    }
                    if let Some(ref hide_cb) = h.on_hide {
                        hide_cbs.push(hide_cb.clone());
                    }
                }
                for dp in panes_to_hide {
                    dp.set_visible(false);
                }
                for hide_cb in hide_cbs {
                    hide_cb();
                }
                shaders::set_drawer_transition(false, anim_ms);
                let sgen_chk = sgen_o.clone();
                let open_chk = open_o.clone();
                let unload_idle = unload_o.clone();
                glib::timeout_add_local_once(Duration::from_millis(anim_ms), move || {
                    if sgen_chk.get() == cur_gen && !open_chk.get() {
                        shaders::notify_drawer_closed_idle();
                        module_api::trim_heap_memory();
                        let sgen_un = sgen_chk.clone();
                        let open_un = open_chk.clone();
                        glib::timeout_add_local_once(Duration::from_secs(30), move || {
                            if sgen_un.get() == cur_gen && !open_un.get() {
                                unload_idle();
                            }
                        });
                    }
                });
            }
            let shell_open_cb = ACTIVE_SHELL_GLOBAL.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .and_then(|st| st.handle.on_open_changed.clone())
            });
            if let Some(cb) = shell_open_cb {
                cb(next_open);
            }
        })
    };
    *set_open_slot.borrow_mut() = Some(set_open_cb.clone());

    let toggle_cb: Rc<dyn Fn()> = {
        let so = set_open_cb.clone();
        let op = is_open.clone();
        Rc::new(move || so(!op.get()))
    };

    let active_tab_cb: Rc<dyn Fn() -> Option<String>> = {
        let stk = stack.clone();
        Rc::new(move || stk.visible_child_name().map(|s| s.to_string()))
    };

    let tabs_info_cb: Rc<dyn Fn() -> Vec<module_api::TabInfo>> = {
        let mods_t = compiled_modules.clone();
        let handles_t = loaded_handles.clone();
        let badges_t = nav_badges_state.clone();
        Rc::new(move || {
            let sidebar_items = config::get().layout.sidebar_items;
            let handles = handles_t.borrow();
            let badges = badges_t.borrow();
            let mut ordered: Vec<module_api::TabInfo> = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for item in &sidebar_items {
                if !config::is_sidebar_tab_id(item) {
                    continue;
                }
                if let Some(desc) = mods_t
                    .iter()
                    .find(|m| m.kind == module_api::ModuleKind::Tab && m.id == item.as_str())
                {
                    if seen.insert(desc.id) {
                        ordered.push(module_api::TabInfo {
                            id: desc.id.to_string(),
                            title: desc.title.to_string(),
                            lifecycle: desc.lifecycle,
                            in_sidebar: true,
                            is_loaded: handles.contains_key(desc.id),
                            badge: badges.get(desc.id).cloned(),
                        });
                    }
                }
            }
            for desc in &mods_t {
                if desc.kind == module_api::ModuleKind::Tab && seen.insert(desc.id) {
                    ordered.push(module_api::TabInfo {
                        id: desc.id.to_string(),
                        title: desc.title.to_string(),
                        lifecycle: desc.lifecycle,
                        in_sidebar: false,
                        is_loaded: handles.contains_key(desc.id),
                        badge: badges.get(desc.id).cloned(),
                    });
                }
            }
            ordered
        })
    };

    let mount_tab_standalone_cb: Rc<dyn Fn(&str) -> Option<module_api::MountedTab>> = {
        let mods_m = compiled_modules.clone();
        let ctx_m = module_ctx.clone();
        Rc::new(move |tab_id: &str| {
            let desc = mods_m
                .iter()
                .find(|m| m.id == tab_id && m.kind == module_api::ModuleKind::Tab)?;
            let handle = (desc.build)(&ctx_m);
            Some(module_api::MountedTab {
                id: desc.id.to_string(),
                title: desc.title.to_string(),
                widget: handle.widget,
                detail_pane: handle.detail_pane,
                on_show: handle.on_show,
                on_hide: handle.on_hide,
            })
        })
    };

    let shell_sound_hook: Rc<dyn Fn(&ApplicationWindow)> = {
        let open_s = is_open.clone();
        Rc::new(move |win: &ApplicationWindow| {
            let win_pos = win.clone();
            attach_standard_sound_hooks(
                win,
                open_s.clone(),
                Rc::new(|| false),
                Some(Rc::new(move |x, y| {
                    shaders::set_mouse_pos(
                        x,
                        y,
                        win_pos.width().max(1) as f64,
                        win_pos.height().max(1) as f64,
                    );
                })),
                None,
            );
        })
    };

    let shell_keybind_hook: Rc<dyn Fn(&ApplicationWindow)> = {
        let open_k = is_open.clone();
        let close_k = close_drawer_cb.clone();
        let switch_k = switch_tab_cb.clone();
        Rc::new(move |win: &ApplicationWindow| {
            attach_standard_keybinds(win, open_k.clone(), close_k.clone(), switch_k.clone());
        })
    };

    let fallback_shell_cb: Rc<dyn Fn()> = Rc::new(move || {
        config::update(|c| c.active_shell.clear());
        glib::idle_add_local_once(|| {
            trigger_layout_rebuild();
        });
    });

    // Live Layout & Chrome applier: supports Classic Sidebar, `.layout`, and `@dash-kind: shell`
    let applied_extra_classes: Rc<RefCell<Vec<(Box, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let apply_layout_and_chrome: Rc<dyn Fn()> = {
        let app_l = app.clone();
        let win_l = window.clone();
        let dc_l = drawer_container.clone();
        let db_l = dash_box.clone();
        let dcb_l = dash_content_box.clone();
        let mc_l = main_col.clone();
        let br_l = body_row.clone();
        let sb_col_l = sidebar_column.clone();
        let sbc_l = sidebar_clamp.clone();
        let fb_l = footer_box.clone();
        let slots_l = shell_slots.clone();
        let cust_root_l = custom_root.clone();
        let dstage_l = drawer_stage.clone();
        let dstage_anim_l = drawer_stage_anim.clone();
        let media_l = media_handle.clone();
        let wraps_l = slot_wrappers.clone();
        let d_allow_l = detail_block_allowed.clone();
        let extra_cls_l = applied_extra_classes.clone();
        let dyn_prov_l = dynamic_offset_provider.clone();
        let open_l = is_open.clone();
        let handles_l = loaded_handles.clone();
        let tr_w = tray_widget.clone();
        let st_w = status_strip.clone();
        let sr_w = session_row.clone();
        let pr_w = power_row.clone();
        let we_w = weather_sidebar_btn.clone();
        let cl_w = clock_btn.clone();
        let vb_w = vim_mode_badge.clone();
        let rebuild_nav_l = rebuild_sidebar_nav.clone();
        let geom_l = schedule_geometry_sync.clone();
        let mods_l = compiled_modules.clone();
        let mctx_l = module_ctx.clone();
        let tabs_l = tabs_info_cb.clone();
        let act_tab_l = active_tab_cb.clone();
        let sw_tab_l = switch_tab_cb.clone();
        let build_slot_l = build_tab_into_slot.clone();
        let kill_tab_l = kill_tab_cb.clone();
        let mount_tab_l = mount_tab_standalone_cb.clone();
        let set_open_l = set_open_cb.clone();
        let toggle_l = toggle_cb.clone();
        let snd_hook_l = shell_sound_hook.clone();
        let kbd_hook_l = shell_keybind_hook.clone();
        let badges_l = nav_badges_state.clone();
        let fallback_l = fallback_shell_cb.clone();
        Rc::new(move || {
            IN_LAYOUT_REBUILD.with(|c| c.set(true));
            module_api::popdown_all_popovers(win_l.upcast_ref());

            let cfg = config::get();
            let lay = &cfg.layout;
            let requested_shell = cfg.active_shell.trim().to_string();
            let matched_shell = if requested_shell.is_empty() {
                None
            } else {
                mods_l.iter().find(|m| {
                    m.kind == module_api::ModuleKind::Shell
                        && m.id == requested_shell.as_str()
                        && m.build_shell.is_some()
                })
            };

            if let Some(shell_desc) = matched_shell {
                let already_id =
                    ACTIVE_SHELL_GLOBAL.with(|slot| slot.borrow().as_ref().map(|s| s.id.clone()));
                if already_id.as_deref() == Some(shell_desc.id) {
                    let refresh_cb = ACTIVE_SHELL_GLOBAL.with(|slot| {
                        slot.borrow()
                            .as_ref()
                            .and_then(|s| s.handle.on_layout_refresh.clone())
                    });
                    if let Some(cb) = refresh_cb {
                        cb();
                    }
                    media_l.set_enabled(lay.chrome.show_media_popout);
                    IN_LAYOUT_REBUILD.with(|c| c.set(false));
                    return;
                }

                if already_id.is_some() {
                    teardown_active_shell(&slots_l);
                }

                // Hibernate the standard layer-shell window without closing it
                win_l.set_keyboard_mode(KeyboardMode::None);
                if let Some(surface) = win_l.surface() {
                    surface.set_input_region(&Region::create());
                }
                win_l.set_visible(false);
                shaders::notify_drawer_closed_idle();
                ACTIVE_RESOLVED_LAYOUT.with(|slot| *slot.borrow_mut() = None);

                for (w, cls) in extra_cls_l.borrow_mut().drain(..) {
                    w.remove_css_class(&cls);
                }
                for wrap in wraps_l.values() {
                    while let Some(ch) = wrap.first_child() {
                        wrap.remove(&ch);
                    }
                }
                clear_fixed(&dstage_l);
                clear_fixed(&cust_root_l);

                module_api::detach_widget(slots_l.trigger.upcast_ref());
                module_api::detach_widget(slots_l.tab_list.upcast_ref());
                module_api::detach_widget(slots_l.main_panel.upcast_ref());
                module_api::detach_widget(slots_l.detail_host.upcast_ref());
                module_api::detach_widget(slots_l.workspaces.upcast_ref());
                module_api::detach_widget(slots_l.tray.upcast_ref());
                module_api::detach_widget(slots_l.weather.upcast_ref());
                module_api::detach_widget(slots_l.power_row.upcast_ref());
                module_api::detach_widget(slots_l.reload_btn.upcast_ref());
                restore_stack_into_main_panel(&slots_l);

                // Reset layout clamps, expand/align flags, and apply chrome visibility defaults
                slots_l.tab_list.set_min_content_width(-1);
                slots_l.tab_list.set_max_content_width(-1);
                slots_l.tab_list.set_min_content_height(-1);
                slots_l.tab_list.set_max_content_height(-1);
                slots_l.tab_list.set_size_request(-1, -1);
                slots_l.main_panel.set_min_content_width(-1);
                slots_l.main_panel.set_max_content_width(-1);
                slots_l.main_panel.set_min_content_height(-1);
                slots_l.main_panel.set_max_content_height(-1);
                slots_l.main_panel.set_size_request(-1, -1);
                slots_l.main_panel.set_propagate_natural_width(false);
                slots_l.main_panel.set_propagate_natural_height(false);
                slots_l.main_panel.set_hexpand(true);
                slots_l.main_panel.set_vexpand(true);
                slots_l.main_panel.set_halign(gtk4::Align::Fill);
                slots_l.main_panel.set_valign(gtk4::Align::Fill);
                slots_l.stack.set_size_request(-1, -1);
                slots_l.stack.set_hexpand(true);
                slots_l.stack.set_vexpand(true);
                slots_l.detail_host.set_size_request(-1, -1);
                slots_l.detail_host.set_hexpand(true);
                slots_l.detail_host.set_vexpand(true);
                slots_l.detail_host.set_halign(gtk4::Align::Fill);
                slots_l.detail_host.set_valign(gtk4::Align::Fill);
                for h in handles_l.borrow().values() {
                    if let Some(ref dp) = h.detail_pane {
                        dp.set_width_request(-1);
                        dp.set_hexpand(true);
                        dp.set_vexpand(true);
                    }
                }
                slots_l.trigger.set_size_request(-1, -1);
                slots_l.trigger_btn.set_size_request(-1, -1);

                slots_l.workspaces.set_vexpand(false);
                slots_l.workspaces.set_hexpand(true);
                slots_l.workspaces.set_halign(gtk4::Align::Fill);
                slots_l.workspaces.set_valign(gtk4::Align::Center);
                slots_l.workspaces.set_visible(lay.chrome.show_top_bar);

                slots_l.tray.set_orientation(Orientation::Horizontal);
                slots_l.tray.set_vexpand(false);
                slots_l.tray.set_hexpand(false);
                slots_l.tray.set_halign(gtk4::Align::Fill);
                slots_l.tray.set_valign(gtk4::Align::Center);
                tr_w.set_visible(lay.chrome.show_tray);
                st_w.set_visible(lay.chrome.show_status_strip);
                slots_l
                    .tray
                    .set_visible(lay.chrome.show_tray || lay.chrome.show_status_strip);

                slots_l.power_row.set_orientation(Orientation::Horizontal);
                slots_l.power_row.set_spacing(4);
                slots_l.power_row.set_vexpand(false);
                slots_l.power_row.set_hexpand(false);
                slots_l.power_row.set_halign(gtk4::Align::Fill);
                slots_l.power_row.set_valign(gtk4::Align::Center);
                sr_w.set_hexpand(false);
                sr_w.set_vexpand(false);
                sr_w.set_valign(gtk4::Align::Center);
                sr_w.set_margin_start(2);
                sr_w.set_margin_end(2);
                sr_w.set_margin_top(2);
                sr_w.set_margin_bottom(2);
                pr_w.set_hexpand(false);
                pr_w.set_vexpand(false);
                pr_w.set_valign(gtk4::Align::Center);
                pr_w.set_margin_start(2);
                pr_w.set_margin_end(2);
                pr_w.set_margin_top(2);
                pr_w.set_margin_bottom(2);
                sr_w.set_visible(lay.chrome.show_session_row);
                pr_w.set_visible(lay.chrome.show_power_row);
                slots_l
                    .power_row
                    .set_visible(lay.chrome.show_session_row || lay.chrome.show_power_row);

                slots_l.weather.set_orientation(Orientation::Horizontal);
                slots_l.weather.set_vexpand(false);
                slots_l.weather.set_hexpand(false);
                slots_l.weather.set_halign(gtk4::Align::Fill);
                slots_l.weather.set_valign(gtk4::Align::Center);
                we_w.set_visible(lay.chrome.show_weather);
                cl_w.set_visible(lay.chrome.show_clock);
                slots_l
                    .weather
                    .set_visible(lay.chrome.show_weather || lay.chrome.show_clock);

                slots_l.reload_btn.set_vexpand(false);
                slots_l.reload_btn.set_hexpand(false);
                slots_l.reload_btn.set_halign(gtk4::Align::Fill);
                slots_l.reload_btn.set_valign(gtk4::Align::Center);
                slots_l.reload_btn.set_visible(lay.chrome.show_reload_btn);

                let shell_slots_api = module_api::ShellSlotWidgets {
                    trigger: slots_l.trigger.clone().upcast(),
                    tab_list: slots_l.tab_list.clone().upcast(),
                    main_panel: slots_l.main_panel.clone().upcast(),
                    stack: slots_l.stack.clone(),
                    detail_host: slots_l.detail_host.clone().upcast(),
                    workspaces: slots_l.workspaces.clone().upcast(),
                    tray: slots_l.tray.clone().upcast(),
                    weather: slots_l.weather.clone().upcast(),
                    power_row: slots_l.power_row.clone().upcast(),
                    reload_btn: slots_l.reload_btn.clone().upcast(),
                };
                let shell_ctx = module_api::ShellContext {
                    app: app_l.clone(),
                    module_ctx: mctx_l.clone(),
                    slots: shell_slots_api,
                    tabs_fn: tabs_l.clone(),
                    active_tab_fn: act_tab_l.clone(),
                    switch_tab_fn: sw_tab_l.clone(),
                    ensure_tab_loaded_fn: build_slot_l.clone(),
                    kill_tab_fn: kill_tab_l.clone(),
                    mount_tab_standalone_fn: mount_tab_l.clone(),
                    is_open_fn: {
                        let op = open_l.clone();
                        Rc::new(move || op.get())
                    },
                    set_open_fn: set_open_l.clone(),
                    toggle_fn: toggle_l.clone(),
                    active_gdk_monitor_fn: Rc::new(|| resolve_gdk_monitor(None)),
                    bind_window_monitor_fn: Rc::new(|w| bind_window_to_monitor(w, None)),
                    attach_sound_hooks_fn: snd_hook_l.clone(),
                    attach_keybinds_fn: kbd_hook_l.clone(),
                    sidebar_badge_fn: {
                        let b = badges_l.clone();
                        Rc::new(move |id: &str| b.borrow().get(id).cloned())
                    },
                    fallback_fn: fallback_l.clone(),
                };

                if let Some(build_shell_fn) = shell_desc.build_shell {
                    let handle = build_shell_fn(&shell_ctx);
                    let open_now = open_l.get();
                    let open_cb = handle.on_open_changed.clone();
                    ACTIVE_SHELL_GLOBAL.with(|slot| {
                        *slot.borrow_mut() = Some(ActiveShellState {
                            id: shell_desc.id.to_string(),
                            handle,
                        });
                    });
                    if open_now {
                        shaders::set_drawer_transition(true, 16);
                        if let Some(cb) = open_cb {
                            cb(true);
                        }
                    }
                }
                media_l.set_enabled(lay.chrome.show_media_popout);
                IN_LAYOUT_REBUILD.with(|c| c.set(false));
                return;
            }

            if !requested_shell.is_empty() {
                eprintln!(
                    "[lily-dashboard] Shell override '{}' not found or missing build_shell(); falling back to standard shell",
                    requested_shell
                );
            }
            let was_shell_active = ACTIVE_SHELL_GLOBAL.with(|slot| slot.borrow().is_some());
            if was_shell_active {
                teardown_active_shell(&slots_l);
                win_l.set_visible(true);
                win_l.present();
            }
            restore_stack_into_main_panel(&slots_l);

            layout::reload_if_changed();
            let spec = layout::current_spec();
            let metrics = current_dash_metrics(&cfg);
            let (mon_w, mon_h) = ACTIVE_MON_LOGICAL_SIZE.with(|c| c.get());
            let detail_vis = slots_l.detail_host.get_visible();
            let mut resolved =
                layout::resolve_layout(&spec, mon_w, mon_h, metrics.ui_scale, detail_vis);

            for (w, cls) in extra_cls_l.borrow_mut().drain(..) {
                w.remove_css_class(&cls);
            }

            let next_horiz =
                !resolved.is_classic_sidebar && resolved.tab_orientation == Orientation::Horizontal;
            let prev_horiz = TAB_LIST_HORIZONTAL.with(|c| c.replace(next_horiz));
            if prev_horiz != next_horiz {
                rebuild_nav_l();
            }

            if resolved.is_classic_sidebar {
                d_allow_l.set(true);
                for wrap in wraps_l.values() {
                    while let Some(ch) = wrap.first_child() {
                        wrap.remove(&ch);
                    }
                }
                clear_fixed(&dstage_l);
                clear_fixed(&cust_root_l);

                // Detach slots from any previous custom containers
                module_api::detach_widget(slots_l.trigger.upcast_ref());
                module_api::detach_widget(slots_l.tab_list.upcast_ref());
                module_api::detach_widget(slots_l.main_panel.upcast_ref());
                module_api::detach_widget(slots_l.detail_host.upcast_ref());
                module_api::detach_widget(slots_l.workspaces.upcast_ref());
                module_api::detach_widget(slots_l.tray.upcast_ref());
                module_api::detach_widget(slots_l.weather.upcast_ref());
                module_api::detach_widget(slots_l.power_row.upcast_ref());
                module_api::detach_widget(slots_l.reload_btn.upcast_ref());

                // Reset horizontal/custom sizing back to Classic Sidebar defaults
                fn clamp_scrolled_size(sw: &gtk4::ScrolledWindow, w: i32, h: i32) {
                    sw.set_min_content_width(-1);
                    sw.set_min_content_height(-1);
                    sw.set_max_content_width(w);
                    sw.set_max_content_height(h);
                    sw.set_min_content_width(w);
                    sw.set_min_content_height(h);
                }

                slots_l
                    .tab_list
                    .set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
                slots_l.tab_list.set_propagate_natural_width(false);
                slots_l.tab_list.set_propagate_natural_height(false);
                clamp_scrolled_size(&slots_l.tab_list, -1, -1);
                slots_l.tab_list.set_vexpand(true);
                slots_l.tab_list.set_hexpand(false);

                slots_l.workspaces.set_vexpand(false);
                slots_l.workspaces.set_hexpand(true);
                slots_l.workspaces.set_valign(gtk4::Align::Fill);
                slots_l.reload_btn.set_vexpand(false);
                slots_l.reload_btn.set_hexpand(false);
                slots_l.reload_btn.set_valign(gtk4::Align::Fill);
                slots_l.tray.set_orientation(Orientation::Vertical);
                slots_l.tray.set_vexpand(false);
                slots_l.tray.set_hexpand(false);
                slots_l.tray.set_valign(gtk4::Align::Fill);
                slots_l.power_row.set_orientation(Orientation::Vertical);
                slots_l.power_row.set_spacing(2);
                slots_l.power_row.set_vexpand(false);
                slots_l.power_row.set_hexpand(false);
                slots_l.power_row.set_valign(gtk4::Align::Fill);
                slots_l.weather.set_orientation(Orientation::Horizontal);
                slots_l.weather.set_vexpand(false);
                slots_l.weather.set_hexpand(false);
                slots_l.weather.set_valign(gtk4::Align::Fill);
                sr_w.set_hexpand(false);
                sr_w.set_valign(gtk4::Align::Fill);
                pr_w.set_hexpand(false);
                pr_w.set_valign(gtk4::Align::Fill);
                sr_w.set_margin_start(8);
                sr_w.set_margin_end(8);
                sr_w.set_margin_top(4);
                sr_w.set_margin_bottom(2);
                pr_w.set_margin_start(6);
                pr_w.set_margin_end(6);
                pr_w.set_margin_top(2);
                pr_w.set_margin_bottom(14);
                fb_l.set_margin_start(6);
                fb_l.set_margin_end(6);
                fb_l.set_margin_bottom(8);

                // Re-assemble Classic Sidebar hierarchy idempotently
                module_api::detach_widget(fb_l.upcast_ref());
                fb_l.append(&slots_l.weather);
                fb_l.append(&slots_l.reload_btn);
                sb_col_l.append(&slots_l.tab_list);
                sb_col_l.append(&slots_l.tray);
                sb_col_l.append(&slots_l.power_row);
                sb_col_l.append(&fb_l);

                if sbc_l.parent().is_none() {
                    br_l.append(&sbc_l);
                }
                br_l.append(&slots_l.main_panel);
                mc_l.append(&slots_l.workspaces);
                if br_l.parent().is_none() {
                    mc_l.append(&br_l);
                }
                mc_l.reorder_child_after(&br_l, Some(&slots_l.workspaces));
                if mc_l.parent().is_none() {
                    dcb_l.append(&mc_l);
                }
                dcb_l.append(&slots_l.detail_host);
                if db_l.parent().is_none() {
                    dc_l.append(&db_l);
                }
                dc_l.append(&slots_l.trigger);

                let is_right = lay.side == "right";
                win_l.set_anchor(Edge::Left, !is_right);
                win_l.set_anchor(Edge::Right, is_right);
                win_l.set_anchor(Edge::Top, true);
                win_l.set_anchor(Edge::Bottom, true);
                win_l.set_margin(Edge::Left, 0);
                win_l.set_margin(Edge::Right, 0);
                win_l.set_margin(Edge::Top, metrics.margin_top);
                win_l.set_margin(Edge::Bottom, metrics.margin_bottom);

                dc_l.set_halign(if is_right {
                    gtk4::Align::End
                } else {
                    gtk4::Align::Start
                });
                slots_l.trigger_btn.set_halign(if is_right {
                    gtk4::Align::End
                } else {
                    gtk4::Align::Start
                });
                slots_l.trigger.set_visible(true);
                slots_l.trigger.set_size_request(-1, -1);
                slots_l.trigger.remove_css_class("edge-horizontal");
                for cls in [
                    "edge-left",
                    "edge-right",
                    "edge-top",
                    "edge-bottom",
                    "edge-floating",
                ] {
                    slots_l.trigger_btn.remove_css_class(cls);
                }
                slots_l.trigger_btn.set_size_request(-1, -1);

                if is_right {
                    dc_l.reorder_child_after(&db_l, Some(&slots_l.trigger));
                    br_l.reorder_child_after(&sbc_l, Some(&slots_l.main_panel));
                    dcb_l.reorder_child_after(&mc_l, Some(&slots_l.detail_host));
                } else {
                    dc_l.reorder_child_after(&slots_l.trigger, Some(&db_l));
                    br_l.reorder_child_after(&slots_l.main_panel, Some(&sbc_l));
                    dcb_l.reorder_child_after(&slots_l.detail_host, Some(&mc_l));
                }

                let valign = match lay.trigger_align.as_str() {
                    "top" => gtk4::Align::Start,
                    "bottom" => gtk4::Align::End,
                    _ => gtk4::Align::Center,
                };
                slots_l.trigger.set_valign(valign);
                slots_l
                    .trigger
                    .set_margin_top(if lay.trigger_align == "top" { 16 } else { 0 });
                slots_l
                    .trigger
                    .set_margin_bottom(if lay.trigger_align == "bottom" { 16 } else { 0 });

                sbc_l.set_min_content_width(-1);
                sbc_l.set_max_content_width(metrics.sidebar_w);
                sbc_l.set_min_content_width(metrics.sidebar_w);
                sbc_l.set_width_request(metrics.sidebar_w);
                db_l.set_width_request(metrics.panel_w);
                mc_l.set_width_request(metrics.panel_w - 2);
                slots_l.main_panel.set_min_content_width(-1);
                slots_l.main_panel.set_min_content_height(-1);
                slots_l.main_panel.set_max_content_width(metrics.stack_w);
                slots_l.main_panel.set_max_content_height(-1);
                slots_l.main_panel.set_min_content_width(metrics.stack_w);
                slots_l.main_panel.set_width_request(metrics.stack_w);
                slots_l.main_panel.set_height_request(-1);
                slots_l.stack.set_size_request(metrics.stack_w, -1);
                slots_l.detail_host.set_size_request(-1, -1);
                for h in handles_l.borrow().values() {
                    if let Some(ref dp) = h.detail_pane {
                        dp.set_width_request(metrics.detail_w);
                    }
                }
                win_l.set_size_request(metrics.win_w, -1);

                slots_l.workspaces.set_visible(lay.chrome.show_top_bar);
                tr_w.set_visible(lay.chrome.show_tray);
                st_w.set_visible(lay.chrome.show_status_strip);
                sr_w.set_visible(lay.chrome.show_session_row);
                pr_w.set_visible(lay.chrome.show_power_row);
                slots_l.tray.set_visible(true);
                slots_l.power_row.set_visible(true);
                slots_l.weather.set_visible(true);
                we_w.set_visible(lay.chrome.show_weather);
                cl_w.set_visible(lay.chrome.show_clock);
                slots_l.reload_btn.set_visible(lay.chrome.show_reload_btn);

                if win_l.child().as_ref() != Some(dc_l.upcast_ref()) {
                    win_l.set_child(Some(&dc_l));
                }

                // Force classic drawer offset refresh
                let push_back = db_l.width().max(metrics.panel_w) + 10;
                let closed_val = if is_right {
                    format!("{}px", push_back)
                } else {
                    format!("-{}px", push_back)
                };
                dyn_prov_l.load_from_string(&format!(
                    ".drawer-container {{ transform: translateX({}); }}
                     .drawer-container.open {{ transform: translateX(0px); }}",
                    closed_val
                ));
                shaders::set_layout_mode(true, None);
            } else {
                // Custom `.layout` reparenting mode: live-reparent `ShellSlots` onto `custom_root`
                for wrap in wraps_l.values() {
                    while let Some(ch) = wrap.first_child() {
                        wrap.remove(&ch);
                    }
                }
                clear_fixed(&dstage_l);
                clear_fixed(&cust_root_l);

                module_api::detach_widget(slots_l.trigger.upcast_ref());
                module_api::detach_widget(slots_l.tab_list.upcast_ref());
                module_api::detach_widget(slots_l.main_panel.upcast_ref());
                module_api::detach_widget(slots_l.detail_host.upcast_ref());
                module_api::detach_widget(slots_l.workspaces.upcast_ref());
                module_api::detach_widget(slots_l.tray.upcast_ref());
                module_api::detach_widget(slots_l.weather.upcast_ref());
                module_api::detach_widget(slots_l.power_row.upcast_ref());
                module_api::detach_widget(slots_l.reload_btn.upcast_ref());

                win_l.set_anchor(Edge::Left, true);
                win_l.set_anchor(Edge::Right, true);
                win_l.set_anchor(Edge::Top, true);
                win_l.set_anchor(Edge::Bottom, true);
                win_l.set_margin(Edge::Left, 0);
                win_l.set_margin(Edge::Right, 0);
                win_l.set_margin(Edge::Top, 0);
                win_l.set_margin(Edge::Bottom, 0);
                win_l.set_size_request(mon_w, mon_h);

                cust_root_l.set_size_request(mon_w, mon_h);
                dstage_l.set_size_request(mon_w, mon_h);
                dstage_anim_l.set_size_request(mon_w, mon_h);
                dstage_anim_l.set_can_target(open_l.get());
                cust_root_l.put(&dstage_anim_l, 0.0, 0.0);

                // Configure [Trigger] independently from [Main panel]
                for cls in [
                    "edge-left",
                    "edge-right",
                    "edge-top",
                    "edge-bottom",
                    "edge-floating",
                ] {
                    slots_l.trigger_btn.remove_css_class(cls);
                }
                slots_l.trigger.set_margin_top(0);
                slots_l.trigger.set_margin_bottom(0);
                if let Some(tb) = resolved.blocks.get(&layout::SlotId::Trigger) {
                    slots_l.trigger.set_visible(tb.visible);
                    if tb.visible {
                        let (tx, ty, tw, th, edge_cls, horiz_trig) = match tb.dock_edge {
                            Some(layout::DockEdge::Left) => {
                                (0, tb.rect.y, 50, tb.rect.h.max(32), "edge-left", false)
                            }
                            Some(layout::DockEdge::Right) => (
                                (mon_w - 50).max(0),
                                tb.rect.y,
                                50,
                                tb.rect.h.max(32),
                                "edge-right",
                                false,
                            ),
                            Some(layout::DockEdge::Top) => {
                                (tb.rect.x, 0, tb.rect.w.max(32), 50, "edge-top", true)
                            }
                            Some(layout::DockEdge::Bottom) => (
                                tb.rect.x,
                                (mon_h - 50).max(0),
                                tb.rect.w.max(32),
                                50,
                                "edge-bottom",
                                true,
                            ),
                            None => (
                                tb.rect.x,
                                tb.rect.y,
                                tb.rect.w.max(24),
                                tb.rect.h.max(24),
                                "edge-floating",
                                true,
                            ),
                        };
                        if horiz_trig {
                            slots_l.trigger.add_css_class("edge-horizontal");
                        } else {
                            slots_l.trigger.remove_css_class("edge-horizontal");
                        }
                        slots_l.trigger_btn.add_css_class(edge_cls);
                        slots_l.trigger_btn.set_size_request(tw, th);
                        slots_l.trigger.set_size_request(tw, th);
                        slots_l.trigger.set_valign(gtk4::Align::Fill);
                        slots_l.trigger_btn.set_halign(gtk4::Align::Fill);
                        slots_l.trigger_btn.set_valign(gtk4::Align::Fill);
                        cust_root_l.put(&slots_l.trigger, tx as f64, ty as f64);
                    }
                } else {
                    slots_l.trigger.set_visible(false);
                }

                // Reset detail allowance if DetailPane is omitted/disabled in `.layout`
                let spec_allows_detail = spec
                    .blocks
                    .get(&layout::SlotId::DetailPane)
                    .map(|b| b.visible)
                    .unwrap_or(false);
                d_allow_l.set(spec_allows_detail);

                // Tighten chrome internal margins inside floating cards
                sr_w.set_margin_start(2);
                sr_w.set_margin_end(2);
                sr_w.set_margin_top(2);
                sr_w.set_margin_bottom(2);
                pr_w.set_margin_start(2);
                pr_w.set_margin_end(2);
                pr_w.set_margin_top(2);
                pr_w.set_margin_bottom(2);

                let mut min_x = mon_w;
                let mut max_x = 0;
                let mut min_y = mon_h;
                let mut max_y = 0;
                let mut has_drawer_block = false;
                let mut chrome_vis_updates: Vec<(layout::SlotId, bool)> = Vec::new();

                for (&sid, rb) in &resolved.blocks {
                    if sid == layout::SlotId::Trigger {
                        continue;
                    }
                    let Some(wrap) = wraps_l.get(&sid) else {
                        continue;
                    };
                    if let Some(ref extra) = rb.extra_class {
                        if !extra.trim().is_empty() {
                            wrap.add_css_class(extra.trim());
                            extra_cls_l
                                .borrow_mut()
                                .push((wrap.clone(), extra.trim().to_string()));
                        }
                    }
                    wrap.set_size_request(rb.rect.w, rb.rect.h);
                    let inner_w = (rb.rect.w - 8).max(28);
                    let inner_h = (rb.rect.h - 6).max(24);
                    let mut eff_visible = rb.visible;

                    match sid {
                        layout::SlotId::TabList => {
                            slots_l.tab_list.set_propagate_natural_width(false);
                            slots_l.tab_list.set_propagate_natural_height(false);
                            if rb.orientation == Orientation::Horizontal {
                                slots_l.tab_list.set_policy(
                                    gtk4::PolicyType::Automatic,
                                    gtk4::PolicyType::Never,
                                );
                                slots_l.tab_list.set_vexpand(true);
                                slots_l.tab_list.set_hexpand(true);
                            } else {
                                slots_l.tab_list.set_policy(
                                    gtk4::PolicyType::Never,
                                    gtk4::PolicyType::Automatic,
                                );
                                slots_l.tab_list.set_vexpand(true);
                                slots_l.tab_list.set_hexpand(true);
                            }
                            slots_l.tab_list.set_min_content_width(-1);
                            slots_l.tab_list.set_min_content_height(-1);
                            slots_l.tab_list.set_max_content_width(inner_w);
                            slots_l.tab_list.set_max_content_height(inner_h);
                            slots_l.tab_list.set_min_content_width(inner_w);
                            slots_l.tab_list.set_min_content_height(inner_h);
                            slots_l.tab_list.set_visible(eff_visible);
                            wrap.append(&slots_l.tab_list);
                            wrap.set_visible(eff_visible);
                        }
                        layout::SlotId::MainPanel => {
                            slots_l.main_panel.set_min_content_width(-1);
                            slots_l.main_panel.set_min_content_height(-1);
                            slots_l.main_panel.set_max_content_width(inner_w);
                            slots_l.main_panel.set_max_content_height(inner_h);
                            slots_l.main_panel.set_min_content_width(inner_w);
                            slots_l.main_panel.set_min_content_height(inner_h);
                            slots_l.main_panel.set_width_request(inner_w);
                            slots_l.main_panel.set_height_request(inner_h);
                            slots_l.stack.set_size_request(inner_w, inner_h);
                            slots_l.main_panel.set_visible(eff_visible);
                            wrap.append(&slots_l.main_panel);
                            wrap.set_visible(eff_visible);
                        }
                        layout::SlotId::DetailPane => {
                            slots_l.detail_host.set_size_request(inner_w, inner_h);
                            for h in handles_l.borrow().values() {
                                if let Some(ref dp) = h.detail_pane {
                                    dp.set_width_request(inner_w);
                                }
                            }
                            wrap.append(&slots_l.detail_host);
                            wrap.set_visible(eff_visible);
                        }
                        layout::SlotId::Workspaces => {
                            eff_visible = rb.visible && lay.chrome.show_top_bar;
                            slots_l.workspaces.set_visible(eff_visible);
                            slots_l.workspaces.set_hexpand(true);
                            slots_l.workspaces.set_vexpand(true);
                            slots_l.workspaces.set_valign(gtk4::Align::Center);
                            wrap.append(&slots_l.workspaces);
                            wrap.set_visible(eff_visible);
                        }
                        layout::SlotId::Tray => {
                            eff_visible =
                                rb.visible && (lay.chrome.show_tray || lay.chrome.show_status_strip);
                            slots_l.tray.set_orientation(rb.orientation);
                            slots_l.tray.set_hexpand(true);
                            slots_l.tray.set_vexpand(true);
                            slots_l.tray.set_valign(gtk4::Align::Center);
                            tr_w.set_visible(lay.chrome.show_tray);
                            st_w.set_visible(lay.chrome.show_status_strip);
                            slots_l.tray.set_visible(eff_visible);
                            wrap.append(&slots_l.tray);
                            wrap.set_visible(eff_visible);
                        }
                        layout::SlotId::Weather => {
                            eff_visible =
                                rb.visible && (lay.chrome.show_weather || lay.chrome.show_clock);
                            slots_l.weather.set_orientation(rb.orientation);
                            slots_l.weather.set_hexpand(true);
                            slots_l.weather.set_vexpand(true);
                            slots_l.weather.set_valign(gtk4::Align::Center);
                            we_w.set_visible(lay.chrome.show_weather);
                            cl_w.set_visible(lay.chrome.show_clock);
                            slots_l.weather.set_visible(eff_visible);
                            wrap.append(&slots_l.weather);
                            wrap.set_visible(eff_visible);
                        }
                        layout::SlotId::PowerRow => {
                            eff_visible = rb.visible
                                && (lay.chrome.show_session_row || lay.chrome.show_power_row);
                            slots_l.power_row.set_orientation(rb.orientation);
                            let horiz = rb.orientation == Orientation::Horizontal;
                            slots_l.power_row.set_spacing(if horiz { 6 } else { 2 });
                            slots_l.power_row.set_hexpand(true);
                            slots_l.power_row.set_vexpand(true);
                            slots_l.power_row.set_valign(gtk4::Align::Center);
                            sr_w.set_hexpand(horiz);
                            sr_w.set_valign(gtk4::Align::Center);
                            pr_w.set_hexpand(horiz);
                            pr_w.set_valign(gtk4::Align::Center);
                            sr_w.set_visible(lay.chrome.show_session_row);
                            pr_w.set_visible(lay.chrome.show_power_row);
                            slots_l.power_row.set_visible(eff_visible);
                            wrap.append(&slots_l.power_row);
                            wrap.set_visible(eff_visible);
                        }
                        layout::SlotId::ReloadButton => {
                            eff_visible = rb.visible && lay.chrome.show_reload_btn;
                            slots_l.reload_btn.set_visible(eff_visible);
                            slots_l.reload_btn.set_hexpand(true);
                            slots_l.reload_btn.set_vexpand(true);
                            slots_l.reload_btn.set_valign(gtk4::Align::Center);
                            wrap.append(&slots_l.reload_btn);
                            wrap.set_visible(eff_visible);
                        }
                        layout::SlotId::Trigger => {}
                    }
                    chrome_vis_updates.push((sid, eff_visible));

                    if rb.always_visible {
                        cust_root_l.put(wrap, rb.rect.x as f64, rb.rect.y as f64);
                    } else {
                        dstage_l.put(wrap, rb.rect.x as f64, rb.rect.y as f64);
                        if eff_visible || sid == layout::SlotId::DetailPane {
                            has_drawer_block = true;
                            min_x = min_x.min(rb.rect.x);
                            max_x = max_x.max(rb.rect.x + rb.rect.w);
                            min_y = min_y.min(rb.rect.y);
                            max_y = max_y.max(rb.rect.y + rb.rect.h);
                        }
                    }
                }
                for (sid, vis) in chrome_vis_updates {
                    if let Some(b) = resolved.blocks.get_mut(&sid) {
                        b.visible = vis;
                    }
                }
                if !has_drawer_block {
                    min_x = 0;
                    max_x = mon_w;
                    min_y = 0;
                    max_y = mon_h;
                }

                let stage_css = match resolved.slide {
                    layout::SlideDir::Left => format!(
                        ".layout-drawer-stage {{ transform: translateX(-{}px); opacity: 1.0; }}
                         .layout-drawer-stage.open {{ transform: translateX(0px); opacity: 1.0; }}",
                        (max_x + 24).max(200)
                    ),
                    layout::SlideDir::Right => format!(
                        ".layout-drawer-stage {{ transform: translateX({}px); opacity: 1.0; }}
                         .layout-drawer-stage.open {{ transform: translateX(0px); opacity: 1.0; }}",
                        (mon_w - min_x + 24).max(200)
                    ),
                    layout::SlideDir::Top => format!(
                        ".layout-drawer-stage {{ transform: translateY(-{}px); opacity: 1.0; }}
                         .layout-drawer-stage.open {{ transform: translateY(0px); opacity: 1.0; }}",
                        (max_y + 24).max(200)
                    ),
                    layout::SlideDir::Bottom => format!(
                        ".layout-drawer-stage {{ transform: translateY({}px); opacity: 1.0; }}
                         .layout-drawer-stage.open {{ transform: translateY(0px); opacity: 1.0; }}",
                        (mon_h - min_y + 24).max(200)
                    ),
                    layout::SlideDir::Fade => {
                        ".layout-drawer-stage { transform: translateY(-18px) scale(0.97); opacity: 0.0; }
                         .layout-drawer-stage.open { transform: translateY(0px) scale(1.0); opacity: 1.0; }"
                            .to_string()
                    }
                    layout::SlideDir::None => {
                        ".layout-drawer-stage { transform: none; opacity: 0.0; transition: none; }
                         .layout-drawer-stage.open { transform: none; opacity: 1.0; transition: none; }"
                            .to_string()
                    }
                };
                dyn_prov_l.load_from_string(&stage_css);

                if open_l.get() {
                    dstage_anim_l.add_css_class("open");
                } else {
                    dstage_anim_l.remove_css_class("open");
                }
                if win_l.child().as_ref() != Some(cust_root_l.upcast_ref()) {
                    win_l.set_child(Some(&cust_root_l));
                }
                shaders::set_layout_mode(
                    false,
                    Some((min_x, min_y, (max_x - min_x).max(1), (max_y - min_y).max(1))),
                );
            }

            ACTIVE_RESOLVED_LAYOUT.with(|slot| *slot.borrow_mut() = Some(resolved));
            media_l.set_enabled(lay.chrome.show_media_popout);
            vim_sync_indicator(&win_l, &vb_w, &db_l, &dstage_anim_l);
            move_to_monitor(&win_l, None);
            update_input_region(&win_l, open_l.get(), db_l.width());
            geom_l();
            IN_LAYOUT_REBUILD.with(|c| c.set(false));
        })
    };
    LAYOUT_REBUILD_GLOBAL.with(|slot| *slot.borrow_mut() = Some(apply_layout_and_chrome.clone()));
    THEME_RELOAD_GLOBAL.with(|slot| *slot.borrow_mut() = Some(reload_theme.clone()));

    {
        let vb_f = vim_mode_badge.clone();
        let db_f = dash_box.clone();
        let ds_f = drawer_stage_anim.clone();
        window.connect_focus_widget_notify(move |win| {
            vim_sync_indicator(win, &vb_f, &db_f, &ds_f);
        });
    }

    let pointer_hits_trigger = |x: f64, y: f64| -> bool {
        ACTIVE_RESOLVED_LAYOUT.with(|slot| {
            let borrow = slot.borrow();
            let Some(res) = borrow.as_ref() else {
                return true;
            };
            if res.is_classic_sidebar {
                return true;
            }
            trigger_rect_for_layout(res)
                .map(|r| r.contains(x, y))
                .unwrap_or(false)
        })
    };

    let win_motion = EventControllerMotion::new();
    let btn_motion = trigger_btn.clone();
    let hovered_motion = is_hovered.clone();
    let open_motion = is_open.clone();
    let closing_motion = is_closing.clone();

    win_motion.connect_enter(move |_, x, y| {
        if !open_motion.get() && !closing_motion.get() && pointer_hits_trigger(x, y) {
            hovered_motion.set(true);
            btn_motion.add_css_class("peeking");
            if config::get().layout.trigger_hover_open {
                btn_motion.emit_clicked();
            }
        }
    });

    {
        let btn_m = trigger_btn.clone();
        let hov_m = is_hovered.clone();
        let open_m = is_open.clone();
        let closing_m = is_closing.clone();
        win_motion.connect_motion(move |_, x, y| {
            if open_m.get() || closing_m.get() {
                return;
            }
            if pointer_hits_trigger(x, y) {
                if !hov_m.get() {
                    hov_m.set(true);
                    btn_m.add_css_class("peeking");
                    if config::get().layout.trigger_hover_open {
                        btn_m.emit_clicked();
                    }
                }
            } else if hov_m.get() {
                hov_m.set(false);
                btn_m.remove_css_class("peeking");
            }
        });
    }

    let btn_leave = trigger_btn.clone();
    let hovered_leave = is_hovered.clone();
    win_motion.connect_leave(move |_| {
        hovered_leave.set(false);
        let btn_delayed = btn_leave.clone();
        let hovered_check = hovered_leave.clone();
        glib::timeout_add_local_once(Duration::from_millis(100), move || {
            if !hovered_check.get() {
                btn_delayed.remove_css_class("peeking");
            }
        });
    });
    window.add_controller(win_motion);

    // DYNAMIC CLOSE-CLICK HANDLER
    let win_click = GestureClick::builder().button(1).build();
    let btn_win_click = trigger_btn.clone();
    let open_win_click = is_open.clone();
    let dash_box_click = dash_box.clone();
    let win_for_click = window.clone();
    win_click.connect_pressed(move |_, _, x, y| {
        let is_custom = ACTIVE_RESOLVED_LAYOUT.with(|slot| {
            slot.borrow()
                .as_ref()
                .map(|r| !r.is_classic_sidebar)
                .unwrap_or(false)
        });
        if is_custom {
            let hit_trig = ACTIVE_RESOLVED_LAYOUT.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .and_then(trigger_rect_for_layout)
                    .map(|r| r.contains(x, y))
                    .unwrap_or(false)
            });
            if hit_trig {
                btn_win_click.emit_clicked();
            }
            return;
        }
        if !open_win_click.get() {
            btn_win_click.emit_clicked();
        } else {
            let current_w = dash_box_click.width() as f64;
            let dash_edge = if current_w > 0.0 {
                current_w
            } else {
                BASE_DASH_WIDTH as f64
            };
            let is_right = config::get().layout.side == "right";
            let clicked_trigger = if is_right {
                let win_w = win_for_click.width() as f64;
                x <= (win_w - dash_edge)
            } else {
                x >= dash_edge
            };
            if clicked_trigger {
                btn_win_click.emit_clicked();
            }
        }
    });
    window.add_controller(win_click);

    let drawer_clone = drawer_container.clone();
    let dstage_toggle = drawer_stage.clone();
    let dstage_anim_toggle = drawer_stage_anim.clone();
    let handles_toggle = loaded_handles.clone();
    let media_for_toggle = media_handle.clone();
    let stickies_for_toggle = stickies_handle.clone();
    let module_events_for_toggle = module_events.clone();
    let stack_for_open = stack.clone();
    let build_slot_toggle = build_tab_into_slot.clone();
    let unload_toggle = unload_stateless_tabs.clone();
    let sidebar_for_open = sidebar_nav_scroll.clone();
    let window_clone = window.clone();
    let hovered_click = is_hovered.clone();
    let open_click = is_open.clone();
    let closing_click = is_closing.clone();
    let dash_box_btn = dash_box.clone();
    let sidebar_col_btn = sidebar_column.clone();
    let ws_widget_btn = workspaces_widget.clone();
    let geom_open = schedule_geometry_sync.clone();
    let slide_gen = Rc::new(Cell::new(0u64));

    trigger_btn.connect_clicked(move |btn| {
        let currently_open = open_click.get();
        let cur_gen = slide_gen.get().wrapping_add(1);
        slide_gen.set(cur_gen);

        if !currently_open {
            move_to_monitor(&window_clone, None);
            open_click.set(true);
            closing_click.set(false);
            sounds::play(sounds::SoundEvent::DashOpen);
            media_for_toggle.set_dashboard_open(true);
            stickies_for_toggle.set_dashboard_open(true);
            module_events_for_toggle.publish(module_api::CoreEvent::DrawerToggled(true));
            for desc in modules_gen::all_modules() {
                if let Some(cb) = desc.on_drawer_state {
                    cb(true);
                }
            }

            // Keep `.dash-hibernated` ON during the slide transition so GTK4 reuses
            // the stage's cached `GskRenderNode` in O(1) on every frame of the slide!
            if !dash_box_btn.has_css_class("dash-hibernated") {
                dash_box_btn.add_css_class("dash-hibernated");
            }
            if !dstage_toggle.has_css_class("dash-hibernated") {
                dstage_toggle.add_css_class("dash-hibernated");
            }

            // Use Exclusive keyboard interactivity while open so pressing SUPER immediately
            // steals and holds keyboard focus even when the cursor is over another window
            // (Hyprland follow_mouse won't steal it back). Closing resets to None.
            window_clone.set_keyboard_mode(KeyboardMode::Exclusive);
            update_input_region(&window_clone, true, dash_box_btn.width());
            geom_open();
            window_clone.present();

            if let Some(cur) = stack_for_open.visible_child_name() {
                build_slot_toggle(cur.as_str());
            }
            {
                let vcfg = config::get().bindings.vim;
                if vcfg.enabled && vcfg.start_in_normal {
                    vim_exit_insert_to_normal(
                        &window_clone,
                        &stack_for_open,
                        sidebar_for_open.upcast_ref(),
                    );
                }
            }

            btn.add_css_class("riding");
            drawer_clone.add_css_class("open");
            dstage_anim_toggle.set_can_target(true);
            dstage_anim_toggle.add_css_class("open");

            let open_ms = config::get().layout.anim_duration_ms.max(16);
            shaders::set_drawer_transition(true, open_ms);
            shaders::trigger_event_pulse();
            let gen_chk = slide_gen.clone();
            let open_chk = open_click.clone();
            let db_open_done = dash_box_btn.clone();
            let ds_open_done = dstage_toggle.clone();
            let sb_settle = sidebar_col_btn.clone();
            let ws_settle = ws_widget_btn.clone();
            glib::timeout_add_local_once(Duration::from_millis(open_ms), move || {
                if gen_chk.get() == cur_gen && open_chk.get() {
                    // Unfreeze interactive hover/active animations now that the slide has landed!
                    db_open_done.remove_css_class("dash-hibernated");
                    ds_open_done.remove_css_class("dash-hibernated");
                    // Settle persistent chrome once after first open so future drawer toggles
                    // never re-trigger 1-shot mount @keyframes (`hud-lock-in` / `cyber-unfold`).
                    if !sb_settle.has_css_class("lily-settled") {
                        let sb_s = sb_settle.clone();
                        let ws_s = ws_settle.clone();
                        let ds_s = ds_open_done.clone();
                        glib::timeout_add_local_once(Duration::from_millis(360), move || {
                            sb_s.add_css_class("lily-settled");
                            ws_s.add_css_class("lily-settled");
                            ds_s.add_css_class("lily-settled");
                        });
                    }
                }
            });
        } else {
            open_click.set(false);
            closing_click.set(true);
            hovered_click.set(false);
            sounds::play(sounds::SoundEvent::DashClose);
            media_for_toggle.set_dashboard_open(false);
            stickies_for_toggle.set_dashboard_open(false);
            module_events_for_toggle.publish(module_api::CoreEvent::DrawerToggled(false));
            for desc in modules_gen::all_modules() {
                if let Some(cb) = desc.on_drawer_state {
                    cb(false);
                }
            }

            // Freeze child animations & transitions BEFORE Frame 1 of the close slide so GTK4
            // slides the retained `GskRenderNode` in O(1) without ticking blurred box-shadows!
            dash_box_btn.add_css_class("dash-hibernated");
            dstage_toggle.add_css_class("dash-hibernated");

            // Cleanly dismiss every open Popover (right-click menus, Entry context menus, etc.)
            // BEFORE shrinking the layer-shell input region so GTK4 never keeps an orphaned
            // Wayland popup pointer grab that breaks clicking.
            module_api::popdown_all_popovers(window_clone.upcast_ref());

            let mut panes_to_hide: Vec<gtk4::Widget> = Vec::new();
            let mut hide_cbs: Vec<Rc<dyn Fn()>> = Vec::new();
            for h in handles_toggle.borrow().values() {
                if let Some(ref dp) = h.detail_pane {
                    if dp.get_visible() {
                        panes_to_hide.push(dp.clone());
                    }
                }
                if let Some(ref hide_cb) = h.on_hide {
                    hide_cbs.push(hide_cb.clone());
                }
            }
            for dp in panes_to_hide {
                dp.set_visible(false);
            }
            for hide_cb in hide_cbs {
                hide_cb();
            }
            window_clone.set_keyboard_mode(KeyboardMode::None);
            drawer_clone.remove_css_class("open");
            dstage_anim_toggle.set_can_target(false);
            dstage_anim_toggle.remove_css_class("open");
            btn.remove_css_class("peeking");

            let btn_after = btn.clone();
            let win_after = window_clone.clone();
            let open_after = open_click.clone();
            let closing_after = closing_click.clone();
            let gen_chk = slide_gen.clone();

            let close_ms = config::get().layout.anim_duration_ms.max(16);
            shaders::set_drawer_transition(false, close_ms);
            let unload_idle = unload_toggle.clone();
            glib::timeout_add_local_once(Duration::from_millis(close_ms), move || {
                if gen_chk.get() == cur_gen {
                    closing_after.set(false);
                    if !open_after.get() {
                        btn_after.remove_css_class("riding");
                        update_input_region(&win_after, false, 0);
                        shaders::notify_drawer_closed_idle();
                        module_api::trim_heap_memory();
                        let gen_un = gen_chk.clone();
                        let open_un = open_after.clone();
                        let unload_un = unload_idle.clone();
                        glib::timeout_add_local_once(Duration::from_secs(30), move || {
                            if gen_un.get() == cur_gen && !open_un.get() {
                                unload_un();
                            }
                        });
                    }
                }
            });
        }
    });

    let key_controller = EventControllerKey::new();
    key_controller.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let btn_esc = trigger_btn.clone();
    let open_esc = is_open.clone();
    let stack_kbd = stack.clone();
    let win_kbd = window.clone();
    let sb_kbd = sidebar_nav_scroll.clone();
    let handles_kbd = loaded_handles.clone();
    let pending_chord: Rc<RefCell<Option<(char, std::time::Instant)>>> =
        Rc::new(RefCell::new(None));

    key_controller.connect_key_pressed(move |_, key, _, mods| {
        if !open_esc.get() {
            return glib::Propagation::Proceed;
        }
        let bcfg = config::get().bindings;

        // 1. Ctrl/Alt + 1..9 Quick Tab Jump (works in both Normal and Insert modes)
        if bcfg.tab_jump_enabled {
            let want_mod = if bcfg.tab_jump_mod.eq_ignore_ascii_case("alt") {
                mods.contains(gdk::ModifierType::ALT_MASK)
            } else {
                mods.contains(gdk::ModifierType::CONTROL_MASK)
            };
            if want_mod {
                let digit = match key {
                    gdk::Key::_1 => Some(0usize),
                    gdk::Key::_2 => Some(1),
                    gdk::Key::_3 => Some(2),
                    gdk::Key::_4 => Some(3),
                    gdk::Key::_5 => Some(4),
                    gdk::Key::_6 => Some(5),
                    gdk::Key::_7 => Some(6),
                    gdk::Key::_8 => Some(7),
                    gdk::Key::_9 => Some(8),
                    _ => None,
                };
                if let Some(idx) = digit {
                    *pending_chord.borrow_mut() = None;
                    let loaded_tabs: Vec<String> = config::get()
                        .layout
                        .sidebar_items
                        .into_iter()
                        .filter(|it| config::is_sidebar_tab_id(it))
                        .collect();
                    if let Some(tab_id) = loaded_tabs.get(idx) {
                        stack_kbd.set_visible_child_name(tab_id);
                        return glib::Propagation::Stop;
                    }
                }
            }
        }

        // 2. Classic non-Vim behavior when Vim mode is disabled
        if !bcfg.vim.enabled {
            if key == gdk::Key::Escape && bcfg.esc_to_close {
                btn_esc.emit_clicked();
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
        }

        // 3. Modal Vim Navigation Engine
        if vim_handle_key_press(
            key,
            mods,
            &bcfg,
            &win_kbd,
            &stack_kbd,
            sb_kbd.upcast_ref(),
            &handles_kbd,
            &btn_esc,
            &pending_chord,
        ) {
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    window.add_controller(key_controller);

    // Passive global UI sound triggers across all modules (hover + click + destructive click)
    {
        let db_snd_hib = dash_box.clone();
        let db_snd_pos = dash_box.clone();
        let ds_snd = drawer_stage.clone();
        let win_snd = window.clone();
        let geom_snd = schedule_geometry_sync.clone();
        attach_standard_sound_hooks(
            &window,
            is_open.clone(),
            Rc::new(move || {
                let is_custom = ACTIVE_RESOLVED_LAYOUT.with(|slot| {
                    slot.borrow()
                        .as_ref()
                        .map(|r| !r.is_classic_sidebar)
                        .unwrap_or(false)
                });
                if is_custom {
                    ds_snd.has_css_class("dash-hibernated")
                } else {
                    db_snd_hib.has_css_class("dash-hibernated")
                }
            }),
            Some(Rc::new(move |x, y| {
                let is_custom = ACTIVE_RESOLVED_LAYOUT.with(|slot| {
                    slot.borrow()
                        .as_ref()
                        .map(|r| !r.is_classic_sidebar)
                        .unwrap_or(false)
                });
                if is_custom {
                    shaders::set_mouse_pos(
                        x,
                        y,
                        win_snd.width().max(1) as f64,
                        win_snd.height().max(1) as f64,
                    );
                } else {
                    shaders::set_mouse_pos(
                        x,
                        y,
                        db_snd_pos.width().max(1) as f64,
                        db_snd_pos.height().max(1) as f64,
                    );
                }
            })),
            Some(Rc::new(move || {
                let is_custom = ACTIVE_RESOLVED_LAYOUT.with(|slot| {
                    slot.borrow()
                        .as_ref()
                        .map(|r| !r.is_classic_sidebar)
                        .unwrap_or(false)
                });
                if is_custom {
                    geom_snd();
                }
            })),
        );
    }

    drawer_container.append(&dash_box);
    drawer_container.append(&trigger_wrapper);

    window.set_child(Some(&drawer_container));
    // Ensure monitor logical dimensions are synced before `apply_layout_and_chrome` (so custom
    // `@dash-kind: shell` modules receive real monitor geometry on initial build).
    move_to_monitor(&window, None);
    apply_layout_and_chrome();

    // Mount `@dash-kind: overlay` modules once monitor geometry and theme state are ready.
    let mut built_overlays = Vec::new();
    for desc in &compiled_modules {
        if desc.kind == module_api::ModuleKind::Overlay {
            built_overlays.push((desc.build)(&module_ctx));
        }
    }
    OVERLAY_HANDLES_GLOBAL.with(|slot| {
        *slot.borrow_mut() = built_overlays;
    });

    shaders::force_reload();

    // Event-driven Wayland surface resize hooks (replaces permanent win_tick frame-clock polling!)
    {
        let geom_realize = schedule_geometry_sync.clone();
        window.connect_realize(move |win| {
            sync_active_monitor_geometry_now();
            geom_realize();
            if let Some(surface) = win.surface() {
                let g_w = geom_realize.clone();
                surface.connect_width_notify(move |_| g_w());
                let g_h = geom_realize.clone();
                surface.connect_height_notify(move |_| {
                    sync_active_monitor_geometry_now();
                    g_h();
                });
                let g_s = geom_realize.clone();
                surface.connect_scale_factor_notify(move |_| {
                    sync_active_monitor_geometry_now();
                    g_s();
                });
            }
        });
    }

    // --- START HYPRLAND IPC LISTENER ---
    enum HyprIpcEvent {
        Monitor(String),
        ExternalFocus,
        MonitorsChanged,
    }
    let (tx_ipc, rx_ipc) = std::sync::mpsc::channel::<HyprIpcEvent>();

    std::thread::spawn(move || {
        let signature = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default();
        let runtime_dir =
            std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/user/1000".to_string());
        let sock_path = format!("{}/hypr/{}/.socket2.sock", runtime_dir, signature);

        loop {
            if let Ok(stream) = std::os::unix::net::UnixStream::connect(&sock_path) {
                let reader = std::io::BufReader::new(stream);
                for line in std::io::BufRead::lines(reader).map_while(Result::ok) {
                    if let Some(rest) = line.strip_prefix("focusedmon>>") {
                        if let Some((mon_name, _)) = rest.split_once(',') {
                            let _ = tx_ipc.send(HyprIpcEvent::Monitor(mon_name.to_string()));
                        }
                    } else if line.starts_with("monitoradded>>")
                        || line.starts_with("monitorremoved>>")
                        || line.starts_with("configreloaded>>")
                    {
                        let _ = tx_ipc.send(HyprIpcEvent::MonitorsChanged);
                    } else if line.starts_with("activewindowv2>>")
                        || line.starts_with("workspace>>")
                        || line.starts_with("openwindow>>")
                    {
                        let _ = tx_ipc.send(HyprIpcEvent::ExternalFocus);
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    });

    let win_focus = window.clone();
    let open_focus = is_open.clone();
    let dash_box_ipc = dash_box.clone();

    glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
        let mut latest_mon: Option<String> = None;
        let mut yield_focus = false;
        let mut mons_changed = false;
        while let Ok(ev) = rx_ipc.try_recv() {
            match ev {
                HyprIpcEvent::Monitor(mon) => latest_mon = Some(mon),
                HyprIpcEvent::ExternalFocus => yield_focus = true,
                HyprIpcEvent::MonitorsChanged => mons_changed = true,
            }
        }

        let shell_active = ACTIVE_SHELL_GLOBAL.with(|slot| slot.borrow().is_some());
        if shell_active {
            if mons_changed {
                APPLIED_GDK_MON.with(|slot| slot.borrow_mut().clear());
                if let Some(mon) = resolve_gdk_monitor(None) {
                    let conn = mon.connector().map(|c| c.to_string());
                    if let Some(ref c) = conn {
                        APPLIED_GDK_MON.with(|slot| *slot.borrow_mut() = c.clone());
                    }
                    let g = mon.geometry();
                    set_active_monitor_logical_size(g.width(), g.height());
                    sync_module_monitor_info(
                        conn.as_deref(),
                        g.width(),
                        g.height(),
                        mon.scale_factor() as f64,
                    );
                }
            }
            if let Some(mon_name) = latest_mon {
                if let Some(mon) = resolve_gdk_monitor(Some(&mon_name)) {
                    APPLIED_GDK_MON.with(|slot| *slot.borrow_mut() = mon_name.clone());
                    let g = mon.geometry();
                    set_active_monitor_logical_size(g.width(), g.height());
                    sync_module_monitor_info(
                        Some(&mon_name),
                        g.width(),
                        g.height(),
                        mon.scale_factor() as f64,
                    );
                }
            }
            return glib::ControlFlow::Continue;
        }

        if yield_focus && open_focus.get() {
            win_focus.set_keyboard_mode(KeyboardMode::OnDemand);
        }

        if mons_changed {
            APPLIED_GDK_MON.with(|slot| slot.borrow_mut().clear());
            move_to_monitor(&win_focus, None);
            let win_region = win_focus.clone();
            let o = open_focus.get();
            let db_w = dash_box_ipc.width();
            glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || {
                sync_active_monitor_geometry_now();
                update_input_region(&win_region, o, db_w);
            });
        }

        if let Some(mon_name) = latest_mon {
            move_to_monitor(&win_focus, Some(&mon_name));

            let win_region = win_focus.clone();
            let o = open_focus.get();
            let db_w = dash_box_ipc.width();

            glib::timeout_add_local_once(std::time::Duration::from_millis(100), move || {
                sync_active_monitor_geometry_now();
                update_input_region(&win_region, o, db_w);
            });
        }
        glib::ControlFlow::Continue
    });
    // --- END HYPRLAND IPC LISTENER ---

    // Map the window hitbox dynamically so it doesn't break if you move screens while it's open
    let open_map = is_open.clone();
    let dash_box_map = dash_box.clone();
    let geom_map = schedule_geometry_sync.clone();
    window.connect_map(move |win| {
        if ACTIVE_SHELL_GLOBAL.with(|slot| slot.borrow().is_some()) {
            return;
        }
        update_input_region(win, open_map.get(), dash_box_map.width());
        geom_map();
    });

    if ACTIVE_SHELL_GLOBAL.with(|slot| slot.borrow().is_none()) {
        move_to_monitor(&window, None);
        window.present();
    }

    {
        let slots_shut = shell_slots.clone();
        let storages_shut = module_ctx.storages.clone();
        SHUTDOWN_HOOK_GLOBAL.with(|slot| {
            *slot.borrow_mut() = Some(Rc::new(move || {
                teardown_active_shell(&slots_shut);
                for st in storages_shut.borrow().values() {
                    st.flush();
                }
            }));
        });
    }

    let set_shell_cb: Rc<dyn Fn(&str) -> Result<String, String>> = {
        let mods_s = compiled_modules.clone();
        Rc::new(move |raw: &str| {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("default")
                || trimmed.eq_ignore_ascii_case("standard")
                || trimmed.eq_ignore_ascii_case("none")
            {
                config::update(|c| c.active_shell.clear());
                trigger_layout_rebuild();
                return Ok(String::new());
            }
            let Some(desc) = mods_s
                .iter()
                .find(|m| m.kind == module_api::ModuleKind::Shell && m.id == trimmed)
            else {
                return Err(format!("Unknown @dash-kind: shell module '{}'", trimmed));
            };
            config::update(|c| c.active_shell = desc.id.to_string());
            trigger_layout_rebuild();
            Ok(desc.id.to_string())
        })
    };

    DashHandle {
        toggle: toggle_cb,
        set_open: set_open_cb,
        switch_tab: switch_tab_cb,
        active_tab: active_tab_cb,
        set_shell: set_shell_cb,
        is_open,
        reload_theme,
    }
}

// ==========================================
// MODAL VIM NAVIGATION ENGINE
// ==========================================

fn vim_is_text_input(w: &gtk4::Widget) -> bool {
    let mut cur = Some(w.clone());
    for _ in 0..4 {
        let Some(node) = cur else { break };
        if node.is::<gtk4::Text>()
            || node.is::<gtk4::Entry>()
            || node.is::<gtk4::SearchEntry>()
            || node.is::<gtk4::PasswordEntry>()
            || node.is::<gtk4::SpinButton>()
            || node.is::<gtk4::TextView>()
        {
            return true;
        }
        cur = node.parent();
    }
    false
}

thread_local! {
    static VIM_PREV_INSERT_MODE: Cell<Option<bool>> = const { Cell::new(None) };
}

fn vim_sync_indicator(
    win: &ApplicationWindow,
    badge: &Label,
    dash_box: &Box,
    drawer_stage_anim: &Box,
) {
    let vcfg = config::get().bindings.vim;
    if vcfg.enabled {
        win.add_css_class("vim-enabled");
    } else {
        win.remove_css_class("vim-enabled");
    }
    badge.set_visible(vcfg.enabled && vcfg.show_mode_badge);
    if vcfg.enabled {
        let is_ins = GtkWindowExt::focus(win)
            .as_ref()
            .map(vim_is_text_input)
            .unwrap_or(false);
        if is_ins {
            badge.set_label("INS");
            badge.add_css_class("insert");
        } else {
            badge.set_label("NRM");
            badge.remove_css_class("insert");
        }
        let drawer_open = dash_box
            .parent()
            .map(|p| p.has_css_class("open"))
            .unwrap_or(false)
            || drawer_stage_anim.has_css_class("open");
        VIM_PREV_INSERT_MODE.with(|slot| {
            if let Some(prev) = slot.get() {
                if prev != is_ins && drawer_open {
                    sounds::play(sounds::SoundEvent::VimMode);
                }
            }
            slot.set(Some(is_ins));
        });
    }
}

fn vim_find_open_popover(root: &gtk4::Widget) -> Option<gtk4::Popover> {
    if let Some(pop) = root.downcast_ref::<gtk4::Popover>() {
        if pop.is_visible() {
            return Some(pop.clone());
        }
    }
    let mut child = root.first_child();
    while let Some(c) = child {
        let next = c.next_sibling();
        if c.is_visible() {
            if let Some(found) = vim_find_open_popover(&c) {
                return Some(found);
            }
        }
        child = next;
    }
    None
}

fn vim_collect_buttons(root: &gtk4::Widget, allow_root_popover: bool, out: &mut Vec<gtk4::Widget>) {
    if !root.is_visible() || !root.is_sensitive() {
        return;
    }
    if !allow_root_popover && root.is::<gtk4::Popover>() {
        return;
    }
    if root.is::<gtk4::SearchEntry>()
        || root.is::<gtk4::Entry>()
        || root.is::<gtk4::PasswordEntry>()
        || root.is::<gtk4::SpinButton>()
        || root.is::<gtk4::TextView>()
        || root.is::<gtk4::Text>()
    {
        return;
    }
    if root.is::<gtk4::Button>()
        || root.is::<gtk4::ToggleButton>()
        || root.is::<gtk4::CheckButton>()
        || root.is::<gtk4::Switch>()
        || root.is::<gtk4::Scale>()
        || root.is::<gtk4::DropDown>()
        || root.is::<gtk4::Calendar>()
    {
        if root.can_focus() && root.is_mapped() {
            out.push(root.clone());
        }
        return;
    }
    if let Some(stk) = root.downcast_ref::<gtk4::Stack>() {
        if let Some(vis) = stk.visible_child() {
            vim_collect_buttons(&vis, false, out);
        }
        return;
    }
    let mut child = root.first_child();
    while let Some(c) = child {
        let next = c.next_sibling();
        vim_collect_buttons(&c, false, out);
        child = next;
    }
}

fn vim_collect_text_inputs(
    root: &gtk4::Widget,
    searches: &mut Vec<gtk4::Widget>,
    others: &mut Vec<gtk4::Widget>,
) {
    if !root.is_visible() || !root.is_sensitive() || root.is::<gtk4::Popover>() {
        return;
    }
    if root.is::<gtk4::SearchEntry>() {
        if root.is_mapped() {
            searches.push(root.clone());
        }
        return;
    }
    if root.is::<gtk4::Entry>()
        || root.is::<gtk4::PasswordEntry>()
        || root.is::<gtk4::SpinButton>()
        || root.is::<gtk4::TextView>()
    {
        if root.is_mapped() {
            others.push(root.clone());
        }
        return;
    }
    if let Some(stk) = root.downcast_ref::<gtk4::Stack>() {
        if let Some(vis) = stk.visible_child() {
            vim_collect_text_inputs(&vis, searches, others);
        }
        return;
    }
    let mut child = root.first_child();
    while let Some(c) = child {
        let next = c.next_sibling();
        vim_collect_text_inputs(&c, searches, others);
        child = next;
    }
}

fn vim_scroll_into_view(target: &gtk4::Widget) {
    let mut cur = target.parent();
    while let Some(p) = cur {
        if let Some(sw) = p.downcast_ref::<gtk4::ScrolledWindow>() {
            let v_on = sw.vscrollbar_policy() != gtk4::PolicyType::Never;
            let h_on = sw.hscrollbar_policy() != gtk4::PolicyType::Never;
            if v_on || h_on {
                if let Some(content) = sw.child() {
                    if let Some(bounds) = target.compute_bounds(&content) {
                        let pad = 12.0;
                        if v_on {
                            let vadj = sw.vadjustment();
                            let page = vadj.page_size();
                            let cur_v = vadj.value();
                            let top = bounds.y() as f64;
                            let bot = (bounds.y() + bounds.height()) as f64;
                            if top - pad < cur_v {
                                vadj.set_value((top - pad).max(vadj.lower()));
                            } else if bot + pad > cur_v + page && page > 0.0 {
                                let max_v = (vadj.upper() - page).max(vadj.lower());
                                vadj.set_value((bot + pad - page).min(max_v));
                            }
                        }
                        if h_on {
                            let hadj = sw.hadjustment();
                            let page = hadj.page_size();
                            let cur_h = hadj.value();
                            let left = bounds.x() as f64;
                            let right = (bounds.x() + bounds.width()) as f64;
                            if left - pad < cur_h {
                                hadj.set_value((left - pad).max(hadj.lower()));
                            } else if right + pad > cur_h + page && page > 0.0 {
                                let max_h = (hadj.upper() - page).max(hadj.lower());
                                hadj.set_value((right + pad - page).min(max_h));
                            }
                        }
                    }
                }
                break;
            }
        }
        cur = p.parent();
    }
}

fn vim_focus_widget(target: &gtk4::Widget) {
    target.grab_focus();
    vim_scroll_into_view(target);
}

fn vim_exit_insert_to_normal(win: &ApplicationWindow, stack: &Stack, sidebar: &gtk4::Widget) {
    if let Some(tab_root) = stack.visible_child() {
        let mut btns = Vec::new();
        vim_collect_buttons(&tab_root, false, &mut btns);
        if let Some(first) = btns.first() {
            vim_focus_widget(first);
            return;
        }
    }
    let mut sb_btns = Vec::new();
    vim_collect_buttons(sidebar, false, &mut sb_btns);
    for b in &sb_btns {
        if b.has_css_class("selected") {
            vim_focus_widget(b);
            return;
        }
    }
    if let Some(first) = sb_btns.first() {
        vim_focus_widget(first);
    } else {
        GtkWindowExt::set_focus(win, None::<&gtk4::Widget>);
    }
}

fn vim_visual_rows(pane: &gtk4::Widget, items: &[gtk4::Widget]) -> Vec<Vec<(gtk4::Widget, f64)>> {
    let mut coords: Vec<(gtk4::Widget, f64, f64)> = items
        .iter()
        .map(|w| {
            if let Some(b) = w.compute_bounds(pane) {
                (
                    w.clone(),
                    (b.x() + b.width() * 0.5) as f64,
                    (b.y() + b.height() * 0.5) as f64,
                )
            } else {
                (w.clone(), 0.0, 0.0)
            }
        })
        .collect();

    coords.sort_by(|a, b| {
        a.2.partial_cmp(&b.2)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
    });

    let mut rows: Vec<(f64, Vec<(gtk4::Widget, f64)>)> = Vec::new();
    for (w, cx, cy) in coords {
        if let Some((row_y, list)) = rows.last_mut() {
            if (cy - *row_y).abs() <= 14.0 {
                list.push((w, cx));
                continue;
            }
        }
        rows.push((cy, vec![(w, cx)]));
    }
    for (_, list) in &mut rows {
        list.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    }
    rows.into_iter().map(|(_, list)| list).collect()
}

fn vim_locate_in_rows(
    focused: Option<&gtk4::Widget>,
    rows: &[Vec<(gtk4::Widget, f64)>],
) -> Option<(usize, usize, f64)> {
    let f = focused?;
    let mut cur = Some(f.clone());
    for _ in 0..4 {
        let Some(ref node) = cur else { break };
        for (ri, row) in rows.iter().enumerate() {
            for (ci, (w, cx)) in row.iter().enumerate() {
                if w == node {
                    return Some((ri, ci, *cx));
                }
            }
        }
        cur = node.parent();
    }
    None
}

enum VimMove {
    Down(usize),
    Up(usize),
    Left,
    Right,
    Top,
    Bottom,
}

fn vim_move_in_pane(
    pane: &gtk4::Widget,
    allow_root_popover: bool,
    focused: Option<&gtk4::Widget>,
    mv: VimMove,
) -> bool {
    let mut items = Vec::new();
    vim_collect_buttons(pane, allow_root_popover, &mut items);
    if items.is_empty() {
        return false;
    }
    let rows = vim_visual_rows(pane, &items);
    if rows.is_empty() {
        return false;
    }

    let pos = vim_locate_in_rows(focused, &rows);
    let pick_closest_x = |row: &[(gtk4::Widget, f64)], target_x: f64| -> gtk4::Widget {
        row.iter()
            .min_by(|a, b| {
                (a.1 - target_x)
                    .abs()
                    .partial_cmp(&(b.1 - target_x).abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(w, _)| w.clone())
            .unwrap_or_else(|| row[0].0.clone())
    };

    match mv {
        VimMove::Top => {
            vim_focus_widget(&rows[0][0].0);
            true
        }
        VimMove::Bottom => {
            if let Some(last_row) = rows.last() {
                vim_focus_widget(&last_row[0].0);
            }
            true
        }
        VimMove::Down(step) => {
            if let Some((ri, _, cx)) = pos {
                if step == 1 && ri + 1 >= rows.len() {
                    return false;
                }
                let next_ri = (ri + step).min(rows.len() - 1);
                vim_focus_widget(&pick_closest_x(&rows[next_ri], cx));
            } else {
                vim_focus_widget(&rows[0][0].0);
            }
            true
        }
        VimMove::Up(step) => {
            if let Some((ri, _, cx)) = pos {
                if step == 1 && ri == 0 {
                    return false;
                }
                let prev_ri = ri.saturating_sub(step);
                vim_focus_widget(&pick_closest_x(&rows[prev_ri], cx));
            } else if let Some(last_row) = rows.last() {
                vim_focus_widget(&last_row[0].0);
            }
            true
        }
        VimMove::Left => {
            if let Some((ri, ci, _)) = pos {
                if ci > 0 {
                    vim_focus_widget(&rows[ri][ci - 1].0);
                    return true;
                }
            }
            false
        }
        VimMove::Right => {
            if let Some((ri, ci, _)) = pos {
                if ci + 1 < rows[ri].len() {
                    vim_focus_widget(&rows[ri][ci + 1].0);
                    return true;
                }
            }
            false
        }
    }
}

fn vim_trigger_context_menu(focused: &gtk4::Widget, win: &ApplicationWindow) -> bool {
    let mut candidates = vec![focused.clone()];
    if let Some(p) = focused.parent() {
        candidates.push(p);
    }
    if let Some(c) = focused.first_child() {
        candidates.push(c);
    }

    for cand in candidates {
        let ctrls = cand.observe_controllers();
        for i in 0..ctrls.n_items() {
            let Some(obj) = ctrls.item(i) else { continue };
            if let Ok(gc) = obj.downcast::<gtk4::GestureClick>() {
                if GestureSingleExt::button(&gc) == 3 {
                    gc.emit_by_name::<()>("pressed", &[&1i32, &12.0f64, &12.0f64]);
                    let win_c = win.clone();
                    glib::timeout_add_local_once(Duration::from_millis(30), move || {
                        if let Some(pop) = vim_find_open_popover(win_c.upcast_ref()) {
                            let mut pop_btns = Vec::new();
                            vim_collect_buttons(pop.upcast_ref(), true, &mut pop_btns);
                            if let Some(first) = pop_btns.first() {
                                first.grab_focus();
                            }
                        }
                    });
                    return true;
                }
            }
        }
    }
    false
}

fn vim_show_help_popover(anchor: &gtk4::Widget, v: &config::VimBindsConfig) {
    // Open beside the sidebar (vertically centered over the content area) instead of GTK's
    // default `Top` placement, which pushed the cheat-sheet off the top edge of the screen.
    let is_right = config::get().layout.side == "right";
    let pop = gtk4::Popover::builder()
        .css_classes(vec!["fav-popover".to_string()])
        .autohide(true)
        .has_arrow(false)
        .position(if is_right {
            gtk4::PositionType::Left
        } else {
            gtk4::PositionType::Right
        })
        .build();
    pop.set_parent(anchor);
    let (aw, ah) = (anchor.width().max(1), anchor.height().max(1));
    pop.set_pointing_to(Some(&gdk::Rectangle::new(0, 0, aw, ah)));
    pop.set_offset(if is_right { -6 } else { 6 }, 0);
    pop.connect_closed(|p| {
        let pw = p.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(pop) = pw.upgrade() {
                pop.unparent();
            }
        });
    });

    let card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(5)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(8)
        .margin_end(8)
        .build();
    card.append(
        &Label::builder()
            .label("VIM NAVIGATION CHEAT-SHEET")
            .halign(gtk4::Align::Start)
            .css_classes(vec!["fav-group-header".to_string()])
            .build(),
    );

    let pairs: [(String, &str); 11] = [
        (format!("{} / {}", v.down, v.up), "Move Down / Up"),
        (format!("{} / {}", v.left, v.right), "Step Left / Right"),
        (
            format!("{} / {}", v.pane_left, v.pane_right),
            "Jump Pane ◀ / ▶",
        ),
        (
            format!("{} / {}", v.next_tab, v.prev_tab),
            "Next / Prev Tab",
        ),
        (format!("{} / {}", v.top, v.bottom), "Jump Top / Bottom"),
        ("Ctrl+d / Ctrl+u".to_string(), "Half-Page Scroll"),
        (
            format!("{} / {}", v.search, v.insert),
            "Search / Insert (INS)",
        ),
        ("Ctrl+j / Ctrl+k".to_string(), "Step Search → Results"),
        ("Esc / Ctrl+[".to_string(), "Exit INS → NRM"),
        (v.context_menu.clone(), "Right-Click Menu"),
        (format!("{} / ?", v.close), "Close Pane / Help"),
    ];

    for (keys_str, desc) in pairs {
        let row = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .build();
        row.append(
            &Label::builder()
                .label(&keys_str)
                .halign(gtk4::Align::Start)
                .css_classes(vec!["kbd-pill".to_string()])
                .build(),
        );
        row.append(
            &Label::builder()
                .label(desc)
                .halign(gtk4::Align::End)
                .hexpand(true)
                .css_classes(vec!["plan-body".to_string()])
                .build(),
        );
        card.append(&row);
    }

    pop.set_child(Some(&card));
    pop.popup();
}

fn vim_cycle_tab(stack: &Stack, delta: isize) {
    let loaded_tabs: Vec<String> = config::get()
        .layout
        .sidebar_items
        .into_iter()
        .filter(|it| config::is_sidebar_tab_id(it))
        .collect();
    if loaded_tabs.is_empty() {
        return;
    }
    let cur = stack.visible_child_name();
    let cur_idx = cur
        .as_deref()
        .and_then(|id| loaded_tabs.iter().position(|t| t == id))
        .unwrap_or(0);
    let len = loaded_tabs.len() as isize;
    let next_idx = ((cur_idx as isize + delta) % len + len) as usize % loaded_tabs.len();
    stack.set_visible_child_name(&loaded_tabs[next_idx]);
}

#[allow(clippy::too_many_arguments)]
fn vim_handle_key_press(
    key: gdk::Key,
    mods: gdk::ModifierType,
    bcfg: &config::BindingsConfig,
    win: &ApplicationWindow,
    stack: &Stack,
    sidebar: &gtk4::Widget,
    handles: &Rc<RefCell<std::collections::HashMap<String, module_api::ModuleHandle>>>,
    close_btn: &Button,
    pending_chord: &Rc<RefCell<Option<(char, std::time::Instant)>>>,
) -> bool {
    // Ignore bare modifier keys so chords aren't cleared when pressing Shift!
    if matches!(
        key,
        gdk::Key::Shift_L
            | gdk::Key::Shift_R
            | gdk::Key::Control_L
            | gdk::Key::Control_R
            | gdk::Key::Alt_L
            | gdk::Key::Alt_R
            | gdk::Key::Super_L
            | gdk::Key::Super_R
            | gdk::Key::Caps_Lock
    ) {
        return false;
    }

    let focused = GtkWindowExt::focus(win);
    let in_insert = focused.as_ref().map(vim_is_text_input).unwrap_or(false);
    let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
    let alt = mods.contains(gdk::ModifierType::ALT_MASK);
    let sup = mods.contains(gdk::ModifierType::SUPER_MASK);

    if alt || sup {
        *pending_chord.borrow_mut() = None;
        return false;
    }

    let is_esc = key == gdk::Key::Escape || (ctrl && key == gdk::Key::bracketleft);

    // --- A. OPEN POPOVER CONTEXT MENU NAVIGATION ---
    if let Some(pop) = vim_find_open_popover(win.upcast_ref()) {
        *pending_chord.borrow_mut() = None;
        let pop_w: &gtk4::Widget = pop.upcast_ref();
        if is_esc {
            let parent_row = pop.parent();
            pop.popdown();
            if let Some(p) = parent_row {
                let mut btns = Vec::new();
                vim_collect_buttons(&p, false, &mut btns);
                if let Some(b) = btns.first() {
                    b.grab_focus();
                } else if p.can_focus() {
                    p.grab_focus();
                }
            }
            return true;
        }
        if !in_insert {
            let ch_s = key.to_unicode().map(|c| c.to_string()).unwrap_or_default();
            let v = &bcfg.vim;
            if ch_s == v.close || ch_s == "?" {
                pop.popdown();
                return true;
            }
            if ch_s == v.down
                || key == gdk::Key::Down
                || (ctrl && (key == gdk::Key::j || key == gdk::Key::n))
            {
                return vim_move_in_pane(pop_w, true, focused.as_ref(), VimMove::Down(1));
            }
            if ch_s == v.up
                || key == gdk::Key::Up
                || (ctrl && (key == gdk::Key::k || key == gdk::Key::p))
            {
                return vim_move_in_pane(pop_w, true, focused.as_ref(), VimMove::Up(1));
            }
            if ch_s == v.bottom {
                return vim_move_in_pane(pop_w, true, focused.as_ref(), VimMove::Bottom);
            }
            if ch_s == v.top {
                return vim_move_in_pane(pop_w, true, focused.as_ref(), VimMove::Top);
            }
        }
        return false;
    }

    // --- B. INSERT MODE (inside SearchEntry / Entry / TextView) ---
    if in_insert {
        *pending_chord.borrow_mut() = None;
        if is_esc {
            vim_exit_insert_to_normal(win, stack, sidebar);
            return true;
        }
        // Telescope / fzf shortcut: Ctrl+j / Ctrl+n steps straight out of SearchEntry into results!
        if ctrl && (key == gdk::Key::j || key == gdk::Key::n) {
            vim_exit_insert_to_normal(win, stack, sidebar);
            return true;
        }
        if ctrl && (key == gdk::Key::k || key == gdk::Key::p) {
            vim_exit_insert_to_normal(win, stack, sidebar);
            return true;
        }
        return false;
    }

    // --- C. DETERMINE ORDERED PANES & 2D GEOMETRY ---
    #[derive(Clone, Copy)]
    enum VimPaneDir {
        Left,
        Right,
        Up,
        Down,
    }

    fn vim_find_neighbor_pane(
        cur_idx: usize,
        dir: VimPaneDir,
        panes: &[(gtk4::Widget, layout::ResolvedRect)],
    ) -> Option<usize> {
        let cur = panes.get(cur_idx)?.1;
        let cur_cx = cur.x as f64 + cur.w as f64 * 0.5;
        let cur_cy = cur.y as f64 + cur.h as f64 * 0.5;
        let mut best: Option<(usize, f64)> = None;
        for (idx, (_, r)) in panes.iter().enumerate() {
            if idx == cur_idx {
                continue;
            }
            let cx = r.x as f64 + r.w as f64 * 0.5;
            let cy = r.y as f64 + r.h as f64 * 0.5;
            let (in_half_plane, primary_gap, ortho_dist) = match dir {
                VimPaneDir::Left => (
                    cx < cur_cx - 4.0,
                    (cur.x - (r.x + r.w)).max(0) as f64 + (cur_cx - cx) * 0.01,
                    (cy - cur_cy).abs(),
                ),
                VimPaneDir::Right => (
                    cx > cur_cx + 4.0,
                    (r.x - (cur.x + cur.w)).max(0) as f64 + (cx - cur_cx) * 0.01,
                    (cy - cur_cy).abs(),
                ),
                VimPaneDir::Up => (
                    cy < cur_cy - 4.0,
                    (cur.y - (r.y + r.h)).max(0) as f64 + (cur_cy - cy) * 0.01,
                    (cx - cur_cx).abs(),
                ),
                VimPaneDir::Down => (
                    cy > cur_cy + 4.0,
                    (r.y - (cur.y + cur.h)).max(0) as f64 + (cy - cur_cy) * 0.01,
                    (cx - cur_cx).abs(),
                ),
            };
            if !in_half_plane {
                continue;
            }
            let score = primary_gap + 2.5 * ortho_dist;
            if best.map(|(_, bs)| score < bs).unwrap_or(true) {
                best = Some((idx, score));
            }
        }
        best.map(|(i, _)| i)
    }

    let pane_rect = |w: &gtk4::Widget, fallback_x: i32, fallback_w: i32| -> layout::ResolvedRect {
        if let Some(b) = w.compute_bounds(win) {
            if b.width() > 1.0 && b.height() > 1.0 {
                return layout::ResolvedRect {
                    x: b.x().round() as i32,
                    y: b.y().round() as i32,
                    w: b.width().round() as i32,
                    h: b.height().round() as i32,
                };
            }
        }
        layout::ResolvedRect {
            x: fallback_x,
            y: 0,
            w: fallback_w,
            h: 600,
        }
    };

    let active_tab_id = stack.visible_child_name();
    let detail_pane: Option<gtk4::Widget> = active_tab_id.as_deref().and_then(|id| {
        handles
            .borrow()
            .get(id)
            .and_then(|h| h.detail_pane.clone())
            .filter(|dp| dp.is_visible())
    });
    let tab_pane: Option<gtk4::Widget> = stack.visible_child();

    let mut pane_rects: Vec<(gtk4::Widget, layout::ResolvedRect)> = Vec::with_capacity(3);
    let is_right_layout = config::get().layout.side == "right";
    if is_right_layout {
        if let Some(ref dp) = detail_pane {
            pane_rects.push((dp.clone(), pane_rect(dp, 0, 380)));
        }
        if let Some(ref tp) = tab_pane {
            pane_rects.push((tp.clone(), pane_rect(tp, 380, 280)));
        }
        pane_rects.push((sidebar.clone(), pane_rect(sidebar, 660, 126)));
    } else {
        pane_rects.push((sidebar.clone(), pane_rect(sidebar, 0, 126)));
        if let Some(ref tp) = tab_pane {
            pane_rects.push((tp.clone(), pane_rect(tp, 126, 280)));
        }
        if let Some(ref dp) = detail_pane {
            pane_rects.push((dp.clone(), pane_rect(dp, 406, 380)));
        }
    }

    let cur_pane_idx: usize = focused
        .as_ref()
        .and_then(|fw| {
            pane_rects
                .iter()
                .position(|(p, _)| fw.is_ancestor(p) || fw == p)
        })
        .or_else(|| {
            tab_pane
                .as_ref()
                .and_then(|tp| pane_rects.iter().position(|(p, _)| p == tp))
        })
        .unwrap_or(0);
    let active_pane = &pane_rects[cur_pane_idx].0;

    // --- D. NORMAL MODE: ESC & CTRL SHORTCUTS ---
    if is_esc {
        *pending_chord.borrow_mut() = None;
        if let Some(ref dp) = detail_pane {
            dp.set_visible(false);
            if let Some(id) = active_tab_id.as_deref() {
                if let Some(h) = handles.borrow().get(id) {
                    if let Some(ref hide_cb) = h.on_hide {
                        hide_cb();
                    }
                }
            }
            vim_exit_insert_to_normal(win, stack, sidebar);
            return true;
        }
        if bcfg.esc_to_close {
            close_btn.emit_clicked();
            return true;
        }
        return false;
    }

    if ctrl {
        *pending_chord.borrow_mut() = None;
        return match key {
            gdk::Key::d => vim_move_in_pane(active_pane, false, focused.as_ref(), VimMove::Down(6)),
            gdk::Key::u => vim_move_in_pane(active_pane, false, focused.as_ref(), VimMove::Up(6)),
            gdk::Key::j | gdk::Key::n => {
                vim_move_in_pane(active_pane, false, focused.as_ref(), VimMove::Down(1))
            }
            gdk::Key::k | gdk::Key::p => {
                vim_move_in_pane(active_pane, false, focused.as_ref(), VimMove::Up(1))
            }
            _ => false,
        };
    }

    // Activate focused button on Enter (in case a container widget isn't handling Return)
    if key == gdk::Key::Return || key == gdk::Key::KP_Enter {
        *pending_chord.borrow_mut() = None;
        if let Some(ref fw) = focused {
            if let Some(btn) = fw.downcast_ref::<gtk4::Button>() {
                btn.emit_clicked();
                return true;
            }
        }
        return false;
    }

    // --- E. NORMAL MODE: SINGLE-KEY & 2-KEY CHORD DISPATCH ---
    let Some(ch) = key.to_unicode().filter(|c| !c.is_control()) else {
        *pending_chord.borrow_mut() = None;
        return false;
    };

    let now = std::time::Instant::now();
    let prev_char = pending_chord.borrow_mut().take().and_then(|(pc, ts)| {
        if now.duration_since(ts).as_millis() <= 500 {
            Some(pc)
        } else {
            None
        }
    });

    let v = &bcfg.vim;
    let candidates: [(&str, &str); 14] = [
        (&v.down, "down"),
        (&v.up, "up"),
        (&v.left, "left"),
        (&v.right, "right"),
        (&v.pane_left, "pane_left"),
        (&v.pane_right, "pane_right"),
        (&v.next_tab, "next_tab"),
        (&v.prev_tab, "prev_tab"),
        (&v.top, "top"),
        (&v.bottom, "bottom"),
        (&v.search, "search"),
        (&v.insert, "insert"),
        (&v.context_menu, "menu"),
        (&v.close, "close"),
    ];

    let mut matched_action: Option<&str> = None;
    if let Some(pc) = prev_char {
        let two = format!("{}{}", pc, ch);
        for &(bind, act) in &candidates {
            if bind == two {
                matched_action = Some(act);
                break;
            }
        }
    }

    if matched_action.is_none() {
        let one = ch.to_string();
        for &(bind, act) in &candidates {
            if bind == one {
                matched_action = Some(act);
                break;
            }
        }
        // Check if `ch` is the first character of any configured 2-char chord (e.g. "gg")
        if matched_action.is_none() {
            let starts_chord = candidates.iter().any(|&(bind, _)| {
                let mut chars = bind.chars();
                chars.next() == Some(ch) && chars.next().is_some() && chars.next().is_none()
            });
            if starts_chord {
                *pending_chord.borrow_mut() = Some((ch, now));
                return true;
            }
        }
    }

    let Some(action) = matched_action else {
        if ch == '?' {
            vim_show_help_popover(sidebar, &bcfg.vim);
            return true;
        }
        return false;
    };

    let jump_pane = |target_idx: usize| -> bool {
        if let Some((target_pane, _)) = pane_rects.get(target_idx) {
            let mut btns = Vec::new();
            vim_collect_buttons(target_pane, false, &mut btns);
            if target_pane == sidebar {
                for b in &btns {
                    if b.has_css_class("selected") {
                        vim_focus_widget(b);
                        return true;
                    }
                }
            }
            if let Some(first) = btns.first() {
                vim_focus_widget(first);
                return true;
            }
        }
        false
    };

    let tab_list_horiz = TAB_LIST_HORIZONTAL.with(|c| c.get());

    match action {
        "down" => {
            if vim_move_in_pane(active_pane, false, focused.as_ref(), VimMove::Down(1)) {
                true
            } else if let Some(n_idx) =
                vim_find_neighbor_pane(cur_pane_idx, VimPaneDir::Down, &pane_rects)
            {
                jump_pane(n_idx)
            } else {
                true
            }
        }
        "up" => {
            if vim_move_in_pane(active_pane, false, focused.as_ref(), VimMove::Up(1)) {
                true
            } else if let Some(n_idx) =
                vim_find_neighbor_pane(cur_pane_idx, VimPaneDir::Up, &pane_rects)
            {
                jump_pane(n_idx)
            } else {
                true
            }
        }
        "left" => {
            if vim_move_in_pane(active_pane, false, focused.as_ref(), VimMove::Left) {
                true
            } else if let Some(n_idx) =
                vim_find_neighbor_pane(cur_pane_idx, VimPaneDir::Left, &pane_rects)
            {
                jump_pane(n_idx)
            } else {
                true
            }
        }
        "right" => {
            if vim_move_in_pane(active_pane, false, focused.as_ref(), VimMove::Right) {
                true
            } else if let Some(n_idx) =
                vim_find_neighbor_pane(cur_pane_idx, VimPaneDir::Right, &pane_rects)
            {
                jump_pane(n_idx)
            } else {
                true
            }
        }
        "pane_left" => {
            if let Some(n_idx) =
                vim_find_neighbor_pane(cur_pane_idx, VimPaneDir::Left, &pane_rects)
            {
                jump_pane(n_idx)
            } else if tab_list_horiz {
                vim_cycle_tab(stack, -1);
                true
            } else {
                true
            }
        }
        "pane_right" => {
            if let Some(n_idx) =
                vim_find_neighbor_pane(cur_pane_idx, VimPaneDir::Right, &pane_rects)
            {
                jump_pane(n_idx)
            } else if tab_list_horiz {
                vim_cycle_tab(stack, 1);
                true
            } else {
                true
            }
        }
        "next_tab" => {
            if let Some(n_idx) =
                vim_find_neighbor_pane(cur_pane_idx, VimPaneDir::Down, &pane_rects)
            {
                jump_pane(n_idx)
            } else if tab_list_horiz {
                if let Some(n_idx) =
                    vim_find_neighbor_pane(cur_pane_idx, VimPaneDir::Up, &pane_rects)
                {
                    jump_pane(n_idx)
                } else {
                    vim_cycle_tab(stack, 1);
                    true
                }
            } else {
                vim_cycle_tab(stack, 1);
                true
            }
        }
        "prev_tab" => {
            if let Some(n_idx) =
                vim_find_neighbor_pane(cur_pane_idx, VimPaneDir::Up, &pane_rects)
            {
                jump_pane(n_idx)
            } else if tab_list_horiz {
                if let Some(n_idx) =
                    vim_find_neighbor_pane(cur_pane_idx, VimPaneDir::Down, &pane_rects)
                {
                    jump_pane(n_idx)
                } else {
                    vim_cycle_tab(stack, -1);
                    true
                }
            } else {
                vim_cycle_tab(stack, -1);
                true
            }
        }
        "top" => vim_move_in_pane(active_pane, false, focused.as_ref(), VimMove::Top),
        "bottom" => vim_move_in_pane(active_pane, false, focused.as_ref(), VimMove::Bottom),
        "search" | "insert" => {
            let search_first = action == "search";
            // Search active pane first, then active tab pane
            let mut searches = Vec::new();
            let mut others = Vec::new();
            vim_collect_text_inputs(active_pane, &mut searches, &mut others);
            if searches.is_empty() && others.is_empty() {
                if let Some(ref tp) = tab_pane {
                    vim_collect_text_inputs(tp, &mut searches, &mut others);
                }
            }
            let target = if search_first {
                searches.first().or_else(|| others.first())
            } else {
                // If focused row has a sibling Entry (e.g. Settings / Keybinds), prefer that!
                let sibling_entry = focused.as_ref().and_then(|fw| {
                    let parent = fw.parent()?;
                    let mut s = Vec::new();
                    let mut o = Vec::new();
                    vim_collect_text_inputs(&parent, &mut s, &mut o);
                    o.into_iter().next().or_else(|| s.into_iter().next())
                });
                sibling_entry
                    .as_ref()
                    .or_else(|| searches.first())
                    .or_else(|| others.first())
                    .cloned()
                    .as_ref()
                    .cloned()
                    .map(|w| {
                        vim_focus_widget(&w);
                    });
                return true;
            };
            if let Some(w) = target {
                vim_focus_widget(w);
            }
            true
        }
        "menu" => {
            if let Some(ref fw) = focused {
                vim_trigger_context_menu(fw, win)
            } else {
                false
            }
        }
        "close" => {
            if let Some(ref dp) = detail_pane {
                dp.set_visible(false);
                if let Some(id) = active_tab_id.as_deref() {
                    if let Some(h) = handles.borrow().get(id) {
                        if let Some(ref hide_cb) = h.on_hide {
                            hide_cb();
                        }
                    }
                }
                vim_exit_insert_to_normal(win, stack, sidebar);
            } else {
                close_btn.emit_clicked();
            }
            true
        }
        _ => false,
    }
}
