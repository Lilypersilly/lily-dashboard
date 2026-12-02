# Roadmap

| Priority | Tier | Feature | Depends On | Rationale |
| :--- | :--- | :--- | :--- | :--- |
| **1** | Tier 1 | Native Notification Daemon & Actionable Notification Center | — | Replaces a mandatory external daemon (`swaync`/`dunst`/`mako`), unifies desktop UX, and adds high-value daily tools (2FA copy, DND). |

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

---

# Completed

| Feature | Shipped | Summary |
| :--- | :--- | :--- |
| Hyprland 0.57+ Lua Controls | Version 2 | Live blur sliders and per-pointer sensitivity, acceleration profile, natural scroll, and touchpad toggles in `System -> Settings` for both Hyprlua and classic Hyprland. |
| Optional GLSL Shader Support & GSK Color Grading | Version 3 | Drop-in `shaders/backdrop.frag`, `overlay.frag`, and `grade.conf` (`ColorGradeBin`) with 12 live uniforms, `0 Hz` closed-idle overhead, and `System -> Styling` controls. |
| `@dash-kind: shell` Escape-Hatch Modules | Version 4 | Opt-in Rust shell overrides (`ShellContext` / `ShellHandle`, `mount_tab_standalone`, `ThemePalette`, `wrap_with_style_shaders`, `--shell`), `System -> Styling` selector, and `modules/example/radial_shell_example.rs`. |
| Built-in Polkit Agent | Version 4 | Native `org.freedesktop.PolicyKit1.AuthenticationAgent` (`lily-polkit` overlay modal, `/run/polkit/agent-helper.socket` + `polkit-agent-helper-1` fallback, `System -> Settings` toggle & live registration status). |
| Full-UI Shader Post-Processing & Overlay Module Sharing | Version 4 | Opt-in offscreen GLSL post-processing (`post.frag`, `CRT Barrel`, `Chromatic`, `Bloom`, `Glitch`) via GTK4 `render_texture` + `GLTextureBuilder`, `System -> Styling` controls, `ModuleContext::wrap_with_style_shaders` for `@dash-kind: overlay` modules, and `modules/example/overlay_shader_example.rs`. |