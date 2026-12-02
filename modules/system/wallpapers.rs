use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, Box, Button, FlowBox, Label, Orientation, Overflow, Picture, SelectionMode};
use serde_json::Value;
use std::cell::RefCell;
use std::fs;
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use super::{clear_box, SystemMsg};

#[derive(Clone, Debug)]
pub(super) struct WallpaperEntry {
    path: String,
    name: String,
    has_vertical_pair: bool,
    is_active: bool,
}

pub(super) const WALL_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif"];

pub(super) fn wallpaper_dir() -> std::path::PathBuf {
    crate::config::expand_path(&crate::config::get().paths.wallpapers_dir)
}

pub(super) fn wallpaper_state_file() -> std::path::PathBuf {
    crate::config::expand_path(&crate::config::get().paths.wallpaper_state_file)
}

/// Finds a paired vertical wallpaper in `~/Pictures/Wallpapers/vertical/` (adapted from wallpaper-carousel.py)
pub(super) fn find_vertical_pair(img_path: &std::path::Path) -> Option<std::path::PathBuf> {
    let vert_dir = wallpaper_dir().join("vertical");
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

pub(super) fn fetch_wallpapers_snapshot() -> Vec<WallpaperEntry> {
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
        let has_vertical_pair = find_vertical_pair(&path).is_some();
        let is_active = !current.is_empty() && current == path_str;
        list.push(WallpaperEntry {
            path: path_str,
            name,
            has_vertical_pair,
            is_active,
        });
    }
    list.sort_by(
        |a, b| match (a.name.parse::<u64>(), b.name.parse::<u64>()) {
            (Ok(na), Ok(nb)) => na.cmp(&nb),
            (Ok(_), Err(_)) => std::cmp::Ordering::Less,
            (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
            (Err(_), Err(_)) => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        },
    );
    list
}

pub(super) fn decode_wallpaper_thumb(path: &str) -> Option<(glib::Bytes, bool, usize, i32, i32)> {
    use gtk4::gdk_pixbuf::{InterpType, Pixbuf};
    let target_w = 166;
    let target_h = 94;
    let scaled = if let Some((_, pw, ph)) = Pixbuf::file_info(path) {
        if pw <= 0 || ph <= 0 {
            return None;
        }
        let scale = (target_w as f64 / pw as f64).max(target_h as f64 / ph as f64);
        let sw = ((pw as f64 * scale).round() as i32).max(target_w);
        let sh = ((ph as f64 * scale).round() as i32).max(target_h);
        Pixbuf::from_file_at_scale(path, sw, sh, false).ok()?
    } else {
        let pix = Pixbuf::from_file_at_scale(path, 332, 332, true).ok()?;
        let pw = pix.width();
        let ph = pix.height();
        if pw <= 0 || ph <= 0 {
            return None;
        }
        let scale = (target_w as f64 / pw as f64).max(target_h as f64 / ph as f64);
        let sw = ((pw as f64 * scale).round() as i32).max(target_w);
        let sh = ((ph as f64 * scale).round() as i32).max(target_h);
        pix.scale_simple(sw, sh, InterpType::Bilinear)?
    };
    let crop_w = target_w.min(scaled.width());
    let crop_h = target_h.min(scaled.height());
    let ox = ((scaled.width() - crop_w) / 2).max(0);
    let oy = ((scaled.height() - crop_h) / 2).max(0);
    let cropped = scaled.new_subpixbuf(ox, oy, crop_w, crop_h);
    Some((
        cropped.read_pixel_bytes(),
        cropped.has_alpha(),
        cropped.rowstride() as usize,
        cropped.width(),
        cropped.height(),
    ))
}

/// Applies wallpaper using the configured backend (`swww`, `awww`, `hyprpaper`, or `custom`)
/// with per-monitor orientation & paired vertical crops.
pub(super) fn apply_wallpaper_native(path: &str) -> Result<String, String> {
    let p = std::path::Path::new(path);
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

    let tools = crate::config::get().tools;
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
            let _ = Command::new(daemon_bin).args(["--format", "xrgb"]).spawn();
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

    let cfg_now = crate::config::get();
    if cfg_now.wallpaper_theme_sync == "global" || cfg_now.wallpaper_theme_sync == "dash" {
        if let Ok(theme_msg) = extract_and_apply_tied_wallpaper_theme(
            path,
            &cfg_now.wallpaper_theme_sync,
            &cfg_now.wallpaper_theme_mode,
        ) {
            return Ok(format!("Applied {} • {}", label, theme_msg));
        }
    }

    Ok(format!("Applied {}", label))
}

pub(super) fn resolve_active_wallpaper_path() -> Option<String> {
    let st = wallpaper_state_file();
    if let Ok(raw) = fs::read_to_string(&st) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && std::path::Path::new(trimmed).is_file() {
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

pub(super) fn extract_and_apply_tied_wallpaper_theme(
    path: &str,
    scope: &str,
    mode: &str,
) -> Result<String, String> {
    use gtk4::gdk_pixbuf::Pixbuf;
    let pix = Pixbuf::from_file_at_scale(path, 160, 160, true)
        .map_err(|_| "Could not decode wallpaper pixels.".to_string())?;
    let bytes = pix.read_pixel_bytes();
    let is_light = mode.eq_ignore_ascii_case("light");
    let title = if is_light {
        "Wallpaper Dynamic (Light)"
    } else {
        "Wallpaper Dynamic (Dark)"
    };
    let def = crate::themes::extract_theme_from_pixels(
        title,
        if is_light { "light" } else { "dark" },
        bytes.as_ref(),
        pix.width(),
        pix.height(),
        pix.rowstride() as usize,
        pix.n_channels() as usize,
    );
    let _ = crate::themes::save_user_theme(&def);
    if scope == "global" {
        Ok(crate::themes::apply_global(&def))
    } else {
        crate::themes::apply_dash_only(&def);
        Ok(format!(
            "Dash synced to {} wallpaper",
            if is_light { "Light" } else { "Dark" }
        ))
    }
}

pub(super) fn render_wallpapers_page(
    container: &Box,
    status_lbl: &Label,
    walls: &[WallpaperEntry],
    thumb_cache: &Rc<RefCell<std::collections::HashMap<String, gtk4::gdk::Texture>>>,
    img_slots: &Rc<RefCell<std::collections::HashMap<String, Picture>>>,
    tx: &mpsc::Sender<SystemMsg>,
) {
    clear_box(container);
    img_slots.borrow_mut().clear();

    let top_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .build();
    let hdr = Label::builder()
        .label(&format!("WALLPAPERS ({})", walls.len()))
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(vec!["fav-group-header".to_string()])
        .build();
    let rand_btn = Button::builder()
        .label("Random")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .sensitive(!walls.is_empty())
        .build();
    top_row.append(&hdr);
    top_row.append(&rand_btn);
    container.append(&top_row);

    if walls.is_empty() {
        let empty = Label::builder()
            .label("No wallpapers found in ~/Pictures/Wallpapers")
            .halign(Align::Start)
            .wrap(true)
            .css_classes(vec!["plan-subnote".to_string()])
            .build();
        container.append(&empty);
        return;
    }

    // Random wallpaper button
    {
        let all_paths: Vec<String> = walls.iter().map(|w| w.path.clone()).collect();
        let tx_r = tx.clone();
        let st_r = status_lbl.clone();
        rand_btn.connect_clicked(move |_| {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos() as usize)
                .unwrap_or(0);
            let chosen = all_paths[nanos % all_paths.len()].clone();
            st_r.set_label("Applying random wallpaper...");
            st_r.set_visible(true);
            let tx_bg = tx_r.clone();
            std::thread::spawn(move || {
                let msg = match apply_wallpaper_native(&chosen) {
                    Ok(m) => m,
                    Err(e) => e,
                };
                let _ = tx_bg.send(SystemMsg::WallpaperApplied(msg));
            });
        });
    }

    let grid = FlowBox::builder()
        .selection_mode(SelectionMode::None)
        .homogeneous(true)
        .max_children_per_line(2)
        .min_children_per_line(2)
        .column_spacing(8)
        .row_spacing(8)
        .build();

    let mut to_decode: Vec<String> = Vec::new();

    for wall in walls {
        let mut classes = vec!["wall-tile-btn".to_string()];
        if wall.is_active {
            classes.push("active".to_string());
        }
        let btn = Button::builder()
            .css_classes(classes)
            .tooltip_text(&if wall.has_vertical_pair {
                format!(
                    "{} (paired vertical crop available)\nRight-click to extract 6-color theme",
                    wall.name
                )
            } else {
                format!("{}\nRight-click to extract 6-color theme", wall.name)
            })
            .build();

        let card = Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(4)
            .build();

        let frame = Box::builder()
            .width_request(166)
            .height_request(94)
            .overflow(Overflow::Hidden)
            .css_classes(vec!["media-art-box".to_string()])
            .build();

        let img = Picture::builder()
            .can_shrink(true)
            .width_request(166)
            .height_request(94)
            .hexpand(true)
            .vexpand(true)
            .build();

        if let Some(tex) = thumb_cache.borrow().get(&wall.path) {
            img.set_paintable(Some(tex));
        } else {
            img_slots
                .borrow_mut()
                .insert(wall.path.clone(), img.clone());
            to_decode.push(wall.path.clone());
        }
        frame.append(&img);

        let meta_row = Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .build();
        let name_lbl = Label::builder()
            .label(&wall.name)
            .halign(Align::Start)
            .hexpand(true)
            .width_chars(1)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(vec!["plan-subnote".to_string()])
            .build();
        meta_row.append(&name_lbl);

        if wall.is_active {
            let act = Label::builder()
                .label("ON")
                .css_classes(vec!["fav-score-badge".to_string()])
                .build();
            meta_row.append(&act);
        } else if wall.has_vertical_pair {
            let vtag = Label::builder()
                .label("V")
                .css_classes(vec!["fav-score-badge".to_string()])
                .build();
            meta_row.append(&vtag);
        }

        card.append(&frame);
        card.append(&meta_row);
        btn.set_child(Some(&card));

        let path_c = wall.path.clone();
        let name_c = wall.name.clone();
        let tx_c = tx.clone();
        let st_c = status_lbl.clone();
        btn.connect_clicked(move |_| {
            st_c.set_label(&format!("Applying {}...", name_c));
            st_c.set_visible(true);
            let p = path_c.clone();
            let tx_bg = tx_c.clone();
            std::thread::spawn(move || {
                let msg = match apply_wallpaper_native(&p) {
                    Ok(m) => m,
                    Err(e) => e,
                };
                let _ = tx_bg.send(SystemMsg::WallpaperApplied(msg));
            });
        });

        // Right-click (or Vim `m`): Pure-Rust 6-Color Theme Extractor from Wallpaper
        let rc_wall = gtk4::GestureClick::builder().button(3).build();
        let btn_weak = btn.downgrade();
        let w_path_rc = wall.path.clone();
        let w_name_rc = wall.name.clone();
        let st_rc = status_lbl.clone();
        let tx_rc = tx.clone();
        rc_wall.connect_pressed(move |_, _, _, _| {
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
                    if let Some(pop) = pw.upgrade() {
                        pop.unparent();
                    }
                });
            });

            let menu = Box::builder()
                .orientation(Orientation::Vertical)
                .spacing(4)
                .build();

            let stem = std::path::Path::new(&w_name_rc)
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| w_name_rc.clone());

            for (lbl, mode, global) in [
                ("Extract Dark Theme (Dash)", "dark", false),
                ("Extract Dark Theme (Global)", "dark", true),
                ("Extract Light Theme (Dash)", "light", false),
                ("Extract Light Theme (Global)", "light", true),
            ] {
                let b = Button::builder()
                    .label(lbl)
                    .css_classes(vec!["fav-hide-btn".to_string()])
                    .build();
                let pop_w = pop.downgrade();
                let p_run = w_path_rc.clone();
                let stem_run = stem.clone();
                let st_run = st_rc.clone();
                let tx_run = tx_rc.clone();
                b.connect_clicked(move |_| {
                    if let Some(p) = pop_w.upgrade() {
                        p.popdown();
                    }
                    let theme_title = format!(
                        "Wall {} ({})",
                        stem_run,
                        if mode == "light" { "Light" } else { "Dark" }
                    );
                    st_run.set_label(&format!("Extracting {} palette...", theme_title));
                    st_run.set_visible(true);
                    let p_bg = p_run.clone();
                    let tx_bg = tx_run.clone();
                    std::thread::spawn(move || {
                        use gtk4::gdk_pixbuf::Pixbuf;
                        let Some(pix) = Pixbuf::from_file_at_scale(&p_bg, 160, 160, true).ok()
                        else {
                            let _ = tx_bg.send(SystemMsg::WallpaperApplied(
                                "Could not decode wallpaper pixels.".to_string(),
                            ));
                            return;
                        };
                        let bytes = pix.read_pixel_bytes();
                        let def = crate::themes::extract_theme_from_pixels(
                            &theme_title,
                            mode,
                            bytes.as_ref(),
                            pix.width(),
                            pix.height(),
                            pix.rowstride() as usize,
                            pix.n_channels() as usize,
                        );
                        let _ = crate::themes::save_user_theme(&def);
                        let msg = if global {
                            crate::themes::apply_global(&def)
                        } else {
                            crate::themes::apply_dash_only(&def);
                            format!("Applied '{}' to Dashboard (saved .json)!", def.name)
                        };
                        let _ = tx_bg.send(SystemMsg::ThemeApplied(msg.clone()));
                        let _ = tx_bg.send(SystemMsg::WallpaperApplied(msg));
                    });
                });
                menu.append(&b);
            }

            pop.set_child(Some(&menu));
            pop.popup();
        });
        btn.add_controller(rc_wall);

        grid.insert(&btn, -1);
    }

    container.append(&grid);

    // Decode uncached thumbnails sequentially on one background worker thread (pure RAM, zero SSD cache!)
    if !to_decode.is_empty() {
        let tx_th = tx.clone();
        std::thread::spawn(move || {
            for p in to_decode {
                if let Some((bytes, has_alpha, rowstride, width, height)) =
                    decode_wallpaper_thumb(&p)
                {
                    let _ = tx_th.send(SystemMsg::WallpaperThumb {
                        path: p,
                        bytes,
                        has_alpha,
                        rowstride,
                        width,
                        height,
                    });
                }
            }
            crate::module_api::trim_heap_memory();
        });
    }
}
