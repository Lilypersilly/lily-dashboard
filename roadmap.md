# lily-dashboard Roadmap

This document tracks planned features and architectural improvements for `lily-dashboard`, ordered by recommended implementation sequence (foundational APIs first, followed by overlays, daemons, and system-level integrations).

## 1. Shared `ModuleStorage` & Inter-Module Event Bus on `ModuleContext`

### Basic Explanation

Give built-in and third-party module authors two clean, ready-to-use primitives on `ModuleContext`: a debounced per-module storage helper that protects SSDs automatically, and a lightweight event bus so modules can react to dashboard-wide events (like theme changes, wallpaper switches, monitor changes, or the Locker vault locking) without tightly coupling to core internals.

### In-Depth Technical Explanation

* **Debounced `ModuleStorage` API (`ctx.storage(module_id)`)**:
  * Provide a typed JSON load/save helper scoped to `~/.config/lily-dashboard/modules/<module_id>.json` (with optional `0600` permission flag for sensitive configs).
  * Automatically coalesce rapid edits using a configurable debounce timer (defaulting to `900ms`, matching `stickies.rs`) and atomic write-then-rename (`tmp` + `rename`) so power loss or crashes never corrupt module configs and SSD write amplification stays minimal.
  * Flush pending dirty writes cleanly during `lily-dashboard`'s shutdown sequence.
* **Inter-Module Pub/Sub Event Bus (`ctx.events`)**:
  * Add a lightweight, main-thread `Rc<RefCell<EventBus>>` on `ModuleContext` supporting typed core events (`ThemeChanged`, `WallpaperChanged`, `MonitorChanged`, `LockerLocked`, `DrawerToggled`, `StyleReloaded`) plus namespaced custom string/JSON events (`"pomodoro:finished"`) for inter-module communication.
  * Return a `SubscriptionId` (or RAII guard) from `subscribe(...)` so `stateless` tabs and toggled `overlay` modules automatically unsubscribe when destroyed or disabled, preventing memory leaks and dangling widget closures.

## 2. Modular `System` Tab & Module Settings API

### Basic Explanation

Make the `System` tab extensible so any built-in or third-party module can register its own sub-tab inside the `System` menu. This gives module authors a clean, native place to put preferences, toggles, and configuration UIs for their modules without cluttering their main sidebar tab or forcing users to hand-edit JSON files. It will work seamlessly for both single-file modules (`modules/<name>.rs`) and multi-file folder modules (`modules/<name>/mod.rs` + `system_tab.rs`).

### In-Depth Technical Explanation

* **Codegen & Discovery (`src/modules_gen.rs`)**:
  * Extend the module scanner (which currently parses the top 40 lines of `modules/<name>.rs` and `modules/<name>/mod.rs`) to recognize an opt-in header hook or metadata key, such as `// @dash-hooks: system_tab` (or `// @dash-system-tab: <Title>`).
  * For single-file modules (`modules/<name>.rs`), the module exports a `pub fn build_system_tab(ctx: &ModuleContext) -> gtk4::Widget` (or a `SystemTabHandle` struct with title, optional icon/category, and detail pane widget).
  * For folder modules (`modules/<name>/mod.rs`), authors can either re-export `pub use system_tab::build_system_tab;` from `mod.rs` or rely on `modules_gen.rs` auto-detecting a sibling `modules/<name>/system_tab.rs` submodule when present.
  * Because `modules/<name>/` is already hashed recursively with SHA-256 during **Reload Dashboard**, `system_tab.rs` is automatically covered by the existing third-party security verification and rollback flow.
* **System Tab Registry (`modules/system/mod.rs`)**:
  * Refactor `modules/system/mod.rs` so its built-in entries (`Sound`, `Network`, `Bluetooth`, `Themes`, `Styling`, `Wallpapers`, `Displays`, `Keybinds`, `Overview`, `Settings`) and external module sub-tabs are driven by a unified registry/descriptor list (`SystemSubTab { id, title, icon, group, builder }`).
  * Render third-party module settings under a dedicated collapsible or separated **"Module Settings"** section inside the scrollable `System` menu, mounting their widget into the existing `400px` slide-out detail pane (`plan-detail-pane`) on click.
* **Lifecycle, Config & Low-SSD-Wear Compliance**:
  * Construct each module's `System` sub-tab lazily when selected and destroy or detach it when switching away (matching `stateless` tab semantics) so idle settings UIs consume zero RAM.
  * Pair directly with `ctx.storage(module_id)` so module settings persist cleanly with debounced writes without bloating the core `config.json` schema.
  * Automatically hide a module's `System` sub-tab if the parent module is disabled/unloaded in `System -> Settings -> Sidebar Tabs`.

## 3. First-Class Headless / Overlay Modules & Popout API

### Basic Explanation

Promote custom Wayland overlays, edge bars, and floating HUD widgets to first-class citizens alongside the built-in `media_popout` and `stickies`. Third-party modules will be able to run without taking up a sidebar tab slot, react automatically when the main dashboard drawer opens or closes, trigger the dashboard's active UI sound pack, and stay proportionally scaled across different monitors.

### In-Depth Technical Explanation

* **Headless / Overlay Metadata (`// @dash-kind: overlay` / `// @dash-headless: true`)**:
  * Extend the header parser in `src/modules_gen.rs` to support `// @dash-kind: overlay` (defaulting to `tab` for full backward compatibility).
  * Modules marked as `overlay` bypass sidebar button creation and `gtk4::Stack` tab registration in `main.rs`, instead initializing via their `init` hook and managing their own `gtk4-layer-shell` windows.
  * Register `overlay` modules in `System -> Settings` under a dedicated **Overlays / Extensions** toggle list wired directly to the existing `// @dash-hooks: visibility` (`pub fn set_enabled(enabled: bool)`) contract, allowing users to enable or disable custom popouts at runtime without deleting `.rs` files.
* **Main Drawer Open/Close Lifecycle Hooks**:
  * Expose drawer state transitions via `// @dash-hooks: drawer_state` (`pub fn on_drawer_state(open: bool)`) or by subscribing to `DrawerToggled` on `ctx.events`.
  * Broadcast state transitions from `main.rs` at the same point where `stickies` and `media_popout` are notified, letting custom overlays slide out, expand from an edge sliver, or hide in sync with the main panel.
  * Clean up registered callbacks automatically if an overlay is disabled via `set_enabled(false)` to prevent stale closures or leaked widget references.
* **Shared UI Sound & Responsive Scaling Helpers on `ModuleContext`**:
  * **UI Sound Trigger**: Add a `play_sound` helper on `ModuleContext` (e.g., `pub play_sound: Rc<dyn Fn(SoundEvent)>` or `&str` event key) that routes directly into `sounds.rs`. Custom popouts automatically inherit the active Style Package's `<stylename>.sounds` mapping, linked/unlinked pack state, debounce logic, and global Dashboard Sounds Volume slider without spawning their own `pw-play`/`paplay` processes.
  * **Monitor & Responsive Scale Info**: Expose read-only accessors (and `MonitorChanged` events) on `ModuleContext` providing the active `gdk::Monitor`, logical dimensions, and `main.rs`'s computed responsive scale factor. Custom overlays can apply the same width, font, and margin scaling rules as the main panel when moving between a `1.0` laptop display and a `1.33` fractionally scaled external monitor.
* **Backward Compatibility**:
  * All new header keys and `ModuleContext` fields are strictly opt-in; existing `stateless`, `stateful`, and `visible_only` tab modules continue compiling and running without modification.

## 4. Built-in OSD Overlays (Volume, Brightness, Mic Mute, Caps Lock)

### Basic Explanation

Eliminate the need for external OSD tools like `SwayOSD` by adding a lightweight, native on-screen display for volume, microphone mute, screen brightness, and lock-key toggles. The OSD matches the dashboard's exact CSS styling, responsive monitor scaling, and sound effects, and can be triggered automatically or via CLI commands bound in Hyprland.

### In-Depth Technical Explanation

* **Layer-Shell Surface (`lily-osd`)**:
  * Create a compact, non-focusable (`KeyboardMode::None`), click-through (`set_input_region` empty) `gtk4-layer-shell` window on `Layer::Overlay` positioned on the active monitor with configurable anchor (bottom-center, top-center, or side pill).
  * Reuse the dashboard's retained `GskRenderNode` animation path and responsive scale factor so fade/slide transitions stay smooth without frame drops.
* **Event Sources & CLI Control**:
  * Extend `gtk4::Application`'s `HANDLES_COMMAND_LINE` D-Bus handler with `--osd <kind> [value]` (e.g., `--osd volume`, `--osd mic`, `--osd brightness`, `--osd capslock`) so Hyprland media keybinds can invoke the OSD with near-zero latency.
  * Optionally subscribe to `pactl subscribe` / PipeWire sink-change events in a background thread so external volume changes (e.g., from `System -> Sound` or hardware media wheels) automatically pop the OSD.
* **Theming & Audio Cues**:
  * Style the OSD progress bar, icon, and percentage label using the standard `@accent`, `@bg_pill`, and `@fg_main` `@define-color` variables so every Style Package themes it automatically.
  * Debounce rapid key-repeat events (e.g., holding Volume Up) so the progress bar updates smoothly at monitor refresh rate while `sounds.rs` plays a throttled feedback pip.

## 5. Native Notification Daemon & Actionable Notification Center

### Basic Explanation

Replace external notification daemons (`swaync`, `dunst`, `mako`) with a built-in Freedesktop notification daemon directly inside `lily-dashboard`. Floating toast popouts automatically inherit the active Style Package, `@define-color` palette, fonts, and Hyprland blur, while an optional Notification Center view keeps recent notifications in RAM with interactive action buttons, Do Not Disturb controls, and one-click OTP code copying.

### In-Depth Technical Explanation

* **D-Bus Service (`org.freedesktop.Notifications`)**:
  * Claim `org.freedesktop.Notifications` on the session bus (via `zbus` or `gio::bus_own_name`) when the native daemon is enabled in `config.json`, falling back cleanly to the existing `tray.rs` external daemon bridge if another daemon is active or preferred.
  * Implement the full specification (`GetCapabilities`, `Notify`, `CloseNotification`, `GetServerInformation`) plus `NotificationClosed` and `ActionInvoked` signals, including `replaces_id`, urgency levels (`low`, `normal`, `critical`), `image-data` / `app_icon` rendering, and `resident` / `transient` hints.
* **Toast Layer-Shell Surface**:
  * Spawn a dedicated `gtk4-layer-shell` overlay (`lily-notifications`, `Layer::Overlay`) positioned at a configurable screen corner with Hyprland blur rule support.
  * Use `surface.set_input_region()` so empty space around stacked toasts remains click-through while individual cards accept hover-to-pause-timeout, click-to-dismiss, and action button clicks.
  * Trigger `sounds.rs` events per urgency level (respecting DND mode and volume).
* **Notification Center & Low-SSD-Wear Storage**:
  * Store notification history strictly in a bounded RAM ring buffer (e.g., 100 items, zero disk writes), grouped by `app_name` with per-app mute/DND rules.
  * Detect common 4–8 digit 2FA/OTP codes in incoming notification bodies to surface a one-click **Copy Code** button (`wl-copy`) directly on the toast and history card.

## 6. Omnibar / Cross-Module Search Provider API for `Run`

### Basic Explanation

Upgrade the `Run` launcher into a fast omnibar that can search across both built-in and third-party modules. Without switching tabs, you can type to launch apps, evaluate math, jump to a `Plans` checklist, copy a pinned `Clipboard` item, restart a `Services` unit, switch a `Theme`, or queue a `Music` playlist—all from one keyboard-driven search bar.

### In-Depth Technical Explanation

* **Search Provider Contract (`crate::module_api`)**:
  * Add an optional `// @dash-hooks: search` hook or `SearchProvider` registration on `ModuleContext` exposing:
    * Optional prefix trigger (e.g., `p ` for Plans, `t ` for Themes, `s ` for Services) as well as global unprefixed matching.
    * `query(&str) -> Vec<SearchResult>` returning lightweight result descriptors (`title`, `subtitle`, `icon`, `score`, `action_id`).
    * `execute(action_id, ctx)` to run the selected action (copying to clipboard, switching tabs, invoking a command, or closing the drawer).
* **Non-Blocking & Lifecycle-Safe Execution**:
  * Keep `Run` responsive at 60+ FPS by querying fast in-RAM providers synchronously (capped per provider) and running slower providers on a debounced worker thread with cancellation tokens on each keystroke.
  * Respect module lifecycles: `stateless` modules can expose lightweight index-only search functions without instantiating their GTK4 widget trees, keeping idle RAM near zero.
* **Ranking & Vim Navigation**:
  * Blend cross-module results into `launcher.rs`'s existing tiered relevance ranking (pinned apps > exact prefix > fuzzy match) with subtle category badges, fully compatible with `Ctrl+j`/`Ctrl+k` and modal Vim navigation.

## 7. Hyprland 0.57+ Lua Controls & Built-in Polkit Agent

### Basic Explanation

Bring `System -> Settings` up to date with modern Hyprland Lua configuration—exposing live controls for new blur variants, proportional blur, and per-device input settings (mouse sensitivity, acceleration, touchpad gestures)—and add a native Polkit authentication prompt so privileged actions (like `Services` `pkexec` calls) open in a clean, theme-matched overlay instead of an unstyled external agent.

### In-Depth Technical Explanation

* **Hyprland 0.57+ Lua IPC & Device Tuning (`modules/system/settings.rs` & `config.rs`)**:
  * Expand the Hyprland IPC helpers to query connected input devices (via `hyprctl devices -j` / Hyprland Lua `hl.get_devices()`), rendering per-device cards for pointer sensitivity, accel profile, natural scroll, and touchpad tap/gesture toggles.
  * Add live sliders and dropdowns for Hyprland's blur variants and proportional blur parameters, applying changes immediately via `hyprctl keyword` and persisting them cleanly into the user's Lua config file without clobbering unrelated user code.
* **Native Polkit Authentication Agent**:
  * Implement `org.freedesktop.PolicyKit1.AuthenticationAgent` over D-Bus (registering the session with `org.freedesktop.PolicyKit1.Authority`) and spawn `polkit-agent-helper-1` over a secure pipe/PTY to handle PAM password verification without storing passwords in memory longer than necessary (zeroizing buffers immediately after handoff).
  * Render the authentication prompt as a centered `gtk4-layer-shell` modal (`lily-polkit`, `Layer::Overlay`, `KeyboardMode::Exclusive`) styled with `.sys-card`, `.primary-btn`, and Hyprland blur—replacing mismatched GTK3/Qt Polkit agents whenever `Services` or other apps request elevation.