use crate::audio_ctl::{
    self, BUILTIN_PRESETS, EQ_OUTPUT_NAME, EQ_SINK_NAME,
};
use crate::config::{self, EQ_BAND_LABELS};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Box, Button, Entry, FlowBox, Label, MenuButton, Orientation, Popover, Scale,
    SelectionMode,
};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;

use super::{clear_box, disable_scale_scroll};

#[derive(Clone, Debug)]
pub(super) struct AudioDevice {
    pub(super) index: u64,
    pub(super) name: String,
    pub(super) description: String,
    pub(super) volume_pct: f64,
    pub(super) muted: bool,
    pub(super) is_default: bool,
}

#[derive(Clone, Debug)]
pub(super) struct AudioStream {
    index: u64,
    app_name: String,
    app_binary: String,
    media_name: String,
    sink_index: u64,
    sink_name: String,
    volume_pct: f64,
    muted: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct AudioSnapshot {
    pub(super) sinks: Vec<AudioDevice>,
    sources: Vec<AudioDevice>,
    streams: Vec<AudioStream>,
}

pub(super) fn parse_pactl_volume(val: &Value) -> f64 {
    let Some(vol_obj) = val.get("volume").and_then(|v| v.as_object()) else {
        return 0.0;
    };
    let mut sum = 0.0;
    let mut count = 0usize;
    for ch in vol_obj.values() {
        if let Some(pct_str) = ch.get("value_percent").and_then(|v| v.as_str()) {
            if let Ok(num) = pct_str.trim().trim_end_matches('%').parse::<f64>() {
                sum += num;
                count += 1;
            }
        }
    }
    if count > 0 {
        (sum / count as f64).round()
    } else {
        0.0
    }
}

pub(super) fn fetch_audio_snapshot() -> AudioSnapshot {
    let mut snap = AudioSnapshot::default();
    let mut sink_names_by_idx: HashMap<u64, String> = HashMap::new();

    let default_sink = Command::new("pactl")
        .arg("get-default-sink")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();

    let default_source = Command::new("pactl")
        .arg("get-default-source")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();

    if let Ok(out) = Command::new("pactl")
        .args(["-f", "json", "list", "sinks"])
        .output()
    {
        if let Ok(arr) = serde_json::from_slice::<Vec<Value>>(&out.stdout) {
            for item in arr {
                let index = item.get("index").and_then(|v| v.as_u64()).unwrap_or(0);
                let name = item
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if name.is_empty() {
                    continue;
                }
                sink_names_by_idx.insert(index, name.clone());
                let desc = item
                    .get("description")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&name)
                    .to_string();
                let muted = item.get("mute").and_then(|v| v.as_bool()).unwrap_or(false);
                let volume_pct = parse_pactl_volume(&item);
                let is_default = name == default_sink;
                snap.sinks.push(AudioDevice {
                    index,
                    name,
                    description: desc,
                    volume_pct,
                    muted,
                    is_default,
                });
            }
        }
    }

    if let Ok(out) = Command::new("pactl")
        .args(["-f", "json", "list", "sources"])
        .output()
    {
        if let Ok(arr) = serde_json::from_slice::<Vec<Value>>(&out.stdout) {
            for item in arr {
                let index = item.get("index").and_then(|v| v.as_u64()).unwrap_or(0);
                let name = item
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if name.is_empty() || name.ends_with(".monitor") {
                    continue;
                }
                let desc = item
                    .get("description")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&name)
                    .to_string();
                let muted = item.get("mute").and_then(|v| v.as_bool()).unwrap_or(false);
                let volume_pct = parse_pactl_volume(&item);
                let is_default = name == default_source;
                snap.sources.push(AudioDevice {
                    index,
                    name,
                    description: desc,
                    volume_pct,
                    muted,
                    is_default,
                });
            }
        }
    }

    if let Ok(out) = Command::new("pactl")
        .args(["-f", "json", "list", "sink-inputs"])
        .output()
    {
        if let Ok(arr) = serde_json::from_slice::<Vec<Value>>(&out.stdout) {
            for item in arr {
                let Some(index) = item.get("index").and_then(|v| v.as_u64()) else {
                    continue;
                };
                let sink_index = item.get("sink").and_then(|v| v.as_u64()).unwrap_or(0);
                let sink_name = sink_names_by_idx
                    .get(&sink_index)
                    .cloned()
                    .unwrap_or_default();
                let props = item.get("properties");
                let node_name = props
                    .and_then(|p| p.get("node.name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if node_name == EQ_OUTPUT_NAME {
                    continue;
                }
                let app_name = props
                    .and_then(|p| p.get("application.name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("App")
                    .to_string();
                let app_binary = props
                    .and_then(|p| p.get("application.process.binary"))
                    .and_then(|v| v.as_str())
                    .map(audio_ctl::normalize_app_binary)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| audio_ctl::normalize_app_binary(&app_name));
                let media_name = props
                    .and_then(|p| p.get("media.name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let muted = item.get("mute").and_then(|v| v.as_bool()).unwrap_or(false);
                let volume_pct = parse_pactl_volume(&item);
                snap.streams.push(AudioStream {
                    index,
                    app_name,
                    app_binary,
                    media_name,
                    sink_index,
                    sink_name,
                    volume_pct,
                    muted,
                });
            }
        }
    }

    snap
}

fn format_db(db: f64) -> String {
    if db.abs() < 0.05 {
        "0.0".to_string()
    } else if db > 0.0 {
        format!("+{:.1}", db)
    } else {
        format!("{:.1}", db)
    }
}

fn update_eq_db_label(lbl: &Label, db: f64) {
    lbl.set_label(&format_db(db));
    if db.abs() >= 0.05 {
        lbl.add_css_class("active");
    } else {
        lbl.remove_css_class("active");
    }
}

fn build_sink_picker_popover(
    menu_btn: &MenuButton,
    sinks: &[AudioDevice],
    on_select: Rc<dyn Fn(String, String)>,
) {
    let pop = Popover::new();
    let list = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .build();

    for sink in sinks {
        let label = if sink.name == EQ_SINK_NAME {
            format!("[EQ] {}", sink.description)
        } else {
            sink.description.clone()
        };
        let btn = Button::builder()
            .label(&label)
            .css_classes(vec!["fav-item-btn".to_string()])
            .build();
        let s_name = sink.name.clone();
        let s_desc = sink.description.clone();
        let cb = on_select.clone();
        let pop_c = pop.clone();
        btn.connect_clicked(move |_| {
            pop_c.popdown();
            cb(s_name.clone(), s_desc.clone());
        });
        list.append(&btn);
    }

    pop.set_child(Some(&list));
    menu_btn.set_popover(Some(&pop));
}

fn schedule_sound_refresh(refresh_cb: &Rc<dyn Fn(&str, bool)>, delay_ms: u64) {
    let r = refresh_cb.clone();
    glib::timeout_add_local_once(Duration::from_millis(delay_ms), move || {
        r("sound", false);
    });
}

pub(super) fn render_sound_page(
    container: &Box,
    snap: &AudioSnapshot,
    refresh_cb: &Rc<dyn Fn(&str, bool)>,
) {
    clear_box(container);

    // 1. MASTER OUTPUT VOLUME & MUTE
    if let Some(def_sink) = snap.sinks.iter().find(|s| s.is_default) {
        let master_card = Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(6)
            .css_classes(vec!["plan-check-row".to_string()])
            .build();

        let top_row = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .build();
        let title = Label::builder()
            .label("OUTPUT VOLUME")
            .halign(Align::Start)
            .hexpand(true)
            .css_classes(vec!["fav-group-header".to_string()])
            .build();
        let pct_lbl = Label::builder()
            .label(&format!("{:.0}%", def_sink.volume_pct))
            .css_classes(vec!["fav-score-badge".to_string()])
            .build();
        let mute_btn = Button::builder()
            .label(if def_sink.muted { "Muted" } else { "Mute" })
            .css_classes(if def_sink.muted {
                vec!["plan-fmt-btn".to_string(), "active".to_string()]
            } else {
                vec!["plan-fmt-btn".to_string()]
            })
            .build();
        top_row.append(&title);
        top_row.append(&pct_lbl);
        top_row.append(&mute_btn);

        let slider = Scale::with_range(Orientation::Horizontal, 0.0, 150.0, 2.0);
        slider.set_value(def_sink.volume_pct.clamp(0.0, 150.0));
        slider.set_draw_value(false);
        slider.add_css_class("music-seek");
        disable_scale_scroll(&slider);

        let sink_name_s = def_sink.name.clone();
        let pct_s = pct_lbl.clone();
        slider.connect_value_changed(move |sc| {
            let val = sc.value().round() as u32;
            pct_s.set_label(&format!("{}%", val));
            let _ = Command::new("pactl")
                .args(["set-sink-volume", &sink_name_s, &format!("{}%", val)])
                .spawn();
        });

        let sink_name_m = def_sink.name.clone();
        let ref_m = refresh_cb.clone();
        mute_btn.connect_clicked(move |_| {
            let _ = Command::new("pactl")
                .args(["set-sink-mute", &sink_name_m, "toggle"])
                .status();
            ref_m("sound", false);
        });

        master_card.append(&top_row);
        master_card.append(&slider);
        container.append(&master_card);
    }

    // 2. OUTPUT DEVICES (SINKS)
    let out_hdr = Label::builder()
        .label("OUTPUT DEVICES")
        .halign(Align::Start)
        .css_classes(vec!["fav-group-header".to_string()])
        .margin_top(4)
        .build();
    container.append(&out_hdr);

    if snap.sinks.is_empty() {
        let empty = Label::builder()
            .label("No audio outputs found.")
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .build();
        container.append(&empty);
    } else {
        let routes = config::get().audio.app_routes;
        let movable_ids: Vec<u64> = snap
            .streams
            .iter()
            .filter(|st| {
                audio_ctl::find_matching_route(&routes, &st.app_binary, &st.app_name).is_none()
            })
            .map(|st| st.index)
            .collect();

        for sink in &snap.sinks {
            let mut classes = vec!["fav-item-btn".to_string()];
            if sink.is_default {
                classes.push("pinned".to_string());
            }
            let btn = Button::builder().css_classes(classes).hexpand(true).build();
            let row = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(8)
                .build();
            let desc_text = if sink.name == EQ_SINK_NAME {
                format!("[EQ] {}", sink.description)
            } else {
                sink.description.clone()
            };
            let lbl = Label::builder()
                .label(&desc_text)
                .halign(Align::Start)
                .hexpand(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes(vec!["plan-body".to_string()])
                .build();
            let badge = Label::builder()
                .label(if sink.is_default { "ACTIVE" } else { "Select" })
                .css_classes(vec!["fav-score-badge".to_string()])
                .build();
            row.append(&lbl);
            row.append(&badge);
            btn.set_child(Some(&row));

            let s_name = sink.name.clone();
            let ids = movable_ids.clone();
            let ref_c = refresh_cb.clone();
            btn.connect_clicked(move |_| {
                let _ = Command::new("pactl")
                    .args(["set-default-sink", &s_name])
                    .status();
                for id in &ids {
                    let _ = Command::new("pactl")
                        .args(["move-sink-input", &id.to_string(), &s_name])
                        .status();
                }
                ref_c("sound", false);
            });
            container.append(&btn);
        }
    }

    // 3. EQUALIZER (PIPEWIRE)
    render_equalizer_section(container, snap, refresh_cb);

    // 4. PER-APP AUDIO STREAMS
    let apps_hdr = Label::builder()
        .label("APP VOLUMES & ROUTING")
        .halign(Align::Start)
        .css_classes(vec!["fav-group-header".to_string()])
        .margin_top(6)
        .build();
    container.append(&apps_hdr);

    if snap.streams.is_empty() {
        let empty = Label::builder()
            .label("No apps currently playing audio.")
            .halign(Align::Start)
            .css_classes(vec!["plan-subnote".to_string()])
            .build();
        container.append(&empty);
    } else {
        let current_routes = config::get().audio.app_routes;
        for stream in &snap.streams {
            let card = Box::builder()
                .orientation(Orientation::Vertical)
                .spacing(5)
                .css_classes(vec!["plan-check-row".to_string()])
                .build();
            let top = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .build();
            let label_txt = if stream.media_name.is_empty() || stream.media_name == stream.app_name
            {
                stream.app_name.clone()
            } else {
                format!("{} - {}", stream.app_name, stream.media_name)
            };
            let lbl = Label::builder()
                .label(&label_txt)
                .halign(Align::Start)
                .hexpand(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes(vec!["plan-body".to_string()])
                .build();
            top.append(&lbl);

            if !stream.app_binary.is_empty()
                && stream.app_binary != stream.app_name.trim().to_lowercase()
            {
                let bin_badge = Label::builder()
                    .label(&stream.app_binary)
                    .css_classes(vec!["audio-route-chip".to_string()])
                    .build();
                top.append(&bin_badge);
            }

            let pct_lbl = Label::builder()
                .label(&format!("{:.0}%", stream.volume_pct))
                .css_classes(vec!["fav-score-badge".to_string()])
                .build();
            let mute_btn = Button::builder()
                .label(if stream.muted { "Muted" } else { "Mute" })
                .css_classes(if stream.muted {
                    vec!["plan-fmt-btn".to_string(), "active".to_string()]
                } else {
                    vec!["plan-fmt-btn".to_string()]
                })
                .build();
            top.append(&pct_lbl);
            top.append(&mute_btn);

            let slider = Scale::with_range(Orientation::Horizontal, 0.0, 150.0, 2.0);
            slider.set_value(stream.volume_pct.clamp(0.0, 150.0));
            slider.set_draw_value(false);
            slider.add_css_class("music-seek");
            disable_scale_scroll(&slider);

            let idx_str = stream.index.to_string();
            let pct_s = pct_lbl.clone();
            slider.connect_value_changed(move |sc| {
                let val = sc.value().round() as u32;
                pct_s.set_label(&format!("{}%", val));
                let _ = Command::new("pactl")
                    .args(["set-sink-input-volume", &idx_str, &format!("{}%", val)])
                    .spawn();
            });

            let idx_m = stream.index.to_string();
            let ref_m = refresh_cb.clone();
            mute_btn.connect_clicked(move |_| {
                let _ = Command::new("pactl")
                    .args(["set-sink-input-mute", &idx_m, "toggle"])
                    .status();
                ref_m("sound", false);
            });

            // Per-stream output sink selector + Pin Rule button
            let route_row = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .build();
            let cur_sink_desc = snap
                .sinks
                .iter()
                .find(|s| s.index == stream.sink_index || s.name == stream.sink_name)
                .map(|s| {
                    if s.name == EQ_SINK_NAME {
                        format!("[EQ] {}", s.description)
                    } else {
                        s.description.clone()
                    }
                })
                .unwrap_or_else(|| {
                    if stream.sink_name.is_empty() {
                        "Output".to_string()
                    } else {
                        stream.sink_name.clone()
                    }
                });
            let sink_menu_btn = MenuButton::builder()
                .label(&cur_sink_desc)
                .hexpand(true)
                .css_classes(vec!["plan-fmt-btn".to_string()])
                .tooltip_text("Move this stream to another output device")
                .build();
            let is_pinned = audio_ctl::find_matching_route(
                &current_routes,
                &stream.app_binary,
                &stream.app_name,
            )
            .is_some();

            if !snap.sinks.is_empty() {
                let stream_id_str = stream.index.to_string();
                let app_bin = stream.app_binary.clone();
                let ref_s = refresh_cb.clone();
                build_sink_picker_popover(
                    &sink_menu_btn,
                    &snap.sinks,
                    Rc::new(move |target_sink, target_label| {
                        let _ = Command::new("pactl")
                            .args(["move-sink-input", &stream_id_str, &target_sink])
                            .status();
                        if is_pinned && !app_bin.is_empty() {
                            audio_ctl::upsert_app_route(&app_bin, &target_sink, &target_label);
                        }
                        ref_s("sound", false);
                    }),
                );
            }

            let pin_btn = Button::builder()
                .label(if is_pinned { "Pinned" } else { "Pin Rule" })
                .css_classes(if is_pinned {
                    vec!["plan-fmt-btn".to_string(), "active".to_string()]
                } else {
                    vec!["plan-fmt-btn".to_string()]
                })
                .tooltip_text("Remember this app's output sink automatically")
                .build();
            {
                let bin_key = if stream.app_binary.is_empty() {
                    audio_ctl::normalize_app_binary(&stream.app_name)
                } else {
                    stream.app_binary.clone()
                };
                let target_sink = stream.sink_name.clone();
                let target_label = cur_sink_desc.clone();
                let ref_p = refresh_cb.clone();
                pin_btn.connect_clicked(move |_| {
                    if is_pinned {
                        audio_ctl::remove_app_route(&bin_key);
                    } else if !bin_key.is_empty() && !target_sink.is_empty() {
                        audio_ctl::upsert_app_route(&bin_key, &target_sink, &target_label);
                    }
                    ref_p("sound", false);
                });
            }

            route_row.append(&sink_menu_btn);
            route_row.append(&pin_btn);

            card.append(&top);
            card.append(&slider);
            card.append(&route_row);
            container.append(&card);
        }
    }

    // 5. AUTO-ROUTING RULES
    render_routing_rules_section(container, snap, refresh_cb);

    // 6. INPUT DEVICES (MICROPHONES)
    let in_hdr = Label::builder()
        .label("INPUT DEVICES (MICROPHONES)")
        .halign(Align::Start)
        .css_classes(vec!["fav-group-header".to_string()])
        .margin_top(6)
        .build();
    container.append(&in_hdr);

    if let Some(def_src) = snap.sources.iter().find(|s| s.is_default) {
        let mic_card = Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(6)
            .css_classes(vec!["plan-check-row".to_string()])
            .build();
        let top_row = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .build();
        let lbl = Label::builder()
            .label(&def_src.description)
            .halign(Align::Start)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(vec!["plan-body".to_string()])
            .build();
        let pct_lbl = Label::builder()
            .label(&format!("{:.0}%", def_src.volume_pct))
            .css_classes(vec!["fav-score-badge".to_string()])
            .build();
        let mute_btn = Button::builder()
            .label(if def_src.muted { "Muted" } else { "Mute" })
            .css_classes(if def_src.muted {
                vec!["plan-fmt-btn".to_string(), "active".to_string()]
            } else {
                vec!["plan-fmt-btn".to_string()]
            })
            .build();
        top_row.append(&lbl);
        top_row.append(&pct_lbl);
        top_row.append(&mute_btn);

        let slider = Scale::with_range(Orientation::Horizontal, 0.0, 100.0, 2.0);
        slider.set_value(def_src.volume_pct.clamp(0.0, 100.0));
        slider.set_draw_value(false);
        slider.add_css_class("music-seek");
        disable_scale_scroll(&slider);

        let src_name_s = def_src.name.clone();
        let pct_s = pct_lbl.clone();
        slider.connect_value_changed(move |sc| {
            let val = sc.value().round() as u32;
            pct_s.set_label(&format!("{}%", val));
            let _ = Command::new("pactl")
                .args(["set-source-volume", &src_name_s, &format!("{}%", val)])
                .spawn();
        });

        let src_name_m = def_src.name.clone();
        let ref_m = refresh_cb.clone();
        mute_btn.connect_clicked(move |_| {
            let _ = Command::new("pactl")
                .args(["set-source-mute", &src_name_m, "toggle"])
                .status();
            ref_m("sound", false);
        });

        mic_card.append(&top_row);
        mic_card.append(&slider);
        container.append(&mic_card);
    }

    for src in &snap.sources {
        if src.is_default {
            continue;
        }
        let btn = Button::builder()
            .css_classes(vec!["fav-item-btn".to_string()])
            .hexpand(true)
            .build();
        let row = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .build();
        let lbl = Label::builder()
            .label(&src.description)
            .halign(Align::Start)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(vec!["plan-body".to_string()])
            .build();
        let badge = Label::builder()
            .label("Use Mic")
            .css_classes(vec!["fav-score-badge".to_string()])
            .build();
        row.append(&lbl);
        row.append(&badge);
        btn.set_child(Some(&row));

        let s_name = src.name.clone();
        let ref_c = refresh_cb.clone();
        btn.connect_clicked(move |_| {
            let _ = Command::new("pactl")
                .args(["set-default-source", &s_name])
                .status();
            ref_c("sound", false);
        });
        container.append(&btn);
    }
}

fn render_equalizer_section(
    container: &Box,
    snap: &AudioSnapshot,
    refresh_cb: &Rc<dyn Fn(&str, bool)>,
) {
    let eq_cfg = config::get().audio.eq;
    let status = audio_ctl::eq_runtime_status();

    let hdr_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .margin_top(6)
        .build();
    let eq_hdr = Label::builder()
        .label("EQUALIZER (PIPEWIRE)")
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(vec!["fav-group-header".to_string()])
        .build();
    let status_text = if !status.available {
        "Unavailable"
    } else if status.running {
        "Active"
    } else if eq_cfg.enabled {
        "Starting"
    } else {
        "Off"
    };
    let status_badge = Label::builder()
        .label(status_text)
        .css_classes(vec!["fav-score-badge".to_string()])
        .build();
    hdr_row.append(&eq_hdr);
    hdr_row.append(&status_badge);
    container.append(&hdr_row);

    let eq_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(8)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    // Top controls: EQ Enable toggle + Physical Target Sink MenuButton
    let physical_sinks: Vec<AudioDevice> = snap
        .sinks
        .iter()
        .filter(|s| s.name != EQ_SINK_NAME)
        .cloned()
        .collect();

    let top_controls = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let toggle_btn = Button::builder()
        .label(if eq_cfg.enabled { "EQ: ON" } else { "EQ: OFF" })
        .sensitive(status.available)
        .css_classes(if eq_cfg.enabled {
            vec!["plan-fmt-btn".to_string(), "active".to_string()]
        } else {
            vec!["plan-fmt-btn".to_string()]
        })
        .tooltip_text("Enable or disable the PipeWire filter-chain virtual EQ sink")
        .build();

    let cur_target_label = physical_sinks
        .iter()
        .find(|s| s.name == eq_cfg.target_sink || s.name == status.target_sink)
        .map(|s| s.description.clone())
        .unwrap_or_else(|| {
            if eq_cfg.target_sink.is_empty() {
                "Target: Auto (Default Sink)".to_string()
            } else {
                eq_cfg.target_sink.clone()
            }
        });
    let target_btn = MenuButton::builder()
        .label(&cur_target_label)
        .hexpand(true)
        .sensitive(!physical_sinks.is_empty())
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Physical output device fed by lily-eq-output")
        .build();

    if !physical_sinks.is_empty() {
        let ref_t = refresh_cb.clone();
        build_sink_picker_popover(
            &target_btn,
            &physical_sinks,
            Rc::new(move |sink_name, _| {
                let ref_bg = ref_t.clone();
                std::thread::spawn(move || {
                    let _ = audio_ctl::set_eq_target_sink(&sink_name);
                });
                schedule_sound_refresh(&ref_bg, 650);
            }),
        );
    }

    {
        let next_en = !eq_cfg.enabled;
        let ref_e = refresh_cb.clone();
        let st_lbl = status_badge.clone();
        toggle_btn.connect_clicked(move |b| {
            b.set_sensitive(false);
            st_lbl.set_label(if next_en { "Starting..." } else { "Stopping..." });
            std::thread::spawn(move || {
                let _ = audio_ctl::set_eq_enabled(next_en);
            });
            schedule_sound_refresh(&ref_e, 650);
        });
    }

    top_controls.append(&toggle_btn);
    top_controls.append(&target_btn);
    eq_card.append(&top_controls);

    // Coalesced timers + programmatic update guard for the 6 band sliders
    let suppress_cb = Rc::new(Cell::new(false));
    let pw_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let flush_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    let band_sliders: Rc<RefCell<Vec<(Scale, Label)>>> = Rc::new(RefCell::new(Vec::new()));
    let preset_buttons: Rc<RefCell<Vec<(String, Button)>>> = Rc::new(RefCell::new(Vec::new()));

    let apply_gains_ui: Rc<dyn Fn([f64; 6], &str, bool)> = {
        let sup = suppress_cb.clone();
        let sliders_r = band_sliders.clone();
        let pbtns_r = preset_buttons.clone();
        Rc::new(move |gains: [f64; 6], preset_key: &str, persist: bool| {
            sup.set(true);
            for (idx, (sc, lbl)) in sliders_r.borrow().iter().enumerate() {
                let g = gains[idx].clamp(-12.0, 12.0);
                sc.set_value(g);
                update_eq_db_label(lbl, g);
            }
            sup.set(false);

            for (key, btn) in pbtns_r.borrow().iter() {
                if key == preset_key {
                    btn.add_css_class("active");
                } else {
                    btn.remove_css_class("active");
                }
            }

            if persist {
                let p_name = preset_key.to_string();
                config::update(|c| {
                    c.audio.eq.preset = p_name;
                    c.audio.eq.gains_db = gains;
                });
                std::thread::spawn(move || {
                    let _ = audio_ctl::apply_eq_gains_live(gains);
                });
            }
        })
    };

    // Preset FlowBox
    let preset_flow = FlowBox::builder()
        .selection_mode(SelectionMode::None)
        .column_spacing(4)
        .row_spacing(4)
        .homogeneous(false)
        .build();

    for preset in BUILTIN_PRESETS {
        let is_active = eq_cfg.preset == preset.key;
        let btn = Button::builder()
            .label(preset.label)
            .css_classes(if is_active {
                vec!["plan-fmt-btn".to_string(), "active".to_string()]
            } else {
                vec!["plan-fmt-btn".to_string()]
            })
            .build();
        let apply_c = apply_gains_ui.clone();
        let g = preset.gains_db;
        let k = preset.key;
        btn.connect_clicked(move |_| {
            apply_c(g, k, true);
        });
        preset_buttons
            .borrow_mut()
            .push((preset.key.to_string(), btn.clone()));
        preset_flow.insert(&btn, -1);
    }

    let mut custom_names: Vec<String> = eq_cfg.custom_presets.keys().cloned().collect();
    custom_names.sort();
    for cname in custom_names {
        let Some(&cgains) = eq_cfg.custom_presets.get(&cname) else {
            continue;
        };
        let chip = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(2)
            .build();
        let is_active = eq_cfg.preset == cname;
        let btn = Button::builder()
            .label(&cname)
            .css_classes(if is_active {
                vec!["plan-fmt-btn".to_string(), "active".to_string()]
            } else {
                vec!["plan-fmt-btn".to_string()]
            })
            .build();
        {
            let apply_c = apply_gains_ui.clone();
            let k = cname.clone();
            btn.connect_clicked(move |_| {
                apply_c(cgains, &k, true);
            });
        }
        let del_btn = Button::builder()
            .label("×")
            .css_classes(vec!["plan-line-del-btn".to_string()])
            .tooltip_text("Delete custom preset")
            .build();
        {
            let k = cname.clone();
            let ref_d = refresh_cb.clone();
            del_btn.connect_clicked(move |_| {
                config::update(|c| {
                    c.audio.eq.custom_presets.remove(&k);
                    if c.audio.eq.preset == k {
                        c.audio.eq.preset = "custom".to_string();
                    }
                });
                ref_d("sound", false);
            });
        }
        preset_buttons.borrow_mut().push((cname, btn.clone()));
        chip.append(&btn);
        chip.append(&del_btn);
        preset_flow.insert(&chip, -1);
    }

    eq_card.append(&preset_flow);

    // 6-Band Vertical EQ Faders
    let eq_rack = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(4)
        .css_classes(vec!["eq-rack".to_string()])
        .build();

    let ruler_col = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .css_classes(vec!["eq-ruler-col".to_string()])
        .build();
    let ruler_top = Label::builder()
        .label("dB")
        .halign(Align::End)
        .css_classes(vec!["eq-ruler-unit".to_string()])
        .build();
    let ruler_ticks = Box::builder()
        .orientation(Orientation::Vertical)
        .height_request(136)
        .margin_top(2)
        .margin_bottom(2)
        .build();
    let tick_pos = Label::builder()
        .label("+12")
        .halign(Align::End)
        .valign(Align::Start)
        .css_classes(vec!["eq-ruler-tick".to_string()])
        .build();
    let tick_zero = Label::builder()
        .label("0")
        .halign(Align::End)
        .vexpand(true)
        .valign(Align::Center)
        .css_classes(vec!["eq-ruler-tick".to_string(), "eq-ruler-zero".to_string()])
        .build();
    let tick_neg = Label::builder()
        .label("-12")
        .halign(Align::End)
        .valign(Align::End)
        .css_classes(vec!["eq-ruler-tick".to_string()])
        .build();
    ruler_ticks.append(&tick_pos);
    ruler_ticks.append(&tick_zero);
    ruler_ticks.append(&tick_neg);
    let ruler_bot = Label::builder()
        .label("Hz")
        .halign(Align::End)
        .css_classes(vec!["eq-ruler-unit".to_string()])
        .build();
    ruler_col.append(&ruler_top);
    ruler_col.append(&ruler_ticks);
    ruler_col.append(&ruler_bot);

    let bands_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(2)
        .homogeneous(true)
        .hexpand(true)
        .build();

    for idx in 0..6 {
        let col = Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(4)
            .hexpand(true)
            .css_classes(vec!["eq-band-col".to_string()])
            .build();

        let init_gain = eq_cfg.gains_db[idx].clamp(-12.0, 12.0);
        let db_lbl = Label::builder()
            .halign(Align::Center)
            .width_chars(5)
            .css_classes(vec!["eq-db-badge".to_string()])
            .build();
        update_eq_db_label(&db_lbl, init_gain);

        let slider = Scale::with_range(Orientation::Vertical, -12.0, 12.0, 0.5);
        slider.set_inverted(true);
        slider.set_value(init_gain);
        slider.set_draw_value(false);
        slider.set_size_request(-1, 136);
        slider.set_halign(Align::Center);
        slider.add_css_class("eq-fader");
        slider.add_mark(0.0, gtk4::PositionType::Left, None);
        slider.add_mark(0.0, gtk4::PositionType::Right, None);
        slider.set_tooltip_text(Some(&format!(
            "{} band (-12 to +12 dB, double-click to reset)",
            EQ_BAND_LABELS[idx]
        )));
        disable_scale_scroll(&slider);

        {
            let dbl = gtk4::GestureClick::new();
            dbl.set_button(1);
            dbl.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let sc_r = slider.clone();
            dbl.connect_pressed(move |gesture, n_press, _, _| {
                if n_press == 2 {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    sc_r.set_value(0.0);
                }
            });
            slider.add_controller(dbl);
        }

        let freq_lbl = Label::builder()
            .label(EQ_BAND_LABELS[idx])
            .halign(Align::Center)
            .css_classes(vec!["eq-band-label".to_string()])
            .build();

        {
            let sup = suppress_cb.clone();
            let db_c = db_lbl.clone();
            let pw_t = pw_timer.clone();
            let fl_t = flush_timer.clone();
            let pbtns_r = preset_buttons.clone();
            slider.connect_value_changed(move |sc| {
                if sup.get() {
                    return;
                }
                let val = (sc.value() * 2.0).round() / 2.0;
                update_eq_db_label(&db_c, val);

                for (_, b) in pbtns_r.borrow().iter() {
                    b.remove_css_class("active");
                }

                let updated = config::update_in_memory(|c| {
                    c.audio.eq.gains_db[idx] = val.clamp(-12.0, 12.0);
                    c.audio.eq.preset = "custom".to_string();
                });

                if let Some(id) = pw_t.borrow_mut().take() {
                    id.remove();
                }
                let pw_t_inner = pw_t.clone();
                let gains_snap = updated.audio.eq.gains_db;
                *pw_t.borrow_mut() = Some(glib::timeout_add_local_once(
                    Duration::from_millis(40),
                    move || {
                        *pw_t_inner.borrow_mut() = None;
                        std::thread::spawn(move || {
                            let _ = audio_ctl::apply_eq_gains_live(gains_snap);
                        });
                    },
                ));

                if let Some(id) = fl_t.borrow_mut().take() {
                    id.remove();
                }
                let fl_t_inner = fl_t.clone();
                *fl_t.borrow_mut() = Some(glib::timeout_add_local_once(
                    Duration::from_millis(400),
                    move || {
                        *fl_t_inner.borrow_mut() = None;
                        config::flush_to_disk();
                    },
                ));
            });
        }

        band_sliders
            .borrow_mut()
            .push((slider.clone(), db_lbl.clone()));
        col.append(&db_lbl);
        col.append(&slider);
        col.append(&freq_lbl);
        bands_row.append(&col);
    }

    eq_rack.append(&ruler_col);
    eq_rack.append(&bands_row);
    eq_card.append(&eq_rack);

    // Save custom preset row
    let save_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let preset_entry = Entry::builder()
        .placeholder_text("Save curve as preset...")
        .hexpand(true)
        .build();
    let save_btn = Button::builder()
        .label("Save")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .build();
    {
        let entry_c = preset_entry.clone();
        let ref_s = refresh_cb.clone();
        save_btn.connect_clicked(move |_| {
            let name = entry_c.text().trim().to_string();
            if name.is_empty() {
                return;
            }
            config::update(|c| {
                let cur_gains = c.audio.eq.gains_db;
                c.audio.eq.custom_presets.insert(name.clone(), cur_gains);
                c.audio.eq.preset = name.clone();
            });
            ref_s("sound", false);
        });
    }
    save_row.append(&preset_entry);
    save_row.append(&save_btn);
    eq_card.append(&save_row);

    container.append(&eq_card);
}

fn render_routing_rules_section(
    container: &Box,
    snap: &AudioSnapshot,
    refresh_cb: &Rc<dyn Fn(&str, bool)>,
) {
    let hdr_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .margin_top(6)
        .build();
    let hdr = Label::builder()
        .label("AUTO-ROUTING RULES")
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(vec!["fav-group-header".to_string()])
        .build();
    let apply_btn = Button::builder()
        .label("Apply Now")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Move matching running streams to their configured target sinks")
        .build();
    {
        let ref_a = refresh_cb.clone();
        apply_btn.connect_clicked(move |_| {
            std::thread::spawn(|| {
                let _ = audio_ctl::apply_all_routes_now();
            });
            schedule_sound_refresh(&ref_a, 220);
        });
    }
    hdr_row.append(&hdr);
    hdr_row.append(&apply_btn);
    container.append(&hdr_row);

    let rules_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(6)
        .css_classes(vec!["plan-check-row".to_string()])
        .build();

    let routes = config::get().audio.app_routes;
    if routes.is_empty() {
        rules_card.append(
            &Label::builder()
                .label("No per-app routing rules yet. Pin an active app above or add a binary below.")
                .halign(Align::Start)
                .wrap(true)
                .xalign(0.0)
                .css_classes(vec!["plan-subnote".to_string()])
                .build(),
        );
    } else {
        for rule in &routes {
            let row = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .build();
            let bin_lbl = Label::builder()
                .label(&rule.app_binary)
                .halign(Align::Start)
                .width_chars(11)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes(vec!["plan-body".to_string()])
                .build();

            let toggle_btn = Button::builder()
                .label(if rule.enabled { "ON" } else { "OFF" })
                .css_classes(if rule.enabled {
                    vec!["plan-fmt-btn".to_string(), "active".to_string()]
                } else {
                    vec!["plan-fmt-btn".to_string()]
                })
                .build();
            {
                let bin_c = rule.app_binary.clone();
                let next_en = !rule.enabled;
                let ref_t = refresh_cb.clone();
                toggle_btn.connect_clicked(move |_| {
                    audio_ctl::toggle_app_route(&bin_c, next_en);
                    schedule_sound_refresh(&ref_t, 180);
                });
            }

            let online_sink = snap.sinks.iter().find(|s| s.name == rule.target_sink);
            let sink_disp = online_sink
                .map(|s| s.description.clone())
                .unwrap_or_else(|| {
                    if rule.target_label.is_empty() {
                        rule.target_sink.clone()
                    } else {
                        rule.target_label.clone()
                    }
                });
            let sink_btn = MenuButton::builder()
                .label(&sink_disp)
                .hexpand(true)
                .css_classes(vec!["plan-fmt-btn".to_string()])
                .build();
            if !snap.sinks.is_empty() {
                let bin_c = rule.app_binary.clone();
                let ref_s = refresh_cb.clone();
                build_sink_picker_popover(
                    &sink_btn,
                    &snap.sinks,
                    Rc::new(move |s_name, s_label| {
                        audio_ctl::upsert_app_route(&bin_c, &s_name, &s_label);
                        schedule_sound_refresh(&ref_s, 180);
                    }),
                );
            }

            row.append(&bin_lbl);
            row.append(&toggle_btn);
            row.append(&sink_btn);

            if online_sink.is_none() {
                row.append(
                    &Label::builder()
                        .label("(offline)")
                        .css_classes(vec!["plan-subnote".to_string()])
                        .build(),
                );
            }

            let del_btn = Button::builder()
                .label("×")
                .css_classes(vec!["plan-line-del-btn".to_string()])
                .tooltip_text("Remove routing rule")
                .build();
            {
                let bin_c = rule.app_binary.clone();
                let ref_d = refresh_cb.clone();
                del_btn.connect_clicked(move |_| {
                    audio_ctl::remove_app_route(&bin_c);
                    ref_d("sound", false);
                });
            }
            row.append(&del_btn);
            rules_card.append(&row);
        }
    }

    // Bottom quick-add row
    let add_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .margin_top(2)
        .build();
    let bin_entry = Entry::builder()
        .placeholder_text("App binary (e.g. firefox, mpv)")
        .hexpand(true)
        .build();

    let default_target = snap
        .sinks
        .iter()
        .find(|s| s.is_default)
        .or_else(|| snap.sinks.first())
        .cloned();
    let selected_sink: Rc<RefCell<Option<(String, String)>>> = Rc::new(RefCell::new(
        default_target
            .as_ref()
            .map(|s| (s.name.clone(), s.description.clone())),
    ));

    let sink_pick_btn = MenuButton::builder()
        .label(
            default_target
                .as_ref()
                .map(|s| s.description.as_str())
                .unwrap_or("Pick Sink"),
        )
        .sensitive(!snap.sinks.is_empty())
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .build();

    if !snap.sinks.is_empty() {
        let sel_c = selected_sink.clone();
        let btn_c = sink_pick_btn.clone();
        build_sink_picker_popover(
            &sink_pick_btn,
            &snap.sinks,
            Rc::new(move |s_name, s_label| {
                *sel_c.borrow_mut() = Some((s_name, s_label.clone()));
                btn_c.set_label(&s_label);
            }),
        );
    }

    let add_btn = Button::builder()
        .label("+ Rule")
        .sensitive(!snap.sinks.is_empty())
        .css_classes(vec!["fav-item-btn".to_string(), "pinned".to_string()])
        .build();
    {
        let entry_c = bin_entry.clone();
        let sel_c = selected_sink.clone();
        let ref_add = refresh_cb.clone();
        add_btn.connect_clicked(move |_| {
            let bin = entry_c.text().trim().to_string();
            let Some((s_name, s_label)) = sel_c.borrow().clone() else {
                return;
            };
            if bin.is_empty() {
                return;
            }
            audio_ctl::upsert_app_route(&bin, &s_name, &s_label);
            schedule_sound_refresh(&ref_add, 180);
        });
    }

    add_row.append(&bin_entry);
    add_row.append(&sink_pick_btn);
    add_row.append(&add_btn);
    rules_card.append(&add_row);

    container.append(&rules_card);
}
