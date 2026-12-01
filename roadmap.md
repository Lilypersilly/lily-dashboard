# Roadmap

| Priority | Tier | Feature | Depends On | Rationale |
| :--- | :--- | :--- | :--- | :--- |
| **1** | Tier 1 | Native Notification Daemon & Actionable Notification Center | — | Replaces a mandatory external daemon (`swaync`/`dunst`/`mako`), unifies desktop UX, and adds high-value daily tools (2FA copy, DND). |
| **2** | Tier 1 | Hyprland 0.57+ Lua Controls *(implemented)* | — | Live blur and per-device input controls in System Settings; dashboard-managed overrides persist without rewriting user Hyprland files. |
| **3** | Tier 1 | Built-in Polkit Agent | — | Closes a major system-integration gap by replacing unstyled external Polkit prompts. |
| **4** | Tier 1 | Optional GLSL Shader Support for Style Packages | — | High visual appeal for theming, but purely aesthetic compared to core shell functionality; establishes the pipeline for Tier 2 post-processing. |
| **5** | Tier 2 | `@dash-kind: shell` Escape-Hatch Modules | — | Niche power-user escape hatch for arbitrary Rust/GTK4 layouts without bloating core shell configuration. |
| **6** | Tier 2 | Full-UI Shader Post-Processing & Overlay Module Sharing | #4 (Shaders) | Strictly opt-in visual effects with higher GTK4 rendering complexity and narrowest everyday necessity. |

---

# Tier 1: Core Roadmap

## 1. Native Notification Daemon & Actionable Notification Center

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

## 2. Hyprland 0.57+ Lua Controls *(Implemented)*

### Basic Explanation

`System -> Settings` exposes live Hyprland blur controls and per-pointer settings for sensitivity, acceleration profile, natural scrolling, and touchpad behavior. Both Hyprlua and classic Hyprland are supported. Overrides are stored in Lily Dashboard's `config.json` and can be reapplied on startup; user Hyprland configuration files are not rewritten.

### In-Depth Technical Explanation

* Add proportional blur, X-ray, noise, contrast, and brightness controls alongside the existing blur settings.
* Query connected pointer devices with `hyprctl devices -j` and provide per-device sensitivity, acceleration profile, natural-scroll, and touchpad toggles.
* Apply changes live through `hyprctl keyword` for classic Hyprland and `hl.config` / `hl.device` for Hyprlua. Persist the overrides in Lily Dashboard's config and reapply them through the existing startup/reload mechanism, avoiding edits to user-owned Lua or `.conf` files.

## 3. Built-in Polkit Agent

### Basic Explanation

Add a native Polkit authentication prompt so privileged actions (like `Services` `pkexec` calls) open in a clean, theme-matched overlay instead of an unstyled external agent.

### In-Depth Technical Explanation

* Implement `org.freedesktop.PolicyKit1.AuthenticationAgent` over D-Bus (registering the session with `org.freedesktop.PolicyKit1.Authority`) and spawn `polkit-agent-helper-1` over a secure pipe/PTY to handle PAM password verification without storing passwords in memory longer than necessary.
* Render the authentication prompt as a centered `gtk4-layer-shell` modal (`lily-polkit`, `Layer::Overlay`, `KeyboardMode::Exclusive`) styled with `.sys-card` and `.primary-btn`, replacing mismatched GTK3/Qt agents for privileged actions.

## 4. Optional GLSL Shader Support for Style Packages

### Basic Explanation

Enable Style Packages to include drop-in GPU fragment shaders or lightweight GTK color-grading filters for animated backgrounds, subtle CRT/film overlays, and theme-reactive visuals—while guaranteeing zero GPU overhead when idle or unused.

### In-Depth Technical Explanation

* **Drop-In Shader Layers & GSK Color Filters**:
  * Watch optional fragment shaders inside `styles/<stylename>/shaders/` via the existing recursive `notify` hot-reloader:
    * `backdrop.frag`: GPU canvas (`GtkGLArea` or Vulkan/dmabuf texture layer) placed behind semi-transparent UI surfaces via `GtkOverlay` for animated grids, aurora/plasma drift, starfields, or audio-reactive backgrounds.
    * `overlay.frag`: Click-through (`set_can_target(false)`) translucent foreground layer composited over widgets for scanlines, film grain, CRT vignettes, or momentary glitch sweeps.
  * Offer an optional lightweight alternative via per-style color-grading presets backed by native `GskColorMatrixNode` / `GskComponentTransferNode` (GTK 4.20+) for phosphor tints, sepia, or contrast adjustments directly on GTK's Vulkan renderer without a GL context.
* **Built-In Uniforms**:
  * Canvas & timing: `u_time`, `u_resolution`, `u_scale`, `u_mouse`.
  * Live palette (matching `@define-color`): `u_bg_main`, `u_bg_pill`, `u_fg_main`, `u_accent`, `u_accent2`, `u_selection`.
  * Dashboard state hooks: `u_drawer_progress` (`0.0` to `1.0` slide-in/out) and `u_event_pulse` (`1.0` to `0.0` decay on clicks, tab switches, or `EventBus` triggers).
* **Performance & UI Controls**:
  * Guarantee zero idle GPU usage by pausing the shader frame clock completely when the drawer is closed and never instantiating GPU surfaces for styles without `.frag` files.
  * Expose `System -> Styling` controls: master **Enable Style Shaders** toggle, FPS cap selector (`30` / `60` / `Monitor Refresh`), optional independent link/unlink (matching `.sounds`), and safe fallback with error logging on GLSL syntax errors.

---

# Tier 2: On the Shelf (Advanced Extensions)

## 5. `@dash-kind: shell` Escape-Hatch Modules

### Basic Explanation

Provide a power-user escape hatch that lets custom Rust modules construct arbitrary GTK4 / layer-shell geometries while retaining all built-in tabs, theming, and dashboard services.

### In-Depth Technical Explanation

* **Raw GTK4 / `gtk4-layer-shell` Layout Override**:
  * Support opt-in `.rs` modules loaded through the existing `Reload Dashboard` pipeline to construct arbitrary GTK4 / layer-shell geometries while retaining built-in dashboard services.
* **Unbounded Geometry**:
  * Enable extreme layouts—such as arching/radial tab bars, custom Cairo geometry, or separate floating layer-shell windows per tab—while keeping all built-in tabs, live CSS theming, `EventBus`, `ModuleStorage`, and sound packs intact.

## 6. Full-UI Shader Post-Processing & Overlay Module Sharing

### Basic Explanation

Extend the shader system to support opt-in whole-surface post-processing effects (like CRT barrel curvature or bloom) and share the shader pipeline with third-party overlay modules.

### In-Depth Technical Explanation

* **Full-Surface Post-Processing**:
  * Add strictly opt-in effects that warp or sample the rendered UI itself (CRT barrel curvature, chromatic aberration, bloom, widget/text glitching) via an offscreen texture / custom pipeline   (depends on **#4 Optional GLSL Shader Support**).
  * Keep default styles on GTK4's retained `GskRenderNode` caching and crisp fractional-scaled text, accounting for `GskGLShader` deprecation in GTK 4.16 and legacy GL removal in GTK 4.18.
* **Shared Pipeline for `@dash-kind: overlay` Modules**:
  * Expose the shader-canvas helper on `ModuleContext` (or reuse Style Package shader layers) so third-party bars and HUD popouts can use the same shaders and uniforms.