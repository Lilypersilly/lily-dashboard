// @dash-id: music
// @dash-title: Music
// @dash-icon: 󰝚
// @dash-lifecycle: stateful
// @dash-hooks: search
// Dashpendencies: souvlaki = { version = "0.7", default-features = false, features = ["use_zbus"] }

//! YouTube Music player tab backed by `ytmusicapi` / `yt-dlp` and `mpv` IPC.
//!
//! Full parity port: `playlists_meta.json`, `local___top_100.json`, `music_stats.json`,
//! intermixed Song/Album/Playlist search, Quick Like (`rate_song`), stratified shuffle,
//! `m ` / `m:` omnibar search registration, MPRIS (`souvlaki`), and bounded RAM
//! thumbnail caching rendered via `StyledFrame` (`0 Hz` idle).

use iced::alignment;
use iced::border::Radius;
use iced::futures::SinkExt;
use iced::widget::{
    column, container, mouse_area, operation, row, slider, stack, text, Id as WidgetId, Space,
};
use iced::{stream, Alignment, Background, Color, Element, Length, Subscription, Task};
use serde::{Deserialize, Serialize};
use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::ops::Range;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex, OnceLock,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::chrome::spawn_blocking_task;
use crate::core::events::{BusEvent, CoreEvent};
use crate::core::module::{
    DynTabModule, ModuleContext, ModuleKind, ModuleLifecycle, SearchProvider, SearchRegistry,
    SearchResult, TabMeta, TabModule,
};
use crate::core::storage::write_atomic;
use crate::core::{bin_exists, home_dir, lily_config_dir};
use crate::style::frame::{
    make_cached_bg_image, CachedBgImage, FrameStyle, ImageFit, PerSideBorders, StyledFrame,
};
use crate::style::widgets::{
    fav_item_btn, icon_text, line_del_btn, plan_fmt_btn, popover_card, primary_btn, score_badge,
    search_bar, section_header, segmented_picker_row, subnote, sys_card, themed_input,
    themed_scrollable, themed_slider,
};
use crate::style::StyleTokens;
use crate::widgets::{confirm_pulse, fade_in_image, marquee_text, smooth_scrubber};

pub const MUSIC_SEARCH_INPUT_ID: &str = "music-search-input";
const MPV_SOCKET: &str = "/tmp/lily-ymusic-mpv.sock";
const APP_LOG_FILE: &str = "/tmp/lily-ymusic.log";
const THUMB_RAM_DIR: &str = "/tmp/lily-ymusic-thumbs";
const LIKED_MUSIC_URL: &str = "https://music.youtube.com/playlist?list=LM";
const LOCAL_TOP100_URL: &str = "local://top-100";
const LOCAL_TOP100_TITLE: &str = "Top 100 (Local)";
const LOCAL_TOP100_MAX: usize = 100;
const MAX_CACHED_TEXTURES: usize = 180;
const MAX_URL_HASH_ENTRIES: usize = 4096;
const MAX_CONCURRENT_THUMB_JOBS: usize = 4;
const THUMB_RETRY_COOLDOWN: Duration = Duration::from_secs(20);
const MAX_RECENT_THUMB_FAILURES: usize = 512;
const TRACK_ROW_HEIGHT: f32 = 58.0;
const PLAYLIST_ROW_HEIGHT: f32 = 54.0;
const LIST_ROW_SPACING: f32 = 6.0;
const TRACK_ROW_PITCH: f32 = TRACK_ROW_HEIGHT + LIST_ROW_SPACING;
const PLAYLIST_ROW_PITCH: f32 = PLAYLIST_ROW_HEIGHT + LIST_ROW_SPACING;
const THUMB_OVERSCAN_ROWS: usize = 8;
const DEFAULT_VIEWPORT_HEIGHT: f32 = 600.0;

fn log_msg(msg: &str) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(APP_LOG_FILE) {
        let _ = writeln!(f, "[{}] {}", ts, msg);
    }
}

fn now_unix_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

const YTM_BRIDGE_PY: &str = r###"
import json
import os
import sys
from urllib.parse import parse_qs, urlparse
from ytmusicapi import YTMusic

def normalize_thumb_url(url):
    if not isinstance(url, str):
        return ""
    u = url.strip()
    if u.startswith("//"):
        return "https:" + u
    if u.startswith(("http://", "https://", "file://", "/")):
        return u
    return ""

def pick_thumb(thumbs, vid=""):
    candidates = []
    if isinstance(thumbs, str):
        u = normalize_thumb_url(thumbs)
        if u:
            return u
    elif isinstance(thumbs, dict):
        nested = thumbs.get("thumbnails")
        if isinstance(nested, list):
            thumbs = nested
        else:
            u = normalize_thumb_url(thumbs.get("url") or "")
            if u:
                return u
    if isinstance(thumbs, list) and thumbs:
        for t in thumbs:
            if isinstance(t, str):
                u = normalize_thumb_url(t)
                if u:
                    candidates.append((0, u))
            elif isinstance(t, dict):
                u = normalize_thumb_url(t.get("url") or "")
                if u:
                    w = t.get("width") or 0
                    if 100 <= w <= 544:
                        return u
                    candidates.append((w, u))
        if candidates:
            return candidates[-1][1]
    if vid and len(vid) == 11:
        return f"https://i.ytimg.com/vi/{vid}/hqdefault.jpg"
    return ""

def extract_artists(item, fallback="YouTube Music"):
    artists = item.get("artists")
    if isinstance(artists, list) and artists:
        names = [a.get("name", "").strip() for a in artists if isinstance(a, dict) and a.get("name")]
        if names:
            return ", ".join(names)
    author = item.get("author")
    if isinstance(author, str) and author.strip():
        return author.strip()
    if isinstance(author, dict) and author.get("name"):
        return author["name"].strip()
    if isinstance(author, list) and author:
        names = [a.get("name", "").strip() for a in author if isinstance(a, dict) and a.get("name")]
        if names:
            return ", ".join(names)
    return fallback

def extract_duration(item):
    for key in ("duration", "length"):
        val = item.get(key)
        if isinstance(val, str) and val.strip():
            return val.strip()
    secs = item.get("duration_seconds")
    if isinstance(secs, (int, float)) and secs > 0:
        s = int(secs)
        return f"{s // 60}:{s % 60:02d}"
    return ""

def make_track_dict(t, fallback_artists="YouTube Music", fallback_thumbs=None):
    vid = (t.get("videoId") or "").strip()
    if not vid:
        return None
    title = (t.get("title") or "Unknown Track").strip()
    if title in ("[Deleted video]", "[Private video]"):
        return None
    uploader = extract_artists(t, fallback=fallback_artists)
    raw_thumbs = (
        t.get("thumbnails")
        or t.get("thumbnail")
        or (t.get("album", {}).get("thumbnails") if isinstance(t.get("album"), dict) else None)
        or fallback_thumbs
    )
    thumb_url = pick_thumb(raw_thumbs, vid)
    return {
        "id": vid,
        "title": title,
        "uploader": uploader,
        "duration_str": extract_duration(t),
        "thumb_url": thumb_url,
        "kind": "Song",
        "list_url": "",
    }

def extract_list_id(url):
    if "list=" in url:
        qs = parse_qs(urlparse(url).query)
        vals = qs.get("list", [])
        if vals:
            return vals[0]
    if "/browse/" in url:
        return url.rstrip("/").split("/browse/")[-1]
    return url.strip()

def get_yt(auth_path, require_auth=False):
    if auth_path and os.path.exists(auth_path):
        return YTMusic(auth_path)
    if require_auth:
        raise RuntimeError("No ytm-player auth.json found. Run 'ytm setup' in your terminal.")
    return YTMusic()

def cmd_playlists(auth_path):
    yt = get_yt(auth_path, require_auth=True)
    items = []
    seen = set()

    lm_thumb = ""
    try:
        liked = yt.get_liked_songs(limit=1)
        lm_tracks = liked.get("tracks") or []
        if lm_tracks:
            lm_thumb = pick_thumb(lm_tracks[0].get("thumbnails"), lm_tracks[0].get("videoId", ""))
    except Exception:
        pass

    items.append({
        "title": "Liked Music (YTM)",
        "url": "https://music.youtube.com/playlist?list=LM",
        "thumb_url": lm_thumb,
        "is_album": False,
    })
    seen.add("LM")

    try:
        ll = yt.get_playlist("LL", limit=1)
        ll_tracks = ll.get("tracks") or []
        if ll_tracks:
            items.append({
                "title": "Liked Videos / Songs",
                "url": "https://www.youtube.com/playlist?list=LL",
                "thumb_url": pick_thumb(ll_tracks[0].get("thumbnails"), ll_tracks[0].get("videoId", "")),
                "is_album": False,
            })
            seen.add("LL")
    except Exception:
        pass

    pls = yt.get_library_playlists(limit=None) or []
    for pl in pls:
        pid = (pl.get("playlistId") or "").strip()
        title = (pl.get("title") or "").strip()
        if not pid or not title or pid in seen:
            continue
        seen.add(pid)
        items.append({
            "title": title,
            "url": f"https://music.youtube.com/playlist?list={pid}",
            "thumb_url": pick_thumb(pl.get("thumbnails")),
            "is_album": pid.startswith("OLAK5uy_"),
        })

    for it in items:
        print(json.dumps(it), flush=True)

def cmd_tracks(auth_path, url, limit_arg):
    yt = get_yt(auth_path, require_auth=False)
    item_id = extract_list_id(url)
    limit = int(limit_arg) if limit_arg and int(limit_arg) > 0 else None

    if item_id == "LM":
        yt = get_yt(auth_path, require_auth=True)
        data = yt.get_liked_songs(limit=limit or 5000)
        for t in (data.get("tracks") or []):
            out = make_track_dict(t)
            if out:
                print(json.dumps(out), flush=True)
        return

    if item_id.startswith("MPREb_"):
        data = yt.get_album(item_id)
        album_artist = extract_artists(data)
        album_thumbs = data.get("thumbnails") or []
        for t in (data.get("tracks") or []):
            out = make_track_dict(t, fallback_artists=album_artist, fallback_thumbs=album_thumbs)
            if out:
                print(json.dumps(out), flush=True)
        return

    if item_id.startswith("OLAK5uy_"):
        try:
            data = yt.get_playlist(item_id, limit=limit)
        except Exception:
            bid = yt.get_album_browse_id(item_id)
            data = yt.get_album(bid) if bid else {}
        fallback_artist = extract_artists(data)
        fallback_thumbs = data.get("thumbnails") or []
        for t in (data.get("tracks") or []):
            out = make_track_dict(t, fallback_artists=fallback_artist, fallback_thumbs=fallback_thumbs)
            if out:
                print(json.dumps(out), flush=True)
        return

    pid = item_id[2:] if item_id.startswith("VL") else item_id
    data = yt.get_playlist(pid, limit=limit)
    for t in (data.get("tracks") or []):
        out = make_track_dict(t)
        if out:
            print(json.dumps(out), flush=True)

def cmd_search(auth_path, query, limit_arg):
    from concurrent.futures import ThreadPoolExecutor

    yt = get_yt(auth_path, require_auth=False)
    limit = max(1, int(limit_arg)) if limit_arg else 25

    playlist_target = max(2, min(8, limit // 5)) if limit >= 6 else 1
    core_budget = max(1, limit - playlist_target)
    album_target = core_budget // 2
    song_target = core_budget - album_target

    def fetch(flt, lim):
        if lim <= 0:
            return []
        try:
            return yt.search(query, filter=flt, limit=lim) or []
        except Exception:
            return []

    with ThreadPoolExecutor(max_workers=3) as pool:
        f_songs = pool.submit(fetch, "songs", core_budget)
        f_albums = pool.submit(fetch, "albums", max(album_target, 1))
        f_playlists = pool.submit(fetch, "playlists", playlist_target)
        raw_songs = f_songs.result()
        raw_albums = f_albums.result()
        raw_playlists = f_playlists.result()

    album_items = []
    for a in raw_albums[:album_target]:
        bid = (a.get("browseId") or "").strip()
        title = (a.get("title") or "").strip()
        if not bid or not title:
            continue
        album_items.append({
            "id": bid,
            "title": title,
            "uploader": extract_artists(a),
            "duration_str": "ALBUM ->",
            "thumb_url": pick_thumb(a.get("thumbnails")),
            "kind": "Album",
            "list_url": f"https://music.youtube.com/browse/{bid}",
        })

    final_song_cap = max(song_target, core_budget - len(album_items))
    song_items = []
    for s in raw_songs:
        if len(song_items) >= final_song_cap:
            break
        out = make_track_dict(s)
        if out:
            song_items.append(out)

    intermixed = []
    s_len = len(song_items)
    a_len = len(album_items)
    for i, item in enumerate(song_items):
        intermixed.append(((i + 0.5) / max(s_len, 1), 0, item))
    for i, item in enumerate(album_items):
        intermixed.append(((i + 0.5) / max(a_len, 1), 1, item))
    intermixed.sort(key=lambda x: (x[0], x[1]))

    for _, _, item in intermixed:
        print(json.dumps(item), flush=True)

    for p in raw_playlists[:playlist_target]:
        bid = (p.get("browseId") or p.get("playlistId") or "").strip()
        pid = bid[2:] if bid.startswith("VL") else bid
        title = (p.get("title") or "").strip()
        if not pid or not title:
            continue
        out = {
            "id": pid,
            "title": title,
            "uploader": extract_artists(p),
            "duration_str": "PLAYLIST ->",
            "thumb_url": pick_thumb(p.get("thumbnails")),
            "kind": "Playlist",
            "list_url": f"https://music.youtube.com/playlist?list={pid}",
        }
        print(json.dumps(out), flush=True)

def resolve_with_ytm_player(vid, wait_for_available):
    try:
        from ytm_player.services.stream import StreamResolver
        resolver = StreamResolver()
        info = resolver.resolve_sync(vid) if wait_for_available else resolver._resolve_sync(vid)
        if info is not None and info.url:
            return info.url, float(info.available_at or 0.0)
    except Exception:
        pass
    return None

def cmd_resolve(auth_path, vid, title="", artist="", wait_flag="1"):
    wait_bool = (wait_flag == "1")
    res = resolve_with_ytm_player(vid, wait_bool)

    if res is None and title:
        yt = get_yt(auth_path, require_auth=False)
        q = f"{title} {artist}".strip()
        candidates = []
        try:
            wp = yt.get_watch_playlist(videoId=vid, limit=1)
            for t in (wp.get("tracks") or []):
                alt_id = (t.get("videoId") or "").strip()
                if alt_id and alt_id != vid:
                    candidates.append(alt_id)
        except Exception:
            pass

        for flt in ("songs", "videos"):
            try:
                for r in (yt.search(q, filter=flt, limit=3) or []):
                    alt_id = (r.get("videoId") or "").strip()
                    if alt_id and alt_id != vid and alt_id not in candidates:
                        candidates.append(alt_id)
            except Exception:
                pass

        for alt_id in candidates[:4]:
            res = resolve_with_ytm_player(alt_id, wait_bool)
            if res is not None:
                break

    if res is None:
        sys.stderr.write(f"Stream unavailable for {vid} ({title})\n")
        sys.exit(1)

    url, avail_at = res
    print(json.dumps({"url": url, "available_at": avail_at}), flush=True)

def cmd_rate(auth_path, vid, rating):
    yt = get_yt(auth_path, require_auth=True)
    rating_upper = (rating or "LIKE").strip().upper()
    if rating_upper not in ("LIKE", "INDIFFERENT", "DISLIKE"):
        raise RuntimeError(f"Invalid rating: {rating_upper}")
    yt.rate_song(vid, rating_upper)
    print(json.dumps({"ok": True, "id": vid, "rating": rating_upper}), flush=True)

def main():
    mode = sys.argv[1]
    auth_path = sys.argv[2] if len(sys.argv) > 2 else ""
    if mode == "playlists":
        cmd_playlists(auth_path)
    elif mode == "tracks":
        cmd_tracks(auth_path, sys.argv[3], sys.argv[4] if len(sys.argv) > 4 else "0")
    elif mode == "search":
        cmd_search(auth_path, sys.argv[3], sys.argv[4] if len(sys.argv) > 4 else "25")
    elif mode == "resolve":
        vid = sys.argv[3]
        title = sys.argv[4] if len(sys.argv) > 4 else ""
        artist = sys.argv[5] if len(sys.argv) > 5 else ""
        wait_flag = sys.argv[6] if len(sys.argv) > 6 else "1"
        cmd_resolve(auth_path, vid, title, artist, wait_flag)
    elif mode == "rate":
        vid = sys.argv[3]
        rating = sys.argv[4] if len(sys.argv) > 4 else "LIKE"
        cmd_rate(auth_path, vid, rating)

if __name__ == "__main__":
    main()
"###;

// =============================================================================
// DATA MODELS & DISK CACHE
// =============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum MediaKind {
    #[default]
    Song,
    Album,
    Playlist,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistItem {
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub thumb_url: String,
    #[serde(default)]
    pub is_album: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackItem {
    pub id: String,
    pub title: String,
    pub uploader: String,
    pub duration_str: String,
    #[serde(default)]
    pub thumb_url: String,
    #[serde(default)]
    pub kind: MediaKind,
    #[serde(default)]
    pub list_url: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct MusicStatsData {
    #[serde(default)]
    song_plays: HashMap<String, (u32, TrackItem)>,
    #[serde(default)]
    playlist_plays: HashMap<String, (u32, PlaylistItem)>,
}

impl MusicStatsData {
    fn path() -> PathBuf {
        let dir = lily_config_dir();
        let _ = fs::create_dir_all(&dir);
        dir.join("music_stats.json")
    }

    fn load() -> Self {
        fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str::<Self>(&s).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        if let Ok(json) = serde_json::to_vec_pretty(self) {
            write_atomic(&Self::path(), &json, false);
        }
    }

    fn record_song(&mut self, mut track: TrackItem) {
        track.kind = MediaKind::Song;
        let entry = self
            .song_plays
            .entry(track.id.clone())
            .or_insert((0, track.clone()));
        entry.0 += 1;
        entry.1 = track;
        self.save();
        sync_search_index_stats(self);
    }

    fn record_playlist(&mut self, pl: PlaylistItem) {
        let entry = self
            .playlist_plays
            .entry(pl.url.clone())
            .or_insert((0, pl.clone()));
        entry.0 += 1;
        entry.1 = pl;
        self.save();
        sync_search_index_stats(self);
    }

    fn top_playlists(&self, limit: usize) -> Vec<(u32, PlaylistItem)> {
        let mut v: Vec<(u32, PlaylistItem)> = self.playlist_plays.values().cloned().collect();
        v.sort_by(|a, b| b.0.cmp(&a.0));
        v.into_iter().take(limit).collect()
    }

    fn top_songs(&self, limit: usize) -> Vec<(u32, TrackItem)> {
        let mut v: Vec<(u32, TrackItem)> = self.song_plays.values().cloned().collect();
        v.sort_by(|a, b| b.0.cmp(&a.0));
        v.into_iter().take(limit).collect()
    }
}

fn user_config_root() -> PathBuf {
    lily_config_dir()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home_dir().join(".config"))
}

fn music_cache_dir() -> PathBuf {
    let p = lily_config_dir().join("music_cache");
    let _ = fs::create_dir_all(&p);
    p
}

pub fn playlist_cache_path(url: &str) -> PathBuf {
    let safe_name: String = url
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    music_cache_dir().join(format!("{}.json", safe_name))
}

fn load_cached_tracks(url: &str) -> Option<Vec<TrackItem>> {
    let data = fs::read_to_string(playlist_cache_path(url)).ok()?;
    let mut tracks: Vec<TrackItem> = serde_json::from_str(&data).ok()?;
    for track in &mut tracks {
        normalize_loaded_track_thumb(track);
    }
    (!tracks.is_empty()).then_some(tracks)
}

fn save_cached_tracks(url: &str, tracks: &[TrackItem]) {
    if !tracks.is_empty() {
        if let Ok(json) = serde_json::to_vec(tracks) {
            write_atomic(&playlist_cache_path(url), &json, false);
        }
        sync_search_index_tracks(url, tracks);
    }
}

fn playlists_meta_cache_path() -> PathBuf {
    music_cache_dir().join("playlists_meta.json")
}

fn load_cached_playlists_meta() -> Vec<PlaylistItem> {
    fs::read_to_string(playlists_meta_cache_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<PlaylistItem>>(&s).ok())
        .unwrap_or_default()
}

fn save_cached_playlists_meta(playlists: &[PlaylistItem]) {
    let remote_only: Vec<&PlaylistItem> = playlists
        .iter()
        .filter(|pl| pl.url != LOCAL_TOP100_URL)
        .collect();
    if let Ok(json) = serde_json::to_vec(&remote_only) {
        write_atomic(&playlists_meta_cache_path(), &json, false);
    }
}

pub fn insert_top100_entry(tracks: &mut Vec<TrackItem>, mut track: TrackItem) {
    track.kind = MediaKind::Song;
    track.list_url.clear();
    tracks.retain(|t| t.id != track.id);
    tracks.insert(0, track);
    tracks.truncate(LOCAL_TOP100_MAX);
}

pub fn remove_top100_entry(tracks: &mut Vec<TrackItem>, track_id: &str) -> bool {
    let before = tracks.len();
    tracks.retain(|t| t.id != track_id);
    tracks.len() != before
}

fn load_local_top100() -> Vec<TrackItem> {
    let Ok(data) = fs::read_to_string(playlist_cache_path(LOCAL_TOP100_URL)) else {
        return Vec::new();
    };
    let mut tracks = serde_json::from_str::<Vec<TrackItem>>(&data).unwrap_or_default();
    tracks.truncate(LOCAL_TOP100_MAX);
    tracks
}

fn save_local_top100(tracks: &[TrackItem]) {
    let capped = &tracks[..tracks.len().min(LOCAL_TOP100_MAX)];
    if let Ok(json) = serde_json::to_vec(capped) {
        write_atomic(&playlist_cache_path(LOCAL_TOP100_URL), &json, false);
    }
}

fn fallback_playlist_thumb(playlist_url: &str, current_thumb: &str) -> String {
    let norm = normalize_thumb_url(current_thumb);
    if !norm.is_empty() {
        return norm;
    }
    if let Some(tracks) = load_cached_tracks(playlist_url) {
        if let Some(first) = tracks.first() {
            let eff = effective_track_thumb(first);
            if !eff.is_empty() {
                return eff;
            }
        }
    }
    String::new()
}

fn local_top100_playlist_item() -> PlaylistItem {
    PlaylistItem {
        title: LOCAL_TOP100_TITLE.to_string(),
        url: LOCAL_TOP100_URL.to_string(),
        thumb_url: fallback_playlist_thumb(LOCAL_TOP100_URL, ""),
        is_album: false,
    }
}

fn with_local_top100_pinned(mut playlists: Vec<PlaylistItem>) -> Vec<PlaylistItem> {
    playlists.retain(|pl| pl.url != LOCAL_TOP100_URL);
    playlists.insert(0, local_top100_playlist_item());
    playlists
}

fn add_to_local_top100(track: TrackItem) -> Vec<TrackItem> {
    let mut tracks = load_local_top100();
    insert_top100_entry(&mut tracks, track);
    save_local_top100(&tracks);
    sync_search_index_top100(&tracks);
    tracks
}

fn remove_from_local_top100(track_id: &str) -> Vec<TrackItem> {
    let mut tracks = load_local_top100();
    if remove_top100_entry(&mut tracks, track_id) {
        save_local_top100(&tracks);
        sync_search_index_top100(&tracks);
    }
    tracks
}

fn update_liked_music_cache(track: &TrackItem, liked: bool) {
    let path = playlist_cache_path(LIKED_MUSIC_URL);
    if !path.exists() {
        return;
    }
    let mut tracks = fs::read_to_string(&path)
        .ok()
        .and_then(|data| serde_json::from_str::<Vec<TrackItem>>(&data).ok())
        .unwrap_or_default();
    if liked {
        if !tracks.iter().any(|t| t.id == track.id) {
            let mut clean = track.clone();
            clean.kind = MediaKind::Song;
            clean.list_url.clear();
            tracks.insert(0, clean);
        }
    } else {
        tracks.retain(|t| t.id != track.id);
    }
    if let Ok(json) = serde_json::to_vec(&tracks) {
        write_atomic(&path, &json, false);
    }
}

// =============================================================================
// PYTHON / YTMUSICAPI / STREAM RESOLUTION
// =============================================================================

static YTM_PYTHON_BIN: OnceLock<Option<String>> = OnceLock::new();
static STREAM_URL_CACHE: OnceLock<Mutex<HashMap<String, (String, f64, Instant)>>> =
    OnceLock::new();

fn augmented_path_env() -> String {
    let home = home_dir();
    let cur_path = std::env::var("PATH").unwrap_or_default();
    format!(
        "{}:{}:{}:{}",
        cur_path,
        home.join(".deno/bin").display(),
        home.join(".local/bin").display(),
        home.join(".cargo/bin").display()
    )
}

fn find_ytmusicapi_python() -> Option<String> {
    YTM_PYTHON_BIN
        .get_or_init(|| {
            let home = home_dir();
            let path_env = augmented_path_env();
            let mut candidates: Vec<String> = Vec::new();

            for bin_name in ["ytm", "ytm-player"] {
                if let Ok(out) = Command::new("which")
                    .env("PATH", &path_env)
                    .arg(bin_name)
                    .output()
                {
                    if out.status.success() {
                        let bin_path = String::from_utf8_lossy(&out.stdout).trim().to_string();
                        if let Ok(file) = fs::File::open(&bin_path) {
                            let mut first_line = String::new();
                            let _ = BufReader::new(file).read_line(&mut first_line);
                            if let Some(shebang) = first_line.strip_prefix("#!") {
                                let interp = shebang.trim().to_string();
                                if !interp.is_empty() && !interp.contains("env ") {
                                    candidates.push(interp);
                                }
                            }
                        }
                    }
                }
            }

            let extra_paths = [
                home.join(".local/share/pipx/venvs/ytm-player/bin/python"),
                home.join(".local/share/pipx/venvs/ytm-player/bin/python3"),
                home.join(".local/share/uv/tools/ytm-player/bin/python"),
                home.join(".local/share/uv/tools/ytm-player/bin/python3"),
            ];
            for p in &extra_paths {
                if p.exists() {
                    candidates.push(p.display().to_string());
                }
            }
            candidates.push("python3".to_string());
            candidates.push("python".to_string());

            for cand in candidates {
                if let Ok(status) = Command::new(&cand)
                    .env("PATH", &path_env)
                    .args(["-c", "import ytmusicapi"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                {
                    if status.success() {
                        log_msg(&format!("Found ytmusicapi python: {}", cand));
                        return Some(cand);
                    }
                }
            }
            None
        })
        .clone()
}

fn find_ytm_auth_file() -> Option<String> {
    let cfg = user_config_root();
    let candidates = [
        lily_config_dir().join("auth.json"),
        cfg.join("ytm-player/auth.json"),
        cfg.join("ytm-player/oauth.json"),
    ];
    for p in candidates {
        if p.exists() {
            return Some(p.display().to_string());
        }
    }
    None
}

fn get_stream_cache() -> &'static Mutex<HashMap<String, (String, f64, Instant)>> {
    STREAM_URL_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get_cached_stream_entry(video_id: &str) -> Option<(String, f64)> {
    let cache = get_stream_cache().lock().ok()?;
    if let Some((url, avail_at, ts)) = cache.get(video_id) {
        if ts.elapsed() < Duration::from_secs(17000) {
            return Some((url.clone(), *avail_at));
        }
    }
    None
}

fn invalidate_cached_stream(video_id: &str) {
    if let Ok(mut cache) = get_stream_cache().lock() {
        cache.remove(video_id);
    }
}

fn resolve_with_ytdlp(track: &TrackItem) -> Result<String, String> {
    let target = if track.id.starts_with("http") {
        track.id.clone()
    } else {
        format!("https://music.youtube.com/watch?v={}", track.id)
    };
    let out = Command::new("yt-dlp")
        .env("PATH", augmented_path_env())
        .args(["-f", "bestaudio", "-g", "--no-playlist", &target])
        .output()
        .map_err(|e| format!("yt-dlp error: {}", e))?;
    if out.status.success() {
        let url = String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        if url.starts_with("http") {
            return Ok(url);
        }
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(format!(
        "Stream resolve failed: {}",
        err.lines().last().unwrap_or("unknown error")
    ))
}

fn resolve_track_stream(track: &TrackItem, wait_for_available: bool) -> Result<String, String> {
    if track.id.starts_with('/')
        || track.id.starts_with("http://")
        || track.id.starts_with("https://")
    {
        return Ok(track.id.clone());
    }

    if let Some((cached_url, avail_at)) = get_cached_stream_entry(&track.id) {
        if wait_for_available {
            let wait_secs = (avail_at - now_unix_secs()).max(0.0);
            if wait_secs > 0.0 {
                std::thread::sleep(Duration::from_secs_f64(wait_secs));
            }
        }
        return Ok(cached_url);
    }

    if let Some(python) = find_ytmusicapi_python() {
        let auth_path = find_ytm_auth_file().unwrap_or_default();
        let wait_flag = if wait_for_available { "1" } else { "0" };
        if let Ok(output) = Command::new(&python)
            .env("PATH", augmented_path_env())
            .args([
                "-c",
                YTM_BRIDGE_PY,
                "resolve",
                &auth_path,
                &track.id,
                &track.title,
                &track.uploader,
                wait_flag,
            ])
            .output()
        {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                for line in stdout.lines().rev() {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(line) {
                        let url = val
                            .get("url")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let avail_at = val
                            .get("available_at")
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0);
                        if url.starts_with("http") {
                            if let Ok(mut cache) = get_stream_cache().lock() {
                                cache.insert(
                                    track.id.clone(),
                                    (url.clone(), avail_at, Instant::now()),
                                );
                            }
                            return Ok(url);
                        }
                    }
                }
            }
        }
    }

    let url = resolve_with_ytdlp(track)?;
    if let Ok(mut cache) = get_stream_cache().lock() {
        cache.insert(track.id.clone(), (url.clone(), 0.0, Instant::now()));
    }
    Ok(url)
}

fn prefetch_upcoming_streams(tracks: Vec<TrackItem>) {
    std::thread::spawn(move || {
        for track in tracks {
            if get_cached_stream_entry(&track.id).is_some() {
                continue;
            }
            let _ = resolve_track_stream(&track, false);
        }
    });
}

fn fetch_user_playlists() -> Result<(String, Vec<PlaylistItem>), String> {
    let python = find_ytmusicapi_python()
        .ok_or_else(|| "Python with ytmusicapi not found (is ytm-player installed?)".to_string())?;
    let auth_path = find_ytm_auth_file().ok_or_else(|| {
        "No auth.json found in ~/.config/ytm-player/ (run 'ytm setup')".to_string()
    })?;

    let output = Command::new(&python)
        .env("PATH", augmented_path_env())
        .args(["-c", YTM_BRIDGE_PY, "playlists", &auth_path])
        .output()
        .map_err(|e| format!("Failed to run ytmusicapi: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .unwrap_or("ytmusicapi playlist fetch failed")
            .to_string();
        return Err(msg);
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut playlists = Vec::new();
    for line in stdout.lines() {
        if let Ok(mut pl) = serde_json::from_str::<PlaylistItem>(line) {
            pl.thumb_url = fallback_playlist_thumb(&pl.url, &pl.thumb_url);
            playlists.push(pl);
        }
    }

    if playlists.is_empty() {
        return Err("ytmusicapi returned no playlists.".to_string());
    }
    Ok((auth_path, playlists))
}

fn rate_song_ytm(auth_path_opt: Option<&str>, video_id: &str, like: bool) -> Result<(), String> {
    let python =
        find_ytmusicapi_python().ok_or_else(|| "Python with ytmusicapi not found".to_string())?;
    let auth_path = auth_path_opt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(find_ytm_auth_file)
        .ok_or_else(|| "No YTM auth.json found".to_string())?;
    let rating = if like { "LIKE" } else { "INDIFFERENT" };

    let output = Command::new(&python)
        .env("PATH", augmented_path_env())
        .args(["-c", YTM_BRIDGE_PY, "rate", &auth_path, video_id, rating])
        .output()
        .map_err(|e| format!("Failed to run rate_song: {}", e))?;

    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(stderr
        .lines()
        .rfind(|l| !l.trim().is_empty())
        .unwrap_or("ytmusicapi rate_song failed")
        .to_string())
}

// =============================================================================
// SHUFFLE & STRATIFIED MERGE
// =============================================================================

fn random_usize() -> usize {
    let mut buf = [0u8; 4];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut buf);
    }
    u32::from_le_bytes(buf) as usize
}

pub fn shuffle_tracks(tracks: &mut [TrackItem]) {
    let len = tracks.len();
    if len <= 1 {
        return;
    }
    let mut rand_bytes = vec![0u8; len * 4];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut rand_bytes);
    }
    for i in (1..len).rev() {
        let b = i * 4;
        let rnd = u32::from_le_bytes([
            rand_bytes[b],
            rand_bytes[b + 1],
            rand_bytes[b + 2],
            rand_bytes[b + 3],
        ]) as usize;
        tracks.swap(i, rnd % (i + 1));
    }
}

/// Stratified even-spread merge: keeps incoming tracks evenly distributed across
/// existing upcoming queue items with slight organic jitter (no clumps or huge gaps).
pub fn stratified_shuffle_merge(
    existing: Vec<TrackItem>,
    incoming: Vec<TrackItem>,
) -> Vec<TrackItem> {
    let e_len = existing.len();
    let n_len = incoming.len();
    if e_len == 0 {
        return incoming;
    }
    if n_len == 0 {
        return existing;
    }
    let jitter = || -> f64 { ((random_usize() % 1001) as f64 / 1000.0 - 0.5) * 0.40 };
    let mut keyed: Vec<(f64, TrackItem)> = Vec::with_capacity(e_len + n_len);
    for (j, t) in existing.into_iter().enumerate() {
        let pos = (j as f64 + 0.5 + jitter()) / (e_len as f64);
        keyed.push((pos, t));
    }
    for (i, t) in incoming.into_iter().enumerate() {
        let pos = (i as f64 + 0.5 + jitter()) / (n_len as f64);
        keyed.push((pos, t));
    }
    keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
    keyed.into_iter().map(|(_, t)| t).collect()
}

// =============================================================================
// BOUNDED RAM THUMBNAIL CACHE (36x36 RGBA -> CachedBgImage)
// =============================================================================

#[derive(Default)]
pub struct ThumbRamCache {
    map: HashMap<String, Arc<CachedBgImage>>,
    order: VecDeque<String>,
    cap: usize,
}

impl ThumbRamCache {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            cap: cap.max(1),
        }
    }

    pub fn get(&self, key: &str) -> Option<&Arc<CachedBgImage>> {
        self.map.get(key)
    }

    pub fn insert(&mut self, key: String, img: Arc<CachedBgImage>) {
        if !self.map.contains_key(&key) {
            while self.map.len() >= self.cap {
                if let Some(old_key) = self.order.pop_front() {
                    self.map.remove(&old_key);
                } else {
                    break;
                }
            }
            self.order.push_back(key.clone());
        }
        self.map.insert(key, img);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }
}

const THUMB_DECODE_PX: u32 = 64;
static THUMB_TMP_SEQ: AtomicU64 = AtomicU64::new(1);
static ACTIVE_DOWNLOADS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static URL_TO_PIXEL_HASH: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

#[derive(Clone, Debug, PartialEq, Eq)]
struct ThumbFetchRequest {
    key: String,
    candidates: Vec<String>,
}

#[derive(Debug)]
struct ThumbFetchScheduler {
    max_concurrent: usize,
    retry_cooldown: Duration,
    in_flight: HashSet<String>,
    recent_failures: HashMap<String, Instant>,
    last_visible_keys: HashSet<String>,
}

impl ThumbFetchScheduler {
    fn new(max_concurrent: usize, retry_cooldown: Duration) -> Self {
        Self {
            max_concurrent: max_concurrent.max(1),
            retry_cooldown,
            in_flight: HashSet::new(),
            recent_failures: HashMap::new(),
            last_visible_keys: HashSet::new(),
        }
    }

    fn has_capacity(&self) -> bool {
        self.in_flight.len() < self.max_concurrent
    }

    fn reset_failures(&mut self) {
        self.recent_failures.clear();
    }

    fn plan_batch(
        &mut self,
        desired: &[ThumbFetchRequest],
        cache: &ThumbRamCache,
        now: Instant,
    ) -> Vec<ThumbFetchRequest> {
        let mut current_visible = HashSet::with_capacity(desired.len());
        for req in desired {
            if !req.key.is_empty() {
                current_visible.insert(req.key.clone());
            }
        }
        // Rows scrolled out of view and revisited later should retry immediately.
        for key in &current_visible {
            if !self.last_visible_keys.contains(key) {
                self.recent_failures.remove(key);
            }
        }
        self.last_visible_keys = current_visible;

        let cooldown = self.retry_cooldown;
        self.recent_failures
            .retain(|_, failed_at| now.saturating_duration_since(*failed_at) < cooldown);

        let mut batch = Vec::new();
        for req in desired {
            if self.in_flight.len() >= self.max_concurrent {
                break;
            }
            if req.key.is_empty()
                || req.candidates.is_empty()
                || cache.get(&req.key).is_some()
                || self.in_flight.contains(&req.key)
                || self.recent_failures.contains_key(&req.key)
            {
                continue;
            }
            self.in_flight.insert(req.key.clone());
            batch.push(req.clone());
        }
        batch
    }

    fn on_finished(&mut self, key: &str, succeeded: bool, now: Instant) {
        self.in_flight.remove(key);
        if succeeded {
            self.recent_failures.remove(key);
            return;
        }
        if self.recent_failures.len() >= MAX_RECENT_THUMB_FAILURES {
            let cooldown = self.retry_cooldown;
            self.recent_failures
                .retain(|_, failed_at| now.saturating_duration_since(*failed_at) < cooldown);
            if self.recent_failures.len() >= MAX_RECENT_THUMB_FAILURES {
                self.recent_failures.clear();
            }
        }
        self.recent_failures.insert(key.to_string(), now);
    }
}

struct ActiveDownloadGuard {
    url: String,
    active_map: &'static Mutex<HashSet<String>>,
}

impl Drop for ActiveDownloadGuard {
    fn drop(&mut self) {
        if let Ok(mut lock) = self.active_map.lock() {
            lock.remove(&self.url);
        }
    }
}

fn has_supported_image_magic(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    // JPEG (FF D8), PNG (89 50 4E 47), WebP (RIFF....WEBP), GIF (GIF8), BMP (BM)
    (bytes[0] == 0xFF && bytes[1] == 0xD8)
        || bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || (&bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
        || bytes.starts_with(b"GIF8")
        || bytes.starts_with(b"BM")
}

fn validate_rgba_thumb(width: u32, height: u32, bytes: &[u8]) -> bool {
    width > 0
        && height > 0
        && (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            == Some(bytes.len())
}

fn hash_key(s: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{:016x}", hash)
}

fn hash_key_bytes(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{:016x}", hash)
}

fn run_ffmpeg_rgba(path: &Path, extra_args: &[&str]) -> Option<Vec<u8>> {
    if !bin_exists("ffmpeg") || !path.is_file() {
        return None;
    }
    let vf = format!(
        "scale={s}:{s}:force_original_aspect_ratio=increase:flags=lanczos,crop={s}:{s}:(iw-{s})/2:(ih-{s})/2,setsar=1,format=rgba",
        s = THUMB_DECODE_PX
    );
    let path_str = path.to_string_lossy();
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-i", &path_str]);
    cmd.args(extra_args);
    cmd.args([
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
    .stderr(Stdio::null());
    let out = cmd.output().ok()?;
    if out.status.success() && validate_rgba_thumb(THUMB_DECODE_PX, THUMB_DECODE_PX, &out.stdout) {
        Some(out.stdout)
    } else {
        None
    }
}

fn decode_thumb_rgba(path: &Path) -> Option<Vec<u8>> {
    if !path.is_file() {
        return None;
    }
    let mut header = [0u8; 16];
    let n = fs::File::open(path).ok()?.read(&mut header).ok()?;
    if !has_supported_image_magic(&header[..n]) {
        return None;
    }
    run_ffmpeg_rgba(path, &[])
}

fn find_local_cover_art(audio_path: &Path) -> Option<PathBuf> {
    let dir = audio_path.parent()?;
    for stem in ["cover", "folder", "album", "front"] {
        for ext in ["jpg", "jpeg", "png", "webp"] {
            let cand = dir.join(format!("{}.{}", stem, ext));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn decode_local_media_art_rgba(path: &Path) -> Option<Vec<u8>> {
    if !path.is_file() {
        return None;
    }
    if let Some(rgba) = decode_thumb_rgba(path) {
        return Some(rgba);
    }
    if let Some(cover) = find_local_cover_art(path) {
        if let Some(rgba) = decode_thumb_rgba(&cover) {
            return Some(rgba);
        }
    }
    run_ffmpeg_rgba(path, &["-an", "-map", "0:v:0"])
}

fn url_disk_cache_path(cache_hash: &str) -> PathBuf {
    PathBuf::from(THUMB_RAM_DIR).join(format!("u_{}.img", cache_hash))
}

fn record_url_pixel_hash(url: &str, pixel_hash: &str) {
    let url_map = URL_TO_PIXEL_HASH.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut map) = url_map.lock() {
        if map.len() >= MAX_URL_HASH_ENTRIES {
            map.clear();
        }
        map.insert(url.to_string(), pixel_hash.to_string());
    }
}

fn fetch_and_decode_thumb(url: &str) -> Option<(String, Arc<CachedBgImage>)> {
    if url.is_empty() || !bin_exists("ffmpeg") {
        return None;
    }
    if url.starts_with('/') || url.starts_with("file://") {
        let local_str = url.strip_prefix("file://").unwrap_or(url);
        let rgba = decode_local_media_art_rgba(Path::new(local_str))?;
        let ph = hash_key_bytes(&rgba);
        return Some((ph, make_cached_bg_image(THUMB_DECODE_PX, THUMB_DECODE_PX, rgba)));
    }
    if !bin_exists("curl") {
        return None;
    }

    let _ = fs::create_dir_all(THUMB_RAM_DIR);
    let url_map = URL_TO_PIXEL_HASH.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(ph) = url_map.lock().ok().and_then(|g| g.get(url).cloned()) {
        let final_file = PathBuf::from(THUMB_RAM_DIR).join(format!("{}.jpg", ph));
        if let Some(rgba) = decode_thumb_rgba(&final_file) {
            return Some((ph, make_cached_bg_image(THUMB_DECODE_PX, THUMB_DECODE_PX, rgba)));
        }
        let _ = fs::remove_file(&final_file);
        if let Ok(mut g) = url_map.lock() {
            g.remove(url);
        }
    }

    let cache_hash = hash_key(url);
    let url_disk_file = url_disk_cache_path(&cache_hash);
    if url_disk_file.is_file() {
        if let Some(rgba) = decode_thumb_rgba(&url_disk_file) {
            let ph = hash_key_bytes(&rgba);
            record_url_pixel_hash(url, &ph);
            return Some((ph, make_cached_bg_image(THUMB_DECODE_PX, THUMB_DECODE_PX, rgba)));
        }
        let _ = fs::remove_file(&url_disk_file);
    }

    let active_map = ACTIVE_DOWNLOADS.get_or_init(|| Mutex::new(HashSet::new()));
    let needs_download = active_map
        .lock()
        .map(|mut lock| lock.insert(url.to_string()))
        .unwrap_or(false);

    if !needs_download {
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(80));
            let still_active = active_map
                .lock()
                .map(|g| g.contains(url))
                .unwrap_or(false);
            if !still_active || url_map.lock().ok().is_some_and(|g| g.contains_key(url)) {
                break;
            }
        }
        if let Some(ph) = url_map.lock().ok().and_then(|g| g.get(url).cloned()) {
            let final_file = PathBuf::from(THUMB_RAM_DIR).join(format!("{}.jpg", ph));
            if let Some(rgba) = decode_thumb_rgba(&final_file) {
                return Some((ph, make_cached_bg_image(THUMB_DECODE_PX, THUMB_DECODE_PX, rgba)));
            }
        }
        return None;
    }

    let _guard = ActiveDownloadGuard {
        url: url.to_string(),
        active_map,
    };

    let seq = THUMB_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = PathBuf::from(THUMB_RAM_DIR).join(format!(
        "{}.{}.{}.tmp",
        cache_hash,
        std::process::id(),
        seq
    ));

    let status = Command::new("curl")
        .args([
            "-fsSL",
            "--connect-timeout",
            "3",
            "--max-time",
            "8",
            "-H",
            "Accept: image/jpeg, image/png, image/webp, image/*;q=0.8",
            "-o",
        ])
        .arg(&tmp_path)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if !status.map(|s| s.success()).unwrap_or(false) {
        let _ = fs::remove_file(&tmp_path);
        return None;
    }

    if let Some(rgba) = decode_thumb_rgba(&tmp_path) {
        let pixel_hash = hash_key_bytes(&rgba);
        let final_file = PathBuf::from(THUMB_RAM_DIR).join(format!("{}.jpg", pixel_hash));
        if !final_file.exists() {
            let _ = fs::rename(&tmp_path, &final_file);
        } else {
            let _ = fs::remove_file(&tmp_path);
        }
        if !url_disk_file.exists() && final_file.exists() {
            let _ = fs::hard_link(&final_file, &url_disk_file);
        }
        record_url_pixel_hash(url, &pixel_hash);
        Some((pixel_hash, make_cached_bg_image(THUMB_DECODE_PX, THUMB_DECODE_PX, rgba)))
    } else {
        let _ = fs::remove_file(&tmp_path);
        None
    }
}

fn fetch_and_decode_thumb_candidates(candidates: &[String]) -> Option<(String, Arc<CachedBgImage>)> {
    for url in candidates {
        if let Some(res) = fetch_and_decode_thumb(url) {
            return Some(res);
        }
    }
    None
}

// =============================================================================
// OMNIBAR SEARCH INDEX (`m ` / `m:`)
// =============================================================================

#[derive(Clone, Debug)]
enum OmnibarAction {
    PlaySong(TrackItem),
    OpenAndPlayPlaylist(PlaylistItem),
}

#[derive(Clone, Debug, Default)]
pub struct MusicSearchIndex {
    stats: MusicStatsData,
    playlists: Vec<PlaylistItem>,
    top100_tracks: Vec<TrackItem>,
    cached_tracks: HashMap<String, (TrackItem, String)>,
}

static MUSIC_SEARCH_INDEX: OnceLock<Mutex<MusicSearchIndex>> = OnceLock::new();
static PENDING_OMNIBAR_ACTION: OnceLock<Mutex<Option<OmnibarAction>>> = OnceLock::new();

fn pending_omnibar_slot() -> &'static Mutex<Option<OmnibarAction>> {
    PENDING_OMNIBAR_ACTION.get_or_init(|| Mutex::new(None))
}

fn sync_search_index_stats(stats: &MusicStatsData) {
    if let Some(mtx) = MUSIC_SEARCH_INDEX.get() {
        if let Ok(mut idx) = mtx.lock() {
            idx.stats = stats.clone();
        }
    }
}

fn sync_search_index_playlists(playlists: &[PlaylistItem]) {
    if let Some(mtx) = MUSIC_SEARCH_INDEX.get() {
        if let Ok(mut idx) = mtx.lock() {
            let mut merged = with_local_top100_pinned(playlists.to_vec());
            let mut seen: HashSet<String> = merged.iter().map(|p| p.url.clone()).collect();
            for (_, pl) in idx.stats.playlist_plays.values() {
                if seen.insert(pl.url.clone()) {
                    merged.push(pl.clone());
                }
            }
            idx.playlists = merged;
        }
    }
}

fn sync_search_index_tracks(playlist_url: &str, tracks: &[TrackItem]) {
    if let Some(mtx) = MUSIC_SEARCH_INDEX.get() {
        if let Ok(mut idx) = mtx.lock() {
            let source_title = idx
                .playlists
                .iter()
                .find(|p| p.url == playlist_url)
                .map(|p| p.title.clone())
                .or_else(|| {
                    idx.stats
                        .playlist_plays
                        .get(playlist_url)
                        .map(|(_, p)| p.title.clone())
                })
                .unwrap_or_else(|| "Cached Playlist".to_string());
            for t in tracks {
                if t.kind == MediaKind::Song && !t.id.is_empty() {
                    idx.cached_tracks
                        .entry(t.id.clone())
                        .or_insert_with(|| (t.clone(), source_title.clone()));
                }
            }
        }
    }
}

fn sync_search_index_top100(tracks: &[TrackItem]) {
    if let Some(mtx) = MUSIC_SEARCH_INDEX.get() {
        if let Ok(mut idx) = mtx.lock() {
            idx.top100_tracks = tracks.to_vec();
            let top_pl = local_top100_playlist_item();
            if let Some(existing) = idx.playlists.iter_mut().find(|p| p.url == LOCAL_TOP100_URL) {
                *existing = top_pl;
            } else {
                idx.playlists.insert(0, top_pl);
            }
            for t in tracks {
                if !t.id.is_empty() {
                    idx.cached_tracks
                        .entry(t.id.clone())
                        .or_insert_with(|| (t.clone(), LOCAL_TOP100_TITLE.to_string()));
                }
            }
        }
    }
}

fn build_music_search_index_from_disk() -> MusicSearchIndex {
    let stats = MusicStatsData::load();
    let top100_tracks = load_local_top100();
    let mut playlists = with_local_top100_pinned(load_cached_playlists_meta());
    let mut seen_urls: HashSet<String> = playlists.iter().map(|p| p.url.clone()).collect();
    for (_, pl) in stats.playlist_plays.values() {
        if seen_urls.insert(pl.url.clone()) {
            playlists.push(pl.clone());
        }
    }

    let mut cached_tracks = HashMap::new();
    for t in &top100_tracks {
        if !t.id.is_empty() {
            cached_tracks
                .entry(t.id.clone())
                .or_insert_with(|| (t.clone(), LOCAL_TOP100_TITLE.to_string()));
        }
    }
    for pl in &playlists {
        if pl.url == LOCAL_TOP100_URL {
            continue;
        }
        if let Some(tracks) = load_cached_tracks(&pl.url) {
            for t in tracks {
                if t.kind == MediaKind::Song && !t.id.is_empty() {
                    cached_tracks
                        .entry(t.id.clone())
                        .or_insert_with(|| (t, pl.title.clone()));
                }
            }
        }
    }

    MusicSearchIndex {
        stats,
        playlists,
        top100_tracks,
        cached_tracks,
    }
}

pub fn query_music_search_index(index: &MusicSearchIndex, raw_query: &str) -> Vec<SearchResult> {
    let q = raw_query.trim().to_lowercase();
    let mut results = Vec::new();

    if q.is_empty() {
        let mut played_pls: Vec<(u32, &PlaylistItem)> = index
            .playlists
            .iter()
            .map(|pl| {
                let plays = index
                    .stats
                    .playlist_plays
                    .get(&pl.url)
                    .map(|(c, _)| *c)
                    .unwrap_or(0);
                (plays, pl)
            })
            .collect();
        played_pls.sort_by(|a, b| {
            let a_local = a.1.url == LOCAL_TOP100_URL;
            let b_local = b.1.url == LOCAL_TOP100_URL;
            b_local.cmp(&a_local).then_with(|| b.0.cmp(&a.0))
        });

        for (i, (plays, pl)) in played_pls.into_iter().take(4).enumerate() {
            let sub = if pl.url == LOCAL_TOP100_URL {
                format!("Local Playlist - {} tracks", index.top100_tracks.len())
            } else if plays > 0 {
                format!("Playlist - {} plays", plays)
            } else if pl.is_album {
                "Cached Album".to_string()
            } else {
                "Cached Playlist".to_string()
            };
            results.push(
                SearchResult::new(pl.title.clone(), format!("playlist:{}", pl.url))
                    .subtitle(sub)
                    .icon("󰝚")
                    .score(920 - (i as i32 * 10)),
            );
        }

        let mut seen_songs = HashSet::new();
        for (i, (plays, track)) in index.stats.top_songs(4).into_iter().enumerate() {
            if seen_songs.insert(track.id.clone()) {
                results.push(
                    SearchResult::new(track.title.clone(), format!("song:{}", track.id))
                        .subtitle(format!("{} - {} plays", track.uploader, plays))
                        .icon("󰝚")
                        .score(850 - (i as i32 * 10)),
                );
            }
        }
        for (i, track) in index.top100_tracks.iter().take(4).enumerate() {
            if seen_songs.insert(track.id.clone()) {
                results.push(
                    SearchResult::new(track.title.clone(), format!("song:{}", track.id))
                        .subtitle(format!("{} - {}", track.uploader, LOCAL_TOP100_TITLE))
                        .icon("󰝚")
                        .score(800 - (i as i32 * 10)),
                );
            }
        }
        results.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
        results.truncate(8);
        return results;
    }

    for pl in &index.playlists {
        let title_lower = pl.title.to_lowercase();
        let base_score = if title_lower == q {
            1100
        } else if title_lower.starts_with(&q) {
            950
        } else if title_lower.contains(&q) {
            750
        } else {
            continue;
        };
        let plays = index
            .stats
            .playlist_plays
            .get(&pl.url)
            .map(|(c, _)| *c)
            .unwrap_or(0);
        let bonus = if pl.url == LOCAL_TOP100_URL { 20 } else { 0 } + plays.min(50) as i32;
        let sub = if pl.url == LOCAL_TOP100_URL {
            format!("Local Playlist - {} tracks", index.top100_tracks.len())
        } else if plays > 0 {
            format!("Playlist - {} plays", plays)
        } else if pl.is_album {
            "Cached Album".to_string()
        } else {
            "Cached Playlist".to_string()
        };
        results.push(
            SearchResult::new(pl.title.clone(), format!("playlist:{}", pl.url))
                .subtitle(sub)
                .icon("󰝚")
                .score(base_score + bonus),
        );
    }

    let top100_ids: HashSet<&str> = index.top100_tracks.iter().map(|t| t.id.as_str()).collect();
    let mut song_candidates: HashMap<&str, (&TrackItem, u32, &str)> = HashMap::new();
    for (id, (track, src)) in &index.cached_tracks {
        song_candidates.insert(id.as_str(), (track, 0, src.as_str()));
    }
    for track in &index.top100_tracks {
        song_candidates.insert(track.id.as_str(), (track, 0, LOCAL_TOP100_TITLE));
    }
    for (id, (plays, track)) in &index.stats.song_plays {
        let src = song_candidates
            .get(id.as_str())
            .map(|(_, _, s)| *s)
            .unwrap_or("Top Song");
        song_candidates.insert(id.as_str(), (track, *plays, src));
    }

    for (id, (track, plays, src)) in song_candidates {
        let title_lower = track.title.to_lowercase();
        let uploader_lower = track.uploader.to_lowercase();
        let base_score = if title_lower == q {
            1050
        } else if title_lower.starts_with(&q) {
            900
        } else if title_lower.contains(&q) {
            720
        } else if uploader_lower == q {
            800
        } else if uploader_lower.starts_with(&q) {
            700
        } else if uploader_lower.contains(&q) {
            580
        } else {
            continue;
        };
        let bonus = (plays.saturating_mul(2)).min(60) as i32
            + if top100_ids.contains(id) { 15 } else { 0 };
        let sub = if plays > 0 {
            format!("{} - {} plays", track.uploader, plays)
        } else {
            format!("{} - {}", track.uploader, src)
        };
        results.push(
            SearchResult::new(track.title.clone(), format!("song:{}", track.id))
                .subtitle(sub)
                .icon("󰝚")
                .score(base_score + bonus),
        );
    }

    results.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
    results.truncate(8);
    results
}

fn resolve_omnibar_action(action_id: &str) -> Option<OmnibarAction> {
    let mtx = MUSIC_SEARCH_INDEX.get_or_init(|| Mutex::new(build_music_search_index_from_disk()));
    let index = mtx.lock().ok()?;
    if let Some(pl_url) = action_id.strip_prefix("playlist:") {
        index
            .playlists
            .iter()
            .find(|p| p.url == pl_url)
            .cloned()
            .or_else(|| {
                index
                    .stats
                    .playlist_plays
                    .get(pl_url)
                    .map(|(_, p)| p.clone())
            })
            .map(OmnibarAction::OpenAndPlayPlaylist)
    } else if let Some(song_id) = action_id.strip_prefix("song:") {
        index
            .stats
            .song_plays
            .get(song_id)
            .map(|(_, t)| t.clone())
            .or_else(|| {
                index
                    .top100_tracks
                    .iter()
                    .find(|t| t.id == song_id)
                    .cloned()
            })
            .or_else(|| index.cached_tracks.get(song_id).map(|(t, _)| t.clone()))
            .map(OmnibarAction::PlaySong)
    } else {
        None
    }
}

pub fn register_search(registry: &SearchRegistry) {
    registry.register(
        SearchProvider::new(
            "music",
            "Music",
            ["m", "m:"],
            |query| {
                let Some(mtx) = MUSIC_SEARCH_INDEX.get() else {
                    return Vec::new();
                };
                let Ok(index) = mtx.try_lock() else {
                    return Vec::new();
                };
                query_music_search_index(&index, query)
            },
            |action_id| {
                if let Some(action) = resolve_omnibar_action(action_id) {
                    if let Ok(mut slot) = pending_omnibar_slot().lock() {
                        *slot = Some(action);
                    }
                }
            },
        )
        .global(false),
    );

    std::thread::spawn(|| {
        let _ = MUSIC_SEARCH_INDEX.get_or_init(|| Mutex::new(build_music_search_index_from_disk()));
    });
}

// =============================================================================
// MPRIS EVENT BRIDGE (0 Hz EVENT-DRIVEN)
// =============================================================================

static MPRIS_SENDER: OnceLock<Mutex<Option<iced::futures::channel::mpsc::UnboundedSender<MediaControlEvent>>>> =
    OnceLock::new();

fn mpris_sender_slot(
) -> &'static Mutex<Option<iced::futures::channel::mpsc::UnboundedSender<MediaControlEvent>>> {
    MPRIS_SENDER.get_or_init(|| Mutex::new(None))
}

fn mpris_event_stream() -> impl iced::futures::Stream<Item = MusicMsg> {
    stream::channel(
        16,
        |mut output: iced::futures::channel::mpsc::Sender<MusicMsg>| async move {
            let (tx, mut rx) =
                iced::futures::channel::mpsc::unbounded::<MediaControlEvent>();
            if let Ok(mut guard) = mpris_sender_slot().lock() {
                *guard = Some(tx);
            }
            use iced::futures::StreamExt;
            while let Some(ev) = rx.next().await {
                if output.send(MusicMsg::MprisEvent(ev)).await.is_err() {
                    break;
                }
            }
        },
    )
}

// =============================================================================
// YTM TRACK STREAMING & PLAYLIST QUEUEING
// =============================================================================

static ACTIVE_STREAM_GEN: AtomicU64 = AtomicU64::new(1);

fn run_ytmusic_tracks(
    auth_path: &str,
    mode: &str,
    target: &str,
    limit: u32,
    gen_id: u64,
    tx: &iced::futures::channel::mpsc::UnboundedSender<MusicMsg>,
) -> Result<usize, String> {
    let python =
        find_ytmusicapi_python().ok_or_else(|| "Python with ytmusicapi not found".to_string())?;

    let mut child = Command::new(&python)
        .env("PATH", augmented_path_env())
        .args([
            "-c",
            YTM_BRIDGE_PY,
            mode,
            auth_path,
            target,
            &limit.to_string(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ytmusicapi error: {}", e))?;

    let mut count = 0usize;
    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if ACTIVE_STREAM_GEN.load(Ordering::Relaxed) != gen_id {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(count);
            }
            if let Some(track) = parse_track_json_line(&line) {
                count += 1;
                let _ = tx.unbounded_send(MusicMsg::TrackStreamItem { gen_id, track });
            }
        }
    }

    let status = child
        .wait()
        .map_err(|e| format!("ytmusicapi wait error: {}", e))?;
    if !status.success() && count == 0 {
        let mut err_msg = String::from("ytmusicapi request failed");
        if let Some(mut stderr) = child.stderr.take() {
            let mut buf = String::new();
            let _ = stderr.read_to_string(&mut buf);
            if let Some(last) = buf.lines().rfind(|l| !l.trim().is_empty()) {
                err_msg = last.to_string();
            }
        }
        return Err(err_msg);
    }
    Ok(count)
}

fn stream_tracks_task(
    auth_path_opt: Option<String>,
    title: String,
    query_or_url: String,
    is_search: bool,
    search_limit: u32,
    gen_id: u64,
) -> Task<MusicMsg> {
    Task::stream(stream::channel(
        64,
        move |mut output: iced::futures::channel::mpsc::Sender<MusicMsg>| async move {
            let (tx, mut rx) = iced::futures::channel::mpsc::unbounded::<MusicMsg>();
            std::thread::spawn(move || {
                let _ = tx.unbounded_send(MusicMsg::TrackStreamStart {
                    gen_id,
                    title: title.clone(),
                });

                let auth_owned = auth_path_opt
                    .filter(|s| !s.is_empty())
                    .or_else(find_ytm_auth_file)
                    .unwrap_or_default();

                if is_search {
                    match run_ytmusic_tracks(
                        &auth_owned,
                        "search",
                        &query_or_url,
                        search_limit.max(1),
                        gen_id,
                        &tx,
                    ) {
                        Ok(_) => {
                            if ACTIVE_STREAM_GEN.load(Ordering::Relaxed) == gen_id {
                                let _ = tx.unbounded_send(MusicMsg::TrackStreamDone { gen_id });
                            }
                        }
                        Err(error) => {
                            if ACTIVE_STREAM_GEN.load(Ordering::Relaxed) == gen_id {
                                let _ = tx.unbounded_send(MusicMsg::TrackStreamError {
                                    gen_id,
                                    error,
                                });
                            }
                        }
                    }
                    return;
                }

                if query_or_url == LOCAL_TOP100_URL {
                    for track in load_local_top100() {
                        if ACTIVE_STREAM_GEN.load(Ordering::Relaxed) != gen_id {
                            return;
                        }
                        let _ = tx.unbounded_send(MusicMsg::TrackStreamItem { gen_id, track });
                    }
                    if ACTIVE_STREAM_GEN.load(Ordering::Relaxed) == gen_id {
                        let _ = tx.unbounded_send(MusicMsg::TrackStreamDone { gen_id });
                    }
                    return;
                }

                if let Some(mut cached_tracks) = load_cached_tracks(&query_or_url) {
                    let mut known_ids: HashSet<String> =
                        cached_tracks.iter().map(|t| t.id.clone()).collect();
                    for track in &cached_tracks {
                        if ACTIVE_STREAM_GEN.load(Ordering::Relaxed) != gen_id {
                            return;
                        }
                        let _ = tx.unbounded_send(MusicMsg::TrackStreamItem {
                            gen_id,
                            track: track.clone(),
                        });
                    }

                    let (delta_tx, mut delta_rx) =
                        iced::futures::channel::mpsc::unbounded::<MusicMsg>();
                    let _ = run_ytmusic_tracks(
                        &auth_owned,
                        "tracks",
                        &query_or_url,
                        25,
                        gen_id,
                        &delta_tx,
                    );
                    drop(delta_tx);

                    let mut new_tracks = Vec::new();
                    while let Ok(MusicMsg::TrackStreamItem { track, .. }) =
                        delta_rx.try_recv()
                    {
                        if known_ids.insert(track.id.clone()) {
                            let _ = tx.unbounded_send(MusicMsg::TrackStreamItem {
                                gen_id,
                                track: track.clone(),
                            });
                            new_tracks.push(track);
                        }
                    }
                    if !new_tracks.is_empty() {
                        new_tracks.append(&mut cached_tracks);
                        save_cached_tracks(&query_or_url, &new_tracks);
                    }
                    if ACTIVE_STREAM_GEN.load(Ordering::Relaxed) == gen_id {
                        let _ = tx.unbounded_send(MusicMsg::TrackStreamDone { gen_id });
                    }
                    return;
                }

                let (spy_tx, mut spy_rx) =
                    iced::futures::channel::mpsc::unbounded::<MusicMsg>();
                let res = run_ytmusic_tracks(&auth_owned, "tracks", &query_or_url, 0, gen_id, &spy_tx);
                drop(spy_tx);
                let mut collected = Vec::new();
                while let Ok(msg) = spy_rx.try_recv() {
                    if let MusicMsg::TrackStreamItem { ref track, .. } = msg {
                        collected.push(track.clone());
                    }
                    let _ = tx.unbounded_send(msg);
                }
                if !collected.is_empty() && ACTIVE_STREAM_GEN.load(Ordering::Relaxed) == gen_id {
                    save_cached_tracks(&query_or_url, &collected);
                }
                match res {
                    Ok(_) => {
                        if ACTIVE_STREAM_GEN.load(Ordering::Relaxed) == gen_id {
                            let _ = tx.unbounded_send(MusicMsg::TrackStreamDone { gen_id });
                        }
                    }
                    Err(error) => {
                        if ACTIVE_STREAM_GEN.load(Ordering::Relaxed) == gen_id {
                            let _ = tx.unbounded_send(MusicMsg::TrackStreamError { gen_id, error });
                        }
                    }
                }
            });

            use iced::futures::StreamExt;
            while let Some(msg) = rx.next().await {
                if output.send(msg).await.is_err() {
                    break;
                }
            }
        },
    ))
}

fn fetch_tracks_for_queue_sync(auth_opt: Option<&str>, url: &str) -> Vec<TrackItem> {
    if url == LOCAL_TOP100_URL {
        return load_local_top100();
    }
    if let Some(cached) = load_cached_tracks(url) {
        return cached;
    }
    let Some(python) = find_ytmusicapi_python() else {
        return Vec::new();
    };
    let auth = auth_opt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(find_ytm_auth_file)
        .unwrap_or_default();
    let Ok(out) = Command::new(&python)
        .env("PATH", augmented_path_env())
        .args(["-c", YTM_BRIDGE_PY, "tracks", &auth, url, "0"])
        .output()
    else {
        return Vec::new();
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let tracks: Vec<TrackItem> = stdout.lines().filter_map(parse_track_json_line).collect();
    if !tracks.is_empty() {
        save_cached_tracks(url, &tracks);
    }
    tracks
}

// =============================================================================
// UI ENUMS, STATE & MESSAGES
// =============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MusicView {
    Home,
    Playlists,
    Tracks,
    Queue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueSource {
    Manual,
    PlaylistSequential(u64),
    PlaylistShuffled(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaylistQueueMode {
    PlayNext,
    AppendEnd,
    ShuffleIn,
}

#[derive(Clone, Debug)]
enum ContextMenuKind {
    Playlist(PlaylistItem),
    Track {
        track: TrackItem,
        is_top100: bool,
        from_queue: bool,
    },
}

#[derive(Clone, Debug)]
pub enum MusicMsg {
    SwitchView(MusicView),
    BackFromTracks,
    BackFromQueue,
    ReloadPlaylists,
    PlaylistsLoaded(Result<(String, Vec<PlaylistItem>), String>),
    SearchChanged(String),
    SearchSubmit,
    OpenPlaylist(PlaylistItem),
    RefreshCurrentTracks,
    ShufflePlayTracks,
    OpenLimitEditor,
    LimitInputChanged(String),
    SaveLimitEditor,
    CancelLimitEditor,
    TrackStreamStart {
        gen_id: u64,
        title: String,
    },
    TrackStreamItem {
        gen_id: u64,
        track: TrackItem,
    },
    TrackStreamDone {
        gen_id: u64,
    },
    TrackStreamError {
        gen_id: u64,
        error: String,
    },
    ClickTrackRow(usize, bool),
    PlayTrackNow(TrackItem),
    PlayNextTrack(TrackItem),
    AddTrackToQueue(TrackItem),
    QueuePlaylist(String, PlaylistQueueMode),
    PlaylistQueued {
        mode: PlaylistQueueMode,
        tracks: Vec<TrackItem>,
    },
    AddToTop100(TrackItem),
    RemoveFromTop100(String),
    RemoveQueueAt(usize),
    ClearQueue,
    OpenPlaylistMenu(PlaylistItem),
    OpenTrackMenu {
        track: TrackItem,
        is_top100: bool,
        from_queue: bool,
    },
    CloseMenu,
    ToggleLikeCurrent,
    RateSongResult {
        track: TrackItem,
        liked: bool,
        result: Result<(), String>,
    },
    CopyCurrentTrackMeta,
    ResetCopyBadge(u64),
    StreamResolved {
        play_gen: u64,
        track: TrackItem,
        result: Result<String, String>,
    },
    TogglePause,
    StopPlayback,
    NextTrack,
    PrevTrack,
    ShuffleQueue,
    SeekTo(f64),
    VolumeChanged(f32),
    TickProgress,
    ProgressPolled {
        pos: Option<f64>,
        dur: Option<f64>,
        idle: bool,
    },
    ThumbLoaded {
        url: String,
        img: Option<Arc<CachedBgImage>>,
    },
    ListScrolled {
        view: MusicView,
        offset_y: f32,
        viewport_h: f32,
    },
    MprisEvent(MediaControlEvent),
    OpenYtmBrowser,
}

pub struct MusicTab {
    view: MusicView,
    prev_view: MusicView,
    playlists: Vec<PlaylistItem>,
    playlists_loading: bool,
    auth_error: Option<String>,
    active_auth_path: String,
    current_view_title: String,
    current_view_url: String,
    tracks: Vec<TrackItem>,
    queue: Vec<TrackItem>,
    queue_idx: usize,
    queue_source: QueueSource,
    search_input: String,
    last_search_query: String,
    search_limit: u32,
    editing_limit: bool,
    limit_input: String,
    is_stream_finished: bool,
    active_stream_gen: u64,
    autoplay_first_gen: Option<u64>,
    stats: MusicStatsData,
    liked_ids: HashSet<String>,
    rating_in_flight: HashSet<String>,
    current_track: Option<TrackItem>,
    is_paused: bool,
    is_resolving: bool,
    play_gen: u64,
    retry_count: u8,
    reported_load_failure: bool,
    mpris_duration_synced: bool,
    started_at: Instant,
    has_playback_started: bool,
    pos_secs: f64,
    dur_secs: f64,
    volume: f32,
    status_note: String,
    copied_feedback: bool,
    copy_gen: u64,
    mpv_child: Option<Child>,
    mpris: Option<MediaControls>,
    last_badge: Option<String>,
    context_menu: Option<ContextMenuKind>,
    thumb_cache: ThumbRamCache,
    thumb_scheduler: ThumbFetchScheduler,
    tracks_scroll_y: f32,
    tracks_viewport_h: f32,
    playlists_scroll_y: f32,
    playlists_viewport_h: f32,
    queue_scroll_y: f32,
    queue_viewport_h: f32,
    has_mpv: bool,
    has_ytdlp: bool,
}

impl MusicTab {
    pub fn new() -> Self {
        let _ = fs::write(APP_LOG_FILE, "");
        let stats = MusicStatsData::load();
        let playlists = with_local_top100_pinned(load_cached_playlists_meta());
        let liked_ids: HashSet<String> = load_cached_tracks(LIKED_MUSIC_URL)
            .unwrap_or_default()
            .into_iter()
            .map(|t| t.id)
            .collect();

        let mpris = MediaControls::new(PlatformConfig {
            dbus_name: "lily_iced_ymusic",
            display_name: "Lily YouTube Music",
            hwnd: None,
        })
        .ok()
        .and_then(|mut m| {
            let _ = m.attach(|ev: MediaControlEvent| {
                if let Ok(guard) = mpris_sender_slot().lock() {
                    if let Some(ref tx) = *guard {
                        let _ = tx.unbounded_send(ev);
                    }
                }
            });
            Some(m)
        });

        Self {
            view: MusicView::Home,
            prev_view: MusicView::Home,
            playlists,
            playlists_loading: false,
            auth_error: None,
            active_auth_path: find_ytm_auth_file().unwrap_or_default(),
            current_view_title: "PLAYLIST".to_string(),
            current_view_url: String::new(),
            tracks: Vec::new(),
            queue: Vec::new(),
            queue_idx: 0,
            queue_source: QueueSource::Manual,
            search_input: String::new(),
            last_search_query: String::new(),
            search_limit: 25,
            editing_limit: false,
            limit_input: "25".to_string(),
            is_stream_finished: true,
            active_stream_gen: 1,
            autoplay_first_gen: None,
            stats,
            liked_ids,
            rating_in_flight: HashSet::new(),
            current_track: None,
            is_paused: false,
            is_resolving: false,
            play_gen: 0,
            retry_count: 0,
            reported_load_failure: false,
            mpris_duration_synced: false,
            started_at: Instant::now(),
            has_playback_started: false,
            pos_secs: 0.0,
            dur_secs: 0.0,
            volume: 100.0,
            status_note: "Right-click any song".to_string(),
            copied_feedback: false,
            copy_gen: 0,
            mpv_child: None,
            mpris,
            last_badge: None,
            context_menu: None,
            thumb_cache: ThumbRamCache::with_capacity(MAX_CACHED_TEXTURES),
            thumb_scheduler: ThumbFetchScheduler::new(
                MAX_CONCURRENT_THUMB_JOBS,
                THUMB_RETRY_COOLDOWN,
            ),
            tracks_scroll_y: 0.0,
            tracks_viewport_h: DEFAULT_VIEWPORT_HEIGHT,
            playlists_scroll_y: 0.0,
            playlists_viewport_h: DEFAULT_VIEWPORT_HEIGHT,
            queue_scroll_y: 0.0,
            queue_viewport_h: DEFAULT_VIEWPORT_HEIGHT,
            has_mpv: bin_exists("mpv"),
            has_ytdlp: bin_exists("yt-dlp"),
        }
    }

    pub fn shutdown(&mut self) {
        if let Ok(mut stream) = UnixStream::connect(MPV_SOCKET) {
            let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
            let _ = stream.write_all(b"{\"command\": [\"quit\"]}\n");
        }
        if let Some(mut child) = self.mpv_child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_file(MPV_SOCKET);
    }

    #[allow(dead_code)]
    pub fn now_playing_summary(&self) -> String {
        if let Some(t) = &self.current_track {
            let state = if self.is_resolving {
                "Resolving"
            } else if self.is_paused {
                "Paused"
            } else {
                "Playing"
            };
            format!("{}: {}", state, t.title)
        } else {
            "Music: Idle".to_string()
        }
    }

    fn sync_badge(&mut self, ctx: &mut ModuleContext<'_>) {
        let next = self.current_track.as_ref().map(|_| {
            if self.is_paused {
                "⏸".to_string()
            } else {
                "󰝚".to_string()
            }
        });
        if next != self.last_badge {
            self.last_badge = next.clone();
            ctx.events.publish(CoreEvent::SidebarBadgeChanged {
                tab_id: "music".to_string(),
                badge: next,
            });
        }
    }

    fn ensure_mpv_daemon(&mut self) {
        let alive = if let Some(ref mut child) = self.mpv_child {
            matches!(child.try_wait(), Ok(None))
        } else {
            false
        };
        if alive && Path::new(MPV_SOCKET).exists() {
            return;
        }
        if let Ok(mut old_stream) = UnixStream::connect(MPV_SOCKET) {
            let _ = old_stream.set_write_timeout(Some(Duration::from_millis(50)));
            let _ = old_stream.write_all(b"{\"command\": [\"quit\"]}\n");
            std::thread::sleep(Duration::from_millis(40));
        }
        let _ = fs::remove_file(MPV_SOCKET);
        let mut cmd = Command::new("mpv");
        cmd.env("PATH", augmented_path_env())
            .args([
                "--idle=yes",
                "--no-video",
                "--no-ytdl",
                "--load-scripts=no",
                "--demuxer-lavf-o=rw_timeout=4000000",
                "--audio-buffer=0.2",
                &format!("--volume={}", self.volume as i32),
                &format!("--input-ipc-server={}", MPV_SOCKET),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        if let Ok(child) = cmd.spawn() {
            self.mpv_child = Some(child);
        } else {
            self.status_note = "󰀦 Failed to spawn mpv".to_string();
        }
    }

    fn trigger_prefetch(&self) {
        let mut upcoming = Vec::new();
        for offset in 1..=3 {
            if let Some(next_track) = self.queue.get(self.queue_idx + offset) {
                if next_track.kind == MediaKind::Song {
                    upcoming.push(next_track.clone());
                }
            }
        }
        if !upcoming.is_empty() {
            prefetch_upcoming_streams(upcoming);
        }
    }

    fn load_into_mpv(&mut self, track: &TrackItem, target: &str) {
        self.ensure_mpv_daemon();
        let load_cmd = serde_json::json!({
            "command": ["loadfile", target, "replace"]
        })
        .to_string()
            + "\n";
        let title_cmd = serde_json::json!({
            "command": ["set_property", "force-media-title", track.title]
        })
        .to_string()
            + "\n";
        let vol_cmd = serde_json::json!({
            "command": ["set_property", "volume", self.volume]
        })
        .to_string()
            + "\n";
        let unpause_cmd = b"{\"command\": [\"set_property\", \"pause\", false]}\n";

        let mut sent = false;
        for _ in 0..30 {
            if let Ok(mut stream) = UnixStream::connect(MPV_SOCKET) {
                let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
                let _ = stream.write_all(load_cmd.as_bytes());
                let _ = stream.write_all(title_cmd.as_bytes());
                let _ = stream.write_all(vol_cmd.as_bytes());
                let _ = stream.write_all(unpause_cmd);
                sent = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        self.is_resolving = false;
        if sent {
            self.is_paused = false;
            self.started_at = Instant::now();
            self.has_playback_started = false;
            self.reported_load_failure = false;
            self.status_note = track.uploader.clone();

            let clean_artist = track
                .uploader
                .strip_suffix(" - Topic")
                .unwrap_or(&track.uploader);
            let cover_url = if !track.thumb_url.is_empty() {
                track.thumb_url.clone()
            } else if track.id.len() == 11 {
                format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", track.id)
            } else {
                String::new()
            };

            if let Some(ref mut mpris) = self.mpris {
                let _ = mpris.set_metadata(MediaMetadata {
                    title: Some(&track.title),
                    artist: Some(clean_artist),
                    album: Some("YouTube Music"),
                    cover_url: (!cover_url.is_empty()).then_some(cover_url.as_str()),
                    duration: parse_mm_ss(&track.duration_str),
                });
                let _ = mpris.set_playback(MediaPlayback::Playing {
                    progress: Some(MediaPosition(Duration::ZERO)),
                });
            }
        } else {
            self.status_note = "󰀦 Could not connect to mpv IPC socket".to_string();
        }
    }

    fn start_track(&mut self, track: TrackItem, ctx: &mut ModuleContext<'_>) -> Task<MusicMsg> {
        self.ensure_mpv_daemon();
        let is_same = self
            .current_track
            .as_ref()
            .is_some_and(|c| c.id == track.id);
        if !is_same {
            self.retry_count = 0;
        }
        self.play_gen = self.play_gen.wrapping_add(1);
        let gen = self.play_gen;
        self.current_track = Some(track.clone());
        self.is_paused = false;
        self.has_playback_started = false;
        self.reported_load_failure = false;
        self.mpris_duration_synced = false;
        self.pos_secs = 0.0;
        self.dur_secs = 0.0;
        self.started_at = Instant::now();
        self.stats.record_song(track.clone());
        self.sync_badge(ctx);

        if track.id.starts_with('/')
            || track.id.starts_with("http://")
            || track.id.starts_with("https://")
        {
            let url = track.id.clone();
            self.load_into_mpv(&track, &url);
            self.trigger_prefetch();
            return Task::none();
        }

        if let Some((cached_url, avail_at)) = get_cached_stream_entry(&track.id) {
            if avail_at <= now_unix_secs() + 0.05 {
                self.load_into_mpv(&track, &cached_url);
                self.trigger_prefetch();
                return Task::none();
            }
        }

        send_mpv_command(serde_json::json!({ "command": ["stop"] }));
        self.is_resolving = true;
        self.status_note = format!("Resolving stream for {}...", track.title);
        let track_bg = track.clone();
        let resolve_task = spawn_blocking_task(move || {
            let result = resolve_track_stream(&track_bg, true);
            MusicMsg::StreamResolved {
                play_gen: gen,
                track: track_bg,
                result,
            }
        });
        self.trigger_prefetch();
        resolve_task
    }

    fn reload_playlists_task(&mut self) -> Task<MusicMsg> {
        self.playlists_loading = true;
        spawn_blocking_task(|| MusicMsg::PlaylistsLoaded(fetch_user_playlists()))
    }

    fn open_playlist_or_album(&mut self, pl: PlaylistItem) -> Task<MusicMsg> {
        self.prev_view = if self.view == MusicView::Queue {
            self.prev_view
        } else {
            self.view
        };
        self.stats.record_playlist(pl.clone());
        self.search_input.clear();
        self.editing_limit = false;
        self.current_view_url = pl.url.clone();
        self.current_view_title = pl.title.to_uppercase();
        self.view = MusicView::Tracks;
        self.tracks.clear();
        self.tracks_scroll_y = 0.0;
        self.is_stream_finished = false;
        self.thumb_scheduler.reset_failures();

        let new_gen = ACTIVE_STREAM_GEN.fetch_add(1, Ordering::Relaxed) + 1;
        self.active_stream_gen = new_gen;
        let auth = (!self.active_auth_path.is_empty()).then(|| self.active_auth_path.clone());
        let stream_task =
            stream_tracks_task(auth, pl.title, pl.url, false, self.search_limit, new_gen);
        Task::batch([
            stream_task,
            operation::scroll_to(
                tracks_list_id(),
                operation::AbsoluteOffset {
                    x: None,
                    y: Some(0.0),
                },
            ),
        ])
    }

    fn consume_pending_omnibar(&mut self, ctx: &mut ModuleContext<'_>) -> Task<MusicMsg> {
        let pending = pending_omnibar_slot()
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        let Some(action) = pending else {
            return Task::none();
        };
        self.execute_omnibar_action(action, ctx)
    }

    fn execute_omnibar_action(
        &mut self,
        action: OmnibarAction,
        ctx: &mut ModuleContext<'_>,
    ) -> Task<MusicMsg> {
        match action {
            OmnibarAction::PlaySong(track) => {
                self.autoplay_first_gen = None;
                if self.queue.is_empty() {
                    self.queue = vec![track.clone()];
                    self.queue_idx = 0;
                } else {
                    let insert_pos = (self.queue_idx + 1).min(self.queue.len());
                    self.queue.insert(insert_pos, track.clone());
                    self.queue_idx = insert_pos;
                }
                self.queue_source = QueueSource::Manual;
                self.start_track(track, ctx)
            }
            OmnibarAction::OpenAndPlayPlaylist(pl) => {
                let cached: Vec<TrackItem> = if pl.url == LOCAL_TOP100_URL {
                    load_local_top100()
                } else {
                    load_cached_tracks(&pl.url).unwrap_or_default()
                };
                let open_task = self.open_playlist_or_album(pl);
                let cur_gen = self.active_stream_gen;
                let songs: Vec<TrackItem> = cached
                    .into_iter()
                    .filter(|t| t.kind == MediaKind::Song)
                    .collect();
                if let Some(first) = songs.first().cloned() {
                    self.autoplay_first_gen = None;
                    self.queue = songs;
                    self.queue_idx = 0;
                    self.queue_source = QueueSource::PlaylistSequential(cur_gen);
                    let play_task = self.start_track(first, ctx);
                    Task::batch([open_task, play_task])
                } else {
                    self.autoplay_first_gen = Some(cur_gen);
                    open_task
                }
            }
        }
    }

    fn enqueue_visible_thumbs(&mut self) -> Task<MusicMsg> {
        let mut desired: Vec<ThumbFetchRequest> = Vec::new();
        match self.view {
            MusicView::Home => {
                let top_pls = self.stats.top_playlists(5);
                if top_pls.is_empty() {
                    for pl in self.playlists.iter().take(3) {
                        desired.push(ThumbFetchRequest {
                            key: effective_playlist_thumb(pl),
                            candidates: resolve_playlist_thumb_candidates(pl),
                        });
                    }
                } else {
                    for (_, pl) in top_pls {
                        desired.push(ThumbFetchRequest {
                            key: effective_playlist_thumb(&pl),
                            candidates: resolve_playlist_thumb_candidates(&pl),
                        });
                    }
                }
                for (_, tr) in self.stats.top_songs(12) {
                    desired.push(ThumbFetchRequest {
                        key: effective_track_thumb(&tr),
                        candidates: resolve_track_thumb_candidates(&tr),
                    });
                }
            }
            MusicView::Playlists => {
                let filtered = self.filtered_playlists();
                let indices = prioritized_window_indices(
                    filtered.len(),
                    self.playlists_scroll_y,
                    self.playlists_viewport_h,
                    PLAYLIST_ROW_PITCH,
                    THUMB_OVERSCAN_ROWS,
                );
                for idx in indices {
                    let pl = filtered[idx];
                    desired.push(ThumbFetchRequest {
                        key: effective_playlist_thumb(pl),
                        candidates: resolve_playlist_thumb_candidates(pl),
                    });
                }
            }
            MusicView::Tracks => {
                let filtered = self.filtered_tracks();
                let indices = prioritized_window_indices(
                    filtered.len(),
                    self.tracks_scroll_y,
                    self.tracks_viewport_h,
                    TRACK_ROW_PITCH,
                    THUMB_OVERSCAN_ROWS,
                );
                for idx in indices {
                    let tr = filtered[idx];
                    desired.push(ThumbFetchRequest {
                        key: effective_track_thumb(tr),
                        candidates: resolve_track_thumb_candidates(tr),
                    });
                }
            }
            MusicView::Queue => {
                let indices = prioritized_window_indices(
                    self.queue.len(),
                    self.queue_scroll_y,
                    self.queue_viewport_h,
                    TRACK_ROW_PITCH,
                    THUMB_OVERSCAN_ROWS,
                );
                for idx in indices {
                    let tr = &self.queue[idx];
                    desired.push(ThumbFetchRequest {
                        key: effective_track_thumb(tr),
                        candidates: resolve_track_thumb_candidates(tr),
                    });
                }
            }
        }

        let batch = self
            .thumb_scheduler
            .plan_batch(&desired, &self.thumb_cache, Instant::now());

        let mut tasks = Vec::with_capacity(batch.len());
        for req in batch {
            let key = req.key;
            let candidates = req.candidates;
            tasks.push(spawn_blocking_task(move || {
                let img = fetch_and_decode_thumb_candidates(&candidates).map(|(_, img)| img);
                MusicMsg::ThumbLoaded { url: key, img }
            }));
        }
        Task::batch(tasks)
    }

    fn filtered_playlists(&self) -> Vec<&PlaylistItem> {
        let q = self.search_input.trim().to_lowercase();
        self.playlists
            .iter()
            .filter(|pl| q.is_empty() || pl.title.to_lowercase().contains(&q))
            .collect()
    }

    fn filtered_tracks(&self) -> Vec<&TrackItem> {
        let q = self.search_input.trim().to_lowercase();
        let is_search = self.current_view_title.starts_with("SEARCH:");
        self.tracks
            .iter()
            .filter(|t| {
                is_search
                    || q.is_empty()
                    || t.title.to_lowercase().contains(&q)
                    || t.uploader.to_lowercase().contains(&q)
            })
            .collect()
    }
}

impl Default for MusicTab {
    fn default() -> Self {
        Self::new()
    }
}

impl TabModule for MusicTab {
    type Message = MusicMsg;

    fn meta(&self) -> TabMeta {
        TabMeta {
            id: "music",
            title: "Music",
            icon: "󰝚",
            lifecycle: ModuleLifecycle::Stateful,
            kind: ModuleKind::Tab,
            system_tab_title: None,
            has_detail_pane: false,
        }
    }

    fn shutdown(&mut self) {
        MusicTab::shutdown(self);
    }

    fn badge(&self) -> Option<String> {
        self.last_badge.clone()
    }

    fn primary_input_id(&self, _search_first: bool) -> Option<&'static str> {
        Some(MUSIC_SEARCH_INPUT_ID)
    }

    fn register_search(&self, registry: &SearchRegistry) {
        register_search(registry);
    }

    fn on_show(&mut self, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.has_mpv = bin_exists("mpv");
        self.has_ytdlp = bin_exists("yt-dlp");
        self.thumb_scheduler.reset_failures();
        let mut tasks = Vec::new();
        if self.playlists.len() <= 1 && !self.playlists_loading {
            tasks.push(self.reload_playlists_task());
        }
        tasks.push(self.consume_pending_omnibar(ctx));
        tasks.push(self.enqueue_visible_thumbs());
        Task::batch(tasks)
    }

    fn on_hide(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.context_menu = None;
        Task::none()
    }

    fn on_event(
        &mut self,
        event: &BusEvent,
        ctx: &mut ModuleContext<'_>,
    ) -> Task<Self::Message> {
        match event {
            BusEvent::Core(CoreEvent::DrawerToggled(false)) => {
                self.context_menu = None;
                Task::none()
            }
            BusEvent::Custom { topic, payload } if topic == "music:search_action" => {
                let action = pending_omnibar_slot()
                    .lock()
                    .ok()
                    .and_then(|mut slot| slot.take())
                    .or_else(|| resolve_omnibar_action(payload));
                if let Some(action) = action {
                    return self.execute_omnibar_action(action, ctx);
                }
                Task::none()
            }
            _ => Task::none(),
        }
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        match msg {
            MusicMsg::SwitchView(v) => {
                let switching_to_queue = v == MusicView::Queue && self.view != MusicView::Queue;
                if v == MusicView::Queue {
                    if self.view != MusicView::Queue {
                        self.prev_view = self.view;
                        self.view = MusicView::Queue;
                    } else {
                        self.view = self.prev_view;
                    }
                } else {
                    self.view = v;
                    if matches!(v, MusicView::Home | MusicView::Playlists) {
                        self.search_input.clear();
                    }
                }
                self.context_menu = None;
                self.thumb_scheduler.reset_failures();
                ctx.play_sound("button_click");
                if switching_to_queue && !self.queue.is_empty() {
                    let target_y = (self.queue_idx.saturating_sub(2) as f32) * TRACK_ROW_PITCH;
                    self.queue_scroll_y = target_y;
                    return Task::batch([
                        operation::scroll_to(
                            queue_list_id(),
                            operation::AbsoluteOffset {
                                x: None,
                                y: Some(target_y),
                            },
                        ),
                        self.enqueue_visible_thumbs(),
                    ]);
                }
                self.enqueue_visible_thumbs()
            }
            MusicMsg::BackFromTracks => {
                self.search_input.clear();
                self.editing_limit = false;
                self.thumb_scheduler.reset_failures();
                if self.current_view_title.starts_with("SEARCH:") {
                    self.view = MusicView::Home;
                } else {
                    self.view = MusicView::Playlists;
                }
                self.enqueue_visible_thumbs()
            }
            MusicMsg::BackFromQueue => {
                self.view = self.prev_view;
                self.thumb_scheduler.reset_failures();
                self.enqueue_visible_thumbs()
            }
            MusicMsg::ReloadPlaylists => {
                ctx.play_sound("button_click");
                self.auth_error = None;
                self.thumb_scheduler.reset_failures();
                self.reload_playlists_task()
            }
            MusicMsg::PlaylistsLoaded(res) => {
                self.playlists_loading = false;
                match res {
                    Ok((auth, pls)) => {
                        self.auth_error = None;
                        self.active_auth_path = auth;
                        save_cached_playlists_meta(&pls);
                        let pinned = with_local_top100_pinned(pls.clone());
                        sync_search_index_playlists(&pinned);
                        self.playlists = pinned;
                    }
                    Err(err) => {
                        let cached = load_cached_playlists_meta();
                        if cached.is_empty() {
                            self.auth_error = Some(err);
                            self.playlists = vec![local_top100_playlist_item()];
                        } else {
                            self.playlists = with_local_top100_pinned(cached);
                            self.status_note = format!("Offline/cached playlists ({})", err);
                        }
                    }
                }
                self.enqueue_visible_thumbs()
            }
            MusicMsg::SearchChanged(q) => {
                self.search_input = q;
                match self.view {
                    MusicView::Tracks => {
                        self.tracks_scroll_y = 0.0;
                        Task::batch([
                            operation::scroll_to(
                                tracks_list_id(),
                                operation::AbsoluteOffset {
                                    x: None,
                                    y: Some(0.0),
                                },
                            ),
                            self.enqueue_visible_thumbs(),
                        ])
                    }
                    MusicView::Playlists => {
                        self.playlists_scroll_y = 0.0;
                        Task::batch([
                            operation::scroll_to(
                                playlists_list_id(),
                                operation::AbsoluteOffset {
                                    x: None,
                                    y: Some(0.0),
                                },
                            ),
                            self.enqueue_visible_thumbs(),
                        ])
                    }
                    _ => Task::none(),
                }
            }
            MusicMsg::SearchSubmit => {
                let q = self.search_input.trim().to_string();
                if q.is_empty() {
                    return Task::none();
                }
                if q.starts_with('/') || q.starts_with("http://") || q.starts_with("https://") {
                    let title = PathBuf::from(&q)
                        .file_name()
                        .map(|f| f.to_string_lossy().to_string())
                        .unwrap_or_else(|| q.clone());
                    let item = TrackItem {
                        id: q,
                        title,
                        uploader: "Local / Direct".to_string(),
                        duration_str: "0:00".to_string(),
                        thumb_url: String::new(),
                        kind: MediaKind::Song,
                        list_url: String::new(),
                    };
                    self.search_input.clear();
                    self.queue.insert(0, item.clone());
                    self.queue_idx = 0;
                    self.queue_source = QueueSource::Manual;
                    return self.start_track(item, ctx);
                }

                if self.view == MusicView::Home
                    || (self.view == MusicView::Tracks
                        && self.current_view_title.starts_with("SEARCH:"))
                    || self.view == MusicView::Playlists
                {
                    self.prev_view = MusicView::Home;
                    self.view = MusicView::Tracks;
                    self.current_view_url.clear();
                    self.last_search_query = q.clone();
                    self.tracks.clear();
                    self.tracks_scroll_y = 0.0;
                    self.is_stream_finished = false;
                    self.editing_limit = false;
                    self.thumb_scheduler.reset_failures();

                    let new_gen = ACTIVE_STREAM_GEN.fetch_add(1, Ordering::Relaxed) + 1;
                    self.active_stream_gen = new_gen;
                    let title = format!("SEARCH: {}", q.to_uppercase());
                    self.current_view_title = title.clone();
                    let auth =
                        (!self.active_auth_path.is_empty()).then(|| self.active_auth_path.clone());
                    return Task::batch([
                        stream_tracks_task(auth, title, q, true, self.search_limit, new_gen),
                        operation::scroll_to(
                            tracks_list_id(),
                            operation::AbsoluteOffset {
                                x: None,
                                y: Some(0.0),
                            },
                        ),
                    ]);
                }
                Task::none()
            }
            MusicMsg::OpenPlaylist(pl) => {
                ctx.play_sound("button_click");
                let t = self.open_playlist_or_album(pl);
                Task::batch([t, self.enqueue_visible_thumbs()])
            }
            MusicMsg::RefreshCurrentTracks => {
                if self.current_view_url.is_empty() {
                    return Task::none();
                }
                self.thumb_scheduler.reset_failures();
                if self.current_view_url == LOCAL_TOP100_URL {
                    let tracks = load_local_top100();
                    self.tracks = tracks;
                    self.tracks_scroll_y = 0.0;
                    self.is_stream_finished = true;
                    return self.enqueue_visible_thumbs();
                }
                let _ = fs::remove_file(playlist_cache_path(&self.current_view_url));
                let title = self
                    .playlists
                    .iter()
                    .find(|p| p.url == self.current_view_url)
                    .map(|p| p.title.clone())
                    .unwrap_or_else(|| self.current_view_title.clone());
                self.tracks.clear();
                self.tracks_scroll_y = 0.0;
                self.is_stream_finished = false;
                let new_gen = ACTIVE_STREAM_GEN.fetch_add(1, Ordering::Relaxed) + 1;
                self.active_stream_gen = new_gen;
                let auth =
                    (!self.active_auth_path.is_empty()).then(|| self.active_auth_path.clone());
                stream_tracks_task(
                    auth,
                    title,
                    self.current_view_url.clone(),
                    false,
                    self.search_limit,
                    new_gen,
                )
            }
            MusicMsg::ShufflePlayTracks => {
                let mut songs: Vec<TrackItem> = self
                    .tracks
                    .iter()
                    .filter(|t| t.kind == MediaKind::Song)
                    .cloned()
                    .collect();
                if songs.is_empty() {
                    return Task::none();
                }
                shuffle_tracks(&mut songs);
                let first = songs[0].clone();
                self.queue = songs;
                self.queue_idx = 0;
                self.queue_source = QueueSource::PlaylistShuffled(self.active_stream_gen);
                ctx.play_sound("button_click");
                self.start_track(first, ctx)
            }
            MusicMsg::OpenLimitEditor => {
                if self.current_view_title.starts_with("SEARCH:") {
                    self.limit_input = self.search_limit.to_string();
                    self.editing_limit = true;
                }
                Task::none()
            }
            MusicMsg::LimitInputChanged(v) => {
                self.limit_input = v;
                Task::none()
            }
            MusicMsg::SaveLimitEditor => {
                self.editing_limit = false;
                if let Ok(parsed) = self.limit_input.trim().parse::<u32>() {
                    self.search_limit = parsed.clamp(1, 500);
                    let q = self.last_search_query.clone();
                    if !q.is_empty() {
                        self.tracks.clear();
                        self.tracks_scroll_y = 0.0;
                        self.is_stream_finished = false;
                        self.thumb_scheduler.reset_failures();
                        let new_gen = ACTIVE_STREAM_GEN.fetch_add(1, Ordering::Relaxed) + 1;
                        self.active_stream_gen = new_gen;
                        let title = format!("SEARCH: {}", q.to_uppercase());
                        self.current_view_title = title.clone();
                        let auth = (!self.active_auth_path.is_empty())
                            .then(|| self.active_auth_path.clone());
                        return stream_tracks_task(
                            auth,
                            title,
                            q,
                            true,
                            self.search_limit,
                            new_gen,
                        );
                    }
                }
                Task::none()
            }
            MusicMsg::CancelLimitEditor => {
                self.editing_limit = false;
                Task::none()
            }
            MusicMsg::TrackStreamStart { gen_id, title } => {
                if gen_id == self.active_stream_gen {
                    self.tracks.clear();
                    self.is_stream_finished = false;
                    self.current_view_title = format!("{} (LOADING...)", title.to_uppercase());
                }
                Task::none()
            }
            MusicMsg::TrackStreamItem { gen_id, track } => {
                if gen_id != self.active_stream_gen {
                    return Task::none();
                }
                self.tracks.push(track.clone());
                let mut tasks = Vec::new();
                if track.kind == MediaKind::Song {
                    if self.autoplay_first_gen == Some(gen_id) {
                        self.autoplay_first_gen = None;
                        self.queue = vec![track.clone()];
                        self.queue_idx = 0;
                        self.queue_source = QueueSource::PlaylistSequential(gen_id);
                        tasks.push(self.start_track(track, ctx));
                    } else {
                        match self.queue_source {
                            QueueSource::PlaylistSequential(g) if g == gen_id => {
                                self.queue.push(track);
                            }
                            QueueSource::PlaylistShuffled(g) if g == gen_id => {
                                let min_pos = (self.queue_idx + 1).min(self.queue.len());
                                let span = self.queue.len() - min_pos + 1;
                                let offset = random_usize() % span.max(1);
                                self.queue.insert(min_pos + offset, track);
                            }
                            _ => {}
                        }
                    }
                }
                if self.tracks.len() <= 40 || self.thumb_scheduler.has_capacity() {
                    tasks.push(self.enqueue_visible_thumbs());
                }
                Task::batch(tasks)
            }
            MusicMsg::TrackStreamDone { gen_id } => {
                if gen_id == self.active_stream_gen {
                    self.is_stream_finished = true;
                    let base = self
                        .current_view_title
                        .trim_end_matches(" (LOADING...)")
                        .to_string();
                    self.current_view_title = format!("{} ({})", base, self.tracks.len());
                }
                self.enqueue_visible_thumbs()
            }
            MusicMsg::TrackStreamError { gen_id, error } => {
                if gen_id == self.active_stream_gen {
                    self.is_stream_finished = true;
                    self.status_note = error;
                }
                Task::none()
            }
            MusicMsg::ClickTrackRow(idx, from_queue) => {
                if from_queue {
                    if let Some(tr) = self.queue.get(idx).cloned() {
                        self.queue_idx = idx;
                        return self.start_track(tr, ctx);
                    }
                    return Task::none();
                }
                let Some(clicked) = self.filtered_tracks().get(idx).copied().cloned() else {
                    return Task::none();
                };
                if clicked.kind != MediaKind::Song && !clicked.list_url.is_empty() {
                    return self.open_playlist_or_album(PlaylistItem {
                        title: clicked.title,
                        url: clicked.list_url,
                        thumb_url: clicked.thumb_url,
                        is_album: clicked.kind == MediaKind::Album,
                    });
                }

                let is_search = self.current_view_title.starts_with("SEARCH:");
                if is_search {
                    if self.queue.is_empty() {
                        self.queue = vec![clicked.clone()];
                        self.queue_idx = 0;
                    } else {
                        let insert_pos = (self.queue_idx + 1).min(self.queue.len());
                        self.queue.insert(insert_pos, clicked.clone());
                        self.queue_idx = insert_pos;
                    }
                    self.queue_source = QueueSource::Manual;
                } else {
                    let songs: Vec<TrackItem> = self
                        .tracks
                        .iter()
                        .filter(|t| t.kind == MediaKind::Song)
                        .cloned()
                        .collect();
                    let pos = songs
                        .iter()
                        .position(|t| t.id == clicked.id)
                        .unwrap_or(0);
                    self.queue = songs;
                    self.queue_idx = pos;
                    self.queue_source = QueueSource::PlaylistSequential(self.active_stream_gen);
                }
                self.start_track(clicked, ctx)
            }
            MusicMsg::PlayTrackNow(track) => {
                self.context_menu = None;
                self.autoplay_first_gen = None;
                ctx.play_sound("button_click");
                if self.queue.is_empty() {
                    self.queue = vec![track.clone()];
                    self.queue_idx = 0;
                } else {
                    let insert_pos = (self.queue_idx + 1).min(self.queue.len());
                    self.queue.insert(insert_pos, track.clone());
                    self.queue_idx = insert_pos;
                }
                self.queue_source = QueueSource::Manual;
                self.start_track(track, ctx)
            }
            MusicMsg::PlayNextTrack(track) => {
                self.context_menu = None;
                ctx.play_sound("button_click");
                if self.queue.is_empty() || self.current_track.is_none() {
                    self.queue = vec![track.clone()];
                    self.queue_idx = 0;
                    return self.start_track(track, ctx);
                }
                let insert_pos = (self.queue_idx + 1).min(self.queue.len());
                self.queue.insert(insert_pos, track);
                self.trigger_prefetch();
                self.status_note = "Added to play next.".to_string();
                Task::none()
            }
            MusicMsg::AddTrackToQueue(track) => {
                self.context_menu = None;
                ctx.play_sound("button_click");
                if self.queue.is_empty() || self.current_track.is_none() {
                    self.queue = vec![track.clone()];
                    self.queue_idx = 0;
                    return self.start_track(track, ctx);
                }
                self.queue.push(track);
                self.trigger_prefetch();
                self.status_note = "Added to queue.".to_string();
                Task::none()
            }
            MusicMsg::QueuePlaylist(url, mode) => {
                self.context_menu = None;
                ctx.play_sound("button_click");
                let auth =
                    (!self.active_auth_path.is_empty()).then(|| self.active_auth_path.clone());
                spawn_blocking_task(move || {
                    let tracks = fetch_tracks_for_queue_sync(auth.as_deref(), &url);
                    MusicMsg::PlaylistQueued { mode, tracks }
                })
            }
            MusicMsg::PlaylistQueued { mode, mut tracks } => {
                tracks.retain(|t| t.kind == MediaKind::Song);
                if tracks.is_empty() {
                    return Task::none();
                }
                if matches!(mode, PlaylistQueueMode::ShuffleIn) {
                    shuffle_tracks(&mut tracks);
                }
                if self.queue.is_empty() || self.current_track.is_none() {
                    let first = tracks[0].clone();
                    self.queue = tracks;
                    self.queue_idx = 0;
                    self.queue_source = QueueSource::Manual;
                    return self.start_track(first, ctx);
                }
                match mode {
                    PlaylistQueueMode::PlayNext => {
                        let insert_pos = (self.queue_idx + 1).min(self.queue.len());
                        self.queue.splice(insert_pos..insert_pos, tracks);
                    }
                    PlaylistQueueMode::AppendEnd => {
                        self.queue.extend(tracks);
                    }
                    PlaylistQueueMode::ShuffleIn => {
                        let split_pos = (self.queue_idx + 1).min(self.queue.len());
                        let existing = self.queue.split_off(split_pos);
                        let merged = stratified_shuffle_merge(existing, tracks);
                        self.queue.extend(merged);
                    }
                }
                self.trigger_prefetch();
                Task::none()
            }
            MusicMsg::AddToTop100(track) => {
                self.context_menu = None;
                let updated = add_to_local_top100(track);
                if self.current_view_url == LOCAL_TOP100_URL {
                    self.tracks = updated;
                }
                self.status_note = "Added to Top 100.".to_string();
                ctx.play_sound("button_click");
                Task::none()
            }
            MusicMsg::RemoveFromTop100(track_id) => {
                self.context_menu = None;
                let updated = remove_from_local_top100(&track_id);
                if self.current_view_url == LOCAL_TOP100_URL {
                    self.tracks = updated;
                }
                self.status_note = "Removed from Top 100.".to_string();
                ctx.play_sound("button_click");
                Task::none()
            }
            MusicMsg::RemoveQueueAt(idx) => {
                if idx < self.queue.len() {
                    self.queue.remove(idx);
                    if idx < self.queue_idx && self.queue_idx > 0 {
                        self.queue_idx -= 1;
                    }
                }
                Task::none()
            }
            MusicMsg::ClearQueue => {
                self.queue_source = QueueSource::Manual;
                if let Some(cur) = self.current_track.clone() {
                    if self.mpv_child.is_some() {
                        self.queue = vec![cur];
                        self.queue_idx = 0;
                    } else {
                        self.queue.clear();
                        self.queue_idx = 0;
                    }
                } else {
                    self.queue.clear();
                    self.queue_idx = 0;
                }
                ctx.play_sound("button_click");
                Task::none()
            }
            MusicMsg::OpenPlaylistMenu(pl) => {
                self.context_menu = Some(ContextMenuKind::Playlist(pl));
                Task::none()
            }
            MusicMsg::OpenTrackMenu {
                track,
                is_top100,
                from_queue,
            } => {
                self.context_menu = Some(ContextMenuKind::Track {
                    track,
                    is_top100,
                    from_queue,
                });
                Task::none()
            }
            MusicMsg::CloseMenu => {
                self.context_menu = None;
                Task::none()
            }
            MusicMsg::ToggleLikeCurrent => {
                let Some(track) = self.current_track.clone() else {
                    return Task::none();
                };
                if !self.rating_in_flight.insert(track.id.clone()) {
                    return Task::none();
                }
                let want_liked = !self.liked_ids.contains(&track.id);
                if want_liked {
                    self.liked_ids.insert(track.id.clone());
                } else {
                    self.liked_ids.remove(&track.id);
                }
                ctx.play_sound("button_click");
                let auth =
                    (!self.active_auth_path.is_empty()).then(|| self.active_auth_path.clone());
                spawn_blocking_task(move || {
                    let result = rate_song_ytm(auth.as_deref(), &track.id, want_liked);
                    MusicMsg::RateSongResult {
                        track,
                        liked: want_liked,
                        result,
                    }
                })
            }
            MusicMsg::RateSongResult {
                track,
                liked,
                result,
            } => {
                self.rating_in_flight.remove(&track.id);
                match result {
                    Ok(()) => {
                        update_liked_music_cache(&track, liked);
                        self.status_note = if liked {
                            format!("Liked '{}'", track.title)
                        } else {
                            format!("Removed like for '{}'", track.title)
                        };
                    }
                    Err(err) => {
                        if liked {
                            self.liked_ids.remove(&track.id);
                        } else {
                            self.liked_ids.insert(track.id.clone());
                        }
                        self.status_note = format!("Like failed: {}", err);
                    }
                }
                Task::none()
            }
            MusicMsg::CopyCurrentTrackMeta => {
                let Some(track) = self.current_track.clone() else {
                    return Task::none();
                };
                let song = track.title.trim().to_string();
                let uploader = track.uploader.clone();
                self.copy_gen = self.copy_gen.wrapping_add(1);
                let gen = self.copy_gen;
                self.copied_feedback = true;
                spawn_blocking_task(move || {
                    let album = query_mpv_string("metadata/by-key/album")
                        .or_else(|| query_mpv_string("metadata/by-key/Album"))
                        .filter(|a| !a.is_empty())
                        .unwrap_or_else(|| "Single".to_string());
                    let raw_artist = query_mpv_string("metadata/by-key/artist")
                        .or_else(|| query_mpv_string("metadata/by-key/Artist"))
                        .filter(|a| !a.is_empty())
                        .unwrap_or(uploader);
                    let artist = raw_artist
                        .strip_suffix(" - Topic")
                        .unwrap_or(&raw_artist)
                        .trim()
                        .to_string();
                    let formatted = format!("{} | {} | {}", song, album, artist);
                    if bin_exists("wl-copy") {
                        if let Ok(mut child) = Command::new("wl-copy")
                            .stdin(Stdio::piped())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .spawn()
                        {
                            if let Some(mut stdin) = child.stdin.take() {
                                let _ = stdin.write_all(formatted.as_bytes());
                            }
                            let _ = child.wait();
                        }
                    }
                    std::thread::sleep(Duration::from_millis(1200));
                    MusicMsg::ResetCopyBadge(gen)
                })
            }
            MusicMsg::ResetCopyBadge(gen) => {
                if gen == self.copy_gen {
                    self.copied_feedback = false;
                }
                Task::none()
            }
            MusicMsg::StreamResolved {
                play_gen,
                track,
                result,
            } => {
                if play_gen != self.play_gen {
                    return Task::none();
                }
                match result {
                    Ok(url) => self.load_into_mpv(&track, &url),
                    Err(err) => {
                        self.is_resolving = false;
                        self.status_note = err;
                    }
                }
                Task::none()
            }
            MusicMsg::TogglePause => {
                if self.current_track.is_none() {
                    if let Some(first) = self.queue.first().cloned() {
                        self.queue_idx = 0;
                        return self.start_track(first, ctx);
                    }
                    return Task::none();
                }
                self.is_paused = !self.is_paused;
                send_mpv_command(serde_json::json!({
                    "command": ["set_property", "pause", self.is_paused]
                }));
                if let Some(ref mut mpris) = self.mpris {
                    let st = if self.is_paused {
                        MediaPlayback::Paused { progress: None }
                    } else {
                        MediaPlayback::Playing { progress: None }
                    };
                    let _ = mpris.set_playback(st);
                }
                self.sync_badge(ctx);
                Task::none()
            }
            MusicMsg::StopPlayback => {
                send_mpv_command(serde_json::json!({ "command": ["stop"] }));
                self.current_track = None;
                self.is_paused = false;
                self.is_resolving = false;
                self.pos_secs = 0.0;
                self.dur_secs = 0.0;
                self.status_note = "Stopped.".to_string();
                if let Some(ref mut mpris) = self.mpris {
                    let _ = mpris.set_playback(MediaPlayback::Stopped);
                }
                self.sync_badge(ctx);
                Task::none()
            }
            MusicMsg::NextTrack => {
                if self.queue_idx + 1 < self.queue.len() {
                    self.queue_idx += 1;
                    let next = self.queue[self.queue_idx].clone();
                    return self.start_track(next, ctx);
                }
                Task::none()
            }
            MusicMsg::PrevTrack => {
                if self.queue_idx > 0 {
                    self.queue_idx -= 1;
                    let prev = self.queue[self.queue_idx].clone();
                    return self.start_track(prev, ctx);
                }
                Task::none()
            }
            MusicMsg::ShuffleQueue => {
                if self.queue.len() > 1 {
                    let cur_id = self.current_track.as_ref().map(|t| t.id.clone());
                    shuffle_tracks(&mut self.queue);
                    if let Some(cid) = cur_id {
                        if let Some(pos) = self.queue.iter().position(|t| t.id == cid) {
                            self.queue.swap(0, pos);
                            self.queue_idx = 0;
                        }
                    }
                    self.trigger_prefetch();
                    self.status_note = "Shuffled queue.".to_string();
                }
                Task::none()
            }
            MusicMsg::SeekTo(secs) => {
                self.pos_secs = secs;
                send_mpv_command(serde_json::json!({
                    "command": ["seek", secs.max(0.0), "absolute"]
                }));
                if let Some(ref mut mpris) = self.mpris {
                    let position = Some(MediaPosition(Duration::from_secs_f64(secs.max(0.0))));
                    let st = if self.is_paused {
                        MediaPlayback::Paused { progress: position }
                    } else {
                        MediaPlayback::Playing { progress: position }
                    };
                    let _ = mpris.set_playback(st);
                }
                Task::none()
            }
            MusicMsg::VolumeChanged(v) => {
                self.volume = v.clamp(0.0, 100.0);
                send_mpv_command(serde_json::json!({
                    "command": ["set_property", "volume", self.volume]
                }));
                Task::none()
            }
            MusicMsg::TickProgress => spawn_blocking_task(|| {
                let pos = query_mpv_f64("time-pos");
                let dur = query_mpv_f64("duration");
                let idle = query_mpv_bool("idle-active").unwrap_or(false);
                MusicMsg::ProgressPolled { pos, dur, idle }
            }),
            MusicMsg::ProgressPolled { pos, dur, idle } => {
                if let (Some(p), Some(d)) = (pos, dur) {
                    if d > 0.0 {
                        self.has_playback_started = true;
                        self.pos_secs = p.max(0.0);
                        self.dur_secs = d;
                        if !self.mpris_duration_synced {
                            self.mpris_duration_synced = true;
                            if let (Some(ref track), Some(ref mut mpris)) =
                                (&self.current_track, &mut self.mpris)
                            {
                                let clean_artist = track
                                    .uploader
                                    .strip_suffix(" - Topic")
                                    .unwrap_or(&track.uploader);
                                let cover_url = if !track.thumb_url.is_empty() {
                                    track.thumb_url.clone()
                                } else if track.id.len() == 11 {
                                    format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", track.id)
                                } else {
                                    String::new()
                                };
                                let _ = mpris.set_metadata(MediaMetadata {
                                    title: Some(&track.title),
                                    artist: Some(clean_artist),
                                    album: Some("YouTube Music"),
                                    cover_url: (!cover_url.is_empty())
                                        .then_some(cover_url.as_str()),
                                    duration: Some(Duration::from_secs_f64(d)),
                                });
                            }
                        }
                    }
                }
                if idle
                    && !self.is_resolving
                    && self.started_at.elapsed() >= Duration::from_secs(2)
                {
                    if self.has_playback_started {
                        if self.queue_idx + 1 < self.queue.len() {
                            self.queue_idx += 1;
                            let next = self.queue[self.queue_idx].clone();
                            return self.start_track(next, ctx);
                        } else {
                            self.current_track = None;
                            self.pos_secs = 0.0;
                            self.dur_secs = 0.0;
                            self.status_note = "Queue finished.".to_string();
                            if let Some(ref mut mpris) = self.mpris {
                                let _ = mpris.set_playback(MediaPlayback::Stopped);
                            }
                            self.sync_badge(ctx);
                        }
                    } else if !self.reported_load_failure
                        && self.started_at.elapsed() >= Duration::from_secs(3)
                    {
                        if let Some(cur) = self.current_track.clone() {
                            invalidate_cached_stream(&cur.id);
                            if self.retry_count < 1 {
                                self.retry_count += 1;
                                return self.start_track(cur, ctx);
                            }
                            self.reported_load_failure = true;
                            self.status_note = format!("mpv failed to open stream for '{}'", cur.title);
                        }
                    }
                }
                Task::none()
            }
            MusicMsg::ThumbLoaded { url, img } => {
                self.thumb_scheduler
                    .on_finished(&url, img.is_some(), Instant::now());
                if let Some(cached) = img {
                    self.thumb_cache.insert(url, cached);
                }
                self.enqueue_visible_thumbs()
            }
            MusicMsg::ListScrolled {
                view,
                offset_y,
                viewport_h,
            } => {
                match view {
                    MusicView::Tracks => {
                        self.tracks_scroll_y = offset_y.max(0.0);
                        if viewport_h > 1.0 {
                            self.tracks_viewport_h = viewport_h;
                        }
                    }
                    MusicView::Playlists => {
                        self.playlists_scroll_y = offset_y.max(0.0);
                        if viewport_h > 1.0 {
                            self.playlists_viewport_h = viewport_h;
                        }
                    }
                    MusicView::Queue => {
                        self.queue_scroll_y = offset_y.max(0.0);
                        if viewport_h > 1.0 {
                            self.queue_viewport_h = viewport_h;
                        }
                    }
                    MusicView::Home => {}
                }
                self.enqueue_visible_thumbs()
            }
            MusicMsg::MprisEvent(ev) => match ev {
                MediaControlEvent::Play => {
                    if self.is_paused {
                        TabModule::update(self, MusicMsg::TogglePause, ctx)
                    } else {
                        Task::none()
                    }
                }
                MediaControlEvent::Pause => {
                    if !self.is_paused {
                        TabModule::update(self, MusicMsg::TogglePause, ctx)
                    } else {
                        Task::none()
                    }
                }
                MediaControlEvent::Toggle => TabModule::update(self, MusicMsg::TogglePause, ctx),
                MediaControlEvent::Next => TabModule::update(self, MusicMsg::NextTrack, ctx),
                MediaControlEvent::Previous => TabModule::update(self, MusicMsg::PrevTrack, ctx),
                MediaControlEvent::Stop => TabModule::update(self, MusicMsg::StopPlayback, ctx),
                MediaControlEvent::SetPosition(MediaPosition(pos)) => {
                    TabModule::update(self, MusicMsg::SeekTo(pos.as_secs_f64()), ctx)
                }
                _ => Task::none(),
            },
            MusicMsg::OpenYtmBrowser => {
                let _ = Command::new("xdg-open")
                    .arg("https://music.youtube.com")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
                Task::none()
            }
        }
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        let mut root_col = column![].spacing(6).width(Length::Fill).height(Length::Fill);

        let mut missing = Vec::new();
        if !self.has_mpv {
            missing.push("mpv");
        }
        if !self.has_ytdlp {
            missing.push("yt-dlp");
        }
        if !missing.is_empty() {
            root_col = root_col.push(sys_card(
                tokens,
                column![
                    text(format!("󰀦 Missing: {}", missing.join(", "))).size(tokens.fs(12.0)),
                    subnote(
                        tokens,
                        format!(
                            "Install via your package manager (e.g. sudo pacman -S {})",
                            missing.join(" ")
                        )
                    ),
                ]
                .spacing(3),
            ));
        }

        if let Some(ref err) = self.auth_error {
            root_col = root_col.push(sys_card(
                tokens,
                column![
                    section_header(tokens, "LOGIN REQUIRED (YTM)"),
                    subnote(
                        tokens,
                        format!("Run `ytm setup` in your terminal to generate auth.json ({})", err)
                    ),
                    row![
                        line_del_btn(
                            tokens,
                            "Open YTM",
                            MusicMsg::OpenYtmBrowser
                        ),
                        line_del_btn(
                            tokens,
                            "Refresh Session",
                            MusicMsg::ReloadPlaylists
                        ),
                    ]
                    .spacing(6),
                ]
                .spacing(6),
            ));
        }

        let top_nav = segmented_picker_row(
            tokens,
            vec![
                (
                    "Home".to_string(),
                    self.view == MusicView::Home,
                    MusicMsg::SwitchView(MusicView::Home),
                ),
                (
                    "Playlists".to_string(),
                    self.view == MusicView::Playlists,
                    MusicMsg::SwitchView(MusicView::Playlists),
                ),
            ],
            12.0,
            6.0,
            true,
        );

        let search_placeholder = if self.view == MusicView::Playlists {
            "Filter your playlists..."
        } else {
            "Search YouTube Music (or paste URL / path)..."
        };
        let search_box = search_bar(
            tokens,
            search_placeholder,
            &self.search_input,
            Some(MUSIC_SEARCH_INPUT_ID),
            MusicMsg::SearchChanged,
            Some(MusicMsg::SearchSubmit),
        );

        let page_content: Element<'a, MusicMsg> = match self.view {
            MusicView::Home => self.view_home(tokens),
            MusicView::Playlists => self.view_playlists(tokens),
            MusicView::Tracks => self.view_tracks(tokens),
            MusicView::Queue => self.view_queue(tokens),
        };

        let player_dock = self.view_player_dock(tokens);

        root_col = root_col
            .push(top_nav)
            .push(search_box)
            .push(container(page_content).height(Length::Fill))
            .push(player_dock);

        let base: Element<'a, MusicMsg> = root_col.into();

        if let Some(ref menu) = self.context_menu {
            return self.view_context_menu(tokens, base, menu);
        }

        base
    }

    fn subscription(&self, _drawer_open: bool) -> Subscription<Self::Message> {
        // ZERO-IDLE: only poll mpv IPC while actively playing and unpaused.
        // MPRIS listener uses an async channel with 0 Hz idle CPU.
        let mut subs = Vec::new();
        if self.mpris.is_some() {
            subs.push(Subscription::run(mpris_event_stream));
        }
        if self.current_track.is_some() && !self.is_paused && !self.is_resolving {
            subs.push(iced::time::every(Duration::from_millis(500)).map(|_| MusicMsg::TickProgress));
        }
        if subs.is_empty() {
            Subscription::none()
        } else {
            Subscription::batch(subs)
        }
    }
}

impl MusicTab {
    fn view_thumb<'a>(&'a self, tokens: &'a StyleTokens, url: &str) -> Element<'a, MusicMsg> {
        let cached = if !url.is_empty() {
            self.thumb_cache
                .get(url)
                .filter(|img| validate_rgba_thumb(img.width, img.height, &img.rgba))
                .cloned()
        } else {
            None
        };

        let mut style = FrameStyle::default();
        style.radius = Radius::from(6.0);
        style.background = Some(Background::Color(tokens.bg_recessed(1.0)));

        let placeholder = StyledFrame::new(
            icon_text(tokens, "󰝚", 14.0)
                .color(tokens.accent2(0.85)),
        )
        .width(Length::Fixed(36.0))
        .height(Length::Fixed(36.0))
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(style);

        let img = fade_in_image(cached, placeholder)
            .width(Length::Fixed(36.0))
            .height(Length::Fixed(36.0))
            .radius(6.0)
            .fit(ImageFit::Cover);
        if !url.is_empty() {
            img.key(url).into()
        } else {
            img.into()
        }
    }

    fn view_kind_bar<'a>(&'a self, tokens: &'a StyleTokens, kind: MediaKind) -> Element<'a, MusicMsg> {
        let col = match kind {
            MediaKind::Song => tokens.accent(0.85),
            MediaKind::Album => tokens.accent2(0.90),
            MediaKind::Playlist => Color::from_rgb8(0xfa, 0xb3, 0x87),
        };
        container(Space::new().width(3).height(28))
            .style(move |_| container::Style {
                background: Some(Background::Color(col)),
                border: iced::Border {
                    radius: Radius::from(2.0),
                    ..Default::default()
                },
                ..Default::default()
            })
            .into()
    }

    fn view_playlist_row<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        pl: &'a PlaylistItem,
    ) -> Element<'a, MusicMsg> {
        let kind = if pl.is_album {
            MediaKind::Album
        } else {
            MediaKind::Playlist
        };
        let thumb_url = effective_playlist_thumb(pl);
        let title_box = container(
            text(&pl.title)
                .size(tokens.fs(13.0))
                .wrapping(text::Wrapping::None),
        )
        .width(Length::Fill)
        .clip(true);
        let row_ui = row![
            self.view_kind_bar(tokens, kind),
            self.view_thumb(tokens, &thumb_url),
            title_box,
            subnote(tokens, "->"),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let active = self.current_view_url == pl.url;
        let btn = fav_item_btn(tokens, row_ui, active, MusicMsg::OpenPlaylist(pl.clone()))
            .width(Length::Fill)
            .height(Length::Fixed(PLAYLIST_ROW_HEIGHT))
            .align_y(alignment::Vertical::Center)
            .clip(true);

        mouse_area(btn)
            .on_right_press(MusicMsg::OpenPlaylistMenu(pl.clone()))
            .into()
    }

    fn view_track_row<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        idx: usize,
        tr: &'a TrackItem,
        is_top100: bool,
    ) -> Element<'a, MusicMsg> {
        let is_playing = self
            .current_track
            .as_ref()
            .is_some_and(|c| c.id == tr.id);
        let thumb_url = effective_track_thumb(tr);
        let title_box = container(
            text(&tr.title)
                .size(tokens.fs(13.0))
                .wrapping(text::Wrapping::None),
        )
        .width(Length::Fill)
        .clip(true);
        let artist_box = container(
            text(&tr.uploader)
                .size(tokens.fs(12.0))
                .color(tokens.subnote_color())
                .wrapping(text::Wrapping::None),
        )
        .width(Length::Fill)
        .clip(true);
        let col = column![
            row![title_box, subnote(tokens, &tr.duration_str)]
                .spacing(6)
                .align_y(Alignment::Center),
            artist_box,
        ]
        .spacing(2)
        .width(Length::Fill);

        let row_ui = row![
            self.view_kind_bar(tokens, tr.kind),
            self.view_thumb(tokens, &thumb_url),
            col,
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let btn = fav_item_btn(
            tokens,
            row_ui,
            is_playing,
            MusicMsg::ClickTrackRow(idx, false),
        )
        .width(Length::Fill)
        .height(Length::Fixed(TRACK_ROW_HEIGHT))
        .align_y(alignment::Vertical::Center)
        .clip(true);

        if tr.kind == MediaKind::Song {
            mouse_area(btn)
                .on_right_press(MusicMsg::OpenTrackMenu {
                    track: tr.clone(),
                    is_top100,
                    from_queue: false,
                })
                .into()
        } else if !tr.list_url.is_empty() {
            let pl = PlaylistItem {
                title: tr.title.clone(),
                url: tr.list_url.clone(),
                thumb_url: tr.thumb_url.clone(),
                is_album: tr.kind == MediaKind::Album,
            };
            mouse_area(btn)
                .on_right_press(MusicMsg::OpenPlaylistMenu(pl))
                .into()
        } else {
            btn.into()
        }
    }

    fn view_home<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, MusicMsg> {
        let mut col = column![section_header(tokens, "COMMONLY PLAYED PLAYLISTS")].spacing(6);

        let top_pls = self.stats.top_playlists(5);
        let pls_to_show: Vec<PlaylistItem> = if !top_pls.is_empty() {
            top_pls.into_iter().map(|(_, p)| p).collect()
        } else {
            self.playlists.iter().take(3).cloned().collect()
        };

        if pls_to_show.is_empty() {
            col = col.push(subnote(tokens, "Loading your playlists..."));
        } else {
            for pl in &pls_to_show {
                let kind = if pl.is_album {
                    MediaKind::Album
                } else {
                    MediaKind::Playlist
                };
                let thumb_url = effective_playlist_thumb(pl);
                let title_box = container(
                    text(pl.title.clone())
                        .size(tokens.fs(13.0))
                        .wrapping(text::Wrapping::None),
                )
                .width(Length::Fill)
                .clip(true);
                let row_ui = row![
                    self.view_kind_bar(tokens, kind),
                    self.view_thumb(tokens, &thumb_url),
                    title_box,
                    subnote(tokens, "->"),
                ]
                .spacing(8)
                .align_y(Alignment::Center);
                let btn = fav_item_btn(tokens, row_ui, false, MusicMsg::OpenPlaylist(pl.clone()))
                    .width(Length::Fill)
                    .height(Length::Fixed(PLAYLIST_ROW_HEIGHT))
                    .align_y(alignment::Vertical::Center)
                    .clip(true);
                col = col.push(
                    mouse_area(btn).on_right_press(MusicMsg::OpenPlaylistMenu(pl.clone())),
                );
            }
        }

        col = col
            .push(Space::new().height(4))
            .push(section_header(tokens, "COMMONLY PLAYED SONGS"));

        let top_songs = self.stats.top_songs(12);
        if top_songs.is_empty() {
            col = col.push(subnote(
                tokens,
                "Play songs or search above to build your top tracks!",
            ));
        } else {
            for (_, tr) in top_songs {
                let is_playing = self
                    .current_track
                    .as_ref()
                    .is_some_and(|c| c.id == tr.id);
                let thumb_url = effective_track_thumb(&tr);
                let title_box = container(
                    text(tr.title.clone())
                        .size(tokens.fs(13.0))
                        .wrapping(text::Wrapping::None),
                )
                .width(Length::Fill)
                .clip(true);
                let artist_box = container(
                    text(tr.uploader.clone())
                        .size(tokens.fs(12.0))
                        .color(tokens.subnote_color())
                        .wrapping(text::Wrapping::None),
                )
                .width(Length::Fill)
                .clip(true);
                let inner_col = column![
                    row![title_box, subnote(tokens, tr.duration_str.clone())]
                        .spacing(6)
                        .align_y(Alignment::Center),
                    artist_box,
                ]
                .spacing(2)
                .width(Length::Fill);

                let row_ui = row![
                    self.view_kind_bar(tokens, tr.kind),
                    self.view_thumb(tokens, &thumb_url),
                    inner_col,
                ]
                .spacing(8)
                .align_y(Alignment::Center);

                let btn = fav_item_btn(
                    tokens,
                    row_ui,
                    is_playing,
                    MusicMsg::PlayTrackNow(tr.clone()),
                )
                .width(Length::Fill)
                .height(Length::Fixed(TRACK_ROW_HEIGHT))
                .align_y(alignment::Vertical::Center)
                .clip(true);
                col = col.push(mouse_area(btn).on_right_press(MusicMsg::OpenTrackMenu {
                    track: tr,
                    is_top100: false,
                    from_queue: false,
                }));
            }
        }

        themed_scrollable(tokens, col).height(Length::Fill).into()
    }

    fn view_playlists<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, MusicMsg> {
        let hdr = row![
            section_header(
                tokens,
                if self.playlists_loading {
                    "LOADING PLAYLISTS..."
                } else {
                    "YOUR PLAYLISTS"
                }
            ),
            Space::new().width(Length::Fill),
            line_del_btn(tokens, "Reload", MusicMsg::ReloadPlaylists),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let filtered = self.filtered_playlists();
        let total = filtered.len();
        let mut list_col = column![].spacing(LIST_ROW_SPACING);
        if total == 0 {
            list_col = list_col.push(subnote(
                tokens,
                "No cached playlists yet. Press Reload or search above.",
            ));
        } else {
            let win = visible_index_range(
                total,
                self.playlists_scroll_y,
                self.playlists_viewport_h,
                PLAYLIST_ROW_PITCH,
                THUMB_OVERSCAN_ROWS,
            );
            if win.start > 0 {
                let top_h = ((win.start as f32) * PLAYLIST_ROW_PITCH - LIST_ROW_SPACING).max(0.0);
                list_col = list_col.push(Space::new().height(top_h));
            }
            for pl in filtered.iter().skip(win.start).take(win.len()) {
                list_col = list_col.push(self.view_playlist_row(tokens, pl));
            }
            if win.end < total {
                let bot_h =
                    (((total - win.end) as f32) * PLAYLIST_ROW_PITCH - LIST_ROW_SPACING).max(0.0);
                list_col = list_col.push(Space::new().height(bot_h));
            }
        }

        let scroll = themed_scrollable(tokens, list_col)
            .id(playlists_list_id())
            .on_scroll(|vp| MusicMsg::ListScrolled {
                view: MusicView::Playlists,
                offset_y: vp.absolute_offset().y,
                viewport_h: vp.bounds().height,
            })
            .height(Length::Fill);

        column![hdr, scroll]
            .spacing(6)
            .height(Length::Fill)
            .into()
    }

    fn view_tracks<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, MusicMsg> {
        let is_search = self.current_view_title.starts_with("SEARCH:");
        let is_top100 = self.current_view_url == LOCAL_TOP100_URL;

        let top_row = row![
            line_del_btn(tokens, "<- Back", MusicMsg::BackFromTracks),
            plan_fmt_btn(
                tokens,
                text("Shuffle Play").size(tokens.fs(12.0)),
                true,
                MusicMsg::ShufflePlayTracks,
            )
            .width(Length::Fill),
            line_del_btn(
                tokens,
                "Refresh",
                MusicMsg::RefreshCurrentTracks
            ),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let title_bar: Element<'a, MusicMsg> = if self.editing_limit {
            row![
                subnote(tokens, "Max:"),
                themed_input(tokens, "25", &self.limit_input, MusicMsg::LimitInputChanged)
                    .on_submit(MusicMsg::SaveLimitEditor)
                    .width(Length::Fixed(72.0)),
                line_del_btn(tokens, "Save", MusicMsg::SaveLimitEditor),
                line_del_btn(tokens, "×", MusicMsg::CancelLimitEditor),
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .into()
        } else if is_search {
            row![
                container(section_header(tokens, &self.current_view_title)).width(Length::Fill),
                line_del_btn(
                    tokens,
                    format!("Max: {}", self.search_limit),
                    MusicMsg::OpenLimitEditor,
                ),
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .into()
        } else {
            section_header(tokens, &self.current_view_title)
        };

        let items = self.filtered_tracks();
        let total = items.len();
        let mut list_col = column![].spacing(LIST_ROW_SPACING);
        if total == 0 {
            let msg = if is_top100 {
                "Top 100 is empty.\nRight-click any song and choose\nAdd to Top 100 to start."
            } else if !self.is_stream_finished {
                "Loading tracks..."
            } else {
                "No tracks found."
            };
            list_col = list_col.push(
                container(subnote(tokens, msg))
                    .padding([16, 8])
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center),
            );
        } else {
            let win = visible_index_range(
                total,
                self.tracks_scroll_y,
                self.tracks_viewport_h,
                TRACK_ROW_PITCH,
                THUMB_OVERSCAN_ROWS,
            );
            if win.start > 0 {
                let top_h = ((win.start as f32) * TRACK_ROW_PITCH - LIST_ROW_SPACING).max(0.0);
                list_col = list_col.push(Space::new().height(top_h));
            }
            for (idx, tr) in items.iter().enumerate().skip(win.start).take(win.len()) {
                list_col = list_col.push(self.view_track_row(tokens, idx, tr, is_top100));
            }
            if win.end < total {
                let bot_h =
                    (((total - win.end) as f32) * TRACK_ROW_PITCH - LIST_ROW_SPACING).max(0.0);
                list_col = list_col.push(Space::new().height(bot_h));
            }
        }

        let scroll = themed_scrollable(tokens, list_col)
            .id(tracks_list_id())
            .on_scroll(|vp| MusicMsg::ListScrolled {
                view: MusicView::Tracks,
                offset_y: vp.absolute_offset().y,
                viewport_h: vp.bounds().height,
            })
            .height(Length::Fill);

        column![top_row, title_bar, scroll]
            .spacing(6)
            .height(Length::Fill)
            .into()
    }

    fn view_queue<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, MusicMsg> {
        let top_row = row![
            line_del_btn(tokens, "<- Back", MusicMsg::BackFromQueue),
            container(section_header(tokens, "ACTIVE QUEUE")).width(Length::Fill),
            line_del_btn(tokens, "Clear", MusicMsg::ClearQueue),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let total = self.queue.len();
        let mut list_col = column![].spacing(LIST_ROW_SPACING);
        if total == 0 {
            list_col = list_col.push(
                container(subnote(
                    tokens,
                    "Queue is empty.\nRight-click any song in Search or Playlists to add!",
                ))
                .padding([16, 8])
                .width(Length::Fill)
                .align_x(alignment::Horizontal::Center),
            );
        } else {
            let win = visible_index_range(
                total,
                self.queue_scroll_y,
                self.queue_viewport_h,
                TRACK_ROW_PITCH,
                THUMB_OVERSCAN_ROWS,
            );
            if win.start > 0 {
                let top_h = ((win.start as f32) * TRACK_ROW_PITCH - LIST_ROW_SPACING).max(0.0);
                list_col = list_col.push(Space::new().height(top_h));
            }
            for (idx, tr) in self.queue.iter().enumerate().skip(win.start).take(win.len()) {
                let is_cur = idx == self.queue_idx;
                let prefix = if is_cur { "[NOW] " } else { "" };
                let thumb_url = effective_track_thumb(tr);
                let title_box = container(
                    text(format!("{}{}", prefix, tr.title))
                        .size(tokens.fs(13.0))
                        .wrapping(text::Wrapping::None),
                )
                .width(Length::Fill)
                .clip(true);
                let artist_box = container(
                    text(&tr.uploader)
                        .size(tokens.fs(12.0))
                        .color(tokens.subnote_color())
                        .wrapping(text::Wrapping::None),
                )
                .width(Length::Fill)
                .clip(true);
                let col = column![
                    row![title_box, score_badge(tokens, format!("#{}", idx + 1))]
                        .spacing(6)
                        .align_y(Alignment::Center),
                    artist_box,
                ]
                .spacing(2)
                .width(Length::Fill);

                let inner = row![self.view_thumb(tokens, &thumb_url), col]
                    .spacing(8)
                    .align_y(Alignment::Center);

                let btn = fav_item_btn(
                    tokens,
                    inner,
                    is_cur,
                    MusicMsg::ClickTrackRow(idx, true),
                )
                .width(Length::Fill)
                .height(Length::Fixed(TRACK_ROW_HEIGHT))
                .align_y(alignment::Vertical::Center)
                .clip(true);

                let wrapped = mouse_area(btn).on_right_press(MusicMsg::OpenTrackMenu {
                    track: tr.clone(),
                    is_top100: false,
                    from_queue: true,
                });

                let row_el = row![
                    wrapped,
                    line_del_btn(tokens, "×", MusicMsg::RemoveQueueAt(idx)),
                ]
                .spacing(4)
                .align_y(Alignment::Center);

                list_col = list_col.push(row_el);
            }
            if win.end < total {
                let bot_h =
                    (((total - win.end) as f32) * TRACK_ROW_PITCH - LIST_ROW_SPACING).max(0.0);
                list_col = list_col.push(Space::new().height(bot_h));
            }
        }

        let scroll = themed_scrollable(tokens, list_col)
            .id(queue_list_id())
            .on_scroll(|vp| MusicMsg::ListScrolled {
                view: MusicView::Queue,
                offset_y: vp.absolute_offset().y,
                viewport_h: vp.bounds().height,
            })
            .height(Length::Fill);

        column![top_row, scroll]
            .spacing(6)
            .height(Length::Fill)
            .into()
    }

    fn view_player_dock<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, MusicMsg> {
        let now_title = self
            .current_track
            .as_ref()
            .map(|t| t.title.as_str())
            .unwrap_or("Not Playing");
        let now_artist = if self.copied_feedback {
            "Copied: song | album | artist!"
        } else if let Some(ref tr) = self.current_track {
            if self.is_resolving {
                self.status_note.as_str()
            } else {
                tr.uploader.as_str()
            }
        } else {
            self.status_note.as_str()
        };

        let is_liked = self
            .current_track
            .as_ref()
            .is_some_and(|t| self.liked_ids.contains(&t.id));

        let mut like_btn = plan_fmt_btn(
            tokens,
            text(if is_liked { "󰋑" } else { "󰋕" }).size(tokens.fs(13.0)),
            is_liked,
            MusicMsg::ToggleLikeCurrent,
        );
        if self.current_track.is_none() {
            like_btn = like_btn.disabled(true);
        }

        let like_btn = confirm_pulse(like_btn, 0, tokens.accent2(1.0))
            .key("music_like")
            .soft(true)
            .trigger_on_click(self.current_track.is_some())
            .nudge(0.0, -1.5)
            .duration(Duration::from_millis(210))
            .radius(tokens.button_radius);

        let title_btn = mouse_area(
            marquee_text(now_title)
                .size(tokens.fs(13.0))
                .color(tokens.fg_main())
                .width(Length::Fill),
        )
        .on_press(MusicMsg::CopyCurrentTrackMeta);

        let np_header = row![
            title_btn,
            like_btn,
            plan_fmt_btn(
                tokens,
                text(format!("Queue ({})", self.queue.len())).size(tokens.fs(11.0)),
                self.view == MusicView::Queue,
                MusicMsg::SwitchView(MusicView::Queue),
            ),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let dur = self.dur_secs.max(1.0);
        let pos = self.pos_secs.min(dur);

        let meta_row = row![
            marquee_text(now_artist)
                .size(tokens.fs(12.0))
                .color(tokens.subnote_color())
                .width(Length::Fill),
            subnote(
                tokens,
                format!("{} / {}", format_mm_ss(pos), format_mm_ss(self.dur_secs))
            ),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let track_key = self
            .current_track
            .as_ref()
            .map(|t| t.id.as_str())
            .unwrap_or("");
        let seek_slider = smooth_scrubber(tokens, 0.0..=dur, pos, MusicMsg::SeekTo)
            .key(track_key)
            .step(1.0)
            .width(Length::Fill);

        let play_glyph = if self.current_track.is_some() && !self.is_paused {
            "󰏤"
        } else {
            "󰐊"
        };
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
        .on_press(MusicMsg::TogglePause)
        .padding([6, 12])
        .width(Length::Fill)
        .style(pp_idle)
        .hover_style(pp_hover)
        .pressed_style(pp_pressed);

        let prev_btn = confirm_pulse(
            plan_fmt_btn(
                tokens,
                container(icon_text(tokens, "󰒮", 14.0))
                    .width(Length::Fill)
                    .align_x(Alignment::Center),
                false,
                MusicMsg::PrevTrack,
            )
            .width(Length::Fill),
            0,
            tokens.accent2(1.0),
        )
        .key("music_prev")
        .soft(true)
        .trigger_on_click(true)
        .nudge(-2.0, 0.0)
        .duration(Duration::from_millis(190))
        .radius(tokens.button_radius);

        let play_btn = confirm_pulse(play_btn, 0, tokens.accent2(1.0))
            .key("music_play")
            .soft(true)
            .trigger_on_click(true)
            .nudge(0.0, 1.5)
            .duration(Duration::from_millis(200))
            .radius(tokens.button_radius);

        let next_btn = confirm_pulse(
            plan_fmt_btn(
                tokens,
                container(icon_text(tokens, "󰒭", 14.0))
                    .width(Length::Fill)
                    .align_x(Alignment::Center),
                false,
                MusicMsg::NextTrack,
            )
            .width(Length::Fill),
            0,
            tokens.accent2(1.0),
        )
        .key("music_next")
        .soft(true)
        .trigger_on_click(true)
        .nudge(2.0, 0.0)
        .duration(Duration::from_millis(190))
        .radius(tokens.button_radius);

        let controls = row![prev_btn, play_btn, next_btn]
            .spacing(8)
            .align_y(Alignment::Center);

        let vol_row = row![
            subnote(tokens, "Vol"),
            themed_slider(tokens, 0.0..=100.0, self.volume, MusicMsg::VolumeChanged)
                .step(2.0_f32)
                .width(Length::Fill),
            subnote(tokens, format!("{:.0}%", self.volume)),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        sys_card(
            tokens,
            column![np_header, meta_row, seek_slider, controls, vol_row].spacing(5),
        )
        .into()
    }

    fn view_context_menu<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        base: Element<'a, MusicMsg>,
        menu: &'a ContextMenuKind,
    ) -> Element<'a, MusicMsg> {
        let dismiss = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
            .on_press(MusicMsg::CloseMenu)
            .on_right_press(MusicMsg::CloseMenu);

        let mut menu_col = column![].spacing(5);
        match menu {
            ContextMenuKind::Playlist(pl) => {
                menu_col = menu_col
                    .push(text(&pl.title).size(tokens.fs(13.0)).color(tokens.fg_main()))
                    .push(Space::new().height(2))
                    .push(
                        plan_fmt_btn(
                            tokens,
                            text("Play Next in Queue").size(tokens.fs(12.0)),
                            false,
                            MusicMsg::QueuePlaylist(pl.url.clone(), PlaylistQueueMode::PlayNext),
                        )
                        .width(Length::Fill),
                    )
                    .push(
                        plan_fmt_btn(
                            tokens,
                            text("Append to End of Queue").size(tokens.fs(12.0)),
                            false,
                            MusicMsg::QueuePlaylist(pl.url.clone(), PlaylistQueueMode::AppendEnd),
                        )
                        .width(Length::Fill),
                    )
                    .push(
                        plan_fmt_btn(
                            tokens,
                            text("Shuffle into Queue").size(tokens.fs(12.0)),
                            false,
                            MusicMsg::QueuePlaylist(pl.url.clone(), PlaylistQueueMode::ShuffleIn),
                        )
                        .width(Length::Fill),
                    );
            }
            ContextMenuKind::Track {
                track,
                is_top100,
                from_queue,
            } => {
                menu_col = menu_col
                    .push(text(&track.title).size(tokens.fs(13.0)).color(tokens.fg_main()))
                    .push(subnote(tokens, &track.uploader))
                    .push(Space::new().height(2));

                if !*from_queue {
                    menu_col = menu_col
                        .push(
                            plan_fmt_btn(
                                tokens,
                                text("Play Next").size(tokens.fs(12.0)),
                                false,
                                MusicMsg::PlayNextTrack(track.clone()),
                            )
                            .width(Length::Fill),
                        )
                        .push(
                            plan_fmt_btn(
                                tokens,
                                text("Add to Queue").size(tokens.fs(12.0)),
                                false,
                                MusicMsg::AddTrackToQueue(track.clone()),
                            )
                            .width(Length::Fill),
                        );
                }

                if *is_top100 {
                    menu_col = menu_col
                        .push(
                            plan_fmt_btn(
                                tokens,
                                text("Move to Top (#1)").size(tokens.fs(12.0)),
                                false,
                                MusicMsg::AddToTop100(track.clone()),
                            )
                            .width(Length::Fill),
                        )
                        .push(
                            plan_fmt_btn(
                                tokens,
                                text("Remove from Top 100").size(tokens.fs(12.0)),
                                false,
                                MusicMsg::RemoveFromTop100(track.id.clone()),
                            )
                            .width(Length::Fill),
                        );
                } else {
                    menu_col = menu_col.push(
                        plan_fmt_btn(
                            tokens,
                            text("Add to Top 100").size(tokens.fs(12.0)),
                            false,
                            MusicMsg::AddToTop100(track.clone()),
                        )
                        .width(Length::Fill),
                    );
                }
            }
        }

        let card = popover_card(tokens, menu_col, 236.0);
        let overlay = container(mouse_area(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Center)
            .align_y(alignment::Vertical::Center);

        stack![base, dismiss, overlay].into()
    }
}

fn tracks_list_id() -> WidgetId {
    WidgetId::new("music-tracks-list")
}

fn playlists_list_id() -> WidgetId {
    WidgetId::new("music-playlists-list")
}

fn queue_list_id() -> WidgetId {
    WidgetId::new("music-queue-list")
}

fn visible_index_range(
    total: usize,
    scroll_y: f32,
    viewport_h: f32,
    pitch: f32,
    overscan: usize,
) -> Range<usize> {
    if total == 0 || pitch <= 0.0 {
        return 0..0;
    }
    let eff_vh = if viewport_h > 1.0 {
        viewport_h
    } else {
        DEFAULT_VIEWPORT_HEIGHT
    };
    let y = scroll_y.max(0.0);
    let first_visible = ((y / pitch).floor() as usize).min(total.saturating_sub(1));
    let visible_rows = ((eff_vh / pitch).ceil() as usize).max(1) + 1;
    let start = first_visible.saturating_sub(overscan);
    let end = (first_visible + visible_rows + overscan).min(total);
    start..end
}

fn prioritized_window_indices(
    total: usize,
    scroll_y: f32,
    viewport_h: f32,
    pitch: f32,
    overscan: usize,
) -> Vec<usize> {
    if total == 0 || pitch <= 0.0 {
        return Vec::new();
    }
    let eff_vh = if viewport_h > 1.0 {
        viewport_h
    } else {
        DEFAULT_VIEWPORT_HEIGHT
    };
    let y = scroll_y.max(0.0);
    let first = ((y / pitch).floor() as usize).min(total.saturating_sub(1));
    let visible_rows = ((eff_vh / pitch).ceil() as usize).max(1) + 1;
    let vis_end = (first + visible_rows).min(total);
    let win_start = first.saturating_sub(overscan);
    let win_end = (vis_end + overscan).min(total);

    let mut out = Vec::with_capacity(win_end - win_start);
    out.extend(first..vis_end);
    out.extend(vis_end..win_end);
    out.extend((win_start..first).rev());
    out
}

fn is_youtube_video_id(id: &str) -> bool {
    let trimmed = id.trim();
    trimmed.len() == 11
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn normalize_thumb_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized = if let Some(rest) = trimmed.strip_prefix("//") {
        format!("https://{}", rest)
    } else {
        trimmed.to_string()
    };
    if normalized.starts_with("http://")
        || normalized.starts_with("https://")
        || normalized.starts_with("file://")
        || normalized.starts_with('/')
    {
        normalized
    } else {
        String::new()
    }
}

fn pick_thumb_from_json_value(val: &serde_json::Value) -> String {
    match val {
        serde_json::Value::String(s) => normalize_thumb_url(s),
        serde_json::Value::Object(map) => {
            if let Some(nested) = map.get("thumbnails") {
                let picked = pick_thumb_from_json_value(nested);
                if !picked.is_empty() {
                    return picked;
                }
            }
            if let Some(url) = map.get("url").and_then(|v| v.as_str()) {
                return normalize_thumb_url(url);
            }
            String::new()
        }
        serde_json::Value::Array(arr) => {
            let mut last_valid = String::new();
            for entry in arr {
                match entry {
                    serde_json::Value::String(s) => {
                        let u = normalize_thumb_url(s);
                        if !u.is_empty() {
                            last_valid = u;
                        }
                    }
                    serde_json::Value::Object(obj) => {
                        let u = obj
                            .get("url")
                            .and_then(|v| v.as_str())
                            .map(normalize_thumb_url)
                            .unwrap_or_default();
                        if !u.is_empty() {
                            let w = obj.get("width").and_then(|v| v.as_u64()).unwrap_or(0);
                            if (100..=544).contains(&w) {
                                return u;
                            }
                            last_valid = u;
                        }
                    }
                    _ => {}
                }
            }
            last_valid
        }
        _ => String::new(),
    }
}

fn extract_thumb_url_from_json(val: &serde_json::Value, video_id: &str) -> String {
    for key in ["thumb_url", "thumbnail", "thumbnails"] {
        if let Some(field) = val.get(key) {
            let picked = pick_thumb_from_json_value(field);
            if !picked.is_empty() {
                return picked;
            }
        }
    }
    if let Some(album_thumbs) = val.get("album").and_then(|a| a.get("thumbnails")) {
        let picked = pick_thumb_from_json_value(album_thumbs);
        if !picked.is_empty() {
            return picked;
        }
    }
    if is_youtube_video_id(video_id) {
        return format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", video_id.trim());
    }
    String::new()
}

fn parse_track_json_line(line: &str) -> Option<TrackItem> {
    let val: serde_json::Value = serde_json::from_str(line).ok()?;
    let mut track: TrackItem = serde_json::from_value(val.clone()).ok()?;
    let norm = normalize_thumb_url(&track.thumb_url);
    track.thumb_url = if !norm.is_empty() {
        norm
    } else {
        extract_thumb_url_from_json(&val, &track.id)
    };
    Some(track)
}

fn normalize_loaded_track_thumb(track: &mut TrackItem) {
    if !track.thumb_url.is_empty() {
        track.thumb_url = normalize_thumb_url(&track.thumb_url);
    }
}

fn lh3_jpeg_fallback(url: &str) -> Option<String> {
    if !url.contains("googleusercontent.com") {
        return None;
    }
    if let Some(prefix) = url.strip_suffix("-rw") {
        return Some(format!("{}-rj", prefix));
    }
    if let Some(pos) = url.rfind("-rw-") {
        let mut out = String::with_capacity(url.len());
        out.push_str(&url[..pos]);
        out.push_str("-rj-");
        out.push_str(&url[pos + 4..]);
        return Some(out);
    }
    None
}

fn push_unique_candidate(out: &mut Vec<String>, candidate: String) {
    if !candidate.is_empty() && !out.iter().any(|existing| existing == &candidate) {
        out.push(candidate);
    }
}

fn resolve_track_thumb_candidates(tr: &TrackItem) -> Vec<String> {
    let mut out = Vec::new();
    let primary = normalize_thumb_url(&tr.thumb_url);
    if !primary.is_empty() {
        push_unique_candidate(&mut out, primary.clone());
        if let Some(jpeg_url) = lh3_jpeg_fallback(&primary) {
            push_unique_candidate(&mut out, jpeg_url);
        }
    }
    if is_youtube_video_id(&tr.id) {
        let vid = tr.id.trim();
        push_unique_candidate(
            &mut out,
            format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", vid),
        );
        push_unique_candidate(
            &mut out,
            format!("https://i.ytimg.com/vi/{}/mqdefault.jpg", vid),
        );
    } else if tr.id.starts_with('/') {
        push_unique_candidate(&mut out, tr.id.clone());
    }
    out
}

fn resolve_playlist_thumb_candidates(pl: &PlaylistItem) -> Vec<String> {
    let mut out = Vec::new();
    let primary = normalize_thumb_url(&pl.thumb_url);
    if !primary.is_empty() {
        push_unique_candidate(&mut out, primary.clone());
        if let Some(jpeg_url) = lh3_jpeg_fallback(&primary) {
            push_unique_candidate(&mut out, jpeg_url);
        }
    }
    let fb = fallback_playlist_thumb(&pl.url, "");
    if !fb.is_empty() {
        push_unique_candidate(&mut out, fb.clone());
        if let Some(jpeg_url) = lh3_jpeg_fallback(&fb) {
            push_unique_candidate(&mut out, jpeg_url);
        }
    }
    if let Some(tracks) = load_cached_tracks(&pl.url) {
        if let Some(first) = tracks.first() {
            for cand in resolve_track_thumb_candidates(first) {
                push_unique_candidate(&mut out, cand);
            }
        }
    }
    out
}

fn effective_playlist_thumb(pl: &PlaylistItem) -> String {
    let norm = normalize_thumb_url(&pl.thumb_url);
    if !norm.is_empty() {
        norm
    } else {
        fallback_playlist_thumb(&pl.url, "")
    }
}

fn effective_track_thumb(tr: &TrackItem) -> String {
    let norm = normalize_thumb_url(&tr.thumb_url);
    if !norm.is_empty() {
        norm
    } else if is_youtube_video_id(&tr.id) {
        format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", tr.id.trim())
    } else if tr.id.starts_with('/') {
        tr.id.clone()
    } else {
        String::new()
    }
}

fn send_mpv_command(cmd: serde_json::Value) {
    let line = cmd.to_string() + "\n";
    if let Ok(mut stream) = UnixStream::connect(MPV_SOCKET) {
        let _ = stream.set_write_timeout(Some(Duration::from_millis(30)));
        let _ = stream.write_all(line.as_bytes());
    }
}

fn query_mpv_f64(prop: &str) -> Option<f64> {
    let mut stream = UnixStream::connect(MPV_SOCKET).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(25)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(25)));
    let cmd = format!("{{\"command\": [\"get_property\", \"{}\"]}}\n", prop);
    stream.write_all(cmd.as_bytes()).ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let val: serde_json::Value = serde_json::from_str(&line).ok()?;
    val.get("data")?.as_f64()
}

fn query_mpv_bool(prop: &str) -> Option<bool> {
    let mut stream = UnixStream::connect(MPV_SOCKET).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(25)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(25)));
    let cmd = format!("{{\"command\": [\"get_property\", \"{}\"]}}\n", prop);
    stream.write_all(cmd.as_bytes()).ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let val: serde_json::Value = serde_json::from_str(&line).ok()?;
    val.get("data")?.as_bool()
}

fn query_mpv_string(prop: &str) -> Option<String> {
    let mut stream = UnixStream::connect(MPV_SOCKET).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(25)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(25)));
    let cmd = format!("{{\"command\": [\"get_property\", \"{}\"]}}\n", prop);
    stream.write_all(cmd.as_bytes()).ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let val: serde_json::Value = serde_json::from_str(&line).ok()?;
    val.get("data")?.as_str().map(|s| s.trim().to_string())
}

fn format_mm_ss(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

fn parse_mm_ss(s: &str) -> Option<Duration> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    match parts.len() {
        2 => {
            let m = parts[0].parse::<u64>().ok()?;
            let sec = parts[1].parse::<u64>().ok()?;
            Some(Duration::from_secs(m * 60 + sec))
        }
        3 => {
            let h = parts[0].parse::<u64>().ok()?;
            let m = parts[1].parse::<u64>().ok()?;
            let sec = parts[2].parse::<u64>().ok()?;
            Some(Duration::from_secs(h * 3600 + m * 60 + sec))
        }
        _ => None,
    }
}

pub fn build() -> Box<dyn DynTabModule> {
    Box::new(MusicTab::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_track(id: &str, title: &str, uploader: &str) -> TrackItem {
        TrackItem {
            id: id.to_string(),
            title: title.to_string(),
            uploader: uploader.to_string(),
            duration_str: "3:00".to_string(),
            thumb_url: String::new(),
            kind: MediaKind::Song,
            list_url: String::new(),
        }
    }

    #[test]
    fn top100_prepends_new_entries_and_evicts_101st() {
        let mut list = Vec::new();
        for i in 1..=100 {
            insert_top100_entry(
                &mut list,
                sample_track(&format!("id_{}", i), &format!("Song {}", i), "Artist"),
            );
        }
        assert_eq!(list.len(), 100);
        assert_eq!(list[0].id, "id_100");
        assert_eq!(list[99].id, "id_1");

        insert_top100_entry(&mut list, sample_track("id_101", "Song 101", "Artist"));
        assert_eq!(list.len(), 100);
        assert_eq!(list[0].id, "id_101");
        assert!(!list.iter().any(|t| t.id == "id_1"));
    }

    #[test]
    fn top100_deduplicates_existing_entry_to_top_and_removes() {
        let mut list = Vec::new();
        insert_top100_entry(&mut list, sample_track("a", "First", "A"));
        insert_top100_entry(&mut list, sample_track("b", "Second", "B"));
        insert_top100_entry(&mut list, sample_track("a", "First", "A"));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "a");
        assert_eq!(list[1].id, "b");

        assert!(remove_top100_entry(&mut list, "a"));
        assert!(!remove_top100_entry(&mut list, "missing"));
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "b");
    }

    #[test]
    fn stratified_shuffle_merge_preserves_all_tracks_and_interleaves() {
        let existing: Vec<TrackItem> = (0..10)
            .map(|i| sample_track(&format!("e_{}", i), &format!("Existing {}", i), "E"))
            .collect();
        let incoming: Vec<TrackItem> = (0..10)
            .map(|i| sample_track(&format!("n_{}", i), &format!("New {}", i), "N"))
            .collect();
        let merged = stratified_shuffle_merge(existing, incoming);
        assert_eq!(merged.len(), 20);
        let ids: HashSet<String> = merged.iter().map(|t| t.id.clone()).collect();
        assert_eq!(ids.len(), 20);
        // Should not have all 10 incoming tracks clumped at the very end
        assert!(merged[..12].iter().any(|t| t.id.starts_with("n_")));
    }

    #[test]
    fn omnibar_search_queries_playlists_and_songs_and_caps_at_eight() {
        let mut stats = MusicStatsData::default();
        for i in 0..6 {
            let tr = sample_track(&format!("s_{}", i), &format!("Midnight Song {}", i), "Artist");
            stats.song_plays.insert(tr.id.clone(), ((10 - i) as u32, tr));
        }
        let pls = (0..5)
            .map(|i| PlaylistItem {
                title: format!("Midnight Mix {}", i),
                url: format!("https://music.youtube.com/playlist?list=PL{}", i),
                thumb_url: String::new(),
                is_album: false,
            })
            .collect();
        let index = MusicSearchIndex {
            stats,
            playlists: pls,
            top100_tracks: vec![sample_track("s3", "Top 100 Midnight", "Artist")],
            cached_tracks: HashMap::new(),
        };

        let matched = query_music_search_index(&index, "midnight");
        assert_eq!(matched.len(), 8);
        assert!(matched.iter().any(|r| r.action_id.starts_with("playlist:")));
        assert!(matched.iter().any(|r| r.action_id.starts_with("song:")));
    }

    #[test]
    fn playlist_cache_path_matches_local_top100_filename() {
        let path = playlist_cache_path(LOCAL_TOP100_URL);
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("local___top_100.json")
        );
    }

    #[test]
    fn thumb_ram_cache_evicts_fifo_at_capacity() {
        let mut cache = ThumbRamCache::with_capacity(2);
        cache.insert("u1".to_string(), make_cached_bg_image(1, 1, vec![0, 0, 0, 255]));
        cache.insert("u2".to_string(), make_cached_bg_image(1, 1, vec![1, 1, 1, 255]));
        assert_eq!(cache.len(), 2);
        cache.insert("u3".to_string(), make_cached_bg_image(1, 1, vec![2, 2, 2, 255]));
        assert_eq!(cache.len(), 2);
        assert!(cache.get("u1").is_none());
        assert!(cache.get("u2").is_some());
        assert!(cache.get("u3").is_some());
    }

    #[test]
    fn thumb_rgba_validation_and_magic_header_reject_corrupt_data() {
        assert!(!has_supported_image_magic(b"<html>404</html>"));
        assert!(!has_supported_image_magic(b"\xff\xd8\xff"));
        assert!(has_supported_image_magic(b"\xff\xd8\xff\xe0\x00\x10JFIF\x00\x01"));
        assert!(has_supported_image_magic(b"\x89PNG\r\n\x1a\n\x00\x00\x00\r"));
        assert!(has_supported_image_magic(b"RIFF\x00\x00\x00\x00WEBP"));

        let valid_rgba = vec![255u8; (THUMB_DECODE_PX * THUMB_DECODE_PX * 4) as usize];
        let invalid_rgb8 = vec![255u8; (THUMB_DECODE_PX * THUMB_DECODE_PX * 3) as usize];
        assert!(validate_rgba_thumb(THUMB_DECODE_PX, THUMB_DECODE_PX, &valid_rgba));
        assert!(!validate_rgba_thumb(THUMB_DECODE_PX, THUMB_DECODE_PX, &invalid_rgb8));
        assert!(!validate_rgba_thumb(0, THUMB_DECODE_PX, &[]));
    }

    #[test]
    fn thumb_url_extraction_handles_ytm_and_ytdlp_shapes_and_hqdefault_fallback() {
        let from_thumb_url = serde_json::json!({
            "id": "dQw4w9WgXcQ",
            "thumb_url": "//lh3.googleusercontent.com/cover=w120-h120-l90-rj"
        });
        assert_eq!(
            extract_thumb_url_from_json(&from_thumb_url, "dQw4w9WgXcQ"),
            "https://lh3.googleusercontent.com/cover=w120-h120-l90-rj"
        );

        let from_thumbnail_str = serde_json::json!({
            "id": "dQw4w9WgXcQ",
            "thumbnail": "https://i.ytimg.com/vi/dQw4w9WgXcQ/sddefault.jpg"
        });
        assert_eq!(
            extract_thumb_url_from_json(&from_thumbnail_str, "dQw4w9WgXcQ"),
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/sddefault.jpg"
        );

        let from_thumbnails_arr = serde_json::json!({
            "thumbnails": [
                {"url": "https://example.com/60.jpg", "width": 60},
                {"url": "https://example.com/226.jpg", "width": 226},
                {"url": "https://example.com/1200.jpg", "width": 1200}
            ]
        });
        assert_eq!(
            extract_thumb_url_from_json(&from_thumbnails_arr, "dQw4w9WgXcQ"),
            "https://example.com/226.jpg"
        );

        let from_nested_thumbnails = serde_json::json!({
            "thumbnails": {
                "thumbnails": [
                    {"url": "//example.com/nested.jpg", "width": 320}
                ]
            }
        });
        assert_eq!(
            extract_thumb_url_from_json(&from_nested_thumbnails, "dQw4w9WgXcQ"),
            "https://example.com/nested.jpg"
        );

        let from_album_thumbs = serde_json::json!({
            "album": {
                "thumbnails": [
                    {"url": "https://example.com/album_180.jpg", "width": 180}
                ]
            }
        });
        assert_eq!(
            extract_thumb_url_from_json(&from_album_thumbs, "dQw4w9WgXcQ"),
            "https://example.com/album_180.jpg"
        );

        let empty_meta = serde_json::json!({"id": "dQw4w9WgXcQ"});
        assert_eq!(
            extract_thumb_url_from_json(&empty_meta, "dQw4w9WgXcQ"),
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"
        );
    }

    #[test]
    fn track_thumb_candidates_include_jpeg_and_ytimg_fallbacks() {
        let mut tr = sample_track("dQw4w9WgXcQ", "Song", "Artist");
        tr.thumb_url = "https://lh3.googleusercontent.com/abc=w226-h226-l90-rw".to_string();
        let cands = resolve_track_thumb_candidates(&tr);
        assert_eq!(
            cands,
            vec![
                "https://lh3.googleusercontent.com/abc=w226-h226-l90-rw".to_string(),
                "https://lh3.googleusercontent.com/abc=w226-h226-l90-rj".to_string(),
                "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg".to_string(),
                "https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg".to_string(),
            ]
        );

        let empty_tr = sample_track("dQw4w9WgXcQ", "Song", "Artist");
        assert_eq!(
            resolve_track_thumb_candidates(&empty_tr),
            vec![
                "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg".to_string(),
                "https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg".to_string(),
            ]
        );

        let local_tr = sample_track("/home/user/Music/song.flac", "Local", "Artist");
        assert_eq!(
            resolve_track_thumb_candidates(&local_tr),
            vec!["/home/user/Music/song.flac".to_string()]
        );
    }

    #[test]
    fn virtual_window_prioritizes_visible_rows_across_large_playlist() {
        let total = 650;
        let top_win = visible_index_range(total, 0.0, 600.0, TRACK_ROW_PITCH, THUMB_OVERSCAN_ROWS);
        assert_eq!(top_win.start, 0);
        assert!(top_win.end > 10 && top_win.end < 40);

        let mid_scroll = 20_000.0;
        let mid_win =
            visible_index_range(total, mid_scroll, 600.0, TRACK_ROW_PITCH, THUMB_OVERSCAN_ROWS);
        assert!(mid_win.start > 250);
        assert!(mid_win.end > 320);

        let prio = prioritized_window_indices(
            total,
            mid_scroll,
            600.0,
            TRACK_ROW_PITCH,
            THUMB_OVERSCAN_ROWS,
        );
        let first_vis = (mid_scroll / TRACK_ROW_PITCH).floor() as usize;
        assert_eq!(prio[0], first_vis);
        assert!(prio.contains(&mid_win.start));
        assert!(prio.contains(&(mid_win.end - 1)));
        let unique: HashSet<usize> = prio.iter().copied().collect();
        assert_eq!(unique.len(), mid_win.len());

        let bottom_win = visible_index_range(
            total,
            (total as f32) * TRACK_ROW_PITCH,
            600.0,
            TRACK_ROW_PITCH,
            THUMB_OVERSCAN_ROWS,
        );
        assert_eq!(bottom_win.end, total);
        assert!(bottom_win.start < total - 1);
    }

    #[test]
    fn thumb_scheduler_enforces_concurrency_dedups_and_drains_without_stalling() {
        let now = Instant::now();
        let mut sched = ThumbFetchScheduler::new(3, Duration::from_secs(20));
        let mut cache = ThumbRamCache::with_capacity(32);
        cache.insert("u0".to_string(), make_cached_bg_image(1, 1, vec![0, 0, 0, 255]));

        let desired: Vec<ThumbFetchRequest> = vec![
            ThumbFetchRequest {
                key: "u0".to_string(),
                candidates: vec!["u0".to_string()],
            },
            ThumbFetchRequest {
                key: "u1".to_string(),
                candidates: vec!["u1".to_string()],
            },
            ThumbFetchRequest {
                key: "u1".to_string(),
                candidates: vec!["u1".to_string()],
            },
            ThumbFetchRequest {
                key: "u2".to_string(),
                candidates: vec!["u2".to_string()],
            },
            ThumbFetchRequest {
                key: "u3".to_string(),
                candidates: vec!["u3".to_string()],
            },
            ThumbFetchRequest {
                key: "u4".to_string(),
                candidates: vec!["u4".to_string()],
            },
            ThumbFetchRequest {
                key: "u5".to_string(),
                candidates: vec!["u5".to_string()],
            },
            ThumbFetchRequest {
                key: "u6".to_string(),
                candidates: vec!["u6".to_string()],
            },
            ThumbFetchRequest {
                key: "u7".to_string(),
                candidates: vec!["u7".to_string()],
            },
            ThumbFetchRequest {
                key: "u8".to_string(),
                candidates: vec!["u8".to_string()],
            },
            ThumbFetchRequest {
                key: "u9".to_string(),
                candidates: vec!["u9".to_string()],
            },
        ];

        let mut completed = Vec::new();
        let mut batch = sched.plan_batch(&desired, &cache, now);
        assert_eq!(batch.len(), 3);
        assert_eq!(
            batch.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
            vec!["u1", "u2", "u3"]
        );

        let mut pending = batch;
        while !pending.is_empty() {
            let done = pending.remove(0);
            sched.on_finished(&done.key, true, now);
            cache.insert(
                done.key.clone(),
                make_cached_bg_image(1, 1, vec![1, 2, 3, 255]),
            );
            completed.push(done.key);
            batch = sched.plan_batch(&desired, &cache, now);
            pending.extend(batch);
            assert!(pending.len() <= 3);
        }

        assert_eq!(completed.len(), 9);
        assert!(sched.plan_batch(&desired, &cache, now).is_empty());
    }

    #[test]
    fn thumb_scheduler_does_not_poison_cache_and_retries_on_revisit_or_cooldown() {
        let t0 = Instant::now();
        let cooldown = Duration::from_secs(20);
        let mut sched = ThumbFetchScheduler::new(3, cooldown);
        let cache = ThumbRamCache::with_capacity(16);

        let row_req = vec![ThumbFetchRequest {
            key: "u_fail".to_string(),
            candidates: vec!["u_fail".to_string()],
        }];
        let other_req = vec![ThumbFetchRequest {
            key: "u_other".to_string(),
            candidates: vec!["u_other".to_string()],
        }];

        let first = sched.plan_batch(&row_req, &cache, t0);
        assert_eq!(first.len(), 1);
        sched.on_finished("u_fail", false, t0);
        assert!(cache.get("u_fail").is_none());

        // While still visible within cooldown, do not spin in a tight retry loop.
        assert!(sched.plan_batch(&row_req, &cache, t0 + Duration::from_secs(1)).is_empty());

        // Scroll away so u_fail leaves the visible set, then revisit it -> immediate retry.
        let away = sched.plan_batch(&other_req, &cache, t0 + Duration::from_secs(2));
        assert_eq!(away.len(), 1);
        sched.on_finished("u_other", true, t0 + Duration::from_secs(2));
        let revisited = sched.plan_batch(&row_req, &cache, t0 + Duration::from_secs(3));
        assert_eq!(revisited.len(), 1);

        // Fail again, wait out cooldown -> retries cleanly.
        sched.on_finished("u_fail", false, t0 + Duration::from_secs(3));
        let after_cooldown = sched.plan_batch(&row_req, &cache, t0 + Duration::from_secs(24));
        assert_eq!(after_cooldown.len(), 1);

        // Explicit reset_failures also allows immediate retry.
        sched.on_finished("u_fail", false, t0 + Duration::from_secs(24));
        sched.reset_failures();
        let after_reset = sched.plan_batch(&row_req, &cache, t0 + Duration::from_secs(25));
        assert_eq!(after_reset.len(), 1);
    }
}
