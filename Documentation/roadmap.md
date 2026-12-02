# Roadmap

| Priority | Tier | Status | Feature | Depends On | Rationale |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **1** | Tier 1 | **Done (v5)** | Native Notification Daemon & Actionable Notification Center | — | Replaces a mandatory external daemon (`swaync`/`dunst`/`mako`), unifies desktop UX, and adds high-value daily tools (2FA copy, DND). |
| **2** | Tier 1 | **Done (v5)** | Unified Theme & Shader Inheritance for All Floating Widgets | — | Routes every standalone layer-shell window (`stickies.rs`, `osd.rs`, `polkit.rs`, `media_popout.rs`, and notifications) through one shared Style Package CSS, `ColorGradeBin`, and GLSL shader pipeline with `0 Hz` idle overhead. |
| **3** | Tier 2 | **Done (v5)** | Music Tab QoL: Quick Like Button, Run Omnibar Search & Local Top 100 | — | Fast, self-contained daily-driver upgrade leveraging existing `ytmusicapi` auth, core's `SearchRegistry`, and a local cache-only Top 100 playlist. |
| **4** | Tier 2 | **Done (v5)** | Native `Alt+Tab` Window Switcher / Overview | Priority 2 (Done) | Replaces external Hyprland switchers with a fast, fully themed `Layer::Overlay` window switcher over the existing single-instance D-Bus CLI. |
| **5** | Tier 2 | **Done (v5)** | Built-In Audio Equalizer & Per-App Sink Routing | — | Expands `System -> Sound` (`pactl`) with PipeWire parametric EQ presets and automatic per-application output routing. |
| **6** | Tier 3 | Planned | Native Wayland Lockscreen | Priority 2 (Done) | Replaces `hyprlock`/`swaylock` with a built-in `ext-session-lock-v1` lockscreen reusing `polkit.rs` PAM auth and Style Package shaders. |

---

# Tier 1: Core Roadmap

## 1. Native Notification Daemon & Actionable Notification Center (Implemented in v5)

### Basic Explanation

Replaces external notification daemons (`swaync`, `dunst`, `mako`) with a built-in Freedesktop notification daemon (`src/notifications.rs`) directly inside `lily-dashboard`. Floating toast popouts (`lily-notifications`) and the Notification Center (`lily-notification-center`) automatically inherit the active Style Package, `@define-color` palette, fonts, shaders, and Hyprland blur, while keeping recent notifications in RAM with interactive action buttons, Do Not Disturb controls, per-app muting, and one-click 2FA/OTP code copying.

### Shipped Implementation

* **D-Bus Service (`org.freedesktop.Notifications`)**:
  * Claims `org.freedesktop.Notifications` on the session bus via `zbus` (`RequestNameFlags::DoNotQueue`) when `tools.notification_daemon` is `"native"`, with clean conflict reporting and fallback support for `swaync`, `dunst`, and `mako` via `tray.rs` and `System -> Settings`.
  * Implements `GetCapabilities`, `GetServerInformation`, `Notify`, `CloseNotification`, `NotificationClosed`, and `ActionInvoked`, including `replaces_id`, urgency levels (`low`, `normal`, `critical`), `image-data`/`icon_data` RGBA conversion, `image-path`, `app_icon`, HTML/markup sanitization, and `resident`/`transient`/`suppress-sound` hints.
* **Toast Layer-Shell Surface (`lily-notifications`, `Layer::Overlay`)**:
  * Anchored at a configurable screen corner (`top-right`, `top-left`, `bottom-right`, `bottom-left`), wrapped in `shaders::wrap_floating_surface`, with per-toast `surface.set_input_region()` click-through for empty gaps, hover-to-pause timeout, click-to-act/dismiss, and urgency sound events (`notif_low`, `notif_normal`, `notif_critical` in `sounds.rs`).
* **Notification Center & Low-SSD-Wear Storage (`lily-notification-center`, `--notifications`, `--dnd`)**:
  * Stores notification history strictly in a bounded RAM `VecDeque` ring buffer (default 100 items, zero disk writes), grouped by `app_name` with per-app mute toggles, DND toggle, group/full clear, and 4–8 digit 2FA/OTP detection with one-click `wl-copy`.

---

## 2. Unified Theme & Shader Inheritance for All Floating Widgets (Implemented in v5)

### Basic Explanation

Every standalone floating layer-shell window—**Sticky Notes** (`lily-sticky`), **OSD** (`lily-osd`), **Polkit Modal** (`lily-polkit`), **Media Popout** (`lily-media-popout`), workspace hover previews, **Notification Toasts** (`lily-notifications`), and **Notification Center** (`lily-notification-center`)—inherits the full active Style Package (CSS classes, live `@define-color` variables, GSK `ColorGradeBin`, and optional GLSL shaders) with `0 Hz` idle GPU usage when hidden or collapsed.

### Shipped Implementation

* **Shared Floating Surface Wrapper (`src/shaders.rs`, `src/module_api.rs`)**:
  * Added `shaders::wrap_floating_surface(window, content, FloatingSurfaceOpts)` returning `FloatingSurfaceHandle`, with `ModuleContext::wrap_with_style_shaders_opts` delegating directly to it.
* **`0 Hz` Idle Guarantee**:
  * Binds each host's shader `FrameClock` strictly to `map`/`unmap` and active state (`set_overlay_host_active`), keeping unmapped OSDs, closed stickies, hidden notifications, and the collapsed `media_popout` 6px edge sliver at `0 Hz` GPU usage.
* **Consistent CSS Surface Contracts (`src/main.rs`)**:
  * Applies `.layout-block` and `.floating-surface` (plus `.floating-surface-clip` rounded clipping and widget classes `.osd-card`, `.sticky-card`, `.polkit-card`, `.media-popout-card`, `.media-popout-pill`, `.notif-toast`, `.notif-center-card`) across all floating surfaces.
  * Computes palette-blended pastel `.sticky-tint-0..4` backgrounds over `@bg_main` at `glass_opacity` so light and dark themes keep contrast.

---

# Tier 2: Daily-Driver Expansion

## 3. Music Tab QoL: Quick Like Button, Run Omnibar Search & Local Top 100 (Implemented in v5)

### Basic Explanation

Adds a one-click **Like** button to the Music player dock to rate the currently playing track on YouTube Music without opening a browser, wires `music.rs` into the `Run` omnibar so cached playlists, Top 100 entries, and top songs can be searched and launched via `m <query>`, and provides a strictly local cache-only **Top 100 (Local)** playlist managed via right-click menus.

### Shipped Implementation

* **Quick Like (`YTM_BRIDGE_PY` & `modules/music.rs`)**:
  * Added `rate` mode to `YTM_BRIDGE_PY` calling `yt.rate_song(videoId, "LIKE" | "INDIFFERENT")` using the existing `auth.json` session on a background thread, with optimistic UI feedback (`󰋑` / `󰋕`) and rollback on failure in `player_dock`.
* **Run Omnibar Provider (`@dash-hooks: search`, `modules/music.rs`)**:
  * Implemented `pub fn register_search(ctx: &ModuleContext)` with prefixes `["m", "m:"]` backed by an off-main-thread `MUSIC_SEARCH_INDEX` (reading `music_stats.json`, `playlists_meta.json`, local Top 100, and cached playlists) without eagerly constructing the Music widget tree.
  * Selecting a song or playlist switches to the `music` tab and triggers immediate playback via `EventBus` custom topic `"music:omnibar"` and `PENDING_OMNIBAR_ACTION`.
* **Local Cache-Only Top 100 Playlist (`modules/music.rs`)**:
  * Pinned **Top 100 (Local)** (`local://top-100`) at the top of the Playlists tab, stored strictly in `~/.config/lily-dashboard/music_cache/` with zero remote network sync.
  * Right-clicking any song row (in playlists, search, home, or queue) offers **Add to Top 100**, prepending/moving the song to index `0` and evicting entry `101` when the list exceeds 100 tracks; inside Top 100, right-click also offers **Move to Top (#1)** and **Remove from Top 100**.

---

## 4. Native `Alt+Tab` Window Switcher / Overview (Implemented in v5)

### Basic Explanation

Adds a fast, keyboard-driven window switcher (`src/switcher.rs`, `lily-switcher`) triggered via single-instance CLI (`--switcher`, `--switcher-prev`) that displays open windows across workspaces in a centered `Layer::Overlay` grid, inheriting the active Style Package, `@define-color` palette, GSK color grading, and GLSL shaders with `0 Hz` idle overhead when hidden.

### Shipped Implementation

* **Hyprland IPC & Single-Instance Trigger (`src/switcher.rs`, `src/main.rs`)**:
  * Queries `hyprctl clients -j`, `hyprctl activewindow -j`, and `hyprctl activeworkspace -j` on open, filtering mapped windows and ordering by active state and `focusHistoryID`.
  * Focuses and closes windows via `config::hypr_focus_window` and `config::hypr_close_window` (supporting both Hyprlua `hl.dsp.focus` / `hl.dsp.window.close` and classic Hyprland) after releasing `KeyboardMode::Exclusive`, with quick-bind shortcuts in `System -> Keybinds`.
* **Overlay Surface & Keyboard Grab (`src/switcher.rs`)**:
  * Reuses `shaders::wrap_floating_surface` with `Layer::Overlay`, `KeyboardMode::Exclusive`, RAM-cached `gio::AppInfo::commandline()` icons with monochrome Nerd Font fallback (`󰖯`), and active-monitor binding.
  * Supports `Tab` / `Shift+Tab` cycling, 2D Vim `h`/`j`/`k`/`l` and arrow movement, `1`–`9` direct focus, instant type-to-filter (`/` or printable keys), workspace scope toggle (`All WS` / `Current WS`), `Enter`/`Space` confirmation, `Delete` window close, and a header `Stay Open` (default) / `Release Alt` mode toggle (`switcher.confirm_on_alt_release`).

---

## 5. Built-In Audio Equalizer & Per-App Sink Routing (Implemented in v5)

### Basic Explanation

Upgrades `System -> Sound` (`modules/system/audio.rs`) and adds `src/audio_ctl.rs` with an opt-in 6-band PipeWire parametric equalizer (`Flat`, `Bass Boost`, `Vocal`, `Night Mode`, `Clarity`, `V-Shape`, plus custom saved curves) and automatic per-application audio sink routing rules.

### Shipped Implementation

* **PipeWire Filter-Chain EQ (`src/audio_ctl.rs`, `modules/system/audio.rs`)**:
  * Spawns an opt-in PipeWire `libpipewire-module-filter-chain` virtual sink (`lily-eq-sink` -> `lily-eq-output`) from an ephemeral tmpfs config (`$XDG_RUNTIME_DIR/lily-dashboard-eq.conf`) with self-loop prevention and configurable physical target output.
  * Adjusts all 6 biquad band gains (`60Hz`–`10kHz`, `-12` to `+12` dB) live via `pw-cli set-param <id> Props` using a recessed vertical fader rack (`+12` / `0` / `-12` dB ruler, `0` dB detent ticks, active-highlighting dB badges, double-click reset to `0.0` dB) with coalesced slider updates and disk writes (`config.json`). All sliders across `System` tabs disable wheel-scroll adjustment so scrolling through settings never changes values accidentally.
* **Automatic Stream Routing (`src/audio_ctl.rs`, `modules/system/audio.rs`)**:
  * Runs an event-driven `pactl subscribe` watcher (active only when at least one enabled `AppAudioRoute` exists) that detects `sink-input` events and moves matching `application.process.binary` / `application.name` streams to their pinned sink without overriding manual moves on active streams.
  * Adds per-stream output sink pickers, one-click `Pin Rule` / `Pinned` toggles, and an `AUTO-ROUTING RULES` manager with `Apply Now` and custom rule creation.

---

# Tier 3: Long-Term

## 6. Native Wayland Lockscreen

### Basic Explanation

Replace external lockscreens (`hyprlock`, `swaylock`) with a built-in Wayland lockscreen that displays the clock, media controls, and active Style Package shaders/theming across all monitors.

### In-Depth Technical Explanation

* **Wayland Session Lock (`ext-session-lock-v1`)**:
  * Lock all active outputs via `ext-session-lock-v1` (with graceful fallback/recovery handling so a crash never leaves the session unreachable).
* **Shared Auth & Styling**:
  * Reuse the PAM authentication transport and immediate password zeroization from `polkit.rs`, and render the lock UI through the unified `shaders.rs` and `themes.rs` pipeline.