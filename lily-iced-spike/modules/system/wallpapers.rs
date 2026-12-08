use iced::widget::{column, container, mouse_area, row, text, Space};
use iced::{border, Alignment, Background, Element, Length, Task};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use crate::chrome::spawn_blocking_task;
use crate::core::bin_exists;
use crate::core::config;
use crate::core::events::CoreEvent;
use crate::core::module::ModuleContext;
use crate::core::themes;
use crate::style::frame::{
    make_cached_bg_image, CachedBgImage, FrameStyle, ImageFit, PerSideBorders, StyledFrame,
};
use crate::style::widgets::{
    fav_item_btn, icon_text, plan_fmt_btn, popover_card, score_badge, section_header, subnote,
    wall_tile_btn,
};
use crate::style::StyleTokens;
use crate::widgets::fade_in_image;

pub const WALL_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif"];
const THUMB_W: u32 = 166;
const THUMB_H: u32 = 94;
const THUMB_BATCH_SIZE: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WallpaperEntry {
    pub path: String,
    pub name: String,
    pub has_vertical_pair: bool,
    pub is_active: bool,
}

#[derive(Clone, Debug)]
pub enum WallpapersMsg {
    Refresh,
    SnapshotLoaded {
        gen: u64,
        walls: Vec<WallpaperEntry>,
    },
    ThumbsDecoded {
        gen: u64,
        decoded: Vec<(String, Arc<CachedBgImage>)>,
    },
    ApplyWallpaper(String),
    ApplyRandom,
    WallpaperApplied {
        gen: u64,
        path: String,
        result: Result<(String, bool), String>,
    },
    OpenExtractMenu(WallpaperEntry),
    CloseExtractMenu,
    ExtractTheme {
        path: String,
        name: String,
        mode: &'static str,
        global: bool,
    },
    ThemeExtracted {
        gen: u64,
        result: Result<String, String>,
    },
}

pub struct WallpapersState {
    pub walls: Vec<WallpaperEntry>,
    thumbs: HashMap<String, Arc<CachedBgImage>>,
    pending_decode: VecDeque<String>,
    decoding: bool,
    in_flight: bool,
    gen: u64,
    pub status_note: Option<String>,
    pub context_menu_wall: Option<WallpaperEntry>,
}

impl Default for WallpapersState {
    fn default() -> Self {
        Self::new()
    }
}

pub fn wallpaper_dir() -> PathBuf {
    config::expand_path(&config::get().paths.wallpapers_dir)
}

pub fn wallpaper_state_file() -> PathBuf {
    config::expand_path(&config::get().paths.wallpaper_state_file)
}

/// Finds a paired vertical wallpaper in `<wallpapers_dir>/vertical/`.
pub fn find_vertical_pair(img_path: &Path) -> Option<PathBuf> {
    find_vertical_pair_in(&wallpaper_dir(), img_path)
}

pub fn find_vertical_pair_in(base_dir: &Path, img_path: &Path) -> Option<PathBuf> {
    let vert_dir = base_dir.join("vertical");
    if !vert_dir.is_dir() {
        return None;
    }
    if let Some(base) = img_path.file_name() {
        let exact = vert_dir.join(base);
        if exact.is_file() {
            return Some(exact);
        }
    }
    if let Some(stem) = img_path.file_stem().and_then(|s| s.to_str()) {
        for ext in WALL_EXTS {
            let alt = vert_dir.join(format!("{}.{}", stem, ext));
            if alt.is_file() {
                return Some(alt);
            }
        }
    }
    None
}

pub fn sort_wallpapers(list: &mut [WallpaperEntry]) {
    list.sort_by(
        |a, b| match (a.name.parse::<u64>(), b.name.parse::<u64>()) {
            (Ok(na), Ok(nb)) => na.cmp(&nb),
            (Ok(_), Err(_)) => std::cmp::Ordering::Less,
            (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
            (Err(_), Err(_)) => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        },
    );
}

pub fn fetch_wallpapers_snapshot() -> Vec<WallpaperEntry> {
    let dir = wallpaper_dir();
    let current = fs::read_to_string(wallpaper_state_file())
        .unwrap_or_default()
        .trim()
        .to_string();

    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };

    let mut list = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_lowercase())
            .unwrap_or_default();
        if !WALL_EXTS.contains(&ext.as_str()) {
            continue;
        }
        let path_str = path.to_string_lossy().to_string();
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Wallpaper")
            .to_string();
        let has_vertical_pair = find_vertical_pair_in(&dir, &path).is_some();
        let is_active = !current.is_empty() && current == path_str;
        list.push(WallpaperEntry {
            path: path_str,
            name,
            has_vertical_pair,
            is_active,
        });
    }
    sort_wallpapers(&mut list);
    list
}

pub fn resolve_active_wallpaper_path() -> Option<String> {
    let st = wallpaper_state_file();
    if let Ok(raw) = fs::read_to_string(&st) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && Path::new(trimmed).is_file() {
            return Some(trimmed.to_string());
        }
    }
    let walls = fetch_wallpapers_snapshot();
    walls
        .iter()
        .find(|w| w.is_active)
        .or_else(|| walls.first())
        .map(|w| w.path.clone())
}

/// Decodes `path` to an in-RAM RGBA buffer of size `w x h` with zero disk cache.
pub fn decode_wallpaper_rgba(path: &str, w: u32, h: u32, cover_crop: bool) -> Option<Vec<u8>> {
    let p = Path::new(path);
    if !p.is_file() || w == 0 || h == 0 {
        return None;
    }
    let expected_len = (w as usize) * (h as usize) * 4;

    if bin_exists("ffmpeg") {
        let vf = if cover_crop {
            format!(
                "scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}",
                w = w,
                h = h
            )
        } else {
            format!("scale={w}:{h}", w = w, h = h)
        };
        if let Ok(out) = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-i",
                path,
                "-vf",
                &vf,
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "-",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            if out.status.success() && out.stdout.len() == expected_len {
                return Some(out.stdout);
            }
        }
    }

    let magick_bin = if bin_exists("magick") {
        Some("magick")
    } else if bin_exists("convert") {
        Some("convert")
    } else {
        None
    };

    if let Some(bin) = magick_bin {
        let input_frame = format!("{}[0]", path);
        let size_arg = if cover_crop {
            format!("{}x{}^", w, h)
        } else {
            format!("{}x{}!", w, h)
        };
        let mut cmd = Command::new(bin);
        cmd.arg(&input_frame).args(["-resize", &size_arg]);
        if cover_crop {
            let extent = format!("{}x{}", w, h);
            cmd.args(["-gravity", "center", "-extent", &extent]);
        }
        cmd.args(["-depth", "8", "rgba:-"]);
        if let Ok(out) = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output() {
            if out.status.success() && out.stdout.len() == expected_len {
                return Some(out.stdout);
            }
        }
    }

    None
}

pub fn extract_theme_from_wallpaper_file(
    path: &str,
    title: &str,
    mode: &str,
) -> Result<themes::ThemeDefinition, String> {
    let rgba = decode_wallpaper_rgba(path, 160, 160, false)
        .ok_or_else(|| "Could not decode wallpaper pixels (ffmpeg or magick needed).".to_string())?;
    Ok(themes::extract_theme_from_pixels(
        title,
        if mode.eq_ignore_ascii_case("light") {
            "light"
        } else {
            "dark"
        },
        &rgba,
        160,
        160,
        160 * 4,
        4,
    ))
}

pub fn extract_and_apply_tied_wallpaper_theme(
    path: &str,
    scope: &str,
    mode: &str,
) -> Result<String, String> {
    let is_light = mode.eq_ignore_ascii_case("light");
    let title = if is_light {
        "Wallpaper Dynamic (Light)"
    } else {
        "Wallpaper Dynamic (Dark)"
    };
    let def = extract_theme_from_wallpaper_file(path, title, mode)?;
    let _ = themes::save_user_theme(&def);
    if scope == "global" {
        Ok(themes::apply_global(&def))
    } else {
        themes::apply_dash_only(&def);
        Ok(format!(
            "Dash synced to {} wallpaper",
            if is_light { "Light" } else { "Dark" }
        ))
    }
}

/// Applies wallpaper using configured backend (`swww`, `awww`, `hyprpaper`, or `custom`)
/// with per-monitor orientation & paired vertical crops.
pub fn apply_wallpaper_native(path: &str) -> Result<(String, bool), String> {
    let p = Path::new(path);
    if !p.is_file() {
        return Err("Wallpaper file not found".to_string());
    }
    let state_path = wallpaper_state_file();
    if let Some(parent) = state_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&state_path, path);

    let vert_path = find_vertical_pair(p)
        .map(|vp| vp.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string());

    let tools = config::get().tools;
    let backend = tools.wallpaper_backend.as_str();

    if backend == "swww" || backend == "awww" {
        let daemon_running = Command::new("pgrep")
            .args(["-x", "swww-daemon"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
            || Command::new("pgrep")
                .args(["-x", "awww-daemon"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
        if !daemon_running {
            let daemon_bin = if backend == "awww" {
                "awww-daemon"
            } else {
                "swww-daemon"
            };
            let _ = Command::new(daemon_bin)
                .args(["--format", "xrgb"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    let mut applied_any = false;
    if let Ok(out) = Command::new("hyprctl").args(["monitors", "-j"]).output() {
        if let Ok(arr) = serde_json::from_slice::<Vec<Value>>(&out.stdout) {
            for m in arr {
                let Some(name) = m.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                let transform = m.get("transform").and_then(|v| v.as_i64()).unwrap_or(0);
                let width = m.get("width").and_then(|v| v.as_i64()).unwrap_or(1920);
                let height = m.get("height").and_then(|v| v.as_i64()).unwrap_or(1080);
                let is_vert = transform == 1 || transform == 3 || height > width;
                let pos = if is_vert { "top-left" } else { "top-right" };
                let target_img = if is_vert { vert_path.as_str() } else { path };

                match backend {
                    "hyprpaper" => {
                        let _ = Command::new("hyprctl")
                            .args(["hyprpaper", "preload", target_img])
                            .status();
                        let spec = format!("{},{}", name, target_img);
                        let _ = Command::new("hyprctl")
                            .args(["hyprpaper", "wallpaper", &spec])
                            .spawn();
                    }
                    "custom" => {
                        let cmd = tools
                            .wallpaper_custom_cmd
                            .replace("{monitor}", name)
                            .replace("{path}", target_img);
                        if !cmd.trim().is_empty() {
                            let _ = Command::new("sh").args(["-c", &cmd]).spawn();
                        }
                    }
                    _ => {
                        let bin = if backend == "awww" { "awww" } else { "swww" };
                        let _ = Command::new(bin)
                            .args([
                                "img",
                                "-o",
                                name,
                                target_img,
                                "--resize",
                                "crop",
                                "--transition-type",
                                "grow",
                                "--transition-pos",
                                pos,
                                "--transition-fps",
                                "144",
                                "--transition-step",
                                "200",
                                "--transition-bezier",
                                ".25,.1,.25,1",
                                "--transition-duration",
                                "1.4",
                            ])
                            .spawn();
                    }
                }
                applied_any = true;
            }
        }
    }

    if !applied_any {
        match backend {
            "hyprpaper" => {
                let _ = Command::new("hyprctl")
                    .args(["hyprpaper", "preload", path])
                    .status();
                let _ = Command::new("hyprctl")
                    .args(["hyprpaper", "wallpaper", &format!(",{}", path)])
                    .spawn();
            }
            "custom" => {
                let cmd = tools
                    .wallpaper_custom_cmd
                    .replace("{monitor}", "")
                    .replace("{path}", path);
                if !cmd.trim().is_empty() {
                    let _ = Command::new("sh").args(["-c", &cmd]).spawn();
                }
            }
            _ => {
                let bin = if backend == "awww" { "awww" } else { "swww" };
                let _ = Command::new(bin)
                    .args([
                        "img",
                        path,
                        "--resize",
                        "crop",
                        "--transition-type",
                        "grow",
                        "--transition-pos",
                        "top-right",
                        "--transition-fps",
                        "144",
                    ])
                    .spawn();
            }
        }
    }

    let label = p
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wallpaper")
        .to_string();

    let cfg_now = config::get();
    if cfg_now.wallpaper_theme_sync == "global" || cfg_now.wallpaper_theme_sync == "dash" {
        if let Ok(theme_msg) = extract_and_apply_tied_wallpaper_theme(
            path,
            &cfg_now.wallpaper_theme_sync,
            &cfg_now.wallpaper_theme_mode,
        ) {
            return Ok((format!("Applied {} • {}", label, theme_msg), true));
        }
    }

    Ok((format!("Applied {}", label), false))
}

impl WallpapersState {
    pub fn new() -> Self {
        Self {
            walls: Vec::new(),
            thumbs: HashMap::new(),
            pending_decode: VecDeque::new(),
            decoding: false,
            in_flight: false,
            gen: 1,
            status_note: None,
            context_menu_wall: None,
        }
    }

    pub fn invalidate(&mut self) {
        self.in_flight = false;
        self.decoding = false;
        self.pending_decode.clear();
        self.context_menu_wall = None;
        self.gen = self.gen.wrapping_add(1);
    }

    pub fn shutdown(&mut self) {
        self.invalidate();
        self.thumbs.clear();
    }

    pub fn trigger_refresh(&mut self) -> Task<WallpapersMsg> {
        if self.in_flight {
            return Task::none();
        }
        self.in_flight = true;
        let gen = self.gen;
        spawn_blocking_task(move || WallpapersMsg::SnapshotLoaded {
            gen,
            walls: fetch_wallpapers_snapshot(),
        })
    }

    fn spawn_next_thumb_batch(&mut self) -> Task<WallpapersMsg> {
        if self.decoding || self.pending_decode.is_empty() {
            return Task::none();
        }
        let mut batch = Vec::with_capacity(THUMB_BATCH_SIZE);
        while batch.len() < THUMB_BATCH_SIZE {
            let Some(p) = self.pending_decode.pop_front() else {
                break;
            };
            if !self.thumbs.contains_key(&p) {
                batch.push(p);
            }
        }
        if batch.is_empty() {
            return Task::none();
        }
        self.decoding = true;
        let gen = self.gen;
        spawn_blocking_task(move || {
            let mut decoded = Vec::with_capacity(batch.len());
            for path in batch {
                if let Some(rgba) = decode_wallpaper_rgba(&path, THUMB_W, THUMB_H, true) {
                    decoded.push((path, make_cached_bg_image(THUMB_W, THUMB_H, rgba)));
                }
            }
            WallpapersMsg::ThumbsDecoded { gen, decoded }
        })
    }

    fn spawn_apply_wallpaper(&mut self, path: String) -> Task<WallpapersMsg> {
        let name = Path::new(&path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("wallpaper")
            .to_string();
        self.status_note = Some(format!("Applying {}...", name));
        let gen = self.gen;
        spawn_blocking_task(move || {
            let result = apply_wallpaper_native(&path);
            WallpapersMsg::WallpaperApplied { gen, path, result }
        })
    }

    pub fn update(&mut self, msg: WallpapersMsg, ctx: &mut ModuleContext<'_>) -> Task<WallpapersMsg> {
        match msg {
            WallpapersMsg::Refresh => self.trigger_refresh(),
            WallpapersMsg::SnapshotLoaded { gen, walls } => {
                if gen != self.gen {
                    return Task::none();
                }
                self.in_flight = false;
                self.walls = walls;
                self.pending_decode.clear();
                for w in &self.walls {
                    if !self.thumbs.contains_key(&w.path) {
                        self.pending_decode.push_back(w.path.clone());
                    }
                }
                self.spawn_next_thumb_batch()
            }
            WallpapersMsg::ThumbsDecoded { gen, decoded } => {
                if gen != self.gen {
                    return Task::none();
                }
                self.decoding = false;
                for (path, img) in decoded {
                    self.thumbs.insert(path, img);
                }
                self.spawn_next_thumb_batch()
            }
            WallpapersMsg::ApplyWallpaper(path) => {
                ctx.play_sound("button_click");
                self.context_menu_wall = None;
                self.spawn_apply_wallpaper(path)
            }
            WallpapersMsg::ApplyRandom => {
                ctx.play_sound("button_click");
                if self.walls.is_empty() {
                    return Task::none();
                }
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.subsec_nanos() as usize)
                    .unwrap_or(0);
                let chosen = self.walls[nanos % self.walls.len()].path.clone();
                self.spawn_apply_wallpaper(chosen)
            }
            WallpapersMsg::WallpaperApplied { gen, path, result } => {
                if gen != self.gen {
                    return Task::none();
                }
                match result {
                    Ok((note, theme_synced)) => {
                        self.status_note = Some(note);
                        for w in &mut self.walls {
                            w.is_active = w.path == path;
                        }
                        ctx.events.publish(CoreEvent::WallpaperChanged);
                        if theme_synced {
                            ctx.events.publish(CoreEvent::ThemeChanged);
                        }
                    }
                    Err(e) => {
                        self.status_note = Some(e);
                    }
                }
                Task::none()
            }
            WallpapersMsg::OpenExtractMenu(entry) => {
                ctx.play_sound("button_click");
                self.context_menu_wall = Some(entry);
                Task::none()
            }
            WallpapersMsg::CloseExtractMenu => {
                self.context_menu_wall = None;
                Task::none()
            }
            WallpapersMsg::ExtractTheme {
                path,
                name,
                mode,
                global,
            } => {
                ctx.play_sound("button_click");
                self.context_menu_wall = None;
                let stem = Path::new(&name)
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or(name);
                let theme_title = format!(
                    "Wall {} ({})",
                    stem,
                    if mode == "light" { "Light" } else { "Dark" }
                );
                self.status_note = Some(format!("Extracting {} palette...", theme_title));
                let gen = self.gen;
                spawn_blocking_task(move || {
                    let result = (|| {
                        let def = extract_theme_from_wallpaper_file(&path, &theme_title, mode)?;
                        let _ = themes::save_user_theme(&def);
                        if global {
                            Ok(themes::apply_global(&def))
                        } else {
                            themes::apply_dash_only(&def);
                            Ok(format!("Applied '{}' to Dashboard (saved .json)!", def.name))
                        }
                    })();
                    WallpapersMsg::ThemeExtracted { gen, result }
                })
            }
            WallpapersMsg::ThemeExtracted { gen, result } => {
                if gen != self.gen {
                    return Task::none();
                }
                match result {
                    Ok(msg) => {
                        self.status_note = Some(msg);
                        ctx.events.publish(CoreEvent::ThemeChanged);
                    }
                    Err(err) => {
                        self.status_note = Some(err);
                    }
                }
                Task::none()
            }
        }
    }

    pub fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, WallpapersMsg> {
        let header_row = row![
            section_header(tokens, &format!("WALLPAPERS ({})", self.walls.len())),
            Space::new().width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text("Random").size(tokens.fs(11.0)),
                false,
                WallpapersMsg::ApplyRandom,
            )
            .disabled(self.walls.is_empty()),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let mut col = column![header_row].spacing(8);

        if let Some(ref note) = self.status_note {
            col = col.push(
                text(note)
                    .size(tokens.fs(11.0))
                    .color(tokens.accent2(0.95)),
            );
        }

        if self.walls.is_empty() {
            let dir_str = config::get().paths.wallpapers_dir;
            col = col.push(
                column![
                    subnote(tokens, format!("No wallpapers found in {}", dir_str)),
                    subnote(
                        tokens,
                        "Right-click any wallpaper tile to extract a 6-color theme.",
                    ),
                ]
                .spacing(4),
            );
            return col.width(Length::Fill).into();
        }

        let mut grid = column![].spacing(8);
        for chunk in self.walls.chunks(2) {
            let mut r = row![].spacing(8);
            for wall in chunk {
                let thumb = self.thumbs.get(&wall.path).cloned();
                let radius = border::Radius::from((8.0 * tokens.rounding_scale).max(0.0));
                let placeholder = container(icon_text(tokens, "󰸉", 20.0).color(tokens.fg_muted()))
                    .width(Length::Fill)
                    .height(Length::Fixed(94.0))
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center);
                let thumb_el = fade_in_image(thumb, placeholder)
                    .key(&wall.path)
                    .width(Length::Fill)
                    .height(Length::Fixed(94.0))
                    .radius(radius)
                    .fit(ImageFit::Cover);
                let thumb_frame = StyledFrame::new(thumb_el)
                    .width(Length::Fill)
                    .height(Length::Fixed(94.0))
                    .clip(true)
                    .style(FrameStyle {
                        background: Some(Background::Color(tokens.bg_recessed(1.0))),
                        background_image: None,
                        borders: PerSideBorders::uniform(
                            1.0,
                            if wall.is_active {
                                tokens.accent2(0.85)
                            } else {
                                tokens.selection(1.0)
                            },
                        ),
                        radius,
                        ..FrameStyle::default()
                    });

                let mut meta_row = row![
                    text(&wall.name)
                        .size(tokens.fs(11.0))
                        .color(tokens.fg_muted())
                        .width(Length::Fill),
                ]
                .spacing(4)
                .align_y(Alignment::Center);

                if wall.is_active {
                    meta_row = meta_row.push(score_badge(tokens, "ON"));
                } else if wall.has_vertical_pair {
                    meta_row = meta_row.push(score_badge(tokens, "V"));
                }

                let tile_btn = wall_tile_btn(
                    tokens,
                    column![thumb_frame, meta_row].spacing(5),
                    wall.is_active,
                    WallpapersMsg::ApplyWallpaper(wall.path.clone()),
                )
                .width(Length::Fill);

                let wrapped = mouse_area(tile_btn)
                    .on_right_press(WallpapersMsg::OpenExtractMenu(wall.clone()));
                r = r.push(container(wrapped).width(Length::Fill));
            }
            if chunk.len() == 1 {
                r = r.push(Space::new().width(Length::Fill));
            }
            grid = grid.push(r);
        }

        col = col.push(grid);
        col = col.push(subnote(
            tokens,
            "Tip: Right-click a wallpaper to extract a 6-color theme. Paired vertical crops in vertical/ apply automatically to portrait monitors.",
        ));

        col.width(Length::Fill).into()
    }

    pub fn view_overlay<'a>(&'a self, tokens: &'a StyleTokens) -> Option<Element<'a, WallpapersMsg>> {
        let target = self.context_menu_wall.as_ref()?;

        let dismiss = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
            .on_press(WallpapersMsg::CloseExtractMenu)
            .on_right_press(WallpapersMsg::CloseExtractMenu);

        let mut opts = column![
            text(&target.name).size(tokens.fs(12.0)).color(tokens.accent2(1.0)),
            subnote(tokens, "Extract 6-color palette"),
        ]
        .spacing(4);

        for (label, mode, global) in [
            ("Extract Dark Theme (Dash)", "dark", false),
            ("Extract Dark Theme (Global)", "dark", true),
            ("Extract Light Theme (Dash)", "light", false),
            ("Extract Light Theme (Global)", "light", true),
        ] {
            opts = opts.push(
                plan_fmt_btn(
                    tokens,
                    text(label).size(tokens.fs(11.0)),
                    false,
                    WallpapersMsg::ExtractTheme {
                        path: target.path.clone(),
                        name: target.name.clone(),
                        mode,
                        global,
                    },
                )
                .width(Length::Fill),
            );
        }

        opts = opts.push(
            plan_fmt_btn(
                tokens,
                text("Cancel").size(tokens.fs(11.0)),
                false,
                WallpapersMsg::CloseExtractMenu,
            )
            .width(Length::Fill),
        );

        let card = popover_card(tokens, opts, 240.0);
        let overlay = container(mouse_area(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center);

        Some(iced::widget::stack![dismiss, overlay].into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_vertical_pair_exact_and_cross_extension() {
        let base = std::env::temp_dir().join(format!("lily_wall_test_{}", std::process::id()));
        let vert = base.join("vertical");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&vert).unwrap();

        let w1 = base.join("01.png");
        let w2 = base.join("sunset.jpg");
        let w3 = base.join("alone.webp");
        fs::write(&w1, b"png").unwrap();
        fs::write(&w2, b"jpg").unwrap();
        fs::write(&w3, b"webp").unwrap();

        let v1 = vert.join("01.png");
        let v2 = vert.join("sunset.png");
        fs::write(&v1, b"vpng").unwrap();
        fs::write(&v2, b"v2png").unwrap();

        assert_eq!(find_vertical_pair_in(&base, &w1), Some(v1));
        assert_eq!(find_vertical_pair_in(&base, &w2), Some(v2));
        assert_eq!(find_vertical_pair_in(&base, &w3), None);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn sorts_numeric_names_before_alpha() {
        let mut items = vec![
            WallpaperEntry {
                path: "/tmp/b.png".into(),
                name: "zebra".into(),
                has_vertical_pair: false,
                is_active: false,
            },
            WallpaperEntry {
                path: "/tmp/10.png".into(),
                name: "10".into(),
                has_vertical_pair: false,
                is_active: false,
            },
            WallpaperEntry {
                path: "/tmp/2.png".into(),
                name: "2".into(),
                has_vertical_pair: false,
                is_active: false,
            },
            WallpaperEntry {
                path: "/tmp/a.png".into(),
                name: "alpha".into(),
                has_vertical_pair: false,
                is_active: false,
            },
        ];
        sort_wallpapers(&mut items);
        let names: Vec<&str> = items.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, vec!["2", "10", "alpha", "zebra"]);
    }
}
