use iced::widget::{
    column, container, mouse_area, row, slider, stack, text, text_editor, toggler, Space,
};
use iced::{border, Alignment, Background, Border, Color, Element, Length, Task};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use crate::chrome::spawn_blocking_task;
use crate::core::bin_exists;
use crate::core::config::{self, AppConfig, StylePackageInfo};
use crate::core::events::{BusEvent, CoreEvent};
use crate::core::layout::{
    self, BUILTIN_PRESETS, CLASSIC_PRESET_KEY, STARTER_LAYOUT_TEMPLATE,
};
use crate::core::module::{ModuleContext, ModuleKind};
use crate::core::sounds::{self, SoundEvent};
use crate::shader::{active_shader_style_key, COLOR_GRADE_PRESETS};
use crate::style::widgets::{
    fav_item_btn, line_del_btn, plan_fmt_btn, popover_card, primary_btn, score_badge,
    section_header, segmented_picker_row, style_pack_preview_btn, subnote, sys_card, themed_input,
    themed_scrollable, themed_slider,
};
use crate::style::{build_style_pack_previews_from_config, StylePackPreview, StyleTokens};

pub const STARTER_BACKDROP_WGSL: &str = r#"// Lily Dashboard Style Backdrop Shader (shaders/backdrop.wgsl)
struct Uniforms {
    u_resolution: vec2<f32>,
    u_mouse: vec2<f32>,
    u_time: f32,
    u_scale: f32,
    u_drawer_progress: f32,
    u_event_pulse: f32,
    u_bg_main: vec4<f32>,
    u_bg_pill: vec4<f32>,
    u_fg_main: vec4<f32>,
    u_accent: vec4<f32>,
    u_accent2: vec4<f32>,
    u_selection: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: Uniforms;

struct VertexOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VertexOut {
    let x = f32(i32(idx & 1u) * 4 - 1);
    let y = f32(i32(idx & 2u) * 2 - 1);
    var out: VertexOut;
    out.pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>((x + 1.0) * 0.5, (1.0 - y) * 0.5);
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let uv = in.uv;
    let res = max(u.u_resolution, vec2<f32>(1.0, 1.0));
    let aspect = res.x / res.y;
    let p = vec2<f32>((uv.x - 0.5) * aspect, uv.y - 0.5);

    let wave = 0.5 + 0.5 * sin(p.x * 4.0 + u.u_time * 0.65 + cos(p.y * 3.0 - u.u_time * 0.4));
    let m = vec2<f32>((u.u_mouse.x - 0.5) * aspect, (1.0 - u.u_mouse.y) - 0.5);
    let glow = exp(-dot(p - m, p - m) * 4.5) * 0.14;

    let base_col = mix(u.u_bg_main.rgb, u.u_bg_pill.rgb, 0.35);
    let accent_mix = mix(u.u_accent.rgb, u.u_accent2.rgb, wave);
    let col = mix(base_col, accent_mix, 0.18 + glow + u.u_event_pulse * 0.2);

    let half_size = res * 0.5;
    let corner_r = min(14.0 * max(u.u_scale, 1.0), min(half_size.x, half_size.y));
    let q = abs((uv - 0.5) * res) - (half_size - vec2<f32>(corner_r, corner_r));
    let sdf = length(max(q, vec2<f32>(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - corner_r;
    let mask = 1.0 - smoothstep(-0.75, 0.75, sdf);

    let alpha = clamp(0.36 + glow, 0.25, 0.58) * u.u_drawer_progress * mask;
    return vec4<f32>(col * alpha, alpha);
}
"#;

pub const STARTER_OVERLAY_WGSL: &str = r#"// Lily Dashboard Style Click-Through Overlay Shader (shaders/overlay.wgsl)
struct Uniforms {
    u_resolution: vec2<f32>,
    u_mouse: vec2<f32>,
    u_time: f32,
    u_scale: f32,
    u_drawer_progress: f32,
    u_event_pulse: f32,
    u_bg_main: vec4<f32>,
    u_bg_pill: vec4<f32>,
    u_fg_main: vec4<f32>,
    u_accent: vec4<f32>,
    u_accent2: vec4<f32>,
    u_selection: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: Uniforms;

struct VertexOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VertexOut {
    let x = f32(i32(idx & 1u) * 4 - 1);
    let y = f32(i32(idx & 2u) * 2 - 1);
    var out: VertexOut;
    out.pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>((x + 1.0) * 0.5, (1.0 - y) * 0.5);
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let px = in.uv * max(u.u_resolution, vec2<f32>(1.0, 1.0));
    let scan = 0.5 + 0.5 * sin(px.y * 1.6 + u.u_time * 1.2);
    let dist = length(in.uv - vec2<f32>(0.5, 0.5));
    let vig = smoothstep(0.35, 0.85, dist);
    let tint = mix(u.u_accent.rgb, u.u_accent2.rgb, in.uv.y);
    let alpha = (scan * 0.025 + vig * 0.06 + u.u_event_pulse * 0.04) * u.u_drawer_progress;
    return vec4<f32>(tint * alpha, alpha);
}
"#;

pub const STARTER_GRADE_CONF: &str = r#"# Lily Dashboard Color Grading Config (shaders/grade.conf)
# Presets: none, phosphor-green, amber-crt, sepia, high-contrast, monochrome, cyber-cool, warm-film
preset = none

# Optional fine adjustments (applied after preset):
# saturation = 1.0
# contrast = 1.0
# brightness = 1.0
# tint = #e975ca
# tint_strength = 0.12
# invert = false
"#;

#[derive(Clone, Debug)]
pub enum StylingMsg {
    Refresh,
    SelectStyle(String),
    NewStyleNameChanged(String),
    CreateNewStyle,
    OpenStylesDir,
    OpenActiveStyleDir,
    EditCssExternal,
    EditSoundsExternal,
    ToggleLayoutEditor,
    LayoutEditorAction(text_editor::Action),
    SaveInlineLayout,
    LoadStarterLayoutTemplate,
    OpenLayoutExternal,
    ToggleLayoutUnlinked,
    SelectLayoutPreset(String),
    SelectShell(String),
    ToggleShaders(bool),
    ToggleShaderUnlinked,
    SetShaderFps(String),
    SelectShaderStyle(String),
    OpenShadersDir,
    OpenOrCreateShaderFile {
        filename: &'static str,
        template: &'static str,
    },
    SelectColorGrade(String),
    SurfaceAlphaChanged(f32),
    SurfaceAlphaCommit,
    RoundingScaleChanged(f32),
    RoundingScaleCommit,
    ToggleSounds(bool),
    ToggleSoundUnlinked,
    SelectSoundStyle(String),
    SoundVolumeChanged(f32),
    SoundVolumeCommit,
    PreviewActiveSoundPack,
    OpenSoundsDir,
    OpenSoundPicker(SoundEvent),
    CloseSoundPicker,
    BindSoundEvent {
        event: SoundEvent,
        rel_path: Option<String>,
    },
    PreviewSoundPath(PathBuf),
    PickAudioFileDialog(SoundEvent),
    AudioFilePicked {
        event: SoundEvent,
        src: Option<PathBuf>,
    },
    ImportPathInputChanged(String),
    ImportAudioFromInput(SoundEvent),
    ReloadPackages,
}

pub struct StylingState {
    packages: Vec<StylePackageInfo>,
    pack_previews: HashMap<String, StylePackPreview>,
    new_style_name: String,
    new_style_error: Option<String>,
    surface_alpha: f32,
    rounding_scale: f32,
    sound_volume: f32,
    layout_summary: String,
    layout_error: Option<String>,
    layout_editor_open: bool,
    layout_editor_style: String,
    layout_content: text_editor::Content,
    layout_editor_status: Option<String>,
    sound_picker_event: Option<SoundEvent>,
    import_path_input: String,
    status_note: Option<String>,
    backdrop_error: Arc<Mutex<Option<String>>>,
    overlay_error: Arc<Mutex<Option<String>>>,
}

impl Default for StylingState {
    fn default() -> Self {
        Self::new()
    }
}

impl StylingState {
    pub fn new() -> Self {
        let cfg = config::get();
        let packages = config::list_styles();
        let pack_previews = build_style_pack_previews_from_config(&cfg, &packages);
        let layout_path = config::style_layout_path(&cfg.button_style);
        let raw_layout = fs::read_to_string(&layout_path)
            .unwrap_or_else(|_| STARTER_LAYOUT_TEMPLATE.to_string());
        Self {
            packages,
            pack_previews,
            new_style_name: String::new(),
            new_style_error: None,
            surface_alpha: (cfg.hyprland.glass_opacity as f32).clamp(0.35, 1.0),
            rounding_scale: (cfg.hyprland.rounding_scale as f32).clamp(0.0, 1.0),
            sound_volume: (cfg.sound_volume as f32).clamp(0.0, 1.0),
            layout_summary: layout::active_layout_summary(&cfg),
            layout_error: layout::last_error(),
            layout_editor_open: false,
            layout_editor_style: cfg.button_style.clone(),
            layout_content: text_editor::Content::with_text(&raw_layout),
            layout_editor_status: None,
            sound_picker_event: None,
            import_path_input: String::new(),
            status_note: None,
            backdrop_error: crate::shader::backdrop_error_slot(),
            overlay_error: crate::shader::overlay_error_slot(),
        }
    }

    pub fn invalidate(&mut self) {
        self.sound_picker_event = None;
    }

    pub fn sync_from_config(&mut self) {
        let cfg = config::get();
        self.packages = config::list_styles();
        self.pack_previews = build_style_pack_previews_from_config(&cfg, &self.packages);
        self.surface_alpha = (cfg.hyprland.glass_opacity as f32).clamp(0.35, 1.0);
        self.rounding_scale = (cfg.hyprland.rounding_scale as f32).clamp(0.0, 1.0);
        self.sound_volume = (cfg.sound_volume as f32).clamp(0.0, 1.0);
        self.layout_summary = layout::active_layout_summary(&cfg);
        self.layout_error = layout::last_error();
    }

    pub fn on_bus_event(&mut self, event: &BusEvent) {
        match event {
            BusEvent::Custom { topic, payload } if topic == "style:watched" => {
                self.status_note = Some(format!("Hot-reloaded {} via notify", payload));
                self.sync_from_config();
            }
            BusEvent::Core(CoreEvent::LayoutChanged)
            | BusEvent::Core(CoreEvent::StyleReloaded)
            | BusEvent::Core(CoreEvent::ThemeChanged) => {
                self.sync_from_config();
            }
            _ => {}
        }
    }

    fn load_layout_editor_for(&mut self, style_key: &str) {
        self.layout_editor_style = style_key.to_string();
        let path = config::style_layout_path(style_key);
        let raw = fs::read_to_string(&path).unwrap_or_else(|_| STARTER_LAYOUT_TEMPLATE.to_string());
        self.layout_content = text_editor::Content::with_text(&raw);
        self.layout_editor_status = None;
    }

    fn import_audio_into_style(&mut self, snd_key: &str, event: SoundEvent, src: &Path) {
        if !src.is_file() {
            self.status_note = Some(format!("Audio file not found: {}", src.display()));
            return;
        }
        let base_d = config::style_dir(snd_key);
        let dest_dir = config::style_sounds_dir(snd_key);
        let _ = fs::create_dir_all(&dest_dir);
        let Some(fname) = src.file_name() else {
            return;
        };
        let dest_path = dest_dir.join(fname);
        if src != dest_path {
            if let Err(e) = fs::copy(src, &dest_path) {
                self.status_note = Some(format!("Copy failed: {}", e));
                return;
            }
        }
        let rel_val = dest_path
            .strip_prefix(&base_d)
            .map(|r| r.to_string_lossy().to_string())
            .unwrap_or_else(|_| format!("assets/sounds/{}", fname.to_string_lossy()));
        match sounds::save_sound_binding(snd_key, event, Some(&rel_val)) {
            Ok(()) => {
                sounds::preview_sound_file(&dest_path);
                self.packages = config::list_styles();
                self.status_note = Some(format!("Bound {} -> {}", event.key(), rel_val));
                self.sound_picker_event = None;
                self.import_path_input.clear();
            }
            Err(e) => {
                self.status_note = Some(e);
            }
        }
    }

    pub fn update(&mut self, msg: StylingMsg, ctx: &mut ModuleContext<'_>) -> Task<StylingMsg> {
        match msg {
            StylingMsg::Refresh => {
                self.sync_from_config();
                Task::none()
            }
            StylingMsg::SelectStyle(key) => {
                ctx.play_sound("button_click");
                let layout_dirty = !config::get().layout_unlinked;
                config::update(|c| c.button_style = key.clone());
                sounds::reload_active_pack();
                if layout_dirty {
                    layout::force_reload();
                    ctx.events.publish(CoreEvent::LayoutChanged);
                }
                ctx.events.publish(CoreEvent::StyleReloaded);
                self.sync_from_config();
                if self.layout_editor_open {
                    self.load_layout_editor_for(&key);
                }
                Task::none()
            }
            StylingMsg::NewStyleNameChanged(val) => {
                self.new_style_name = val;
                self.new_style_error = None;
                Task::none()
            }
            StylingMsg::CreateNewStyle => {
                ctx.play_sound("button_click");
                match config::create_new_style(&self.new_style_name) {
                    Ok(key) => {
                        self.new_style_name.clear();
                        self.new_style_error = None;
                        config::update(|c| c.button_style = key.clone());
                        sounds::reload_active_pack();
                        layout::force_reload();
                        ctx.events.publish(CoreEvent::LayoutChanged);
                        ctx.events.publish(CoreEvent::StyleReloaded);
                        self.sync_from_config();
                        self.status_note = Some(format!("Created style package '{}'", key));
                    }
                    Err(e) => {
                        self.new_style_error = Some(e);
                    }
                }
                Task::none()
            }
            StylingMsg::OpenStylesDir => {
                ctx.play_sound("button_click");
                let _ = Command::new("xdg-open").arg(config::styles_dir()).spawn();
                Task::none()
            }
            StylingMsg::OpenActiveStyleDir => {
                ctx.play_sound("button_click");
                let key = config::get().button_style;
                let _ = Command::new("xdg-open").arg(config::style_dir(&key)).spawn();
                Task::none()
            }
            StylingMsg::EditCssExternal => {
                ctx.play_sound("button_click");
                let key = config::get().button_style;
                let _ = Command::new("xdg-open")
                    .arg(config::style_css_path(&key))
                    .spawn();
                Task::none()
            }
            StylingMsg::EditSoundsExternal => {
                ctx.play_sound("button_click");
                let key = config::get().button_style;
                let _ = Command::new("xdg-open")
                    .arg(config::style_sounds_path(&key))
                    .spawn();
                Task::none()
            }
            StylingMsg::ToggleLayoutEditor => {
                ctx.play_sound("button_click");
                self.layout_editor_open = !self.layout_editor_open;
                if self.layout_editor_open {
                    let key = config::get().button_style;
                    self.load_layout_editor_for(&key);
                }
                Task::none()
            }
            StylingMsg::LayoutEditorAction(action) => {
                self.layout_content.perform(action);
                Task::none()
            }
            StylingMsg::SaveInlineLayout => {
                ctx.play_sound("button_click");
                let raw = self.layout_content.text();
                let key = if self.layout_editor_style.trim().is_empty() {
                    config::get().button_style
                } else {
                    self.layout_editor_style.clone()
                };
                match layout::parse_layout(&raw, &key) {
                    Ok(spec) => {
                        let p = config::style_layout_path(&key);
                        if let Some(parent) = p.parent() {
                            let _ = fs::create_dir_all(parent);
                        }
                        match fs::write(&p, &raw) {
                            Ok(()) => {
                                layout::force_reload();
                                self.packages = config::list_styles();
                                self.layout_summary = layout::active_layout_summary(&config::get());
                                self.layout_error = layout::last_error();
                                self.layout_editor_status = Some(format!(
                                    "Saved {}.layout ({}) & applied!",
                                    key, spec.name
                                ));
                                ctx.events.publish(CoreEvent::LayoutChanged);
                                ctx.events.publish(CoreEvent::StyleReloaded);
                            }
                            Err(e) => {
                                self.layout_editor_status = Some(format!("Write failed: {}", e));
                            }
                        }
                    }
                    Err(err) => {
                        self.layout_editor_status = Some(format!("Parse error: {}", err));
                    }
                }
                Task::none()
            }
            StylingMsg::LoadStarterLayoutTemplate => {
                ctx.play_sound("button_click");
                self.layout_content = text_editor::Content::with_text(STARTER_LAYOUT_TEMPLATE);
                self.layout_editor_status =
                    Some("Loaded starter template (click Save & Apply to write).".to_string());
                Task::none()
            }
            StylingMsg::OpenLayoutExternal => {
                ctx.play_sound("button_click");
                let key = config::get().button_style;
                let p = config::ensure_starter_layout_file(&key, STARTER_LAYOUT_TEMPLATE);
                layout::force_reload();
                self.load_layout_editor_for(&key);
                self.layout_editor_open = true;
                ctx.events.publish(CoreEvent::LayoutChanged);
                let _ = Command::new("xdg-open").arg(&p).spawn();
                Task::none()
            }
            StylingMsg::ToggleLayoutUnlinked => {
                ctx.play_sound("button_click");
                config::update(|c| {
                    c.layout_unlinked = !c.layout_unlinked;
                    if c.layout_unlinked && c.layout_preset.trim().is_empty() {
                        if config::style_has_layout(&c.button_style) {
                            c.layout_preset = format!("style:{}", c.button_style);
                        } else {
                            c.layout_preset = CLASSIC_PRESET_KEY.to_string();
                        }
                    }
                });
                layout::force_reload();
                ctx.events.publish(CoreEvent::LayoutChanged);
                ctx.events.publish(CoreEvent::StyleReloaded);
                self.sync_from_config();
                Task::none()
            }
            StylingMsg::SelectLayoutPreset(preset) => {
                ctx.play_sound("button_click");
                config::update(|c| {
                    c.layout_unlinked = true;
                    c.layout_preset = preset;
                });
                layout::force_reload();
                ctx.events.publish(CoreEvent::LayoutChanged);
                ctx.events.publish(CoreEvent::StyleReloaded);
                self.sync_from_config();
                Task::none()
            }
            StylingMsg::SelectShell(shell_id) => {
                ctx.play_sound("button_click");
                config::update(|c| {
                    c.active_shell = shell_id;
                });
                layout::force_reload();
                ctx.events.publish(CoreEvent::LayoutChanged);
                ctx.events.publish(CoreEvent::StyleReloaded);
                self.sync_from_config();
                Task::none()
            }
            StylingMsg::ToggleShaders(enabled) => {
                ctx.play_sound("button_click");
                config::update(|c| c.shaders_enabled = enabled);
                ctx.events.publish(CoreEvent::StyleReloaded);
                self.sync_from_config();
                Task::none()
            }
            StylingMsg::ToggleShaderUnlinked => {
                ctx.play_sound("button_click");
                config::update(|c| {
                    c.shader_unlinked = !c.shader_unlinked;
                    if c.shader_unlinked && c.shader_style.trim().is_empty() {
                        c.shader_style = c.button_style.clone();
                    }
                });
                ctx.events.publish(CoreEvent::StyleReloaded);
                ctx.events.publish(CoreEvent::ThemeChanged);
                self.sync_from_config();
                Task::none()
            }
            StylingMsg::SetShaderFps(cap) => {
                ctx.play_sound("button_click");
                config::update(|c| c.shader_fps_cap = cap);
                ctx.events.publish(CoreEvent::StyleReloaded);
                self.sync_from_config();
                Task::none()
            }
            StylingMsg::SelectShaderStyle(key) => {
                ctx.play_sound("button_click");
                config::update(|c| {
                    c.shader_unlinked = true;
                    c.shader_style = key;
                });
                ctx.events.publish(CoreEvent::StyleReloaded);
                ctx.events.publish(CoreEvent::ThemeChanged);
                self.sync_from_config();
                Task::none()
            }
            StylingMsg::OpenShadersDir => {
                ctx.play_sound("button_click");
                let cfg = config::get();
                let key = active_shader_style_key(&cfg).unwrap_or(cfg.button_style);
                let dir = config::ensure_style_shaders_dir(&key);
                let _ = Command::new("xdg-open").arg(&dir).spawn();
                Task::none()
            }
            StylingMsg::OpenOrCreateShaderFile { filename, template } => {
                ctx.play_sound("button_click");
                let cfg = config::get();
                let key = active_shader_style_key(&cfg).unwrap_or(cfg.button_style);
                let path = config::ensure_starter_shader_file(&key, filename, template);
                ctx.events.publish(CoreEvent::StyleReloaded);
                ctx.events.publish(CoreEvent::ThemeChanged);
                self.sync_from_config();
                self.status_note = Some(format!("Ready: {}", path.display()));
                let _ = Command::new("xdg-open").arg(&path).spawn();
                Task::none()
            }
            StylingMsg::SelectColorGrade(preset) => {
                ctx.play_sound("button_click");
                config::update(|c| c.color_grade_preset = preset);
                ctx.events.publish(CoreEvent::ThemeChanged);
                ctx.events.publish(CoreEvent::StyleReloaded);
                self.sync_from_config();
                Task::none()
            }
            StylingMsg::SurfaceAlphaChanged(alpha) => {
                let clamped = alpha.clamp(0.35, 1.0);
                self.surface_alpha = clamped;
                config::update_in_memory(|c| c.hyprland.glass_opacity = clamped as f64);
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }
            StylingMsg::SurfaceAlphaCommit => {
                config::flush_to_disk();
                Task::none()
            }
            StylingMsg::RoundingScaleChanged(r) => {
                let clamped = r.clamp(0.0, 1.0);
                self.rounding_scale = clamped;
                let updated =
                    config::update_in_memory(|c| c.hyprland.rounding_scale = clamped as f64);
                let px = config::hypr_rounding_px(&updated.hyprland);
                config::hypr_set_keyword("decoration:rounding", &px.to_string());
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }
            StylingMsg::RoundingScaleCommit => {
                config::flush_to_disk();
                self.sync_from_config();
                Task::none()
            }
            StylingMsg::ToggleSounds(enabled) => {
                config::update(|c| c.sounds_enabled = enabled);
                sounds::reload_active_pack();
                ctx.events.publish(CoreEvent::StyleReloaded);
                if enabled {
                    ctx.play_sound("button_click");
                }
                Task::none()
            }
            StylingMsg::ToggleSoundUnlinked => {
                ctx.play_sound("button_click");
                config::update(|c| {
                    c.sound_unlinked = !c.sound_unlinked;
                    if c.sound_unlinked && c.sound_style.trim().is_empty() {
                        c.sound_style = c.button_style.clone();
                    }
                });
                sounds::reload_active_pack();
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }
            StylingMsg::SelectSoundStyle(key) => {
                ctx.play_sound("button_click");
                config::update(|c| {
                    c.sound_unlinked = true;
                    c.sound_style = key;
                });
                sounds::reload_active_pack();
                ctx.events.publish(CoreEvent::StyleReloaded);
                Task::none()
            }
            StylingMsg::SoundVolumeChanged(v) => {
                let clamped = v.clamp(0.0, 1.0);
                self.sound_volume = clamped;
                config::update_in_memory(|c| c.sound_volume = clamped as f64);
                Task::none()
            }
            StylingMsg::SoundVolumeCommit => {
                config::flush_to_disk();
                Task::none()
            }
            StylingMsg::PreviewActiveSoundPack => {
                sounds::preview_active_pack();
                Task::none()
            }
            StylingMsg::OpenSoundsDir => {
                ctx.play_sound("button_click");
                let cfg = config::get();
                if let Some(sk) = sounds::active_sound_style_key(&cfg) {
                    let _ = Command::new("xdg-open")
                        .arg(config::style_sounds_dir(&sk))
                        .spawn();
                }
                Task::none()
            }
            StylingMsg::OpenSoundPicker(ev) => {
                ctx.play_sound("button_click");
                self.sound_picker_event = Some(ev);
                self.import_path_input.clear();
                Task::none()
            }
            StylingMsg::CloseSoundPicker => {
                self.sound_picker_event = None;
                Task::none()
            }
            StylingMsg::BindSoundEvent { event, rel_path } => {
                ctx.play_sound("button_click");
                let cfg = config::get();
                if let Some(sk) = sounds::active_sound_style_key(&cfg) {
                    match sounds::save_sound_binding(&sk, event, rel_path.as_deref()) {
                        Ok(()) => {
                            self.packages = config::list_styles();
                            self.sound_picker_event = None;
                            self.status_note = Some(match rel_path {
                                Some(r) => format!("Bound {} -> {}", event.key(), r),
                                None => format!("Cleared {} binding", event.key()),
                            });
                        }
                        Err(e) => {
                            self.status_note = Some(e);
                        }
                    }
                }
                Task::none()
            }
            StylingMsg::PreviewSoundPath(p) => {
                sounds::preview_sound_file(&p);
                Task::none()
            }
            StylingMsg::PickAudioFileDialog(event) => {
                ctx.play_sound("button_click");
                spawn_blocking_task(move || {
                    let src = pick_audio_file_external(event);
                    StylingMsg::AudioFilePicked { event, src }
                })
            }
            StylingMsg::AudioFilePicked { event, src } => {
                if let Some(src_path) = src {
                    let cfg = config::get();
                    if let Some(sk) = sounds::active_sound_style_key(&cfg) {
                        self.import_audio_into_style(&sk, event, &src_path);
                    }
                } else {
                    self.status_note = Some(
                        "No file selected (or paste an audio file path below).".to_string(),
                    );
                }
                Task::none()
            }
            StylingMsg::ImportPathInputChanged(val) => {
                self.import_path_input = val;
                Task::none()
            }
            StylingMsg::ImportAudioFromInput(event) => {
                ctx.play_sound("button_click");
                let trimmed = self.import_path_input.trim();
                if !trimmed.is_empty() {
                    let p = config::expand_path(trimmed);
                    let cfg = config::get();
                    if let Some(sk) = sounds::active_sound_style_key(&cfg) {
                        self.import_audio_into_style(&sk, event, &p);
                    }
                }
                Task::none()
            }
            StylingMsg::ReloadPackages => {
                ctx.play_sound("button_click");
                let _ = config::reload_from_disk();
                layout::force_reload();
                sounds::reload_active_pack();
                self.sync_from_config();
                self.status_note = Some("Reloaded styles, .layout, themes, and sounds".to_string());
                ctx.events.publish(CoreEvent::LayoutChanged);
                ctx.events.publish(CoreEvent::StyleReloaded);
                ctx.events.publish(CoreEvent::ThemeChanged);
                Task::none()
            }
        }
    }

    pub fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, StylingMsg> {
        let cfg = config::get();
        let active_sound_key = sounds::active_sound_style_key(&cfg);
        let active_shader_key = active_shader_style_key(&cfg);

        let mut col = column![].spacing(10);

        if let Some(ref note) = self.status_note {
            col = col.push(sys_card(
                tokens,
                text(note).size(tokens.fs(11.0)).color(tokens.accent2(0.95)),
            ));
        }

        // ==========================================
        // CARD 1: STYLE PACKS (CSS + ASSETS)
        // ==========================================
        col = col.push(section_header(tokens, "STYLE PACKS (CSS + ASSETS)"));

        let mut style_grid = column![].spacing(6);
        for chunk in self.packages.chunks(2) {
            let mut r = row![].spacing(6);
            for pkg in chunk {
                let active = cfg.button_style == pkg.key;
                let asset_count = usize::from(pkg.sound_count > 0)
                    + usize::from(pkg.has_layout)
                    + usize::from(pkg.has_shaders);
                let base = if asset_count > 0 {
                    format!("{} ({})", pkg.name, asset_count)
                } else {
                    pkg.name.clone()
                };
                let lbl = if active {
                    format!("✓ {}", base)
                } else {
                    base
                };
                r = r.push(
                    style_pack_preview_btn(
                        tokens,
                        self.pack_previews.get(&pkg.key),
                        lbl,
                        active,
                        StylingMsg::SelectStyle(pkg.key.clone()),
                    )
                    .width(Length::Fill),
                );
            }
            if chunk.len() == 1 {
                r = r.push(Space::new().width(Length::Fill));
            }
            style_grid = style_grid.push(r);
        }

        let mut pack_col = column![
            subnote(
                tokens,
                format!(
                    "Folder: ~/.config/lily-dashboard/styles/{}/  (assets/sounds/, assets/images/, shaders/, .css, .sounds, .layout)",
                    cfg.button_style
                ),
            ),
            style_grid,
            row![
                plan_fmt_btn(
                    tokens,
                    text("Open Styles Dir").size(tokens.fs(11.0)),
                    false,
                    StylingMsg::OpenStylesDir,
                )
                .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text("Open Style Folder").size(tokens.fs(11.0)),
                    false,
                    StylingMsg::OpenActiveStyleDir,
                )
                .width(Length::Fill),
            ]
            .spacing(6),
            row![
                plan_fmt_btn(
                    tokens,
                    text("Edit .css").size(tokens.fs(11.0)),
                    false,
                    StylingMsg::EditCssExternal,
                )
                .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text("Edit .sounds").size(tokens.fs(11.0)),
                    false,
                    StylingMsg::EditSoundsExternal,
                )
                .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text(if self.layout_editor_open {
                        "▾ .layout"
                    } else {
                        "Edit .layout"
                    })
                    .size(tokens.fs(11.0)),
                    self.layout_editor_open,
                    StylingMsg::ToggleLayoutEditor,
                )
                .width(Length::Fill),
            ]
            .spacing(6),
            row![
                themed_input(
                    tokens,
                    "New style name (e.g. Retro CRT)...",
                    &self.new_style_name,
                    StylingMsg::NewStyleNameChanged,
                )
                .on_submit(StylingMsg::CreateNewStyle)
                .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text("+ New Style").size(tokens.fs(11.0)),
                    false,
                    StylingMsg::CreateNewStyle,
                ),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        ]
        .spacing(8);

        if let Some(ref err) = self.new_style_error {
            pack_col = pack_col.push(text(err).size(tokens.fs(11.0)).color(tokens.accent(1.0)));
        }

        pack_col = pack_col
            .push(
                row![
                    text(format!("Surface Opacity ({:.0}%)", self.surface_alpha * 100.0))
                        .size(tokens.fs(11.0))
                        .color(tokens.fg_muted())
                        .width(Length::FillPortion(2)),
                    themed_slider(tokens, 0.35..=0.99, self.surface_alpha, StylingMsg::SurfaceAlphaChanged)
                        .step(0.02_f32)
                        .on_release(StylingMsg::SurfaceAlphaCommit)
                        .width(Length::FillPortion(3)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .push(
                row![
                    text(format!("Rounding Scale ({:.0}%)", self.rounding_scale * 100.0))
                        .size(tokens.fs(11.0))
                        .color(tokens.fg_muted())
                        .width(Length::FillPortion(2)),
                    themed_slider(tokens, 0.0..=1.0, self.rounding_scale, StylingMsg::RoundingScaleChanged)
                        .step(0.05_f32)
                        .on_release(StylingMsg::RoundingScaleCommit)
                        .width(Length::FillPortion(3)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .push(
                primary_btn(
                    tokens,
                    "󰑓 Reload Style Packages & Layout",
                    StylingMsg::ReloadPackages,
                )
                .width(Length::Fill),
            );

        col = col.push(sys_card(tokens, pack_col));

        // ==========================================
        // CARD 2: DASHBOARD LAYOUT, INLINE .layout EDITOR & SHELL OVERRIDE
        // ==========================================
        col = col.push(section_header(tokens, "DASHBOARD LAYOUT & SHELL OVERRIDE"));

        let mut layout_col = column![
            row![
                text("Active Layout")
                    .size(tokens.fs(12.0))
                    .color(tokens.fg_main())
                    .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text(if cfg.layout_unlinked {
                        "󰌸 Unlinked"
                    } else {
                        "󰌷 Linked to Style"
                    })
                    .size(tokens.fs(11.0)),
                    !cfg.layout_unlinked,
                    StylingMsg::ToggleLayoutUnlinked,
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            subnote(tokens, &self.layout_summary),
        ]
        .spacing(8);

        if let Some(ref err) = self.layout_error {
            layout_col = layout_col.push(
                text(format!("󰀦 Fallback active (Classic Sidebar): {}", err))
                    .size(tokens.fs(11.0))
                    .color(tokens.accent(1.0)),
            );
        }

        if cfg.layout_unlinked {
            let active_preset = if cfg.layout_preset.trim().is_empty() {
                CLASSIC_PRESET_KEY
            } else {
                cfg.layout_preset.trim()
            };

            let mut preset_items: Vec<(String, String, bool)> = Vec::new();
            for &(pkey, pname, _) in BUILTIN_PRESETS {
                let sel = active_preset == pkey;
                preset_items.push((
                    pkey.to_string(),
                    if sel {
                        format!("✓ {}", pname)
                    } else {
                        pname.to_string()
                    },
                    sel,
                ));
            }
            for pkg in &self.packages {
                if !pkg.has_layout {
                    continue;
                }
                let pkey = format!("style:{}", pkg.key);
                let sel = active_preset == pkey;
                preset_items.push((
                    pkey,
                    if sel {
                        format!("✓ {} (.layout)", pkg.name)
                    } else {
                        format!("{} (.layout)", pkg.name)
                    },
                    sel,
                ));
            }

            let mut preset_grid = column![].spacing(5);
            for chunk in preset_items.chunks(2) {
                let mut r = row![].spacing(5);
                for (pkey, label, active) in chunk {
                    r = r.push(
                        plan_fmt_btn(
                            tokens,
                            text(label.clone()).size(tokens.fs(11.0)),
                            *active,
                            StylingMsg::SelectLayoutPreset(pkey.clone()),
                        )
                        .width(Length::Fill),
                    );
                }
                if chunk.len() == 1 {
                    r = r.push(Space::new().width(Length::Fill));
                }
                preset_grid = preset_grid.push(r);
            }
            layout_col = layout_col.push(preset_grid);
        } else {
            let note = if config::style_has_layout(&cfg.button_style) {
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
            layout_col = layout_col.push(subnote(tokens, note));
        }

        if self.layout_editor_open {
            let lay_editor = text_editor(&self.layout_content)
                .height(Length::Fixed(190.0))
                .size(tokens.fs(11.0))
                .on_action(StylingMsg::LayoutEditorAction)
                .style(inline_editor_style(tokens));

            let mut ed_box = column![
                row![
                    subnote(
                        tokens,
                        format!(
                            "Inline .layout Editor ({}/{}.layout)",
                            self.layout_editor_style, self.layout_editor_style
                        ),
                    ),
                    Space::new().width(Length::Fill),
                    line_del_btn(
                        tokens,
                        "Hide",
                        StylingMsg::ToggleLayoutEditor,
                    ),
                ]
                .align_y(Alignment::Center),
                lay_editor,
                row![
                    primary_btn(tokens, "Save & Apply", StylingMsg::SaveInlineLayout)
                        .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("Starter Template").size(tokens.fs(11.0)),
                        false,
                        StylingMsg::LoadStarterLayoutTemplate,
                    ),
                    plan_fmt_btn(
                        tokens,
                        text("Open Externally").size(tokens.fs(11.0)),
                        false,
                        StylingMsg::OpenLayoutExternal,
                    ),
                ]
                .spacing(6),
            ]
            .spacing(6);

            if let Some(ref st) = self.layout_editor_status {
                ed_box = ed_box.push(text(st).size(tokens.fs(11.0)).color(tokens.accent2(0.95)));
            }
            layout_col = layout_col.push(ed_box);
        }

        // Shell Override (@dash-kind: shell)
        let shell_mods: Vec<_> = crate::modules_gen::all_modules()
            .into_iter()
            .filter(|m| m.kind == ModuleKind::Shell)
            .collect();

        if shell_mods.is_empty() {
            layout_col = layout_col.push(subnote(
                tokens,
                "Shell Override (@dash-kind: shell): none installed — drop a shell module in modules/ and press Reload Dashboard.",
            ));
        } else {
            layout_col = layout_col.push(
                text("Shell Override (@dash-kind: shell)")
                    .size(tokens.fs(12.0))
                    .color(tokens.fg_main()),
            );
            let active_shell = cfg.active_shell.trim();
            let std_active =
                active_shell.is_empty() || !shell_mods.iter().any(|m| m.id == active_shell);
            let mut shell_items: Vec<(String, String, bool)> = vec![(
                String::new(),
                if std_active {
                    "✓ Standard Shell".to_string()
                } else {
                    "Standard Shell".to_string()
                },
                std_active,
            )];
            for sm in &shell_mods {
                let sel = active_shell == sm.id;
                shell_items.push((
                    sm.id.to_string(),
                    if sel {
                        format!("✓ {}", sm.title)
                    } else {
                        sm.title.to_string()
                    },
                    sel,
                ));
            }
            let mut shell_grid = column![].spacing(5);
            for chunk in shell_items.chunks(2) {
                let mut r = row![].spacing(5);
                for (sid, label, active) in chunk {
                    r = r.push(
                        plan_fmt_btn(
                            tokens,
                            text(label.clone()).size(tokens.fs(11.0)),
                            *active,
                            StylingMsg::SelectShell(sid.clone()),
                        )
                        .width(Length::Fill),
                    );
                }
                if chunk.len() == 1 {
                    r = r.push(Space::new().width(Length::Fill));
                }
                shell_grid = shell_grid.push(r);
            }
            layout_col = layout_col.push(shell_grid);
        }

        col = col.push(sys_card(tokens, layout_col));

        // ==========================================
        // CARD 3: STYLE SHADERS (WGSL / GLSL) & COLOR GRADING
        // ==========================================
        col = col.push(section_header(tokens, "STYLE SHADERS (WGSL / GLSL) & GRADING"));

        let shader_status_label = if !cfg.shaders_enabled {
            "Shaders disabled (0 Hz idle)".to_string()
        } else if cfg.shader_unlinked {
            match active_shader_key.as_deref() {
                Some(k) => format!("Shader pack: {} (unlinked)", k),
                None => "Shader pack: None (unlinked, 0 Hz idle)".to_string(),
            }
        } else {
            format!("Shader pack: {} (linked to style)", cfg.button_style)
        };

        let cur_fps = cfg.shader_fps_cap.trim().to_ascii_lowercase();
        let mut shader_col = column![
            row![
                text("Enable Style Shaders (WGSL / GLSL)")
                    .size(tokens.fs(12.0))
                    .width(Length::Fill),
                toggler(cfg.shaders_enabled)
                    .on_toggle(StylingMsg::ToggleShaders)
                    .style(tokens.toggler_style()),
                plan_fmt_btn(
                    tokens,
                    text(if cfg.shader_unlinked {
                        "󰌸 Unlinked"
                    } else {
                        "󰌷 Linked to Style"
                    })
                    .size(tokens.fs(11.0)),
                    !cfg.shader_unlinked,
                    StylingMsg::ToggleShaderUnlinked,
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            row![
                text("Shader FPS Cap")
                    .size(tokens.fs(11.0))
                    .color(tokens.fg_muted())
                    .width(Length::Fill),
                segmented_picker_row(
                    tokens,
                    vec![
                        (
                            "30 FPS".to_string(),
                            cur_fps == "30",
                            StylingMsg::SetShaderFps("30".to_string()),
                        ),
                        (
                            "60 FPS".to_string(),
                            cur_fps != "30" && cur_fps != "monitor",
                            StylingMsg::SetShaderFps("60".to_string()),
                        ),
                        (
                            "Monitor".to_string(),
                            cur_fps == "monitor",
                            StylingMsg::SetShaderFps("monitor".to_string()),
                        ),
                    ],
                    11.0,
                    5.0,
                    false,
                ),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
            subnote(tokens, shader_status_label),
            subnote(tokens, format!("Backdrop: {}", tokens.shader_source_label)),
            subnote(tokens, format!("Overlay: {}", tokens.overlay_source_label)),
        ]
        .spacing(7);

        // Preserved Independent Shader Pack selector
        if cfg.shader_unlinked {
            let is_none = active_shader_key.is_none();
            let mut pack_items: Vec<(String, String, bool)> = vec![(
                "none".to_string(),
                if is_none {
                    "✓ None".to_string()
                } else {
                    "None".to_string()
                },
                is_none,
            )];
            for pkg in &self.packages {
                let is_sel = active_shader_key
                    .as_deref()
                    .is_some_and(|k| k.eq_ignore_ascii_case(&pkg.key));
                let base = if pkg.shader_count > 0 {
                    format!("{} ({})", pkg.name, pkg.shader_count)
                } else {
                    pkg.name.clone()
                };
                pack_items.push((
                    pkg.key.clone(),
                    if is_sel {
                        format!("✓ {}", base)
                    } else {
                        base
                    },
                    is_sel,
                ));
            }
            let mut pack_grid = column![].spacing(5);
            for chunk in pack_items.chunks(3) {
                let mut r = row![].spacing(5);
                for (key, label, active) in chunk {
                    r = r.push(
                        plan_fmt_btn(
                            tokens,
                            text(label.clone()).size(tokens.fs(11.0)),
                            *active,
                            StylingMsg::SelectShaderStyle(key.clone()),
                        )
                        .width(Length::Fill),
                    );
                }
                for _ in chunk.len()..3 {
                    r = r.push(Space::new().width(Length::Fill));
                }
                pack_grid = pack_grid.push(r);
            }
            shader_col = shader_col
                .push(subnote(tokens, "INDEPENDENT SHADER PACK"))
                .push(pack_grid);
        }

        // Shader compile diagnostics
        let backdrop_err = tokens
            .backdrop_shader_error
            .clone()
            .or_else(|| self.backdrop_error.lock().ok().and_then(|g| g.clone()));
        let overlay_err = tokens
            .overlay_shader_error
            .clone()
            .or_else(|| self.overlay_error.lock().ok().and_then(|g| g.clone()));
        for (tag, err) in [
            ("backdrop", backdrop_err.as_deref()),
            ("overlay", overlay_err.as_deref()),
            ("grade.conf", tokens.grade_error.as_deref()),
        ] {
            if let Some(e) = err {
                shader_col = shader_col.push(
                    text(format!("󰀦 {} warning: {}", tag, e))
                        .size(tokens.fs(11.0))
                        .color(tokens.accent(1.0)),
                );
            }
        }

        // Starter file generators (shaders/)
        shader_col = shader_col
            .push(subnote(tokens, "SHADER FILES (STARTER GENERATORS)"))
            .push(
                row![
                    plan_fmt_btn(
                        tokens,
                        text("Open shaders/").size(tokens.fs(11.0)),
                        false,
                        StylingMsg::OpenShadersDir,
                    )
                    .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("backdrop.wgsl").size(tokens.fs(11.0)),
                        false,
                        StylingMsg::OpenOrCreateShaderFile {
                            filename: "backdrop.wgsl",
                            template: STARTER_BACKDROP_WGSL,
                        },
                    )
                    .width(Length::Fill),
                ]
                .spacing(6),
            )
            .push(
                row![
                    plan_fmt_btn(
                        tokens,
                        text("overlay.wgsl").size(tokens.fs(11.0)),
                        false,
                        StylingMsg::OpenOrCreateShaderFile {
                            filename: "overlay.wgsl",
                            template: STARTER_OVERLAY_WGSL,
                        },
                    )
                    .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("grade.conf").size(tokens.fs(11.0)),
                        false,
                        StylingMsg::OpenOrCreateShaderFile {
                            filename: "grade.conf",
                            template: STARTER_GRADE_CONF,
                        },
                    )
                    .width(Length::Fill),
                ]
                .spacing(6),
            )
            .push(subnote(
                tokens,
                "Post-process (post.wgsl): deferred (Stretch item)",
            ));

        // Color grading preset selector
        let cur_grade = cfg.color_grade_preset.trim().to_ascii_lowercase();
        let mut grade_grid = column![].spacing(5);
        for chunk in COLOR_GRADE_PRESETS.chunks(3) {
            let mut r = row![].spacing(5);
            for &(gkey, glabel) in chunk {
                let active = cur_grade == gkey || (gkey == "style" && cur_grade.is_empty());
                r = r.push(
                    plan_fmt_btn(
                        tokens,
                        text(if active {
                            format!("✓ {}", glabel)
                        } else {
                            glabel.to_string()
                        })
                        .size(tokens.fs(11.0)),
                        active,
                        StylingMsg::SelectColorGrade(gkey.to_string()),
                    )
                    .width(Length::Fill),
                );
            }
            for _ in chunk.len()..3 {
                r = r.push(Space::new().width(Length::Fill));
            }
            grade_grid = grade_grid.push(r);
        }
        shader_col = shader_col
            .push(subnote(tokens, "COLOR GRADING (grade.conf / PRESETS)"))
            .push(grade_grid);

        col = col.push(sys_card(tokens, shader_col));

        // ==========================================
        // CARD 4: DASHBOARD SOUNDS & LINKING
        // ==========================================
        col = col.push(section_header(tokens, "DASHBOARD SOUNDS & LINKING"));

        let mut snd_col = column![
            row![
                text("UI Sounds").size(tokens.fs(12.0)).width(Length::Fill),
                toggler(cfg.sounds_enabled)
                    .on_toggle(StylingMsg::ToggleSounds)
                    .style(tokens.toggler_style()),
                plan_fmt_btn(
                    tokens,
                    text(if cfg.sound_unlinked {
                        "󰌸 Unlinked"
                    } else {
                        "󰌷 Linked to Style"
                    })
                    .size(tokens.fs(11.0)),
                    !cfg.sound_unlinked,
                    StylingMsg::ToggleSoundUnlinked,
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            row![
                text("Dashboard Sounds Volume")
                    .size(tokens.fs(11.0))
                    .color(tokens.fg_muted())
                    .width(Length::Fill),
                score_badge(tokens, format!("{}%", (self.sound_volume * 100.0).round() as i32)),
                plan_fmt_btn(
                    tokens,
                    text("▶ Test").size(tokens.fs(11.0)),
                    false,
                    StylingMsg::PreviewActiveSoundPack,
                ),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
            themed_slider(tokens, 0.0..=1.0, self.sound_volume, StylingMsg::SoundVolumeChanged)
                .step(0.02_f32)
                .on_release(StylingMsg::SoundVolumeCommit)
                .width(Length::Fill),
        ]
        .spacing(8);

        if cfg.sound_unlinked {
            let is_silent = active_sound_key.is_none();
            let mut snd_items: Vec<(String, String, bool)> = vec![(
                "none".to_string(),
                if is_silent {
                    "✓ Silent".to_string()
                } else {
                    "Silent".to_string()
                },
                is_silent,
            )];
            for pkg in &self.packages {
                let is_sel = active_sound_key.as_deref() == Some(pkg.key.as_str());
                let base = if pkg.sound_count > 0 {
                    format!("{} ({})", pkg.name, pkg.sound_count)
                } else {
                    pkg.name.clone()
                };
                snd_items.push((
                    pkg.key.clone(),
                    if is_sel {
                        format!("✓ {}", base)
                    } else {
                        base
                    },
                    is_sel,
                ));
            }
            let mut snd_grid = column![].spacing(5);
            for chunk in snd_items.chunks(3) {
                let mut r = row![].spacing(5);
                for (key, label, active) in chunk {
                    r = r.push(
                        plan_fmt_btn(
                            tokens,
                            text(label.clone()).size(tokens.fs(11.0)),
                            *active,
                            StylingMsg::SelectSoundStyle(key.clone()),
                        )
                        .width(Length::Fill),
                    );
                }
                for _ in chunk.len()..3 {
                    r = r.push(Space::new().width(Length::Fill));
                }
                snd_grid = snd_grid.push(r);
            }
            snd_col = snd_col
                .push(subnote(tokens, "INDEPENDENT SOUND PACK"))
                .push(snd_grid);
        } else {
            let linked_name = self
                .packages
                .iter()
                .find(|s| s.key == cfg.button_style)
                .map(|s| s.name.as_str())
                .unwrap_or(cfg.button_style.as_str());
            snd_col = snd_col.push(subnote(
                tokens,
                format!(
                    "Linked: playing sounds from '{}' (click Unlink to mix CSS and sounds separately).",
                    linked_name
                ),
            ));
        }

        col = col.push(sys_card(tokens, snd_col));

        // ==========================================
        // CARD 5: EVENT SOUND BINDINGS
        // ==========================================
        if let Some(ref snd_key) = active_sound_key {
            let snd_display = self
                .packages
                .iter()
                .find(|s| &s.key == snd_key)
                .map(|s| s.name.as_str())
                .unwrap_or(snd_key.as_str());
            let avail_files = config::list_style_sound_files(snd_key);
            let parsed = sounds::parse_sounds_file(snd_key);
            let style_dir_path = config::style_dir(snd_key);

            col = col.push(section_header(tokens, "EVENT SOUND BINDINGS"));

            let mut bind_col = column![
                row![
                    text(format!("Pack: {}", snd_display))
                        .size(tokens.fs(12.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("Open sounds/").size(tokens.fs(11.0)),
                        false,
                        StylingMsg::OpenSoundsDir,
                    ),
                ]
                .align_y(Alignment::Center),
                subnote(
                    tokens,
                    if avail_files.is_empty() {
                        "No audio files in assets/sounds/ yet — click an event below to import .wav/.ogg/.mp3/.flac files.".to_string()
                    } else {
                        format!(
                            "{} audio file(s) detected in styles/{}/assets/sounds/",
                            avail_files.len(),
                            snd_key
                        )
                    },
                ),
            ]
            .spacing(6);

            for &(ev, _ev_key, ev_label) in sounds::ALL_EVENTS {
                let cur_raw = parsed.get(&ev).cloned();
                let pick_label = cur_raw
                    .as_deref()
                    .map(sounds::short_binding_label)
                    .unwrap_or_else(|| "None".to_string());

                let resolved_opt = cur_raw.as_deref().and_then(|raw_v| {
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
                    if first_part.is_empty() {
                        None
                    } else if Path::new(first_part).is_absolute() {
                        Some(PathBuf::from(first_part))
                    } else {
                        config::resolve_case_insensitive(&style_dir_path, first_part)
                    }
                });

                let mut play_btn = line_del_btn(
                    tokens,
                    "▶",
                    resolved_opt
                        .clone()
                        .map(StylingMsg::PreviewSoundPath)
                        .unwrap_or(StylingMsg::CloseSoundPicker),
                );
                if resolved_opt.is_none() {
                    play_btn = play_btn.disabled(true);
                }

                bind_col = bind_col.push(
                    row![
                        text(ev_label)
                            .size(tokens.fs(11.0))
                            .color(tokens.fg_main())
                            .width(Length::Fixed(128.0)),
                        plan_fmt_btn(
                            tokens,
                            text(pick_label).size(tokens.fs(11.0)),
                            cur_raw.is_some(),
                            StylingMsg::OpenSoundPicker(ev),
                        )
                        .width(Length::Fill),
                        play_btn,
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                );
            }

            col = col.push(sys_card(tokens, bind_col));
        }

        col.width(Length::Fill).into()
    }

    pub fn view_overlay<'a>(&'a self, tokens: &'a StyleTokens) -> Option<Element<'a, StylingMsg>> {
        let ev = self.sound_picker_event?;
        let cfg = config::get();
        let snd_key = sounds::active_sound_style_key(&cfg)?;
        let avail_files = config::list_style_sound_files(&snd_key);
        let style_dir_path = config::style_dir(&snd_key);

        let ev_title = sounds::ALL_EVENTS
            .iter()
            .find(|(e, _, _)| *e == ev)
            .map(|(_, _, lbl)| *lbl)
            .unwrap_or("Sound Event");

        let dismiss = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
            .on_press(StylingMsg::CloseSoundPicker)
            .on_right_press(StylingMsg::CloseSoundPicker);

        let mut list_col = column![
            row![
                text(ev_title).size(tokens.fs(12.0)).color(tokens.accent2(1.0)).width(Length::Fill),
                line_del_btn(tokens, "×", StylingMsg::CloseSoundPicker),
            ]
            .align_y(Alignment::Center),
            fav_item_btn(
                tokens,
                text("None (Silent)").size(tokens.fs(11.0)).width(Length::Fill),
                false,
                StylingMsg::BindSoundEvent {
                    event: ev,
                    rel_path: None,
                },
            )
            .width(Length::Fill),
        ]
        .spacing(5);

        if !avail_files.is_empty() {
            let mut files_col = column![].spacing(4);
            for rel in avail_files {
                let short = Path::new(&rel)
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| rel.clone());
                let abs_p = style_dir_path.join(&rel);
                files_col = files_col.push(
                    row![
                        fav_item_btn(
                            tokens,
                            text(short).size(tokens.fs(11.0)).width(Length::Fill),
                            false,
                            StylingMsg::BindSoundEvent {
                                event: ev,
                                rel_path: Some(rel),
                            },
                        )
                        .width(Length::Fill),
                        line_del_btn(
                            tokens,
                            "▶",
                            StylingMsg::PreviewSoundPath(abs_p),
                        ),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                );
            }
            list_col = list_col.push(
                themed_scrollable(tokens, files_col)
                    .height(Length::Fixed(150.0))
                    .width(Length::Fill),
            );
        }

        list_col = list_col.push(
            primary_btn(
                tokens,
                "+ Import Audio File...",
                StylingMsg::PickAudioFileDialog(ev),
            )
            .width(Length::Fill),
        );

        list_col = list_col.push(
            row![
                themed_input(
                    tokens,
                    "Or paste audio path...",
                    &self.import_path_input,
                    StylingMsg::ImportPathInputChanged,
                )
                .on_submit(StylingMsg::ImportAudioFromInput(ev))
                .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text("Import").size(tokens.fs(11.0)),
                    false,
                    StylingMsg::ImportAudioFromInput(ev),
                ),
            ]
            .spacing(4)
            .align_y(Alignment::Center),
        );

        let card = popover_card(tokens, list_col, 270.0);
        let overlay = container(mouse_area(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center);

        Some(stack![dismiss, overlay].into())
    }
}

fn pick_audio_file_external(ev: SoundEvent) -> Option<PathBuf> {
    let title = format!("Import Sound for {}", ev.key());
    let output = if bin_exists("zenity") {
        Command::new("zenity")
            .args([
                "--file-selection",
                "--title",
                &title,
                "--file-filter=Audio files | *.wav *.ogg *.oga *.flac *.mp3 *.opus *.aiff *.m4a",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
    } else if bin_exists("kdialog") {
        Command::new("kdialog")
            .args([
                "--getopenfilename",
                ".",
                "*.wav *.ogg *.oga *.flac *.mp3 *.opus *.aiff *.m4a | Audio Files",
                "--title",
                &title,
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
    } else if bin_exists("yad") {
        Command::new("yad")
            .args(["--file", "--title", &title])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
    } else {
        None
    }?;

    if !output.status.success() {
        return None;
    }
    let path_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if path_str.is_empty() {
        None
    } else {
        Some(PathBuf::from(path_str))
    }
}

fn inline_editor_style<'a>(
    tokens: &'a StyleTokens,
) -> impl Fn(&iced::Theme, text_editor::Status) -> text_editor::Style + 'a {
    move |_theme, status| {
        let focused = matches!(status, text_editor::Status::Focused { .. });
        text_editor::Style {
            background: Background::Color(tokens.bg_recessed(0.95)),
            border: Border {
                color: if focused {
                    tokens.accent(1.0)
                } else {
                    tokens.accent(0.35)
                },
                width: 1.0,
                radius: border::Radius::from((8.0 * tokens.rounding_scale).max(0.0)),
            },
            placeholder: tokens.fg_muted(),
            value: tokens.fg_main(),
            selection: tokens.selection(0.45),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starter_templates_validate_cleanly() {
        let (grade, grade_err) = crate::shader::grade::parse_grade_conf(STARTER_GRADE_CONF);
        assert!(grade_err.is_none());
        assert!(!grade.enabled);

        let layout_spec =
            layout::parse_layout(STARTER_LAYOUT_TEMPLATE, "starter").expect("starter layout");
        assert!(!layout_spec.is_classic_sidebar);

        for wgsl in [STARTER_BACKDROP_WGSL, STARTER_OVERLAY_WGSL] {
            assert!(wgsl.contains("struct Uniforms"));
            assert!(wgsl.contains("fn vs_main"));
            assert!(wgsl.contains("fn fs_main"));
        }
    }
}
