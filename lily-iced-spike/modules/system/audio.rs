use iced::alignment;
use iced::futures::SinkExt;
use iced::widget::{
    column, container, mouse_area, row, slider, stack, text, vertical_slider, Row, Space,
};
use iced::{border, stream, Alignment, Background, Element, Length, Padding, Task};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::chrome::spawn_blocking_task;
use crate::core::audio_ctl::{
    self, EqRuntimeStatus, BUILTIN_PRESETS, EQ_OUTPUT_NAME, EQ_SINK_NAME,
};
use crate::core::config::{self, EQ_BAND_LABELS};
use crate::core::module::ModuleContext;
use crate::style::frame::{FrameStyle, PerSideBorders, SideBorder, StyledFrame};
use crate::style::widgets::{
    fav_item_btn, line_del_btn, plan_fmt_btn, popover_card, score_badge, section_header, subnote,
    sys_card, themed_input, themed_scrollable,
};
use crate::style::StyleTokens;

#[derive(Clone, Debug, PartialEq)]
pub struct AudioDevice {
    pub index: u64,
    pub name: String,
    pub description: String,
    pub volume_pct: f64,
    pub muted: bool,
    pub is_default: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AudioStream {
    pub index: u64,
    pub app_name: String,
    pub app_binary: String,
    pub media_name: String,
    pub sink_index: u64,
    pub sink_name: String,
    pub volume_pct: f64,
    pub muted: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioSnapshot {
    pub sinks: Vec<AudioDevice>,
    pub sources: Vec<AudioDevice>,
    pub streams: Vec<AudioStream>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SinkPickerTarget {
    EqTarget,
    Stream {
        stream_id: u64,
        app_binary: String,
        is_pinned: bool,
    },
    RouteRule {
        app_binary: String,
    },
    NewRuleSink,
}

#[derive(Clone, Debug)]
pub enum AudioMsg {
    Refresh,
    SnapshotLoaded {
        gen: u64,
        snap: AudioSnapshot,
        eq_status: EqRuntimeStatus,
    },
    SubscribeEvent(u64),
    MasterVolumeChanged(String, f64),
    MasterVolumeReleased(String),
    ToggleMasterMute(String),
    SelectDefaultSink {
        sink_name: String,
        movable_stream_ids: Vec<u64>,
    },
    StreamVolumeChanged(u64, f64),
    StreamVolumeReleased(u64),
    ToggleStreamMute(u64),
    TogglePinStream {
        app_binary: String,
        target_sink: String,
        target_label: String,
        currently_pinned: bool,
    },
    SourceVolumeChanged(String, f64),
    SourceVolumeReleased(String),
    ToggleSourceMute(String),
    SelectDefaultSource(String),
    ToggleEq(bool),
    SelectEqPreset {
        key: String,
        gains: [f64; 6],
    },
    DeleteCustomPreset(String),
    EqBandChanged(usize, f64),
    EqBandReleased,
    EqBandReset(usize),
    EqDebouncePw(u64, [f64; 6]),
    EqDebounceFlush(u64),
    EqPresetInputChanged(String),
    EqSaveCustomPreset,
    ApplyAllRoutes,
    ToggleAppRoute {
        app_binary: String,
        enabled: bool,
    },
    RemoveAppRoute(String),
    NewRuleBinaryChanged(String),
    AddNewRule,
    OpenSinkPicker(SinkPickerTarget),
    CloseSinkPicker,
    PickSink {
        sink_name: String,
        sink_desc: String,
    },
    DelayedRefresh {
        gen: u64,
        delay_ms: u64,
    },
    ActionDone(Option<String>),
}

// =============================================================================
// EVENT-DRIVEN `pactl subscribe` STREAM (0% idle CPU, clean cancel on hide)
// =============================================================================

static AUDIO_SUB_PROCS: OnceLock<Mutex<HashMap<u64, Arc<Mutex<Option<Child>>>>>> = OnceLock::new();

fn audio_sub_registry() -> &'static Mutex<HashMap<u64, Arc<Mutex<Option<Child>>>>> {
    AUDIO_SUB_PROCS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn kill_audio_sub_gen(gen: u64) {
    let slot = audio_sub_registry()
        .lock()
        .ok()
        .and_then(|mut map| map.remove(&gen));
    if let Some(slot) = slot {
        if let Ok(mut guard) = slot.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

pub fn kill_all_audio_subscribe() {
    let slots: Vec<Arc<Mutex<Option<Child>>>> = audio_sub_registry()
        .lock()
        .ok()
        .map(|mut map| map.drain().map(|(_, v)| v).collect())
        .unwrap_or_default();
    for slot in slots {
        if let Ok(mut guard) = slot.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AudioSubKey {
    pub gen: u64,
}

struct AudioSubDropGuard {
    gen: u64,
}

impl Drop for AudioSubDropGuard {
    fn drop(&mut self) {
        kill_audio_sub_gen(self.gen);
    }
}

pub fn audio_subscribe_stream(
    key: &AudioSubKey,
) -> impl iced::futures::Stream<Item = AudioMsg> {
    let gen = key.gen;
    stream::channel(
        32,
        move |mut output: iced::futures::channel::mpsc::Sender<AudioMsg>| async move {
            let _drop_guard = AudioSubDropGuard { gen };
            let (tx, mut rx) = iced::futures::channel::mpsc::unbounded::<AudioMsg>();

            std::thread::spawn(move || {
                let Ok(mut child) = Command::new("pactl")
                    .arg("subscribe")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                else {
                    return;
                };

                let stdout = child.stdout.take();
                let slot = Arc::new(Mutex::new(Some(child)));
                if let Ok(mut map) = audio_sub_registry().lock() {
                    map.insert(gen, Arc::clone(&slot));
                }

                if let Some(out) = stdout {
                    let reader = BufReader::new(out);
                    for line in reader.lines().map_while(Result::ok) {
                        let lower = line.to_ascii_lowercase();
                        if lower.contains("on sink")
                            || lower.contains("on source")
                            || lower.contains("on server")
                        {
                            if tx.unbounded_send(AudioMsg::SubscribeEvent(gen)).is_err() {
                                break;
                            }
                        }
                    }
                }

                kill_audio_sub_gen(gen);
            });

            use iced::futures::StreamExt;
            while let Some(msg) = rx.next().await {
                if output.send(msg).await.is_err() {
                    break;
                }
            }
        },
    )
}

// =============================================================================
// STATE & UPDATE
// =============================================================================

#[derive(Clone, Debug)]
pub struct AudioState {
    pub snapshot: AudioSnapshot,
    pub eq_status: EqRuntimeStatus,
    eq_toggling_label: Option<&'static str>,
    eq_preset_input: String,
    new_rule_binary: String,
    new_rule_sink: Option<(String, String)>,
    pub active_sink_picker: Option<SinkPickerTarget>,
    dragging_master: bool,
    dragging_source: bool,
    dragging_streams: HashSet<u64>,
    eq_pw_gen: u64,
    eq_flush_gen: u64,
    refresh_in_flight: bool,
    refresh_queued: bool,
    pub sub_gen: u64,
    gen: u64,
    pub status_note: Option<String>,
}

impl Default for AudioState {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioState {
    pub fn new() -> Self {
        Self {
            snapshot: AudioSnapshot::default(),
            eq_status: audio_ctl::eq_runtime_status(),
            eq_toggling_label: None,
            eq_preset_input: String::new(),
            new_rule_binary: String::new(),
            new_rule_sink: None,
            active_sink_picker: None,
            dragging_master: false,
            dragging_source: false,
            dragging_streams: HashSet::new(),
            eq_pw_gen: 0,
            eq_flush_gen: 0,
            refresh_in_flight: false,
            refresh_queued: false,
            sub_gen: 1,
            gen: 1,
            status_note: None,
        }
    }

    pub fn invalidate(&mut self) {
        self.active_sink_picker = None;
        self.dragging_master = false;
        self.dragging_source = false;
        self.dragging_streams.clear();
        self.refresh_in_flight = false;
        self.refresh_queued = false;
        self.gen = self.gen.wrapping_add(1);
        self.sub_gen = self.sub_gen.wrapping_add(1);
        kill_all_audio_subscribe();
    }

    pub fn trigger_refresh(&mut self) -> Task<AudioMsg> {
        if self.refresh_in_flight {
            self.refresh_queued = true;
            return Task::none();
        }
        self.refresh_in_flight = true;
        let gen = self.gen;
        spawn_blocking_task(move || {
            let snap = fetch_audio_snapshot();
            let eq_status = audio_ctl::eq_runtime_status();
            AudioMsg::SnapshotLoaded {
                gen,
                snap,
                eq_status,
            }
        })
    }

    fn schedule_delayed_refresh(&self, delay_ms: u64) -> Task<AudioMsg> {
        let gen = self.gen;
        spawn_blocking_task(move || {
            std::thread::sleep(Duration::from_millis(delay_ms));
            AudioMsg::DelayedRefresh { gen, delay_ms }
        })
    }

    pub fn quick_status_label(&self) -> String {
        if let Some(def) = self.snapshot.sinks.iter().find(|s| s.is_default) {
            let mute_tag = if def.muted { " [MUTED]" } else { "" };
            format!(
                "Audio: {:.0}%{} - {}",
                def.volume_pct, mute_tag, def.description
            )
        } else {
            "Audio: No output device".to_string()
        }
    }

    pub fn update(&mut self, msg: AudioMsg, ctx: &mut ModuleContext<'_>) -> Task<AudioMsg> {
        match msg {
            AudioMsg::Refresh => self.trigger_refresh(),
            AudioMsg::SnapshotLoaded {
                gen,
                snap,
                eq_status,
            } => {
                if gen != self.gen {
                    return Task::none();
                }
                self.refresh_in_flight = false;
                self.snapshot = snap;
                self.eq_status = eq_status;
                self.eq_toggling_label = None;

                if let Some((ref cur_sink, _)) = self.new_rule_sink {
                    if !self.snapshot.sinks.iter().any(|s| &s.name == cur_sink) {
                        self.new_rule_sink = None;
                    }
                }
                if self.new_rule_sink.is_none() {
                    if let Some(def) = self
                        .snapshot
                        .sinks
                        .iter()
                        .find(|s| s.is_default)
                        .or_else(|| self.snapshot.sinks.first())
                    {
                        self.new_rule_sink = Some((def.name.clone(), def.description.clone()));
                    }
                }

                if self.refresh_queued {
                    self.refresh_queued = false;
                    return self.trigger_refresh();
                }
                Task::none()
            }
            AudioMsg::SubscribeEvent(sub_gen) => {
                if sub_gen != self.sub_gen {
                    return Task::none();
                }
                if self.dragging_master
                    || self.dragging_source
                    || !self.dragging_streams.is_empty()
                {
                    return Task::none();
                }
                self.trigger_refresh()
            }
            AudioMsg::MasterVolumeChanged(sink_name, val) => {
                self.dragging_master = true;
                let clamped = val.round().clamp(0.0, 150.0);
                if let Some(s) = self.snapshot.sinks.iter_mut().find(|s| s.name == sink_name) {
                    s.volume_pct = clamped;
                }
                let pct = format!("{}%", clamped as u32);
                spawn_blocking_task(move || {
                    let _ = Command::new("pactl")
                        .args(["set-sink-volume", &sink_name, &pct])
                        .status();
                    AudioMsg::ActionDone(None)
                })
            }
            AudioMsg::MasterVolumeReleased(_sink_name) => {
                self.dragging_master = false;
                self.trigger_refresh()
            }
            AudioMsg::ToggleMasterMute(sink_name) => {
                ctx.play_sound("button_click");
                spawn_blocking_task(move || {
                    let _ = Command::new("pactl")
                        .args(["set-sink-mute", &sink_name, "toggle"])
                        .status();
                    AudioMsg::Refresh
                })
            }
            AudioMsg::SelectDefaultSink {
                sink_name,
                movable_stream_ids,
            } => {
                ctx.play_sound("button_click");
                spawn_blocking_task(move || {
                    let _ = Command::new("pactl")
                        .args(["set-default-sink", &sink_name])
                        .status();
                    for id in movable_stream_ids {
                        let _ = Command::new("pactl")
                            .args(["move-sink-input", &id.to_string(), &sink_name])
                            .status();
                    }
                    AudioMsg::Refresh
                })
            }
            AudioMsg::StreamVolumeChanged(idx, val) => {
                self.dragging_streams.insert(idx);
                let clamped = val.round().clamp(0.0, 150.0);
                if let Some(st) = self.snapshot.streams.iter_mut().find(|s| s.index == idx) {
                    st.volume_pct = clamped;
                }
                let idx_str = idx.to_string();
                let pct = format!("{}%", clamped as u32);
                spawn_blocking_task(move || {
                    let _ = Command::new("pactl")
                        .args(["set-sink-input-volume", &idx_str, &pct])
                        .status();
                    AudioMsg::ActionDone(None)
                })
            }
            AudioMsg::StreamVolumeReleased(idx) => {
                self.dragging_streams.remove(&idx);
                self.trigger_refresh()
            }
            AudioMsg::ToggleStreamMute(idx) => {
                ctx.play_sound("button_click");
                let idx_str = idx.to_string();
                spawn_blocking_task(move || {
                    let _ = Command::new("pactl")
                        .args(["set-sink-input-mute", &idx_str, "toggle"])
                        .status();
                    AudioMsg::Refresh
                })
            }
            AudioMsg::TogglePinStream {
                app_binary,
                target_sink,
                target_label,
                currently_pinned,
            } => {
                ctx.play_sound("button_click");
                if currently_pinned {
                    audio_ctl::remove_app_route(&app_binary);
                } else if !app_binary.is_empty() && !target_sink.is_empty() {
                    audio_ctl::upsert_app_route(&app_binary, &target_sink, &target_label);
                }
                self.trigger_refresh()
            }
            AudioMsg::SourceVolumeChanged(src_name, val) => {
                self.dragging_source = true;
                let clamped = val.round().clamp(0.0, 100.0);
                if let Some(s) = self.snapshot.sources.iter_mut().find(|s| s.name == src_name) {
                    s.volume_pct = clamped;
                }
                let pct = format!("{}%", clamped as u32);
                spawn_blocking_task(move || {
                    let _ = Command::new("pactl")
                        .args(["set-source-volume", &src_name, &pct])
                        .status();
                    AudioMsg::ActionDone(None)
                })
            }
            AudioMsg::SourceVolumeReleased(_src_name) => {
                self.dragging_source = false;
                self.trigger_refresh()
            }
            AudioMsg::ToggleSourceMute(src_name) => {
                ctx.play_sound("button_click");
                spawn_blocking_task(move || {
                    let _ = Command::new("pactl")
                        .args(["set-source-mute", &src_name, "toggle"])
                        .status();
                    AudioMsg::Refresh
                })
            }
            AudioMsg::SelectDefaultSource(src_name) => {
                ctx.play_sound("button_click");
                spawn_blocking_task(move || {
                    let _ = Command::new("pactl")
                        .args(["set-default-source", &src_name])
                        .status();
                    AudioMsg::Refresh
                })
            }
            AudioMsg::ToggleEq(next_en) => {
                ctx.play_sound("button_click");
                self.eq_toggling_label = Some(if next_en {
                    "Starting..."
                } else {
                    "Stopping..."
                });
                let gen = self.gen;
                let t_toggle = spawn_blocking_task(move || match audio_ctl::set_eq_enabled(next_en) {
                    Ok(()) => AudioMsg::Refresh,
                    Err(err) => AudioMsg::ActionDone(Some(err)),
                });
                let t_delay = spawn_blocking_task(move || {
                    std::thread::sleep(Duration::from_millis(650));
                    AudioMsg::DelayedRefresh { gen, delay_ms: 650 }
                });
                Task::batch([t_toggle, t_delay])
            }
            AudioMsg::SelectEqPreset { key, gains } => {
                ctx.play_sound("button_click");
                let mut clamped = [0.0f64; 6];
                for i in 0..6 {
                    clamped[i] = gains[i].clamp(-12.0, 12.0);
                }
                config::update(|c| {
                    c.audio.eq.preset = key;
                    c.audio.eq.gains_db = clamped;
                });
                spawn_blocking_task(move || {
                    if let Err(e) = audio_ctl::apply_eq_gains_live(clamped) {
                        return AudioMsg::ActionDone(Some(e));
                    }
                    AudioMsg::ActionDone(None)
                })
            }
            AudioMsg::DeleteCustomPreset(key) => {
                ctx.play_sound("destructive_click");
                config::update(|c| {
                    c.audio.eq.custom_presets.remove(&key);
                    if c.audio.eq.preset == key {
                        c.audio.eq.preset = "custom".to_string();
                    }
                });
                Task::none()
            }
            AudioMsg::EqBandChanged(idx, val) => {
                if idx >= 6 {
                    return Task::none();
                }
                let snapped = ((val * 2.0).round() / 2.0).clamp(-12.0, 12.0);
                let updated = config::update_in_memory(|c| {
                    c.audio.eq.gains_db[idx] = snapped;
                    c.audio.eq.preset = "custom".to_string();
                });
                self.eq_pw_gen = self.eq_pw_gen.wrapping_add(1);
                self.eq_flush_gen = self.eq_flush_gen.wrapping_add(1);
                let pw_gen = self.eq_pw_gen;
                let flush_gen = self.eq_flush_gen;
                let gains_snap = updated.audio.eq.gains_db;

                let t_pw = spawn_blocking_task(move || {
                    std::thread::sleep(Duration::from_millis(40));
                    AudioMsg::EqDebouncePw(pw_gen, gains_snap)
                });
                let t_flush = spawn_blocking_task(move || {
                    std::thread::sleep(Duration::from_millis(400));
                    AudioMsg::EqDebounceFlush(flush_gen)
                });
                Task::batch([t_pw, t_flush])
            }
            AudioMsg::EqBandReleased => {
                let gains = config::get().audio.eq.gains_db;
                self.eq_pw_gen = self.eq_pw_gen.wrapping_add(1);
                self.eq_flush_gen = self.eq_flush_gen.wrapping_add(1);
                spawn_blocking_task(move || {
                    let _ = audio_ctl::apply_eq_gains_live(gains);
                    config::flush_to_disk();
                    AudioMsg::ActionDone(None)
                })
            }
            AudioMsg::EqBandReset(idx) => {
                if idx >= 6 {
                    return Task::none();
                }
                ctx.play_sound("button_click");
                let updated = config::update_in_memory(|c| {
                    c.audio.eq.gains_db[idx] = 0.0;
                    c.audio.eq.preset = "custom".to_string();
                });
                self.eq_pw_gen = self.eq_pw_gen.wrapping_add(1);
                self.eq_flush_gen = self.eq_flush_gen.wrapping_add(1);
                let gains = updated.audio.eq.gains_db;
                spawn_blocking_task(move || {
                    let _ = audio_ctl::apply_eq_gains_live(gains);
                    config::flush_to_disk();
                    AudioMsg::ActionDone(None)
                })
            }
            AudioMsg::EqDebouncePw(gen, gains) => {
                if gen != self.eq_pw_gen {
                    return Task::none();
                }
                spawn_blocking_task(move || {
                    let _ = audio_ctl::apply_eq_gains_live(gains);
                    AudioMsg::ActionDone(None)
                })
            }
            AudioMsg::EqDebounceFlush(gen) => {
                if gen != self.eq_flush_gen {
                    return Task::none();
                }
                spawn_blocking_task(|| {
                    config::flush_to_disk();
                    AudioMsg::ActionDone(None)
                })
            }
            AudioMsg::EqPresetInputChanged(val) => {
                self.eq_preset_input = val;
                Task::none()
            }
            AudioMsg::EqSaveCustomPreset => {
                let name = self.eq_preset_input.trim().to_string();
                if name.is_empty() {
                    return Task::none();
                }
                ctx.play_sound("button_click");
                self.eq_preset_input.clear();
                config::update(|c| {
                    let cur_gains = c.audio.eq.gains_db;
                    c.audio.eq.custom_presets.insert(name.clone(), cur_gains);
                    c.audio.eq.preset = name;
                });
                Task::none()
            }
            AudioMsg::ApplyAllRoutes => {
                ctx.play_sound("button_click");
                let t_apply = spawn_blocking_task(|| {
                    let moved = audio_ctl::apply_all_routes_now();
                    AudioMsg::ActionDone(Some(format!("Moved {} stream(s)", moved)))
                });
                Task::batch([t_apply, self.schedule_delayed_refresh(220)])
            }
            AudioMsg::ToggleAppRoute {
                app_binary,
                enabled,
            } => {
                ctx.play_sound("button_click");
                audio_ctl::toggle_app_route(&app_binary, enabled);
                self.schedule_delayed_refresh(180)
            }
            AudioMsg::RemoveAppRoute(app_binary) => {
                ctx.play_sound("destructive_click");
                audio_ctl::remove_app_route(&app_binary);
                self.trigger_refresh()
            }
            AudioMsg::NewRuleBinaryChanged(val) => {
                self.new_rule_binary = val;
                Task::none()
            }
            AudioMsg::AddNewRule => {
                let bin = self.new_rule_binary.trim().to_string();
                let Some((s_name, s_label)) = self.new_rule_sink.clone() else {
                    return Task::none();
                };
                if bin.is_empty() {
                    return Task::none();
                }
                ctx.play_sound("button_click");
                self.new_rule_binary.clear();
                audio_ctl::upsert_app_route(&bin, &s_name, &s_label);
                self.schedule_delayed_refresh(180)
            }
            AudioMsg::OpenSinkPicker(target) => {
                ctx.play_sound("button_click");
                self.active_sink_picker = Some(target);
                Task::none()
            }
            AudioMsg::CloseSinkPicker => {
                self.active_sink_picker = None;
                Task::none()
            }
            AudioMsg::PickSink {
                sink_name,
                sink_desc,
            } => {
                let Some(target) = self.active_sink_picker.take() else {
                    return Task::none();
                };
                ctx.play_sound("button_click");
                match target {
                    SinkPickerTarget::EqTarget => {
                        let t_set = spawn_blocking_task(move || {
                            match audio_ctl::set_eq_target_sink(&sink_name) {
                                Ok(()) => AudioMsg::Refresh,
                                Err(err) => AudioMsg::ActionDone(Some(err)),
                            }
                        });
                        Task::batch([t_set, self.schedule_delayed_refresh(650)])
                    }
                    SinkPickerTarget::Stream {
                        stream_id,
                        app_binary,
                        is_pinned,
                    } => {
                        spawn_blocking_task(move || {
                            let _ = Command::new("pactl")
                                .args(["move-sink-input", &stream_id.to_string(), &sink_name])
                                .status();
                            if is_pinned && !app_binary.is_empty() {
                                audio_ctl::upsert_app_route(&app_binary, &sink_name, &sink_desc);
                            }
                            AudioMsg::Refresh
                        })
                    }
                    SinkPickerTarget::RouteRule { app_binary } => {
                        audio_ctl::upsert_app_route(&app_binary, &sink_name, &sink_desc);
                        self.schedule_delayed_refresh(180)
                    }
                    SinkPickerTarget::NewRuleSink => {
                        self.new_rule_sink = Some((sink_name, sink_desc));
                        Task::none()
                    }
                }
            }
            AudioMsg::DelayedRefresh { gen, delay_ms: _ } => {
                if gen == self.gen {
                    self.trigger_refresh()
                } else {
                    Task::none()
                }
            }
            AudioMsg::ActionDone(note) => {
                if let Some(n) = note {
                    self.status_note = Some(n);
                }
                Task::none()
            }
        }
    }

    pub fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, AudioMsg> {
        let snap = &self.snapshot;
        let audio_cfg = config::get().audio;
        let mut root = column![].spacing(10).width(Length::Fill);

        if let Some(ref note) = self.status_note {
            if !note.is_empty() {
                root = root.push(subnote(tokens, note.as_str()));
            }
        }

        // 1. MASTER OUTPUT VOLUME & MUTE
        if let Some(def_sink) = snap.sinks.iter().find(|s| s.is_default) {
            let sink_name_s = def_sink.name.clone();
            let sink_name_r = def_sink.name.clone();
            let sink_name_m = def_sink.name.clone();
            let master_card = column![
                row![
                    section_header(tokens, "OUTPUT VOLUME"),
                    Space::new().width(Length::Fill),
                    score_badge(tokens, format!("{:.0}%", def_sink.volume_pct)),
                    plan_fmt_btn(
                        tokens,
                        text(if def_sink.muted { "Muted" } else { "Mute" }).size(tokens.fs(11.0)),
                        def_sink.muted,
                        AudioMsg::ToggleMasterMute(sink_name_m),
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
                slider(
                    0.0..=150.0,
                    def_sink.volume_pct.clamp(0.0, 150.0) as f32,
                    move |v| AudioMsg::MasterVolumeChanged(sink_name_s.clone(), v as f64),
                )
                .step(2.0f32)
                .on_release(AudioMsg::MasterVolumeReleased(sink_name_r))
                .style(tokens.slider_style()),
            ]
            .spacing(6);
            root = root.push(sys_card(tokens, master_card));
        }

        // 2. OUTPUT DEVICES (SINKS)
        root = root.push(section_header(tokens, "OUTPUT DEVICES"));
        if snap.sinks.is_empty() {
            root = root.push(subnote(tokens, "No audio outputs found."));
        } else {
            let movable_ids: Vec<u64> = snap
                .streams
                .iter()
                .filter(|st| {
                    audio_ctl::find_matching_route(
                        &audio_cfg.app_routes,
                        &st.app_binary,
                        &st.app_name,
                    )
                    .is_none()
                })
                .map(|st| st.index)
                .collect();

            for sink in &snap.sinks {
                let desc_text = if sink.name == EQ_SINK_NAME {
                    format!("[EQ] {}", sink.description)
                } else {
                    sink.description.clone()
                };
                let inner = row![
                    text(desc_text)
                        .size(tokens.fs(12.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                    score_badge(tokens, if sink.is_default { "ACTIVE" } else { "Select" }),
                ]
                .spacing(8)
                .align_y(Alignment::Center);

                root = root.push(
                    fav_item_btn(
                        tokens,
                        inner,
                        sink.is_default,
                        AudioMsg::SelectDefaultSink {
                            sink_name: sink.name.clone(),
                            movable_stream_ids: movable_ids.clone(),
                        },
                    )
                    .width(Length::Fill),
                );
            }
        }

        // 3. EQUALIZER (PIPEWIRE)
        root = self.push_equalizer_section(root, tokens, &audio_cfg.eq);

        // 4. PER-APP AUDIO STREAMS
        root = root.push(section_header(tokens, "APP VOLUMES & ROUTING"));
        if snap.streams.is_empty() {
            root = root.push(subnote(tokens, "No apps currently playing audio."));
        } else {
            for stream in &snap.streams {
                let label_txt =
                    if stream.media_name.is_empty() || stream.media_name == stream.app_name {
                        stream.app_name.clone()
                    } else {
                        format!("{} - {}", stream.app_name, stream.media_name)
                    };

                let mut top = row![text(label_txt)
                    .size(tokens.fs(12.0))
                    .color(tokens.fg_main())
                    .width(Length::Fill)]
                .spacing(6)
                .align_y(Alignment::Center);

                if !stream.app_binary.is_empty()
                    && stream.app_binary != stream.app_name.trim().to_lowercase()
                {
                    let route_chip = StyledFrame::new(
                        text(stream.app_binary.clone())
                            .size(tokens.fs(10.5))
                            .font(tokens.mono_font_face())
                            .color(tokens.fg_main()),
                    )
                    .padding([2, 7])
                    .style(FrameStyle {
                        background: Some(Background::Color(tokens.fg_alpha(0.06))),
                        borders: PerSideBorders::uniform(1.0, tokens.accent(0.15)),
                        radius: border::Radius::from((6.0 * tokens.rounding_scale).max(0.0)),
                        ..FrameStyle::default()
                    });
                    top = top.push(route_chip);
                }
                top = top.push(score_badge(tokens, format!("{:.0}%", stream.volume_pct)));
                top = top.push(plan_fmt_btn(
                    tokens,
                    text(if stream.muted { "Muted" } else { "Mute" }).size(tokens.fs(11.0)),
                    stream.muted,
                    AudioMsg::ToggleStreamMute(stream.index),
                ));

                let stream_idx = stream.index;
                let vol_slider = slider(
                    0.0..=150.0,
                    stream.volume_pct.clamp(0.0, 150.0) as f32,
                    move |v| AudioMsg::StreamVolumeChanged(stream_idx, v as f64),
                )
                .step(2.0f32)
                .on_release(AudioMsg::StreamVolumeReleased(stream_idx))
                .style(tokens.slider_style());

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

                let is_pinned = audio_ctl::find_matching_route(
                    &audio_cfg.app_routes,
                    &stream.app_binary,
                    &stream.app_name,
                )
                .is_some();

                let mut sink_btn = plan_fmt_btn(
                    tokens,
                    text(cur_sink_desc.clone()).size(tokens.fs(11.0)),
                    false,
                    AudioMsg::OpenSinkPicker(SinkPickerTarget::Stream {
                        stream_id: stream.index,
                        app_binary: stream.app_binary.clone(),
                        is_pinned,
                    }),
                )
                .width(Length::Fill);
                if snap.sinks.is_empty() {
                    sink_btn = sink_btn.disabled(true);
                }

                let bin_key = if stream.app_binary.is_empty() {
                    audio_ctl::normalize_app_binary(&stream.app_name)
                } else {
                    stream.app_binary.clone()
                };
                let pin_btn = plan_fmt_btn(
                    tokens,
                    text(if is_pinned { "Pinned" } else { "Pin Rule" }).size(tokens.fs(11.0)),
                    is_pinned,
                    AudioMsg::TogglePinStream {
                        app_binary: bin_key,
                        target_sink: stream.sink_name.clone(),
                        target_label: cur_sink_desc,
                        currently_pinned: is_pinned,
                    },
                );

                let route_row = row![sink_btn, pin_btn]
                    .spacing(6)
                    .align_y(Alignment::Center);
                let card = column![top, vol_slider, route_row].spacing(5);
                root = root.push(sys_card(tokens, card));
            }
        }

        // 5. AUTO-ROUTING RULES
        root = self.push_routing_rules_section(root, tokens, &audio_cfg.app_routes);

        // 6. INPUT DEVICES (MICROPHONES)
        root = root.push(section_header(tokens, "INPUT DEVICES (MICROPHONES)"));
        if let Some(def_src) = snap.sources.iter().find(|s| s.is_default) {
            let src_name_s = def_src.name.clone();
            let src_name_r = def_src.name.clone();
            let src_name_m = def_src.name.clone();
            let mic_card = column![
                row![
                    text(&def_src.description)
                        .size(tokens.fs(12.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                    score_badge(tokens, format!("{:.0}%", def_src.volume_pct)),
                    plan_fmt_btn(
                        tokens,
                        text(if def_src.muted { "Muted" } else { "Mute" }).size(tokens.fs(11.0)),
                        def_src.muted,
                        AudioMsg::ToggleSourceMute(src_name_m),
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
                slider(
                    0.0..=100.0,
                    def_src.volume_pct.clamp(0.0, 100.0) as f32,
                    move |v| AudioMsg::SourceVolumeChanged(src_name_s.clone(), v as f64),
                )
                .step(2.0f32)
                .on_release(AudioMsg::SourceVolumeReleased(src_name_r))
                .style(tokens.slider_style()),
            ]
            .spacing(6);
            root = root.push(sys_card(tokens, mic_card));
        }

        for src in &snap.sources {
            if src.is_default {
                continue;
            }
            let inner = row![
                text(&src.description)
                    .size(tokens.fs(12.0))
                    .color(tokens.fg_main())
                    .width(Length::Fill),
                score_badge(tokens, "Use Mic"),
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            root = root.push(
                fav_item_btn(
                    tokens,
                    inner,
                    false,
                    AudioMsg::SelectDefaultSource(src.name.clone()),
                )
                .width(Length::Fill),
            );
        }

        root.into()
    }

    fn push_equalizer_section<'a>(
        &'a self,
        mut root: iced::widget::Column<'a, AudioMsg>,
        tokens: &'a StyleTokens,
        eq_cfg: &config::AudioEqConfig,
    ) -> iced::widget::Column<'a, AudioMsg> {
        let status = &self.eq_status;
        let status_text = if let Some(lbl) = self.eq_toggling_label {
            lbl
        } else if !status.available {
            "Unavailable"
        } else if status.running {
            "Active"
        } else if eq_cfg.enabled {
            "Starting"
        } else {
            "Off"
        };

        root = root.push(
            row![
                section_header(tokens, "EQUALIZER (PIPEWIRE)"),
                Space::new().width(Length::Fill),
                score_badge(tokens, status_text),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );

        let physical_sinks: Vec<&AudioDevice> = self
            .snapshot
            .sinks
            .iter()
            .filter(|s| s.name != EQ_SINK_NAME)
            .collect();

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

        let mut toggle_btn = plan_fmt_btn(
            tokens,
            text(if eq_cfg.enabled { "EQ: ON" } else { "EQ: OFF" }).size(tokens.fs(12.0)),
            eq_cfg.enabled,
            AudioMsg::ToggleEq(!eq_cfg.enabled),
        );
        if !status.available || self.eq_toggling_label.is_some() {
            toggle_btn = toggle_btn.disabled(true);
        }

        let mut target_btn = plan_fmt_btn(
            tokens,
            text(cur_target_label).size(tokens.fs(11.0)),
            false,
            AudioMsg::OpenSinkPicker(SinkPickerTarget::EqTarget),
        )
        .width(Length::Fill);
        if physical_sinks.is_empty() {
            target_btn = target_btn.disabled(true);
        }

        let top_controls = row![toggle_btn, target_btn]
            .spacing(6)
            .align_y(Alignment::Center);

        // Preset wrapping chips (Built-in + Custom)
        let mut preset_items: Vec<Element<'a, AudioMsg>> = Vec::new();
        for preset in BUILTIN_PRESETS {
            let is_active = eq_cfg.preset == preset.key;
            preset_items.push(
                plan_fmt_btn(
                    tokens,
                    text(preset.label).size(tokens.fs(11.0)),
                    is_active,
                    AudioMsg::SelectEqPreset {
                        key: preset.key.to_string(),
                        gains: preset.gains_db,
                    },
                )
                .into(),
            );
        }

        let mut custom_names: Vec<String> = eq_cfg.custom_presets.keys().cloned().collect();
        custom_names.sort();
        for cname in custom_names {
            if let Some(&cgains) = eq_cfg.custom_presets.get(&cname) {
                let is_active = eq_cfg.preset == cname;
                let chip = row![
                    plan_fmt_btn(
                        tokens,
                        text(cname.clone()).size(tokens.fs(11.0)),
                        is_active,
                        AudioMsg::SelectEqPreset {
                            key: cname.clone(),
                            gains: cgains,
                        },
                    ),
                    line_del_btn(
                        tokens,
                        "×",
                        AudioMsg::DeleteCustomPreset(cname),
                    ),
                ]
                .spacing(2)
                .align_y(Alignment::Center);
                preset_items.push(chip.into());
            }
        }
        let preset_wrap = Row::with_children(preset_items).spacing(4).wrap();

        // 6-Band Vertical EQ Mixer Rack with +12 / 0 / -12 Ruler
        let ruler_ticks = container(
            column![
                text("+12").size(tokens.fs(10.0)).color(tokens.fg_muted()),
                Space::new().height(Length::Fill),
                text("0").size(tokens.fs(10.0)).color(tokens.accent2(0.95)),
                Space::new().height(Length::Fill),
                text("-12").size(tokens.fs(10.0)).color(tokens.fg_muted()),
            ]
            .align_x(Alignment::End)
            .height(Length::Fixed(136.0)),
        )
        .align_x(alignment::Horizontal::Right);

        let ruler_col = StyledFrame::new(
            column![
                text("dB").size(tokens.fs(10.0)).color(tokens.fg_muted()),
                ruler_ticks,
                text("Hz").size(tokens.fs(10.0)).color(tokens.fg_muted()),
            ]
            .spacing(4)
            .align_x(Alignment::End),
        )
        .padding(Padding {
            top: 0.0,
            right: 6.0,
            bottom: 0.0,
            left: 0.0,
        })
        .style(FrameStyle {
            borders: PerSideBorders {
                right: SideBorder {
                    width: 1.0,
                    color: tokens.fg_alpha(0.06),
                },
                ..Default::default()
            },
            ..Default::default()
        });

        let mut bands_row = row![].spacing(4).width(Length::Fill);
        for idx in 0..6 {
            let gain = eq_cfg.gains_db[idx].clamp(-12.0, 12.0);
            let active_gain = gain.abs() >= 0.05;
            let db_color = if active_gain {
                tokens.accent2(1.0)
            } else {
                tokens.fg_muted()
            };
            let db_badge = mouse_area(
                container(
                    StyledFrame::new(
                        text(format_db(gain))
                            .size(tokens.fs(10.0))
                            .font(tokens.mono_font_bold())
                            .color(db_color),
                    )
                    .padding([1, 4])
                    .style(FrameStyle {
                        background: Some(Background::Color(if active_gain {
                            tokens.accent(0.15)
                        } else {
                            tokens.fg_alpha(0.04)
                        })),
                        radius: border::Radius::from((4.0 * tokens.rounding_scale).max(0.0)),
                        ..Default::default()
                    }),
                )
                .width(Length::Fill)
                .align_x(alignment::Horizontal::Center),
            )
            .on_double_click(AudioMsg::EqBandReset(idx));

            let fader = mouse_area(
                vertical_slider(-12.0f32..=12.0f32, gain as f32, move |v| {
                    AudioMsg::EqBandChanged(idx, v as f64)
                })
                .step(0.5f32)
                .default(0.0f32)
                .height(Length::Fixed(136.0))
                .width(20.0)
                .on_release(AudioMsg::EqBandReleased)
                .style(tokens.eq_fader_style()),
            )
            .on_double_click(AudioMsg::EqBandReset(idx));

            let freq_lbl = text(EQ_BAND_LABELS[idx])
                .size(tokens.fs(10.0))
                .color(tokens.fg_muted());
            let band_col = column![db_badge, fader, freq_lbl]
                .spacing(4)
                .align_x(Alignment::Center)
                .width(Length::Fill);
            bands_row = bands_row.push(band_col);
        }

        let eq_rack = StyledFrame::new(
            row![ruler_col, bands_row]
                .spacing(6)
                .align_y(Alignment::Center),
        )
        .padding([10, 8])
        .style(FrameStyle {
            background: Some(Background::Color(tokens.bg_recessed(0.95))),
            borders: PerSideBorders::uniform(1.0, tokens.accent(0.24)),
            radius: border::Radius::from((10.0 * tokens.rounding_scale).max(0.0)),
            ..FrameStyle::default()
        });

        let save_row = row![
            themed_input(
                tokens,
                "Save curve as preset...",
                &self.eq_preset_input,
                AudioMsg::EqPresetInputChanged,
            )
            .on_submit(AudioMsg::EqSaveCustomPreset)
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text("Save").size(tokens.fs(12.0)),
                false,
                AudioMsg::EqSaveCustomPreset,
            ),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let eq_card = column![top_controls, preset_wrap, eq_rack, save_row].spacing(8);
        root = root.push(sys_card(tokens, eq_card));
        root
    }

    fn push_routing_rules_section<'a>(
        &'a self,
        mut root: iced::widget::Column<'a, AudioMsg>,
        tokens: &'a StyleTokens,
        routes: &[config::AppAudioRoute],
    ) -> iced::widget::Column<'a, AudioMsg> {
        root = root.push(
            row![
                section_header(tokens, "AUTO-ROUTING RULES"),
                Space::new().width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text("Apply Now").size(tokens.fs(11.0)),
                    false,
                    AudioMsg::ApplyAllRoutes,
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );

        let mut rules_col = column![].spacing(6);
        if routes.is_empty() {
            rules_col = rules_col.push(subnote(
                tokens,
                "No per-app routing rules yet. Pin an active app above or add a binary below.",
            ));
        } else {
            for rule in routes {
                let online_sink = self
                    .snapshot
                    .sinks
                    .iter()
                    .find(|s| s.name == rule.target_sink);
                let sink_disp = online_sink
                    .map(|s| s.description.clone())
                    .unwrap_or_else(|| {
                        if rule.target_label.is_empty() {
                            rule.target_sink.clone()
                        } else {
                            rule.target_label.clone()
                        }
                    });

                let mut sink_btn = plan_fmt_btn(
                    tokens,
                    text(sink_disp).size(tokens.fs(11.0)),
                    false,
                    AudioMsg::OpenSinkPicker(SinkPickerTarget::RouteRule {
                        app_binary: rule.app_binary.clone(),
                    }),
                )
                .width(Length::Fill);
                if self.snapshot.sinks.is_empty() {
                    sink_btn = sink_btn.disabled(true);
                }

                let mut rule_row = row![
                    text(rule.app_binary.clone())
                        .size(tokens.fs(12.0))
                        .color(tokens.fg_main())
                        .width(Length::Fixed(84.0)),
                    plan_fmt_btn(
                        tokens,
                        text(if rule.enabled { "ON" } else { "OFF" }).size(tokens.fs(11.0)),
                        rule.enabled,
                        AudioMsg::ToggleAppRoute {
                            app_binary: rule.app_binary.clone(),
                            enabled: !rule.enabled,
                        },
                    ),
                    sink_btn,
                ]
                .spacing(6)
                .align_y(Alignment::Center);

                if online_sink.is_none() {
                    rule_row = rule_row.push(subnote(tokens, "(offline)"));
                }

                rule_row = rule_row.push(line_del_btn(
                    tokens,
                    "×",
                    AudioMsg::RemoveAppRoute(rule.app_binary.clone()),
                ));

                rules_col = rules_col.push(rule_row);
            }
        }

        let pick_label = self
            .new_rule_sink
            .as_ref()
            .map(|(_, desc)| desc.as_str())
            .unwrap_or("Pick Sink");

        let mut pick_btn = plan_fmt_btn(
            tokens,
            text(pick_label).size(tokens.fs(11.0)),
            false,
            AudioMsg::OpenSinkPicker(SinkPickerTarget::NewRuleSink),
        );
        if self.snapshot.sinks.is_empty() {
            pick_btn = pick_btn.disabled(true);
        }

        let mut add_btn = fav_item_btn(
            tokens,
            text("+ Rule").size(tokens.fs(11.0)),
            true,
            AudioMsg::AddNewRule,
        );
        if self.snapshot.sinks.is_empty() {
            add_btn = add_btn.disabled(true);
        }

        let add_row = row![
            themed_input(
                tokens,
                "App binary (e.g. firefox, mpv)",
                &self.new_rule_binary,
                AudioMsg::NewRuleBinaryChanged,
            )
            .on_submit(AudioMsg::AddNewRule)
            .width(Length::Fill),
            pick_btn,
            add_btn,
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        rules_col = rules_col.push(add_row);
        root = root.push(sys_card(tokens, rules_col));
        root
    }

    /// Iced `stack!` sink picker overlay (replaces GTK `Popover`, zero `xdg_popup`).
    pub fn view_picker_overlay<'a>(
        &'a self,
        tokens: &'a StyleTokens,
    ) -> Option<Element<'a, AudioMsg>> {
        let target = self.active_sink_picker.as_ref()?;
        let physical_only = matches!(target, SinkPickerTarget::EqTarget);
        let title = match target {
            SinkPickerTarget::EqTarget => "SELECT EQ TARGET SINK",
            SinkPickerTarget::Stream { .. } => "MOVE STREAM TO SINK",
            SinkPickerTarget::RouteRule { .. } => "SELECT RULE TARGET SINK",
            SinkPickerTarget::NewRuleSink => "SELECT DEFAULT RULE SINK",
        };

        let mut list = column![
            row![
                section_header(tokens, title),
                Space::new().width(Length::Fill),
                line_del_btn(tokens, "×", AudioMsg::CloseSinkPicker),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        ]
        .spacing(6);

        let mut any = false;
        for sink in &self.snapshot.sinks {
            if physical_only && sink.name == EQ_SINK_NAME {
                continue;
            }
            any = true;
            let label = if sink.name == EQ_SINK_NAME {
                format!("[EQ] {}", sink.description)
            } else {
                sink.description.clone()
            };
            list = list.push(
                fav_item_btn(
                    tokens,
                    text(label).size(tokens.fs(12.0)).width(Length::Fill),
                    sink.is_default,
                    AudioMsg::PickSink {
                        sink_name: sink.name.clone(),
                        sink_desc: sink.description.clone(),
                    },
                )
                .width(Length::Fill),
            );
        }
        if !any {
            list = list.push(subnote(tokens, "No matching audio sinks available."));
        }

        let card = popover_card(
            tokens,
            themed_scrollable(tokens, list).height(Length::Shrink),
            290.0,
        );

        let dismiss = mouse_area(
            container(Space::new().width(Length::Fill).height(Length::Fill))
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .on_press(AudioMsg::CloseSinkPicker);

        let overlay = container(mouse_area(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Center)
            .align_y(alignment::Vertical::Center);

        Some(stack![dismiss, overlay].into())
    }
}

// =============================================================================
// PARSERS & PACTL SNAPSHOT FETCHER
// =============================================================================

pub fn parse_pactl_volume(val: &Value) -> f64 {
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

pub fn parse_sinks_json(bytes: &[u8], default_sink: &str) -> (Vec<AudioDevice>, HashMap<u64, String>) {
    let mut sinks = Vec::new();
    let mut names_by_idx = HashMap::new();
    let Ok(arr) = serde_json::from_slice::<Vec<Value>>(bytes) else {
        return (sinks, names_by_idx);
    };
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
        names_by_idx.insert(index, name.clone());
        let desc = item
            .get("description")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&name)
            .to_string();
        let muted = item.get("mute").and_then(|v| v.as_bool()).unwrap_or(false);
        let volume_pct = parse_pactl_volume(&item);
        let is_default = name == default_sink;
        sinks.push(AudioDevice {
            index,
            name,
            description: desc,
            volume_pct,
            muted,
            is_default,
        });
    }
    (sinks, names_by_idx)
}

pub fn parse_sources_json(bytes: &[u8], default_source: &str) -> Vec<AudioDevice> {
    let mut sources = Vec::new();
    let Ok(arr) = serde_json::from_slice::<Vec<Value>>(bytes) else {
        return sources;
    };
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
        sources.push(AudioDevice {
            index,
            name,
            description: desc,
            volume_pct,
            muted,
            is_default,
        });
    }
    sources
}

pub fn parse_sink_inputs_json(
    bytes: &[u8],
    sink_names_by_idx: &HashMap<u64, String>,
) -> Vec<AudioStream> {
    let mut streams = Vec::new();
    let Ok(arr) = serde_json::from_slice::<Vec<Value>>(bytes) else {
        return streams;
    };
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
        streams.push(AudioStream {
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
    streams
}

pub fn fetch_audio_snapshot() -> AudioSnapshot {
    let mut snap = AudioSnapshot::default();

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

    let mut sink_names_by_idx: HashMap<u64, String> = HashMap::new();
    if let Ok(out) = Command::new("pactl")
        .args(["-f", "json", "list", "sinks"])
        .output()
    {
        let (sinks, map) = parse_sinks_json(&out.stdout, &default_sink);
        snap.sinks = sinks;
        sink_names_by_idx = map;
    }

    if let Ok(out) = Command::new("pactl")
        .args(["-f", "json", "list", "sources"])
        .output()
    {
        snap.sources = parse_sources_json(&out.stdout, &default_source);
    }

    if let Ok(out) = Command::new("pactl")
        .args(["-f", "json", "list", "sink-inputs"])
        .output()
    {
        snap.streams = parse_sink_inputs_json(&out.stdout, &sink_names_by_idx);
    }

    snap
}

pub fn format_db(db: f64) -> String {
    if db.abs() < 0.05 {
        "0.0".to_string()
    } else if db > 0.0 {
        format!("+{:.1}", db)
    } else {
        format!("{:.1}", db)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pactl_volume_and_devices() {
        let sinks_json = br#"[
            {
                "index": 41,
                "name": "alsa_output.pci",
                "description": "Built-in Audio",
                "mute": false,
                "volume": {
                    "front-left": { "value_percent": "74%" },
                    "front-right": { "value_percent": "76%" }
                }
            },
            {
                "index": 42,
                "name": "lily-eq-sink",
                "description": "Lily Equalizer Sink",
                "mute": true,
                "volume": {
                    "front-left": { "value_percent": "100%" }
                }
            }
        ]"#;
        let (sinks, map) = parse_sinks_json(sinks_json, "alsa_output.pci");
        assert_eq!(sinks.len(), 2);
        assert!(sinks[0].is_default);
        assert_eq!(sinks[0].volume_pct, 75.0);
        assert!(!sinks[1].is_default);
        assert!(sinks[1].muted);
        assert_eq!(map.get(&42).map(String::as_str), Some("lily-eq-sink"));

        let sources_json = br#"[
            { "index": 1, "name": "alsa_output.pci.monitor", "description": "Monitor" },
            { "index": 2, "name": "alsa_input.usb", "description": "USB Mic", "mute": false, "volume": { "mono": { "value_percent": "85%" } } }
        ]"#;
        let sources = parse_sources_json(sources_json, "alsa_input.usb");
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].name, "alsa_input.usb");
        assert!(sources[0].is_default);
        assert_eq!(sources[0].volume_pct, 85.0);

        let inputs_json = br#"[
            {
                "index": 7,
                "sink": 42,
                "mute": false,
                "volume": { "front-left": { "value_percent": "60%" } },
                "properties": { "node.name": "lily-eq-output", "application.name": "PipeWire" }
            },
            {
                "index": 8,
                "sink": 41,
                "mute": false,
                "volume": { "front-left": { "value_percent": "88%" } },
                "properties": {
                    "application.name": "Firefox",
                    "application.process.binary": "/usr/lib/firefox/firefox",
                    "media.name": "Playback"
                }
            }
        ]"#;
        let streams = parse_sink_inputs_json(inputs_json, &map);
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].app_binary, "firefox");
        assert_eq!(streams[0].sink_name, "alsa_output.pci");
        assert_eq!(streams[0].volume_pct, 88.0);
    }

    #[test]
    fn formats_eq_db_labels() {
        assert_eq!(format_db(0.02), "0.0");
        assert_eq!(format_db(3.5), "+3.5");
        assert_eq!(format_db(-4.0), "-4.0");
    }
}
