use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Box, Button, CheckButton, DrawingArea, Entry, FlowBox, Label, Orientation, PolicyType,
    Scale, ScrolledWindow, SelectionMode,
};
use std::cell::{Cell, RefCell};
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;

use super::{attach_apply_on_release, clear_box, SYSTEM_OPEN_SECTION_CB};

thread_local! {
    static SETTINGS_OPEN_SECTIONS: RefCell<std::collections::HashSet<String>> = RefCell::new({
        let mut s = std::collections::HashSet::new();
        s.insert("buttons".to_string());
        s.insert("power".to_string());
        s
    });
    static SETTINGS_FILTER_QUERY: RefCell<String> = const { RefCell::new(String::new()) };
    static SETTINGS_SECTIONS_REG: RefCell<Vec<(Button, Box, Label, &'static str, String)>> =
        const { RefCell::new(Vec::new()) };
}

pub(super) fn clear_sections_reg() {
    SETTINGS_SECTIONS_REG.with(|reg| reg.borrow_mut().clear());
}

pub(super) fn collect_widget_keywords(w: &gtk4::Widget, out: &mut String) {
    if let Some(lbl) = w.downcast_ref::<Label>() {
        out.push(' ');
        out.push_str(&lbl.text().to_lowercase());
    } else if let Some(btn) = w.downcast_ref::<Button>() {
        if let Some(lbl) = btn.label() {
            out.push(' ');
            out.push_str(&lbl.to_lowercase());
        }
    } else if let Some(ent) = w.downcast_ref::<Entry>() {
        if let Some(ph) = ent.placeholder_text() {
            out.push(' ');
            out.push_str(&ph.to_lowercase());
        }
    }
    let mut c = w.first_child();
    while let Some(child) = c {
        let next = child.next_sibling();
        collect_widget_keywords(&child, out);
        c = next;
    }
}

pub(super) fn apply_settings_filter_query(raw_q: &str) {
    let q = raw_q.trim().to_lowercase();
    SETTINGS_SECTIONS_REG.with(|reg| {
        for (hdr_btn, body, chev_lbl, key, keywords) in reg.borrow().iter() {
            if q.is_empty() {
                let open = is_settings_section_open(key);
                hdr_btn.set_visible(true);
                body.set_visible(open);
                chev_lbl.set_label(if open { "▾" } else { "▸" });
            } else {
                let matched = keywords.contains(&q);
                hdr_btn.set_visible(matched);
                body.set_visible(matched);
                chev_lbl.set_label(if matched { "▾" } else { "▸" });
            }
        }
    });
}

pub(super) fn is_settings_section_open(key: &str) -> bool {
    SETTINGS_OPEN_SECTIONS.with(|s| s.borrow().contains(key))
}

pub(super) fn toggle_settings_section(key: &str) -> bool {
    SETTINGS_OPEN_SECTIONS.with(|s| {
        let mut set = s.borrow_mut();
        if set.contains(key) {
            set.remove(key);
            false
        } else {
            set.insert(key.to_string());
            true
        }
    })
}

pub(super) fn append_collapsible_section(
    container: &Box,
    key: &'static str,
    title: &str,
    summary: &str,
    body: &Box,
) {
    let open = is_settings_section_open(key);
    body.set_visible(open);

    let hdr_btn = Button::builder()
        .css_classes(vec!["fav-item-btn".to_string()])
        .hexpand(true)
        .margin_top(4)
        .build();
    let hdr_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let chev_lbl = Label::builder()
        .label(if open { "▾" } else { "▸" })
        .css_classes(vec!["fav-score-badge".to_string()])
        .width_request(12)
        .build();
    let title_lbl = Label::builder()
        .label(title)
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(vec!["fav-group-header".to_string()])
        .build();
    let sum_lbl = Label::builder()
        .label(summary)
        .halign(Align::End)
        .css_classes(vec!["plan-subnote".to_string()])
        .build();
    hdr_row.append(&chev_lbl);
    hdr_row.append(&title_lbl);
    hdr_row.append(&sum_lbl);
    hdr_btn.set_child(Some(&hdr_row));

    let body_c = body.clone();
    let chev_c = chev_lbl.clone();
    hdr_btn.connect_clicked(move |_| {
        let next = toggle_settings_section(key);
        body_c.set_visible(next);
        chev_c.set_label(if next { "▾" } else { "▸" });
    });

    container.append(&hdr_btn);
    container.append(body);

    let mut kw = format!(
        "{} {} {}",
        key,
        title.to_lowercase(),
        summary.to_lowercase()
    );
    collect_widget_keywords(body.upcast_ref(), &mut kw);
    SETTINGS_SECTIONS_REG.with(|reg| {
        reg.borrow_mut()
            .push((hdr_btn, body.clone(), chev_lbl, key, kw));
    });
}

/// Attaches a bulletproof apply-on-release trigger to a `gtk4::Scale`.
/// Uses `EventControllerLegacy` in Capture phase so it observes raw `ButtonPress` /
/// `ButtonRelease` without ever fighting `GtkScale`'s internal gesture claiming.

pub(super) fn render_settings_page(
    container: &Box,
    reload_theme: &Rc<dyn Fn()>,
    apply_tabs: &Rc<dyn Fn()>,
) {
    // Preserve scroll position across Settings rebuilds
    let saved_scroll = container
        .ancestor(ScrolledWindow::static_type())
        .and_then(|w| w.downcast::<ScrolledWindow>().ok())
        .map(|sw| {
            let v = sw.vadjustment().value();
            (sw, v)
        });

    clear_box(container);
    SETTINGS_SECTIONS_REG.with(|reg| reg.borrow_mut().clear());
    let cfg = crate::config::get();

    // Live Settings Filter Bar (filters & auto-expands matching sections in-place)
    let saved_q = SETTINGS_FILTER_QUERY.with(|q| q.borrow().clone());
    let filter_entry = gtk4::SearchEntry::builder()
        .placeholder_text("Filter settings (blur, font, folder, power, paths)...")
        .text(&saved_q)
        .css_classes(vec!["fav-search".to_string()])
        .build();
    filter_entry.connect_search_changed(|entry| {
        let txt = entry.text().to_string();
        SETTINGS_FILTER_QUERY.with(|q| *q.borrow_mut() = txt.clone());
        apply_settings_filter_query(&txt);
    });
    container.append(&filter_entry);

    // Debounced disk flush so dragging sliders NEVER spams SSD writes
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

    // Helper for segmented choice rows
    let make_choice_group = |parent: &Box,
                             label_txt: &str,
                             options: &[(&str, &str)],
                             current: &str,
                             on_pick: Rc<dyn Fn(String)>| {
        if !label_txt.is_empty() {
            let lbl = Label::builder()
                .label(label_txt)
                .halign(Align::Start)
                .css_classes(vec!["plan-subnote".to_string()])
                .build();
            parent.append(&lbl);
        }

        let flow = FlowBox::builder()
            .selection_mode(SelectionMode::None)
            .column_spacing(5)
            .row_spacing(5)
            .max_children_per_line(4)
            .build();

        for &(val, title) in options {
            let active = current == val;
            let btn = Button::builder()
                .label(title)
                .css_classes(if active {
                    vec!["plan-fmt-btn".to_string(), "active".to_string()]
                } else {
                    vec!["plan-fmt-btn".to_string()]
                })
                .build();
            let v_str = val.to_string();
            let cb = on_pick.clone();
            btn.connect_clicked(move |_| cb(v_str.clone()));
            flow.insert(&btn, -1);
        }
        parent.append(&flow);
    };

    let append_toggle = |parent: &Box, label: &str, initial: bool, on_change: Rc<dyn Fn(bool)>| {
        let row = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .build();
        let check = CheckButton::with_label(label);
        check.set_active(initial);
        check.set_hexpand(true);
        check.set_halign(Align::Start);
        check.connect_toggled(move |check| on_change(check.is_active()));
        row.append(&check);
        parent.append(&row);
    };

    // Helper: create a titled slider card row
    let make_slider_row = |title: &str,
                           min: f64,
                           max: f64,
                           step: f64,
                           initial: f64,
                           val_text: String|
     -> (Box, Scale, Label) {
        let wrap = Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(3)
            .build();
        let hdr = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(6)
            .build();
        let title_lbl = Label::builder()
            .label(title)
            .halign(Align::Start)
            .hexpand(true)
            .css_classes(vec!["plan-body".to_string()])
            .build();
        let val_lbl = Label::builder()
            .label(&val_text)
            .halign(Align::End)
            .css_classes(vec!["fav-score-badge".to_string()])
            .build();
        hdr.append(&title_lbl);
        hdr.append(&val_lbl);

        let scale = Scale::with_range(Orientation::Horizontal, min, max, step);
        scale.set_draw_value(false);
        scale.set_hexpand(true);
        scale.set_value(initial.clamp(min, max));
        scale.set_css_classes(&["music-seek"]);
        super::disable_scale_scroll(&scale);

        wrap.append(&hdr);
        wrap.append(&scale);
        (wrap, scale, val_lbl)
    };

    // ------------------------------------------
    // 1. CONFIG FILE BAR
    // ------------------------------------------
    let cfg_path_str = crate::config::config_path().to_string_lossy().to_string();
    let cfg_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();
    let cfg_path_lbl = Label::builder()
        .label(&cfg_path_str)
        .halign(Align::Start)
        .ellipsize(gtk4::pango::EllipsizeMode::Middle)
        .css_classes(vec!["plan-subnote".to_string()])
        .tooltip_text(&cfg_path_str)
        .build();
    let cfg_btn_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .homogeneous(true)
        .build();
    let open_cfg_btn = Button::builder()
        .label("Open config.json")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .build();
    {
        let p = cfg_path_str.clone();
        open_cfg_btn.connect_clicked(move |_| {
            let _ = Command::new("xdg-open").arg(&p).spawn();
        });
    }
    let reload_cfg_btn = Button::builder()
        .label("Reload File")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .build();
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        reload_cfg_btn.connect_clicked(move |_| {
            let fresh = crate::config::reload_from_disk();
            crate::config::apply_hyprland_settings(&fresh.hyprland);
            rel_t();
            app_t();
            render_settings_page(&c_box, &rel_t, &app_t);
        });
    }
    cfg_btn_row.append(&open_cfg_btn);
    cfg_btn_row.append(&reload_cfg_btn);
    cfg_card.append(&cfg_path_lbl);
    cfg_card.append(&cfg_btn_row);
    container.append(&cfg_card);

    // ------------------------------------------
    // 1b. STYLING SHORTCUT (Moved to System -> Styling)
    // ------------------------------------------
    let css_themes = crate::config::list_styles();
    let cur_style_name = css_themes
        .iter()
        .find(|s| s.key == cfg.button_style)
        .map(|s| s.name.clone())
        .unwrap_or_else(|| cfg.button_style.clone());
    let sound_sum = if !cfg.sounds_enabled {
        "Sounds OFF".to_string()
    } else if let Some(sk) = crate::sounds::active_sound_style_key(&cfg) {
        let link_tag = if cfg.sound_unlinked {
            "Unlinked"
        } else {
            "Linked"
        };
        format!(
            "{} ({}) · {}%",
            sk,
            link_tag,
            (cfg.sound_volume * 100.0).round() as i32
        )
    } else {
        "Silent".to_string()
    };

    let styling_jump_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();
    styling_jump_card.append(
        &Label::builder()
            .label(&format!(
                "CSS style packages, image assets, sound volume, and event-bound UI sounds live under System → Styling.\nActive style: {}  ·  Audio: {}",
                cur_style_name, sound_sum
            ))
            .halign(Align::Start)
            .wrap(true)
            .xalign(0.0)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );
    let open_styling_btn = Button::builder()
        .label("Open Styling (CSS & Sounds) →")
        .css_classes(vec!["primary-btn".to_string()])
        .build();
    open_styling_btn.connect_clicked(|_| {
        SYSTEM_OPEN_SECTION_CB.with(|slot| {
            if let Some(ref cb) = *slot.borrow() {
                cb("styling");
            }
        });
    });
    styling_jump_card.append(&open_styling_btn);
    append_collapsible_section(
        container,
        "buttons",
        "STYLING & SOUNDS",
        &cur_style_name,
        &styling_jump_card,
    );

    // ------------------------------------------
    // 1b2. FONT SELECTOR (COLLAPSIBLE, LIVE)
    // ------------------------------------------
    let font_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    let init_fscale_pct = (cfg.font_scale.clamp(0.75, 1.35) * 100.0).round();
    let (fscale_row, fscale_slider, fscale_lbl) = make_slider_row(
        "Font Scale (applies on release)",
        75.0,
        135.0,
        1.0,
        init_fscale_pct,
        format!("{}%", init_fscale_pct as i32),
    );
    let pending_fscale = Rc::new(Cell::new(init_fscale_pct));
    {
        let lbl = fscale_lbl.clone();
        let pf = pending_fscale.clone();
        fscale_slider.connect_value_changed(move |sc| {
            let pct = sc.value().round().clamp(75.0, 135.0);
            pf.set(pct);
            lbl.set_label(&format!("{}%", pct as i32));
        });
    }
    let commit_fscale: Rc<dyn Fn()> = {
        let pf = pending_fscale.clone();
        let rel_t = reload_theme.clone();
        let flush = schedule_flush.clone();
        Rc::new(move || {
            let pct = pf.get();
            crate::config::update_in_memory(|c| {
                c.font_scale = pct / 100.0;
            });
            rel_t();
            flush();
        })
    };
    attach_apply_on_release(&fscale_slider, commit_fscale);
    font_card.append(&fscale_row);

    let font_top_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let font_search = Entry::builder()
        .placeholder_text("Filter installed fonts...")
        .css_classes(vec!["fav-search".to_string()])
        .hexpand(true)
        .build();
    let font_reset_btn = Button::builder()
        .label("Default")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Reset to bundled Josefin Sans at 100%")
        .build();
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        font_reset_btn.connect_clicked(move |_| {
            crate::config::update(|c| {
                c.ui_font = "Josefin Sans".to_string();
                c.font_scale = 1.0;
            });
            rel_t();
            render_settings_page(&c_box, &rel_t, &app_t);
        });
    }
    font_top_row.append(&font_search);
    font_top_row.append(&font_reset_btn);
    font_card.append(&font_top_row);

    let font_scroll = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .min_content_height(145)
        .max_content_height(145)
        .build();
    let font_list_box = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(3)
        .build();
    font_scroll.set_child(Some(&font_list_box));
    crate::module_api::attach_viewport_culler(&font_scroll, &font_list_box);
    font_card.append(&font_scroll);

    let all_fonts = Rc::new(crate::config::list_installed_fonts());
    let populate_fonts: Rc<dyn Fn(&str)> = {
        let flb = font_list_box.clone();
        let af = all_fonts.clone();
        let cur_font = cfg.ui_font.clone();
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        Rc::new(move |q: &str| {
            clear_box(&flb);
            let ql = q.trim().to_lowercase();
            let mut count = 0usize;
            for fam in af.iter() {
                if !ql.is_empty() && !fam.to_lowercase().contains(&ql) {
                    continue;
                }
                let is_cur = fam.eq_ignore_ascii_case(&cur_font);
                let title = if fam == "Josefin Sans" {
                    "Josefin Sans (Bundled)".to_string()
                } else {
                    fam.clone()
                };
                let lbl = Label::builder()
                    .halign(Align::Start)
                    .hexpand(true)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .build();
                lbl.set_markup(&format!(
                    "<span font_family=\"{}\">{}</span>",
                    glib::markup_escape_text(fam),
                    glib::markup_escape_text(&title)
                ));
                let b = Button::builder()
                    .child(&lbl)
                    .css_classes(if is_cur {
                        vec!["plan-fmt-btn".to_string(), "active".to_string()]
                    } else {
                        vec!["fav-item-btn".to_string()]
                    })
                    .hexpand(true)
                    .build();
                let fam_s = fam.clone();
                let cb = c_box.clone();
                let rt = rel_t.clone();
                let at = app_t.clone();
                b.connect_clicked(move |_| {
                    crate::config::update(|c| c.ui_font = fam_s.clone());
                    rt();
                    render_settings_page(&cb, &rt, &at);
                });
                flb.append(&b);
                count += 1;
                if count >= 40 {
                    break;
                }
            }
            if count == 0 {
                flb.append(
                    &Label::builder()
                        .label("No matching fonts")
                        .css_classes(vec!["plan-subnote".to_string()])
                        .margin_top(12)
                        .build(),
                );
            }
        })
    };
    populate_fonts("");
    {
        let pf = populate_fonts.clone();
        font_search.connect_changed(move |e| pf(&e.text()));
    }

    append_collapsible_section(
        container,
        "font",
        "UI FONT",
        &format!("{} · {}%", cfg.ui_font, init_fscale_pct as i32),
        &font_card,
    );

    // ------------------------------------------
    // 1c. MODULAR POWER BUTTONS (COLLAPSIBLE, LIVE)
    // ------------------------------------------
    let pwr_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    let pwr_count = cfg.power.count.clamp(1, 3);
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        make_choice_group(
            &pwr_card,
            "Number of Sidebar Power Buttons",
            &[("1", "1 Button"), ("2", "2 Buttons"), ("3", "3 Buttons")],
            &pwr_count.to_string(),
            Rc::new(move |val| {
                let n = val.parse::<usize>().unwrap_or(2).clamp(1, 3);
                crate::config::update(|c| c.power.count = n);
                app_t();
                render_settings_page(&c_box, &rel_t, &app_t);
            }),
        );
    }

    let slot_opts: &[(&str, &str)] = &[
        ("shutdown", " Shutdown"),
        ("reboot", "󰜉 Reboot"),
        ("logout", "󰍃 Log Out"),
        ("suspend", "󰤄 Suspend"),
        ("lock", "󰌾 Lock"),
        ("menu", " ▾ Dropdown"),
    ];

    let mut has_menu_slot = false;
    for slot_idx in 0..pwr_count {
        if cfg.power.slots[slot_idx] == "menu" {
            has_menu_slot = true;
        }
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        make_choice_group(
            &pwr_card,
            &format!("Button {} Action", slot_idx + 1),
            slot_opts,
            &cfg.power.slots[slot_idx],
            Rc::new(move |val| {
                crate::config::update(|c| c.power.slots[slot_idx] = val);
                app_t();
                render_settings_page(&c_box, &rel_t, &app_t);
            }),
        );
    }

    if has_menu_slot {
        let menu_lbl = Label::builder()
            .label("Dropdown Menu Actions")
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .margin_top(2)
            .build();
        pwr_card.append(&menu_lbl);

        let menu_flow = FlowBox::builder()
            .selection_mode(SelectionMode::None)
            .column_spacing(5)
            .row_spacing(5)
            .max_children_per_line(3)
            .build();

        let menu_defs: &[(&str, &str, bool)] = &[
            ("shutdown", " Shutdown", cfg.power.menu_shutdown),
            ("reboot", "󰜉 Reboot", cfg.power.menu_reboot),
            ("logout", "󰍃 Log Out", cfg.power.menu_logout),
            ("suspend", "󰤄 Suspend", cfg.power.menu_suspend),
            ("lock", "󰌾 Lock", cfg.power.menu_lock),
        ];

        for &(mkey, mtitle, initial) in menu_defs {
            let on = Rc::new(Cell::new(initial));
            let b = Button::builder()
                .label(mtitle)
                .css_classes(if initial {
                    vec!["plan-fmt-btn".to_string(), "active".to_string()]
                } else {
                    vec!["plan-fmt-btn".to_string()]
                })
                .build();
            let on_c = on.clone();
            let app_t = apply_tabs.clone();
            b.connect_clicked(move |btn| {
                let next = !on_c.get();
                on_c.set(next);
                if next {
                    btn.add_css_class("active");
                } else {
                    btn.remove_css_class("active");
                }
                crate::config::update(|c| match mkey {
                    "shutdown" => c.power.menu_shutdown = next,
                    "reboot" => c.power.menu_reboot = next,
                    "logout" => c.power.menu_logout = next,
                    "suspend" => c.power.menu_suspend = next,
                    "lock" => c.power.menu_lock = next,
                    _ => {}
                });
                app_t();
            });
            menu_flow.insert(&b, -1);
        }
        pwr_card.append(&menu_flow);
    }

    // Optional custom lock command
    let lock_cmd_lbl = Label::builder()
        .label("Lock Command (blank = auto hyprlock / swaylock)")
        .halign(Align::Start)
        .css_classes(vec!["plan-subnote".to_string()])
        .margin_top(2)
        .build();
    let lock_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let lock_e = Entry::builder()
        .text(&cfg.power.lock_cmd)
        .placeholder_text("Auto-detect...")
        .css_classes(vec!["fav-search".to_string()])
        .hexpand(true)
        .build();
    let lock_save = Button::builder()
        .label("Save")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .build();
    {
        let le = lock_e.clone();
        lock_save.connect_clicked(move |b| {
            crate::config::update(|c| c.power.lock_cmd = le.text().trim().to_string());
            b.set_label("Saved!");
            let br = b.clone();
            glib::timeout_add_local_once(Duration::from_millis(1000), move || {
                br.set_label("Save");
            });
        });
    }
    lock_row.append(&lock_e);
    lock_row.append(&lock_save);
    pwr_card.append(&lock_cmd_lbl);
    pwr_card.append(&lock_row);

    append_collapsible_section(
        container,
        "power",
        "POWER BUTTONS",
        &format!("{} btn{}", pwr_count, if pwr_count == 1 { "" } else { "s" }),
        &pwr_card,
    );

    // ------------------------------------------
    // 1d. LAYOUT & BEHAVIOUR (COLLAPSIBLE, LIVE)
    // ------------------------------------------
    let active_layout = crate::layout::current_spec();
    let is_classic_layout = active_layout.is_classic_sidebar;
    let active_shell_title: Option<String> = {
        let sid = cfg.active_shell.trim();
        if sid.is_empty() {
            None
        } else {
            crate::modules_gen::all_modules()
                .into_iter()
                .find(|m| m.kind == crate::module_api::ModuleKind::Shell && m.id == sid)
                .map(|m| m.title.to_string())
        }
    };
    let trigger_visible = is_classic_layout
        || active_layout
            .blocks
            .get(&crate::layout::SlotId::Trigger)
            .map(|b| b.visible)
            .unwrap_or(true);

    let lay_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(10)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    if let Some(ref shell_title) = active_shell_title {
        lay_card.append(
            &Label::builder()
                .label(&format!(
                    "Shell override active ('{}' via @dash-kind: shell): window geometry and layout are controlled by that module. Switch back in System -> Styling or via `lily-dashboard --shell default`.",
                    shell_title
                ))
                .halign(Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
    } else if !is_classic_layout {
        lay_card.append(
            &Label::builder()
                .label(&format!(
                    "Custom layout active ('{}'): anchor edge, trigger geometry, and panel width are defined by the .layout file (switch layouts in System -> Styling).",
                    active_layout.name
                ))
                .halign(Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
    }

    // Classic-only: Side anchor (Left vs Right) & Edge trigger position/size
    if is_classic_layout {
        {
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            let app_t = apply_tabs.clone();
            make_choice_group(
                &lay_card,
                "Sidebar Anchor Edge",
                &[("left", "Left Edge"), ("right", "Right Edge")],
                &cfg.layout.side,
                Rc::new(move |val| {
                    crate::config::update(|c| c.layout.side = val);
                    rel_t();
                    app_t();
                    render_settings_page(&c_box, &rel_t, &app_t);
                }),
            );
        }

        {
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            let app_t = apply_tabs.clone();
            make_choice_group(
                &lay_card,
                "Edge Trigger Position",
                &[("top", "Top"), ("center", "Center"), ("bottom", "Bottom")],
                &cfg.layout.trigger_align,
                Rc::new(move |val| {
                    crate::config::update(|c| c.layout.trigger_align = val);
                    app_t();
                    render_settings_page(&c_box, &rel_t, &app_t);
                }),
            );
        }
        {
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            let app_t = apply_tabs.clone();
            make_choice_group(
                &lay_card,
                "Edge Trigger Size",
                &[("small", "Small"), ("medium", "Medium"), ("large", "Large")],
                &cfg.layout.trigger_size,
                Rc::new(move |val| {
                    crate::config::update(|c| c.layout.trigger_size = val);
                    rel_t();
                    app_t();
                    render_settings_page(&c_box, &rel_t, &app_t);
                }),
            );
        }
    }

    if trigger_visible {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        make_choice_group(
            &lay_card,
            "Edge Trigger Activation",
            &[("click", "Click Only"), ("hover", "Hover to Open")],
            if cfg.layout.trigger_hover_open {
                "hover"
            } else {
                "click"
            },
            Rc::new(move |val| {
                let hov = val == "hover";
                crate::config::update(|c| c.layout.trigger_hover_open = hov);
                render_settings_page(&c_box, &rel_t, &app_t);
            }),
        );
    }

    // Monitor pinning
    {
        let monitors = crate::config::list_connected_monitors();
        let mut mon_opts: Vec<(String, String)> =
            vec![("".to_string(), "Follow Active".to_string())];
        for m in monitors {
            mon_opts.push((m.clone(), m));
        }
        let mon_lbl = Label::builder()
            .label("Monitor Pinning")
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .build();
        lay_card.append(&mon_lbl);
        let mon_flow = FlowBox::builder()
            .selection_mode(SelectionMode::None)
            .column_spacing(5)
            .row_spacing(5)
            .max_children_per_line(3)
            .build();
        for (val, title) in mon_opts {
            let active = cfg.layout.pinned_monitor == val;
            let b = Button::builder()
                .label(&title)
                .css_classes(if active {
                    vec!["plan-fmt-btn".to_string(), "active".to_string()]
                } else {
                    vec!["plan-fmt-btn".to_string()]
                })
                .build();
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            let app_t = apply_tabs.clone();
            b.connect_clicked(move |_| {
                crate::config::update(|c| c.layout.pinned_monitor = val.clone());
                app_t();
                render_settings_page(&c_box, &rel_t, &app_t);
            });
            mon_flow.insert(&b, -1);
        }
        lay_card.append(&mon_flow);
    }

    // Classic-only: Panel width slider (apply-on-release!)
    if is_classic_layout {
        let init_pw = cfg.layout.panel_width.clamp(340, 560) as f64;
        let (pw_row, pw_slider, pw_lbl) = make_slider_row(
            "Panel Width (applies on release)",
            340.0,
            560.0,
            4.0,
            init_pw,
            format!("{}px", init_pw as i32),
        );
        let pending_pw = Rc::new(Cell::new(init_pw as i32));
        {
            let lbl = pw_lbl.clone();
            let ppw = pending_pw.clone();
            pw_slider.connect_value_changed(move |sc| {
                let v = sc.value().round().clamp(340.0, 560.0) as i32;
                ppw.set(v);
                lbl.set_label(&format!("{}px", v));
            });
        }
        {
            let ppw = pending_pw.clone();
            let rel_t = reload_theme.clone();
            let app_t = apply_tabs.clone();
            let flush = schedule_flush.clone();
            let commit_pw: Rc<dyn Fn()> = Rc::new(move || {
                let v = ppw.get();
                crate::config::update_in_memory(|c| c.layout.panel_width = v);
                rel_t();
                app_t();
                flush();
            });
            attach_apply_on_release(&pw_slider, commit_pw);
        }
        lay_card.append(&pw_row);
    }

    // Animation speed
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        make_choice_group(
            &lay_card,
            "Slide Animation Speed",
            &[
                ("0", "0ms Instant"),
                ("150", "150ms"),
                ("250", "250ms"),
                ("350", "350ms"),
                ("500", "500ms"),
            ],
            &cfg.layout.anim_duration_ms.to_string(),
            Rc::new(move |val| {
                let ms = val.parse::<u64>().unwrap_or(350);
                crate::config::update(|c| c.layout.anim_duration_ms = ms);
                rel_t();
                render_settings_page(&c_box, &rel_t, &app_t);
            }),
        );
    }

    // Default startup tab
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        let dyn_tab_opts: Vec<(&'static str, &'static str)> = crate::modules_gen::all_modules()
            .into_iter()
            .filter(|m| m.kind == crate::module_api::ModuleKind::Tab)
            .map(|m| (m.id, m.title))
            .collect();
        make_choice_group(
            &lay_card,
            "Default Startup Tab",
            &dyn_tab_opts,
            &cfg.layout.default_tab,
            Rc::new(move |val| {
                crate::config::update(|c| c.layout.default_tab = val);
                render_settings_page(&c_box, &rel_t, &app_t);
            }),
        );
    }

    // Chrome visibility toggles (filtered to slots present & visible in active layout)
    {
        let slot_on = |sid: crate::layout::SlotId| -> bool {
            is_classic_layout
                || active_layout
                    .blocks
                    .get(&sid)
                    .map(|b| b.visible)
                    .unwrap_or(false)
        };
        let ch = &cfg.layout.chrome;
        let chrome_defs: &[(&str, &str, bool, Option<crate::layout::SlotId>)] = &[
            ("top_bar", "Top Bar", ch.show_top_bar, Some(crate::layout::SlotId::Workspaces)),
            ("tray", "Tray", ch.show_tray, Some(crate::layout::SlotId::Tray)),
            ("status", "Status", ch.show_status_strip, Some(crate::layout::SlotId::Tray)),
            ("session", "Session", ch.show_session_row, Some(crate::layout::SlotId::PowerRow)),
            ("power", "Power", ch.show_power_row, Some(crate::layout::SlotId::PowerRow)),
            ("weather", "Weather", ch.show_weather, Some(crate::layout::SlotId::Weather)),
            ("clock", "Clock", ch.show_clock, Some(crate::layout::SlotId::Weather)),
            ("reload", "Reload", ch.show_reload_btn, Some(crate::layout::SlotId::ReloadButton)),
            ("media_popout", "Media Popout", ch.show_media_popout, None),
        ];
        let visible_chrome: Vec<_> = chrome_defs
            .iter()
            .copied()
            .filter(|&(_, _, _, sid_opt)| sid_opt.map(slot_on).unwrap_or(true))
            .collect();
        if !visible_chrome.is_empty() {
            lay_card.append(
                &Label::builder()
                    .label("Chrome Widgets (Show / Hide)")
                    .halign(Align::Start)
                    .css_classes(vec!["plan-subnote".to_string()])
                    .build(),
            );
            let ch_flow = FlowBox::builder()
                .selection_mode(SelectionMode::None)
                .column_spacing(5)
                .row_spacing(5)
                .max_children_per_line(4)
                .build();
            for (ckey, clbl, initial, _) in visible_chrome {
                let on = Rc::new(Cell::new(initial));
                let b = Button::builder()
                    .label(clbl)
                    .css_classes(if initial {
                        vec!["plan-fmt-btn".to_string(), "active".to_string()]
                    } else {
                        vec!["plan-fmt-btn".to_string()]
                    })
                    .build();
                let on_c = on.clone();
                let app_t = apply_tabs.clone();
                b.connect_clicked(move |btn| {
                    let next = !on_c.get();
                    on_c.set(next);
                    if next {
                        btn.add_css_class("active");
                    } else {
                        btn.remove_css_class("active");
                    }
                    crate::config::update(|c| match ckey {
                        "top_bar" => c.layout.chrome.show_top_bar = next,
                        "tray" => c.layout.chrome.show_tray = next,
                        "status" => c.layout.chrome.show_status_strip = next,
                        "session" => c.layout.chrome.show_session_row = next,
                        "power" => c.layout.chrome.show_power_row = next,
                        "weather" => c.layout.chrome.show_weather = next,
                        "clock" => c.layout.chrome.show_clock = next,
                        "reload" => c.layout.chrome.show_reload_btn = next,
                        "media_popout" => c.layout.chrome.show_media_popout = next,
                        _ => {}
                    });
                    app_t();
                });
                ch_flow.insert(&b, -1);
            }
            lay_card.append(&ch_flow);
        }
    }

    let layout_summary = if is_classic_layout {
        format!("{} · {}px", cfg.layout.side, cfg.layout.panel_width)
    } else {
        active_layout.name.clone()
    };
    append_collapsible_section(
        container,
        "layout",
        "LAYOUT & BEHAVIOUR",
        &layout_summary,
        &lay_card,
    );

    // ------------------------------------------
    // 1d2. SIDEBAR TABS, FOLDERS & SEPARATORS (2-PANEL DRAG & DROP EDITOR)
    // ------------------------------------------
    let tabs_ed_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    tabs_ed_card.append(
        &Label::builder()
            .label("Create collapsible folders, then drag tabs between the folder header and '└─ End Folder' to group them!")
            .halign(Align::Start)
            .wrap(true)
            .xalign(0.0)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );

    let folder_create_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let new_folder_entry = Entry::builder()
        .placeholder_text("New folder name (e.g. Tools, Storage)...")
        .hexpand(true)
        .build();
    let add_folder_btn = Button::builder()
        .label("+ Folder")
        .css_classes(vec!["primary-btn".to_string()])
        .tooltip_text("Insert a collapsible folder block into Loaded tabs")
        .build();
    {
        let nf_e = new_folder_entry.clone();
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        let add_folder_action: Rc<dyn Fn()> = Rc::new(move || {
            let raw = nf_e.text().trim().replace('\n', " ");
            crate::config::update(|c| {
                let base = if raw.is_empty() {
                    "Folder".to_string()
                } else {
                    raw.clone()
                };
                let mut candidate = base.clone();
                let mut n = 2usize;
                while c.layout.sidebar_items.iter().any(|it| {
                    it.strip_prefix("folder:")
                        .map(|f| f.trim() == candidate)
                        .unwrap_or(false)
                }) {
                    candidate = format!("{} {}", base, n);
                    n += 1;
                }
                c.layout.sidebar_items.push(format!("folder:{}", candidate));
                c.layout.sidebar_items.push("/folder".to_string());
                crate::config::sync_visible_tabs_from_sidebar(c);
            });
            app_t();
            render_settings_page(&c_box, &rel_t, &app_t);
        });
        let a1 = add_folder_action.clone();
        add_folder_btn.connect_clicked(move |_| a1());
        let a2 = add_folder_action.clone();
        new_folder_entry.connect_activate(move |_| a2());
    }
    folder_create_row.append(&new_folder_entry);
    folder_create_row.append(&add_folder_btn);
    tabs_ed_card.append(&folder_create_row);

    let tabs_ed_top = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .homogeneous(true)
        .build();
    let add_sep_btn = Button::builder()
        .label("+ Add Separator")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Insert a 1px divider line into Loaded tabs (drag it anywhere)")
        .build();
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        add_sep_btn.connect_clicked(move |_| {
            crate::config::update(|c| {
                c.layout.sidebar_items.push("---".to_string());
                crate::config::sync_visible_tabs_from_sidebar(c);
            });
            app_t();
            render_settings_page(&c_box, &rel_t, &app_t);
        });
    }
    let reset_tabs_btn = Button::builder()
        .label("Reset Default")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .build();
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        reset_tabs_btn.connect_clicked(move |_| {
            crate::config::update(|c| {
                c.layout.sidebar_items = crate::config::DEFAULT_SIDEBAR_ITEMS
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
                c.layout.collapsed_folders.clear();
                crate::config::sync_visible_tabs_from_sidebar(c);
            });
            app_t();
            render_settings_page(&c_box, &rel_t, &app_t);
        });
    }
    tabs_ed_top.append(&add_sep_btn);
    tabs_ed_top.append(&reset_tabs_btn);
    tabs_ed_card.append(&tabs_ed_top);

    let two_col = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .homogeneous(true)
        .build();

    // LEFT COLUMN: UNLOADED TABS
    let left_col = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .build();
    left_col.append(
        &Label::builder()
            .label("UNLOADED")
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );
    let unloaded_list = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(3)
        .build();
    let compiled_mods: Vec<_> = crate::modules_gen::all_modules()
        .into_iter()
        .filter(|m| m.kind == crate::module_api::ModuleKind::Tab)
        .collect();
    let mut unloaded_count = 0usize;
    for m in &compiled_mods {
        let tab_id = m.id;
        let title = m.title;
        if !cfg.layout.sidebar_items.iter().any(|x| x == tab_id) {
            unloaded_count += 1;
            let row_btn = Button::builder()
                .css_classes(vec!["plan-fmt-btn".to_string()])
                .tooltip_text("Click to load into sidebar")
                .build();
            let row_inner = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(4)
                .build();
            row_inner.append(
                &Label::builder()
                    .label(title)
                    .halign(Align::Start)
                    .hexpand(true)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .build(),
            );
            row_inner.append(
                &Label::builder()
                    .label("→")
                    .css_classes(vec!["fav-score-badge".to_string()])
                    .build(),
            );
            row_btn.set_child(Some(&row_inner));
            let id_s = tab_id.to_string();
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            let app_t = apply_tabs.clone();
            row_btn.connect_clicked(move |_| {
                crate::config::update(|c| {
                    if !c.layout.sidebar_items.iter().any(|x| x == &id_s) {
                        c.layout.sidebar_items.push(id_s.clone());
                    }
                    crate::config::sync_visible_tabs_from_sidebar(c);
                });
                app_t();
                render_settings_page(&c_box, &rel_t, &app_t);
            });
            unloaded_list.append(&row_btn);
        }
    }
    if unloaded_count == 0 {
        unloaded_list.append(
            &Label::builder()
                .label("All tabs loaded")
                .css_classes(vec!["plan-subnote".to_string()])
                .margin_top(16)
                .build(),
        );
    }
    left_col.append(&unloaded_list);

    // RIGHT COLUMN: LOADED TABS & SEPARATORS (DRAG & DROP REORDER)
    let right_col = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .build();
    right_col.append(
        &Label::builder()
            .label("LOADED (drag ⋮⋮)")
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );
    let loaded_list = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(3)
        .build();

    let mut loaded_tab_count = 0usize;
    let mut in_folder = false;
    for (idx, item) in cfg.layout.sidebar_items.iter().enumerate() {
        let is_sep = item == "---";
        let is_folder_end = item == "/folder";
        let folder_title = item.strip_prefix("folder:");

        if folder_title.is_some() {
            in_folder = true;
        } else if is_folder_end {
            in_folder = false;
        } else if !is_sep {
            loaded_tab_count += 1;
        }

        let row = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .css_classes(vec!["plan-edit-row".to_string()])
            .build();
        if in_folder && folder_title.is_none() {
            row.set_margin_start(10);
        }

        let grip = Label::builder()
            .label("⋮⋮")
            .css_classes(vec!["plan-drag-handle".to_string()])
            .build();
        row.append(&grip);

        if let Some(raw_fname) = folder_title {
            let fname_init = if raw_fname.trim().is_empty() {
                "Folder".to_string()
            } else {
                raw_fname.trim().to_string()
            };
            row.append(
                &Label::builder()
                    .label("▾")
                    .css_classes(vec!["fav-score-badge".to_string()])
                    .build(),
            );
            let f_entry = Entry::builder()
                .text(&fname_init)
                .hexpand(true)
                .width_chars(6)
                .tooltip_text("Folder name (renames on Enter or focus leave)")
                .build();
            {
                let save_folder_name: Rc<dyn Fn(&Entry)> = {
                    let app_t = apply_tabs.clone();
                    let old_name = fname_init.clone();
                    Rc::new(move |e: &Entry| {
                        let next_name = e.text().trim().to_string();
                        let clean_name = if next_name.is_empty() {
                            old_name.clone()
                        } else {
                            next_name
                        };
                        let mut changed = false;
                        crate::config::update(|c| {
                            if let Some(slot) = c.layout.sidebar_items.get_mut(idx) {
                                if let Some(prev_raw) = slot.strip_prefix("folder:") {
                                    let prev = prev_raw.trim().to_string();
                                    if prev != clean_name {
                                        *slot = format!("folder:{}", clean_name);
                                        for cf in &mut c.layout.collapsed_folders {
                                            if *cf == prev {
                                                *cf = clean_name.clone();
                                            }
                                        }
                                        changed = true;
                                    }
                                }
                            }
                        });
                        if changed {
                            app_t();
                        }
                    })
                };
                let sf1 = save_folder_name.clone();
                f_entry.connect_activate(move |e| sf1(e));
                let focus_ctrl = gtk4::EventControllerFocus::new();
                let sf2 = save_folder_name.clone();
                let fe_w = f_entry.downgrade();
                focus_ctrl.connect_leave(move |_| {
                    if let Some(fe) = fe_w.upgrade() {
                        sf2(&fe);
                    }
                });
                f_entry.add_controller(focus_ctrl);
            }
            row.append(&f_entry);

            let del_f = Button::builder()
                .label("×")
                .css_classes(vec!["plan-line-del-btn".to_string()])
                .tooltip_text("Delete folder (keeps tabs inside it loaded)")
                .build();
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            let app_t = apply_tabs.clone();
            let del_fname = fname_init.clone();
            del_f.connect_clicked(move |_| {
                crate::config::update(|c| {
                    if idx < c.layout.sidebar_items.len()
                        && c.layout.sidebar_items[idx].starts_with("folder:")
                    {
                        c.layout.sidebar_items.remove(idx);
                        // Also remove its matching "/folder" boundary (stopping if another folder starts first)
                        for j in idx..c.layout.sidebar_items.len() {
                            if c.layout.sidebar_items[j].starts_with("folder:") {
                                break;
                            }
                            if c.layout.sidebar_items[j] == "/folder" {
                                c.layout.sidebar_items.remove(j);
                                break;
                            }
                        }
                    }
                    c.layout.collapsed_folders.retain(|x| x != &del_fname);
                    crate::config::sync_visible_tabs_from_sidebar(c);
                });
                app_t();
                render_settings_page(&c_box, &rel_t, &app_t);
            });
            row.append(&del_f);
        } else if is_folder_end {
            row.append(
                &Label::builder()
                    .label("└─ End Folder")
                    .halign(Align::Start)
                    .hexpand(true)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .tooltip_text("Drag tabs above this line to place them inside the folder")
                    .css_classes(vec!["plan-subnote".to_string()])
                    .build(),
            );
        } else if is_sep {
            let line = Box::builder()
                .orientation(Orientation::Horizontal)
                .height_request(2)
                .hexpand(true)
                .valign(Align::Center)
                .css_classes(vec!["sidebar-sep".to_string()])
                .build();
            row.append(&line);

            let del_b = Button::builder()
                .label("×")
                .css_classes(vec!["plan-line-del-btn".to_string()])
                .tooltip_text("Remove separator")
                .build();
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            let app_t = apply_tabs.clone();
            del_b.connect_clicked(move |_| {
                crate::config::update(|c| {
                    if idx < c.layout.sidebar_items.len() {
                        c.layout.sidebar_items.remove(idx);
                    }
                    crate::config::sync_visible_tabs_from_sidebar(c);
                });
                app_t();
                render_settings_page(&c_box, &rel_t, &app_t);
            });
            row.append(&del_b);
        } else {
            let Some(m_desc) = compiled_mods.iter().find(|m| m.id == item.as_str()) else {
                continue;
            };
            let title = if in_folder {
                format!("├ {}", m_desc.title)
            } else {
                m_desc.title.to_string()
            };
            row.append(
                &Label::builder()
                    .label(&title)
                    .halign(Align::Start)
                    .hexpand(true)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .css_classes(vec!["plan-body".to_string()])
                    .build(),
            );
            if item != "system" {
                let unload_b = Button::builder()
                    .label("←")
                    .css_classes(vec!["plan-line-del-btn".to_string()])
                    .tooltip_text("Unload tab from sidebar")
                    .build();
                let c_box = container.clone();
                let rel_t = reload_theme.clone();
                let app_t = apply_tabs.clone();
                unload_b.connect_clicked(move |_| {
                    crate::config::update(|c| {
                        if idx < c.layout.sidebar_items.len() {
                            c.layout.sidebar_items.remove(idx);
                        }
                        crate::config::sync_visible_tabs_from_sidebar(c);
                    });
                    app_t();
                    render_settings_page(&c_box, &rel_t, &app_t);
                });
                row.append(&unload_b);
            }
        }

        // DragSource on row
        let drag_src = gtk4::DragSource::builder()
            .actions(gtk4::gdk::DragAction::MOVE)
            .build();
        drag_src.connect_prepare(move |_, _, _| {
            Some(gtk4::gdk::ContentProvider::for_value(
                &idx.to_string().to_value(),
            ))
        });
        let row_d1 = row.clone();
        drag_src.connect_drag_begin(move |_, _| {
            row_d1.add_css_class("dragging");
        });
        let row_d2 = row.clone();
        drag_src.connect_drag_end(move |_, _, _| {
            row_d2.remove_css_class("dragging");
        });
        row.add_controller(drag_src);

        // DropTarget on row
        let drop_tgt = gtk4::DropTarget::new(glib::Type::STRING, gtk4::gdk::DragAction::MOVE);
        let row_t1 = row.clone();
        drop_tgt.connect_enter(move |_, _, _| {
            row_t1.add_css_class("drop-target");
            gtk4::gdk::DragAction::MOVE
        });
        let row_t2 = row.clone();
        drop_tgt.connect_leave(move |_| {
            row_t2.remove_css_class("drop-target");
        });
        let row_t3 = row.clone();
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        drop_tgt.connect_drop(move |_, val, _, _| {
            row_t3.remove_css_class("drop-target");
            if let Ok(src_str) = val.get::<String>() {
                if let Ok(src_idx) = src_str.parse::<usize>() {
                    if src_idx != idx {
                        crate::config::update(|c| {
                            if src_idx < c.layout.sidebar_items.len()
                                && idx < c.layout.sidebar_items.len()
                            {
                                let moved = c.layout.sidebar_items.remove(src_idx);
                                let dest = idx.min(c.layout.sidebar_items.len());
                                c.layout.sidebar_items.insert(dest, moved);
                            }
                            crate::config::sync_visible_tabs_from_sidebar(c);
                        });
                        app_t();
                        render_settings_page(&c_box, &rel_t, &app_t);
                        return true;
                    }
                }
            }
            false
        });
        row.add_controller(drop_tgt);

        loaded_list.append(&row);
    }
    right_col.append(&loaded_list);

    two_col.append(&left_col);
    two_col.append(&right_col);
    tabs_ed_card.append(&two_col);

    append_collapsible_section(
        container,
        "sidebar_tabs",
        "SIDEBAR TABS",
        &format!("{}/{}", loaded_tab_count, compiled_mods.len()),
        &tabs_ed_card,
    );

    // ------------------------------------------
    // 1e. ONE-CLICK THEME SHARING (COLLAPSIBLE)
    // ------------------------------------------
    let share_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();
    share_card.append(
        &Label::builder()
            .label("Share your exact palette, button style, font, rounding & glass opacity as a compact JSON snippet.")
            .halign(Align::Start)
            .wrap(true)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );

    let share_row1 = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .homogeneous(true)
        .build();
    let copy_theme_btn = Button::builder()
        .label("󰆏 Copy Theme JSON")
        .css_classes(vec!["primary-btn".to_string()])
        .build();
    copy_theme_btn.connect_clicked(move |b| {
        let json = crate::config::export_theme_json();
        if let Some(display) = gtk4::gdk::Display::default() {
            display.clipboard().set_text(&json);
        }
        b.set_label("Copied!");
        let br = b.clone();
        glib::timeout_add_local_once(Duration::from_millis(1400), move || {
            br.set_label("󰆏 Copy Theme JSON");
        });
    });

    let reset_auto_btn = Button::builder()
        .label("Use Auto Theme")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Return to your system theme-switch palette")
        .build();
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        reset_auto_btn.connect_clicked(move |_| {
            crate::config::update(|c| {
                c.theme_preset = "auto".to_string();
                c.custom_palette = None;
            });
            rel_t();
            render_settings_page(&c_box, &rel_t, &app_t);
        });
    }
    share_row1.append(&copy_theme_btn);
    share_row1.append(&reset_auto_btn);
    share_card.append(&share_row1);

    let import_entry = Entry::builder()
        .placeholder_text("Paste shared theme JSON here...")
        .css_classes(vec!["fav-search".to_string()])
        .build();
    let import_btn = Button::builder()
        .label("Import & Apply Theme")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .build();
    let import_status = Label::builder()
        .label("")
        .halign(Align::Start)
        .wrap(true)
        .css_classes(vec!["plan-subnote".to_string()])
        .visible(false)
        .build();
    {
        let ie = import_entry.clone();
        let st = import_status.clone();
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        import_btn.connect_clicked(move |_| {
            let raw = ie.text().to_string();
            match crate::config::import_theme_json(&raw) {
                Ok(()) => {
                    ie.set_text("");
                    rel_t();
                    render_settings_page(&c_box, &rel_t, &app_t);
                }
                Err(err) => {
                    st.set_label(&err);
                    st.set_visible(true);
                }
            }
        });
    }
    share_card.append(&import_entry);
    share_card.append(&import_btn);
    share_card.append(&import_status);

    append_collapsible_section(container, "share", "THEME SHARING", "JSON", &share_card);

    // ------------------------------------------
    // 2. HYPRLAND & APPEARANCE (COLLAPSIBLE, LIVE)
    // ------------------------------------------
    let hypr_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(10)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    // 2a. Mathematical Corner Rounding slider (0% -> 100% = current Hyprland & Dashboard max)
    let init_r_pct = (cfg.hyprland.rounding_scale * 100.0).round();
    let max_hypr_r = cfg.hyprland.hypr_max_rounding.max(1);
    let init_hypr_px = crate::config::hypr_rounding_px(&cfg.hyprland);
    let init_dash_px = (16.0 * cfg.hyprland.rounding_scale).round() as i32;
    let (round_row, round_scale, round_val_lbl) = make_slider_row(
        "Corner Rounding",
        0.0,
        100.0,
        1.0,
        init_r_pct,
        format!(
            "{}%  (H {}px · D {}px)",
            init_r_pct as i32, init_hypr_px, init_dash_px
        ),
    );
    {
        let lbl = round_val_lbl.clone();
        let rel_t = reload_theme.clone();
        let flush = schedule_flush.clone();
        round_scale.connect_value_changed(move |sc| {
            let pct = sc.value().round().clamp(0.0, 100.0);
            let t = pct / 100.0;
            let updated = crate::config::update_in_memory(|c| {
                c.hyprland.rounding_scale = t;
            });
            let hypr_px = crate::config::hypr_rounding_px(&updated.hyprland);
            let dash_px = (16.0 * t).round() as i32;
            lbl.set_label(&format!(
                "{}%  (H {}px · D {}px)",
                pct as i32, hypr_px, dash_px
            ));
            crate::config::hypr_set_keyword("decoration:rounding", &hypr_px.to_string());
            rel_t();
            flush();
        });
    }
    hypr_card.append(&round_row);

    // 2b. Dashboard Glass Opacity
    let init_glass_pct = (cfg.hyprland.glass_opacity * 100.0).round();
    let (glass_row, glass_scale, glass_val_lbl) = make_slider_row(
        "Dashboard Glass Opacity",
        35.0,
        100.0,
        1.0,
        init_glass_pct,
        format!("{}%", init_glass_pct as i32),
    );
    {
        let lbl = glass_val_lbl.clone();
        let rel_t = reload_theme.clone();
        let flush = schedule_flush.clone();
        glass_scale.connect_value_changed(move |sc| {
            let pct = sc.value().round().clamp(35.0, 100.0);
            lbl.set_label(&format!("{}%", pct as i32));
            crate::config::update_in_memory(|c| {
                c.hyprland.glass_opacity = pct / 100.0;
            });
            rel_t();
            flush();
        });
    }
    hypr_card.append(&glass_row);

    // Query live Hyprland options as defaults when unset in config
    let live_gaps_in = cfg
        .hyprland
        .gaps_in
        .or_else(|| crate::config::hypr_get_option_i32("general:gaps_in"))
        .unwrap_or(8);
    let live_gaps_out = cfg
        .hyprland
        .gaps_out
        .or_else(|| crate::config::hypr_get_option_i32("general:gaps_out"))
        .unwrap_or(10);
    let live_border = cfg
        .hyprland
        .border_size
        .or_else(|| crate::config::hypr_get_option_i32("general:border_size"))
        .unwrap_or(2);
    let live_blur_on = cfg
        .hyprland
        .blur_enabled
        .or_else(|| crate::config::hypr_get_option_bool("decoration:blur:enabled"))
        .unwrap_or(true);
    let live_blur_size = cfg
        .hyprland
        .blur_size
        .or_else(|| crate::config::hypr_get_option_i32("decoration:blur:size"))
        .unwrap_or(6);
    let live_blur_passes = cfg
        .hyprland
        .blur_passes
        .or_else(|| crate::config::hypr_get_option_i32("decoration:blur:passes"))
        .unwrap_or(2);
    let live_active_op = cfg
        .hyprland
        .active_opacity
        .or_else(|| crate::config::hypr_get_option_f64("decoration:active_opacity"))
        .unwrap_or(0.95);
    let live_inactive_op = cfg
        .hyprland
        .inactive_opacity
        .or_else(|| crate::config::hypr_get_option_f64("decoration:inactive_opacity"))
        .unwrap_or(0.80);

    // 2c. Gaps In / Gaps Out / Border Size
    let (gi_row, gi_scale, gi_lbl) = make_slider_row(
        "Gaps In",
        0.0,
        32.0,
        1.0,
        live_gaps_in as f64,
        format!("{}px", live_gaps_in),
    );
    {
        let lbl = gi_lbl.clone();
        let flush = schedule_flush.clone();
        gi_scale.connect_value_changed(move |sc| {
            let v = sc.value().round() as i32;
            lbl.set_label(&format!("{}px", v));
            crate::config::update_in_memory(|c| c.hyprland.gaps_in = Some(v));
            crate::config::hypr_set_keyword("general:gaps_in", &v.to_string());
            flush();
        });
    }
    hypr_card.append(&gi_row);

    let (go_row, go_scale, go_lbl) = make_slider_row(
        "Gaps Out",
        0.0,
        48.0,
        1.0,
        live_gaps_out as f64,
        format!("{}px", live_gaps_out),
    );
    {
        let lbl = go_lbl.clone();
        let flush = schedule_flush.clone();
        go_scale.connect_value_changed(move |sc| {
            let v = sc.value().round() as i32;
            lbl.set_label(&format!("{}px", v));
            crate::config::update_in_memory(|c| c.hyprland.gaps_out = Some(v));
            crate::config::hypr_set_keyword("general:gaps_out", &v.to_string());
            flush();
        });
    }
    hypr_card.append(&go_row);

    let (bs_row, bs_scale, bs_lbl) = make_slider_row(
        "Border Size",
        0.0,
        6.0,
        1.0,
        live_border as f64,
        format!("{}px", live_border),
    );
    {
        let lbl = bs_lbl.clone();
        let flush = schedule_flush.clone();
        bs_scale.connect_value_changed(move |sc| {
            let v = sc.value().round() as i32;
            lbl.set_label(&format!("{}px", v));
            crate::config::update_in_memory(|c| c.hyprland.border_size = Some(v));
            crate::config::hypr_set_keyword("general:border_size", &v.to_string());
            flush();
        });
    }
    hypr_card.append(&bs_row);

    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        make_choice_group(
            &hypr_card,
            "Active Border Color",
            &[
                ("solid", "Solid"),
                ("gradient", "Gradient"),
                ("config", "Hypr Config"),
            ],
            &cfg.hyprland.active_border_mode,
            Rc::new(move |mode| {
                let updated =
                    crate::config::update(|c| c.hyprland.active_border_mode = mode.clone());
                if mode == "config" {
                    crate::config::hypr_reload_preserving_overrides();
                } else {
                    crate::config::apply_hyprland_border_config(&updated.hyprland);
                }
                render_settings_page(&c_box, &rel_t, &app_t);
            }),
        );
    }

    let palette_for_borders = crate::config::resolve_theme_colors(&cfg);
    let append_border_color_picker =
        |parent: &Box, title: &str, current_spec: &str, on_pick: Rc<dyn Fn(String)>| {
            let wrap = Box::builder()
                .orientation(Orientation::Vertical)
                .spacing(4)
                .margin_top(2)
                .build();

            let resolved_hex =
                crate::config::resolve_border_color_hex(current_spec, &palette_for_borders);
            let r_f = u8::from_str_radix(&resolved_hex[0..2], 16).unwrap_or(233) as f64 / 255.0;
            let g_f = u8::from_str_radix(&resolved_hex[2..4], 16).unwrap_or(117) as f64 / 255.0;
            let b_f = u8::from_str_radix(&resolved_hex[4..6], 16).unwrap_or(202) as f64 / 255.0;

            let hdr = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .build();
            let title_lbl = Label::builder()
                .label(title)
                .halign(Align::Start)
                .hexpand(true)
                .css_classes(vec!["plan-subnote".to_string()])
                .build();
            let swatch = DrawingArea::builder()
                .content_width(18)
                .content_height(18)
                .valign(Align::Center)
                .build();
            swatch.set_draw_func(move |_, cr, w, h| {
                cr.set_source_rgba(r_f, g_f, b_f, 1.0);
                cr.rectangle(
                    1.0,
                    1.0,
                    (w as f64 - 2.0).max(2.0),
                    (h as f64 - 2.0).max(2.0),
                );
                let _ = cr.fill();
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.35);
                cr.set_line_width(1.0);
                cr.rectangle(
                    0.5,
                    0.5,
                    (w as f64 - 1.0).max(2.0),
                    (h as f64 - 1.0).max(2.0),
                );
                let _ = cr.stroke();
            });
            let hex_lbl = Label::builder()
                .label(&format!("#{}", resolved_hex))
                .halign(Align::End)
                .css_classes(vec!["fav-score-badge".to_string()])
                .build();
            hdr.append(&title_lbl);
            hdr.append(&swatch);
            hdr.append(&hex_lbl);
            wrap.append(&hdr);

            let roles: &[(&str, &str)] = &[
                ("accent", "Accent"),
                ("accent2", "Accent 2"),
                ("selection", "Selection"),
                ("fg_main", "Text"),
                ("bg_pill", "Surface"),
            ];
            let chip_flow = FlowBox::builder()
                .selection_mode(SelectionMode::None)
                .column_spacing(4)
                .row_spacing(4)
                .max_children_per_line(5)
                .build();
            let mut is_role = false;
            for &(rk, rl) in roles {
                let active = current_spec.eq_ignore_ascii_case(rk)
                    || (rk == "accent2" && current_spec.eq_ignore_ascii_case("magenta"));
                if active {
                    is_role = true;
                }
                let btn = Button::builder()
                    .label(rl)
                    .css_classes(if active {
                        vec!["plan-fmt-btn".to_string(), "active".to_string()]
                    } else {
                        vec!["plan-fmt-btn".to_string()]
                    })
                    .build();
                let rk_s = rk.to_string();
                let cb = on_pick.clone();
                btn.connect_clicked(move |_| cb(rk_s.clone()));
                chip_flow.insert(&btn, -1);
            }
            wrap.append(&chip_flow);

            let custom_row = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .build();
            let hex_entry = Entry::builder()
                .placeholder_text("#RRGGBB (custom hex)")
                .text(&if is_role {
                    String::new()
                } else {
                    format!("#{}", resolved_hex)
                })
                .css_classes(vec!["fav-search".to_string()])
                .hexpand(true)
                .build();
            let apply_hex_btn = Button::builder()
                .label("Set")
                .css_classes(vec!["plan-fmt-btn".to_string()])
                .build();
            {
                let he = hex_entry.clone();
                let cb = on_pick.clone();
                let submit_hex = Rc::new(move || {
                    let clean = he.text().trim().trim_start_matches('#').to_string();
                    if clean.len() == 6 && clean.chars().all(|c| c.is_ascii_hexdigit()) {
                        cb(format!("#{}", clean.to_ascii_lowercase()));
                    }
                });
                let sh1 = submit_hex.clone();
                apply_hex_btn.connect_clicked(move |_| sh1());
                hex_entry.connect_activate(move |_| submit_hex());
            }
            custom_row.append(&hex_entry);
            custom_row.append(&apply_hex_btn);
            wrap.append(&custom_row);
            parent.append(&wrap);
        };

    if cfg.hyprland.active_border_mode == "solid" {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        append_border_color_picker(
            &hypr_card,
            "Border Color",
            &cfg.hyprland.active_border_color1,
            Rc::new(move |spec| {
                let updated =
                    crate::config::update(|c| c.hyprland.active_border_color1 = spec.clone());
                crate::config::apply_hyprland_border_config(&updated.hyprland);
                render_settings_page(&c_box, &rel_t, &app_t);
            }),
        );
    } else if cfg.hyprland.active_border_mode == "gradient" {
        {
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            let app_t = apply_tabs.clone();
            append_border_color_picker(
                &hypr_card,
                "Gradient Start",
                &cfg.hyprland.active_border_color1,
                Rc::new(move |spec| {
                    let updated =
                        crate::config::update(|c| c.hyprland.active_border_color1 = spec.clone());
                    crate::config::apply_hyprland_border_config(&updated.hyprland);
                    render_settings_page(&c_box, &rel_t, &app_t);
                }),
            );
        }
        {
            let c_box = container.clone();
            let rel_t = reload_theme.clone();
            let app_t = apply_tabs.clone();
            append_border_color_picker(
                &hypr_card,
                "Gradient End",
                &cfg.hyprland.active_border_color2,
                Rc::new(move |spec| {
                    let updated =
                        crate::config::update(|c| c.hyprland.active_border_color2 = spec.clone());
                    crate::config::apply_hyprland_border_config(&updated.hyprland);
                    render_settings_page(&c_box, &rel_t, &app_t);
                }),
            );
        }

        let init_deg = cfg.hyprland.active_border_angle.clamp(0, 360) as f64;
        let (ang_row, ang_scale, ang_lbl) = make_slider_row(
            "Gradient Angle",
            0.0,
            360.0,
            5.0,
            init_deg,
            format!("{}°", init_deg as i32),
        );
        {
            let lbl = ang_lbl.clone();
            let flush = schedule_flush.clone();
            ang_scale.connect_value_changed(move |sc| {
                let deg = (sc.value() / 5.0).round() as i32 * 5;
                let deg = deg.clamp(0, 360);
                lbl.set_label(&format!("{}°", deg));
                let updated =
                    crate::config::update_in_memory(|c| c.hyprland.active_border_angle = deg);
                crate::config::apply_hyprland_border_config(&updated.hyprland);
                flush();
            });
        }
        hypr_card.append(&ang_row);
    }

    // 2d. Blur toggle + Size + Passes
    let blur_hdr_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .build();
    let blur_title = Label::builder()
        .label("Hyprland Blur")
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(vec!["plan-body".to_string()])
        .build();
    let blur_state = Rc::new(Cell::new(live_blur_on));
    let blur_btn = Button::builder()
        .label(if live_blur_on { "ON" } else { "OFF" })
        .css_classes(if live_blur_on {
            vec!["plan-fmt-btn".to_string(), "active".to_string()]
        } else {
            vec!["plan-fmt-btn".to_string()]
        })
        .build();
    {
        let st = blur_state.clone();
        blur_btn.connect_clicked(move |b| {
            let next = !st.get();
            st.set(next);
            b.set_label(if next { "ON" } else { "OFF" });
            if next {
                b.add_css_class("active");
            } else {
                b.remove_css_class("active");
            }
            crate::config::update(|c| c.hyprland.blur_enabled = Some(next));
            crate::config::hypr_set_keyword(
                "decoration:blur:enabled",
                if next { "true" } else { "false" },
            );
        });
    }
    blur_hdr_row.append(&blur_title);
    blur_hdr_row.append(&blur_btn);
    hypr_card.append(&blur_hdr_row);

    let (bsize_row, bsize_scale, bsize_lbl) = make_slider_row(
        "Blur Size",
        1.0,
        20.0,
        1.0,
        live_blur_size as f64,
        format!("{}", live_blur_size),
    );
    {
        let lbl = bsize_lbl.clone();
        let flush = schedule_flush.clone();
        bsize_scale.connect_value_changed(move |sc| {
            let v = sc.value().round() as i32;
            lbl.set_label(&format!("{}", v));
            crate::config::update_in_memory(|c| c.hyprland.blur_size = Some(v));
            crate::config::hypr_set_keyword("decoration:blur:size", &v.to_string());
            flush();
        });
    }
    hypr_card.append(&bsize_row);

    let (bpass_row, bpass_scale, bpass_lbl) = make_slider_row(
        "Blur Passes",
        1.0,
        4.0,
        1.0,
        live_blur_passes as f64,
        format!("{}", live_blur_passes),
    );
    {
        let lbl = bpass_lbl.clone();
        let flush = schedule_flush.clone();
        bpass_scale.connect_value_changed(move |sc| {
            let v = sc.value().round() as i32;
            lbl.set_label(&format!("{}", v));
            crate::config::update_in_memory(|c| c.hyprland.blur_passes = Some(v));
            crate::config::hypr_set_keyword("decoration:blur:passes", &v.to_string());
            flush();
        });
    }
    hypr_card.append(&bpass_row);

    let live_blur_xray = cfg
        .hyprland
        .blur_xray
        .or_else(|| crate::config::hypr_get_option_bool("decoration:blur:xray"))
        .unwrap_or(false);
    {
        let flush = schedule_flush.clone();
        append_toggle(
            &hypr_card,
            "Blur X-ray",
            live_blur_xray,
            Rc::new(move |value| {
                crate::config::update_in_memory(|c| c.hyprland.blur_xray = Some(value));
                crate::config::hypr_set_keyword(
                    "decoration:blur:xray",
                    if value { "true" } else { "false" },
                );
                flush();
            }),
        );
    }

    let live_blur_proportional = cfg
        .hyprland
        .blur_proportional
        .or_else(|| crate::config::hypr_get_option_bool("decoration:blur:proportional"))
        .unwrap_or(false);
    {
        let flush = schedule_flush.clone();
        append_toggle(
            &hypr_card,
            "Proportional Blur (shader blend)",
            live_blur_proportional,
            Rc::new(move |value| {
                crate::config::update_in_memory(|c| {
                    c.hyprland.blur_proportional = Some(value);
                    c.hyprland.blur_shader_blend = Some(value);
                });
                crate::config::hypr_set_keyword(
                    "render:use_shader_blur_blend",
                    if value { "true" } else { "false" },
                );
                crate::config::hypr_set_keyword(
                    "decoration:blur:proportional",
                    if value { "true" } else { "false" },
                );
                flush();
            }),
        );
    }

    for (title, option, current, min, max, step) in [
        (
            "Blur Noise",
            "decoration:blur:noise",
            cfg.hyprland
                .blur_noise
                .or_else(|| crate::config::hypr_get_option_f64("decoration:blur:noise"))
                .unwrap_or(0.0117),
            0.0,
            1.0,
            0.005,
        ),
        (
            "Blur Contrast",
            "decoration:blur:contrast",
            cfg.hyprland
                .blur_contrast
                .or_else(|| crate::config::hypr_get_option_f64("decoration:blur:contrast"))
                .unwrap_or(0.8916),
            0.0,
            2.0,
            0.05,
        ),
        (
            "Blur Brightness",
            "decoration:blur:brightness",
            cfg.hyprland
                .blur_brightness
                .or_else(|| crate::config::hypr_get_option_f64("decoration:blur:brightness"))
                .unwrap_or(1.0),
            0.0,
            2.0,
            0.05,
        ),
    ] {
        let (row, scale, value_label) = make_slider_row(
            title,
            min,
            max,
            step,
            current.clamp(min, max),
            format!("{:.3}", current),
        );
        {
            let label = value_label.clone();
            let flush = schedule_flush.clone();
            scale.connect_value_changed(move |scale| {
                let value = scale.value().clamp(min, max);
                label.set_label(&format!("{:.3}", value));
                crate::config::update_in_memory(|c| match option {
                    "decoration:blur:noise" => c.hyprland.blur_noise = Some(value),
                    "decoration:blur:contrast" => c.hyprland.blur_contrast = Some(value),
                    _ => c.hyprland.blur_brightness = Some(value),
                });
                crate::config::hypr_set_keyword(option, &format!("{:.4}", value));
                flush();
            });
        }
        hypr_card.append(&row);
    }

    hypr_card.append(
        &Label::builder()
            .label("Pointer & Touchpad Devices")
            .halign(Align::Start)
            .css_classes(vec!["plan-body".to_string()])
            .margin_top(6)
            .build(),
    );
    match crate::config::list_hypr_input_devices() {
        Ok(devices) if devices.is_empty() => hypr_card.append(
            &Label::builder()
                .label("Hyprland reported no pointer devices.")
                .halign(Align::Start)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        ),
        Ok(devices) => {
            for device in devices {
                let device_name = device.name.clone();
                let device_config = cfg
                    .hyprland
                    .input_devices
                    .get(&device_name)
                    .cloned()
                    .unwrap_or_default();
                let device_card = Box::builder()
                    .orientation(Orientation::Vertical)
                    .spacing(6)
                    .margin_top(4)
                    .css_classes(vec!["plan-check-row".to_string()])
                    .build();
                device_card.append(
                    &Label::builder()
                        .label(&device.name)
                        .halign(Align::Start)
                        .wrap(true)
                        .css_classes(vec!["plan-body".to_string()])
                        .build(),
                );

                let sensitivity = device_config.sensitivity.unwrap_or_else(|| {
                    crate::config::hypr_get_option_f64(&format!(
                        "device[{}]:sensitivity",
                        device_name
                    ))
                    .unwrap_or(0.0)
                });
                let (sensitivity_row, sensitivity_scale, sensitivity_label) = make_slider_row(
                    "Sensitivity",
                    -1.0,
                    1.0,
                    0.05,
                    sensitivity.clamp(-1.0, 1.0),
                    format!("{:.2}", sensitivity),
                );
                {
                    let name = device_name.clone();
                    let label = sensitivity_label.clone();
                    let flush = schedule_flush.clone();
                    sensitivity_scale.connect_value_changed(move |scale| {
                        let value = (scale.value() * 20.0).round() / 20.0;
                        label.set_label(&format!("{:.2}", value));
                        crate::config::update_in_memory(|c| {
                            c.hyprland
                                .input_devices
                                .entry(name.clone())
                                .or_default()
                                .sensitivity = Some(value);
                        });
                        flush();
                    });
                }
                {
                    let name = device_name.clone();
                    let scale = sensitivity_scale.clone();
                    attach_apply_on_release(
                        &sensitivity_scale,
                        Rc::new(move || {
                            let value = (scale.value() * 20.0).round() / 20.0;
                            crate::config::hypr_set_device_option(
                                &name,
                                "sensitivity",
                                "sensitivity",
                                &format!("{:.2}", value),
                            );
                        }),
                    );
                }
                device_card.append(&sensitivity_row);

                let accel_profile = device_config
                    .accel_profile
                    .clone()
                    .or_else(|| {
                        crate::config::hypr_get_option_string(&format!(
                            "device[{}]:accel_profile",
                            device_name
                        ))
                    })
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| "default".to_string());
                {
                    let name = device_name.clone();
                    let flush = schedule_flush.clone();
                    make_choice_group(
                        &device_card,
                        "Acceleration Profile",
                        &[
                            ("default", "Default"),
                            ("adaptive", "Adaptive"),
                            ("flat", "Flat"),
                        ],
                        &accel_profile,
                        Rc::new(move |profile| {
                            let profile_value = if profile == "default" {
                                String::new()
                            } else {
                                profile.clone()
                            };
                            crate::config::update_in_memory(|c| {
                                c.hyprland
                                    .input_devices
                                    .entry(name.clone())
                                    .or_default()
                                    .accel_profile = Some(profile_value.clone());
                            });
                            crate::config::hypr_set_device_option(
                                &name,
                                "accel_profile",
                                "accel_profile",
                                &profile_value,
                            );
                            flush();
                        }),
                    );
                }

                let append_device_toggle =
                    |label: &str, option: &'static str, lua_option: &'static str, initial: bool| {
                        let name = device_name.clone();
                        let flush = schedule_flush.clone();
                        append_toggle(
                            &device_card,
                            label,
                            initial,
                            Rc::new(move |value| {
                                crate::config::update_in_memory(|c| {
                                    let settings =
                                        c.hyprland.input_devices.entry(name.clone()).or_default();
                                    match option {
                                        "natural_scroll" => settings.natural_scroll = Some(value),
                                        "tap-to-click" => settings.tap_to_click = Some(value),
                                        _ => settings.disable_while_typing = Some(value),
                                    }
                                });
                                crate::config::hypr_set_device_option(
                                    &name,
                                    option,
                                    lua_option,
                                    if value { "true" } else { "false" },
                                );
                                flush();
                            }),
                        );
                    };
                let read_device_bool = |setting: &str| {
                    crate::config::hypr_get_option_bool(&format!(
                        "device[{}]:{}",
                        device_name, setting
                    ))
                    .unwrap_or(false)
                };
                append_device_toggle(
                    "Natural scrolling",
                    "natural_scroll",
                    "natural_scroll",
                    device_config
                        .natural_scroll
                        .unwrap_or_else(|| read_device_bool("natural_scroll")),
                );
                if device.is_touchpad {
                    append_device_toggle(
                        "Tap to click",
                        "tap-to-click",
                        "tap_to_click",
                        device_config
                            .tap_to_click
                            .unwrap_or_else(|| read_device_bool("tap-to-click")),
                    );
                    append_device_toggle(
                        "Disable while typing",
                        "disable_while_typing",
                        "disable_while_typing",
                        device_config
                            .disable_while_typing
                            .unwrap_or_else(|| read_device_bool("disable_while_typing")),
                    );
                }
                hypr_card.append(&device_card);
            }
        }
        Err(error) => hypr_card.append(
            &Label::builder()
                .label(&format!("Could not list Hyprland input devices: {}", error))
                .halign(Align::Start)
                .wrap(true)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        ),
    }

    // 2e. Window Opacity (Active / Inactive)
    let (aop_row, aop_scale, aop_lbl) = make_slider_row(
        "Active Window Opacity",
        50.0,
        100.0,
        1.0,
        (live_active_op * 100.0).round(),
        format!("{}%", (live_active_op * 100.0).round() as i32),
    );
    {
        let lbl = aop_lbl.clone();
        let flush = schedule_flush.clone();
        aop_scale.connect_value_changed(move |sc| {
            let pct = sc.value().round().clamp(50.0, 100.0);
            let f = pct / 100.0;
            lbl.set_label(&format!("{}%", pct as i32));
            crate::config::update_in_memory(|c| c.hyprland.active_opacity = Some(f));
            crate::config::hypr_set_keyword("decoration:active_opacity", &format!("{:.2}", f));
            flush();
        });
    }
    hypr_card.append(&aop_row);

    let (iop_row, iop_scale, iop_lbl) = make_slider_row(
        "Inactive Window Opacity",
        30.0,
        100.0,
        1.0,
        (live_inactive_op * 100.0).round(),
        format!("{}%", (live_inactive_op * 100.0).round() as i32),
    );
    {
        let lbl = iop_lbl.clone();
        let flush = schedule_flush.clone();
        iop_scale.connect_value_changed(move |sc| {
            let pct = sc.value().round().clamp(30.0, 100.0);
            let f = pct / 100.0;
            lbl.set_label(&format!("{}%", pct as i32));
            crate::config::update_in_memory(|c| c.hyprland.inactive_opacity = Some(f));
            crate::config::hypr_set_keyword("decoration:inactive_opacity", &format!("{:.2}", f));
            flush();
        });
    }
    hypr_card.append(&iop_row);

    // 2e-bis. Per-Monitor Scale (Hyprland)
    hypr_card.append(
        &Label::builder()
            .label("Monitor Scale (Hyprland)")
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .margin_top(2)
            .build(),
    );
    let hypr_mons = crate::config::list_hypr_monitors();
    if hypr_mons.is_empty() {
        hypr_card.append(
            &Label::builder()
                .label("No Hyprland monitors detected.")
                .halign(Align::Start)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
    } else {
        for m in hypr_mons {
            let safe_scale = m.scale.max(0.5);
            let (raw_w, raw_h) = if m.transform % 2 == 1 {
                (m.height, m.width)
            } else {
                (m.width, m.height)
            };
            let log_w = ((raw_w as f64) / safe_scale).round() as i64;
            let log_h = ((raw_h as f64) / safe_scale).round() as i64;
            let title_str = format!("{} ({}x{})", m.name, log_w, log_h);
            let (ms_row, ms_scale, ms_lbl) = make_slider_row(
                &title_str,
                0.75,
                2.50,
                0.01,
                m.scale.clamp(0.75, 2.50),
                format!("{:.2}x", m.scale),
            );

            let apply_mon_scale: Rc<dyn Fn(f64)> = {
                let mname = m.name.clone();
                let c_box = container.clone();
                let rel_t = reload_theme.clone();
                let app_t = apply_tabs.clone();
                Rc::new(move |new_scale: f64| {
                    let s = ((new_scale.clamp(0.5, 3.0)) * 100.0).round() / 100.0;
                    crate::config::update(|c| {
                        c.hyprland.monitor_scales.insert(mname.clone(), s);
                    });
                    crate::config::hypr_set_monitor_scale(&mname, s);
                    let cb = c_box.clone();
                    let rt = rel_t.clone();
                    let at = app_t.clone();
                    glib::timeout_add_local_once(Duration::from_millis(220), move || {
                        rt();
                        render_settings_page(&cb, &rt, &at);
                    });
                })
            };

            let presets = FlowBox::builder()
                .selection_mode(SelectionMode::None)
                .column_spacing(4)
                .row_spacing(4)
                .max_children_per_line(5)
                .build();
            for &(val, lbl) in &[
                (1.0, "1.0"),
                (1.25, "1.25"),
                (1.33, "1.33"),
                (1.5, "1.5"),
                (2.0, "2.0"),
            ] {
                let active = (m.scale - val).abs() < 0.02;
                let pb = Button::builder()
                    .label(lbl)
                    .css_classes(if active {
                        vec!["plan-fmt-btn".to_string(), "active".to_string()]
                    } else {
                        vec!["plan-fmt-btn".to_string()]
                    })
                    .build();
                let ap = apply_mon_scale.clone();
                pb.connect_clicked(move |_| ap(val));
                presets.insert(&pb, -1);
            }
            ms_row.append(&presets);

            {
                let lbl = ms_lbl.clone();
                ms_scale.connect_value_changed(move |sc| {
                    let s = ((sc.value() * 100.0).round() / 100.0).clamp(0.75, 2.50);
                    lbl.set_label(&format!("{:.2}x", s));
                });
            }
            {
                let sc_ref = ms_scale.clone();
                let ap = apply_mon_scale.clone();
                attach_apply_on_release(
                    &ms_scale,
                    Rc::new(move || {
                        ap(sc_ref.value());
                    }),
                );
            }
            hypr_card.append(&ms_row);
        }
    }

    // 2f. Apply-on-startup + Recalibrate Max + Reset Hyprland
    let hypr_foot = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .homogeneous(true)
        .margin_top(2)
        .build();
    let startup_on = Rc::new(Cell::new(cfg.hyprland.apply_on_startup));
    let startup_btn = Button::builder()
        .label(if cfg.hyprland.apply_on_startup {
            "Startup: ON"
        } else {
            "Startup: OFF"
        })
        .css_classes(if cfg.hyprland.apply_on_startup {
            vec!["plan-fmt-btn".to_string(), "active".to_string()]
        } else {
            vec!["plan-fmt-btn".to_string()]
        })
        .tooltip_text("Re-apply saved Hyprland tweaks automatically when dashboard starts")
        .build();
    {
        let st = startup_on.clone();
        startup_btn.connect_clicked(move |b| {
            let next = !st.get();
            st.set(next);
            b.set_label(if next { "Startup: ON" } else { "Startup: OFF" });
            if next {
                b.add_css_class("active");
            } else {
                b.remove_css_class("active");
            }
            crate::config::update(|c| c.hyprland.apply_on_startup = next);
        });
    }

    let recal_btn = Button::builder()
        .label(&format!("Max: {}px", max_hypr_r))
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Re-read Hyprland's default rounding (after hyprctl reload) as the 100% max")
        .build();
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        recal_btn.connect_clicked(move |_| {
            let _ = Command::new("hyprctl").arg("reload").status();
            let detected = crate::config::hypr_get_option_i32("decoration:rounding")
                .filter(|&r| r > 0)
                .unwrap_or(20);
            crate::config::update(|c| {
                c.hyprland.hypr_max_rounding = detected;
                c.hyprland.rounding_scale = 1.0;
            });
            rel_t();
            render_settings_page(&c_box, &rel_t, &app_t);
        });
    }

    let reset_hypr_btn = Button::builder()
        .label("Reset Hypr")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Run hyprctl reload and clear saved Hyprland overrides")
        .build();
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        reset_hypr_btn.connect_clicked(move |_| {
            let _ = Command::new("hyprctl").arg("reload").status();
            let detected = crate::config::hypr_get_option_i32("decoration:rounding")
                .filter(|&r| r > 0)
                .unwrap_or(20);
            crate::config::update(|c| {
                c.hyprland.rounding_scale = 1.0;
                c.hyprland.hypr_max_rounding = detected;
                c.hyprland.glass_opacity = 0.65;
                c.hyprland.gaps_in = None;
                c.hyprland.gaps_out = None;
                c.hyprland.border_size = None;
                c.hyprland.active_border_mode = "config".to_string();
                c.hyprland.active_border_color1 = "accent".to_string();
                c.hyprland.active_border_color2 = "accent2".to_string();
                c.hyprland.active_border_angle = 45;
                c.hyprland.blur_enabled = None;
                c.hyprland.blur_size = None;
                c.hyprland.blur_passes = None;
                c.hyprland.active_opacity = None;
                c.hyprland.inactive_opacity = None;
                c.hyprland.monitor_scales.clear();
            });
            rel_t();
            render_settings_page(&c_box, &rel_t, &app_t);
        });
    }

    hypr_foot.append(&startup_btn);
    hypr_foot.append(&recal_btn);
    hypr_foot.append(&reset_hypr_btn);
    hypr_card.append(&hypr_foot);
    append_collapsible_section(
        container,
        "hyprland",
        "HYPRLAND & APPEARANCE",
        &format!("{}% · {}%", init_r_pct as i32, init_glass_pct as i32),
        &hypr_card,
    );

    // ------------------------------------------
    // 3. APPS & TOOLS (COLLAPSIBLE)
    // ------------------------------------------
    let apps_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(10)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    // 3a. Screenshot Tool
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        make_choice_group(
            &apps_card,
            "Screenshot Tool",
            &[
                ("lumine-capture", "lumine-capture"),
                ("hyprshot", "hyprshot"),
                ("grimblast", "grimblast"),
                ("grim-slurp", "grim+slurp"),
                ("custom", "Custom"),
            ],
            &cfg.tools.screenshot_tool,
            Rc::new(move |val| {
                crate::config::update(|c| c.tools.screenshot_tool = val);
                render_settings_page(&c_box, &rel_t, &app_t);
            }),
        );
    }

    if cfg.tools.screenshot_tool == "custom" {
        let reg_e = Entry::builder()
            .text(&cfg.tools.screenshot_region_cmd)
            .placeholder_text("Region command...")
            .css_classes(vec!["fav-search".to_string()])
            .build();
        let mon_e = Entry::builder()
            .text(&cfg.tools.screenshot_monitor_cmd)
            .placeholder_text("Monitor command...")
            .css_classes(vec!["fav-search".to_string()])
            .build();
        let full_e = Entry::builder()
            .text(&cfg.tools.screenshot_full_cmd)
            .placeholder_text("Full screen command...")
            .css_classes(vec!["fav-search".to_string()])
            .build();
        let ocr_e = Entry::builder()
            .text(&cfg.tools.screenshot_ocr_cmd)
            .placeholder_text("OCR command...")
            .css_classes(vec!["fav-search".to_string()])
            .build();
        let save_sc = Button::builder()
            .label("Save Custom Screenshot Commands")
            .css_classes(vec!["primary-btn".to_string()])
            .build();
        let (r_c, m_c, f_c, o_c) = (reg_e.clone(), mon_e.clone(), full_e.clone(), ocr_e.clone());
        save_sc.connect_clicked(move |b| {
            crate::config::update(|c| {
                c.tools.screenshot_region_cmd = r_c.text().to_string();
                c.tools.screenshot_monitor_cmd = m_c.text().to_string();
                c.tools.screenshot_full_cmd = f_c.text().to_string();
                c.tools.screenshot_ocr_cmd = o_c.text().to_string();
            });
            b.set_label("Saved!");
            let b_r = b.clone();
            glib::timeout_add_local_once(Duration::from_millis(1200), move || {
                b_r.set_label("Save Custom Screenshot Commands");
            });
        });
        apps_card.append(&reg_e);
        apps_card.append(&mon_e);
        apps_card.append(&full_e);
        apps_card.append(&ocr_e);
        apps_card.append(&save_sc);
    }

    // 3b. Color Picker
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        make_choice_group(
            &apps_card,
            "Color Picker",
            &[
                ("builtin", "Built-in (slurp+grim)"),
                ("hyprpicker", "hyprpicker"),
                ("custom", "Custom"),
            ],
            &cfg.tools.color_picker_tool,
            Rc::new(move |val| {
                crate::config::update(|c| c.tools.color_picker_tool = val);
                render_settings_page(&c_box, &rel_t, &app_t);
            }),
        );
    }
    if cfg.tools.color_picker_tool == "custom" {
        let cp_e = Entry::builder()
            .text(&cfg.tools.color_picker_cmd)
            .placeholder_text("Custom color picker command...")
            .css_classes(vec!["fav-search".to_string()])
            .build();
        let cp_save = Button::builder()
            .label("Save Picker Command")
            .css_classes(vec!["primary-btn".to_string()])
            .build();
        let cp_c = cp_e.clone();
        cp_save.connect_clicked(move |b| {
            crate::config::update(|c| c.tools.color_picker_cmd = cp_c.text().to_string());
            b.set_label("Saved!");
            let b_r = b.clone();
            glib::timeout_add_local_once(Duration::from_millis(1200), move || {
                b_r.set_label("Save Picker Command");
            });
        });
        apps_card.append(&cp_e);
        apps_card.append(&cp_save);
    }

    // 3c. Wallpaper Backend
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        make_choice_group(
            &apps_card,
            "Wallpaper Backend",
            &[
                ("swww", "swww"),
                ("awww", "awww"),
                ("hyprpaper", "hyprpaper"),
                ("custom", "Custom"),
            ],
            &cfg.tools.wallpaper_backend,
            Rc::new(move |val| {
                crate::config::update(|c| c.tools.wallpaper_backend = val);
                render_settings_page(&c_box, &rel_t, &app_t);
            }),
        );
    }
    if cfg.tools.wallpaper_backend == "custom" {
        let wp_e = Entry::builder()
            .text(&cfg.tools.wallpaper_custom_cmd)
            .placeholder_text("Use {monitor} and {path} placeholders...")
            .css_classes(vec!["fav-search".to_string()])
            .build();
        let wp_save = Button::builder()
            .label("Save Wallpaper Command")
            .css_classes(vec!["primary-btn".to_string()])
            .build();
        let wp_c = wp_e.clone();
        wp_save.connect_clicked(move |b| {
            crate::config::update(|c| c.tools.wallpaper_custom_cmd = wp_c.text().to_string());
            b.set_label("Saved!");
            let b_r = b.clone();
            glib::timeout_add_local_once(Duration::from_millis(1200), move || {
                b_r.set_label("Save Wallpaper Command");
            });
        });
        apps_card.append(&wp_e);
        apps_card.append(&wp_save);
    }

    // 3d. Notification Daemon
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        make_choice_group(
            &apps_card,
            "Notification Daemon",
            &[
                ("native", "Native"),
                ("swaync", "swaync"),
                ("dunst", "dunst"),
                ("mako", "mako"),
                ("none", "Disabled"),
            ],
            &cfg.tools.notification_daemon,
            Rc::new(move |val| {
                crate::config::update(|c| c.tools.notification_daemon = val);
                crate::notifications::sync_daemon_from_config();
                render_settings_page(&c_box, &rel_t, &app_t);
            }),
        );

        if cfg.tools.notification_daemon == "native" {
            let status_lbl = Label::builder()
                .label(&format!(
                    "Status: {}",
                    crate::notifications::status_summary()
                ))
                .halign(Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-subnote".to_string()])
                .build();
            apps_card.append(&status_lbl);

            let c_corner = container.clone();
            let rel_corner = reload_theme.clone();
            let app_corner = apply_tabs.clone();
            make_choice_group(
                &apps_card,
                "Toast Corner",
                &[
                    ("top-right", "Top Right"),
                    ("top-left", "Top Left"),
                    ("bottom-right", "Bottom Right"),
                    ("bottom-left", "Bottom Left"),
                ],
                &cfg.notifications.corner,
                Rc::new(move |val| {
                    crate::config::update(|c| c.notifications.corner = val);
                    crate::notifications::sync_daemon_from_config();
                    render_settings_page(&c_corner, &rel_corner, &app_corner);
                }),
            );

            let c_to = container.clone();
            let rel_to = reload_theme.clone();
            let app_to = apply_tabs.clone();
            let cur_to = cfg.notifications.default_timeout_ms.to_string();
            make_choice_group(
                &apps_card,
                "Default Toast Timeout",
                &[
                    ("3000", "3s"),
                    ("5000", "5s"),
                    ("8000", "8s"),
                    ("12000", "12s"),
                ],
                &cur_to,
                Rc::new(move |val| {
                    let ms = val.parse::<u32>().unwrap_or(5000);
                    crate::config::update(|c| c.notifications.default_timeout_ms = ms);
                    render_settings_page(&c_to, &rel_to, &app_to);
                }),
            );

            let c_snd = container.clone();
            let rel_snd = reload_theme.clone();
            let app_snd = apply_tabs.clone();
            make_choice_group(
                &apps_card,
                "Notification Sounds",
                &[("true", "Enabled"), ("false", "Muted")],
                if cfg.notifications.play_sounds {
                    "true"
                } else {
                    "false"
                },
                Rc::new(move |val| {
                    let en = val == "true";
                    crate::config::update(|c| c.notifications.play_sounds = en);
                    render_settings_page(&c_snd, &rel_snd, &app_snd);
                }),
            );

            let c_otp = container.clone();
            let rel_otp = reload_theme.clone();
            let app_otp = apply_tabs.clone();
            make_choice_group(
                &apps_card,
                "2FA / OTP One-Click Copy",
                &[("true", "Enabled"), ("false", "Off")],
                if cfg.notifications.show_otp_copy {
                    "true"
                } else {
                    "false"
                },
                Rc::new(move |val| {
                    let en = val == "true";
                    crate::config::update(|c| c.notifications.show_otp_copy = en);
                    render_settings_page(&c_otp, &rel_otp, &app_otp);
                }),
            );

            let action_row = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(8)
                .build();
            let test_btn = Button::builder()
                .label("Send Test Notification")
                .css_classes(vec!["primary-btn".to_string()])
                .build();
            test_btn.connect_clicked(|_| {
                crate::notifications::send_test_notification();
            });
            let open_btn = Button::builder()
                .label("Toggle Notification Center")
                .css_classes(vec!["plan-fmt-btn".to_string()])
                .build();
            open_btn.connect_clicked(|_| {
                crate::notifications::toggle_center();
            });
            action_row.append(&test_btn);
            action_row.append(&open_btn);
            apps_card.append(&action_row);
        }
    }

    // 3e. Clock Click Action
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        make_choice_group(
            &apps_card,
            "Sidebar Clock Click",
            &[("calendar", "Open Calendar"), ("custom", "Custom Command")],
            &cfg.tools.clock_click_mode,
            Rc::new(move |val| {
                crate::config::update(|c| c.tools.clock_click_mode = val);
                render_settings_page(&c_box, &rel_t, &app_t);
            }),
        );
    }
    if cfg.tools.clock_click_mode == "custom" {
        let clk_e = Entry::builder()
            .text(&cfg.tools.clock_click_cmd)
            .placeholder_text("Shell command when clicking clock...")
            .css_classes(vec!["fav-search".to_string()])
            .build();
        let clk_save = Button::builder()
            .label("Save Clock Command")
            .css_classes(vec!["primary-btn".to_string()])
            .build();
        let clk_c = clk_e.clone();
        clk_save.connect_clicked(move |b| {
            crate::config::update(|c| c.tools.clock_click_cmd = clk_c.text().to_string());
            b.set_label("Saved!");
            let b_r = b.clone();
            glib::timeout_add_local_once(Duration::from_millis(1200), move || {
                b_r.set_label("Save Clock Command");
            });
        });
        apps_card.append(&clk_e);
        apps_card.append(&clk_save);
    }

    // 3f. Hyprland Dispatch Syntax
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        make_choice_group(
            &apps_card,
            "Hyprland Dispatcher Syntax",
            &[
                ("auto", "Auto-detect"),
                ("hyprlua", "Hyprlua (0.57+)"),
                ("classic", "Classic"),
            ],
            &cfg.tools.hypr_dispatch_mode,
            Rc::new(move |val| {
                crate::config::update(|c| {
                    c.tools.hypr_dispatch_mode = val;
                    let target_lua = match c.tools.hypr_dispatch_mode.as_str() {
                        "hyprlua" => true,
                        "classic" => false,
                        _ => crate::config::has_hyprlua_config(),
                    };
                    let cur_ext_is_conf = crate::config::expand_path(&c.paths.keybinds_file)
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("conf"))
                        .unwrap_or(false);
                    let cur_ext_is_lua = crate::config::expand_path(&c.paths.keybinds_file)
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("lua"))
                        .unwrap_or(false);
                    if target_lua && (c.paths.keybinds_file.trim().is_empty() || cur_ext_is_conf) {
                        c.paths.keybinds_file =
                            crate::config::detect_default_keybinds_file_for(true);
                    } else if !target_lua
                        && (c.paths.keybinds_file.trim().is_empty() || cur_ext_is_lua)
                    {
                        c.paths.keybinds_file =
                            crate::config::detect_default_keybinds_file_for(false);
                    }
                });
                render_settings_page(&c_box, &rel_t, &app_t);
            }),
        );
    }

    // 3g. Built-in Polkit Agent
    {
        let c_box = container.clone();
        let rel_t = reload_theme.clone();
        let app_t = apply_tabs.clone();
        let cur_polkit = if cfg.tools.polkit_agent {
            "true"
        } else {
            "false"
        };
        make_choice_group(
            &apps_card,
            "Built-in Polkit Agent",
            &[("true", "Enabled"), ("false", "Disabled")],
            cur_polkit,
            Rc::new(move |val| {
                let enabled = val == "true";
                crate::config::update(|c| c.tools.polkit_agent = enabled);
                crate::polkit::set_enabled(enabled);
                render_settings_page(&c_box, &rel_t, &app_t);
            }),
        );

        let cur_status = crate::polkit::status();
        let status_lbl = Label::builder()
            .label(&format!("Status: {}", crate::polkit::status_summary()))
            .halign(Align::Start)
            .wrap(true)
            .xalign(0.0)
            .css_classes(vec!["plan-subnote".to_string()])
            .build();
        apps_card.append(&status_lbl);

        let needs_retry = matches!(
            cur_status,
            crate::polkit::PolkitStatus::Conflict(_) | crate::polkit::PolkitStatus::Error(_)
        );
        let retry_btn = Button::builder()
            .label("Retry Registration")
            .halign(Align::Start)
            .visible(needs_retry)
            .css_classes(vec!["plan-fmt-btn".to_string()])
            .build();
        {
            let lbl_w = status_lbl.downgrade();
            let btn_w = retry_btn.downgrade();
            retry_btn.connect_clicked(move |_| {
                crate::polkit::retry_registration();
                if let Some(l) = lbl_w.upgrade() {
                    l.set_label(&format!("Status: {}", crate::polkit::status_summary()));
                }
                let lbl_w2 = lbl_w.clone();
                let btn_w2 = btn_w.clone();
                glib::timeout_add_local_once(Duration::from_millis(180), move || {
                    if let Some(l) = lbl_w2.upgrade() {
                        l.set_label(&format!("Status: {}", crate::polkit::status_summary()));
                    }
                    if let Some(b) = btn_w2.upgrade() {
                        let st = crate::polkit::status();
                        b.set_visible(matches!(
                            st,
                            crate::polkit::PolkitStatus::Conflict(_)
                                | crate::polkit::PolkitStatus::Error(_)
                        ));
                    }
                });
            });
        }
        apps_card.append(&retry_btn);

        if matches!(cur_status, crate::polkit::PolkitStatus::Starting) {
            let lbl_w = status_lbl.downgrade();
            let btn_w = retry_btn.downgrade();
            glib::timeout_add_local_once(Duration::from_millis(180), move || {
                if let Some(l) = lbl_w.upgrade() {
                    l.set_label(&format!("Status: {}", crate::polkit::status_summary()));
                }
                if let Some(b) = btn_w.upgrade() {
                    let st = crate::polkit::status();
                    b.set_visible(matches!(
                        st,
                        crate::polkit::PolkitStatus::Conflict(_)
                            | crate::polkit::PolkitStatus::Error(_)
                    ));
                }
            });
        }
    }

    append_collapsible_section(
        container,
        "apps",
        "APPS & BACKENDS",
        &cfg.tools.screenshot_tool,
        &apps_card,
    );

    // ------------------------------------------
    // 5. PATHS & DEFAULTS (COLLAPSIBLE)
    // ------------------------------------------
    let paths_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    let add_path_field = |parent: &Box, label: &str, value: &str, placeholder: &str| -> Entry {
        let lbl = Label::builder()
            .label(label)
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .build();
        let e = Entry::builder()
            .text(value)
            .placeholder_text(placeholder)
            .css_classes(vec!["fav-search".to_string()])
            .build();
        parent.append(&lbl);
        parent.append(&e);
        e
    };

    let wp_dir_e = add_path_field(
        &paths_card,
        "Wallpapers Directory",
        &cfg.paths.wallpapers_dir,
        "~/Pictures/Wallpapers",
    );
    let plans_dir_e = add_path_field(
        &paths_card,
        "Plans Directory",
        &cfg.paths.plans_dir,
        "~/Documents/plans",
    );
    let kbd_file_e = add_path_field(
        &paths_card,
        "Hyprland Keybinds File",
        &cfg.paths.keybinds_file,
        "~/.config/hypr/binds.lua or hyprland.conf",
    );
    let theme_file_e = add_path_field(
        &paths_card,
        "External Theme Config File",
        &cfg.paths.theme_conf_file,
        "~/.config/theme-switch/current.conf",
    );
    let rclone_e = add_path_field(
        &paths_card,
        "Default rclone Remote",
        &cfg.paths.rclone_default_remote,
        "gdrive:/",
    );
    let repo_e = add_path_field(
        &paths_card,
        "Source Repo (optional, for Reload rebuild)",
        &cfg.paths.source_repo_dir,
        "Leave blank for prebuilt binary restart",
    );

    // ------------------------------------------
    // 5b. UNIFIED KEYBINDS SHORTCUT (moved to System -> Keybinds)
    // ------------------------------------------
    let kbd_jump_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();
    kbd_jump_card.append(
        &Label::builder()
            .label("Hyprland hotkeys, Esc / Ctrl+1..9 dashboard binds, --tab CLI shortcuts, and Vim Navigation all live under System → Keybinds.")
            .halign(Align::Start)
            .wrap(true)
            .xalign(0.0)
            .css_classes(vec!["plan-subnote".to_string()])
            .build(),
    );
    let open_kbd_btn = Button::builder()
        .label("Open Unified Keybinds →")
        .css_classes(vec!["primary-btn".to_string()])
        .build();
    open_kbd_btn.connect_clicked(|_| {
        SYSTEM_OPEN_SECTION_CB.with(|slot| {
            if let Some(ref cb) = *slot.borrow() {
                cb("keybinds");
            }
        });
    });
    kbd_jump_card.append(&open_kbd_btn);
    let kbd_sum = if cfg.bindings.vim.enabled {
        "Vim ON"
    } else {
        "Hypr · Dash · Vim"
    };
    append_collapsible_section(
        container,
        "keybinds_link",
        "KEYBINDS & VIM",
        kbd_sum,
        &kbd_jump_card,
    );

    let save_paths_btn = Button::builder()
        .label("Save Paths")
        .css_classes(vec!["primary-btn".to_string()])
        .margin_top(4)
        .build();
    {
        let (w_e, p_e, k_e, t_e, rc_e, rp_e) = (
            wp_dir_e.clone(),
            plans_dir_e.clone(),
            kbd_file_e.clone(),
            theme_file_e.clone(),
            rclone_e.clone(),
            repo_e.clone(),
        );
        let rel_t = reload_theme.clone();
        save_paths_btn.connect_clicked(move |b| {
            crate::config::update(|c| {
                c.paths.wallpapers_dir = w_e.text().trim().to_string();
                c.paths.plans_dir = p_e.text().trim().to_string();
                c.paths.keybinds_file = k_e.text().trim().to_string();
                c.paths.theme_conf_file = t_e.text().trim().to_string();
                c.paths.rclone_default_remote = rc_e.text().trim().to_string();
                c.paths.source_repo_dir = rp_e.text().trim().to_string();
            });
            rel_t();
            b.set_label("Saved!");
            let b_r = b.clone();
            glib::timeout_add_local_once(Duration::from_millis(1200), move || {
                b_r.set_label("Save Paths");
            });
        });
    }
    paths_card.append(&save_paths_btn);
    append_collapsible_section(
        container,
        "paths",
        "PATHS & DEFAULTS",
        "6 paths",
        &paths_card,
    );

    if !saved_q.trim().is_empty() {
        apply_settings_filter_query(&saved_q);
    }

    // Restore exact scroll offset after GTK lays out the rebuilt children
    if let Some((sw, v)) = saved_scroll {
        if v > 0.0 {
            glib::idle_add_local_once(move || {
                let adj = sw.vadjustment();
                adj.set_value(v.min((adj.upper() - adj.page_size()).max(0.0)));
            });
        }
    }
}
