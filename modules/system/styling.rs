use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Box, Button, Entry, FlowBox, Label, Orientation, PolicyType, Scale, ScrolledWindow,
    SelectionMode,
};
use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;

use super::{attach_apply_on_release, clear_box};

// ==========================================
// STYLING PAGE (CSS PACKAGES + UI SOUND PACKS)
// ==========================================

pub(super) fn render_styling_page(container: &Box, reload_theme: &Rc<dyn Fn()>) {
    let saved_scroll = container
        .ancestor(ScrolledWindow::static_type())
        .and_then(|w| w.downcast::<ScrolledWindow>().ok())
        .map(|sw| {
            let v = sw.vadjustment().value();
            (sw, v)
        });

    clear_box(container);
    let cfg = crate::config::get();
    let styles = crate::config::list_styles();
    let active_sound_key = crate::sounds::active_sound_style_key(&cfg);

    // Debounced disk flush so dragging the sound volume slider never spams SSD writes
    let flush_gen = Rc::new(Cell::new(0u64));
    let schedule_flush: Rc<dyn Fn()> = {
        let fg = flush_gen.clone();
        Rc::new(move || {
            let next = fg.get().wrapping_add(1);
            fg.set(next);
            let fg_chk = fg.clone();
            glib::timeout_add_local_once(Duration::from_millis(450), move || {
                if fg_chk.get() == next {
                    crate::config::flush_to_disk();
                }
            });
        })
    };

    // ------------------------------------------
    // CARD 1: STYLE PACKS (CSS + ASSETS)
    // ------------------------------------------
    container.append(
        &Label::builder()
            .label("STYLE PACKS (CSS + ASSETS)")
            .halign(Align::Start)
            .css_classes(vec!["fav-group-header".to_string()])
            .build(),
    );

    let pack_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    pack_card.append(
        &Label::builder()
            .label(&format!(
                "Folder: ~/.config/lily-dashboard/styles/{}/  (assets/sounds/, assets/images/, shaders/, .css, .sounds, .layout)",
                cfg.button_style
            ))
            .halign(Align::Start)
            .wrap(true)
            .xalign(0.0)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );

    {
        let style_flow = FlowBox::builder()
            .selection_mode(SelectionMode::None)
            .homogeneous(true)
            .min_children_per_line(2)
            .max_children_per_line(3)
            .column_spacing(6)
            .row_spacing(6)
            .build();

        for style in &styles {
            let active = cfg.button_style == style.key;
            let mut tags = String::new();
            if style.sound_count > 0 {
                tags.push_str(" 󰝚");
            }
            if style.has_layout {
                tags.push_str(" 󰕰");
            }
            if style.has_shaders {
                tags.push_str(" ✦");
            }
            let base_lbl = format!("{}{}", style.name, tags);
            let text = if active {
                format!("✓ {}", base_lbl)
            } else {
                base_lbl
            };
            let preview_cls = match style.key.as_str() {
                "tonal" => "btn-preview-tonal",
                "outlined" => "btn-preview-outlined",
                "pill" => "btn-preview-pill",
                "solid" => "btn-preview-solid",
                "neon" => "btn-preview-neon",
                "ghost" => "btn-preview-ghost",
                _ => "plan-fmt-btn",
            };
            let mut classes = vec![preview_cls.to_string()];
            if active || !style.is_stock {
                classes.push("active".to_string());
            }
            let b = Button::builder()
                .label(&text)
                .css_classes(classes)
                .hexpand(true)
                .tooltip_text(&format!(
                    "{}/  ({} bound sound(s), {} shader file(s))",
                    style.key, style.sound_count, style.shader_count
                ))
                .build();
            let v_str = style.key.clone();
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            b.connect_clicked(move |_| {
                crate::config::update(|c| c.button_style = v_str.clone());
                rel_t();
                render_styling_page(&c_box, &rel_t);
            });
            if style.is_stock {
                style_flow.insert(&b, -1);
            } else {
                let scope_cls: String = style
                    .key
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() {
                            c.to_ascii_lowercase()
                        } else {
                            '-'
                        }
                    })
                    .collect();
                let wrap = Box::builder()
                    .orientation(Orientation::Horizontal)
                    .css_classes(vec![format!("css-scope-{}", scope_cls)])
                    .build();
                wrap.append(&b);
                style_flow.insert(&wrap, -1);
            }
        }
        pack_card.append(&style_flow);
    }

    let dir_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .homogeneous(true)
        .build();
    let open_styles_btn = Button::builder()
        .label("Open Styles Dir")
        .css_classes(vec!["fav-item-btn".to_string()])
        .build();
    open_styles_btn.connect_clicked(|_| {
        let dir = crate::config::styles_dir();
        let _ = Command::new("xdg-open").arg(&dir).spawn();
    });
    let open_active_dir_btn = Button::builder()
        .label("Open Style Folder")
        .css_classes(vec!["fav-item-btn".to_string()])
        .build();
    {
        let cur_key = cfg.button_style.clone();
        open_active_dir_btn.connect_clicked(move |_| {
            let dir = crate::config::style_dir(&cur_key);
            let _ = Command::new("xdg-open").arg(&dir).spawn();
        });
    }
    dir_row.append(&open_styles_btn);
    dir_row.append(&open_active_dir_btn);
    pack_card.append(&dir_row);

    let edit_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .homogeneous(true)
        .build();
    let edit_css_btn = Button::builder()
        .label("Edit .css")
        .css_classes(vec!["fav-item-btn".to_string()])
        .build();
    {
        let cur_key = cfg.button_style.clone();
        edit_css_btn.connect_clicked(move |_| {
            let p = crate::config::style_css_path(&cur_key);
            let _ = Command::new("xdg-open").arg(&p).spawn();
        });
    }
    let edit_sounds_btn = Button::builder()
        .label("Edit .sounds")
        .css_classes(vec!["fav-item-btn".to_string()])
        .build();
    {
        let cur_key = cfg.button_style.clone();
        edit_sounds_btn.connect_clicked(move |_| {
            let p = crate::config::style_sounds_path(&cur_key);
            let _ = Command::new("xdg-open").arg(&p).spawn();
        });
    }
    let edit_layout_btn = Button::builder()
        .label("Edit .layout")
        .css_classes(vec!["fav-item-btn".to_string()])
        .tooltip_text("Create or open <stylename>.layout for this style package")
        .build();
    {
        let cur_key = cfg.button_style.clone();
        edit_layout_btn.connect_clicked(move |_| {
            let p = crate::config::ensure_starter_layout_file(
                &cur_key,
                crate::layout::STARTER_LAYOUT_TEMPLATE,
            );
            crate::trigger_layout_rebuild();
            let _ = Command::new("xdg-open").arg(&p).spawn();
        });
    }
    edit_row.append(&edit_css_btn);
    edit_row.append(&edit_sounds_btn);
    edit_row.append(&edit_layout_btn);
    pack_card.append(&edit_row);

    let new_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let new_entry = Entry::builder()
        .placeholder_text("New style name (e.g. Retro CRT)...")
        .css_classes(vec!["fav-search".to_string()])
        .hexpand(true)
        .build();
    let new_btn = Button::builder()
        .label("+ New Style")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .build();
    let new_status = Label::builder()
        .label("")
        .halign(Align::Start)
        .wrap(true)
        .css_classes(vec!["plan-subnote".to_string()])
        .visible(false)
        .build();
    {
        let ne = new_entry.clone();
        let ns = new_status.clone();
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let do_create = Rc::new(move || {
            let raw = ne.text().to_string();
            match crate::config::create_new_style(&raw) {
                Ok(key) => {
                    crate::config::update(|c| c.button_style = key.clone());
                    rel_t();
                    render_styling_page(&c_box, &rel_t);
                }
                Err(err) => {
                    ns.set_label(&err);
                    ns.set_visible(true);
                }
            }
        });
        let dc1 = do_create.clone();
        new_btn.connect_clicked(move |_| dc1());
        new_entry.connect_activate(move |_| do_create());
    }
    new_row.append(&new_entry);
    new_row.append(&new_btn);
    pack_card.append(&new_row);
    pack_card.append(&new_status);
    container.append(&pack_card);

    // ------------------------------------------
    // CARD 2: DASHBOARD LAYOUT & LINKING
    // ------------------------------------------
    container.append(
        &Label::builder()
            .label("DASHBOARD LAYOUT & LINKING")
            .halign(Align::Start)
            .css_classes(vec!["fav-group-header".to_string()])
            .margin_top(6)
            .build(),
    );

    let layout_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    let lay_top_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .build();
    let lay_title = Label::builder()
        .label("Active Layout")
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(vec!["plan-body".to_string()])
        .build();
    let lay_unlink_btn = Button::builder()
        .label(if cfg.layout_unlinked {
            "󰌸 Unlinked"
        } else {
            "󰌷 Linked to Style"
        })
        .css_classes(if cfg.layout_unlinked {
            vec!["plan-fmt-btn".to_string()]
        } else {
            vec!["plan-fmt-btn".to_string(), "active".to_string()]
        })
        .tooltip_text(if cfg.layout_unlinked {
            "Layout uses an independent preset or .layout file. Click to re-link to the active CSS style."
        } else {
            "Layout follows the active CSS style's .layout (or Classic Sidebar). Click to unlink and mix styles/layouts freely."
        })
        .build();
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        lay_unlink_btn.connect_clicked(move |_| {
            crate::config::update(|c| {
                c.layout_unlinked = !c.layout_unlinked;
                if c.layout_unlinked && c.layout_preset.trim().is_empty() {
                    if crate::config::style_has_layout(&c.button_style) {
                        c.layout_preset = format!("style:{}", c.button_style);
                    } else {
                        c.layout_preset = crate::layout::CLASSIC_PRESET_KEY.to_string();
                    }
                }
            });
            crate::trigger_layout_rebuild();
            render_styling_page(&c_box, &rel_t);
        });
    }
    lay_top_row.append(&lay_title);
    lay_top_row.append(&lay_unlink_btn);
    layout_card.append(&lay_top_row);

    layout_card.append(
        &Label::builder()
            .label(&crate::layout::active_layout_summary(&cfg))
            .halign(Align::Start)
            .wrap(true)
            .xalign(0.0)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );

    if let Some(err) = crate::layout::last_error() {
        layout_card.append(
            &Label::builder()
                .label(&format!("Fallback active (Classic Sidebar): {}", err))
                .halign(Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
    }

    if cfg.layout_unlinked {
        let lay_flow = FlowBox::builder()
            .selection_mode(SelectionMode::None)
            .homogeneous(true)
            .min_children_per_line(2)
            .max_children_per_line(2)
            .column_spacing(6)
            .row_spacing(6)
            .build();

        let active_preset = if cfg.layout_preset.trim().is_empty() {
            crate::layout::CLASSIC_PRESET_KEY
        } else {
            cfg.layout_preset.trim()
        };

        for &(pkey, pname, _) in crate::layout::BUILTIN_PRESETS {
            let selected = active_preset == pkey;
            let text = if selected {
                format!("✓ {}", pname)
            } else {
                pname.to_string()
            };
            let btn = Button::builder()
                .label(&text)
                .css_classes(if selected {
                    vec!["plan-fmt-btn".to_string(), "active".to_string()]
                } else {
                    vec!["plan-fmt-btn".to_string()]
                })
                .build();
            let k = pkey.to_string();
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            btn.connect_clicked(move |_| {
                crate::config::update(|c| c.layout_preset = k.clone());
                crate::trigger_layout_rebuild();
                render_styling_page(&c_box, &rel_t);
            });
            lay_flow.insert(&btn, -1);
        }

        for style in &styles {
            if !style.has_layout {
                continue;
            }
            let pkey = format!("style:{}", style.key);
            let selected = active_preset == pkey;
            let text = if selected {
                format!("✓ {} (.layout)", style.name)
            } else {
                format!("{} (.layout)", style.name)
            };
            let btn = Button::builder()
                .label(&text)
                .css_classes(if selected {
                    vec!["plan-fmt-btn".to_string(), "active".to_string()]
                } else {
                    vec!["plan-fmt-btn".to_string()]
                })
                .build();
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            btn.connect_clicked(move |_| {
                crate::config::update(|c| c.layout_preset = pkey.clone());
                crate::trigger_layout_rebuild();
                render_styling_page(&c_box, &rel_t);
            });
            lay_flow.insert(&btn, -1);
        }
        layout_card.append(&lay_flow);
    } else {
        let note = if crate::config::style_has_layout(&cfg.button_style) {
            format!(
                "Linked: using styles/{}/{}.layout (click Unlink to mix presets, or Edit .layout to customize).",
                cfg.button_style, cfg.button_style
            )
        } else {
            format!(
                "Linked: '{}' has no .layout file yet, so Classic Sidebar is active. Click Unlink for presets or Edit .layout to create one.",
                cfg.button_style
            )
        };
        layout_card.append(
            &Label::builder()
                .label(&note)
                .halign(Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
    }

    let shell_mods: Vec<_> = crate::modules_gen::all_modules()
        .into_iter()
        .filter(|m| m.kind == crate::module_api::ModuleKind::Shell)
        .collect();
    if shell_mods.is_empty() {
        layout_card.append(
            &Label::builder()
                .label("Shell Override (@dash-kind: shell): none installed — drop a shell module in modules/ (see modules/example/radial_shell_example.rs) and press Reload Dashboard.")
                .halign(Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
    } else {
        layout_card.append(
            &Label::builder()
                .label("Shell Override (@dash-kind: shell)")
                .halign(Align::Start)
                .css_classes(vec!["plan-body".to_string()])
                .margin_top(4)
                .build(),
        );
        let shell_flow = FlowBox::builder()
            .selection_mode(SelectionMode::None)
            .homogeneous(true)
            .min_children_per_line(2)
            .max_children_per_line(2)
            .column_spacing(6)
            .row_spacing(6)
            .build();
        let active_shell = cfg.active_shell.trim().to_string();
        let std_active = active_shell.is_empty()
            || !shell_mods.iter().any(|m| m.id == active_shell.as_str());
        let std_btn = Button::builder()
            .label(if std_active {
                "✓ Standard Shell"
            } else {
                "Standard Shell"
            })
            .css_classes(if std_active {
                vec!["plan-fmt-btn".to_string(), "active".to_string()]
            } else {
                vec!["plan-fmt-btn".to_string()]
            })
            .build();
        {
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            std_btn.connect_clicked(move |_| {
                crate::config::update(|c| c.active_shell.clear());
                crate::trigger_layout_rebuild();
                render_styling_page(&c_box, &rel_t);
            });
        }
        shell_flow.insert(&std_btn, -1);

        for sm in &shell_mods {
            let selected = active_shell == sm.id;
            let lbl = if selected {
                format!("✓ {}", sm.title)
            } else {
                sm.title.to_string()
            };
            let btn = Button::builder()
                .label(&lbl)
                .tooltip_text(&format!("Activate @dash-kind: shell module '{}'", sm.id))
                .css_classes(if selected {
                    vec!["plan-fmt-btn".to_string(), "active".to_string()]
                } else {
                    vec!["plan-fmt-btn".to_string()]
                })
                .build();
            let sid = sm.id.to_string();
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            btn.connect_clicked(move |_| {
                crate::config::update(|c| c.active_shell = sid.clone());
                crate::trigger_layout_rebuild();
                render_styling_page(&c_box, &rel_t);
            });
            shell_flow.insert(&btn, -1);
        }
        layout_card.append(&shell_flow);
    }
    container.append(&layout_card);

    // ------------------------------------------
    // CARD 2B: STYLE SHADERS & COLOR GRADING
    // ------------------------------------------
    append_shader_card(container, &cfg, &styles, reload_theme);

    // ------------------------------------------
    // CARD 3: DASHBOARD SOUNDS & LINKING
    // ------------------------------------------
    container.append(
        &Label::builder()
            .label("DASHBOARD SOUNDS & LINKING")
            .halign(Align::Start)
            .css_classes(vec!["fav-group-header".to_string()])
            .margin_top(6)
            .build(),
    );

    let audio_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    // Master Enable switch + Link/Unlink button
    let top_ctrl_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .build();
    let snd_enable_lbl = Label::builder()
        .label("UI Sounds")
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(vec!["plan-body".to_string()])
        .build();
    let snd_switch = gtk4::Switch::builder()
        .active(cfg.sounds_enabled)
        .valign(Align::Center)
        .build();
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        snd_switch.connect_active_notify(move |sw| {
            let on = sw.is_active();
            crate::config::update(|c| c.sounds_enabled = on);
            crate::sounds::reload_active_pack();
            render_styling_page(&c_box, &rel_t);
        });
    }
    let unlink_btn = Button::builder()
        .label(if cfg.sound_unlinked {
            "󰌸 Unlinked"
        } else {
            "󰌷 Linked to Style"
        })
        .css_classes(if cfg.sound_unlinked {
            vec!["plan-fmt-btn".to_string()]
        } else {
            vec!["plan-fmt-btn".to_string(), "active".to_string()]
        })
        .tooltip_text(if cfg.sound_unlinked {
            "Sounds use an independent pack. Click to re-link to the active CSS style."
        } else {
            "Sounds automatically follow the active CSS style. Click to unlink and mix styles/sounds separately."
        })
        .build();
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        unlink_btn.connect_clicked(move |_| {
            crate::config::update(|c| {
                c.sound_unlinked = !c.sound_unlinked;
                if c.sound_unlinked && c.sound_style.trim().is_empty() {
                    c.sound_style = c.button_style.clone();
                }
            });
            crate::sounds::reload_active_pack();
            render_styling_page(&c_box, &rel_t);
        });
    }
    top_ctrl_row.append(&snd_enable_lbl);
    top_ctrl_row.append(&snd_switch);
    top_ctrl_row.append(&unlink_btn);
    audio_card.append(&top_ctrl_row);

    // Dashboard Sounds Volume slider + Test button
    let vol_wrap = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .build();
    let init_vol_pct = (cfg.sound_volume.clamp(0.0, 1.0) * 100.0).round();
    let vol_hdr = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let vol_title = Label::builder()
        .label("Dashboard Sounds Volume")
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(vec!["plan-body".to_string()])
        .build();
    let vol_val_lbl = Label::builder()
        .label(&format!("{}%", init_vol_pct as i32))
        .halign(Align::End)
        .css_classes(vec!["fav-score-badge".to_string()])
        .build();
    let test_pack_btn = Button::builder()
        .label("▶ Test")
        .css_classes(vec!["plan-close-btn".to_string()])
        .tooltip_text("Preview active sound pack at current volume")
        .build();
    test_pack_btn.connect_clicked(|_| {
        crate::sounds::preview_active_pack();
    });
    vol_hdr.append(&vol_title);
    vol_hdr.append(&vol_val_lbl);
    vol_hdr.append(&test_pack_btn);

    let vol_scale = Scale::with_range(Orientation::Horizontal, 0.0, 100.0, 1.0);
    vol_scale.set_draw_value(false);
    vol_scale.set_hexpand(true);
    vol_scale.set_value(init_vol_pct.clamp(0.0, 100.0));
    vol_scale.set_css_classes(&["music-seek"]);
    super::disable_scale_scroll(&vol_scale);

    let pending_vol = Rc::new(Cell::new(init_vol_pct));
    {
        let lbl = vol_val_lbl.clone();
        let pv = pending_vol.clone();
        vol_scale.connect_value_changed(move |sc| {
            let pct = sc.value().round().clamp(0.0, 100.0);
            pv.set(pct);
            lbl.set_label(&format!("{}%", pct as i32));
            crate::config::update_in_memory(|c| c.sound_volume = pct / 100.0);
        });
    }
    let commit_vol: Rc<dyn Fn()> = {
        let pv = pending_vol.clone();
        let fl = schedule_flush.clone();
        Rc::new(move || {
            let v = pv.get().clamp(0.0, 100.0) / 100.0;
            crate::config::update_in_memory(|c| c.sound_volume = v);
            fl();
        })
    };
    attach_apply_on_release(&vol_scale, commit_vol);

    vol_wrap.append(&vol_hdr);
    vol_wrap.append(&vol_scale);
    audio_card.append(&vol_wrap);

    // Sound pack picker when Unlinked, or linked summary
    if cfg.sound_unlinked {
        audio_card.append(
            &Label::builder()
                .label("INDEPENDENT SOUND PACK")
                .halign(Align::Start)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
        let snd_flow = FlowBox::builder()
            .selection_mode(SelectionMode::None)
            .homogeneous(true)
            .min_children_per_line(2)
            .max_children_per_line(3)
            .column_spacing(6)
            .row_spacing(6)
            .build();

        let is_silent = active_sound_key.is_none();
        let silent_btn = Button::builder()
            .label(if is_silent { "✓ Silent" } else { "Silent" })
            .css_classes(if is_silent {
                vec!["plan-fmt-btn".to_string(), "active".to_string()]
            } else {
                vec!["plan-fmt-btn".to_string()]
            })
            .hexpand(true)
            .build();
        {
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            silent_btn.connect_clicked(move |_| {
                crate::config::update(|c| c.sound_style = "none".to_string());
                crate::sounds::reload_active_pack();
                render_styling_page(&c_box, &rel_t);
            });
        }
        snd_flow.insert(&silent_btn, -1);

        for style in &styles {
            let is_sel = active_sound_key.as_deref() == Some(style.key.as_str());
            let base = if style.sound_count > 0 {
                format!("{} ({})", style.name, style.sound_count)
            } else {
                style.name.clone()
            };
            let lbl = if is_sel {
                format!("✓ {}", base)
            } else {
                base
            };
            let b = Button::builder()
                .label(&lbl)
                .css_classes(if is_sel {
                    vec!["plan-fmt-btn".to_string(), "active".to_string()]
                } else {
                    vec!["plan-fmt-btn".to_string()]
                })
                .hexpand(true)
                .build();
            let k_str = style.key.clone();
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            b.connect_clicked(move |_| {
                crate::config::update(|c| c.sound_style = k_str.clone());
                crate::sounds::reload_active_pack();
                render_styling_page(&c_box, &rel_t);
            });
            snd_flow.insert(&b, -1);
        }
        audio_card.append(&snd_flow);
    } else {
        let linked_name = styles
            .iter()
            .find(|s| s.key == cfg.button_style)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| cfg.button_style.clone());
        audio_card.append(
            &Label::builder()
                .label(&format!(
                    "Linked: playing sounds from '{}' (click Unlink to mix CSS and sounds separately).",
                    linked_name
                ))
                .halign(Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
    }

    container.append(&audio_card);

    // ------------------------------------------
    // CARD 3: SOUND EVENT BINDINGS
    // ------------------------------------------
    if let Some(ref snd_key) = active_sound_key {
        let snd_display = styles
            .iter()
            .find(|s| &s.key == snd_key)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| snd_key.clone());

        container.append(
            &Label::builder()
                .label("EVENT SOUND BINDINGS")
                .halign(Align::Start)
                .css_classes(vec!["fav-group-header".to_string()])
                .margin_top(6)
                .build(),
        );

        let bind_card = Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(6)
            .css_classes(vec!["plan-check-row".to_string()])
            .build();

        let pack_top_row = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .build();
        pack_top_row.append(
            &Label::builder()
                .label(&format!("Pack: {}", snd_display))
                .halign(Align::Start)
                .hexpand(true)
                .css_classes(vec!["plan-h2".to_string()])
                .build(),
        );
        let open_snd_dir_btn = Button::builder()
            .label("Open sounds/")
            .css_classes(vec!["plan-close-btn".to_string()])
            .build();
        {
            let sk = snd_key.clone();
            open_snd_dir_btn.connect_clicked(move |_| {
                let d = crate::config::style_sounds_dir(&sk);
                let _ = Command::new("xdg-open").arg(&d).spawn();
            });
        }
        pack_top_row.append(&open_snd_dir_btn);
        bind_card.append(&pack_top_row);

        let avail_files = crate::config::list_style_sound_files(snd_key);
        let parsed = crate::sounds::parse_sounds_file(snd_key);
        let active_dialog: Rc<RefCell<Option<gtk4::FileChooserNative>>> =
            Rc::new(RefCell::new(None));

        bind_card.append(
            &Label::builder()
                .label(&if avail_files.is_empty() {
                    "No audio files in assets/sounds/ yet — click an event below to import .wav/.ogg/.mp3/.flac files.".to_string()
                } else {
                    format!(
                        "{} audio file(s) detected in styles/{}/assets/sounds/",
                        avail_files.len(),
                        snd_key
                    )
                })
                .halign(Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );

        let style_dir_path = crate::config::style_dir(snd_key);

        for &(ev, _ev_key, ev_label) in crate::sounds::ALL_EVENTS {
            let cur_raw = parsed.get(&ev).cloned();
            let row_wrap = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .build();

            let ev_lbl = Label::builder()
                .label(ev_label)
                .halign(Align::Start)
                .width_request(124)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes(vec!["plan-body".to_string()])
                .build();

            let pick_text = cur_raw
                .as_deref()
                .map(crate::sounds::short_binding_label)
                .unwrap_or_else(|| "None".to_string());
            let mut pick_cls = vec!["plan-fmt-btn".to_string()];
            if cur_raw.is_some() {
                pick_cls.push("active".to_string());
            }
            let pick_btn = Button::builder()
                .label(&pick_text)
                .css_classes(pick_cls)
                .hexpand(true)
                .tooltip_text(
                    cur_raw
                        .as_deref()
                        .unwrap_or("Click to assign an audio clip"),
                )
                .build();

            let preview_btn = Button::builder()
                .label("▶")
                .css_classes(vec!["plan-close-btn".to_string()])
                .sensitive(cur_raw.is_some())
                .tooltip_text("Preview bound sound")
                .build();
            if let Some(ref raw_v) = cur_raw {
                let first_part = raw_v
                    .split('@')
                    .next()
                    .unwrap_or("")
                    .split(',')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'');
                let resolved_opt = if Path::new(first_part).is_absolute() {
                    Some(PathBuf::from(first_part))
                } else {
                    crate::config::resolve_case_insensitive(&style_dir_path, first_part)
                };
                preview_btn.connect_clicked(move |_| {
                    if let Some(ref p) = resolved_opt {
                        crate::sounds::preview_sound_file(p);
                    }
                });
            }

            {
                let rw_weak = row_wrap.downgrade();
                let sk = snd_key.clone();
                let files_c = avail_files.clone();
                let dlg_slot = active_dialog.clone();
                let c_box = container.clone();
                let rel_t = reload_theme.clone();
                let sd_path = style_dir_path.clone();

                pick_btn.connect_clicked(move |_| {
                    let Some(parent_box) = rw_weak.upgrade() else {
                        return;
                    };
                    let pop = gtk4::Popover::builder()
                        .css_classes(vec!["fav-popover".to_string()])
                        .autohide(true)
                        .build();
                    pop.set_parent(&parent_box);
                    pop.connect_closed(|p| {
                        let pw = p.downgrade();
                        glib::idle_add_local_once(move || {
                            if let Some(pp) = pw.upgrade() {
                                pp.unparent();
                            }
                        });
                    });

                    let menu = Box::builder()
                        .orientation(Orientation::Vertical)
                        .spacing(4)
                        .margin_top(4)
                        .margin_bottom(4)
                        .margin_start(4)
                        .margin_end(4)
                        .width_request(240)
                        .build();

                    let none_btn = Button::builder()
                        .label("None (Silent)")
                        .css_classes(vec!["fav-hide-btn".to_string()])
                        .hexpand(true)
                        .build();
                    {
                        let sk_n = sk.clone();
                        let pop_w = pop.downgrade();
                        let cb_n = c_box.clone();
                        let rt_n = rel_t.clone();
                        none_btn.connect_clicked(move |_| {
                            if let Some(p) = pop_w.upgrade() {
                                p.popdown();
                            }
                            let _ = crate::sounds::save_sound_binding(&sk_n, ev, None);
                            render_styling_page(&cb_n, &rt_n);
                        });
                    }
                    menu.append(&none_btn);

                    if !files_c.is_empty() {
                        let sc = ScrolledWindow::builder()
                            .hscrollbar_policy(PolicyType::Never)
                            .vscrollbar_policy(PolicyType::Automatic)
                            .max_content_height(200)
                            .propagate_natural_height(true)
                            .build();
                        let f_box = Box::builder()
                            .orientation(Orientation::Vertical)
                            .spacing(4)
                            .build();

                        for rel in &files_c {
                            let frow = Box::builder()
                                .orientation(Orientation::Horizontal)
                                .spacing(4)
                                .build();
                            let short = Path::new(rel)
                                .file_name()
                                .map(|s| s.to_string_lossy().to_string())
                                .unwrap_or_else(|| rel.clone());
                            let pick_f = Button::builder()
                                .label(&short)
                                .css_classes(vec!["fav-item-btn".to_string()])
                                .hexpand(true)
                                .tooltip_text(rel)
                                .build();
                            let play_f = Button::builder()
                                .label("▶")
                                .css_classes(vec!["plan-close-btn".to_string()])
                                .tooltip_text("Preview")
                                .build();
                            let abs_p = sd_path.join(rel);
                            play_f.connect_clicked(move |_| {
                                crate::sounds::preview_sound_file(&abs_p);
                            });

                            let sk_p = sk.clone();
                            let rel_p = rel.clone();
                            let pop_w = pop.downgrade();
                            let cb_p = c_box.clone();
                            let rt_p = rel_t.clone();
                            pick_f.connect_clicked(move |_| {
                                if let Some(p) = pop_w.upgrade() {
                                    p.popdown();
                                }
                                let _ = crate::sounds::save_sound_binding(&sk_p, ev, Some(&rel_p));
                                render_styling_page(&cb_p, &rt_p);
                            });
                            frow.append(&pick_f);
                            frow.append(&play_f);
                            f_box.append(&frow);
                        }
                        sc.set_child(Some(&f_box));
                        menu.append(&sc);
                    }

                    let import_btn = Button::builder()
                        .label("+ Import Audio File...")
                        .css_classes(vec!["primary-btn".to_string()])
                        .hexpand(true)
                        .build();
                    {
                        let sk_i = sk.clone();
                        let pop_w = pop.downgrade();
                        let ds = dlg_slot.clone();
                        let cb_i = c_box.clone();
                        let rt_i = rel_t.clone();
                        import_btn.connect_clicked(move |_| {
                            if let Some(p) = pop_w.upgrade() {
                                p.popdown();
                            }
                            let dialog = gtk4::FileChooserNative::builder()
                                .title(&format!("Import Sound for {}", ev_label))
                                .action(gtk4::FileChooserAction::Open)
                                .build();
                            let filter = gtk4::FileFilter::new();
                            filter.set_name(Some("Audio Files (WAV, OGG, FLAC, MP3, OPUS)"));
                            for pat in &[
                                "*.wav", "*.ogg", "*.oga", "*.flac", "*.mp3", "*.opus", "*.aiff",
                                "*.m4a",
                            ] {
                                filter.add_pattern(pat);
                            }
                            dialog.add_filter(&filter);

                            let sk_in = sk_i.clone();
                            let cb_in = cb_i.clone();
                            let rt_in = rt_i.clone();
                            let ds_clear = ds.clone();
                            dialog.connect_response(move |d, res| {
                                if res == gtk4::ResponseType::Accept {
                                    if let Some(src_p) = d.file().and_then(|f| f.path()) {
                                        let base_d = crate::config::style_dir(&sk_in);
                                        let dest_dir = crate::config::style_sounds_dir(&sk_in);
                                        let _ = fs::create_dir_all(&dest_dir);
                                        if let Some(fname) = src_p.file_name() {
                                            let dest_path = dest_dir.join(fname);
                                            if src_p != dest_path {
                                                let _ = fs::copy(&src_p, &dest_path);
                                            }
                                            let rel_val = dest_path
                                                .strip_prefix(&base_d)
                                                .map(|r| r.to_string_lossy().to_string())
                                                .unwrap_or_else(|_| {
                                                    format!(
                                                        "assets/sounds/{}",
                                                        fname.to_string_lossy()
                                                    )
                                                });
                                            let _ = crate::sounds::save_sound_binding(
                                                &sk_in,
                                                ev,
                                                Some(&rel_val),
                                            );
                                            crate::sounds::preview_sound_file(&dest_path);
                                            render_styling_page(&cb_in, &rt_in);
                                        }
                                    }
                                }
                                *ds_clear.borrow_mut() = None;
                            });
                            *ds.borrow_mut() = Some(dialog.clone());
                            dialog.show();
                        });
                    }
                    menu.append(&import_btn);

                    pop.set_child(Some(&menu));
                    pop.popup();
                });
            }

            row_wrap.append(&ev_lbl);
            row_wrap.append(&pick_btn);
            row_wrap.append(&preview_btn);
            bind_card.append(&row_wrap);
        }

        container.append(&bind_card);
    }

    if let Some((sw, v)) = saved_scroll {
        if v > 0.0 {
            glib::idle_add_local_once(move || {
                let adj = sw.vadjustment();
                adj.set_value(v.min((adj.upper() - adj.page_size()).max(0.0)));
            });
        }
    }
}

fn make_shader_starter_button(
    label: &str,
    tooltip: &str,
    style_key: &str,
    filename: &'static str,
    template: &'static str,
    container: &Box,
    reload_theme: &Rc<dyn Fn()>,
) -> Button {
    let btn = Button::builder()
        .label(label)
        .css_classes(vec!["fav-item-btn".to_string()])
        .tooltip_text(tooltip)
        .build();
    let sk = style_key.to_string();
    let c_box = container.clone();
    let rel_t = reload_theme.clone();
    btn.connect_clicked(move |_| {
        let p = crate::config::ensure_starter_shader_file(&sk, filename, template);
        crate::shaders::force_reload();
        let _ = Command::new("xdg-open").arg(&p).spawn();
        render_styling_page(&c_box, &rel_t);
    });
    btn
}

fn append_shader_card(
    container: &Box,
    cfg: &crate::config::AppConfig,
    styles: &[crate::config::StylePackageInfo],
    reload_theme: &Rc<dyn Fn()>,
) {
    container.append(
        &Label::builder()
            .label("STYLE SHADERS & COLOR GRADING")
            .halign(Align::Start)
            .css_classes(vec!["fav-group-header".to_string()])
            .margin_top(6)
            .build(),
    );

    let shader_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    let top_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .build();
    let enable_lbl = Label::builder()
        .label("Enable Style Shaders")
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(vec!["plan-body".to_string()])
        .build();
    let enable_switch = gtk4::Switch::builder()
        .active(cfg.shaders_enabled)
        .valign(Align::Center)
        .tooltip_text("Enable optional GLSL backdrop/overlay shaders (0 GPU surfaces when unused)")
        .build();
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        enable_switch.connect_active_notify(move |sw| {
            let on = sw.is_active();
            crate::config::update(|c| c.shaders_enabled = on);
            crate::shaders::force_reload();
            render_styling_page(&c_box, &rel_t);
        });
    }

    let unlink_btn = Button::builder()
        .label(if cfg.shader_unlinked {
            "󰌸 Unlinked"
        } else {
            "󰌷 Linked to Style"
        })
        .css_classes(if cfg.shader_unlinked {
            vec!["plan-fmt-btn".to_string()]
        } else {
            vec!["plan-fmt-btn".to_string(), "active".to_string()]
        })
        .tooltip_text(if cfg.shader_unlinked {
            "Shaders use an independent style folder. Click to re-link to the active CSS style."
        } else {
            "Shaders follow the active CSS style's shaders/ folder. Click to unlink and mix freely."
        })
        .build();
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        unlink_btn.connect_clicked(move |_| {
            crate::config::update(|c| {
                c.shader_unlinked = !c.shader_unlinked;
                if c.shader_unlinked && c.shader_style.trim().is_empty() {
                    c.shader_style = c.button_style.clone();
                }
            });
            crate::shaders::force_reload();
            render_styling_page(&c_box, &rel_t);
        });
    }
    top_row.append(&enable_lbl);
    top_row.append(&enable_switch);
    top_row.append(&unlink_btn);
    shader_card.append(&top_row);

    // FPS cap selector + live FPS/Hz telemetry (stacked vertically so it fits 400px cleanly)
    let fps_hdr = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    fps_hdr.append(
        &Label::builder()
            .label("Shader FPS Cap")
            .halign(Align::Start)
            .hexpand(true)
            .css_classes(vec!["plan-body".to_string()])
            .build(),
    );
    let format_perf = |st: crate::shaders::ShaderPerfStats| -> String {
        if !st.has_active_gl {
            "0 GPU surfaces".to_string()
        } else if st.monitor_hz > 1.0 {
            format!(
                "{:.0} FPS · Clk {:.0} · Mon {:.0} Hz",
                st.render_fps.round(),
                st.clock_fps.round(),
                st.monitor_hz.round()
            )
        } else {
            format!(
                "{:.0} FPS · Clk {:.0} Hz",
                st.render_fps.round(),
                st.clock_fps.round()
            )
        }
    };
    let perf_lbl = Label::builder()
        .label(&format_perf(crate::shaders::perf_stats()))
        .halign(Align::End)
        .css_classes(vec!["fav-score-badge".to_string()])
        .tooltip_text("Live shader render FPS, GTK FrameClock Hz, and active monitor refresh rate")
        .build();
    fps_hdr.append(&perf_lbl);
    shader_card.append(&fps_hdr);

    {
        let perf_weak = perf_lbl.downgrade();
        glib::timeout_add_local(Duration::from_millis(500), move || {
            let Some(lbl) = perf_weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if lbl.is_mapped() {
                lbl.set_label(&format_perf(crate::shaders::perf_stats()));
            }
            glib::ControlFlow::Continue
        });
    }

    let fps_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .homogeneous(true)
        .build();
    let cur_fps = cfg.shader_fps_cap.trim().to_ascii_lowercase();
    for &(fps_key, fps_lbl) in &[
        ("30", "30 FPS"),
        ("60", "60 FPS"),
        ("monitor", "Monitor Refresh"),
    ] {
        let sel = cur_fps == fps_key || (fps_key == "60" && cur_fps != "30" && cur_fps != "monitor");
        let b = Button::builder()
            .label(if sel {
                format!("✓ {}", fps_lbl)
            } else {
                fps_lbl.to_string()
            })
            .css_classes(if sel {
                vec!["plan-fmt-btn".to_string(), "active".to_string()]
            } else {
                vec!["plan-fmt-btn".to_string()]
            })
            .build();
        let fk = fps_key.to_string();
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        b.connect_clicked(move |_| {
            crate::config::update(|c| c.shader_fps_cap = fk.clone());
            crate::shaders::set_fps_cap(&fk);
            render_styling_page(&c_box, &rel_t);
        });
        fps_row.append(&b);
    }
    shader_card.append(&fps_row);

    let active_shader_key = crate::shaders::active_shader_style_key(cfg);
    shader_card.append(
        &Label::builder()
            .label(&crate::shaders::active_summary(cfg))
            .halign(Align::Start)
            .wrap(true)
            .xalign(0.0)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );

    if cfg.shader_unlinked {
        shader_card.append(
            &Label::builder()
                .label("INDEPENDENT SHADER PACK")
                .halign(Align::Start)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
        let sh_flow = FlowBox::builder()
            .selection_mode(SelectionMode::None)
            .homogeneous(true)
            .min_children_per_line(2)
            .max_children_per_line(3)
            .column_spacing(6)
            .row_spacing(6)
            .build();

        let is_none = active_shader_key.is_none() && cfg.shaders_enabled;
        let none_btn = Button::builder()
            .label(if is_none { "✓ None" } else { "None" })
            .css_classes(if is_none {
                vec!["plan-fmt-btn".to_string(), "active".to_string()]
            } else {
                vec!["plan-fmt-btn".to_string()]
            })
            .hexpand(true)
            .build();
        {
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            none_btn.connect_clicked(move |_| {
                crate::config::update(|c| c.shader_style = "none".to_string());
                crate::shaders::force_reload();
                render_styling_page(&c_box, &rel_t);
            });
        }
        sh_flow.insert(&none_btn, -1);

        for style in styles {
            let is_sel = active_shader_key.as_deref() == Some(style.key.as_str());
            let base = if style.shader_count > 0 {
                format!("{} ({})", style.name, style.shader_count)
            } else {
                style.name.clone()
            };
            let lbl = if is_sel {
                format!("✓ {}", base)
            } else {
                base
            };
            let b = Button::builder()
                .label(&lbl)
                .css_classes(if is_sel {
                    vec!["plan-fmt-btn".to_string(), "active".to_string()]
                } else {
                    vec!["plan-fmt-btn".to_string()]
                })
                .hexpand(true)
                .build();
            let k_str = style.key.clone();
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            b.connect_clicked(move |_| {
                crate::config::update(|c| c.shader_style = k_str.clone());
                crate::shaders::force_reload();
                render_styling_page(&c_box, &rel_t);
            });
            sh_flow.insert(&b, -1);
        }
        shader_card.append(&sh_flow);
    }

    let diag = crate::shaders::diagnostics();
    for err in [
        diag.backdrop_error,
        diag.overlay_error,
        diag.post_error,
        diag.grade_error,
    ]
    .into_iter()
    .flatten()
    {
        shader_card.append(
            &Label::builder()
                .label(&format!("Shader Error: {}", err))
                .halign(Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
    }

    let edit_target_key = active_shader_key
        .as_deref()
        .unwrap_or(cfg.button_style.as_str());
    let file_flow = FlowBox::builder()
        .selection_mode(SelectionMode::None)
        .homogeneous(true)
        .min_children_per_line(2)
        .max_children_per_line(2)
        .column_spacing(6)
        .row_spacing(6)
        .build();
    let open_sh_dir = Button::builder()
        .label("Open shaders/")
        .css_classes(vec!["fav-item-btn".to_string()])
        .hexpand(true)
        .build();
    {
        let sk = edit_target_key.to_string();
        open_sh_dir.connect_clicked(move |_| {
            let d = crate::config::ensure_style_shaders_dir(&sk);
            let _ = Command::new("xdg-open").arg(&d).spawn();
        });
    }
    file_flow.insert(&open_sh_dir, -1);
    file_flow.insert(
        &make_shader_starter_button(
            "backdrop.frag",
            "Create or edit shaders/backdrop.frag",
            edit_target_key,
            "backdrop.frag",
            crate::shaders::STARTER_BACKDROP_FRAG,
            container,
            reload_theme,
        ),
        -1,
    );
    file_flow.insert(
        &make_shader_starter_button(
            "overlay.frag",
            "Create or edit shaders/overlay.frag",
            edit_target_key,
            "overlay.frag",
            crate::shaders::STARTER_OVERLAY_FRAG,
            container,
            reload_theme,
        ),
        -1,
    );
    file_flow.insert(
        &make_shader_starter_button(
            "post.frag",
            "Create or edit shaders/post.frag (full-UI post-processing pass)",
            edit_target_key,
            "post.frag",
            crate::shaders::STARTER_POST_FRAG,
            container,
            reload_theme,
        ),
        -1,
    );
    shader_card.append(&file_flow);

    // Strictly opt-in Full-UI GLSL Post-Processing section
    let post_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .build();
    post_row.append(
        &Label::builder()
            .label("Full-UI Post-Processing (Opt-in)")
            .halign(Align::Start)
            .hexpand(true)
            .css_classes(vec!["plan-body".to_string()])
            .build(),
    );
    let post_switch = gtk4::Switch::builder()
        .active(cfg.post_process_enabled)
        .valign(Align::Center)
        .tooltip_text("Opt-in offscreen GLSL pass (CRT barrel, chromatic, bloom, glitch, or style post.frag)")
        .build();
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        post_switch.connect_active_notify(move |sw| {
            let on = sw.is_active();
            crate::config::update(|c| c.post_process_enabled = on);
            crate::shaders::force_reload();
            render_styling_page(&c_box, &rel_t);
        });
    }
    post_row.append(&post_switch);
    shader_card.append(&post_row);

    let post_note = if !cfg.post_process_enabled {
        "Off — native GSK retained rendering active (0 offscreen copies).".to_string()
    } else if !cfg.shaders_enabled {
        "Enable Style Shaders above to activate full-UI post-processing.".to_string()
    } else {
        "Warps & samples the rendered UI via offscreen GLSL (post.frag or preset).".to_string()
    };
    shader_card.append(
        &Label::builder()
            .label(&post_note)
            .halign(Align::Start)
            .wrap(true)
            .xalign(0.0)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );

    if cfg.post_process_enabled {
        let post_flow = FlowBox::builder()
            .selection_mode(SelectionMode::None)
            .homogeneous(true)
            .min_children_per_line(3)
            .max_children_per_line(3)
            .column_spacing(6)
            .row_spacing(6)
            .build();
        let cur_post = cfg.post_process_preset.trim().to_ascii_lowercase();
        for &(pkey, plabel) in crate::shaders::POST_PROCESS_PRESETS {
            let sel = cur_post == pkey || (pkey == "style" && cur_post.is_empty());
            let b = Button::builder()
                .label(if sel {
                    format!("✓ {}", plabel)
                } else {
                    plabel.to_string()
                })
                .css_classes(if sel {
                    vec!["plan-fmt-btn".to_string(), "active".to_string()]
                } else {
                    vec!["plan-fmt-btn".to_string()]
                })
                .hexpand(true)
                .build();
            let pk = pkey.to_string();
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            b.connect_clicked(move |_| {
                crate::config::update(|c| c.post_process_preset = pk.clone());
                crate::shaders::force_reload();
                render_styling_page(&c_box, &rel_t);
            });
            post_flow.insert(&b, -1);
        }
        shader_card.append(&post_flow);
    }

    // Lightweight GSK Color-Grading section
    let grade_hdr = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    grade_hdr.append(
        &Label::builder()
            .label("GSK COLOR GRADING (VULKAN — ZERO GL)")
            .halign(Align::Start)
            .hexpand(true)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );
    grade_hdr.append(&make_shader_starter_button(
        "Edit grade.conf",
        "Create or edit shaders/grade.conf for Style Default grading",
        edit_target_key,
        "grade.conf",
        crate::shaders::STARTER_GRADE_CONF,
        container,
        reload_theme,
    ));
    shader_card.append(&grade_hdr);

    let grade_flow = FlowBox::builder()
        .selection_mode(SelectionMode::None)
        .homogeneous(true)
        .min_children_per_line(3)
        .max_children_per_line(3)
        .column_spacing(6)
        .row_spacing(6)
        .build();
    let cur_grade = cfg.color_grade_preset.trim().to_ascii_lowercase();
    for &(gkey, glabel) in crate::shaders::COLOR_GRADE_PRESETS {
        let sel = cur_grade == gkey || (gkey == "style" && cur_grade.is_empty());
        let b = Button::builder()
            .label(if sel {
                format!("✓ {}", glabel)
            } else {
                glabel.to_string()
            })
            .css_classes(if sel {
                vec!["plan-fmt-btn".to_string(), "active".to_string()]
            } else {
                vec!["plan-fmt-btn".to_string()]
            })
            .hexpand(true)
            .build();
        let gk = gkey.to_string();
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        b.connect_clicked(move |_| {
            crate::config::update(|c| c.color_grade_preset = gk.clone());
            crate::shaders::force_reload();
            render_styling_page(&c_box, &rel_t);
        });
        grade_flow.insert(&b, -1);
    }
    shader_card.append(&grade_flow);

    container.append(&shader_card);
}
