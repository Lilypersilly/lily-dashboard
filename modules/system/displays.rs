use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, Box, Button, FlowBox, Label, Orientation, Scale, SelectionMode};
use std::rc::Rc;
use std::time::Duration;

use super::{attach_apply_on_release, clear_box};

pub(super) type MonitorInfo = crate::config::HyprMonitorDetail;

pub(super) fn fetch_displays_snapshot() -> Vec<MonitorInfo> {
    crate::config::list_hypr_monitors()
}

pub(super) fn render_displays_page(
    container: &Box,
    monitors: &[MonitorInfo],
    refresh_cb: &Rc<dyn Fn(&str, bool)>,
    reload_theme: &Rc<dyn Fn()>,
) {
    clear_box(container);

    let hdr = Label::builder()
        .label("CONNECTED MONITORS")
        .halign(Align::Start)
        .css_classes(vec!["fav-group-header".to_string()])
        .build();
    container.append(&hdr);

    if monitors.is_empty() {
        let empty = Label::builder()
            .label("Could not query Hyprland monitors.")
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .build();
        container.append(&empty);
    } else {
        for m in monitors {
            let card = Box::builder()
                .orientation(Orientation::Vertical)
                .spacing(6)
                .css_classes(vec!["plan-check-row".to_string()])
                .build();
            let top_row = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(8)
                .build();
            let col = Box::builder()
                .orientation(Orientation::Vertical)
                .spacing(2)
                .hexpand(true)
                .build();
            let title_str = if m.focused {
                format!("{}  (Focused)", m.name)
            } else {
                m.name.clone()
            };
            let title = Label::builder()
                .label(&title_str)
                .halign(Align::Start)
                .css_classes(vec!["plan-step".to_string()])
                .build();

            let safe_scale = m.scale.max(0.5);
            let (raw_w, raw_h) = if m.transform % 2 == 1 {
                (m.height, m.width)
            } else {
                (m.width, m.height)
            };
            let log_w = ((raw_w as f64) / safe_scale).round() as i64;
            let log_h = ((raw_h as f64) / safe_scale).round() as i64;

            let spec = Label::builder()
                .label(&format!(
                    "{}x{} @ {:.0}Hz  •  {}x{} logical  •  Scale {:.2}  •  WS {}",
                    m.width, m.height, m.refresh, log_w, log_h, m.scale, m.workspace
                ))
                .halign(Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-subnote".to_string()])
                .build();
            col.append(&title);
            col.append(&spec);

            let focus_btn = Button::builder()
                .label("Focus")
                .css_classes(if m.focused {
                    vec!["plan-fmt-btn".to_string(), "active".to_string()]
                } else {
                    vec!["plan-fmt-btn".to_string()]
                })
                .valign(Align::Center)
                .build();
            {
                let mname = m.name.clone();
                let ref_c = refresh_cb.clone();
                focus_btn.connect_clicked(move |_| {
                    crate::config::hypr_focus_monitor(&mname);
                    ref_c("displays", false);
                });
            }

            top_row.append(&col);
            top_row.append(&focus_btn);
            card.append(&top_row);

            // Per-monitor Hyprland scale presets + fine slider
            let scale_hdr = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .build();
            scale_hdr.append(
                &Label::builder()
                    .label("Display Scale")
                    .halign(Align::Start)
                    .hexpand(true)
                    .css_classes(vec!["plan-body".to_string()])
                    .build(),
            );
            let scale_val_lbl = Label::builder()
                .label(&format!("{:.2}x", m.scale))
                .halign(Align::End)
                .css_classes(vec!["fav-score-badge".to_string()])
                .build();
            scale_hdr.append(&scale_val_lbl);
            card.append(&scale_hdr);

            let apply_scale_for_mon: Rc<dyn Fn(f64)> = {
                let mname = m.name.clone();
                let rel_t = reload_theme.clone();
                let ref_s = refresh_cb.clone();
                Rc::new(move |new_scale: f64| {
                    let s = ((new_scale.clamp(0.5, 3.0)) * 100.0).round() / 100.0;
                    crate::config::update(|c| {
                        c.hyprland.monitor_scales.insert(mname.clone(), s);
                    });
                    crate::config::hypr_set_monitor_scale(&mname, s);
                    let rel_later = rel_t.clone();
                    let ref_later = ref_s.clone();
                    glib::timeout_add_local_once(Duration::from_millis(220), move || {
                        rel_later();
                        ref_later("displays", false);
                    });
                })
            };

            let presets_flow = FlowBox::builder()
                .selection_mode(SelectionMode::None)
                .column_spacing(4)
                .row_spacing(4)
                .max_children_per_line(6)
                .build();
            for &(val, lbl) in &[
                (1.0, "1.0"),
                (1.25, "1.25"),
                (1.33, "1.33"),
                (1.5, "1.5"),
                (1.75, "1.75"),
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
                let ap = apply_scale_for_mon.clone();
                pb.connect_clicked(move |_| ap(val));
                presets_flow.insert(&pb, -1);
            }
            card.append(&presets_flow);

            let scale_slider = Scale::with_range(Orientation::Horizontal, 0.75, 2.50, 0.01);
            scale_slider.set_draw_value(false);
            scale_slider.set_hexpand(true);
            scale_slider.set_value(m.scale.clamp(0.75, 2.50));
            scale_slider.set_css_classes(&["music-seek"]);
            super::disable_scale_scroll(&scale_slider);
            {
                let vl = scale_val_lbl.clone();
                scale_slider.connect_value_changed(move |sc| {
                    let s = ((sc.value() * 100.0).round() / 100.0).clamp(0.75, 2.50);
                    vl.set_label(&format!("{:.2}x", s));
                });
            }
            {
                let sc_ref = scale_slider.clone();
                let ap = apply_scale_for_mon.clone();
                attach_apply_on_release(
                    &scale_slider,
                    Rc::new(move || {
                        ap(sc_ref.value());
                    }),
                );
            }
            card.append(&scale_slider);

            container.append(&card);
        }
    }

    let actions_hdr = Label::builder()
        .label("HYPRLAND ACTIONS")
        .halign(Align::Start)
        .css_classes(vec!["fav-group-header".to_string()])
        .margin_top(6)
        .build();
    container.append(&actions_hdr);

    let reload_hypr_btn = Button::builder()
        .label("Reload Hyprland Config")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .hexpand(true)
        .build();
    let ref_h = refresh_cb.clone();
    reload_hypr_btn.connect_clicked(move |_| {
        crate::config::hypr_reload_preserving_overrides();
        ref_h("displays", false);
    });
    container.append(&reload_hypr_btn);
}
