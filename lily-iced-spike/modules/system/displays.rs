use iced::widget::{column, row, slider, text, Space};
use iced::{Alignment, Element, Length, Task};
use std::collections::HashMap;
use std::time::Duration;

use crate::chrome::spawn_blocking_task;
use crate::core::config::{self, HyprMonitorDetail};
use crate::core::events::CoreEvent;
use crate::core::module::ModuleContext;
use crate::style::widgets::{plan_fmt_btn, score_badge, section_header, subnote, sys_card};
use crate::style::StyleTokens;

const SCALE_PRESETS: &[(f64, &str)] = &[
    (1.0, "1.0"),
    (1.25, "1.25"),
    (1.33, "1.33"),
    (1.5, "1.5"),
    (1.75, "1.75"),
    (2.0, "2.0"),
];

#[derive(Clone, Debug)]
pub enum DisplaysMsg {
    Refresh,
    MonitorsLoaded {
        gen: u64,
        monitors: Vec<HyprMonitorDetail>,
    },
    FocusMonitor(String),
    ScalePreview(String, f64),
    ScaleCommit(String, f64),
    ScaleApplied(u64, String, f64),
    ReloadHyprland,
    HyprlandReloaded(u64),
}

#[derive(Clone, Debug)]
pub struct DisplaysState {
    pub monitors: Vec<HyprMonitorDetail>,
    slider_scales: HashMap<String, f64>,
    in_flight: bool,
    gen: u64,
    pub status_note: Option<String>,
}

impl Default for DisplaysState {
    fn default() -> Self {
        Self::new()
    }
}

pub fn logical_dimensions(width: i64, height: i64, transform: i64, scale: f64) -> (i64, i64) {
    let safe_scale = scale.max(0.5);
    let (raw_w, raw_h) = if transform.rem_euclid(2) == 1 {
        (height, width)
    } else {
        (width, height)
    };
    let log_w = ((raw_w as f64) / safe_scale).round() as i64;
    let log_h = ((raw_h as f64) / safe_scale).round() as i64;
    (log_w, log_h)
}

impl DisplaysState {
    pub fn new() -> Self {
        Self {
            monitors: Vec::new(),
            slider_scales: HashMap::new(),
            in_flight: false,
            gen: 1,
            status_note: None,
        }
    }

    pub fn invalidate(&mut self) {
        self.in_flight = false;
        self.gen = self.gen.wrapping_add(1);
    }

    pub fn trigger_refresh(&mut self) -> Task<DisplaysMsg> {
        if self.in_flight {
            return Task::none();
        }
        self.in_flight = true;
        let gen = self.gen;
        spawn_blocking_task(move || DisplaysMsg::MonitorsLoaded {
            gen,
            monitors: config::list_hypr_monitors(),
        })
    }

    fn apply_scale(&mut self, name: String, raw_scale: f64) -> Task<DisplaysMsg> {
        let s = ((raw_scale.clamp(0.5, 3.0)) * 100.0).round() / 100.0;
        self.slider_scales.insert(name.clone(), s.clamp(0.75, 2.50));
        self.status_note = Some(format!("Setting {} scale to {:.2}x...", name, s));
        let gen = self.gen;
        let mname = name.clone();
        spawn_blocking_task(move || {
            config::update(|c| {
                c.hyprland.monitor_scales.insert(mname.clone(), s);
            });
            config::hypr_set_monitor_scale(&mname, s);
            std::thread::sleep(Duration::from_millis(220));
            DisplaysMsg::ScaleApplied(gen, mname, s)
        })
    }

    pub fn update(&mut self, msg: DisplaysMsg, ctx: &mut ModuleContext<'_>) -> Task<DisplaysMsg> {
        match msg {
            DisplaysMsg::Refresh => self.trigger_refresh(),
            DisplaysMsg::MonitorsLoaded { gen, monitors } => {
                if gen != self.gen {
                    return Task::none();
                }
                self.in_flight = false;
                self.monitors = monitors;
                for m in &self.monitors {
                    self.slider_scales
                        .insert(m.name.clone(), m.scale.clamp(0.75, 2.50));
                }
                Task::none()
            }
            DisplaysMsg::FocusMonitor(name) => {
                ctx.play_sound("button_click");
                config::hypr_focus_monitor(&name);
                self.status_note = Some(format!("Focused {}", name));
                self.trigger_refresh()
            }
            DisplaysMsg::ScalePreview(name, val) => {
                let s = ((val * 100.0).round() / 100.0).clamp(0.75, 2.50);
                self.slider_scales.insert(name, s);
                Task::none()
            }
            DisplaysMsg::ScaleCommit(name, raw) => {
                ctx.play_sound("button_click");
                self.apply_scale(name, raw)
            }
            DisplaysMsg::ScaleApplied(gen, name, scale) => {
                if gen != self.gen {
                    return Task::none();
                }
                self.status_note = Some(format!("{} scale set to {:.2}x", name, scale));
                ctx.events.publish(CoreEvent::MonitorChanged);
                ctx.events.publish(CoreEvent::LayoutChanged);
                self.trigger_refresh()
            }
            DisplaysMsg::ReloadHyprland => {
                ctx.play_sound("button_click");
                self.status_note = Some("Reloading Hyprland config...".to_string());
                let gen = self.gen;
                spawn_blocking_task(move || {
                    config::hypr_reload_preserving_overrides();
                    DisplaysMsg::HyprlandReloaded(gen)
                })
            }
            DisplaysMsg::HyprlandReloaded(gen) => {
                if gen != self.gen {
                    return Task::none();
                }
                self.status_note = Some("Hyprland config reloaded.".to_string());
                ctx.events.publish(CoreEvent::MonitorChanged);
                ctx.events.publish(CoreEvent::LayoutChanged);
                self.trigger_refresh()
            }
        }
    }

    pub fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, DisplaysMsg> {
        let mut col = column![section_header(tokens, "CONNECTED MONITORS")].spacing(8);

        if let Some(ref note) = self.status_note {
            col = col.push(subnote(tokens, note.as_str()));
        }

        if self.monitors.is_empty() {
            col = col.push(subnote(tokens, "Could not query Hyprland monitors."));
        } else {
            for m in &self.monitors {
                let title_str = if m.focused {
                    format!("{}  (Focused)", m.name)
                } else {
                    m.name.clone()
                };

                let (log_w, log_h) = logical_dimensions(m.width, m.height, m.transform, m.scale);
                let spec_str = format!(
                    "{}x{} @ {:.0}Hz  •  {}x{} logical  •  Scale {:.2}  •  WS {}",
                    m.width, m.height, m.refresh, log_w, log_h, m.scale, m.workspace
                );

                let top_row = row![
                    column![
                        text(title_str)
                            .font(tokens.ui_font_bold())
                            .size(tokens.fs(15.0))
                            .color(tokens.accent2(1.0)),
                        subnote(tokens, spec_str),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("Focus")
                            .font(tokens.ui_font_bold())
                            .size(tokens.fs(12.0)),
                        m.focused,
                        DisplaysMsg::FocusMonitor(m.name.clone()),
                    ),
                ]
                .spacing(8)
                .align_y(Alignment::Center);

                let slider_val = self
                    .slider_scales
                    .get(&m.name)
                    .copied()
                    .unwrap_or_else(|| m.scale.clamp(0.75, 2.50));

                let scale_hdr = row![
                    text("Display Scale")
                        .size(tokens.fs(13.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                    score_badge(tokens, format!("{:.2}x", slider_val)),
                ]
                .spacing(6)
                .align_y(Alignment::Center);

                let mut preset_row = row![].spacing(4);
                for &(val, lbl) in SCALE_PRESETS {
                    let active = (m.scale - val).abs() < 0.02;
                    preset_row = preset_row.push(
                        plan_fmt_btn(
                            tokens,
                            text(lbl)
                                .font(tokens.ui_font_bold())
                                .size(tokens.fs(12.0)),
                            active,
                            DisplaysMsg::ScaleCommit(m.name.clone(), val),
                        )
                        .width(Length::Fill),
                    );
                }

                let name_drag = m.name.clone();
                let name_rel = m.name.clone();
                let scale_slider = slider(0.75..=2.50, slider_val, move |v| {
                    DisplaysMsg::ScalePreview(name_drag.clone(), v)
                })
                .step(0.01)
                .on_release(DisplaysMsg::ScaleCommit(name_rel, slider_val))
                .style(tokens.slider_style())
                .width(Length::Fill);

                col = col.push(sys_card(
                    tokens,
                    column![top_row, scale_hdr, preset_row, scale_slider].spacing(6),
                ));
            }
        }

        col = col.push(Space::new().height(4));
        col = col.push(section_header(tokens, "HYPRLAND ACTIONS"));
        col = col.push(
            plan_fmt_btn(
                tokens,
                text("Reload Hyprland Config")
                    .font(tokens.ui_font_bold())
                    .size(tokens.fs(13.0)),
                false,
                DisplaysMsg::ReloadHyprland,
            )
            .width(Length::Fill),
        );

        col.width(Length::Fill).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_logical_resolution_with_rotation_and_scale() {
        assert_eq!(logical_dimensions(2560, 1440, 0, 1.0), (2560, 1440));
        assert_eq!(logical_dimensions(3840, 2160, 0, 1.5), (2560, 1440));
        // Portrait transform (1 or 3) swaps width and height before scaling
        assert_eq!(logical_dimensions(2560, 1440, 1, 1.0), (1440, 2560));
        assert_eq!(logical_dimensions(3840, 2160, 3, 2.0), (1080, 1920));
        // Clamps tiny/zero scale safely
        assert_eq!(logical_dimensions(1920, 1080, 0, 0.0), (3840, 2160));
    }
}
