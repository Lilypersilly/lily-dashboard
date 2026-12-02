// @dash-id: overlay_shader_example
// @dash-title: Overlay Shader Example
// @dash-kind: overlay
// Dashpendencies:
//! Minimal `@dash-kind: overlay` floating HUD pill sharing Lily Dashboard's
//! active Style Package shaders (`backdrop.frag`, `overlay.frag`, `post.frag`)
//! and GSK color grading (`ColorGradeBin`).
//!
//! To try it out:
//!   1. Copy this file up one directory into `modules/overlay_shader_example.rs`
//!   2. Click "Reload Dashboard" in the sidebar footer and confirm the trust prompt
//!   3. Toggle Style Shaders / Full-UI Post-Processing / Color Grading in
//!      `System -> Styling` to watch this floating overlay update live!

use crate::module_api::{CoreEvent, ModuleContext, ModuleHandle};
use gtk4::prelude::*;
use gtk4::{Align, Box, Button, Label, Orientation};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use std::cell::RefCell;
use std::rc::Rc;

pub fn build(ctx: &ModuleContext) -> ModuleHandle {
    let win = gtk4::Window::builder()
        .decorated(false)
        .resizable(false)
        .build();
    win.add_css_class("dash-window");

    win.init_layer_shell();
    win.set_layer(Layer::Overlay);
    win.set_namespace(Some("lily-overlay-example"));
    win.set_keyboard_mode(KeyboardMode::None);
    win.set_anchor(Edge::Top, true);
    win.set_anchor(Edge::Right, true);
    win.set_margin(Edge::Top, 18);
    win.set_margin(Edge::Right, 18);

    let card = Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(10)
        .margin_end(10)
        .css_classes(vec!["sys-card".to_string()])
        .build();

    let icon_lbl = Label::builder()
        .label("󰚗")
        .css_classes(vec!["plan-h2".to_string()])
        .build();
    let status_lbl = Label::builder()
        .label("Overlay HUD · Ready")
        .halign(Align::Start)
        .css_classes(vec!["plan-body".to_string()])
        .build();

    let pulse_btn = Button::builder()
        .label("Styling")
        .css_classes(vec!["fav-item-btn".to_string()])
        .tooltip_text("Jump to System -> Styling")
        .build();
    {
        let switch_tab = ctx.switch_tab.clone();
        pulse_btn.connect_clicked(move |_| switch_tab("system"));
    }

    card.append(&icon_lbl);
    card.append(&status_lbl);
    card.append(&pulse_btn);

    // Share Style Package GLSL shaders (`backdrop.frag`, `overlay.frag`, `post.frag`)
    // and GSK `ColorGradeBin` with `0 Hz` tick overhead whenever unmapped.
    let shaded = ctx.wrap_with_style_shaders(&win, &card);
    win.set_child(Some(&shaded));

    let sub_guard = Rc::new(RefCell::new(Some(ctx.events.subscribe({
        let lbl = status_lbl.clone();
        let ctx_c = ctx.clone();
        move |ev| match ev {
            CoreEvent::DrawerToggled(open) => {
                lbl.set_label(if *open {
                    "Overlay HUD · Drawer Open"
                } else {
                    "Overlay HUD · Drawer Closed"
                });
            }
            CoreEvent::ThemeChanged | CoreEvent::StyleReloaded => {
                let pal = ctx_c.palette();
                lbl.set_label(&format!("Overlay HUD · {}", pal.accent1));
            }
            _ => {}
        }
    }))));

    win.connect_destroy(move |_| {
        sub_guard.borrow_mut().take();
    });

    win.present();

    // Dummy widget for `ModuleHandle` (overlay modules are not added to the sidebar).
    ModuleHandle::simple(Box::new(Orientation::Vertical, 0))
}
