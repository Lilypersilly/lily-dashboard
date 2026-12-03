# Deferred Polish & Post-Parity Items

A running list of items you asked to defer for later polish or post-parity passes in `lily-iced-spike`.

## Post-Parity Pass Items
- **UI & Transition Animations:** Open/close animations for the dashboard and related UI motion/transitions.
- **Iced Authoring Guide (`GUIDE`):** Writing an Iced-native equivalent of `GUIDE.txt` once module, shader, and shell APIs stabilize.

## Later Polish / Deferred Tweaks
- **Shader Fine-Tuning:** Tuning shaders (including addressing shaders not currently spanning/running over the entire app).
- **Clock-to-Calendar Click Wiring:** Hooking up the clock click handler (`calendar` vs. custom command) to open the `Calendar` tab.

## Separate / Optional Ideas Discussed
- **RAM-Based Reload Progress Bar:** Measuring `cargo build --release` process-tree memory usage against the cached peak RAM of the previous finished reload rather than relying solely on completed processes.