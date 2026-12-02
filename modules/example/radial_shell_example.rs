// @dash-id: radial_shell
// @dash-title: Radial Orbital Shell
// @dash-kind: shell
// Dashpendencies:
//! Example `@dash-kind: shell` escape-hatch module for Lily Dashboard.
//!
//! Demonstrates:
//!   - Fullscreen transparent `gtk4-layer-shell` surface with exact allocated-bounds
//!     Cairo `Region` input masking (empty desktop outside widgets stays click-through).
//!   - Style Package GLSL shaders (`backdrop.frag` / `overlay.frag`) and native GSK
//!     `ColorGradeBin` via `ctx.wrap_with_style_shaders(...)` & `ctx.update_shader_bounds(...)`.
//!   - Smooth GPU-friendly open/close slide+fade animations using `.dash-hibernated`
//!     during transition frames.
//!   - True circular crescent-arc orbital tab bar rendered with Cairo `DrawingArea`
//!     using live colors from `ctx.palette()` (`ThemeChanged` / `StyleReloaded`).
//!   - Reparenting built-in `ShellSlotWidgets` and hosting independent floating
//!     `gtk4-layer-shell` windows per tab via `ctx.mount_tab_standalone(&tab_id)`.
//!
//! To try it:
//!   1. Copy this file to `modules/radial_shell_example.rs`
//!   2. Click **Reload Dashboard** and confirm the third-party module prompt
//!   3. Open `System -> Styling` and choose **Radial Orbital Shell** under Shell Override
//!      (or run `lily-dashboard --shell radial_shell` / `lily-dashboard --shell default`)

use crate::module_api::{
    cleanup_popovers, popdown_all_popovers, CoreEvent, ModuleLifecycle, MonitorInfo, ShellContext,
    ShellHandle, SubscriptionGuard, TabInfo,
};
use gtk4::cairo::{RectangleInt, Region};
use gtk4::prelude::*;
use gtk4::{
    Align, ApplicationWindow, Box, Button, CssProvider, DrawingArea, EventControllerMotion,
    Fixed, GestureClick, Label, Orientation, Overflow, Popover, PositionType, Widget,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f64::consts::PI;
use std::rc::Rc;
use std::time::Duration;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct RadialShellState {
    last_tab: Option<String>,
}

#[derive(Clone, Copy)]
struct RectPx {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl RectPx {
    fn to_cairo(self) -> RectangleInt {
        RectangleInt::new(self.x.max(0), self.y.max(0), self.w.max(1), self.h.max(1))
    }
}

#[derive(Clone, Copy)]
struct ArcMetrics {
    mw: i32,
    mh: i32,
    cx: f64,
    cy: f64,
    radius: f64,
    half_angle: f64,
    panel_x: i32,
    panel_y: i32,
    panel_w: i32,
    panel_h: i32,
    det_w: i32,
    btn_w: i32,
    btn_h: i32,
    active_right_x: Option<f64>,
    active_y: Option<f64>,
}

impl Default for ArcMetrics {
    fn default() -> Self {
        Self::compute(1920, 1080, 14)
    }
}

impl ArcMetrics {
    fn compute(mw: i32, mh: i32, tab_count: usize) -> Self {
        let mw = mw.max(800);
        let mh = mh.max(520);
        let panel_h = (mh as f64 * 0.80)
            .round()
            .clamp(500.0, (mh - 48).max(400) as f64) as i32;
        let panel_y = ((mh - panel_h) / 2).max(16);

        let btn_w = 122;
        let btn_h = ((panel_h as f64 * 0.94 / tab_count.max(1) as f64) - 5.0)
            .clamp(24.0, 34.0)
            .round() as i32;

        let mid_left = 42.0;
        let bow = (mw as f64 * 0.065).clamp(72.0, 125.0);
        let half_h = ((panel_h as f64 * 0.92 - btn_h as f64) / 2.0).max(80.0);
        let radius = (half_h * half_h + bow * bow) / (2.0 * bow);
        let x_mid_center = mid_left + btn_w as f64 * 0.5;
        let cx = x_mid_center + radius;
        let cy = mh as f64 * 0.5;
        let half_angle = (half_h / radius).clamp(0.05, 0.99).asin();

        let panel_x = (mid_left + bow + btn_w as f64 + 24.0).round() as i32;
        let panel_w = 430.min((mw - panel_x - 24).max(340));
        let det_w = 430.min((mw - panel_x - panel_w - 32).max(280));

        Self {
            mw,
            mh,
            cx,
            cy,
            radius,
            half_angle,
            panel_x,
            panel_y,
            panel_w,
            panel_h,
            det_w,
            btn_w,
            btn_h,
            active_right_x: None,
            active_y: None,
        }
    }
}

fn allocated_rect_in_window(widget: &Widget, window: &ApplicationWindow) -> Option<RectPx> {
    if !widget.is_visible() || !widget.is_mapped() {
        return None;
    }
    let b = widget.compute_bounds(window)?;
    let w = b.width().ceil() as i32;
    let h = b.height().ceil() as i32;
    if w <= 1 || h <= 1 {
        return None;
    }
    Some(RectPx {
        x: (b.x().floor() as i32 - 2).max(0),
        y: (b.y().floor() as i32 - 2).max(0),
        w: w + 4,
        h: h + 4,
    })
}

pub fn build_shell(ctx: &ShellContext) -> ShellHandle {
    let storage = ctx.module_ctx.storage("radial_shell");
    let saved_state: RadialShellState = storage.load().unwrap_or_default();
    if let Some(ref tab) = saved_state.last_tab {
        ctx.switch_tab(tab);
    }

    let window = ApplicationWindow::builder()
        .application(&ctx.app)
        .title("Lily Dashboard (Radial Shell)")
        .css_classes(vec!["radial-shell-window".to_string()])
        .build();

    window.init_layer_shell();
    window.set_namespace("lily-dashboard");
    window.set_layer(Layer::Top);
    window.set_keyboard_mode(KeyboardMode::None);
    window.set_anchor(Edge::Left, true);
    window.set_anchor(Edge::Right, true);
    window.set_anchor(Edge::Top, true);
    window.set_anchor(Edge::Bottom, true);
    ctx.bind_window_to_active_monitor(&window);

    ctx.attach_standard_sound_hooks(&window);
    ctx.attach_standard_keybinds(&window);

    let anim_provider = CssProvider::new();
    let sync_anim_css = {
        let prov = anim_provider.clone();
        Rc::new(move || {
            let anim_ms = crate::config::get().layout.anim_duration_ms.max(16);
            prov.load_from_string(&format!(
                ".radial-shell-stage {{ \
                    transform: translateX(-84px) scale(0.96); \
                    opacity: 0.0; \
                    transition: transform {ms}ms cubic-bezier(0.25, 0.8, 0.25, 1), opacity {ms}ms ease; \
                 }} \
                 .radial-shell-stage.open {{ \
                    transform: translateX(0px) scale(1.0); \
                    opacity: 1.0; \
                 }} \
                 .radial-shell-power .power-btn {{ \
                    min-width: 28px; \
                    min-height: 26px; \
                    padding: 3px 6px; \
                 }}",
                ms = anim_ms
            ));
        })
    };
    sync_anim_css();
    if let Some(display) = gtk4::gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &anim_provider,
            gtk4::STYLE_PROVIDER_PRIORITY_USER + 2,
        );
    }

    let root_fixed = Fixed::new();
    let stage = Fixed::builder()
        .css_classes(vec!["dash-hibernated".to_string()])
        .build();
    let arc_canvas = DrawingArea::builder().can_target(false).build();

    // Compact left-edge trigger handle (stays clear of the arc at x >= 42)
    let edge_trigger = Button::builder()
        .label("◈")
        .css_classes(vec!["trigger-btn".to_string(), "edge-left".to_string()])
        .tooltip_text("Toggle Radial Orbital Shell")
        .build();
    edge_trigger.set_size_request(22, 84);
    {
        let ctx_trig = ctx.clone();
        edge_trigger.connect_clicked(move |_| ctx_trig.toggle());
    }
    {
        let trig_motion = EventControllerMotion::new();
        let trig_enter = edge_trigger.clone();
        let ctx_enter = ctx.clone();
        trig_motion.connect_enter(move |_, _, _| {
            trig_enter.add_css_class("peeking");
            if crate::config::get().layout.trigger_hover_open && !ctx_enter.is_open() {
                ctx_enter.set_open(true);
            }
        });
        let trig_leave = edge_trigger.clone();
        trig_motion.connect_leave(move |_| {
            trig_leave.remove_css_class("peeking");
        });
        edge_trigger.add_controller(trig_motion);
    }

    // Center-left panel card hosting the active built-in tab stack
    let panel_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .overflow(Overflow::Hidden)
        .css_classes(vec!["dash-box".to_string(), "layout-block".to_string()])
        .build();

    let header_bar = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .vexpand(false)
        .valign(Align::Start)
        .margin_start(10)
        .margin_end(10)
        .margin_top(8)
        .build();
    let active_title_lbl = Label::builder()
        .label("RADIAL SHELL")
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(vec!["fav-group-header".to_string()])
        .build();
    let popout_btn = Button::builder()
        .label("Pop Out Tab")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Open the current tab in an independent floating layer-shell window")
        .build();
    let std_shell_btn = Button::builder()
        .label("Standard Shell")
        .css_classes(vec!["plan-close-btn".to_string()])
        .tooltip_text("Return to standard Lily Dashboard shell")
        .build();
    let close_btn = Button::builder()
        .label("×")
        .css_classes(vec!["plan-line-del-btn".to_string()])
        .tooltip_text("Close Radial Orbital Shell")
        .build();
    {
        let ctx_close = ctx.clone();
        close_btn.connect_clicked(move |_| ctx_close.set_open(false));
    }
    header_bar.append(&active_title_lbl);
    header_bar.append(&popout_btn);
    header_bar.append(&std_shell_btn);
    header_bar.append(&close_btn);

    ctx.slots.workspaces.set_hexpand(true);
    ctx.slots.workspaces.set_vexpand(false);
    ctx.slots.workspaces.set_valign(Align::Start);

    ctx.slots.main_panel.set_hexpand(true);
    ctx.slots.main_panel.set_vexpand(true);
    ctx.slots.main_panel.set_valign(Align::Fill);

    panel_card.append(&header_bar);
    panel_card.append(&ctx.slots.workspaces);
    panel_card.append(&ctx.slots.main_panel);

    let footer_box = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .vexpand(false)
        .valign(Align::End)
        .margin_start(10)
        .margin_end(10)
        .margin_bottom(8)
        .build();

    let status_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .vexpand(false)
        .build();
    ctx.slots.weather.set_hexpand(true);
    ctx.slots.weather.set_vexpand(false);
    ctx.slots.tray.set_hexpand(false);
    ctx.slots.tray.set_vexpand(false);
    status_row.append(&ctx.slots.weather);
    status_row.append(&ctx.slots.tray);

    let action_row = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(6)
        .vexpand(false)
        .build();
    let power_wrap = Box::builder()
        .orientation(Orientation::Horizontal)
        .hexpand(false)
        .vexpand(false)
        .valign(Align::Center)
        .css_classes(vec!["radial-shell-power".to_string()])
        .build();
    ctx.slots.power_row.set_hexpand(false);
    ctx.slots.power_row.set_vexpand(false);
    power_wrap.append(&ctx.slots.power_row);
    let action_spacer = Box::builder()
        .orientation(Orientation::Horizontal)
        .hexpand(true)
        .build();
    ctx.slots.reload_btn.set_hexpand(false);
    ctx.slots.reload_btn.set_vexpand(false);
    action_row.append(&power_wrap);
    action_row.append(&action_spacer);
    action_row.append(&ctx.slots.reload_btn);

    footer_box.append(&status_row);
    footer_box.append(&action_row);
    panel_card.append(&footer_box);

    let detail_card = Box::builder()
        .orientation(Orientation::Vertical)
        .overflow(Overflow::Hidden)
        .css_classes(vec!["layout-block".to_string()])
        .visible(false)
        .build();
    ctx.slots.detail_host.set_hexpand(true);
    ctx.slots.detail_host.set_vexpand(true);
    detail_card.append(&ctx.slots.detail_host);

    struct OrbitalTabBtn {
        id: String,
        title: String,
        btn: Button,
        pip: Option<Box>,
        rect: RectPx,
    }

    let tab_buttons: Rc<RefCell<Vec<OrbitalTabBtn>>> = Rc::new(RefCell::new(Vec::new()));
    let arc_metrics: Rc<Cell<ArcMetrics>> = Rc::new(Cell::new(ArcMetrics::default()));
    let popout_windows: Rc<RefCell<HashMap<String, ApplicationWindow>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let popout_counter = Rc::new(Cell::new(0i32));
    let is_open_state = Rc::new(Cell::new(ctx.is_open()));
    let slide_gen = Rc::new(Cell::new(0u64));

    let update_mask_and_shaders: Rc<dyn Fn()> = {
        let win_m = window.clone();
        let open_m = is_open_state.clone();
        let trig_m = edge_trigger.clone();
        let panel_m = panel_card.clone();
        let detail_m = detail_card.clone();
        let btns_m = tab_buttons.clone();
        let metrics_m = arc_metrics.clone();
        let ctx_m = ctx.clone();
        Rc::new(move || {
            let Some(surface) = win_m.surface() else {
                return;
            };
            let region = Region::create();
            if let Some(tr) = allocated_rect_in_window(trig_m.upcast_ref(), &win_m) {
                let _ = region.union_rectangle(&tr.to_cairo());
            } else {
                let th = trig_m.height().max(84);
                let ty = ((win_m.height().max(400) - th) / 2).max(0);
                let _ = region.union_rectangle(&RectangleInt::new(0, ty, 26, th));
            }

            let m = metrics_m.get();
            if open_m.get() {
                let p_rect = allocated_rect_in_window(panel_m.upcast_ref(), &win_m)
                    .unwrap_or(RectPx {
                        x: m.panel_x - 2,
                        y: m.panel_y - 2,
                        w: m.panel_w + 4,
                        h: m.panel_h + 4,
                    });
                let _ = region.union_rectangle(&p_rect.to_cairo());

                let mut min_x = p_rect.x;
                let mut min_y = p_rect.y;
                let mut max_x = p_rect.x + p_rect.w;
                let mut max_y = p_rect.y + p_rect.h;

                if detail_m.is_visible() {
                    let d_rect = allocated_rect_in_window(detail_m.upcast_ref(), &win_m)
                        .unwrap_or(RectPx {
                            x: m.panel_x + m.panel_w + 12,
                            y: m.panel_y - 2,
                            w: m.det_w + 4,
                            h: m.panel_h + 4,
                        });
                    let _ = region.union_rectangle(&d_rect.to_cairo());
                    min_x = min_x.min(d_rect.x);
                    min_y = min_y.min(d_rect.y);
                    max_x = max_x.max(d_rect.x + d_rect.w);
                    max_y = max_y.max(d_rect.y + d_rect.h);
                }

                for item in btns_m.borrow().iter() {
                    let b_rect = allocated_rect_in_window(item.btn.upcast_ref(), &win_m)
                        .unwrap_or(item.rect);
                    let _ = region.union_rectangle(&b_rect.to_cairo());
                }

                ctx_m.update_shader_bounds((
                    min_x,
                    min_y,
                    (max_x - min_x).max(1),
                    (max_y - min_y).max(1),
                ));
            }

            surface.set_input_region(&region);
        })
    };

    // 5-frame self-terminating burst so Wayland input hitboxes & shader bounds always reflect
    // post-layout widget allocations without leaving an idle tick loop running.
    let schedule_mask_sync: Rc<dyn Fn()> = {
        let burst_active = Rc::new(Cell::new(false));
        let burst_frames = Rc::new(Cell::new(0u8));
        let win_s = window.clone();
        let upd_s = update_mask_and_shaders.clone();
        Rc::new(move || {
            burst_frames.set(6);
            if burst_active.get() {
                return;
            }
            burst_active.set(true);
            let ba = burst_active.clone();
            let bf = burst_frames.clone();
            let upd = upd_s.clone();
            win_s.add_tick_callback(move |_, _| {
                upd();
                let rem = bf.get().saturating_sub(1);
                bf.set(rem);
                if rem == 0 {
                    ba.set(false);
                    gtk4::glib::ControlFlow::Break
                } else {
                    gtk4::glib::ControlFlow::Continue
                }
            });
        })
    };

    let sync_active_visuals: Rc<dyn Fn(Option<&str>)> = {
        let ctx_s = ctx.clone();
        let btns_s = tab_buttons.clone();
        let title_s = active_title_lbl.clone();
        let metrics_s = arc_metrics.clone();
        let canvas_s = arc_canvas.clone();
        Rc::new(move |active_override: Option<&str>| {
            let live_tabs = ctx_s.tabs();
            let active_owned = active_override
                .map(|s| s.to_string())
                .or_else(|| ctx_s.active_tab());
            let active_id = active_owned.as_deref();
            let mut m = metrics_s.get();
            m.active_right_x = None;
            m.active_y = None;

            for item in btns_s.borrow().iter() {
                let loaded = live_tabs
                    .iter()
                    .find(|t| t.id == item.id)
                    .map(|t| t.is_loaded)
                    .unwrap_or(false);
                if loaded {
                    item.btn.add_css_class("loaded");
                    item.btn.remove_css_class("unloaded");
                } else {
                    item.btn.remove_css_class("loaded");
                    item.btn.add_css_class("unloaded");
                }
                if let Some(ref pip) = item.pip {
                    if loaded {
                        pip.add_css_class("loaded");
                        pip.remove_css_class("unloaded");
                        pip.set_tooltip_text(Some("Stateful tab (running)"));
                    } else {
                        pip.remove_css_class("loaded");
                        pip.add_css_class("unloaded");
                        pip.set_tooltip_text(Some("Stateful tab (idle)"));
                    }
                }
                if active_id == Some(item.id.as_str()) {
                    item.btn.add_css_class("selected");
                    title_s.set_label(&item.title.to_uppercase());
                    m.active_right_x = Some((item.rect.x + item.rect.w) as f64);
                    m.active_y = Some(item.rect.y as f64 + item.rect.h as f64 * 0.5);
                } else {
                    item.btn.remove_css_class("selected");
                }
            }
            metrics_s.set(m);
            canvas_s.queue_draw();
        })
    };

    let rebuild_geometry: Rc<dyn Fn()> = {
        let ctx_g = ctx.clone();
        let stage_g = stage.clone();
        let canvas_g = arc_canvas.clone();
        let panel_g = panel_card.clone();
        let detail_g = detail_card.clone();
        let btns_g = tab_buttons.clone();
        let metrics_g = arc_metrics.clone();
        let mask_sync_g = schedule_mask_sync.clone();
        let stor_g = storage.clone();
        let sync_g = sync_active_visuals.clone();
        Rc::new(move || {
            let mon = ctx_g.monitor_info();
            let mw = if mon.logical_width > 320 {
                mon.logical_width
            } else {
                1920
            };
            let mh = if mon.logical_height > 320 {
                mon.logical_height
            } else {
                1080
            };

            popdown_all_popovers(stage_g.upcast_ref());
            for item in btns_g.borrow_mut().drain(..) {
                cleanup_popovers(item.btn.upcast_ref());
                stage_g.remove(&item.btn);
            }

            let tabs: Vec<TabInfo> = ctx_g
                .tabs()
                .into_iter()
                .filter(|t| t.in_sidebar)
                .collect();
            let active_id = ctx_g.active_tab();

            let m = ArcMetrics::compute(mw, mh, tabs.len());
            metrics_g.set(m);
            canvas_g.set_size_request(m.mw, m.mh);
            stage_g.set_size_request(m.mw, m.mh);

            panel_g.set_size_request(m.panel_w, m.panel_h);
            stage_g.move_(&panel_g, m.panel_x as f64, m.panel_y as f64);

            if ctx_g.slots.detail_host.get_visible() {
                let det_x = m.panel_x + m.panel_w + 14;
                detail_g.set_visible(true);
                detail_g.set_size_request(m.det_w, m.panel_h);
                stage_g.move_(&detail_g, det_x as f64, m.panel_y as f64);
            } else {
                detail_g.set_visible(false);
            }

            let count = tabs.len();
            for (idx, tab) in tabs.iter().enumerate() {
                let frac = if count <= 1 {
                    0.5
                } else {
                    idx as f64 / (count - 1) as f64
                };
                let theta = (PI + m.half_angle) - (2.0 * m.half_angle * frac);
                let bx = (m.cx + m.radius * theta.cos() - m.btn_w as f64 * 0.5).round() as i32;
                let by = (m.cy + m.radius * theta.sin() - m.btn_h as f64 * 0.5).round() as i32;

                let is_stateful = tab.lifecycle == ModuleLifecycle::Stateful;
                let btn_row = Box::builder()
                    .orientation(Orientation::Horizontal)
                    .spacing(4)
                    .halign(Align::Fill)
                    .build();
                let lbl = Label::builder()
                    .label(&tab.title)
                    .halign(Align::Start)
                    .hexpand(true)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .build();
                let badge_lbl = Label::builder()
                    .label(tab.badge.as_deref().unwrap_or(""))
                    .halign(Align::End)
                    .valign(Align::Center)
                    .visible(tab.badge.is_some())
                    .css_classes(vec!["sidebar-tab-badge".to_string()])
                    .build();
                btn_row.append(&lbl);
                btn_row.append(&badge_lbl);

                let pip_opt = if is_stateful {
                    let mut pip_classes = vec!["sidebar-stateful-pip".to_string()];
                    pip_classes.push(if tab.is_loaded { "loaded" } else { "unloaded" }.to_string());
                    let pip = Box::builder()
                        .valign(Align::Center)
                        .halign(Align::End)
                        .css_classes(pip_classes)
                        .tooltip_text(if tab.is_loaded {
                            "Stateful tab (running)"
                        } else {
                            "Stateful tab (idle)"
                        })
                        .build();
                    btn_row.append(&pip);
                    Some(pip)
                } else {
                    None
                };

                let mut classes = vec!["sidebar-nav-btn".to_string()];
                if is_stateful {
                    classes.push("stateful".to_string());
                }
                classes.push(if tab.is_loaded { "loaded" } else { "unloaded" }.to_string());
                if active_id.as_deref() == Some(tab.id.as_str()) {
                    classes.push("selected".to_string());
                }
                let btn = Button::builder()
                    .child(&btn_row)
                    .css_classes(classes)
                    .build();
                btn.set_size_request(m.btn_w, m.btn_h);

                {
                    let tid = tab.id.clone();
                    let ctx_b = ctx_g.clone();
                    let stor_b = stor_g.clone();
                    let sync_click = sync_g.clone();
                    btn.connect_clicked(move |_| {
                        let loaded_now = ctx_b
                            .tabs()
                            .into_iter()
                            .find(|t| t.id == tid)
                            .map(|t| t.is_loaded)
                            .unwrap_or(false);
                        if ctx_b.active_tab().as_deref() == Some(tid.as_str()) && !loaded_now {
                            ctx_b.kill_tab(&tid, true);
                        } else {
                            ctx_b.switch_tab(&tid);
                        }
                        sync_click(None);
                        stor_b.save(&RadialShellState {
                            last_tab: Some(tid.clone()),
                        });
                    });
                }

                {
                    let rc = GestureClick::builder().button(3).build();
                    let id_rc = tab.id.clone();
                    let title_rc = tab.title.clone();
                    let ctx_rc = ctx_g.clone();
                    let sync_rc = sync_g.clone();
                    let btn_weak = btn.downgrade();
                    rc.connect_pressed(move |_, _, _, _| {
                        let Some(parent_btn) = btn_weak.upgrade() else {
                            return;
                        };
                        let loaded_now = ctx_rc
                            .tabs()
                            .into_iter()
                            .find(|t| t.id == id_rc)
                            .map(|t| t.is_loaded)
                            .unwrap_or(false);
                        let pop = Popover::builder()
                            .css_classes(vec!["fav-popover".to_string()])
                            .position(PositionType::Right)
                            .autohide(true)
                            .build();
                        pop.set_parent(&parent_btn);
                        pop.connect_closed(|p| {
                            let pw = p.downgrade();
                            gtk4::glib::idle_add_local_once(move || {
                                if let Some(p) = pw.upgrade() {
                                    p.set_child(None::<&Widget>);
                                    if p.parent().is_some() {
                                        p.unparent();
                                    }
                                }
                            });
                        });
                        let gm = ctx_rc.module_ctx.popover_guard.clone();
                        pop.connect_map(move |_| gm.set(gm.get() + 1));
                        let gu = ctx_rc.module_ctx.popover_guard.clone();
                        pop.connect_unmap(move |_| {
                            let g = gu.clone();
                            gtk4::glib::timeout_add_local_once(
                                Duration::from_millis(150),
                                move || {
                                    g.set(g.get().saturating_sub(1));
                                },
                            );
                        });

                        let menu_box = Box::builder()
                            .orientation(Orientation::Vertical)
                            .spacing(4)
                            .build();
                        let status_txt = if loaded_now {
                            format!("{} · Running", title_rc)
                        } else if is_stateful {
                            format!("{} · Idle", title_rc)
                        } else {
                            format!("{} · Stateless", title_rc)
                        };
                        menu_box.append(
                            &Label::builder()
                                .label(&status_txt)
                                .halign(Align::Start)
                                .margin_start(4)
                                .margin_end(4)
                                .css_classes(vec!["plan-subnote".to_string()])
                                .build(),
                        );

                        if loaded_now {
                            let kill_btn = Button::builder()
                                .label("Kill Tab")
                                .css_classes(vec!["plan-delete-menu-btn".to_string()])
                                .build();
                            {
                                let p = pop.clone();
                                let id_k = id_rc.clone();
                                let ck = ctx_rc.clone();
                                let sk = sync_rc.clone();
                                kill_btn.connect_clicked(move |_| {
                                    p.popdown();
                                    (ck.module_ctx.play_sound)("destructive_click");
                                    let id_k = id_k.clone();
                                    let ck = ck.clone();
                                    let sk = sk.clone();
                                    gtk4::glib::idle_add_local_once(move || {
                                        ck.kill_tab(&id_k, false);
                                        sk(None);
                                    });
                                });
                            }
                            let restart_btn = Button::builder()
                                .label("Restart Tab")
                                .css_classes(vec!["fav-item-btn".to_string()])
                                .build();
                            {
                                let p = pop.clone();
                                let id_r = id_rc.clone();
                                let cr = ctx_rc.clone();
                                let sr = sync_rc.clone();
                                restart_btn.connect_clicked(move |_| {
                                    p.popdown();
                                    let id_r = id_r.clone();
                                    let cr = cr.clone();
                                    let sr = sr.clone();
                                    gtk4::glib::idle_add_local_once(move || {
                                        cr.kill_tab(&id_r, true);
                                        sr(None);
                                    });
                                });
                            }
                            menu_box.append(&kill_btn);
                            menu_box.append(&restart_btn);
                        } else {
                            let open_btn = Button::builder()
                                .label("Open Tab")
                                .css_classes(vec!["fav-item-btn".to_string()])
                                .build();
                            {
                                let p = pop.clone();
                                let id_o = id_rc.clone();
                                let co = ctx_rc.clone();
                                let so = sync_rc.clone();
                                open_btn.connect_clicked(move |_| {
                                    p.popdown();
                                    let id_o = id_o.clone();
                                    let co = co.clone();
                                    let so = so.clone();
                                    gtk4::glib::idle_add_local_once(move || {
                                        if co.active_tab().as_deref() == Some(id_o.as_str()) {
                                            co.kill_tab(&id_o, true);
                                        } else {
                                            co.switch_tab(&id_o);
                                        }
                                        so(None);
                                    });
                                });
                            }
                            menu_box.append(&open_btn);
                        }

                        pop.set_child(Some(&menu_box));
                        pop.popup();
                    });
                    btn.add_controller(rc);
                }

                let rect = RectPx {
                    x: bx.max(28),
                    y: by.clamp(8, (m.mh - m.btn_h - 8).max(8)),
                    w: m.btn_w,
                    h: m.btn_h,
                };
                stage_g.put(&btn, rect.x as f64, rect.y as f64);
                btns_g.borrow_mut().push(OrbitalTabBtn {
                    id: tab.id.clone(),
                    title: tab.title.clone(),
                    btn,
                    pip: pip_opt,
                    rect,
                });
            }

            sync_g(active_id.as_deref());
            mask_sync_g();
        })
    };

    // Custom Cairo orbital ring backdrop using shared ArcMetrics + live theme palette
    {
        let ctx_draw = ctx.clone();
        let metrics_draw = arc_metrics.clone();
        arc_canvas.set_draw_func(move |_area, cr, _width, _height| {
            let m = metrics_draw.get();
            let pal = ctx_draw.palette();
            let (bg_r, bg_g, bg_b, _) = pal.bg_main_rgba(0.55);
            let (a1_r, a1_g, a1_b, _) = pal.accent1_rgba(0.35);
            let (a2_r, a2_g, a2_b, _) = pal.accent2_rgba(0.85);

            let a_start = PI - m.half_angle - 0.04;
            let a_end = PI + m.half_angle + 0.04;

            cr.set_source_rgba(bg_r, bg_g, bg_b, 0.55);
            cr.set_line_width(24.0);
            cr.arc(m.cx, m.cy, m.radius, a_start, a_end);
            let _ = cr.stroke();

            cr.set_source_rgba(a1_r, a1_g, a1_b, 0.35);
            cr.set_line_width(1.0);
            cr.arc(m.cx, m.cy, (m.radius - 24.0).max(20.0), a_start, a_end);
            let _ = cr.stroke();

            cr.set_source_rgba(a2_r, a2_g, a2_b, 0.85);
            cr.set_line_width(2.0);
            cr.arc(m.cx, m.cy, m.radius, a_start, a_end);
            let _ = cr.stroke();

            if let (Some(rx), Some(ay)) = (m.active_right_x, m.active_y) {
                let target_x = m.panel_x as f64;
                if rx < target_x {
                    cr.set_source_rgba(a2_r, a2_g, a2_b, 0.85);
                    cr.set_line_width(1.5);
                    cr.move_to(rx + 2.0, ay);
                    cr.line_to(target_x, ay);
                    let _ = cr.stroke();

                    cr.arc(rx + 2.0, ay, 3.5, 0.0, 2.0 * PI);
                    let _ = cr.fill();
                }
            }
        });
    }

    stage.put(&arc_canvas, 0.0, 0.0);
    stage.put(&panel_card, 260.0, 100.0);
    stage.put(&detail_card, 710.0, 100.0);

    // Wrap stage inside Style Package GLSL shaders & GSK ColorGradeBin, then animate via stage_anim
    let init_m = arc_metrics.get();
    let shaded_stage = ctx.wrap_with_style_shaders(
        &window,
        &stage,
        (init_m.panel_x, init_m.panel_y, init_m.panel_w, init_m.panel_h),
    );
    let mut anim_classes = vec!["radial-shell-stage".to_string()];
    if ctx.is_open() {
        anim_classes.push("open".to_string());
        stage.remove_css_class("dash-hibernated");
    }
    let stage_anim = Box::builder()
        .orientation(Orientation::Horizontal)
        .css_classes(anim_classes)
        .visible(ctx.is_open())
        .can_target(ctx.is_open())
        .build();
    stage_anim.append(&shaded_stage);

    root_fixed.put(&stage_anim, 0.0, 0.0);
    root_fixed.put(&edge_trigger, 0.0, 420.0);
    window.set_child(Some(&root_fixed));

    // Pop Out Tab button: spawns staggered independent floating layer-shell windows per tab
    {
        let ctx_pop = ctx.clone();
        let pop_map = popout_windows.clone();
        let pop_cnt = popout_counter.clone();
        popout_btn.connect_clicked(move |_| {
            let Some(tab_id) = ctx_pop.active_tab() else {
                return;
            };
            if let Some(existing) = pop_map.borrow().get(&tab_id) {
                existing.present();
                return;
            }
            let Some(mounted) = ctx_pop.mount_tab_standalone(&tab_id) else {
                return;
            };
            let stagger = (pop_cnt.get() % 5) * 34;
            pop_cnt.set(pop_cnt.get().wrapping_add(1));

            let pop_win = ApplicationWindow::builder()
                .application(&ctx_pop.app)
                .title(&mounted.title)
                .default_width(380)
                .default_height(540)
                .build();
            pop_win.init_layer_shell();
            pop_win.set_namespace("lily-dashboard");
            pop_win.set_layer(Layer::Top);
            pop_win.set_keyboard_mode(KeyboardMode::OnDemand);
            pop_win.set_anchor(Edge::Top, true);
            pop_win.set_anchor(Edge::Right, true);
            pop_win.set_margin(Edge::Top, 28 + stagger);
            pop_win.set_margin(Edge::Right, 28 + stagger);
            ctx_pop.bind_window_to_active_monitor(&pop_win);
            ctx_pop.attach_standard_sound_hooks(&pop_win);

            let outer = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(8)
                .css_classes(vec!["dash-box".to_string()])
                .build();
            let main_col = Box::builder()
                .orientation(Orientation::Vertical)
                .spacing(6)
                .width_request(360)
                .vexpand(true)
                .build();
            let top = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(6)
                .vexpand(false)
                .margin_start(10)
                .margin_end(10)
                .margin_top(8)
                .build();
            top.append(
                &Label::builder()
                    .label(&mounted.title)
                    .halign(Align::Start)
                    .hexpand(true)
                    .css_classes(vec!["plan-h2".to_string()])
                    .build(),
            );
            let close_pop = Button::builder()
                .label("×")
                .css_classes(vec!["plan-line-del-btn".to_string()])
                .build();
            {
                let pw = pop_win.clone();
                close_pop.connect_clicked(move |_| pw.close());
            }
            top.append(&close_pop);
            main_col.append(&top);
            main_col.append(&mounted.widget);
            outer.append(&main_col);

            if let Some(ref dp) = mounted.detail_pane {
                dp.set_width_request(360);
                dp.set_vexpand(true);
                outer.append(dp);
            }
            if let Some(ref show_cb) = mounted.on_show {
                show_cb();
            }

            let hide_cb = mounted.on_hide.clone();
            let map_rm = pop_map.clone();
            let id_rm = mounted.id.clone();
            pop_win.connect_close_request(move |_| {
                if let Some(ref h) = hide_cb {
                    h();
                }
                map_rm.borrow_mut().remove(&id_rm);
                gtk4::glib::Propagation::Proceed
            });
            pop_win.set_child(Some(&outer));
            pop_map.borrow_mut().insert(mounted.id, pop_win.clone());
            pop_win.present();
        });
    }

    // Immediate escape hatch back to the built-in shell
    {
        let ctx_fb = ctx.clone();
        std_shell_btn.connect_clicked(move |_| ctx_fb.fallback_to_standard_shell());
    }

    // Coalesced detail_host visibility listener: re-syncs detail_card & exact Wayland hitboxes
    {
        let pending_det = Rc::new(Cell::new(false));
        let geom_det = rebuild_geometry.clone();
        let mask_det = schedule_mask_sync.clone();
        ctx.slots.detail_host.connect_visible_notify(move |_| {
            if pending_det.replace(true) {
                return;
            }
            let pd = pending_det.clone();
            let gd = geom_det.clone();
            let md = mask_det.clone();
            gtk4::glib::idle_add_local_once(move || {
                pd.set(false);
                gd();
                md();
            });
        });
    }

    // Re-sync hitboxes whenever detail_card or panel_card allocates a wider/taller child
    {
        let mask_dc = schedule_mask_sync.clone();
        detail_card.connect_notify_local(Some("width"), move |_, _| mask_dc());
        let mask_pc = schedule_mask_sync.clone();
        panel_card.connect_notify_local(Some("width"), move |_, _| mask_pc());
    }

    // Subscribe to live dashboard EventBus updates
    let guards: Rc<RefCell<Vec<SubscriptionGuard>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let pending_ev_geom = Rc::new(Cell::new(false));
        let geom_ev = rebuild_geometry.clone();
        let canvas_ev = arc_canvas.clone();
        let sync_ev = sync_active_visuals.clone();
        let mask_ev = schedule_mask_sync.clone();
        guards
            .borrow_mut()
            .push(ctx.module_ctx.events.subscribe(move |ev| match ev {
                CoreEvent::ThemeChanged | CoreEvent::StyleReloaded => {
                    canvas_ev.queue_draw();
                    mask_ev();
                }
                CoreEvent::MonitorChanged | CoreEvent::SidebarBadgeChanged { .. } => {
                    if !pending_ev_geom.replace(true) {
                        let pg = pending_ev_geom.clone();
                        let gd = geom_ev.clone();
                        gtk4::glib::idle_add_local_once(move || {
                            pg.set(false);
                            gd();
                        });
                    }
                }
                CoreEvent::TabChanged(active) => {
                    sync_ev(Some(active.as_str()));
                    mask_ev();
                }
                _ => {}
            }));
    }

    rebuild_geometry();
    {
        let mask_r = schedule_mask_sync.clone();
        let trig_r = edge_trigger.clone();
        let root_r = root_fixed.clone();
        let ctx_r = ctx.clone();
        window.connect_realize(move |_| {
            let mon = ctx_r.monitor_info();
            let mh = if mon.logical_height > 320 {
                mon.logical_height
            } else {
                1080
            };
            root_r.move_(&trig_r, 0.0, ((mh - 84) / 2).max(0) as f64);
            mask_r();
        });
    }
    {
        let mask_mp = schedule_mask_sync.clone();
        window.connect_map(move |_| {
            mask_mp();
        });
    }
    window.present();

    let stage_open = stage.clone();
    let anim_open = stage_anim.clone();
    let win_open = window.clone();
    let open_flag = is_open_state.clone();
    let mask_open = schedule_mask_sync.clone();
    let upd_close = update_mask_and_shaders.clone();
    let geom_open = rebuild_geometry.clone();
    let sync_open = sync_active_visuals.clone();
    let gen_open = slide_gen.clone();
    let sync_css_open = sync_anim_css.clone();

    let geom_refresh = rebuild_geometry.clone();
    let sync_css_ref = sync_anim_css.clone();
    let ctx_mon = ctx.clone();
    let win_mon = window.clone();
    let root_mon = root_fixed.clone();
    let trig_mon = edge_trigger.clone();
    let geom_mon = rebuild_geometry.clone();

    let guards_td = guards.clone();
    let pops_td = popout_windows.clone();
    let stor_td = storage.clone();
    let prov_td = anim_provider.clone();

    ShellHandle::new(vec![window.upcast()])
        .with_open_changed(move |open| {
            open_flag.set(open);
            let cur_gen = gen_open.get().wrapping_add(1);
            gen_open.set(cur_gen);
            sync_css_open();
            let anim_ms = crate::config::get().layout.anim_duration_ms.max(16);

            if open {
                if !stage_open.has_css_class("dash-hibernated") {
                    stage_open.add_css_class("dash-hibernated");
                }
                anim_open.set_visible(true);
                anim_open.set_can_target(true);
                win_open.set_keyboard_mode(KeyboardMode::Exclusive);
                geom_open();
                sync_open(None);
                mask_open();
                win_open.present();

                let ao = anim_open.clone();
                let go = gen_open.clone();
                let oo = open_flag.clone();
                gtk4::glib::idle_add_local_once(move || {
                    if go.get() == cur_gen && oo.get() {
                        ao.add_css_class("open");
                    }
                });

                let so_done = stage_open.clone();
                let go_done = gen_open.clone();
                let oo_done = open_flag.clone();
                let mo_done = mask_open.clone();
                gtk4::glib::timeout_add_local_once(Duration::from_millis(anim_ms), move || {
                    if go_done.get() == cur_gen && oo_done.get() {
                        so_done.remove_css_class("dash-hibernated");
                        mo_done();
                    }
                });
            } else {
                stage_open.add_css_class("dash-hibernated");
                anim_open.set_can_target(false);
                anim_open.remove_css_class("open");
                win_open.set_keyboard_mode(KeyboardMode::None);

                let ao_done = anim_open.clone();
                let go_done = gen_open.clone();
                let oo_done = open_flag.clone();
                let uc_done = upd_close.clone();
                gtk4::glib::timeout_add_local_once(Duration::from_millis(anim_ms), move || {
                    if go_done.get() == cur_gen && !oo_done.get() {
                        ao_done.set_visible(false);
                        uc_done();
                    }
                });
            }
        })
        .with_layout_refresh(move || {
            sync_css_ref();
            geom_refresh();
        })
        .with_monitor_changed(move |info: &MonitorInfo| {
            ctx_mon.bind_window_to_active_monitor(&win_mon);
            let mh = if info.logical_height > 320 {
                info.logical_height
            } else {
                1080
            };
            root_mon.move_(&trig_mon, 0.0, ((mh - 84) / 2).max(0) as f64);
            geom_mon();
        })
        .with_teardown(move || {
            guards_td.borrow_mut().clear();
            stor_td.flush();
            if let Some(display) = gtk4::gdk::Display::default() {
                gtk4::style_context_remove_provider_for_display(&display, &prov_td);
            }
            for (_, pw) in pops_td.borrow_mut().drain() {
                pw.set_visible(false);
                pw.close();
            }
        })
}
