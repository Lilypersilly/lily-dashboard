#![allow(dead_code)]

//! Standalone bottom-right layer-shell window (`lily-iced-media-popout`) for live media.
//!
//! Streams MPRIS playback via `playerctl --follow` (parked at `0 Hz` on a `Condvar` when
//! disabled, and closing the layer-shell window completely whenever no media is active).
//! Collapses to a 6px edge sliver when the dashboard is closed, reveals a compact pill on
//! hover or dashboard open, and expands on click into a cover-art + transport card.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use iced::futures::channel::mpsc as futures_mpsc;
use iced::widget::{column, container, mouse_area, row, text, Space};
use iced::window::Id;
use iced::{
    border, stream, Alignment, Background, Border, Element, Length, Subscription, Task,
};
use iced_exwlshell::reexport::{
    Anchor, BlurOption, KeyboardInteractivity, Layer, LayerSize, Margin, NewLayerShellSettings,
    OutputOption,
};

use crate::chrome::spawn_blocking_task;
use crate::core::bin_exists;
use crate::core::blur;
use crate::core::layout::ResolvedRect;
use crate::core::module::wrap_element_with_style_shaders;
use crate::shader::{BackdropShader, OverlayShader};
use crate::style::frame::{
    load_bg_image_cached, make_cached_bg_image, CachedBgImage, FrameStyle, PerSideBorders,
    StyledFrame,
};
use crate::style::widgets::{icon_text, line_del_btn, plan_fmt_btn, subnote};
use crate::style::StyleTokens;
use crate::surfaces::async_sleep;
use crate::widgets::confirm_pulse;

pub const MEDIA_POPOUT_NAMESPACE: &str = "lily-iced-media-popout";
pub const SLIVER_W: u32 = 96;
pub const SLIVER_H: u32 = 6;
pub const PILL_W: u32 = 256;
pub const PILL_H: u32 = 36;
pub const CARD_W: u32 = 264;
pub const CARD_H_NO_ART: u32 = 138;
pub const CARD_H_WITH_ART: u32 = 272;
pub const STACK_GAP: u32 = 4;
const LEAVE_DEBOUNCE_MS: u64 = 240;

fn active_font_scale() -> f32 {
    (crate::core::config::get().font_scale as f32).clamp(0.75, 1.50)
}

fn scaled_pill_h(font_scale: f32) -> u32 {
    if font_scale > 1.15 {
        (PILL_H as f32 * font_scale).round() as u32
    } else {
        PILL_H
    }
}

fn scaled_card_h(has_art: bool, font_scale: f32) -> u32 {
    let base = if has_art { CARD_H_WITH_ART } else { CARD_H_NO_ART };
    if font_scale > 1.15 {
        let extra = ((font_scale - 1.0) * 32.0).round() as u32;
        base + extra
    } else {
        base
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaInfo {
    pub status: String, // "Playing", "Paused", or ""
    pub player: String,
    pub title: String,
    pub artist: String,
    pub art_url: String,
}

impl MediaInfo {
    pub fn is_active(&self) -> bool {
        (self.status == "Playing" || self.status == "Paused") && !self.title.is_empty()
    }

    pub fn is_playing(&self) -> bool {
        self.status == "Playing"
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopoutMode {
    Hidden,
    Sliver,
    Pill,
    Expanded,
}

#[derive(Clone, Debug)]
pub enum MediaBusEvent {
    State(MediaInfo),
    ArtLoaded {
        url: String,
        image: Option<Arc<CachedBgImage>>,
    },
}

#[derive(Default)]
struct WorkerControl {
    enabled: bool,
    shutdown: bool,
}

struct WorkerShared {
    ctrl: Mutex<WorkerControl>,
    cv: Condvar,
}

static WORKER_SHARED: OnceLock<Arc<WorkerShared>> = OnceLock::new();

fn worker_shared() -> &'static Arc<WorkerShared> {
    WORKER_SHARED.get_or_init(|| {
        Arc::new(WorkerShared {
            ctrl: Mutex::new(WorkerControl::default()),
            cv: Condvar::new(),
        })
    })
}

pub fn init(enabled: bool) {
    set_enabled(enabled);
}

pub fn set_enabled(enabled: bool) {
    let shared = worker_shared();
    if let Ok(mut guard) = shared.ctrl.lock() {
        guard.enabled = enabled;
        guard.shutdown = false;
    }
    shared.cv.notify_all();
}

pub fn shutdown() {
    let shared = worker_shared();
    if let Ok(mut guard) = shared.ctrl.lock() {
        guard.shutdown = true;
    }
    shared.cv.notify_all();
}

pub fn subscription() -> Subscription<MediaPopoutMsg> {
    Subscription::run(media_event_stream).map(MediaPopoutMsg::BusEvent)
}

fn media_event_stream() -> impl iced::futures::Stream<Item = MediaBusEvent> {
    stream::channel(
        16,
        |mut output: futures_mpsc::Sender<MediaBusEvent>| async move {
            use iced::futures::{SinkExt, StreamExt};
            let (tx, mut rx) = futures_mpsc::unbounded::<MediaBusEvent>();
            let shared = Arc::clone(worker_shared());
            std::thread::Builder::new()
                .name("lily-iced-mpris".to_string())
                .spawn(move || run_mpris_worker(shared, tx))
                .ok();

            while let Some(ev) = rx.next().await {
                if output.send(ev).await.is_err() {
                    break;
                }
            }
        },
    )
}

pub fn parse_playerctl_line(raw: &str) -> MediaInfo {
    let first = raw.lines().next().unwrap_or("");
    let parts: Vec<&str> = first.split('\t').collect();
    MediaInfo {
        status: parts.first().copied().unwrap_or("").trim().to_string(),
        player: parts.get(1).copied().unwrap_or("").trim().to_string(),
        title: parts.get(2).copied().unwrap_or("").trim().to_string(),
        artist: parts.get(3).copied().unwrap_or("").trim().to_string(),
        art_url: parts.get(4).copied().unwrap_or("").trim().to_string(),
    }
}

fn query_playerctl() -> MediaInfo {
    let fmt = "{{status}}\t{{playerName}}\t{{title}}\t{{artist}}\t{{mpris:artUrl}}";
    let Ok(out) = Command::new("playerctl")
        .args(["metadata", "--format", fmt])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return MediaInfo::default();
    };
    if !out.status.success() {
        return MediaInfo::default();
    }
    parse_playerctl_line(&String::from_utf8_lossy(&out.stdout))
}

fn percent_decode_path(raw: &str) -> PathBuf {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    PathBuf::from(String::from_utf8_lossy(&out).into_owned())
}

fn decode_cover_bytes(bytes: &[u8]) -> Option<Arc<CachedBgImage>> {
    if bytes.is_empty() {
        return None;
    }
    if bin_exists("ffmpeg") {
        let mut child = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-i",
                "pipe:0",
                "-vf",
                "scale=220:124:force_original_aspect_ratio=decrease",
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            let _ = stdin.write_all(bytes);
        }
        let out = child.wait_with_output().ok()?;
        if out.status.success() && !out.stdout.is_empty() && out.stdout.len() % 4 == 0 {
            let pixels = out.stdout.len() / 4;
            // Probe exact scaled width/height by aspect or square fallback if needed; use ffprobe if non-220x124
            if pixels == 220 * 124 {
                return Some(make_cached_bg_image(220, 124, out.stdout));
            }
            // Write to RAM /tmp only if aspect differs and ffprobe unavailable? Keep 100% RAM by reading BMP header instead!
        }
    }
    // Use ffmpeg -> BMP pipe (100% RAM, zero disk writes, includes exact W/H header!)
    if bin_exists("ffmpeg") {
        let mut child = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-i",
                "pipe:0",
                "-vf",
                "scale=220:124:force_original_aspect_ratio=decrease",
                "-frames:v",
                "1",
                "-f",
                "image2pipe",
                "-vcodec",
                "bmp",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            let _ = stdin.write_all(bytes);
        }
        let out = child.wait_with_output().ok()?;
        if out.status.success() {
            return decode_bmp_to_cached(&out.stdout);
        }
    }
    None
}

fn decode_bmp_to_cached(bytes: &[u8]) -> Option<Arc<CachedBgImage>> {
    if bytes.len() < 54 || &bytes[0..2] != b"BM" {
        return None;
    }
    let pixel_offset = u32::from_le_bytes(bytes[10..14].try_into().ok()?) as usize;
    let width_i = i32::from_le_bytes(bytes[18..22].try_into().ok()?);
    let height_i = i32::from_le_bytes(bytes[22..26].try_into().ok()?);
    let bpp = u16::from_le_bytes(bytes[28..30].try_into().ok()?);
    let compression = u32::from_le_bytes(bytes[30..34].try_into().ok()?);
    if width_i <= 0 || height_i == 0 || (bpp != 24 && bpp != 32) || compression != 0 {
        return None;
    }
    let width = width_i as u32;
    let top_down = height_i < 0;
    let height = height_i.unsigned_abs();
    let bytes_pp = (bpp / 8) as usize;
    let row_stride = ((width as usize * bytes_pp + 3) / 4) * 4;
    if bytes.len() < pixel_offset + row_stride * height as usize {
        return None;
    }
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    for y in 0..height as usize {
        let src_y = if top_down { y } else { height as usize - 1 - y };
        let row_start = pixel_offset + src_y * row_stride;
        for x in 0..width as usize {
            let src = row_start + x * bytes_pp;
            let dst = (y * width as usize + x) * 4;
            rgba[dst] = bytes[src + 2];
            rgba[dst + 1] = bytes[src + 1];
            rgba[dst + 2] = bytes[src];
            rgba[dst + 3] = if bytes_pp == 4 { bytes[src + 3] } else { 255 };
        }
    }
    Some(make_cached_bg_image(width, height, rgba))
}

fn load_and_decode_art(art_url: &str) -> Option<Arc<CachedBgImage>> {
    if art_url.is_empty() {
        return None;
    }
    if let Some(path_str) = art_url.strip_prefix("file://") {
        let p = percent_decode_path(path_str);
        if let Ok(bytes) = std::fs::read(&p) {
            if let Some(img) = decode_cover_bytes(&bytes) {
                return Some(img);
            }
        }
        return load_bg_image_cached(&p);
    }
    if art_url.starts_with("http://") || art_url.starts_with("https://") {
        let out = Command::new("curl")
            .args([
                "-sL",
                "--max-time",
                "4",
                "--max-filesize",
                "4194304",
                art_url,
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if out.status.success() && !out.stdout.is_empty() {
            return decode_cover_bytes(&out.stdout);
        }
    }
    None
}

fn run_mpris_worker(shared: Arc<WorkerShared>, tx: futures_mpsc::UnboundedSender<MediaBusEvent>) {
    let mut last_info: Option<MediaInfo> = None;
    let mut last_art_url = String::new();
    let fmt = "{{status}}\t{{playerName}}\t{{title}}\t{{artist}}\t{{mpris:artUrl}}";

    let mut emit_info = |cur: MediaInfo| {
        if last_info.as_ref() != Some(&cur) {
            let art_changed = !cur.art_url.is_empty() && cur.art_url != last_art_url;
            let art_cleared = cur.art_url.is_empty() && !last_art_url.is_empty();
            let art_url = cur.art_url.clone();
            let _ = tx.unbounded_send(MediaBusEvent::State(cur.clone()));
            if art_changed {
                last_art_url = art_url.clone();
                let img = load_and_decode_art(&art_url);
                let _ = tx.unbounded_send(MediaBusEvent::ArtLoaded {
                    url: art_url,
                    image: img,
                });
            } else if art_cleared {
                last_art_url.clear();
                let _ = tx.unbounded_send(MediaBusEvent::ArtLoaded {
                    url: String::new(),
                    image: None,
                });
            }
            last_info = Some(cur);
        }
    };

    loop {
        {
            let mut guard = match shared.ctrl.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            while !guard.enabled && !guard.shutdown {
                emit_info(MediaInfo::default());
                guard = match shared.cv.wait(guard) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
            if guard.shutdown {
                return;
            }
        }

        if !bin_exists("playerctl") {
            emit_info(MediaInfo::default());
            let guard = match shared.ctrl.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            let _ = shared.cv.wait_timeout(guard, Duration::from_secs(4));
            continue;
        }

        let initial = query_playerctl();
        emit_info(initial);

        if let Ok(mut child) = Command::new("playerctl")
            .args(["--follow", "metadata", "--format", fmt])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(stdout) = child.stdout.take() {
                let reader = BufReader::new(stdout);
                for line in reader.lines().map_while(Result::ok) {
                    let enabled = shared
                        .ctrl
                        .lock()
                        .map(|g| g.enabled && !g.shutdown)
                        .unwrap_or(false);
                    if !enabled {
                        break;
                    }
                    emit_info(parse_playerctl_line(&line));
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }

        emit_info(MediaInfo::default());
        let guard = match shared.ctrl.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if guard.shutdown {
            return;
        }
        let _ = shared.cv.wait_timeout(guard, Duration::from_millis(2000));
    }
}

// ==========================================
// 2. LAYER-SHELL GEOMETRY & STATE MACHINE
// ==========================================

pub fn popout_margin() -> Margin {
    Margin {
        top: 0,
        right: 14,
        bottom: 2,
        left: 0,
    }
}

pub fn blur_option_for_parts(parts: &[(ResolvedRect, f32)]) -> BlurOption {
    let mut regions = Vec::new();
    for &(rect, radius) in parts {
        regions.extend(blur::rounded_rect_to_region_strips(rect, radius));
    }
    if regions.is_empty() {
        BlurOption::None
    } else {
        BlurOption::Region(regions)
    }
}

pub fn layer_settings(
    width: u32,
    height: u32,
    parts: &[(ResolvedRect, f32)],
) -> NewLayerShellSettings {
    NewLayerShellSettings {
        size: LayerSize::px(width.max(1), height.max(1)),
        layer: Layer::Top,
        anchor: Anchor::Bottom | Anchor::Right,
        exclusive_zone: Some(0),
        margin: Some(popout_margin()),
        keyboard_interactivity: KeyboardInteractivity::None,
        output_option: OutputOption::Active,
        events_transparent: false,
        namespace: Some(MEDIA_POPOUT_NAMESPACE.to_string()),
        blur_option: blur_option_for_parts(parts),
    }
}

#[derive(Clone, Debug)]
pub enum MediaPopoutMsg {
    BusEvent(MediaBusEvent),
    DashboardOpen(bool),
    SetEnabled(bool),
    HoverEnter,
    HoverExit,
    LeaveTimeout(u64),
    ToggleExpanded,
    Collapse,
    PlayPause,
    Previous,
    Next,
    Noop,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MediaPopoutAction {
    None,
    Spawn {
        width: u32,
        height: u32,
        parts: Vec<(ResolvedRect, f32)>,
    },
    Resize {
        id: Id,
        width: u32,
        height: u32,
        parts: Vec<(ResolvedRect, f32)>,
    },
    Close(Id),
}

pub struct MediaPopoutState {
    pub window_id: Option<Id>,
    pub enabled: bool,
    pub info: MediaInfo,
    pub art_image: Option<Arc<CachedBgImage>>,
    pub art_url: String,
    pub dashboard_open: bool,
    pub hovered: bool,
    pub expanded: bool,
    leave_gen: u64,
    last_size: (u32, u32),
}

impl Default for MediaPopoutState {
    fn default() -> Self {
        Self::new(true)
    }
}

impl MediaPopoutState {
    pub fn new(enabled: bool) -> Self {
        Self {
            window_id: None,
            enabled,
            info: MediaInfo::default(),
            art_image: None,
            art_url: String::new(),
            dashboard_open: false,
            hovered: false,
            expanded: false,
            leave_gen: 0,
            last_size: (0, 0),
        }
    }

    pub fn mode(&self) -> PopoutMode {
        if !self.enabled || !self.info.is_active() {
            PopoutMode::Hidden
        } else if self.expanded {
            PopoutMode::Expanded
        } else if self.dashboard_open || self.hovered {
            PopoutMode::Pill
        } else {
            PopoutMode::Sliver
        }
    }

    pub fn handle_window_closed(&mut self) {
        self.window_id = None;
        self.expanded = false;
        self.hovered = false;
        self.last_size = (0, 0);
    }

    pub fn layout_geometry(&self, panel_radius: f32) -> (u32, u32, Vec<(ResolvedRect, f32)>) {
        let mode = self.mode();
        let sliver_r = (4.0 * (panel_radius / 16.0).clamp(0.0, 1.0)).max(0.0);
        match mode {
            PopoutMode::Hidden => (0, 0, Vec::new()),
            PopoutMode::Sliver => {
                let parts = vec![(
                    ResolvedRect {
                        x: 0,
                        y: 0,
                        w: SLIVER_W as i32,
                        h: SLIVER_H as i32,
                    },
                    sliver_r,
                )];
                (SLIVER_W, SLIVER_H, parts)
            }
            PopoutMode::Pill => {
                let pill_h = scaled_pill_h(active_font_scale());
                let w = PILL_W;
                let h = pill_h + STACK_GAP + SLIVER_H;
                let parts = vec![
                    (
                        ResolvedRect {
                            x: 0,
                            y: 0,
                            w: PILL_W as i32,
                            h: pill_h as i32,
                        },
                        panel_radius,
                    ),
                    (
                        ResolvedRect {
                            x: (w - SLIVER_W) as i32,
                            y: (pill_h + STACK_GAP) as i32,
                            w: SLIVER_W as i32,
                            h: SLIVER_H as i32,
                        },
                        sliver_r,
                    ),
                ];
                (w, h, parts)
            }
            PopoutMode::Expanded => {
                let fs = active_font_scale();
                let pill_h = scaled_pill_h(fs);
                let card_h = scaled_card_h(self.art_image.is_some(), fs);
                let w = CARD_W;
                let h = card_h + STACK_GAP + pill_h + STACK_GAP + SLIVER_H;
                let parts = vec![
                    (
                        ResolvedRect {
                            x: 0,
                            y: 0,
                            w: CARD_W as i32,
                            h: card_h as i32,
                        },
                        panel_radius,
                    ),
                    (
                        ResolvedRect {
                            x: (w - PILL_W) as i32,
                            y: (card_h + STACK_GAP) as i32,
                            w: PILL_W as i32,
                            h: pill_h as i32,
                        },
                        panel_radius,
                    ),
                    (
                        ResolvedRect {
                            x: (w - SLIVER_W) as i32,
                            y: (card_h + STACK_GAP + pill_h + STACK_GAP) as i32,
                            w: SLIVER_W as i32,
                            h: SLIVER_H as i32,
                        },
                        sliver_r,
                    ),
                ];
                (w, h, parts)
            }
        }
    }

    fn sync_window_action(&mut self, panel_radius: f32) -> MediaPopoutAction {
        let mode = self.mode();
        if mode == PopoutMode::Hidden {
            self.last_size = (0, 0);
            if let Some(id) = self.window_id.take() {
                return MediaPopoutAction::Close(id);
            }
            return MediaPopoutAction::None;
        }
        let (w, h, parts) = self.layout_geometry(panel_radius);
        match self.window_id {
            None => {
                self.last_size = (w, h);
                MediaPopoutAction::Spawn {
                    width: w,
                    height: h,
                    parts,
                }
            }
            Some(id) if self.last_size != (w, h) => {
                self.last_size = (w, h);
                MediaPopoutAction::Resize {
                    id,
                    width: w,
                    height: h,
                    parts,
                }
            }
            Some(_) => MediaPopoutAction::None,
        }
    }

    pub fn update(
        &mut self,
        msg: MediaPopoutMsg,
        panel_radius: f32,
    ) -> (Task<MediaPopoutMsg>, MediaPopoutAction) {
        match msg {
            MediaPopoutMsg::BusEvent(ev) => match ev {
                MediaBusEvent::State(info) => {
                    let active = info.is_active();
                    if !active {
                        self.expanded = false;
                        self.art_image = None;
                        self.art_url.clear();
                    } else if info.art_url != self.art_url {
                        self.art_url = info.art_url.clone();
                        self.art_image = None;
                    }
                    self.info = info;
                    let act = self.sync_window_action(panel_radius);
                    (Task::none(), act)
                }
                MediaBusEvent::ArtLoaded { url, image } => {
                    if self.art_url == url {
                        self.art_image = image;
                    }
                    let act = self.sync_window_action(panel_radius);
                    (Task::none(), act)
                }
            },
            MediaPopoutMsg::DashboardOpen(open) => {
                self.dashboard_open = open;
                if !open {
                    self.expanded = false;
                }
                let act = self.sync_window_action(panel_radius);
                (Task::none(), act)
            }
            MediaPopoutMsg::SetEnabled(enabled) => {
                self.enabled = enabled;
                set_enabled(enabled);
                if !enabled {
                    self.expanded = false;
                    self.hovered = false;
                }
                let act = self.sync_window_action(panel_radius);
                (Task::none(), act)
            }
            MediaPopoutMsg::HoverEnter => {
                self.leave_gen = self.leave_gen.wrapping_add(1);
                self.hovered = true;
                let act = self.sync_window_action(panel_radius);
                (Task::none(), act)
            }
            MediaPopoutMsg::HoverExit => {
                self.leave_gen = self.leave_gen.wrapping_add(1);
                let gen = self.leave_gen;
                let task = Task::perform(
                    async_sleep(Duration::from_millis(LEAVE_DEBOUNCE_MS)),
                    move |_| MediaPopoutMsg::LeaveTimeout(gen),
                );
                (task, MediaPopoutAction::None)
            }
            MediaPopoutMsg::LeaveTimeout(gen) => {
                if gen != self.leave_gen {
                    return (Task::none(), MediaPopoutAction::None);
                }
                self.hovered = false;
                let act = self.sync_window_action(panel_radius);
                (Task::none(), act)
            }
            MediaPopoutMsg::ToggleExpanded => {
                if self.mode() != PopoutMode::Hidden {
                    self.expanded = !self.expanded;
                }
                let act = self.sync_window_action(panel_radius);
                (Task::none(), act)
            }
            MediaPopoutMsg::Collapse => {
                if self.expanded {
                    self.expanded = false;
                    let act = self.sync_window_action(panel_radius);
                    return (Task::none(), act);
                }
                (Task::none(), MediaPopoutAction::None)
            }
            MediaPopoutMsg::PlayPause => (run_playerctl_cmd("play-pause"), MediaPopoutAction::None),
            MediaPopoutMsg::Previous => (run_playerctl_cmd("previous"), MediaPopoutAction::None),
            MediaPopoutMsg::Next => (run_playerctl_cmd("next"), MediaPopoutAction::None),
            MediaPopoutMsg::Noop => (Task::none(), MediaPopoutAction::None),
        }
    }

    // ==========================================
    // 3. VIEW (SLIVER / PILL / EXPANDED CARD)
    // ==========================================

    pub fn is_revealed(&self) -> bool {
        matches!(self.mode(), PopoutMode::Pill | PopoutMode::Expanded)
    }

    pub fn view<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        shaders_active: bool,
        backdrop: Option<&BackdropShader>,
        overlay: Option<&OverlayShader>,
    ) -> Element<'a, MediaPopoutMsg> {
        let mode = self.mode();
        if mode == PopoutMode::Hidden {
            return Space::new().width(Length::Fill).height(Length::Fill).into();
        }

        let is_playing = self.info.is_playing();
        let pill_revealed = matches!(mode, PopoutMode::Pill | PopoutMode::Expanded);

        let mut stack_col = column![]
            .spacing(STACK_GAP)
            .align_x(Alignment::End)
            .width(Length::Fill);

        if mode == PopoutMode::Expanded {
            let mut card_style = tokens.panel_frame_style(
                &["layout-block", "floating-surface", "media-popout-card"],
                shaders_active,
            );
            card_style.borders = PerSideBorders::uniform(2.0, tokens.accent(1.0));

            let card_hdr = row![
                row![
                    icon_text(tokens, "", 15.0).color(tokens.accent2(1.0)),
                    text("Now Playing")
                        .size(tokens.fs(15.0))
                        .font(tokens.ui_font_bold())
                        .color(tokens.accent2(1.0)),
                ]
                .spacing(8)
                .align_y(Alignment::Center)
                .width(Length::Fill),
                subnote(tokens, &self.info.player),
                line_del_btn(tokens, "v", MediaPopoutMsg::Collapse),
            ]
            .spacing(6)
            .align_y(Alignment::Center);

            let mut card_col = column![card_hdr].spacing(8).width(Length::Fill);

            if let Some(ref img) = self.art_image {
                let mut art_style = FrameStyle::default();
                art_style.background = Some(Background::Color(tokens.bg_recessed(1.0)));
                art_style.borders = PerSideBorders::uniform(1.0, tokens.selection(1.0));
                art_style.radius = border::Radius::from(tokens.card_radius);
                art_style.background_image = Some(Arc::clone(img));
                card_col = card_col.push(
                    container(
                        StyledFrame::new(Space::new().width(220).height(124))
                            .width(Length::Fixed(220.0))
                            .height(Length::Fixed(124.0))
                            .style(art_style),
                    )
                    .width(Length::Fill)
                    .center_x(Length::Fill),
                );
            }

            let title_str = truncate_chars(&self.info.title, 28);
            card_col = card_col.push(
                container(
                    text(title_str)
                        .size(tokens.fs(15.0))
                        .font(tokens.ui_font_bold())
                        .color(tokens.fg_main()),
                )
                .width(Length::Fill)
                .center_x(Length::Fill),
            );

            if !self.info.artist.is_empty() {
                let artist_str = truncate_chars(&self.info.artist, 30);
                card_col = card_col.push(
                    container(
                        text(artist_str)
                            .size(tokens.fs(12.0))
                            .font(tokens.mono_font_face())
                            .color(tokens.accent2(0.95)),
                    )
                    .width(Length::Fill)
                    .center_x(Length::Fill),
                );
            }

            let play_glyph = if is_playing { "󰏤" } else { "󰐊" };
            let (mut pp_idle, mut pp_hover, mut pp_pressed) = tokens.primary_btn_frame_styles();
            pp_idle.borders = PerSideBorders::uniform(1.0, tokens.accent2(0.55));
            pp_hover.borders = PerSideBorders::uniform(1.0, tokens.accent2(0.85));
            pp_pressed.borders = PerSideBorders::uniform(1.0, tokens.accent2(1.0));
            let pp_fg = pp_idle.text_color.unwrap_or_else(|| tokens.bg_contrast(1.0));
            let play_btn = StyledFrame::new(
                container(
                    text(play_glyph)
                        .size(tokens.fs(14.0))
                        .font(tokens.mono_font_bold())
                        .color(pp_fg),
                )
                .width(Length::Fill)
                .align_x(Alignment::Center),
            )
            .on_press(MediaPopoutMsg::PlayPause)
            .padding([6, 12])
            .width(Length::Fill)
            .style(pp_idle)
            .hover_style(pp_hover)
            .pressed_style(pp_pressed);

            let controls = row![
                confirm_pulse(
                    plan_fmt_btn(
                        tokens,
                        container(icon_text(tokens, "󰒮", 14.0))
                            .width(Length::Fill)
                            .align_x(Alignment::Center),
                        false,
                        MediaPopoutMsg::Previous,
                    )
                    .width(Length::Fill),
                    0,
                    tokens.accent2(1.0),
                )
                .key("media_prev")
                .soft(true)
                .trigger_on_click(true)
                .nudge(-2.0, 0.0)
                .duration(Duration::from_millis(190))
                .radius(tokens.button_radius),
                confirm_pulse(play_btn, 0, tokens.accent2(1.0))
                    .key("media_play")
                    .soft(true)
                    .trigger_on_click(true)
                    .nudge(0.0, 1.5)
                    .duration(Duration::from_millis(200))
                    .radius(tokens.button_radius),
                confirm_pulse(
                    plan_fmt_btn(
                        tokens,
                        container(icon_text(tokens, "󰒭", 14.0))
                            .width(Length::Fill)
                            .align_x(Alignment::Center),
                        false,
                        MediaPopoutMsg::Next,
                    )
                    .width(Length::Fill),
                    0,
                    tokens.accent2(1.0),
                )
                .key("media_next")
                .soft(true)
                .trigger_on_click(true)
                .nudge(2.0, 0.0)
                .duration(Duration::from_millis(190))
                .radius(tokens.button_radius),
            ]
            .spacing(8)
            .align_y(Alignment::Center);

            card_col = card_col.push(controls);

            let card_h = scaled_card_h(self.art_image.is_some(), tokens.font_scale);
            stack_col = stack_col.push(wrap_element_with_style_shaders(
                card_col.into(),
                card_style,
                [12, 14],
                false,
                CARD_W as f32,
                card_h as f32,
                14,
                shaders_active,
                tokens,
                backdrop,
                overlay,
            ));
        }

        if pill_revealed {
            let mut pill_style = tokens.panel_frame_style(
                &["layout-block", "floating-surface", "media-popout-pill"],
                shaders_active,
            );
            pill_style.borders = PerSideBorders::uniform(2.0, tokens.accent(1.0));

            let icon_glyph = if is_playing { "" } else { "󰏤" };
            let pill_title = truncate_chars(&self.info.title, 26);
            let pill_inner = row![
                icon_text(tokens, icon_glyph, 13.0).color(tokens.accent2(1.0)),
                text(pill_title)
                    .size(tokens.fs(13.0))
                    .font(tokens.ui_font_bold())
                    .color(tokens.fg_main())
                    .width(Length::Fill),
            ]
            .spacing(8)
            .align_y(Alignment::Center);

            let pill_h = scaled_pill_h(tokens.font_scale);
            let pill_frame: Element<'a, MediaPopoutMsg> = if shaders_active {
                wrap_element_with_style_shaders(
                    pill_inner.into(),
                    pill_style,
                    [6, 12],
                    true,
                    PILL_W as f32,
                    pill_h as f32,
                    15,
                    true,
                    tokens,
                    backdrop,
                    overlay,
                )
            } else {
                let mut pill_hover = pill_style.clone();
                pill_hover.background = Some(Background::Color(tokens.bg_pill(1.0)));
                StyledFrame::new(pill_inner)
                    .padding([6, 12])
                    .width(Length::Fixed(PILL_W as f32))
                    .height(Length::Fixed(pill_h as f32))
                    .center_y(Length::Fixed(pill_h as f32))
                    .style(pill_style)
                    .hover_style(pill_hover)
                    .into()
            };

            let pill_area = mouse_area(pill_frame)
                .on_press(MediaPopoutMsg::ToggleExpanded)
                .on_middle_press(MediaPopoutMsg::PlayPause);

            stack_col = stack_col.push(pill_area);
        }

        // 6px edge sliver
        let sliver_col = if is_playing {
            let alpha = if pill_revealed { 0.35 } else { 0.85 };
            tokens.accent2(alpha)
        } else {
            let alpha = if pill_revealed { 0.35 } else { 0.55 };
            tokens.accent(alpha)
        };
        let sliver_r = (4.0 * tokens.rounding_scale).max(0.0);
        let sliver_bar = container(Space::new().width(SLIVER_W).height(SLIVER_H))
            .width(Length::Fixed(SLIVER_W as f32))
            .height(Length::Fixed(SLIVER_H as f32))
            .style(move |_| container::Style {
                background: Some(Background::Color(sliver_col)),
                border: Border {
                    radius: border::Radius::from(sliver_r),
                    ..Default::default()
                },
                ..Default::default()
            });
        stack_col = stack_col.push(sliver_bar);

        mouse_area(
            container(stack_col)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::End)
                .align_y(Alignment::End)
                .style(container::transparent),
        )
        .on_enter(MediaPopoutMsg::HoverEnter)
        .on_exit(MediaPopoutMsg::HoverExit)
        .into()
    }
}

fn run_playerctl_cmd(arg: &'static str) -> Task<MediaPopoutMsg> {
    spawn_blocking_task(move || {
        let _ = Command::new("playerctl")
            .arg(arg)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        MediaPopoutMsg::Noop
    })
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_playerctl_tab_separated_metadata() {
        let info = parse_playerctl_line(
            "Playing\tspotify\tMidnight City\tM83\tfile:///tmp/cover.png\n",
        );
        assert!(info.is_active());
        assert!(info.is_playing());
        assert_eq!(info.player, "spotify");
        assert_eq!(info.title, "Midnight City");
        assert_eq!(info.artist, "M83");
        assert_eq!(info.art_url, "file:///tmp/cover.png");

        let empty = parse_playerctl_line("");
        assert!(!empty.is_active());
    }

    #[test]
    fn mode_and_geometry_transitions_keep_0hz_idle_when_hidden() {
        let mut st = MediaPopoutState::new(true);
        assert_eq!(st.mode(), PopoutMode::Hidden);
        assert_eq!(st.layout_geometry(16.0), (0, 0, Vec::new()));

        let info = MediaInfo {
            status: "Playing".to_string(),
            player: "mpv".to_string(),
            title: "Track One".to_string(),
            artist: "Artist".to_string(),
            art_url: String::new(),
        };
        let (_t1, act1) = st.update(
            MediaPopoutMsg::BusEvent(MediaBusEvent::State(info)),
            16.0,
        );
        assert_eq!(st.mode(), PopoutMode::Sliver);
        assert!(matches!(
            act1,
            MediaPopoutAction::Spawn {
                width: SLIVER_W,
                height: SLIVER_H,
                ..
            }
        ));
        let win_id = Id::unique();
        st.window_id = Some(win_id);

        // Hover reveals pill
        let (_t2, act2) = st.update(MediaPopoutMsg::HoverEnter, 16.0);
        assert_eq!(st.mode(), PopoutMode::Pill);
        assert!(matches!(
            act2,
            MediaPopoutAction::Resize {
                id,
                width: PILL_W,
                ..
            } if id == win_id
        ));

        // Click expands card
        let (_t3, act3) = st.update(MediaPopoutMsg::ToggleExpanded, 16.0);
        assert_eq!(st.mode(), PopoutMode::Expanded);
        assert!(matches!(
            act3,
            MediaPopoutAction::Resize {
                id,
                width: CARD_W,
                ..
            } if id == win_id
        ));

        // Leave debounce cancelled if re-entered before timeout
        let (_t4, _) = st.update(MediaPopoutMsg::HoverExit, 16.0);
        let (_t5, _) = st.update(MediaPopoutMsg::HoverEnter, 16.0);
        let (_t6, stale_act) = st.update(MediaPopoutMsg::LeaveTimeout(1), 16.0);
        assert_eq!(stale_act, MediaPopoutAction::None);
        assert!(st.hovered);

        // Stopping player closes the layer-shell window completely
        let (_t7, close_act) = st.update(
            MediaPopoutMsg::BusEvent(MediaBusEvent::State(MediaInfo::default())),
            16.0,
        );
        assert_eq!(close_act, MediaPopoutAction::Close(win_id));
        assert_eq!(st.mode(), PopoutMode::Hidden);
    }

    #[test]
    fn layer_settings_anchor_bottom_right_with_region_blur() {
        let st = MediaPopoutState {
            info: MediaInfo {
                status: "Paused".to_string(),
                player: "vlc".to_string(),
                title: "Clip".to_string(),
                ..Default::default()
            },
            ..MediaPopoutState::new(true)
        };
        let (w, h, parts) = st.layout_geometry(16.0);
        let settings = layer_settings(w, h, &parts);
        assert_eq!(settings.layer, Layer::Top);
        assert_eq!(settings.anchor, Anchor::Bottom | Anchor::Right);
        assert_eq!(settings.keyboard_interactivity, KeyboardInteractivity::None);
        assert_eq!(settings.namespace.as_deref(), Some(MEDIA_POPOUT_NAMESPACE));
        assert!(matches!(settings.blur_option, BlurOption::Region(ref r) if !r.is_empty()));
    }
}
