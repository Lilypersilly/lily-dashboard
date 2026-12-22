# lily-iced-spike

A native Wayland layer-shell dashboard for Hyprland written in Rust with **Iced** (`0.14.0`), **`wgpu`**, and **`iced_exwlshell`** (`0.21.4`).

It replaces Waybar (workspaces, proportional window layout mini-map, D-Bus SNI system tray, battery, clock, weather) and bundles a built-in Freedesktop notification daemon & actionable notification center, native `Alt+Tab` window switcher, PipeWire 6-band equalizer & per-app sink router, `.desktop` app launcher, clipboard manager, Polkit authentication agent, system settings suite, systemd service manager, live process monitor, removable USB drive manager, scientific graphing calculator, YouTube Music client, movable/pinnable sticky notes, plans/notes editor, calendar, timers & process watchers, `rclone` uploader, password list, and encrypted `.lilar` file locker into a single multi-window process.

It shares **100% on-disk compatibility** with `~/.config/lily-dashboard/` (`config.json`, `themes/*.json`, `styles/<stylename>/`, `modules/*.json`, `popouts.json`) while running cleanly side-by-side with the legacy GTK4 build under its own layer-shell namespace (`lily-iced-dashboard`) and D-Bus service (`com.lily.dashboard.iced`).

## How it works

- **Native monitor-Hz smoothness & adaptive blur**: Drawer open/close, edge handle hover, tab content, detail-pane slide, and detail content transitions run on `iced::window::frames()` with `cubic_bezier_ease_out` while animating. During panel slides, `blur_rects()` withholds moving-panel compositor blur until `drawer_progress` settles (`>= 0.999`) and `region_settled` updates `BlurOption::Region` rounded-corner strips (`core::blur`), avoiding ghost blur trails behind sliding glass.
- **Strict `0 Hz` idle (`Subscription::none()`)**: When the drawer is closed (or settled) and shaders, reloads, and pop-out drags are inactive, `LilyIcedApp::subscription()` mounts no animation frames and no shader timers. Idle tabs (`Timers`, `Tasks`, `Services`, `Favorites`, `System`), `WeatherState`, `TrayState`, `osd`, `polkit`, `notifications`, and `media_popout` return `Subscription::none()` or park event streams on a `Condvar`/channel until active.
- **Zero-idle micro-animation engine (`src/style/motion.rs`, `src/widgets/`)**: Widget-local `MotionValue` / `AnimFloat` primitives advance on `window::Event::RedrawRequested(now)` and snap to `0 Hz` idle once settled. Includes `GlidingIndicator` (sidebar tabs ~120ms, workspace pills ~115ms, `Run`/`Clipboard` keyboard selection ~85ms with instant snap on filter/list reset, horizontal/grid segmented pickers ~120ms), `AnimatedToggler`, `Revealer` + `AnimatedChevron`, `ConfirmPulse`, `FadeInImage`, `SmoothBar` / `SmoothScrubber`, tight interpolated mouse-wheel scrolling (`ScrollDelta::Lines` exponential decay; `ScrollDelta::Pixels` 1:1) with fading overlay scrollbars, smooth notification toast reflow, and subtle ~100ms tab/`System` sub-page content crossfade (`SlideOffset::opacity`, preserving `Run`'s input widget-tree stability).
- **Single instance & CLI control**: Registers `com.lily.dashboard.iced` (`/com/lily/dashboard/Iced`, interface `com.lily.dashboard.Iced`) on the session bus via `zbus 5`. Re-invoking the binary forwards flags over D-Bus without spawning a second process:
  - `--toggle` (default when launched with no arguments), `--open`, `--close`
  - `--tab <id>`, `--shell <id|default>`, `--theme <key>` (with optional `--dash-only`)
  - `--osd <kind> [value]` (`volume`, `brightness`, `mic`, `capslock`)
  - `--notifications` (toggle Notification Center), `--dnd` (toggle Do Not Disturb)
  - `--switcher [next|prev|close]`, `--switcher-prev`
  While open, supports `Esc` to close, `Ctrl+1..9` / `Alt+1..9` tab jumping, and 2D Modal Vim navigation (`src/chrome/vim.rs`: `j`/`k`/`h`/`l`, `H`/`L` panes, `J`/`K` tabs, `gg`/`G`, `/` & `i`, `m` context menu, customizable binds).
- **Unified & floating `.layout` presets + `WlRegion` click-through**: Includes 4 built-in presets (`Classic Sidebar`, `Top Command Bar`, `Centered Dossier`, `Floating HUD`) in `src/core/layout.rs`, plus style-linked or unlinked `<stylename>.layout` files watched live via `notify`. In `Classic Sidebar`, all islands form a clean unified silhouette; in floating/custom layouts, every island is an independent floating card with `container::transparent` gaps. `apply_input_region_task()` updates `SetInputRegion` and `KeyboardInteractivity` (`OnDemand` when open, `None` when closed over empty space) so gaps and idle screen space stay click-through.
- **Standalone layer-shell surfaces & runtime compositor blur**: Multi-window `iced_exwlshell::daemon` manages `WindowKind::{MainDashboard, FloatingSurface, StandaloneTabPopout}` across:
  - `lily-iced-dashboard` (main dashboard stage)
  - `lily-iced-popout` (standalone detached tabs)
  - `lily-iced-media-popout` (bottom-right MPRIS sliver -> hover pill -> cover-art card)
  - `lily-iced-notifications` & `lily-iced-notification-center` (`org.freedesktop.Notifications` corner toasts + RAM-only grouped center with 2FA/OTP `wl-copy`)
  - `lily-iced-osd` (click-through `Layer::Overlay` volume/brightness/mic/Caps Lock pill)
  - `lily-iced-polkit` (`org.freedesktop.PolicyKit1.AuthenticationAgent` modal via `/run/polkit/agent-helper.socket` + `polkit-agent-helper-1` fallback with immediate password zeroization)
  - `lily-iced-switcher` (centered `Layer::Overlay` `Alt+Tab` window grid with `KeyboardInteractivity::Exclusive`, type-to-filter, `All WS`/`Current WS`, `Stay Open`/`Release Alt`, `1..9`, `Delete`)
  - `lily-iced-sticky` (floating notes with typing + `StickyDrawCanvas` freehand drawing, 5 pastel tints, 4-corner resize)
  `core::blur::apply_surface_blur()` applies runtime Hyprlua (`hl.layer_rule`) or classic Hyprland (`hyprctl --batch` `layerrule`) blur rules with `ignore_alpha = 0.25` without ever modifying `~/.config/hypr/*.lua` or `hyprland.conf`, paired unconditionally with rounded-strip `ext-background-effect-v1` `BlurOption::Region` (`rounded_rect_to_region_strips`) for Hyprland 0.56+ compatibility.
- **Movable & pinnable pop-out windows (`src/surfaces/popout.rs`)**: Right-click any tab (or create sticky notes) to detach it into a movable, pinnable layer-shell window (`PopoutWindowState`). Left-dragging `PopoutDragHandle` tracks Hyprland's `.socket.sock` `cursorpos` (with surface-local delta fallback) and clamps to monitor bounds; `popout_pin_btn` (`󰐃` / `󰤰`) toggles `PopoutVisibility` (`user_open && (pinned || dashboard_open)`): pinned pop-outs remain visible when the dashboard closes, while unpinned pop-outs fade out (~100ms + 4px settle) on close and restore at their saved position in `~/.config/lily-dashboard/popouts.json` when reopened. (`media_popout` intentionally stays anchored, non-movable, and non-pinnable.)
- **Real `.desktop` app launcher & `SearchRegistry` omnibar**: `modules/launcher.rs` scans XDG `.desktop` entries (25s RAM cache), decodes `.png`/`.svg`/`.svgz`/`.xpm`/`.ico` theme icons strictly in RAM (`src/core/icons.rs`), supports pinning, binary page-cache preloading, inline `= math` evaluation (`wl-copy`), per-workspace launch, and cross-module omnibar search (`tab `, `c ` / `clip `, `m ` / `m:`, `app `).
- **Clock-to-calendar wiring & anchored weather widget (`src/chrome/weather.rs`)**: Minute-boundary clock where left-clicking opens the `Calendar` tab (or spawns `tools.clock_click_cmd` when `clock_click_mode == "custom"`) and right-clicking always opens `Calendar`. Paired with a compact Open-Meteo weather badge that opens an anchored `stack!` forecast and city-search popover wrapped in active style shaders.
- **Style packs (`.css`, `.sounds`, `.layout`, `shaders/`), live CSS & font previews, and global scaling**:
  - Folder-based packs in `~/.config/lily-dashboard/styles/<stylename>/` hot-reload live via `notify` (`src/style/watcher.rs`). Pure-Rust CSS parsing (`src/style/css.rs`) and `StyledFrame` (`src/style/frame.rs`) render all 17 `@define-color` variables, linear gradients, per-side borders, inset/outer shadows, and cached `url(...)` images, alongside Tier 2 compiled `@dash-kind: theme` (`ThemeModule`) packs.
  - `System -> Styling` renders live per-pack CSS button previews (`build_style_pack_preview` / `style_pack_preview_btn`) styled directly from each pack's `.css` rules.
  - Bundles **Josefin Sans** (auto-installed to `~/.local/share/fonts/lily-dashboard/`) and provides a live installed-font picker (`config::list_installed_fonts()`) rendering each font in its own typeface, paired with global `Surface Opacity` (`30%`–`100%`), `Rounding Scale` (`0%`–`150%`), and `Font Scale` (`75%`–`150%`, applied globally via `StyleTokens::fs()` and `StyleTokens::row_h()`).
- **Linked / unlinked WGSL & GLSL->WGSL style shaders & color grading (`src/shader/`)**:
  - Supports native WGSL (`shaders/backdrop.wgsl`, `shaders/overlay.wgsl`, with built-in Aurora Grid fallback) and legacy `.frag` GLSL fragment shaders translated at runtime via `naga` (`src/shader/glsl.rs`). Can be linked to the active style or unlinked in `System -> Styling`, and wraps both main islands and popups/popovers/floating surfaces via `wrap_element_with_style_shaders` / `wrap_popover_with_style_shaders` with per-corner rounded SDF clipping, `Surface Opacity` alpha attenuation, and sRGB-to-linear brightness parity (`wrap_wgsl_composite`).
  - Left-clicking inside the main dashboard or any shaded secondary/pop-out window triggers `Message::ShaderClickPulse` (`listen_shader_click` -> `ShaderClock::trigger_pulse(1.0)`), driving `u_event_pulse` (`1.0 -> 0.0`) paired with local `u_mouse` UV for global click-reactive ripples.
  - `shaders/grade.conf` and 9 presets (`Style Default`, `Off`, `Phosphor Green`, `Amber CRT`, `Sepia`, `High Contrast`, `Monochrome`, `Cyber Cool`, `Warm Film`) apply `ColorGradeMatrix` directly to `StyleTokens` and shader palette uniforms with zero extra GPU pass. (Whole-UI offscreen `post.frag` / `post.wgsl` is deferred.)
- **Hyprland IPC (`core::config::is_hyprlua()`)**: Runtime blur, border styling (`{ colors = { ... }, angle = ... }` in Hyprlua vs. `"rgba(...) rgba(...) <deg>deg"` in classic Hyprland), per-monitor scaling, and per-device input controls branch via `is_hyprlua()` and save overrides in `config.json` without editing `~/.config/hypr/*.lua` or `hyprland.conf`.
- **Modular drop-in tabs, `@dash-kind: shell` & `/proc` RSS-tracked `Reload Dashboard`**:
  - Drop single-file (`modules/<name>.rs`) or folder (`modules/<name>/mod.rs`) modules into `modules/` with optional `// Dashpendencies:` headers. `src/core/module_loader.rs` verifies official modules against `OFFICIAL_MODULE_HASHES`, prompts via an inline `stack!` modal for untrusted/modified modules (`trusted_modules.json`), merges dependencies into `Cargo.toml`, regenerates `src/modules_gen.rs`, and rolls back cleanly on build failure (logging to `/tmp/lily-reload.log`).
  - **Reload Dashboard** tracks live `/proc/<pid>` build telemetry across `cargo build --release` in 3 rustc phases (`Check → Optimize → Link`) via a 3-segment pill showing `<Step> <step>% • <total>%` (`ReloadProgressTracker`, caching per-step peak RSS at `$XDG_DATA_HOME/lily-dashboard/iced_reload_peak_rss.json`) and performs a seamless `exec` restart (`LILY_ICED_RELOAD=1`).
- **Low SSD wear**: Clipboard normal history, notification ring buffer, `.desktop` icon cache, and wallpaper thumbnails stay strictly in RAM; decrypted locker previews use `/dev/shm/lily-locker`; PipeWire EQ config uses `$XDG_RUNTIME_DIR/lily-dashboard-eq.conf`; `ModuleStorage` and popout/sticky saves debounce writes (900ms) with atomic rename and `flush()` on shutdown; `Favorites` flushes `ignore.json` at most every 60s.

## Code layout (`src/` & `modules/`)

| File / Directory | What it does |
| --- | --- |
| `src/main.rs` | Single-instance boot, multi-window `iced_exwlshell::daemon` (`MainDashboard`, `FloatingSurface`, `StandaloneTabPopout`), `.layout` & `@dash-kind: shell` stage, `WlRegion` input & blur dispatch, `stack!` overlays, monitor-Hz transitions, Vim/shortcut routing, and RSS-tracked `Reload Dashboard`. |
| `src/modules_gen.rs` | Deterministically generated module registry emitted by `core::module_loader` from `modules/*.rs` and `modules/<name>/mod.rs`. |
| `src/core/config.rs` | `~/.config/lily-dashboard/config.json` loader/saver, Hyprlua vs. classic Hyprland IPC helpers (`is_hyprlua()`), bundled `Josefin Sans` installer, installed font scanner, style package discovery, and tool/theme/layout settings. |
| `src/core/blur.rs` | Runtime compositor blur (`hl.layer_rule` / `hyprctl --batch` `layerrule`) + rounded-strip `ext-background-effect-v1` `BlurOption::Region` generator. |
| `src/core/dbus.rs` | `zbus 5` single-instance CLI receiver (`com.lily.dashboard.iced`) and startup/live flag parser. |
| `src/core/events.rs` | Elm-friendly `EventBus` queue (`CoreEvent`, `BusEvent::{Core, Custom}`). |
| `src/core/icons.rs` | Pure-Rust `.desktop` / icon-theme path resolver and RAM-only `CachedBgImage` decoder (`magick` / `rsvg-convert` / `ffmpeg`). |
| `src/core/layout.rs` | Plain-English `.layout` parser, cycle validator, 2D constraint solver, `Classic Sidebar` + 3 built-in presets, and Classic fallback. |
| `src/core/module.rs` | `TabModule`, `OverlayModule`, `ShellModule`, `ThemeModule`, `Dyn*` traits, `ModuleContext`, `ShellContext`, `ShellHandle`, `SearchRegistry`, `wrap_element_with_style_shaders`, and zeroize helpers. |
| `src/core/module_loader.rs` | `modules/` scanner, recursive SHA-256 `OFFICIAL_MODULE_HASHES` verifier, `trusted_modules.json`, `Dashpendencies` merger + rollback, `modules_gen.rs` codegen, `/proc` RSS tracker, and `exec` reloader. |
| `src/core/audio_ctl.rs` | Opt-in 6-band PipeWire `libpipewire-module-filter-chain` virtual EQ (`$XDG_RUNTIME_DIR/lily-dashboard-eq.conf`, `pw-cli set-param`) and event-driven `pactl subscribe` per-app sink router. |
| `src/core/sounds.rs` | 12-event `.sounds` manifest parser, RAM path cache, debouncer, and `pw-play` -> `paplay` -> `ffplay` playback. |
| `src/core/storage.rs` | `ModuleStorage` (`~/.config/lily-dashboard/modules/<id>.json`, 900ms debounced atomic writes, optional `0600` sensitive mode, `flush()`). |
| `src/core/themes.rs` | 17+ built-in presets, 6-color palette derivation, global desktop writers (KDE/Dolphin, GTK, Hyprland, terminals, Papirus overlay), and `themes/*.json` storage. |
| `src/chrome/mod.rs` | `spawn_blocking_task` helper and chrome exports. |
| `src/chrome/tray.rs` | Hyprland `.socket2.sock` workspaces, custom `WorkspaceMiniMap` overlay, `zbus 5` `StatusNotifierWatcher` tray, `/sys/class/power_supply` battery, and multi-daemon notification badge. |
| `src/chrome/weather.rs` | Minute-boundary clock (left-click `Calendar` or custom cmd, right-click `Calendar`), Open-Meteo weather badge, and `stack!` forecast/city-search popover. |
| `src/chrome/session.rs` | Hyprland mapped window Save / Load / 30s title-ignoring atomic auto-save. |
| `src/chrome/vim.rs` | 2D Modal Vim navigation engine, `Ctrl`/`Alt+1..9` tab jumps, and cheat-sheet overlay. |
| `src/style/css.rs` | Pure-Rust CSS subset parser & cascade resolver (17 `@define-color` vars, gradients, `url()`, per-side borders, inset/outer shadows, states). |
| `src/style/frame.rs` | Custom `StyledFrame` widget rendering per-side borders, inset shadow bands, gradients, cached background images, and hover/pressed states at `0 Hz` idle. |
| `src/style/motion.rs` | Widget-local `MotionValue` / `AnimFloat`, popup entrance opacity scope (`with_popup_opacity`), and scrollbar fade helpers with strict `0 Hz` idle settle. |
| `src/style/smooth_scroll.rs` | Interpolated wheel scrolling (`ScrollDelta::Lines` exponential decay, `ScrollDelta::Pixels` 1:1) with fading slim overlay scrollbars. |
| `src/style/tokens.rs` | `StyleTokens`, `StylePackPreview` builder, `fs()`/`row_h()` global font scaling, font interning, and CSS/grade/shader resolution. |
| `src/style/widgets.rs` | Shared monochrome UI builders (`dash_box`, `detail_pane_box`, `island_box`, `capsule_box`, `sys_card`, `segmented_picker_row` / `segmented_picker_grid`, `fav_item_btn_gliding`, `SlideOffset::opacity`, `style_pack_preview_btn`, `icon_text`, `themed_scrollable`, etc.). |
| `src/style/watcher.rs` | Recursive `notify` watcher on `styles/`, `themes/`, and `theme-switch/`. |
| `src/widgets/` | Reusable zero-idle micro-animation widgets: `animated_chevron`, `confirm_pulse`, `fade_in_image`, `gliding_indicator`, `pin_button`, and `smooth_bar`. |
| `src/shader/mod.rs` | 128-byte std140 `ShaderUniforms`, `ShaderCompositeUniforms`, `ShaderClock`, alpha attenuation, and error slots. |
| `src/shader/backdrop.rs` | `wgpu` `BackdropShader` / `BackdropPipeline` + Aurora Grid fallback and `wrap_wgsl_composite` sRGB/rounded-SDF wrapper. |
| `src/shader/overlay.rs` | Click-through `OverlayShader` / `OverlayPipeline` foreground layer. |
| `src/shader/glsl.rs` | Runtime GLSL `.frag` preprocessor & `naga` GLSL-to-WGSL translator (with Shadertoy `mainImage` support). |
| `src/shader/grade.rs` | `ColorGradeMatrix`, `shaders/grade.conf` parser, and 9 color-grading presets. |
| `src/surfaces/popout.rs` | Shared `PopoutWindowState`, `PopoutVisibility`, `PopoutStore` (`popouts.json`), `PopoutDragHandle`, `popout_pin_btn`, and Hyprland `cursorpos` drag math. |
| `src/surfaces/osd.rs` | Click-through `lily-iced-osd` (`Layer::Overlay`) volume/brightness/mic/Caps Lock pill with 1400ms auto-dismiss. |
| `src/surfaces/polkit.rs` | `org.freedesktop.PolicyKit1.AuthenticationAgent` (`lily-iced-polkit`) with socket/setuid helper and zeroized password buffers. |
| `src/surfaces/switcher.rs` | Centered `lily-iced-switcher` `Alt+Tab` window grid (`KeyboardInteractivity::Exclusive`, type-to-filter, icon cache). |
| `src/surfaces/notifications.rs` | `org.freedesktop.Notifications` D-Bus daemon (`lily-iced-notifications` corner toasts + `lily-iced-notification-center` RAM-only grouped center + OTP copy). |
| `src/surfaces/media_popout.rs` | Anchored bottom-right `lily-iced-media-popout` MPRIS `playerctl --follow` sliver/pill/card (intentionally non-movable & non-pinnable; `Condvar`-parked when disabled). |
| `src/surfaces/stickies.rs` | Floating `lily-iced-sticky` notes (`stickies.json`, typing + `StickyDrawCanvas` drawing, 5 tints, 4-corner resize). |
| `modules/launcher.rs` | `Run` tab (`Stateless`): `.desktop` scan, pins, binary preload, `= math`, and `SearchRegistry` omnibar. |
| `modules/favorites.rs` | `Favorites` tab (`VisibleOnly`): `notify` watcher when visible/open, RAM scoring, 60s `ignore.json` flush. |
| `modules/clipboard.rs` | `Clipboard` tab (`Stateless` UI + `wl-paste --watch`): RAM text/PNG history + `clipboard_pins.json` + `c `/`clip ` search + Up/Down/Enter keyboard selection with gliding highlight. |
| `modules/plans.rs` | `Plans` tab (`Stateful` + 400px `view_detail`): markdown/checklist editor for `~/Documents/plans`. |
| `modules/calendar.rs` | `Calendar` tab (`Stateless`): monthly grid + `calendar_events.json` notes. |
| `modules/timers.rs` | `Timers` tab (`Stateful`): countdown timers (`15m`, `1h30m`, `45s`) + PID exit/idle watchers (`notify-send`). |
| `modules/scicalc.rs` | `SciCalc` tab (`Stateful` + 400px `view_detail`): AST scientific calculator + interactive mesh function grapher. |
| `modules/music.rs` | `Music` tab (`Stateful`): YouTube Music (`yt-dlp` / `mpv` IPC / `souvlaki` MPRIS), Quick Like, local Top 100, stratified shuffle, `m ` omnibar search. |
| `modules/drive.rs` | `Drive` tab (`Stateful`): `rclone copy` GUI with progress and cancel. |
| `modules/usb_drives.rs` | `USB Drives` tab (`Stateful`): `org.freedesktop.UDisks2` / `lsblk -J` / `udisksctl` mount, eject, and UUID auto-mount. |
| `modules/passwords.rs` | `Passwords` tab (`Stateless`): `0600` `passwords.txt` + RAM-only Locker vault bridge with zeroization. |
| `modules/locker.rs` | `Locker` tab (`Stateful`): Argon2id + HKDF-SHA256 + streaming AES-256-GCM `.lilar` vault with `/dev/shm/lily-locker` previews. |
| `modules/tasks.rs` | `Tasks` tab (`Stateful`): off-thread `ps` monitor (paused when hidden/frozen), `SIGSTOP`/`SIGCONT`/`SIGTERM`/`SIGKILL`. |
| `modules/services.rs` | `Services` tab (`Stateful` + 400px `view_detail`): `systemctl` + `pkexec` + cgroup v2 freeze + live `journalctl -f` detail pane. |
| `modules/system/` | `System` folder module (`mod.rs` + `audio`, `network`, `bluetooth`, `themes`, `styling`, `wallpapers`, `displays`, `keybinds`, `overview`, `settings`) + dynamic `@dash-system-tab` module hosting. |

## Files & state on disk

- `~/.config/lily-dashboard/`
  - `config.json` — main settings (button style, UI font & `font_scale`, `shaders_enabled`, `shader_fps_cap`, layout/chrome, Hyprland overrides, backends, paths, theme)
  - `themes/*.json` — user-created and fine-tuned 6-color themes
  - `styles/<stylename>/` — self-contained style packs (`<stylename>.css`, `<stylename>.sounds`, optional `<stylename>.layout`, optional `tokens.json`, optional `shaders/{backdrop.wgsl,overlay.wgsl,backdrop.frag,overlay.frag,grade.conf}`, `assets/sounds/`, `assets/images/`)
  - `modules/<id>.json` — per-module `ModuleStorage` JSON state
  - `popouts.json` — saved `(x, y)` positions and `pinned` states for detached pop-outs
  - `trusted_modules.json` — approved third-party module SHA-256 hashes
  - `clipboard_pins.json`, `calendar_events.json`, `stickies.json`, `passwords.txt` (`0600`), `launcher.json`, `weather.json`, `ignore.json`, `music_stats.json`, `music_cache/`, `current_session.json`, `previous_session.json`, `session_prefs.json`
- `$XDG_DATA_HOME/lily-dashboard/iced_reload_peak_rss.json` — cached per-step peak `/proc` RSS (`Check`, `Optimize`, `Link`, plus legacy `peak_rss_kib`) used for live 3-segment **Reload Dashboard** progress estimation
- `~/.local/share/fonts/lily-dashboard/` — auto-installed bundled `Josefin Sans` font
- `/tmp/lily-reload.log` — compiler output from the last **Reload Dashboard** build

## Building & running

### Dependencies

- **Rust toolchain** (`cargo`, `rustc` supporting edition 2021)
- **Core crates** (in `lily-iced-spike/Cargo.toml`): `iced 0.14.0` (`advanced`, `smol`, `wayland`, `wgpu`), `iced_exwlshell 0.21.4`, `bytemuck`, `serde`, `serde_json`, `notify 6.1`, `souvlaki 0.7`, `zbus 5`, `naga 27` (`glsl-in`, `wgsl-out`)
- **Graphics & Wayland**: Wayland compositor (Hyprland with Hyprlua or classic config recommended) and working `wgpu` Vulkan or GLES/GL driver + `MesloLGL Nerd Font` for monochrome UI icons
- **Optional runtime CLI tools** (used by individual tabs/surfaces): `hyprctl`, `wl-paste`, `wl-copy`, `pactl`, `pw-cli`, `pw-dump`, `pipewire`, `nmcli`, `bluetoothctl`, `systemctl`, `journalctl`, `pkexec`, `polkit-agent-helper-1`, `udisksctl`, `lsblk`, `playerctl`, `mpv`, `yt-dlp`, `rclone`, `brightnessctl`, `swww`/`awww`/`hyprpaper`, `slurp`, `grim`, `lumine-capture`, `hyprpicker`, `nvidia-smi`, `magick`/`rsvg-convert`/`ffmpeg` (for `.desktop` icon decoding), `pw-play`/`paplay`/`ffplay`

### Build & launch

```bash
cd lily-iced-spike
cargo build --release
./target/release/lily-iced-spike
```

Use `cargo build --release --offline` for offline rebuilds once dependencies are cached. Clicking **Reload Dashboard** in the sidebar footer scans `modules/`, runs `cargo build --release`, tracks live `/proc` RSS, and `exec`s the new binary cleanly (rolling back on compile failure and logging to `/tmp/lily-reload.log`).

### Hyprland setup

In `~/.config/hypr/binds.lua` (Hyprlua):

```lua
hl.bind("SUPER + Super_L", hl.dsp.exec_cmd("/path/to/lily-dashboard/lily-iced-spike/target/release/lily-iced-spike"), { release = true })
hl.bind("ALT + Tab", hl.dsp.exec_cmd("/path/to/lily-dashboard/lily-iced-spike/target/release/lily-iced-spike --switcher"))
```

Runtime blur rules (`hl.layer_rule` / `layerrule`) and `ext-background-effect-v1` rounded regions are applied automatically at startup and window spawn by `core::blur::apply_surface_blur()`, without modifying your Hyprland config files.

See [GUIDE.txt](GUIDE.txt) for authoring drop-in tabs, `System` sub-tabs, overlays, movable/pinnable pop-outs, `.layout` files, `@dash-kind: shell` modules, CSS style packs, and WGSL/GLSL shaders, and [polish.txt](polish.txt) for the motion architecture invariants and visual polish tracker.
