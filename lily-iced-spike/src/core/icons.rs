#![allow(dead_code)]

//! Freedesktop `.desktop` / icon-theme resolver and RAM-only RGBA cache (zero disk writes).
//! Decodes `.png`, `.svg`, `.svgz`, `.xpm`, `.ico` into `CachedBgImage` via system tools
//! (`magick` / `rsvg-convert` / `ffmpeg`) and keeps decoded textures strictly in RAM.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};

use crate::core::{bin_exists, home_dir, xdg_config_dir, xdg_data_dir};
use crate::style::frame::{make_cached_bg_image, CachedBgImage};

const MAX_ICON_CACHE_ENTRIES: usize = 512;

static ICON_CACHE: OnceLock<Mutex<HashMap<String, Option<Arc<CachedBgImage>>>>> = OnceLock::new();
static PREFERRED_THEMES: OnceLock<Vec<String>> = OnceLock::new();

fn icon_cache() -> &'static Mutex<HashMap<String, Option<Arc<CachedBgImage>>>> {
    ICON_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn preferred_icon_themes() -> &'static [String] {
    PREFERRED_THEMES.get_or_init(|| {
        let mut themes = Vec::new();
        let cfg_dir = xdg_config_dir();

        if let Ok(gtk_ini) = fs::read_to_string(cfg_dir.join("gtk-3.0/settings.ini")) {
            for line in gtk_ini.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    if k.trim() == "gtk-icon-theme-name" {
                        let name = v.trim().trim_matches('"').to_string();
                        if !name.is_empty() && !themes.contains(&name) {
                            themes.push(name);
                        }
                    }
                }
            }
        }

        if let Ok(kdeglobals) = fs::read_to_string(cfg_dir.join("kdeglobals")) {
            let mut in_icons = false;
            for line in kdeglobals.lines() {
                let t = line.trim();
                if t.starts_with('[') {
                    in_icons = t.eq_ignore_ascii_case("[Icons]");
                    continue;
                }
                if in_icons {
                    if let Some((k, v)) = t.split_once('=') {
                        if k.trim() == "Theme" {
                            let name = v.trim().to_string();
                            if !name.is_empty() && !themes.contains(&name) {
                                themes.push(name);
                            }
                        }
                    }
                }
            }
        }

        for fallback in [
            "Papirus-Dark",
            "Papirus",
            "breeze-dark",
            "breeze",
            "Adwaita",
            "hicolor",
        ] {
            if !themes.iter().any(|t| t == fallback) {
                themes.push(fallback.to_string());
            }
        }
        themes
    })
}

fn icon_base_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = home_dir();
    dirs.push(xdg_data_dir().join("icons"));
    dirs.push(home.join(".icons"));
    dirs.push(home.join(".local/share/flatpak/exports/share/icons"));
    dirs.push(PathBuf::from("/usr/share/icons"));
    dirs.push(PathBuf::from("/usr/local/share/icons"));
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/share/icons"));
    dirs
}

pub fn resolve_icon_path_with_themes(icon: &str, themes: &[String], base_dirs: &[PathBuf]) -> Option<PathBuf> {
    let trimmed = icon.trim();
    if trimmed.is_empty() {
        return None;
    }

    let direct = Path::new(trimmed);
    if direct.is_absolute() && direct.is_file() {
        return Some(direct.to_path_buf());
    }

    let stem = trimmed
        .strip_suffix(".png")
        .or_else(|| trimmed.strip_suffix(".svgz"))
        .or_else(|| trimmed.strip_suffix(".svg"))
        .or_else(|| trimmed.strip_suffix(".xpm"))
        .or_else(|| trimmed.strip_suffix(".ico"))
        .unwrap_or(trimmed);

    const SUBDIRS: &[&str] = &[
        "24x24/panel",
        "22x22/panel",
        "24x24/status",
        "22x22/status",
        "32x32/status",
        "16x16/status",
        "symbolic/status",
        "22x22/apps",
        "16x16/apps",
        "48x48/apps",
        "64x64/apps",
        "32x32/apps",
        "scalable/apps",
        "48x48/categories",
        "48x48/places",
        "48x48/mimetypes",
        "48x48/status",
        "scalable/categories",
        "scalable/places",
        "scalable/mimetypes",
        "scalable/status",
        "24x24/apps",
        "128x128/apps",
        "256x256/apps",
    ];
    const EXTS: &[&str] = &["png", "svg", "svgz", "xpm"];

    for base in base_dirs {
        if !base.is_dir() {
            continue;
        }
        for theme in themes {
            let theme_dir = base.join(theme);
            if !theme_dir.is_dir() {
                continue;
            }
            for sub in SUBDIRS {
                let sub_dir = theme_dir.join(sub);
                if !sub_dir.is_dir() {
                    continue;
                }
                for ext in EXTS {
                    let cand = sub_dir.join(format!("{}.{}", stem, ext));
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
        }
    }

    let pixmaps = Path::new("/usr/share/pixmaps");
    if pixmaps.is_dir() {
        let exact = pixmaps.join(trimmed);
        if exact.is_file() {
            return Some(exact);
        }
        for ext in EXTS {
            let cand = pixmaps.join(format!("{}.{}", stem, ext));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    None
}

pub fn resolve_icon_path(icon: &str) -> Option<PathBuf> {
    let base_dirs = icon_base_dirs();
    resolve_icon_path_with_themes(icon, preferred_icon_themes(), &base_dirs)
}

pub fn get_cached_icon(icon_key: &str) -> Option<Option<Arc<CachedBgImage>>> {
    let cache = icon_cache().lock().ok()?;
    cache.get(icon_key).cloned()
}

pub fn load_and_cache_icon(icon_key: &str, size: u32) -> Option<Arc<CachedBgImage>> {
    let key = icon_key.trim();
    if key.is_empty() || size == 0 {
        return None;
    }
    if let Some(hit) = get_cached_icon(key) {
        return hit;
    }

    let decoded = resolve_icon_path(key).and_then(|path| decode_icon_file(&path, size));

    if let Ok(mut guard) = icon_cache().lock() {
        if guard.len() >= MAX_ICON_CACHE_ENTRIES {
            guard.clear();
        }
        guard.insert(key.to_string(), decoded.clone());
    }
    decoded
}

/// Resolves and decodes a StatusNotifierItem icon, checking an app-provided
/// `IconThemePath` first before falling back to system icon themes.
pub fn load_tray_icon(
    icon_name: &str,
    icon_theme_path: &str,
    size: u32,
) -> Option<Arc<CachedBgImage>> {
    let trimmed = icon_name.trim();
    if trimmed.is_empty() || size == 0 {
        return None;
    }
    let theme_path = icon_theme_path.trim();
    let cache_key = format!("tray:{}@{}::{}", size, theme_path, trimmed);
    if let Some(hit) = get_cached_icon(&cache_key) {
        return hit;
    }

    let mut found_path: Option<PathBuf> = None;
    if !theme_path.is_empty() {
        let dir = Path::new(theme_path);
        if dir.is_dir() {
            let stem = trimmed
                .strip_suffix(".png")
                .or_else(|| trimmed.strip_suffix(".svgz"))
                .or_else(|| trimmed.strip_suffix(".svg"))
                .or_else(|| trimmed.strip_suffix(".xpm"))
                .or_else(|| trimmed.strip_suffix(".ico"))
                .unwrap_or(trimmed);
            const EXTS: &[&str] = &["png", "svg", "svgz", "xpm"];
            let exact = dir.join(trimmed);
            if exact.is_file() {
                found_path = Some(exact);
            }
            if found_path.is_none() {
                for ext in EXTS {
                    let cand = dir.join(format!("{}.{}", stem, ext));
                    if cand.is_file() {
                        found_path = Some(cand);
                        break;
                    }
                }
            }
            if found_path.is_none() {
                const THEME_SUBDIRS: &[&str] = &[
                    "24x24/panel",
                    "22x22/panel",
                    "24x24/status",
                    "22x22/status",
                    "32x32/status",
                    "48x48/status",
                    "scalable/status",
                    "24x24/apps",
                    "32x32/apps",
                    "48x48/apps",
                    "scalable/apps",
                    "hicolor/24x24/apps",
                    "hicolor/32x32/apps",
                    "hicolor/48x48/apps",
                    "hicolor/scalable/apps",
                    "hicolor/24x24/status",
                    "hicolor/scalable/status",
                ];
                'outer: for sub in THEME_SUBDIRS {
                    let sub_dir = dir.join(sub);
                    if !sub_dir.is_dir() {
                        continue;
                    }
                    for ext in EXTS {
                        let cand = sub_dir.join(format!("{}.{}", stem, ext));
                        if cand.is_file() {
                            found_path = Some(cand);
                            break 'outer;
                        }
                    }
                }
            }
        }
    }

    let decoded = found_path
        .or_else(|| resolve_icon_path(trimmed))
        .and_then(|p| decode_icon_file(&p, size));

    if let Ok(mut guard) = icon_cache().lock() {
        if guard.len() >= MAX_ICON_CACHE_ENTRIES {
            guard.clear();
        }
        guard.insert(cache_key, decoded.clone());
    }
    decoded
}

fn decode_icon_file(path: &Path, size: u32) -> Option<Arc<CachedBgImage>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let expected = (size as usize) * (size as usize) * 4;
    let is_svg = ext == "svg" || ext == "svgz";

    if is_svg {
        if bin_exists("rsvg-convert") {
            if let Ok(out) = Command::new("rsvg-convert")
                .args([
                    "-w",
                    &size.to_string(),
                    "-h",
                    &size.to_string(),
                    "--keep-aspect-ratio",
                    &path.to_string_lossy(),
                ])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
            {
                if out.status.success() && !out.stdout.is_empty() {
                    if let Some(img) = decode_png_bytes_to_rgba(&out.stdout, size, size, false) {
                        return Some(img);
                    }
                }
            }
        }
        if let Some(bin) = find_magick() {
            let resize_arg = format!("{}x{}", size, size);
            let extent_arg = format!("{}x{}", size, size);
            if let Ok(out) = Command::new(bin)
                .args(["-background", "none", "-density", "192"])
                .arg(path)
                .args([
                    "-resize",
                    &resize_arg,
                    "-gravity",
                    "center",
                    "-extent",
                    &extent_arg,
                    "-depth",
                    "8",
                    "rgba:-",
                ])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
            {
                if out.status.success() && out.stdout.len() == expected {
                    return Some(make_cached_bg_image(size, size, out.stdout));
                }
            }
        }
    } else {
        if bin_exists("ffmpeg") {
            let vf = format!(
                "scale={s}:{s}:force_original_aspect_ratio=decrease,pad={s}:{s}:(ow-iw)/2:(oh-ih)/2:color=0x00000000",
                s = size
            );
            if let Ok(out) = Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-i",
                    &path.to_string_lossy(),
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
                if out.status.success() && out.stdout.len() == expected {
                    return Some(make_cached_bg_image(size, size, out.stdout));
                }
            }
        }
        if let Some(bin) = find_magick() {
            let input_frame = format!("{}[0]", path.display());
            let resize_arg = format!("{}x{}", size, size);
            let extent_arg = format!("{}x{}", size, size);
            if let Ok(out) = Command::new(bin)
                .args(["-background", "none"])
                .arg(&input_frame)
                .args([
                    "-resize",
                    &resize_arg,
                    "-gravity",
                    "center",
                    "-extent",
                    &extent_arg,
                    "-depth",
                    "8",
                    "rgba:-",
                ])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
            {
                if out.status.success() && out.stdout.len() == expected {
                    return Some(make_cached_bg_image(size, size, out.stdout));
                }
            }
        }
    }

    None
}

pub fn decode_png_bytes_to_rgba(
    png_bytes: &[u8],
    w: u32,
    h: u32,
    cover_crop: bool,
) -> Option<Arc<CachedBgImage>> {
    if png_bytes.is_empty() || w == 0 || h == 0 {
        return None;
    }
    let expected = (w as usize) * (h as usize) * 4;

    if bin_exists("ffmpeg") {
        let vf = if cover_crop {
            format!(
                "scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}",
                w = w,
                h = h
            )
        } else {
            format!(
                "scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=0x00000000",
                w = w,
                h = h
            )
        };
        if let Ok(mut child) = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "image2pipe",
                "-i",
                "pipe:0",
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
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(png_bytes);
            }
            if let Ok(out) = child.wait_with_output() {
                if out.status.success() && out.stdout.len() == expected {
                    return Some(make_cached_bg_image(w, h, out.stdout));
                }
            }
        }
    }

    if let Some(bin) = find_magick() {
        let resize_arg = if cover_crop {
            format!("{}x{}^", w, h)
        } else {
            format!("{}x{}", w, h)
        };
        let extent_arg = format!("{}x{}", w, h);
        if let Ok(mut child) = Command::new(bin)
            .args([
                "-background",
                "none",
                "png:-[0]",
                "-resize",
                &resize_arg,
                "-gravity",
                "center",
                "-extent",
                &extent_arg,
                "-depth",
                "8",
                "rgba:-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(png_bytes);
            }
            if let Ok(out) = child.wait_with_output() {
                if out.status.success() && out.stdout.len() == expected {
                    return Some(make_cached_bg_image(w, h, out.stdout));
                }
            }
        }
    }

    None
}

fn find_magick() -> Option<&'static str> {
    if bin_exists("magick") {
        Some("magick")
    } else if bin_exists("convert") {
        Some("convert")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn resolves_absolute_and_theme_ordered_icons() {
        let uniq = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("lily-icons-test-{}", uniq));
        let theme_a = root.join("CustomTheme/48x48/apps");
        let theme_b = root.join("hicolor/scalable/apps");
        fs::create_dir_all(&theme_a).unwrap();
        fs::create_dir_all(&theme_b).unwrap();

        let abs_file = root.join("direct.png");
        fs::write(&abs_file, b"png").unwrap();
        assert_eq!(
            resolve_icon_path_with_themes(
                &abs_file.to_string_lossy(),
                &["CustomTheme".into()],
                &[root.clone()]
            ),
            Some(abs_file.clone())
        );

        let a_icon = theme_a.join("my-app.png");
        let b_icon = theme_b.join("my-app.svg");
        fs::write(&a_icon, b"a").unwrap();
        fs::write(&b_icon, b"b").unwrap();

        let resolved = resolve_icon_path_with_themes(
            "my-app",
            &["CustomTheme".into(), "hicolor".into()],
            &[root.clone()],
        );
        assert_eq!(resolved, Some(a_icon));

        let resolved_fb = resolve_icon_path_with_themes(
            "my-app.svg",
            &["MissingTheme".into(), "hicolor".into()],
            &[root.clone()],
        );
        assert_eq!(resolved_fb, Some(b_icon));

        let _ = fs::remove_dir_all(&root);
    }
}
