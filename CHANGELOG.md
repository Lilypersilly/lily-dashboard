# Changelog

## 0.3.0 — 2026-11-30

### Added

- Shared per-module JSON storage with debounced, atomic persistence and
  shutdown flushing.
- A typed inter-module event bus with custom namespaced events and automatic
  subscription cleanup.
- Extensible System settings pages for enabled third-party modules, built
  lazily under **Module Settings**.
- First-class headless overlay module metadata with drawer open/close hooks.

### Changed

- Module discovery now generates explicit tab-versus-overlay descriptors.
- Overlay modules are initialized without creating sidebar or Stack entries.
- Module authoring documentation now covers storage, events, System settings,
  and overlay lifecycle hooks.

### Compatibility

- Existing modules remain sidebar tabs by default and require no changes.
- Overlay modules may opt in with `@dash-kind: overlay` or
  `@dash-headless: true`.
