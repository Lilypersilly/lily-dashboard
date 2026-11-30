use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, Box, Button, DrawingArea, Entry, Label, Orientation};
use std::cell::{Cell, RefCell};
use std::fs;
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use super::{clear_box, parse_hex_rgb, SystemMsg};

pub(super) fn render_themes_page(
    container: &Box,
    status_lbl: &Label,
    themes: &[crate::themes::ThemeDefinition],
    tx: &mpsc::Sender<SystemMsg>,
    reload_theme: &Rc<dyn Fn()>,
) {
    clear_box(container);
    let cur_cfg = crate::config::get();

    // Detect currently active global theme name from current.conf
    let cur_global_name = {
        let conf_path = crate::config::expand_path(&cur_cfg.paths.theme_conf_file);
        fs::read_to_string(&conf_path)
            .ok()
            .and_then(|s| {
                s.lines().find_map(|l| {
                    let clean = l.split('#').next().unwrap_or("").trim();
                    let (k, v) = clean.split_once('=')?;
                    if k.trim() == "name" {
                        Some(v.trim().to_string())
                    } else {
                        None
                    }
                })
            })
            .unwrap_or_default()
    };

    // ==========================================
    // 1. COLLAPSIBLE 6-COLOR THEME EDITOR & GLOBAL TARGETS
    // ==========================================
    let editor_top_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();

    let editor_toggle_btn = Button::builder()
        .label("+ 6-Color Editor")
        .css_classes(vec!["fav-item-btn".to_string()])
        .hexpand(true)
        .build();
    let targets_toggle_btn = Button::builder()
        .label("Targets")
        .css_classes(vec!["fav-item-btn".to_string()])
        .tooltip_text("Configure which desktop apps & configs 'Global' updates")
        .build();
    let open_dir_btn = Button::builder()
        .label("Themes Dir")
        .css_classes(vec!["fav-item-btn".to_string()])
        .tooltip_text("Open ~/.config/lily-dashboard/themes/ to fine-tune .json files")
        .build();
    open_dir_btn.connect_clicked(|_| {
        let dir = crate::themes::user_themes_dir();
        let _ = Command::new("xdg-open").arg(&dir).spawn();
    });
    editor_top_row.append(&editor_toggle_btn);
    editor_top_row.append(&targets_toggle_btn);
    editor_top_row.append(&open_dir_btn);
    container.append(&editor_top_row);

    // Collapsible Global Targets card
    let targets_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .visible(false)
        .css_classes(vec!["sys-card".to_string()])
        .build();

    let tgt_hint = Label::builder()
        .label("Choose which desktop categories 'Global' updates. Apps without an existing ~/.config/<app> folder are skipped automatically (zero clutter).")
        .halign(Align::Start)
        .wrap(true)
        .xalign(0.0)
        .css_classes(vec!["plan-subnote".to_string()])
        .build();
    targets_card.append(&tgt_hint);

    let targets_flow = gtk4::FlowBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .column_spacing(6)
        .row_spacing(6)
        .max_children_per_line(2)
        .min_children_per_line(2)
        .homogeneous(true)
        .build();

    let init_t = cur_cfg.theme_targets.clone();
    let make_target_chip =
        |label: &str, tooltip: &str, initial: bool, key: &'static str| -> Button {
            let mut cls = vec!["fav-item-btn".to_string()];
            if initial {
                cls.push("pinned".to_string());
            }
            let b = Button::builder()
                .label(if initial {
                    format!("✓ {}", label)
                } else {
                    format!("  {}", label)
                })
                .tooltip_text(tooltip)
                .css_classes(cls)
                .hexpand(true)
                .build();
            let lbl_str = label.to_string();
            b.connect_clicked(move |btn| {
                let mut next_val = true;
                crate::config::update(|c| {
                    let slot = match key {
                        "hyprland" => &mut c.theme_targets.hyprland,
                        "gtk" => &mut c.theme_targets.gtk,
                        "qt_dolphin" => &mut c.theme_targets.qt_dolphin,
                        "papirus_folders" => &mut c.theme_targets.papirus_folders,
                        "terminals" => &mut c.theme_targets.terminals,
                        "yazi" => &mut c.theme_targets.yazi,
                        "launchers" => &mut c.theme_targets.launchers,
                        "notifications" => &mut c.theme_targets.notifications,
                        "apps" => &mut c.theme_targets.apps,
                        "hook_script" => &mut c.theme_targets.hook_script,
                        _ => return,
                    };
                    *slot = !*slot;
                    next_val = *slot;
                });
                if next_val {
                    btn.add_css_class("pinned");
                    btn.set_label(&format!("✓ {}", lbl_str));
                } else {
                    btn.remove_css_class("pinned");
                    btn.set_label(&format!("  {}", lbl_str));
                }
            });
            b
        };

    for chip in [
        make_target_chip(
            "Hyprland",
            "Writes marshmellow.lua + lily-colors.conf and reloads Hyprland",
            init_t.hyprland,
            "hyprland",
        ),
        make_target_chip(
            "GTK 3/4 & Portal",
            "Updates GTK3/4 gtk.css, settings.ini, gsettings, and XDG portal color-scheme",
            init_t.gtk,
            "gtk",
        ),
        make_target_chip(
            "Qt 5/6 & Dolphin",
            "Updates qt5ct, qt6ct, kdeglobals, LilyDynamic.colors, and Dolphin",
            init_t.qt_dolphin,
            "qt_dolphin",
        ),
        make_target_chip(
            "Papirus Folders",
            "Builds atomic ~/.local/share/icons/Lily-Papirus-{Dark,Light} folder overlay",
            init_t.papirus_folders,
            "papirus_folders",
        ),
        make_target_chip(
            "Terminals",
            "Kitty (active-theme.conf), Alacritty (lily-theme.toml), Foot (lily-theme.ini), Ghostty (themes/lily-dynamic)",
            init_t.terminals,
            "terminals",
        ),
        make_target_chip(
            "Yazi",
            "Yazi file manager (~/.config/yazi/lily-theme.toml)",
            init_t.yazi,
            "yazi",
        ),
        make_target_chip(
            "Launchers",
            "Wofi (style.css), Rofi (lily-theme.rasi), Fuzzel (lily-theme.ini)",
            init_t.launchers,
            "launchers",
        ),
        make_target_chip(
            "Notifications",
            "SwayNC, SwayOSD, Mako (lily-theme), Dunst (dunstrc.d/99-lily-theme.conf)",
            init_t.notifications,
            "notifications",
        ),
        make_target_chip(
            "Vesktop & btop",
            "Updates Vesktop Marshmellow.theme.css and btop marshmellow.theme",
            init_t.apps,
            "apps",
        ),
        make_target_chip(
            "Hook Script",
            "Runs ~/.config/lily-dashboard/theme-hook.sh with LILY_* palette env vars",
            init_t.hook_script,
            "hook_script",
        ),
    ] {
        targets_flow.insert(&chip, -1);
    }
    targets_card.append(&targets_flow);

    let edit_hook_btn = Button::builder()
        .label("Create / Edit theme-hook.sh")
        .tooltip_text("Open ~/.config/lily-dashboard/theme-hook.sh (creates a documented starter script if missing)")
        .css_classes(vec!["fav-item-btn".to_string()])
        .hexpand(true)
        .build();
    edit_hook_btn.connect_clicked(|_| {
        let hook = crate::config::theme_hook_path();
        if !hook.exists() {
            let starter = r#"#!/usr/bin/env sh
# Lily Dashboard — Custom Global Theme Hook
# Executed automatically at the end of 'Global' theme switches when 'Hook Script' is enabled.
#
# Available environment variables (hex values without '#', except mode/names):
#   LILY_THEME_KEY, LILY_THEME_NAME, LILY_MODE ("dark" or "light")
#   LILY_FOLDER_COLOR, LILY_ICON_THEME
#   LILY_BG_MAIN, LILY_BG_PILL, LILY_BG_RECESSED, LILY_BG_CONTRAST
#   LILY_FG_MAIN, LILY_FG_MUTED, LILY_FG_ON_CONTRAST
#   LILY_ACCENT, LILY_SELECTION, LILY_MAGENTA
#   LILY_COLOR0 .. LILY_COLOR15 (16-color terminal ANSI palette)
#
# Example:
#   # pywalfox / waybar / tmux / neovim / openrgbreload commands here
"#;
            let _ = fs::write(&hook, starter);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = fs::metadata(&hook) {
                    let mut perms = meta.permissions();
                    perms.set_mode(0o755);
                    let _ = fs::set_permissions(&hook, perms);
                }
            }
        }
        let _ = Command::new("xdg-open").arg(&hook).spawn();
    });
    targets_card.append(&edit_hook_btn);
    container.append(&targets_card);

    {
        let tc = targets_card.clone();
        targets_toggle_btn.connect_clicked(move |b| {
            let next = !tc.is_visible();
            tc.set_visible(next);
            if next {
                b.add_css_class("pinned");
            } else {
                b.remove_css_class("pinned");
            }
        });
    }

    let editor_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .visible(false)
        .css_classes(vec!["sys-card".to_string()])
        .build();

    let ed_hint = Label::builder()
        .label("Edit 6 core colors — surfaces, muted text, 16-color terminal, Dolphin & Papirus folders are derived automatically. Save to .json to fine-tune everything.")
        .halign(Align::Start)
        .wrap(true)
        .xalign(0.0)
        .css_classes(vec!["plan-subnote".to_string()])
        .build();
    editor_card.append(&ed_hint);

    // Name + Mode row
    let meta_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let name_entry = Entry::builder()
        .placeholder_text("Theme name (e.g. Sunset Amber)")
        .text("Custom Theme")
        .hexpand(true)
        .build();
    let mode_state = Rc::new(RefCell::new("dark".to_string()));
    let mode_btn = Button::builder()
        .label("Mode: Dark")
        .css_classes(vec!["fav-item-btn".to_string()])
        .build();
    {
        let ms = mode_state.clone();
        mode_btn.connect_clicked(move |b| {
            let mut m = ms.borrow_mut();
            if *m == "dark" {
                *m = "light".to_string();
                b.set_label("Mode: Light");
            } else {
                *m = "dark".to_string();
                b.set_label("Mode: Dark");
            }
        });
    }
    meta_row.append(&name_entry);
    meta_row.append(&mode_btn);
    editor_card.append(&meta_row);

    // Folder color selector
    let folder_hdr = Label::builder()
        .label("Papirus Folder Color")
        .halign(Align::Start)
        .css_classes(vec!["plan-subnote".to_string()])
        .build();
    editor_card.append(&folder_hdr);

    let folder_choices = [
        "auto",
        "pink",
        "orange",
        "paleorange",
        "yellow",
        "green",
        "cyan",
        "blue",
        "violet",
        "red",
        "grey",
    ];
    let folder_state = Rc::new(RefCell::new("auto".to_string()));
    let folder_flow = gtk4::FlowBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .column_spacing(4)
        .row_spacing(4)
        .max_children_per_line(6)
        .homogeneous(false)
        .build();
    let folder_btns: Rc<RefCell<Vec<(String, Button)>>> = Rc::new(RefCell::new(Vec::new()));
    for fc in folder_choices {
        let mut cls = vec!["fav-item-btn".to_string()];
        if fc == "auto" {
            cls.push("pinned".to_string());
        }
        let b = Button::builder().label(fc).css_classes(cls).build();
        folder_btns.borrow_mut().push((fc.to_string(), b.clone()));
        folder_flow.insert(&b, -1);
    }
    for (fc_name, b) in folder_btns.borrow().iter() {
        let fstate = folder_state.clone();
        let all_btns = folder_btns.clone();
        let fc_c = fc_name.clone();
        b.connect_clicked(move |_| {
            *fstate.borrow_mut() = fc_c.clone();
            for (name, btn) in all_btns.borrow().iter() {
                if name == &fc_c {
                    btn.add_css_class("pinned");
                } else {
                    btn.remove_css_class("pinned");
                }
            }
        });
    }
    editor_card.append(&folder_flow);

    // 6 core color inputs with clickable live-painted preview swatches + inline HSV Color Wheel
    let hsv_to_rgb = |h_deg: f64, s: f64, v: f64| -> (f64, f64, f64) {
        let h = ((h_deg % 360.0) + 360.0) % 360.0;
        let c = v * s;
        let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
        let m = v - c;
        let (r1, g1, b1) = if h < 60.0 {
            (c, x, 0.0)
        } else if h < 120.0 {
            (x, c, 0.0)
        } else if h < 180.0 {
            (0.0, c, x)
        } else if h < 240.0 {
            (0.0, x, c)
        } else if h < 300.0 {
            (x, 0.0, c)
        } else {
            (c, 0.0, x)
        };
        (r1 + m, g1 + m, b1 + m)
    };
    let rgb_to_hsv = |r: f64, g: f64, b: f64| -> (f64, f64, f64) {
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let d = max - min;
        let h = if d < 1e-6 {
            0.0
        } else if (max - r).abs() < 1e-6 {
            60.0 * (((g - b) / d) % 6.0)
        } else if (max - g).abs() < 1e-6 {
            60.0 * (((b - r) / d) + 2.0)
        } else {
            60.0 * (((r - g) / d) + 4.0)
        };
        let h = if h < 0.0 { h + 360.0 } else { h };
        let s = if max < 1e-6 { 0.0 } else { d / max };
        (h, s, max)
    };

    let default_def = crate::themes::ThemeDefinition::default();
    let wheel_hsv: Rc<Cell<(f64, f64, f64)>> = Rc::new(Cell::new((315.0, 0.5, 0.91)));
    let active_slot_idx: Rc<Cell<usize>> = Rc::new(Cell::new(3)); // default to Accent
    let syncing_hex: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let slot_names: [&str; 6] = [
        "Background",
        "Surface",
        "Text",
        "Accent",
        "Selection",
        "Secondary",
    ];
    let slot_entries: Rc<RefCell<Vec<Entry>>> = Rc::new(RefCell::new(Vec::new()));
    let slot_swatches: Rc<RefCell<Vec<DrawingArea>>> = Rc::new(RefCell::new(Vec::new()));

    // Inline HSV Color Wheel box (toggled by clicking any swatch circle)
    let wheel_box = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .margin_top(4)
        .visible(false)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    let wheel_hdr_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let wheel_target_lbl = Label::builder()
        .label("Picking: Accent")
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(vec!["plan-subnote".to_string()])
        .build();
    let wheel_close_btn = Button::builder()
        .label("Hide Wheel")
        .css_classes(vec!["plan-close-btn".to_string()])
        .build();
    {
        let wb = wheel_box.clone();
        wheel_close_btn.connect_clicked(move |_| wb.set_visible(false));
    }
    wheel_hdr_row.append(&wheel_target_lbl);
    wheel_hdr_row.append(&wheel_close_btn);
    wheel_box.append(&wheel_hdr_row);

    // Pre-render 168x168 Hue+Saturation wheel surface once for 120 FPS dragging
    const WHEEL_SZ: i32 = 168;
    let wheel_surface: Rc<Option<gtk4::cairo::ImageSurface>> = {
        let mut surf =
            gtk4::cairo::ImageSurface::create(gtk4::cairo::Format::ARgb32, WHEEL_SZ, WHEEL_SZ).ok();
        if let Some(ref mut s) = surf {
            let stride = s.stride() as usize;
            if let Ok(mut data) = s.data() {
                let half = WHEEL_SZ as f64 / 2.0;
                let radius = half - 2.0;
                for y in 0..WHEEL_SZ {
                    for x in 0..WHEEL_SZ {
                        let dx = (x as f64 + 0.5) - half;
                        let dy = (y as f64 + 0.5) - half;
                        let dist = (dx * dx + dy * dy).sqrt();
                        let off = (y as usize) * stride + (x as usize) * 4;
                        if dist <= radius + 1.0 {
                            let sat = (dist / radius).clamp(0.0, 1.0);
                            let angle = dy.atan2(dx).to_degrees();
                            let hue = if angle < 0.0 { angle + 360.0 } else { angle };
                            let (r, g, b) = hsv_to_rgb(hue, sat, 1.0);
                            let alpha = if dist > radius {
                                (1.0 - (dist - radius)).clamp(0.0, 1.0)
                            } else {
                                1.0
                            };
                            // Cairo ARGB32 on little-endian is premultiplied BGRA
                            data[off] = (b * alpha * 255.0).round() as u8;
                            data[off + 1] = (g * alpha * 255.0).round() as u8;
                            data[off + 2] = (r * alpha * 255.0).round() as u8;
                            data[off + 3] = (alpha * 255.0).round() as u8;
                        } else {
                            data[off] = 0;
                            data[off + 1] = 0;
                            data[off + 2] = 0;
                            data[off + 3] = 0;
                        }
                    }
                }
            }
        }
        Rc::new(surf)
    };

    let wheel_area = DrawingArea::builder()
        .content_width(WHEEL_SZ)
        .content_height(WHEEL_SZ)
        .halign(Align::Center)
        .build();
    {
        let surf_rc = wheel_surface.clone();
        let hsv_rc = wheel_hsv.clone();
        wheel_area.set_draw_func(move |_, cr, w, h| {
            let cx = w as f64 / 2.0;
            let cy = h as f64 / 2.0;
            let radius = (w.min(h) as f64 / 2.0) - 2.0;
            if let Some(ref surf) = *surf_rc {
                let _ = cr.set_source_surface(
                    surf,
                    cx - (WHEEL_SZ as f64 / 2.0),
                    cy - (WHEEL_SZ as f64 / 2.0),
                );
                let _ = cr.paint();
            }
            let (hue, sat, val) = hsv_rc.get();
            let rad = hue.to_radians();
            let px = cx + rad.cos() * sat * radius;
            let py = cy + rad.sin() * sat * radius;
            let (r, g, b) = hsv_to_rgb(hue, sat, val);
            cr.set_source_rgb(r, g, b);
            cr.arc(px, py, 7.0, 0.0, std::f64::consts::TAU);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
            cr.set_line_width(2.0);
            let _ = cr.stroke();
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.65);
            cr.arc(px, py, 8.2, 0.0, std::f64::consts::TAU);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        });
    }

    let val_bar = DrawingArea::builder()
        .content_height(22)
        .hexpand(true)
        .build();
    {
        let hsv_rc = wheel_hsv.clone();
        val_bar.set_draw_func(move |_, cr, w, h| {
            let wf = w as f64;
            let hf = h as f64;
            let (hue, sat, val) = hsv_rc.get();
            let (fr, fg, fb) = hsv_to_rgb(hue, sat, 1.0);
            let pat = gtk4::cairo::LinearGradient::new(4.0, 0.0, wf - 4.0, 0.0);
            pat.add_color_stop_rgb(0.0, 0.0, 0.0, 0.0);
            pat.add_color_stop_rgb(1.0, fr, fg, fb);
            let r_rad = 6.0;
            let x0 = 2.0;
            let y0 = 3.0;
            let rw = (wf - 4.0).max(1.0);
            let rh = (hf - 6.0).max(1.0);
            cr.new_sub_path();
            cr.arc(
                x0 + rw - r_rad,
                y0 + r_rad,
                r_rad,
                -std::f64::consts::FRAC_PI_2,
                0.0,
            );
            cr.arc(
                x0 + rw - r_rad,
                y0 + rh - r_rad,
                r_rad,
                0.0,
                std::f64::consts::FRAC_PI_2,
            );
            cr.arc(
                x0 + r_rad,
                y0 + rh - r_rad,
                r_rad,
                std::f64::consts::FRAC_PI_2,
                std::f64::consts::PI,
            );
            cr.arc(
                x0 + r_rad,
                y0 + r_rad,
                r_rad,
                std::f64::consts::PI,
                1.5 * std::f64::consts::PI,
            );
            cr.close_path();
            let _ = cr.set_source(&pat);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.25);
            cr.set_line_width(1.0);
            let _ = cr.stroke();

            let tx = (x0 + val.clamp(0.0, 1.0) * rw).clamp(x0 + 6.0, x0 + rw - 6.0);
            let (cr_r, cr_g, cr_b) = hsv_to_rgb(hue, sat, val);
            cr.set_source_rgb(cr_r, cr_g, cr_b);
            cr.arc(tx, hf / 2.0, 7.5, 0.0, std::f64::consts::TAU);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
            cr.set_line_width(2.0);
            let _ = cr.stroke();
        });
    }

    let push_hsv_to_active_entry: Rc<dyn Fn()> = {
        let hsv_rc = wheel_hsv.clone();
        let idx_rc = active_slot_idx.clone();
        let entries_rc = slot_entries.clone();
        let sync_rc = syncing_hex.clone();
        let wa = wheel_area.clone();
        let vb = val_bar.clone();
        Rc::new(move || {
            let (h, s, v) = hsv_rc.get();
            let (r, g, b) = hsv_to_rgb(h, s, v);
            let hex = format!(
                "#{:02x}{:02x}{:02x}",
                (r * 255.0).round().clamp(0.0, 255.0) as u8,
                (g * 255.0).round().clamp(0.0, 255.0) as u8,
                (b * 255.0).round().clamp(0.0, 255.0) as u8
            );
            sync_rc.set(true);
            if let Some(e) = entries_rc.borrow().get(idx_rc.get()) {
                e.set_text(&hex);
            }
            sync_rc.set(false);
            wa.queue_draw();
            vb.queue_draw();
        })
    };

    // Drag/click handler on Hue+Saturation wheel
    {
        let drag = gtk4::GestureDrag::new();
        let start_pt = Rc::new(Cell::new((0.0f64, 0.0f64)));
        let update_from_xy: Rc<dyn Fn(f64, f64)> = {
            let wa = wheel_area.clone();
            let hsv_rc = wheel_hsv.clone();
            let push_fn = push_hsv_to_active_entry.clone();
            Rc::new(move |x: f64, y: f64| {
                let cx = wa.width() as f64 / 2.0;
                let cy = wa.height() as f64 / 2.0;
                let radius = (wa.width().min(wa.height()) as f64 / 2.0 - 2.0).max(1.0);
                let dx = x - cx;
                let dy = y - cy;
                let sat = ((dx * dx + dy * dy).sqrt() / radius).clamp(0.0, 1.0);
                let angle = dy.atan2(dx).to_degrees();
                let hue = if angle < 0.0 { angle + 360.0 } else { angle };
                let (_, _, v) = hsv_rc.get();
                hsv_rc.set((hue, sat, v));
                push_fn();
            })
        };
        let sp1 = start_pt.clone();
        let u1 = update_from_xy.clone();
        drag.connect_drag_begin(move |_, x, y| {
            sp1.set((x, y));
            u1(x, y);
        });
        let sp2 = start_pt.clone();
        let u2 = update_from_xy.clone();
        drag.connect_drag_update(move |_, ox, oy| {
            let (sx, sy) = sp2.get();
            u2(sx + ox, sy + oy);
        });
        wheel_area.add_controller(drag);
    }

    // Drag/click handler on Brightness (Value) bar
    {
        let drag = gtk4::GestureDrag::new();
        let start_x = Rc::new(Cell::new(0.0f64));
        let update_v: Rc<dyn Fn(f64)> = {
            let vb = val_bar.clone();
            let hsv_rc = wheel_hsv.clone();
            let push_fn = push_hsv_to_active_entry.clone();
            Rc::new(move |x: f64| {
                let w = (vb.width() as f64 - 4.0).max(1.0);
                let v = ((x - 2.0) / w).clamp(0.0, 1.0);
                let (h, s, _) = hsv_rc.get();
                hsv_rc.set((h, s, v));
                push_fn();
            })
        };
        let sx1 = start_x.clone();
        let u1 = update_v.clone();
        drag.connect_drag_begin(move |_, x, _| {
            sx1.set(x);
            u1(x);
        });
        let sx2 = start_x.clone();
        let u2 = update_v.clone();
        drag.connect_drag_update(move |_, ox, _| {
            u2(sx2.get() + ox);
        });
        val_bar.add_controller(drag);
    }

    wheel_box.append(&wheel_area);
    wheel_box.append(
        &Label::builder()
            .label("Brightness")
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );
    wheel_box.append(&val_bar);

    let make_color_row =
        |slot_idx: usize, label: &str, init_hex: &str| -> (Box, Entry, DrawingArea) {
            let row = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(8)
                .build();
            let lbl = Label::builder()
                .label(label)
                .halign(Align::Start)
                .width_chars(11)
                .css_classes(vec!["plan-body".to_string()])
                .build();
            let swatch = DrawingArea::builder()
                .content_width(26)
                .content_height(26)
                .valign(Align::Center)
                .tooltip_text("Click to open Color Wheel for this slot")
                .build();
            let entry = Entry::builder()
                .text(&format!("#{}", init_hex))
                .hexpand(true)
                .build();

            let e_for_draw = entry.clone();
            let active_draw = active_slot_idx.clone();
            let wb_draw = wheel_box.clone();
            swatch.set_draw_func(move |_, cr, w, h| {
                let (r, g, b) = parse_hex_rgb(e_for_draw.text().as_str());
                cr.set_source_rgb(r, g, b);
                cr.arc(
                    w as f64 / 2.0,
                    h as f64 / 2.0,
                    9.5,
                    0.0,
                    std::f64::consts::TAU,
                );
                let _ = cr.fill_preserve();
                if wb_draw.is_visible() && active_draw.get() == slot_idx {
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
                    cr.set_line_width(2.2);
                } else {
                    cr.set_source_rgba(1.0, 1.0, 1.0, 0.35);
                    cr.set_line_width(1.2);
                }
                let _ = cr.stroke();
            });

            // Clicking a swatch selects it & opens the inline Color Wheel
            let click = gtk4::GestureClick::new();
            {
                let e_c = entry.clone();
                let active_c = active_slot_idx.clone();
                let hsv_c = wheel_hsv.clone();
                let wb_c = wheel_box.clone();
                let tl_c = wheel_target_lbl.clone();
                let wa_c = wheel_area.clone();
                let vb_c = val_bar.clone();
                let all_sw = slot_swatches.clone();
                click.connect_pressed(move |_, _, _, _| {
                    let already_open_same = wb_c.is_visible() && active_c.get() == slot_idx;
                    if already_open_same {
                        wb_c.set_visible(false);
                    } else {
                        active_c.set(slot_idx);
                        let (r, g, b) = parse_hex_rgb(e_c.text().as_str());
                        hsv_c.set(rgb_to_hsv(r, g, b));
                        tl_c.set_label(&format!(
                            "Picking: {} (drag wheel & brightness)",
                            slot_names[slot_idx]
                        ));
                        wb_c.set_visible(true);
                        wa_c.queue_draw();
                        vb_c.queue_draw();
                    }
                    for sw in all_sw.borrow().iter() {
                        sw.queue_draw();
                    }
                });
            }
            swatch.add_controller(click);

            let sw_c = swatch.clone();
            let sync_c = syncing_hex.clone();
            let active_c = active_slot_idx.clone();
            let hsv_c = wheel_hsv.clone();
            let wa_c = wheel_area.clone();
            let vb_c = val_bar.clone();
            entry.connect_changed(move |e| {
                sw_c.queue_draw();
                if !sync_c.get() && active_c.get() == slot_idx {
                    let (r, g, b) = parse_hex_rgb(e.text().as_str());
                    hsv_c.set(rgb_to_hsv(r, g, b));
                    wa_c.queue_draw();
                    vb_c.queue_draw();
                }
            });

            slot_entries.borrow_mut().push(entry.clone());
            slot_swatches.borrow_mut().push(swatch.clone());

            row.append(&lbl);
            row.append(&swatch);
            row.append(&entry);
            (row, entry, swatch)
        };

    let (r_bg, e_bg, _) = make_color_row(0, "Background", &default_def.bg_main);
    let (r_pill, e_pill, _) = make_color_row(1, "Surface", &default_def.bg_pill);
    let (r_fg, e_fg, _) = make_color_row(2, "Text", &default_def.fg_main);
    let (r_acc, e_acc, _) = make_color_row(3, "Accent", &default_def.accent);
    let (r_sel, e_sel, _) = make_color_row(4, "Selection", &default_def.selection);
    let (r_mag, e_mag, _) = make_color_row(5, "Secondary", &default_def.magenta);

    editor_card.append(&r_bg);
    editor_card.append(&r_pill);
    editor_card.append(&r_fg);
    editor_card.append(&r_acc);
    editor_card.append(&r_sel);
    editor_card.append(&r_mag);
    editor_card.append(&wheel_box);

    let build_editor_def: Rc<dyn Fn() -> crate::themes::ThemeDefinition> = {
        let name_e = name_entry.clone();
        let ms = mode_state.clone();
        let fs = folder_state.clone();
        let bg = e_bg.clone();
        let pill = e_pill.clone();
        let fg = e_fg.clone();
        let acc = e_acc.clone();
        let sel = e_sel.clone();
        let mag = e_mag.clone();
        Rc::new(move || {
            let raw_name = name_e.text().trim().to_string();
            let display_name = if raw_name.is_empty() {
                "Custom Theme".to_string()
            } else {
                raw_name
            };
            let key = crate::themes::sanitize_key(&display_name);
            crate::themes::ThemeDefinition::from_six_colors(
                &key,
                &display_name,
                &ms.borrow(),
                &fs.borrow(),
                bg.text().as_str(),
                pill.text().as_str(),
                fg.text().as_str(),
                acc.text().as_str(),
                sel.text().as_str(),
                mag.text().as_str(),
            )
        })
    };

    // Live in-RAM dashboard preview (zero disk writes) + automatic restore on editor exit
    let saved_preview_state: Rc<
        RefCell<Option<(String, Option<std::collections::HashMap<String, String>>)>>,
    > = Rc::new(RefCell::new(None));
    let preview_pending: Rc<Cell<bool>> = Rc::new(Cell::new(false));

    let schedule_live_preview: Rc<dyn Fn()> = {
        let ec = editor_card.clone();
        let build_fn = build_editor_def.clone();
        let saved_st = saved_preview_state.clone();
        let pending = preview_pending.clone();
        let rel_t = reload_theme.clone();
        Rc::new(move || {
            if !ec.is_visible() || pending.get() {
                return;
            }
            pending.set(true);
            let ec2 = ec.clone();
            let bf2 = build_fn.clone();
            let ss2 = saved_st.clone();
            let pend2 = pending.clone();
            let rel2 = rel_t.clone();
            glib::timeout_add_local_once(Duration::from_millis(33), move || {
                pend2.set(false);
                if !ec2.is_visible() {
                    return;
                }
                if ss2.borrow().is_none() {
                    let cur = crate::config::get();
                    *ss2.borrow_mut() = Some((cur.theme_preset, cur.custom_palette));
                }
                let def = bf2();
                let pal = def.to_palette_map();
                crate::config::update_in_memory(|c| {
                    c.theme_preset = "custom".to_string();
                    c.custom_palette = Some(pal);
                });
                rel2();
            });
        })
    };

    let revert_live_preview: Rc<dyn Fn()> = {
        let saved_st = saved_preview_state.clone();
        let rel_t = reload_theme.clone();
        Rc::new(move || {
            if let Some((old_preset, old_pal)) = saved_st.borrow_mut().take() {
                crate::config::update_in_memory(|c| {
                    c.theme_preset = old_preset;
                    c.custom_palette = old_pal;
                });
                rel_t();
            }
        })
    };

    for e in [&e_bg, &e_pill, &e_fg, &e_acc, &e_sel, &e_mag] {
        let sched = schedule_live_preview.clone();
        e.connect_changed(move |_| sched());
    }
    {
        let sched = schedule_live_preview.clone();
        mode_btn.connect_clicked(move |_| sched());
    }
    {
        let rev = revert_live_preview.clone();
        editor_card.connect_unmap(move |_| rev());
    }

    let ed_actions = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .margin_top(4)
        .build();
    let save_btn = Button::builder()
        .label("Save .json")
        .css_classes(vec!["fav-item-btn".to_string(), "pinned".to_string()])
        .hexpand(true)
        .build();
    let save_open_btn = Button::builder()
        .label("Save & Fine-Tune .json")
        .css_classes(vec!["fav-item-btn".to_string()])
        .hexpand(true)
        .build();

    {
        let build_fn = build_editor_def.clone();
        let tx_c = tx.clone();
        let rev = revert_live_preview.clone();
        save_btn.connect_clicked(move |_| {
            let def = build_fn();
            rev();
            match crate::themes::save_user_theme(&def) {
                Ok(_) => {
                    let _ = tx_c.send(SystemMsg::ThemeApplied(format!(
                        "Saved {} (.json)",
                        def.name
                    )));
                }
                Err(e) => {
                    let _ = tx_c.send(SystemMsg::ThemeApplied(e));
                }
            }
        });
    }
    {
        let build_fn = build_editor_def.clone();
        let tx_c = tx.clone();
        let rev = revert_live_preview.clone();
        save_open_btn.connect_clicked(move |_| {
            let def = build_fn();
            rev();
            match crate::themes::save_user_theme(&def) {
                Ok(path) => {
                    let _ = Command::new("xdg-open").arg(&path).spawn();
                    let _ = tx_c.send(SystemMsg::ThemeApplied(format!(
                        "Saved & opened {}.json",
                        def.key
                    )));
                }
                Err(e) => {
                    let _ = tx_c.send(SystemMsg::ThemeApplied(e));
                }
            }
        });
    }

    ed_actions.append(&save_btn);
    ed_actions.append(&save_open_btn);
    editor_card.append(&ed_actions);
    container.append(&editor_card);

    {
        let ec = editor_card.clone();
        let rev = revert_live_preview.clone();
        editor_toggle_btn.connect_clicked(move |b| {
            let next = !ec.is_visible();
            ec.set_visible(next);
            if !next {
                rev();
            }
            b.set_label(if next {
                "− Hide Editor"
            } else {
                "+ 6-Color Editor"
            });
        });
    }

    // ==========================================
    // 1b. TIE THEME TO SELECTED WALLPAPER (Off / Dash / Global)
    // ==========================================
    let tie_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .margin_top(4)
        .css_classes(vec!["sys-card".to_string()])
        .build();

    let tie_hdr_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    tie_hdr_row.append(
        &Label::builder()
            .label("TIE TO SELECTED WALLPAPER")
            .halign(Align::Start)
            .hexpand(true)
            .css_classes(vec!["fav-group-header".to_string()])
            .build(),
    );

    let cur_tie_mode = if cur_cfg.wallpaper_theme_mode.eq_ignore_ascii_case("light") {
        "light"
    } else {
        "dark"
    };
    let tie_mode_btn = Button::builder()
        .label(if cur_tie_mode == "light" {
            "Mode: Light"
        } else {
            "Mode: Dark"
        })
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Toggle whether auto-extracted wallpaper palettes use Dark or Light surfaces")
        .build();
    tie_hdr_row.append(&tie_mode_btn);
    tie_card.append(&tie_hdr_row);

    let tie_btn_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .homogeneous(true)
        .build();

    let cur_sync = cur_cfg.wallpaper_theme_sync.as_str();
    let trigger_tie_sync = {
        let tx_t = tx.clone();
        let st_t = status_lbl.clone();
        Rc::new(move |scope: String, mode: String| {
            if scope == "off" {
                let _ = tx_t.send(SystemMsg::ThemeApplied(
                    "Wallpaper theme auto-sync disabled.".to_string(),
                ));
                return;
            }
            let Some(wall_path) = super::wallpapers::resolve_active_wallpaper_path() else {
                let _ = tx_t.send(SystemMsg::ThemeApplied(
                    "Wallpaper auto-sync enabled — select a wallpaper in Wallpapers!".to_string(),
                ));
                return;
            };
            st_t.set_label(&format!(
                "Syncing {} theme to current wallpaper...",
                if scope == "global" {
                    "Global"
                } else {
                    "Dashboard"
                }
            ));
            st_t.set_visible(true);
            let tx_bg = tx_t.clone();
            std::thread::spawn(move || {
                let msg = match super::wallpapers::extract_and_apply_tied_wallpaper_theme(
                    &wall_path, &scope, &mode,
                ) {
                    Ok(m) => m,
                    Err(e) => e,
                };
                let _ = tx_bg.send(SystemMsg::ThemeApplied(msg));
            });
        })
    };

    {
        let run_sync = trigger_tie_sync.clone();
        tie_mode_btn.connect_clicked(move |_| {
            let mut next_mode = "dark".to_string();
            let mut cur_scope = "off".to_string();
            crate::config::update(|c| {
                c.wallpaper_theme_mode = if c.wallpaper_theme_mode.eq_ignore_ascii_case("light") {
                    "dark".to_string()
                } else {
                    "light".to_string()
                };
                next_mode = c.wallpaper_theme_mode.clone();
                cur_scope = c.wallpaper_theme_sync.clone();
            });
            if cur_scope == "dash" || cur_scope == "global" {
                run_sync(cur_scope, next_mode);
            } else {
                // Re-render page to reflect button label
                let _ = run_sync("off".to_string(), next_mode);
            }
        });
    }

    for &(scope_val, btn_lbl, tip) in &[
        ("off", "Off", "Use manually selected theme"),
        (
            "dash",
            "Tie: Dash",
            "Automatically theme Lily Dashboard whenever you change wallpapers",
        ),
        (
            "global",
            "Tie: Global",
            "Automatically theme your whole desktop whenever you change wallpapers",
        ),
    ] {
        let active = cur_sync == scope_val
            || (scope_val == "off" && cur_sync != "dash" && cur_sync != "global");
        let b = Button::builder()
            .label(btn_lbl)
            .tooltip_text(tip)
            .css_classes(if active {
                vec!["plan-fmt-btn".to_string(), "active".to_string()]
            } else {
                vec!["plan-fmt-btn".to_string()]
            })
            .build();
        let sv = scope_val.to_string();
        let run_sync = trigger_tie_sync.clone();
        b.connect_clicked(move |_| {
            let mut mode_now = "dark".to_string();
            crate::config::update(|c| {
                c.wallpaper_theme_sync = sv.clone();
                mode_now = c.wallpaper_theme_mode.clone();
            });
            run_sync(sv.clone(), mode_now);
        });
        tie_btn_row.append(&b);
    }
    tie_card.append(&tie_btn_row);
    container.append(&tie_card);

    // ==========================================
    // 2. UNIFIED THEME LIST (Global + Dash per theme)
    // ==========================================
    let hdr = Label::builder()
        .label("THEMES (GLOBAL OR DASHBOARD ONLY)")
        .halign(Align::Start)
        .css_classes(vec!["fav-group-header".to_string()])
        .margin_top(6)
        .build();
    container.append(&hdr);

    for theme in themes {
        let is_global_active = cur_cfg.theme_preset == "auto"
            && !cur_global_name.is_empty()
            && theme.name.eq_ignore_ascii_case(&cur_global_name);
        let is_dash_active = if cur_cfg.theme_preset == "custom" {
            cur_cfg.custom_palette.as_ref().map_or(false, |p| {
                p.get("bg_main").map(|s| s.as_str()) == Some(theme.bg_main.as_str())
                    && p.get("accent").map(|s| s.as_str()) == Some(theme.accent.as_str())
            })
        } else {
            cur_cfg.theme_preset == theme.key
        };

        let mut card_cls = vec!["sys-card".to_string()];
        if is_global_active || is_dash_active {
            card_cls.push("pinned".to_string());
        }
        let card = Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(6)
            .css_classes(card_cls)
            .build();

        let top_row = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .build();

        let swatches = [
            parse_hex_rgb(&theme.bg_main),
            parse_hex_rgb(&theme.accent),
            parse_hex_rgb(&theme.selection),
            parse_hex_rgb(&theme.magenta),
        ];
        let swatch_area = DrawingArea::builder()
            .content_width(64)
            .content_height(18)
            .valign(Align::Center)
            .build();
        swatch_area.set_draw_func(move |_, cr, _, h| {
            let cy = h as f64 / 2.0;
            let r = 6.5;
            for (i, &(red, green, blue)) in swatches.iter().enumerate() {
                let cx = 8.0 + (i as f64 * 16.0);
                cr.set_source_rgb(red, green, blue);
                cr.arc(cx, cy, r, 0.0, std::f64::consts::TAU);
                let _ = cr.fill_preserve();
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.25);
                cr.set_line_width(1.0);
                let _ = cr.stroke();
            }
        });

        let col = Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(1)
            .hexpand(true)
            .build();
        let name_lbl = Label::builder()
            .label(&theme.name)
            .halign(Align::Start)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(vec!["plan-body".to_string()])
            .build();
        let resolved_folder = theme.resolved_folder_color();
        let source_tag = if theme.json_path.is_some() {
            " • JSON"
        } else {
            ""
        };
        let sub_lbl = Label::builder()
            .label(&format!(
                "{} • folders: {}{}",
                theme.mode.to_uppercase(),
                resolved_folder,
                source_tag
            ))
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .build();
        col.append(&name_lbl);
        col.append(&sub_lbl);

        top_row.append(&swatch_area);
        top_row.append(&col);

        if is_global_active || is_dash_active {
            let badge = Label::builder()
                .label(if is_global_active { "GLOBAL" } else { "DASH" })
                .css_classes(vec!["fav-score-badge".to_string()])
                .valign(Align::Center)
                .build();
            top_row.append(&badge);
        }

        let btn_row = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .build();

        let global_btn = Button::builder()
            .label("Global")
            .css_classes(vec!["fav-item-btn".to_string()])
            .hexpand(true)
            .tooltip_text("Apply system-wide: Hyprland, Dolphin, Papirus folders, GTK, Kitty, Wofi, SwayNC, btop & Dashboard")
            .build();
        {
            let t_clone = theme.clone();
            let tx_c = tx.clone();
            let st_c = status_lbl.clone();
            global_btn.connect_clicked(move |_| {
                crate::config::update(|c| c.wallpaper_theme_sync = "off".to_string());
                st_c.set_label(&format!(
                    "Applying {} globally (including Dolphin & folders)...",
                    t_clone.name
                ));
                st_c.set_visible(true);
                let td = t_clone.clone();
                let tx_bg = tx_c.clone();
                std::thread::spawn(move || {
                    let msg = crate::themes::apply_global(&td);
                    let _ = tx_bg.send(SystemMsg::ThemeApplied(msg));
                });
            });
        }

        let dash_btn = Button::builder()
            .label("Dash")
            .css_classes(vec!["fav-item-btn".to_string()])
            .hexpand(true)
            .tooltip_text("Apply to Lily Dashboard only")
            .build();
        {
            let t_clone = theme.clone();
            let tx_c = tx.clone();
            let rel_c = reload_theme.clone();
            dash_btn.connect_clicked(move |_| {
                crate::config::update(|c| c.wallpaper_theme_sync = "off".to_string());
                crate::themes::apply_dash_only(&t_clone);
                rel_c();
                let _ = tx_c.send(SystemMsg::ThemeApplied(format!(
                    "Dashboard theme set to {}",
                    t_clone.name
                )));
            });
        }

        let edit_btn = Button::builder()
            .label("Edit")
            .css_classes(vec!["fav-item-btn".to_string()])
            .tooltip_text("Load this theme into the 6-Color Theme Editor")
            .build();
        {
            let t_clone = theme.clone();
            let ec = editor_card.clone();
            let etb = editor_toggle_btn.clone();
            let ne = name_entry.clone();
            let ms = mode_state.clone();
            let mb = mode_btn.clone();
            let fstate = folder_state.clone();
            let fbtns = folder_btns.clone();
            let bg = e_bg.clone();
            let pill = e_pill.clone();
            let fg = e_fg.clone();
            let acc = e_acc.clone();
            let sel = e_sel.clone();
            let mag = e_mag.clone();
            edit_btn.connect_clicked(move |_| {
                ne.set_text(&t_clone.name);
                let m = if t_clone.mode.eq_ignore_ascii_case("light") {
                    "light"
                } else {
                    "dark"
                };
                *ms.borrow_mut() = m.to_string();
                mb.set_label(if m == "light" {
                    "Mode: Light"
                } else {
                    "Mode: Dark"
                });
                let fc = if t_clone.folder_color.is_empty() {
                    "auto".to_string()
                } else {
                    t_clone.folder_color.clone()
                };
                *fstate.borrow_mut() = fc.clone();
                for (name, btn) in fbtns.borrow().iter() {
                    if name == &fc {
                        btn.add_css_class("pinned");
                    } else {
                        btn.remove_css_class("pinned");
                    }
                }
                bg.set_text(&format!("#{}", t_clone.bg_main));
                pill.set_text(&format!("#{}", t_clone.bg_pill));
                fg.set_text(&format!("#{}", t_clone.fg_main));
                acc.set_text(&format!("#{}", t_clone.accent));
                sel.set_text(&format!("#{}", t_clone.selection));
                mag.set_text(&format!("#{}", t_clone.magenta));
                ec.set_visible(true);
                etb.set_label("− Hide Theme Editor");
            });
        }

        btn_row.append(&global_btn);
        btn_row.append(&dash_btn);
        btn_row.append(&edit_btn);

        if let Some(jpath) = theme.json_path.clone() {
            let json_btn = Button::builder()
                .label(".json")
                .css_classes(vec!["fav-item-btn".to_string()])
                .tooltip_text("Open .json file to fine-tune derived colors")
                .build();
            json_btn.connect_clicked(move |_| {
                let _ = Command::new("xdg-open").arg(&jpath).spawn();
            });
            btn_row.append(&json_btn);
        }

        card.append(&top_row);
        card.append(&btn_row);
        container.append(&card);
    }
}
