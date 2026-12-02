// @dash-id: aegis_halo
// @dash-title: Aegis Command Halo
// @dash-kind: shell
// Dashpendencies:
//! Dual-mode articulated cockpit shell (`Twin Wings` / `Crown Arc`) for Lily Dashboard.
//!
//! Install:
//!   1. Save as `modules/aegis_halo.rs`
//!   2. Click **Reload Dashboard** and approve the third-party module prompt
//!   3. Open `System -> Styling` -> **Shell Override** -> **Aegis Command Halo**
//!      (or run `lily-dashboard --shell aegis_halo` / `--shell default`)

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

const TRIGGER_W: i32 = 136;
const TRIGGER_H: i32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum HaloMode {
    TwinWings,
    CrownArc,
}

impl Default for HaloMode {
    fn default() -> Self {
        Self::TwinWings
    }
}

impl HaloMode {
    fn toggled(self) -> Self {
        match self {
            Self::TwinWings => Self::CrownArc,
            Self::CrownArc => Self::TwinWings,
        }
    }

    fn button_label(self) -> &'static str {
        match self {
            Self::TwinWings => "Wings ⇄ Crown",
            Self::CrownArc => "Crown ⇄ Wings",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct AegisState {
    last_tab: Option<String>,
    mode: HaloMode,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveSide {
    None,
    LeftWing,
    RightWing,
    Crown,
}

#[derive(Clone, Copy)]
struct HaloMetrics {
    mw: i32,
    mh: i32,
    mode: HaloMode,
    detail_open: bool,

    // Floating canopy & reactor bars
    canopy_x: i32,
    canopy_y: i32,
    canopy_w: i32,
    canopy_h: i32,
    dock_x: i32,
    dock_y: i32,
    dock_w: i32,
    dock_h: i32,

    // Core panels
    panel_x: i32,
    panel_y: i32,
    panel_w: i32,
    panel_h: i32,
    det_x: i32,
    det_w: i32,

    // Orbital tab button dimensions
    btn_w: i32,
    btn_h: i32,

    // Twin-wing circle parameters
    left_cx: f64,
    right_cx: f64,
    wing_cy: f64,
    wing_radius: f64,
    wing_half_angle: f64,

    // Crown-arc circle parameters
    crown_cx: f64,
    crown_cy: f64,
    crown_radius: f64,
    crown_half_angle: f64,

    // Active tab anchor for Cairo telemetry conduit
    active_side: ActiveSide,
    active_pt_x: f64,
    active_pt_y: f64,
}

impl Default for HaloMetrics {
    fn default() -> Self {
        Self::compute(1920, 1080, 14, false, HaloMode::TwinWings, 0, 0)
    }
}

impl HaloMetrics {
    fn compute(
        mw: i32,
        mh: i32,
        tab_count: usize,
        detail_open: bool,
        mode: HaloMode,
        min_pw: i32,
        min_dw: i32,
    ) -> Self {
        let mw = mw.max(900);
        let mh = mh.max(560);
        let count = tab_count.max(1);

        let canopy_h = 40;
        let canopy_y = TRIGGER_H + 10;
        let canopy_w = (mw as f64 * 0.62)
            .round()
            .clamp(560.0, (mw - 64).max(460) as f64) as i32;
        let canopy_x = (mw - canopy_w) / 2;

        let dock_h = 44;
        let dock_y = mh - dock_h - 18;
        let dock_w = canopy_w;
        let dock_x = canopy_x;

        let gap = 14;

        match mode {
            HaloMode::TwinWings => {
                let avail_h = (dock_y - (canopy_y + canopy_h) - 28).max(320);
                let panel_h = (avail_h as f64 * 0.94)
                    .round()
                    .clamp(320.0, avail_h as f64) as i32;
                let panel_y = canopy_y + canopy_h + 14 + (avail_h - panel_h) / 2;

                let left_count = (count + 1) / 2;
                let right_count = count / 2;
                let max_side = left_count.max(right_count).max(1);

                let btn_w = if mw < 1400 { 118 } else { 136 };
                let btn_h = ((panel_h as f64 * 0.86 / max_side as f64) - 8.0)
                    .clamp(25.0, 38.0)
                    .round() as i32;

                let clearance = 28;
                let outer_pad = 12;
                let min_bow = 14.0;
                let desired_bow = if detail_open {
                    (mw as f64 * 0.028).clamp(22.0, 50.0)
                } else {
                    (mw as f64 * 0.052).clamp(48.0, 92.0)
                };

                let min_wing_reserve = btn_w + clearance + min_bow as i32 + outer_pad;
                let max_core = (mw - 2 * min_wing_reserve).max(360);

                let (panel_w, det_w, core_w) = if detail_open {
                    let target_pw = 440.max(min_pw);
                    let target_dw = 560.max(min_dw);
                    if target_pw + gap + target_dw <= max_core {
                        (target_pw, target_dw, target_pw + gap + target_dw)
                    } else {
                        let dw = target_dw.min((max_core - gap - 320).max(320));
                        let pw = (max_core - gap - dw).max(320);
                        (pw, dw, pw + gap + dw)
                    }
                } else {
                    let pw = 540.max(min_pw).min(max_core.max(360));
                    let dw = 500.min((mw / 3).max(320));
                    (pw, dw, pw)
                };

                let panel_x = ((mw - core_w) / 2).max(min_wing_reserve);
                let det_x = panel_x + panel_w + gap;
                let core_right = panel_x + core_w;

                let x_tip_l = (panel_x - clearance) as f64 - btn_w as f64 * 0.5;
                let x_tip_r = (core_right + clearance) as f64 + btn_w as f64 * 0.5;
                let max_bow_l =
                    (x_tip_l - btn_w as f64 * 0.5 - outer_pad as f64).max(min_bow);
                let max_bow_r =
                    ((mw as f64 - outer_pad as f64) - (x_tip_r + btn_w as f64 * 0.5)).max(min_bow);
                let eff_bow = desired_bow.min(max_bow_l).min(max_bow_r).max(min_bow);

                let x_mid_l = x_tip_l - eff_bow;
                let x_mid_r = x_tip_r + eff_bow;

                let half_h = ((panel_h as f64 * 0.88 - btn_h as f64) * 0.5).max(70.0);
                let wing_radius = (half_h * half_h + eff_bow * eff_bow) / (2.0 * eff_bow);
                let left_cx = x_mid_l + wing_radius;
                let right_cx = x_mid_r - wing_radius;
                let wing_cy = panel_y as f64 + panel_h as f64 * 0.5;
                let wing_half_angle = (half_h / wing_radius).clamp(0.04, 0.99).asin();

                Self {
                    mw,
                    mh,
                    mode,
                    detail_open,
                    canopy_x,
                    canopy_y,
                    canopy_w,
                    canopy_h,
                    dock_x,
                    dock_y,
                    dock_w,
                    dock_h,
                    panel_x,
                    panel_y,
                    panel_w,
                    panel_h,
                    det_x,
                    det_w,
                    btn_w,
                    btn_h,
                    left_cx,
                    right_cx,
                    wing_cy,
                    wing_radius,
                    wing_half_angle,
                    crown_cx: mw as f64 * 0.5,
                    crown_cy: mh as f64,
                    crown_radius: 600.0,
                    crown_half_angle: 0.4,
                    active_side: ActiveSide::None,
                    active_pt_x: 0.0,
                    active_pt_y: 0.0,
                }
            }
            HaloMode::CrownArc => {
                let btn_w = ((mw as f64 * 0.84 / count as f64) - 6.0)
                    .clamp(74.0, 118.0)
                    .round() as i32;
                let btn_h = 30;

                let span_w = (count as f64 * (btn_w as f64 + 6.0))
                    .min((mw - 56).max(360) as f64);
                let half_w = ((span_w - btn_w as f64) * 0.5).max(80.0);
                let crown_bow = (mh as f64 * 0.075).clamp(40.0, 82.0);
                let top_y = canopy_y + canopy_h + 16;
                let y_mid = top_y as f64 + btn_h as f64 * 0.5;

                let crown_radius = (half_w * half_w + crown_bow * crown_bow) / (2.0 * crown_bow);
                let crown_cx = mw as f64 * 0.5;
                let crown_cy = y_mid + crown_radius;
                let crown_half_angle = (half_w / crown_radius).clamp(0.05, 0.99).asin();

                let panel_y = (top_y as f64 + crown_bow + btn_h as f64 + 18.0).round() as i32;
                let panel_h = (dock_y - panel_y - 16).max(300);

                let core_budget = (mw - 64).max(360);
                let (panel_w, det_w, core_w) = if detail_open {
                    let target_pw = 480.max(min_pw);
                    let target_dw = 560.max(min_dw);
                    if target_pw + gap + target_dw <= core_budget {
                        (target_pw, target_dw, target_pw + gap + target_dw)
                    } else {
                        let dw = target_dw.min((core_budget - gap - 320).max(320));
                        let pw = (core_budget - gap - dw).max(320);
                        (pw, dw, pw + gap + dw)
                    }
                } else {
                    let pw = 580.max(min_pw).min(core_budget.max(360));
                    let dw = 500.min((mw / 3).max(320));
                    (pw, dw, pw)
                };

                let panel_x = (mw - core_w) / 2;
                let det_x = panel_x + panel_w + gap;

                Self {
                    mw,
                    mh,
                    mode,
                    detail_open,
                    canopy_x,
                    canopy_y,
                    canopy_w,
                    canopy_h,
                    dock_x,
                    dock_y,
                    dock_w,
                    dock_h,
                    panel_x,
                    panel_y,
                    panel_w,
                    panel_h,
                    det_x,
                    det_w,
                    btn_w,
                    btn_h,
                    left_cx: 0.0,
                    right_cx: 0.0,
                    wing_cy: 0.0,
                    wing_radius: 400.0,
                    wing_half_angle: 0.4,
                    crown_cx,
                    crown_cy,
                    crown_radius,
                    crown_half_angle,
                    active_side: ActiveSide::None,
                    active_pt_x: 0.0,
                    active_pt_y: 0.0,
                }
            }
        }
    }

    fn core_right(&self) -> i32 {
        if self.detail_open {
            self.det_x + self.det_w
        } else {
            self.panel_x + self.panel_w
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
    let storage = ctx.module_ctx.storage("aegis_halo");
    let saved_state: AegisState = storage.load().unwrap_or_default();
    if let Some(ref tab) = saved_state.last_tab {
        ctx.switch_tab(tab);
    }

    let halo_mode = Rc::new(Cell::new(saved_state.mode));

    let window = ApplicationWindow::builder()
        .application(&ctx.app)
        .title("Lily Dashboard (Aegis Command Halo)")
        .css_classes(vec!["aegis-shell-window".to_string()])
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
                ".aegis-shell-stage {{ \
                    transform: translateY(-28px) scale(0.955); \
                    opacity: 0.0; \
                    transition: transform {ms}ms cubic-bezier(0.22, 0.84, 0.28, 1), opacity {ms}ms ease; \
                 }} \
                 .aegis-shell-stage.open {{ \
                    transform: translateY(0px) scale(1.0); \
                    opacity: 1.0; \
                 }} \
                 .aegis-trigger {{ \
                    min-height: 18px; \
                    padding: 0px 12px; \
                    font-size: 11px; \
                    letter-spacing: 2px; \
                    font-weight: 700; \
                 }} \
                 .aegis-power .power-btn {{ \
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
    let hud_canvas = DrawingArea::builder().can_target(false).build();

    // Top-center tactical notch trigger (keeps left/right monitor edges totally free)
    let edge_trigger = Button::builder()
        .label("◈ AEGIS")
        .css_classes(vec![
            "trigger-btn".to_string(),
            "edge-top".to_string(),
            "aegis-trigger".to_string(),
        ])
        .tooltip_text("Toggle Aegis Command Halo")
        .build();
    edge_trigger.set_size_request(TRIGGER_W, TRIGGER_H);
    edge_trigger.set_focusable(false);
    edge_trigger.set_focus_on_click(false);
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

    // Top floating Canopy Bridge: Workspaces + Weather + Tray
    let canopy_card = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(10)
        .overflow(Overflow::Hidden)
        .css_classes(vec![
            "dash-box".to_string(),
            "layout-block".to_string(),
            "aegis-canopy".to_string(),
        ])
        .build();
    ctx.slots.workspaces.set_hexpand(true);
    ctx.slots.workspaces.set_vexpand(false);
    ctx.slots.workspaces.set_valign(Align::Center);
    ctx.slots.weather.set_hexpand(false);
    ctx.slots.weather.set_vexpand(false);
    ctx.slots.weather.set_valign(Align::Center);
    ctx.slots.tray.set_hexpand(false);
    ctx.slots.tray.set_vexpand(false);
    ctx.slots.tray.set_valign(Align::Center);

    let canopy_inner = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(10)
        .hexpand(true)
        .margin_start(10)
        .margin_end(10)
        .margin_top(4)
        .margin_bottom(4)
        .build();
    canopy_inner.append(&ctx.slots.workspaces);
    canopy_inner.append(&ctx.slots.weather);
    canopy_inner.append(&ctx.slots.tray);
    canopy_card.append(&canopy_inner);

    // Center Command Core hosting active module stack
    let panel_card = Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(4)
        .overflow(Overflow::Hidden)
        .css_classes(vec![
            "dash-box".to_string(),
            "layout-block".to_string(),
            "aegis-core".to_string(),
        ])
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
        .label("AEGIS HALO")
        .halign(Align::Start)
        .hexpand(true)
        .css_classes(vec!["fav-group-header".to_string()])
        .build();
    let mode_btn = Button::builder()
        .label(halo_mode.get().button_label())
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Morph between articulated Twin Wings and overhead Crown Arc")
        .build();
    let popout_btn = Button::builder()
        .label("Pop Out")
        .css_classes(vec!["plan-fmt-btn".to_string()])
        .tooltip_text("Spawn the active tab in an independent floating layer-shell window")
        .build();
    let close_btn = Button::builder()
        .label("×")
        .css_classes(vec!["plan-line-del-btn".to_string()])
        .tooltip_text("Close Aegis Command Halo")
        .build();
    {
        let ctx_close = ctx.clone();
        close_btn.connect_clicked(move |_| ctx_close.set_open(false));
    }
    header_bar.append(&active_title_lbl);
    header_bar.append(&mode_btn);
    header_bar.append(&popout_btn);
    header_bar.append(&close_btn);

    ctx.slots.main_panel.set_hexpand(true);
    ctx.slots.main_panel.set_vexpand(true);
    ctx.slots.main_panel.set_valign(Align::Fill);

    panel_card.append(&header_bar);
    panel_card.append(&ctx.slots.main_panel);

    // Secondary Detail Wing
    let detail_card = Box::builder()
        .orientation(Orientation::Vertical)
        .overflow(Overflow::Hidden)
        .css_classes(vec![
            "dash-box".to_string(),
            "layout-block".to_string(),
            "aegis-detail".to_string(),
        ])
        .visible(false)
        .build();
    ctx.slots.detail_host.set_hexpand(true);
    ctx.slots.detail_host.set_vexpand(true);
    detail_card.append(&ctx.slots.detail_host);

    // Bottom floating Reactor Dock: Power Row + Popout Clear + Standard Shell + Reload
    let dock_card = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .overflow(Overflow::Hidden)
        .css_classes(vec![
            "dash-box".to_string(),
            "layout-block".to_string(),
            "aegis-dock".to_string(),
        ])
        .build();
    let dock_inner = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .hexpand(true)
        .margin_start(10)
        .margin_end(10)
        .margin_top(5)
        .margin_bottom(5)
        .build();

    let power_wrap = Box::builder()
        .orientation(Orientation::Horizontal)
        .hexpand(false)
        .vexpand(false)
        .valign(Align::Center)
        .css_classes(vec!["aegis-power".to_string()])
        .build();
    ctx.slots.power_row.set_hexpand(false);
    ctx.slots.power_row.set_vexpand(false);
    power_wrap.append(&ctx.slots.power_row);

    let dock_spacer = Box::builder()
        .orientation(Orientation::Horizontal)
        .hexpand(true)
        .build();

    let clear_popouts_btn = Button::builder()
        .label("Clear Popouts")
        .css_classes(vec!["plan-line-del-btn".to_string()])
        .visible(false)
        .tooltip_text("Close all detached floating tab windows")
        .build();
    let std_shell_btn = Button::builder()
        .label("Standard Shell")
        .css_classes(vec!["plan-close-btn".to_string()])
        .tooltip_text("Return to standard Lily Dashboard shell")
        .build();
    ctx.slots.reload_btn.set_hexpand(false);
    ctx.slots.reload_btn.set_vexpand(false);

    dock_inner.append(&power_wrap);
    dock_inner.append(&dock_spacer);
    dock_inner.append(&clear_popouts_btn);
    dock_inner.append(&std_shell_btn);
    dock_inner.append(&ctx.slots.reload_btn);
    dock_card.append(&dock_inner);

    struct WingTabBtn {
        id: String,
        title: String,
        btn: Button,
        pip: Option<Box>,
        rect: RectPx,
        side: ActiveSide,
    }

    let tab_buttons: Rc<RefCell<Vec<WingTabBtn>>> = Rc::new(RefCell::new(Vec::new()));
    let metrics_cell: Rc<Cell<HaloMetrics>> = Rc::new(Cell::new(HaloMetrics::default()));
    let observed_panel_w = Rc::new(Cell::new(0i32));
    let observed_det_w = Rc::new(Cell::new(0i32));
    let popout_windows: Rc<RefCell<HashMap<String, ApplicationWindow>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let popout_counter = Rc::new(Cell::new(0i32));
    let is_open_state = Rc::new(Cell::new(ctx.is_open()));
    let slide_gen = Rc::new(Cell::new(0u64));

    let sync_popout_badge: Rc<dyn Fn()> = {
        let pop_map = popout_windows.clone();
        let clear_btn = clear_popouts_btn.clone();
        Rc::new(move || {
            let n = pop_map.borrow().len();
            if n > 0 {
                clear_btn.set_label(&format!("Clear Popouts ({})", n));
                clear_btn.set_visible(true);
            } else {
                clear_btn.set_visible(false);
            }
        })
    };

    let update_mask_and_shaders: Rc<dyn Fn()> = {
        let win_m = window.clone();
        let open_m = is_open_state.clone();
        let trig_m = edge_trigger.clone();
        let canopy_m = canopy_card.clone();
        let dock_m = dock_card.clone();
        let panel_m = panel_card.clone();
        let detail_m = detail_card.clone();
        let btns_m = tab_buttons.clone();
        let metrics_m = metrics_cell.clone();
        let ctx_m = ctx.clone();
        Rc::new(move || {
            let Some(surface) = win_m.surface() else {
                return;
            };
            let m = metrics_m.get();
            let region = Region::create();

            if let Some(tr) = allocated_rect_in_window(trig_m.upcast_ref(), &win_m) {
                let _ = region.union_rectangle(&tr.to_cairo());
            } else {
                let tx = ((m.mw - TRIGGER_W) / 2).max(0);
                let _ = region.union_rectangle(&RectangleInt::new(tx, 0, TRIGGER_W, TRIGGER_H + 4));
            }

            if open_m.get() {
                let c_rect = allocated_rect_in_window(canopy_m.upcast_ref(), &win_m).unwrap_or(
                    RectPx {
                        x: m.canopy_x - 2,
                        y: m.canopy_y - 2,
                        w: m.canopy_w + 4,
                        h: m.canopy_h + 4,
                    },
                );
                let d_bar_rect = allocated_rect_in_window(dock_m.upcast_ref(), &win_m).unwrap_or(
                    RectPx {
                        x: m.dock_x - 2,
                        y: m.dock_y - 2,
                        w: m.dock_w + 4,
                        h: m.dock_h + 4,
                    },
                );
                let p_rect = allocated_rect_in_window(panel_m.upcast_ref(), &win_m).unwrap_or(
                    RectPx {
                        x: m.panel_x - 2,
                        y: m.panel_y - 2,
                        w: m.panel_w + 4,
                        h: m.panel_h + 4,
                    },
                );

                let _ = region.union_rectangle(&c_rect.to_cairo());
                let _ = region.union_rectangle(&d_bar_rect.to_cairo());
                let _ = region.union_rectangle(&p_rect.to_cairo());

                let mut min_x = c_rect.x.min(d_bar_rect.x).min(p_rect.x);
                let mut min_y = c_rect.y.min(d_bar_rect.y).min(p_rect.y);
                let mut max_x = (c_rect.x + c_rect.w)
                    .max(d_bar_rect.x + d_bar_rect.w)
                    .max(p_rect.x + p_rect.w);
                let mut max_y = (c_rect.y + c_rect.h)
                    .max(d_bar_rect.y + d_bar_rect.h)
                    .max(p_rect.y + p_rect.h);

                if detail_m.is_visible() {
                    let det_rect = allocated_rect_in_window(detail_m.upcast_ref(), &win_m)
                        .unwrap_or(RectPx {
                            x: m.det_x - 2,
                            y: m.panel_y - 2,
                            w: m.det_w + 4,
                            h: m.panel_h + 4,
                        });
                    let _ = region.union_rectangle(&det_rect.to_cairo());
                    min_x = min_x.min(det_rect.x);
                    min_y = min_y.min(det_rect.y);
                    max_x = max_x.max(det_rect.x + det_rect.w);
                    max_y = max_y.max(det_rect.y + det_rect.h);
                }

                for item in btns_m.borrow().iter() {
                    let b_rect = allocated_rect_in_window(item.btn.upcast_ref(), &win_m)
                        .unwrap_or(item.rect);
                    let _ = region.union_rectangle(&b_rect.to_cairo());
                    min_x = min_x.min(b_rect.x);
                    min_y = min_y.min(b_rect.y);
                    max_x = max_x.max(b_rect.x + b_rect.w);
                    max_y = max_y.max(b_rect.y + b_rect.h);
                }

                ctx_m.update_shader_bounds((
                    (min_x - 16).max(0),
                    (min_y - 16).max(0),
                    (max_x - min_x + 32).min(m.mw).max(1),
                    (max_y - min_y + 32).min(m.mh).max(1),
                ));
            }

            surface.set_input_region(&region);
        })
    };

    // 6-frame self-terminating hitbox sync burst (0 Hz idle)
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
        let metrics_s = metrics_cell.clone();
        let canvas_s = hud_canvas.clone();
        Rc::new(move |active_override: Option<&str>| {
            let live_tabs = ctx_s.tabs();
            let active_owned = active_override
                .map(|s| s.to_string())
                .or_else(|| ctx_s.active_tab());
            let active_id = active_owned.as_deref();
            let mut m = metrics_s.get();
            m.active_side = ActiveSide::None;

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
                    m.active_side = item.side;
                    match item.side {
                        ActiveSide::LeftWing => {
                            m.active_pt_x = (item.rect.x + item.rect.w) as f64;
                            m.active_pt_y = item.rect.y as f64 + item.rect.h as f64 * 0.5;
                        }
                        ActiveSide::RightWing => {
                            m.active_pt_x = item.rect.x as f64;
                            m.active_pt_y = item.rect.y as f64 + item.rect.h as f64 * 0.5;
                        }
                        ActiveSide::Crown => {
                            m.active_pt_x = item.rect.x as f64 + item.rect.w as f64 * 0.5;
                            m.active_pt_y = (item.rect.y + item.rect.h) as f64;
                        }
                        ActiveSide::None => {}
                    }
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
        let root_g = root_fixed.clone();
        let trig_g = edge_trigger.clone();
        let stage_g = stage.clone();
        let canvas_g = hud_canvas.clone();
        let canopy_g = canopy_card.clone();
        let dock_g = dock_card.clone();
        let panel_g = panel_card.clone();
        let detail_g = detail_card.clone();
        let btns_g = tab_buttons.clone();
        let metrics_g = metrics_cell.clone();
        let obs_pw_g = observed_panel_w.clone();
        let obs_dw_g = observed_det_w.clone();
        let mode_g = halo_mode.clone();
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

            root_g.move_(&trig_g, ((mw - TRIGGER_W) / 2).max(0) as f64, 0.0);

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
            let detail_open = ctx_g.slots.detail_host.get_visible();
            if !detail_open {
                obs_dw_g.set(0);
            }
            let cur_mode = mode_g.get();

            let pref_pw = ctx_g.slots.main_panel.preferred_size().0.width() + 20;
            let min_pw = pref_pw.max(obs_pw_g.get());
            let min_dw = if detail_open {
                let pref_dw = ctx_g.slots.detail_host.preferred_size().0.width() + 20;
                pref_dw.max(obs_dw_g.get())
            } else {
                0
            };

            let m = HaloMetrics::compute(mw, mh, tabs.len(), detail_open, cur_mode, min_pw, min_dw);
            metrics_g.set(m);
            canvas_g.set_size_request(m.mw, m.mh);
            stage_g.set_size_request(m.mw, m.mh);

            canopy_g.set_size_request(m.canopy_w, m.canopy_h);
            stage_g.move_(&canopy_g, m.canopy_x as f64, m.canopy_y as f64);

            dock_g.set_size_request(m.dock_w, m.dock_h);
            stage_g.move_(&dock_g, m.dock_x as f64, m.dock_y as f64);

            let req_pw = if detail_open {
                m.panel_w.min(480)
            } else {
                m.panel_w
            };
            panel_g.set_size_request(req_pw, m.panel_h);
            stage_g.move_(&panel_g, m.panel_x as f64, m.panel_y as f64);

            if detail_open {
                detail_g.set_visible(true);
                detail_g.set_size_request(m.det_w.min(560), m.panel_h);
                stage_g.move_(&detail_g, m.det_x as f64, m.panel_y as f64);
            } else {
                detail_g.set_visible(false);
            }

            let count = tabs.len();
            let left_count = (count + 1) / 2;
            let right_count = count - left_count;

            for (idx, tab) in tabs.iter().enumerate() {
                let (bx, by, side, pop_pos) = match cur_mode {
                    HaloMode::TwinWings => {
                        if idx < left_count {
                            let frac = if left_count <= 1 {
                                0.5
                            } else {
                                idx as f64 / (left_count - 1) as f64
                            };
                            let theta =
                                (PI + m.wing_half_angle) - (2.0 * m.wing_half_angle * frac);
                            let x = (m.left_cx + m.wing_radius * theta.cos()
                                - m.btn_w as f64 * 0.5)
                                .round() as i32;
                            let y = (m.wing_cy + m.wing_radius * theta.sin()
                                - m.btn_h as f64 * 0.5)
                                .round() as i32;
                            (x, y, ActiveSide::LeftWing, PositionType::Right)
                        } else {
                            let r_idx = idx - left_count;
                            let frac = if right_count <= 1 {
                                0.5
                            } else {
                                r_idx as f64 / (right_count - 1) as f64
                            };
                            let theta = -m.wing_half_angle + (2.0 * m.wing_half_angle * frac);
                            let x = (m.right_cx + m.wing_radius * theta.cos()
                                - m.btn_w as f64 * 0.5)
                                .round() as i32;
                            let y = (m.wing_cy + m.wing_radius * theta.sin()
                                - m.btn_h as f64 * 0.5)
                                .round() as i32;
                            (x, y, ActiveSide::RightWing, PositionType::Left)
                        }
                    }
                    HaloMode::CrownArc => {
                        let frac = if count <= 1 {
                            0.5
                        } else {
                            idx as f64 / (count - 1) as f64
                        };
                        let theta = (-PI * 0.5 - m.crown_half_angle)
                            + (2.0 * m.crown_half_angle * frac);
                        let x = (m.crown_cx + m.crown_radius * theta.cos()
                            - m.btn_w as f64 * 0.5)
                            .round() as i32;
                        let y = (m.crown_cy + m.crown_radius * theta.sin()
                            - m.btn_h as f64 * 0.5)
                            .round() as i32;
                        (x, y, ActiveSide::Crown, PositionType::Bottom)
                    }
                };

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
                    let mode_b = mode_g.clone();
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
                        stor_b.save(&AegisState {
                            last_tab: Some(tid.clone()),
                            mode: mode_b.get(),
                        });
                    });
                }

                // Right-click stateful tab context menu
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
                            .position(pop_pos)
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
                    x: bx.clamp(8, (m.mw - m.btn_w - 8).max(8)),
                    y: by.clamp(8, (m.mh - m.btn_h - 8).max(8)),
                    w: m.btn_w,
                    h: m.btn_h,
                };
                stage_g.put(&btn, rect.x as f64, rect.y as f64);
                btns_g.borrow_mut().push(WingTabBtn {
                    id: tab.id.clone(),
                    title: tab.title.clone(),
                    btn,
                    pip: pip_opt,
                    rect,
                    side,
                });
            }

            sync_g(active_id.as_deref());
            mask_sync_g();
        })
    };

    // Custom Cairo holographic cockpit rig + tick marks + active callout conduit
    {
        let ctx_draw = ctx.clone();
        let metrics_draw = metrics_cell.clone();
        hud_canvas.set_draw_func(move |_area, cr, _w, _h| {
            let m = metrics_draw.get();
            let pal = ctx_draw.palette();
            let (bg_r, bg_g, bg_b, _) = pal.bg_main_rgba(0.45);
            let (a1_r, a1_g, a1_b, _) = pal.accent1_rgba(0.55);
            let (a2_r, a2_g, a2_b, _) = pal.accent2_rgba(0.90);

            let core_l = m.panel_x as f64;
            let core_r = m.core_right() as f64;
            let core_t = m.panel_y as f64;
            let core_b = (m.panel_y + m.panel_h) as f64;

            // 1. Structural chamfered conduits linking Canopy & Reactor Dock to Core
            cr.set_source_rgba(a1_r, a1_g, a1_b, 0.42);
            cr.set_line_width(1.25);
            let can_b = (m.canopy_y + m.canopy_h) as f64;
            let can_l = (m.canopy_x + 36) as f64;
            let can_r = (m.canopy_x + m.canopy_w - 36) as f64;
            cr.move_to(can_l, can_b);
            cr.line_to(can_l + 14.0, (can_b + core_t) * 0.5);
            cr.line_to(core_l + 24.0, core_t);
            cr.move_to(can_r, can_b);
            cr.line_to(can_r - 14.0, (can_b + core_t) * 0.5);
            cr.line_to(core_r - 24.0, core_t);

            let dock_t = m.dock_y as f64;
            let dock_l = (m.dock_x + 36) as f64;
            let dock_r = (m.dock_x + m.dock_w - 36) as f64;
            cr.move_to(dock_l, dock_t);
            cr.line_to(dock_l + 14.0, (dock_t + core_b) * 0.5);
            cr.line_to(core_l + 24.0, core_b);
            cr.move_to(dock_r, dock_t);
            cr.line_to(dock_r - 14.0, (dock_t + core_b) * 0.5);
            cr.line_to(core_r - 24.0, core_b);
            let _ = cr.stroke();

            // 2. Corner reticle L-brackets framing the active core footprint
            let pad = 8.0;
            let arm = 22.0;
            cr.set_source_rgba(a2_r, a2_g, a2_b, 0.85);
            cr.set_line_width(2.0);
            // Top-left
            cr.move_to(core_l - pad, core_t - pad + arm);
            cr.line_to(core_l - pad, core_t - pad);
            cr.line_to(core_l - pad + arm, core_t - pad);
            // Top-right
            cr.move_to(core_r + pad - arm, core_t - pad);
            cr.line_to(core_r + pad, core_t - pad);
            cr.line_to(core_r + pad, core_t - pad + arm);
            // Bottom-left
            cr.move_to(core_l - pad, core_b + pad - arm);
            cr.line_to(core_l - pad, core_b + pad);
            cr.line_to(core_l - pad + arm, core_b + pad);
            // Bottom-right
            cr.move_to(core_r + pad - arm, core_b + pad);
            cr.line_to(core_r + pad, core_b + pad);
            cr.line_to(core_r + pad, core_b + pad - arm);
            let _ = cr.stroke();

            // 3. Mode-specific orbital rails + degree tick marks
            match m.mode {
                HaloMode::TwinWings => {
                    let l_start = PI - m.wing_half_angle - 0.05;
                    let l_end = PI + m.wing_half_angle + 0.05;
                    let r_start = -m.wing_half_angle - 0.05;
                    let r_end = m.wing_half_angle + 0.05;

                    // Soft dark backing rails
                    cr.set_source_rgba(bg_r, bg_g, bg_b, 0.45);
                    cr.set_line_width(24.0);
                    cr.arc(m.left_cx, m.wing_cy, m.wing_radius, l_start, l_end);
                    let _ = cr.stroke();
                    cr.arc(m.right_cx, m.wing_cy, m.wing_radius, r_start, r_end);
                    let _ = cr.stroke();

                    // Outer telemetry hairlines + tick marks
                    let outer_r = m.wing_radius + 18.0;
                    cr.set_source_rgba(a1_r, a1_g, a1_b, 0.40);
                    cr.set_line_width(1.0);
                    cr.arc(m.left_cx, m.wing_cy, outer_r, l_start, l_end);
                    let _ = cr.stroke();
                    cr.arc(m.right_cx, m.wing_cy, outer_r, r_start, r_end);
                    let _ = cr.stroke();

                    let ticks = 24;
                    for i in 0..=ticks {
                        let f = i as f64 / ticks as f64;
                        let len = if i % 4 == 0 { 9.0 } else { 4.5 };
                        let tl = l_start + (l_end - l_start) * f;
                        cr.move_to(
                            m.left_cx + outer_r * tl.cos(),
                            m.wing_cy + outer_r * tl.sin(),
                        );
                        cr.line_to(
                            m.left_cx + (outer_r + len) * tl.cos(),
                            m.wing_cy + (outer_r + len) * tl.sin(),
                        );
                        let tr = r_start + (r_end - r_start) * f;
                        cr.move_to(
                            m.right_cx + outer_r * tr.cos(),
                            m.wing_cy + outer_r * tr.sin(),
                        );
                        cr.line_to(
                            m.right_cx + (outer_r + len) * tr.cos(),
                            m.wing_cy + (outer_r + len) * tr.sin(),
                        );
                    }
                    let _ = cr.stroke();

                    // Primary crisp orbital rings
                    cr.set_source_rgba(a2_r, a2_g, a2_b, 0.85);
                    cr.set_line_width(2.0);
                    cr.arc(m.left_cx, m.wing_cy, m.wing_radius, l_start, l_end);
                    let _ = cr.stroke();
                    cr.arc(m.right_cx, m.wing_cy, m.wing_radius, r_start, r_end);
                    let _ = cr.stroke();
                }
                HaloMode::CrownArc => {
                    let c_start = -PI * 0.5 - m.crown_half_angle - 0.03;
                    let c_end = -PI * 0.5 + m.crown_half_angle + 0.03;

                    cr.set_source_rgba(bg_r, bg_g, bg_b, 0.45);
                    cr.set_line_width(22.0);
                    cr.arc(m.crown_cx, m.crown_cy, m.crown_radius, c_start, c_end);
                    let _ = cr.stroke();

                    let outer_r = m.crown_radius + 16.0;
                    cr.set_source_rgba(a1_r, a1_g, a1_b, 0.42);
                    cr.set_line_width(1.0);
                    cr.arc(m.crown_cx, m.crown_cy, outer_r, c_start, c_end);
                    let _ = cr.stroke();

                    let ticks = 32;
                    for i in 0..=ticks {
                        let f = i as f64 / ticks as f64;
                        let len = if i % 4 == 0 { 8.0 } else { 4.0 };
                        let th = c_start + (c_end - c_start) * f;
                        cr.move_to(
                            m.crown_cx + outer_r * th.cos(),
                            m.crown_cy + outer_r * th.sin(),
                        );
                        cr.line_to(
                            m.crown_cx + (outer_r + len) * th.cos(),
                            m.crown_cy + (outer_r + len) * th.sin(),
                        );
                    }
                    let _ = cr.stroke();

                    cr.set_source_rgba(a2_r, a2_g, a2_b, 0.88);
                    cr.set_line_width(2.0);
                    cr.arc(m.crown_cx, m.crown_cy, m.crown_radius, c_start, c_end);
                    let _ = cr.stroke();
                }
            }

            // 4. Active tab targeting conduit + anchor nodes
            cr.set_source_rgba(a2_r, a2_g, a2_b, 0.92);
            cr.set_line_width(1.75);
            match m.active_side {
                ActiveSide::LeftWing if m.active_pt_x < core_l => {
                    let sx = m.active_pt_x + 3.0;
                    let sy = m.active_pt_y;
                    let ty = sy.clamp(core_t + 16.0, core_b - 16.0);
                    let mid_x = (sx + core_l) * 0.5;
                    cr.move_to(sx, sy);
                    cr.line_to(mid_x, sy);
                    cr.line_to(mid_x + 8.0, ty);
                    cr.line_to(core_l, ty);
                    let _ = cr.stroke();

                    cr.arc(sx, sy, 3.5, 0.0, 2.0 * PI);
                    let _ = cr.fill();
                    cr.arc(core_l, ty, 3.0, 0.0, 2.0 * PI);
                    let _ = cr.fill();
                }
                ActiveSide::RightWing if m.active_pt_x > core_r => {
                    let sx = m.active_pt_x - 3.0;
                    let sy = m.active_pt_y;
                    let ty = sy.clamp(core_t + 16.0, core_b - 16.0);
                    let mid_x = (sx + core_r) * 0.5;
                    cr.move_to(sx, sy);
                    cr.line_to(mid_x, sy);
                    cr.line_to(mid_x - 8.0, ty);
                    cr.line_to(core_r, ty);
                    let _ = cr.stroke();

                    cr.arc(sx, sy, 3.5, 0.0, 2.0 * PI);
                    let _ = cr.fill();
                    cr.arc(core_r, ty, 3.0, 0.0, 2.0 * PI);
                    let _ = cr.fill();
                }
                ActiveSide::Crown if m.active_pt_y < core_t => {
                    let sx = m.active_pt_x;
                    let sy = m.active_pt_y + 3.0;
                    let tx = sx.clamp(core_l + 24.0, (m.panel_x + m.panel_w) as f64 - 24.0);
                    let mid_y = (sy + core_t) * 0.5;
                    cr.move_to(sx, sy);
                    cr.line_to(sx, mid_y);
                    cr.line_to(tx, core_t);
                    let _ = cr.stroke();

                    cr.arc(sx, sy, 3.5, 0.0, 2.0 * PI);
                    let _ = cr.fill();
                    cr.arc(tx, core_t, 3.0, 0.0, 2.0 * PI);
                    let _ = cr.fill();
                }
                _ => {}
            }
        });
    }

    stage.put(&hud_canvas, 0.0, 0.0);
    stage.put(&canopy_card, 0.0, 0.0);
    stage.put(&dock_card, 0.0, 0.0);
    stage.put(&panel_card, 0.0, 0.0);
    stage.put(&detail_card, 0.0, 0.0);

    // Wrap full stage inside Style Package GLSL shaders & GSK ColorGradeBin
    let init_m = metrics_cell.get();
    let shaded_stage = ctx.wrap_with_style_shaders(
        &window,
        &stage,
        (0, 0, init_m.mw, init_m.mh),
    );
    let mut anim_classes = vec!["aegis-shell-stage".to_string()];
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
    root_fixed.put(&edge_trigger, 0.0, 0.0);
    window.set_child(Some(&root_fixed));

    // Mode morph button: Twin Wings <-> Crown Arc
    {
        let mode_c = halo_mode.clone();
        let btn_c = mode_btn.clone();
        let geom_c = rebuild_geometry.clone();
        let stor_c = storage.clone();
        let ctx_c = ctx.clone();
        mode_btn.connect_clicked(move |_| {
            let next = mode_c.get().toggled();
            mode_c.set(next);
            btn_c.set_label(next.button_label());
            (ctx_c.module_ctx.play_sound)("tab_switch");
            stor_c.save(&AegisState {
                last_tab: ctx_c.active_tab(),
                mode: next,
            });
            geom_c();
        });
    }

    // Pop Out Tab button: staggered independent floating layer-shell windows
    {
        let ctx_pop = ctx.clone();
        let pop_map = popout_windows.clone();
        let pop_cnt = popout_counter.clone();
        let badge_cb = sync_popout_badge.clone();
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
                .default_width(390)
                .default_height(560)
                .build();
            pop_win.init_layer_shell();
            pop_win.set_namespace("lily-dashboard");
            pop_win.set_layer(Layer::Top);
            pop_win.set_keyboard_mode(KeyboardMode::OnDemand);
            pop_win.set_anchor(Edge::Top, true);
            pop_win.set_anchor(Edge::Right, true);
            pop_win.set_margin(Edge::Top, 36 + stagger);
            pop_win.set_margin(Edge::Right, 28 + stagger);
            ctx_pop.bind_window_to_active_monitor(&pop_win);
            ctx_pop.attach_standard_sound_hooks(&pop_win);

            let outer = Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(8)
                .css_classes(vec!["dash-box".to_string(), "layout-block".to_string()])
                .build();
            let main_col = Box::builder()
                .orientation(Orientation::Vertical)
                .spacing(6)
                .width_request(370)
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
                dp.set_width_request(380);
                dp.set_vexpand(true);
                outer.append(dp);
            }
            if let Some(ref show_cb) = mounted.on_show {
                show_cb();
            }

            let hide_cb = mounted.on_hide.clone();
            let map_rm = pop_map.clone();
            let id_rm = mounted.id.clone();
            let badge_rm = badge_cb.clone();
            pop_win.connect_close_request(move |_| {
                if let Some(ref h) = hide_cb {
                    h();
                }
                map_rm.borrow_mut().remove(&id_rm);
                badge_rm();
                gtk4::glib::Propagation::Proceed
            });
            pop_win.set_child(Some(&outer));
            pop_map.borrow_mut().insert(mounted.id, pop_win.clone());
            badge_cb();
            pop_win.present();
        });
    }

    // Bulk-dismiss all detached popout windows
    {
        let pop_map = popout_windows.clone();
        let badge_cb = sync_popout_badge.clone();
        let ctx_clr = ctx.clone();
        clear_popouts_btn.connect_clicked(move |_| {
            let wins: Vec<ApplicationWindow> =
                pop_map.borrow_mut().drain().map(|(_, w)| w).collect();
            for pw in wins {
                pw.close();
            }
            (ctx_clr.module_ctx.play_sound)("destructive_click");
            badge_cb();
        });
    }

    // Immediate escape hatch back to the built-in shell
    {
        let ctx_fb = ctx.clone();
        std_shell_btn.connect_clicked(move |_| ctx_fb.fallback_to_standard_shell());
    }

    // Coalesced detail_host visibility listener: swings Twin Wings outward automatically
    {
        let pending_det = Rc::new(Cell::new(false));
        let geom_det = rebuild_geometry.clone();
        let mask_det = schedule_mask_sync.clone();
        let obs_det = observed_det_w.clone();
        ctx.slots.detail_host.connect_visible_notify(move |_| {
            obs_det.set(0);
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

    // Re-swing wings & re-sync hitboxes whenever detail_card or panel_card allocates wider/narrower
    {
        let pending_w = Rc::new(Cell::new(false));
        let mask_dc = schedule_mask_sync.clone();
        let geom_dc = rebuild_geometry.clone();
        let met_dc = metrics_cell.clone();
        let obs_dc = observed_det_w.clone();
        let dc_ref = detail_card.clone();
        detail_card.connect_notify_local(Some("width"), move |_, _| {
            let w = dc_ref.width();
            let needs_grow = dc_ref.is_visible() && w > met_dc.get().det_w + 2;
            let needs_shrink =
                dc_ref.is_visible() && obs_dc.get() > 0 && w > 0 && w < obs_dc.get() - 8;
            if needs_grow || needs_shrink {
                obs_dc.set(if needs_grow { w } else { 0 });
                if !pending_w.replace(true) {
                    let pw = pending_w.clone();
                    let gd = geom_dc.clone();
                    gtk4::glib::idle_add_local_once(move || {
                        pw.set(false);
                        gd();
                    });
                }
            } else {
                mask_dc();
            }
        });
    }
    {
        let pending_w = Rc::new(Cell::new(false));
        let mask_pc = schedule_mask_sync.clone();
        let geom_pc = rebuild_geometry.clone();
        let met_pc = metrics_cell.clone();
        let obs_pc = observed_panel_w.clone();
        let pc_ref = panel_card.clone();
        panel_card.connect_notify_local(Some("width"), move |_, _| {
            let w = pc_ref.width();
            let needs_grow = pc_ref.is_visible() && w > met_pc.get().panel_w + 2;
            let needs_shrink =
                pc_ref.is_visible() && obs_pc.get() > 0 && w > 0 && w < obs_pc.get() - 8;
            if needs_grow || needs_shrink {
                obs_pc.set(if needs_grow { w } else { 0 });
                if !pending_w.replace(true) {
                    let pw = pending_w.clone();
                    let gd = geom_pc.clone();
                    gtk4::glib::idle_add_local_once(move || {
                        pw.set(false);
                        gd();
                    });
                }
            } else {
                mask_pc();
            }
        });
    }

    // Live EventBus integration
    let guards: Rc<RefCell<Vec<SubscriptionGuard>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let pending_ev_geom = Rc::new(Cell::new(false));
        let geom_ev = rebuild_geometry.clone();
        let canvas_ev = hud_canvas.clone();
        let sync_ev = sync_active_visuals.clone();
        let mask_ev = schedule_mask_sync.clone();
        let obs_pw_ev = observed_panel_w.clone();
        let obs_dw_ev = observed_det_w.clone();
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
                    obs_pw_ev.set(0);
                    obs_dw_ev.set(0);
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
            let mw = if mon.logical_width > 320 {
                mon.logical_width
            } else {
                1920
            };
            root_r.move_(&trig_r, ((mw - TRIGGER_W) / 2).max(0) as f64, 0.0);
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
            let anim_ms = crate::config::get().layout.anim_duration_ms.max(16);

            if open {
                if !stage_open.has_css_class("dash-hibernated") {
                    stage_open.add_css_class("dash-hibernated");
                }
                anim_open.set_visible(true);
                anim_open.set_can_target(true);
                win_open.set_keyboard_mode(KeyboardMode::Exclusive);
                sync_open(None);
                upd_close();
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
                popdown_all_popovers(win_open.upcast_ref());
                stage_open.add_css_class("dash-hibernated");
                anim_open.set_can_target(false);
                anim_open.remove_css_class("open");
                gtk4::prelude::GtkWindowExt::set_focus(&win_open, Option::<&Widget>::None);
                win_open.set_keyboard_mode(KeyboardMode::None);
                win_open.queue_draw();
                mask_open();

                let ao_done = anim_open.clone();
                let win_done = win_open.clone();
                let go_done = gen_open.clone();
                let oo_done = open_flag.clone();
                let mc_done = mask_open.clone();
                gtk4::glib::timeout_add_local_once(Duration::from_millis(anim_ms), move || {
                    if go_done.get() == cur_gen && !oo_done.get() {
                        ao_done.set_visible(false);
                        gtk4::prelude::GtkWindowExt::set_focus(&win_done, Option::<&Widget>::None);
                        win_done.set_keyboard_mode(KeyboardMode::None);
                        win_done.queue_draw();
                        mc_done();
                    }
                });
            }
        })
        .with_layout_refresh(move || {
            sync_css_ref();
            geom_refresh();
        })
        .with_monitor_changed(move |_info: &MonitorInfo| {
            ctx_mon.bind_window_to_active_monitor(&win_mon);
            geom_mon();
        })
        .with_teardown(move || {
            guards_td.borrow_mut().clear();
            stor_td.flush();
            if let Some(display) = gtk4::gdk::Display::default() {
                gtk4::style_context_remove_provider_for_display(&display, &prov_td);
            }
            let wins: Vec<ApplicationWindow> =
                pops_td.borrow_mut().drain().map(|(_, w)| w).collect();
            for pw in wins {
                pw.set_visible(false);
                pw.close();
            }
        })
}