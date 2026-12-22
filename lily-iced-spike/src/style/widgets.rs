#![allow(dead_code)]

//! Shared styled-widget builders matching lily-dashboard's CSS classes:
//! `.dash-box`, `.layout-block`, `.plan-detail-pane`, `.sys-card`, `.fav-item-btn`,
//! `.primary-btn`, `.plan-fmt-btn`, `.plan-close-btn`, `.plan-delete-menu-btn`,
//! `.sidebar-nav-btn`, `.sidebar-stateful-pip`, `.power-btn`, `.ws-pill-btn`,
//! `.top-tool-btn`, `.floating-surface`, etc.
//!
//! All helpers use monochrome Nerd Font glyphs or plain Unicode/ASCII only (zero color emojis).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use iced::advanced::layout as iced_layout;
use iced::advanced::mouse;
use iced::advanced::overlay;
use iced::advanced::renderer;
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::widget::Operation;
use iced::advanced::{Clipboard, Shell, Widget};
use iced::touch;
use iced::widget::{
    column, container, row, scrollable, slider, text, text_input, Id as WidgetId, Space,
};
use iced::window;
use iced::{
    border, Alignment, Background, Border, Color, Element, Event, Font, Length, Padding, Pixels,
    Point, Rectangle, Shadow, Size, Vector,
};

use crate::core::layout::DockEdge;
use crate::widgets::{
    animated_chevron, gliding_hash, gliding_indicator, gliding_target, GlidingEdgeBar,
    GlidingPillStyle, GLIDING_SEGMENTED_DURATION,
};
use super::css::{CssShadow, WidgetState};
use super::frame::{ActiveIndicator, PerSideBorders, StyledFrame};
use super::motion::{
    clamp_alpha, current_popup_opacity, lerp_color, scale_color_alpha, with_popup_opacity,
    MotionValue,
};
pub use super::smooth_scroll::{smooth_scrollable, smooth_scrollable_end, SmoothScrollable};
use super::tokens::ButtonVariant;
use super::{StylePackPreview, StyleTokens};

pub fn dash_box<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    shaders_enabled: bool,
) -> StyledFrame<'a, M> {
    StyledFrame::new(content)
        .padding(14)
        .style(tokens.panel_frame_style(&["dash-box", "layout-block"], shaders_enabled))
}

pub fn detail_pane_box<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    shaders_enabled: bool,
) -> StyledFrame<'a, M> {
    StyledFrame::new(content)
        .padding(14)
        .style(tokens.panel_frame_style(&["plan-detail-pane", "layout-block"], shaders_enabled))
}

pub fn island_box<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
) -> StyledFrame<'a, M> {
    island_box_with_class(tokens, content, None)
}

pub fn island_box_with_class<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    extra_class: Option<&str>,
) -> StyledFrame<'a, M> {
    let style = match extra_class.map(str::trim).filter(|s| !s.is_empty()) {
        Some(extra) => {
            let clean = extra.trim_start_matches('.');
            tokens.panel_frame_style(&["layout-block", clean], false)
        }
        None => tokens.panel_frame_style(&["layout-block"], false),
    };
    StyledFrame::new(content).padding([8, 12]).style(style)
}

pub fn capsule_box<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
) -> StyledFrame<'a, M> {
    capsule_box_with_class(tokens, content, None)
}

pub fn capsule_box_with_class<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    extra_class: Option<&str>,
) -> StyledFrame<'a, M> {
    let style = match extra_class.map(str::trim).filter(|s| !s.is_empty()) {
        Some(extra) => {
            let clean = extra.trim_start_matches('.');
            tokens.panel_frame_style(&["layout-block", clean], false)
        }
        None => tokens.panel_frame_style(&["layout-block"], false),
    };
    StyledFrame::new(content).padding([6, 10]).style(style)
}

pub fn sys_card<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
) -> StyledFrame<'a, M> {
    StyledFrame::new(content)
        .padding([10, 12])
        .width(Length::Fill)
        .style(tokens.card_frame_style())
}

pub fn recessed_card<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
) -> StyledFrame<'a, M> {
    StyledFrame::new(content)
        .padding([10, 12])
        .width(Length::Fill)
        .style(tokens.recessed_card_frame_style())
}

pub fn context_menu_card<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
) -> StyledFrame<'a, M> {
    StyledFrame::new(content)
        .padding(6)
        .width(Length::Fixed(186.0))
        .style(tokens.context_menu_frame_style())
}

pub fn popover_card<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    width: f32,
) -> StyledFrame<'a, M> {
    StyledFrame::new(content)
        .padding(8)
        .width(Length::Fixed(width))
        .style(tokens.context_menu_frame_style())
}

pub fn tray_icon_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    on_press: M,
) -> StyledFrame<'a, M> {
    let (idle, hover, pressed) =
        tokens.secondary_btn_frame_styles(&["tray-icon-btn"], WidgetState::default(), false);
    StyledFrame::new(content)
        .on_press(on_press)
        .padding([2, 4])
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed)
}

pub fn session_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    active: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    let state = WidgetState {
        active,
        ..WidgetState::default()
    };
    let (idle, hover, pressed) = tokens.secondary_btn_frame_styles(&["power-btn"], state, active);
    StyledFrame::new(content)
        .on_press(on_press)
        .padding([5, 2])
        .height(Length::Fixed(tokens.row_h(28.0)))
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed)
}

pub fn vim_mode_pill<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    insert_mode: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    let state = WidgetState {
        active: insert_mode,
        selected: insert_mode,
        ..WidgetState::default()
    };
    let (mut idle, hover, pressed) =
        tokens.secondary_btn_frame_styles(&["vim-mode-pill", "top-tool-btn"], state, insert_mode);
    if insert_mode {
        idle.borders = PerSideBorders::uniform(1.2, tokens.accent2(0.95));
        idle.text_color = Some(tokens.on_selection_fg());
    } else {
        idle.borders = PerSideBorders::uniform(1.0, tokens.accent(0.55));
        idle.text_color = Some(tokens.contrast_accent2());
    }
    let label = if insert_mode { "INS" } else { "NRM" };
    StyledFrame::new(
        text(label)
            .font(tokens.mono_font_bold())
            .size(tokens.fs(11.0)),
    )
    .on_press(on_press)
    .padding([2, 7])
    .align_x(Alignment::Center)
    .align_y(Alignment::Center)
    .style(idle)
    .hover_style(hover)
    .pressed_style(pressed)
}

pub fn icon_text<'a>(
    tokens: &'a StyleTokens,
    glyph: impl Into<String>,
    size: f32,
) -> text::Text<'a> {
    text(glyph.into())
        .font(tokens.mono_font_face())
        .size(tokens.fs(size))
}

pub fn thin_scrollbar() -> scrollable::Scrollbar {
    scrollable::Scrollbar::new()
        .width(5)
        .scroller_width(4)
        .margin(2)
}

pub type FadingScrollable<'a, Message> = SmoothScrollable<'a, Message>;

pub fn themed_scrollable<'a, M: 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
) -> SmoothScrollable<'a, M> {
    smooth_scrollable(tokens, content)
}

pub fn themed_scrollable_end<'a, M: 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
) -> SmoothScrollable<'a, M> {
    smooth_scrollable_end(tokens, content)
}

pub fn section_header<'a, M: 'a>(tokens: &'a StyleTokens, label: &str) -> Element<'a, M> {
    text(label.to_ascii_uppercase())
        .font(tokens.mono_font_bold())
        .size(tokens.fs(12.0))
        .color(tokens.contrast_accent2())
        .into()
}

pub fn heading<'a, M: 'a>(tokens: &'a StyleTokens, label: impl Into<String>) -> Element<'a, M> {
    text(label.into())
        .font(tokens.ui_font_bold())
        .size(tokens.fs(18.0))
        .color(tokens.accent2(1.0))
        .into()
}

pub fn subheading<'a, M: 'a>(tokens: &'a StyleTokens, label: impl Into<String>) -> Element<'a, M> {
    text(label.into())
        .font(tokens.ui_font_bold())
        .size(tokens.fs(14.0))
        .color(tokens.fg_main())
        .into()
}

pub fn subnote<'a, M: 'a>(tokens: &'a StyleTokens, label: impl Into<String>) -> Element<'a, M> {
    text(label.into())
        .size(tokens.fs(12.0))
        .color(tokens.subnote_color())
        .into()
}

pub fn fav_item_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    pinned: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    fav_item_btn_inner(tokens, content, pinned, on_press, false)
}

pub fn fav_item_active_indicator_style(
    tokens: &StyleTokens,
) -> (GlidingPillStyle, Option<GlidingEdgeBar>) {
    let state = WidgetState {
        pinned: true,
        selected: true,
        active: true,
        ..WidgetState::default()
    };
    let (idle, _, _) = tokens.secondary_btn_frame_styles(&["fav-item-btn"], state, true);
    let ind_color = if tokens.button_variant == ButtonVariant::Solid {
        scale_color_alpha(tokens.on_accent_fg(), 0.85)
    } else {
        tokens.accent2(0.95)
    };
    (
        GlidingPillStyle::from_frame_style(&idle),
        Some(GlidingEdgeBar::left(ind_color)),
    )
}

pub fn fav_item_btn_gliding<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    selected: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    fav_item_btn_inner(tokens, content, selected, on_press, true)
}

fn fav_item_btn_inner<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    pinned: bool,
    on_press: M,
    gliding_managed: bool,
) -> StyledFrame<'a, M> {
    let state = WidgetState {
        pinned,
        selected: pinned,
        active: pinned,
        ..WidgetState::default()
    };
    let (mut idle, hover, pressed) =
        tokens.secondary_btn_frame_styles(&["fav-item-btn"], state, pinned);
    if gliding_managed && pinned {
        idle.background = None;
        idle.borders = PerSideBorders::default();
        idle.outer_shadows.clear();
        idle.inset_shadows.clear();
    }
    StyledFrame::new(content)
        .on_press(on_press)
        .padding([7, 10])
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed)
}

pub fn accordion_header_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    open: bool,
    title: impl Into<String>,
    summary: impl Into<String>,
    on_press: M,
) -> StyledFrame<'a, M> {
    let title_str = title.into();
    let hdr_row = row![
        animated_chevron(open)
            .key(&title_str)
            .size(tokens.fs(12.0))
            .width(Length::Fixed(tokens.fs(14.0)))
            .height(Length::Fixed(tokens.fs(14.0)))
            .color(tokens.contrast_accent2()),
        text(title_str)
            .font(tokens.mono_font_bold())
            .size(tokens.fs(12.0))
            .color(tokens.fg_main())
            .width(Length::Fill),
        subnote(tokens, summary.into()),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    fav_item_btn(tokens, hdr_row, false, on_press)
        .padding([6, 8])
        .width(Length::Fill)
}

pub fn primary_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    label: impl Into<String>,
    on_press: M,
) -> StyledFrame<'a, M> {
    let (idle, hover, pressed) = tokens.primary_btn_frame_styles();
    StyledFrame::new(
        text(label.into())
            .font(tokens.ui_font_bold())
            .size(tokens.fs(13.0)),
    )
    .on_press(on_press)
    .padding([7, 14])
    .align_x(Alignment::Center)
    .align_y(Alignment::Center)
    .style(idle)
    .hover_style(hover)
    .pressed_style(pressed)
}

pub fn destructive_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    label: impl Into<String>,
    on_press: M,
) -> StyledFrame<'a, M> {
    let (idle, hover, pressed) =
        tokens.destructive_btn_frame_styles(&["plan-delete-menu-btn"], WidgetState::default());
    StyledFrame::new(
        text(label.into())
            .font(tokens.ui_font_bold())
            .size(tokens.fs(12.0)),
    )
    .on_press(on_press)
    .padding([6, 10])
    .style(idle)
    .hover_style(hover)
    .pressed_style(pressed)
}

pub fn power_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    armed: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    let state = WidgetState {
        armed,
        ..WidgetState::default()
    };
    let (idle, hover, pressed) = if armed {
        tokens.destructive_btn_frame_styles(&["power-btn"], state)
    } else {
        tokens.secondary_btn_frame_styles(&["power-btn"], state, false)
    };
    StyledFrame::new(content)
        .on_press(on_press)
        .padding([5, 2])
        .height(Length::Fixed(tokens.row_h(28.0)))
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed)
}

pub fn ws_pill_active_style(tokens: &StyleTokens) -> GlidingPillStyle {
    let state = WidgetState {
        active: true,
        ..WidgetState::default()
    };
    let (idle, _, _) = tokens.secondary_btn_frame_styles(&["ws-pill-btn"], state, true);
    GlidingPillStyle::from_frame_style(&idle)
}

fn ws_pill_btn_inner<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    active: bool,
    on_press: M,
    gliding_managed: bool,
) -> StyledFrame<'a, M> {
    let state = WidgetState {
        active,
        ..WidgetState::default()
    };
    let (mut idle, hover, pressed) =
        tokens.secondary_btn_frame_styles(&["ws-pill-btn"], state, active);
    if gliding_managed && active {
        idle.background = None;
        idle.borders = PerSideBorders::default();
        idle.outer_shadows.clear();
        idle.inset_shadows.clear();
    }
    StyledFrame::new(content)
        .on_press(on_press)
        .padding([2, 9])
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed)
}

pub fn ws_pill_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    active: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    ws_pill_btn_inner(tokens, content, active, on_press, false)
}

pub fn ws_pill_btn_gliding<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    active: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    ws_pill_btn_inner(tokens, content, active, on_press, true)
}

pub fn top_tool_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    active: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    let state = WidgetState {
        active,
        ..WidgetState::default()
    };
    let (idle, hover, pressed) =
        tokens.secondary_btn_frame_styles(&["top-tool-btn"], state, active);
    StyledFrame::new(content)
        .on_press(on_press)
        .padding([3, 7])
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed)
}

pub fn plan_fmt_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    active: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    plan_fmt_btn_inner(tokens, content, active, on_press, false)
}

pub fn plan_fmt_active_style(tokens: &StyleTokens) -> GlidingPillStyle {
    let state = WidgetState {
        active: true,
        ..WidgetState::default()
    };
    let (idle, _, _) = tokens.secondary_btn_frame_styles(&["plan-fmt-btn"], state, true);
    GlidingPillStyle::from_frame_style(&idle)
}

pub fn plan_fmt_btn_gliding<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    active: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    plan_fmt_btn_inner(tokens, content, active, on_press, true)
}

fn plan_fmt_btn_inner<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    active: bool,
    on_press: M,
    gliding_managed: bool,
) -> StyledFrame<'a, M> {
    let state = WidgetState {
        active,
        ..WidgetState::default()
    };
    let (mut idle, hover, pressed) =
        tokens.secondary_btn_frame_styles(&["plan-fmt-btn"], state, active);
    if gliding_managed && active {
        idle.background = None;
        idle.borders = PerSideBorders::default();
        idle.outer_shadows.clear();
        idle.inset_shadows.clear();
    }
    StyledFrame::new(content)
        .on_press(on_press)
        .padding([6, 11])
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed)
}

pub fn segmented_picker_row<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    items: Vec<(String, bool, M)>,
    font_size: f32,
    spacing: f32,
    fill_width: bool,
) -> Element<'a, M> {
    let mut sig_hasher = DefaultHasher::new();
    ("seg_row", items.len(), fill_width).hash(&mut sig_hasher);
    let mut active_key = None;
    let mut r = row![].spacing(spacing);

    for (idx, (label, active, msg)) in items.into_iter().enumerate() {
        label.hash(&mut sig_hasher);
        if active && active_key.is_none() {
            active_key = Some(gliding_hash((idx, label.as_str())));
        }
        let mut btn = plan_fmt_btn_gliding(
            tokens,
            text(label).size(tokens.fs(font_size)),
            active,
            msg,
        );
        if fill_width {
            btn = btn.width(Length::Fill);
        }
        r = r.push(gliding_target(btn, active));
    }

    gliding_indicator(r, sig_hasher.finish(), active_key)
        .pill_style(plan_fmt_active_style(tokens))
        .duration(GLIDING_SEGMENTED_DURATION)
        .into()
}

pub fn segmented_picker_grid<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    items: Vec<(String, bool, M)>,
    cols: usize,
    font_size: f32,
    spacing: f32,
) -> Element<'a, M> {
    let cols = cols.max(1);
    let mut sig_hasher = DefaultHasher::new();
    ("seg_grid", cols, items.len()).hash(&mut sig_hasher);
    let mut active_key = None;

    for (idx, (label, active, _)) in items.iter().enumerate() {
        label.hash(&mut sig_hasher);
        if *active && active_key.is_none() {
            active_key = Some(gliding_hash((idx, label.as_str())));
        }
    }

    let mut grid = column![].spacing(spacing);
    let mut iter = items.into_iter();
    loop {
        let mut r = row![].spacing(spacing);
        let mut count = 0usize;
        for _ in 0..cols {
            let Some((label, active, msg)) = iter.next() else {
                break;
            };
            let btn = plan_fmt_btn_gliding(
                tokens,
                text(label).size(tokens.fs(font_size)),
                active,
                msg,
            )
            .width(Length::Fill);
            r = r.push(gliding_target(btn, active));
            count += 1;
        }
        if count == 0 {
            break;
        }
        for _ in count..cols {
            r = r.push(Space::new().width(Length::Fill));
        }
        grid = grid.push(r);
    }

    gliding_indicator(grid, sig_hasher.finish(), active_key)
        .pill_style(plan_fmt_active_style(tokens))
        .duration(GLIDING_SEGMENTED_DURATION)
        .into()
}

pub fn storage_mode_picker<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    current: crate::core::storage::StorageMode,
    on_select: impl Fn(crate::core::storage::StorageMode) -> M,
) -> Element<'a, M> {
    storage_mode_picker_subset(
        tokens,
        &crate::core::storage::StorageMode::ALL,
        current,
        on_select,
    )
}

pub fn storage_mode_picker_subset<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    modes: &[crate::core::storage::StorageMode],
    current: crate::core::storage::StorageMode,
    on_select: impl Fn(crate::core::storage::StorageMode) -> M,
) -> Element<'a, M> {
    let items = modes
        .iter()
        .copied()
        .map(|mode| (mode.short_label().to_string(), mode == current, on_select(mode)))
        .collect();
    segmented_picker_row(tokens, items, 11.0, 4.0, true)
}

pub fn style_pack_preview_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    preview: Option<&StylePackPreview>,
    label: String,
    active: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    let Some(p) = preview else {
        return plan_fmt_btn(tokens, text(label).size(tokens.fs(11.0)), active, on_press);
    };
    let (idle, hover, pressed, weight) = if active {
        (
            p.active_idle.clone(),
            p.active_hover.clone(),
            p.active_pressed.clone(),
            p.active_font_weight,
        )
    } else {
        (
            p.idle.clone(),
            p.hover.clone(),
            p.pressed.clone(),
            p.font_weight,
        )
    };
    let label_widget = text(label)
        .font(Font {
            weight,
            ..tokens.ui_font_regular()
        })
        .size(tokens.fs(11.0));
    StyledFrame::new(label_widget)
        .on_press(on_press)
        .padding([6, 11])
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed)
}

pub fn plan_close_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    on_press: M,
) -> StyledFrame<'a, M> {
    let (idle, hover, pressed) =
        tokens.secondary_btn_frame_styles(&["plan-close-btn"], WidgetState::default(), false);
    StyledFrame::new(content)
        .on_press(on_press)
        .padding([4, 9])
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed)
}

fn sidebar_folder_btn_inner<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    label: impl Into<String>,
    expanded: bool,
    has_active: bool,
    on_press: M,
    gliding_managed: bool,
) -> StyledFrame<'a, M> {
    let state = WidgetState {
        selected: has_active,
        active: has_active,
        ..WidgetState::default()
    };
    let (mut idle, hover, pressed) =
        tokens.secondary_btn_frame_styles(&["sidebar-folder-btn"], state, has_active);
    if gliding_managed && has_active {
        idle.background = None;
        idle.borders = PerSideBorders::default();
        idle.outer_shadows.clear();
        idle.inset_shadows.clear();
    }
    let label_str = label.into();
    let content = row![
        animated_chevron(expanded)
            .key(&label_str)
            .size(tokens.fs(11.0))
            .width(Length::Fixed(tokens.fs(12.0)))
            .height(Length::Fixed(tokens.fs(12.0))),
        text(label_str)
            .font(tokens.ui_font_bold())
            .size(tokens.fs(13.0)),
    ]
    .spacing(6)
    .align_y(Alignment::Center);
    StyledFrame::new(content)
        .on_press(on_press)
        .padding([5, 8])
        .width(Length::Fill)
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed)
}

pub fn sidebar_folder_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    label: impl Into<String>,
    expanded: bool,
    has_active: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    sidebar_folder_btn_inner(tokens, label, expanded, has_active, on_press, false)
}

pub fn sidebar_folder_btn_gliding<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    label: impl Into<String>,
    expanded: bool,
    has_active: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    sidebar_folder_btn_inner(tokens, label, expanded, has_active, on_press, true)
}

pub fn sidebar_footer_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    on_press: M,
) -> StyledFrame<'a, M> {
    let (idle, hover, pressed) = tokens.secondary_btn_frame_styles(
        &["sidebar-footer-btn"],
        WidgetState::default(),
        false,
    );
    StyledFrame::new(content)
        .on_press(on_press)
        .padding([2, 3])
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed)
}

pub fn line_del_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    label: impl Into<String>,
    on_press: M,
) -> StyledFrame<'a, M> {
    let r = (7.0 * tokens.rounding_scale).max(0.0);
    let red_fg = Color::from_rgb8(0xf3, 0x8b, 0xa8);
    let base = super::frame::FrameStyle {
        background: None,
        text_color: Some(tokens.fg_muted()),
        borders: PerSideBorders::default(),
        radius: border::Radius::from(r),
        ..Default::default()
    };
    let hover = super::frame::FrameStyle {
        background: Some(Background::Color(Color::from_rgba(0.953, 0.545, 0.659, 0.16))),
        text_color: Some(red_fg),
        borders: PerSideBorders::uniform(1.0, Color::from_rgba(0.953, 0.545, 0.659, 0.42)),
        ..base.clone()
    };
    let pressed = super::frame::FrameStyle {
        background: Some(Background::Color(Color::from_rgba(0.953, 0.545, 0.659, 0.28))),
        text_color: Some(red_fg),
        borders: PerSideBorders::uniform(1.0, Color::from_rgba(0.953, 0.545, 0.659, 0.65)),
        ..base.clone()
    };
    StyledFrame::new(
        text(label.into())
            .font(tokens.ui_font_bold())
            .size(tokens.fs(12.0)),
    )
    .on_press(on_press)
    .padding([2, 6])
    .align_x(Alignment::Center)
    .align_y(Alignment::Center)
    .style(base)
    .hover_style(hover)
    .pressed_style(pressed)
}

pub fn score_badge<'a, M: 'a>(tokens: &'a StyleTokens, label: impl Into<String>) -> Element<'a, M> {
    text(label.into())
        .font(tokens.mono_font_bold())
        .size(tokens.fs(12.0))
        .color(tokens.contrast_accent2())
        .into()
}

pub fn kbd_pill<'a, M: 'a>(tokens: &'a StyleTokens, label: impl Into<String>) -> Element<'a, M> {
    let bg = tokens.fg_tint(0.08);
    let fg = tokens.contrast_accent2();
    let r = (7.0 * tokens.rounding_scale).max(0.0);
    container(
        text(label.into())
            .font(tokens.mono_font_bold())
            .size(tokens.fs(11.0))
            .color(fg),
    )
    .padding([3, 8])
    .style(move |_| container::Style {
        text_color: Some(fg),
        background: Some(Background::Color(bg)),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: border::Radius::from(r),
        },
        ..Default::default()
    })
    .into()
}

pub fn wall_tile_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    active: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    let state = WidgetState {
        active,
        selected: active,
        ..WidgetState::default()
    };
    let (mut idle, mut hover, pressed) =
        tokens.secondary_btn_frame_styles(&["wall-tile-btn"], state, active);
    let r = (10.0 * tokens.rounding_scale).max(0.0);
    idle.radius = border::Radius::from(r);
    hover.radius = border::Radius::from(r);
    if active {
        idle.background = Some(Background::Color(tokens.accent_tint(0.24)));
        idle.borders = PerSideBorders::uniform(2.0, tokens.accent2(1.0));
        hover.borders = PerSideBorders::uniform(2.0, tokens.accent2(1.0));
    } else {
        idle.borders = PerSideBorders::default();
        hover.borders = PerSideBorders::default();
    }
    StyledFrame::new(content)
        .on_press(on_press)
        .padding(4)
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed)
}

pub fn flat_section<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> container::Container<'a, M> {
    container(content)
        .width(Length::Fill)
        .style(container::transparent)
}

pub fn pill_badge<'a, M: 'a>(tokens: &'a StyleTokens, label: impl Into<String>) -> Element<'a, M> {
    container(
        text(label.into())
            .font(tokens.mono_font_bold())
            .size(tokens.fs(10.0)),
    )
    .padding([1, 6])
    .style(tokens.pill_badge_style())
    .into()
}

/// `.sidebar-stateful-pip` status dot (`loaded` = accent2 filled, `unloaded` = subtle dim filled dot).
pub fn stateful_pip<'a, M: 'a>(
    tokens: &'a StyleTokens,
    loaded: bool,
    nav_selected: bool,
) -> Element<'a, M> {
    let mut fill = if loaded {
        tokens.accent2(1.0)
    } else {
        tokens.fg_alpha(0.08)
    };
    let mut ring = if loaded {
        tokens.accent(0.95)
    } else {
        tokens.fg_alpha(0.10)
    };
    let mut radius = 999.0;

    let pip_css = tokens.css.resolve_pip(loaded, nav_selected, false);
    if let Some(bg) = pip_css.background_color {
        fill = bg;
    }
    if let Some(bt) = pip_css.border_top {
        ring = bt.color;
    }
    if let Some(r) = pip_css.border_radius {
        radius = (r.top_left * tokens.rounding_scale).max(0.0);
    }

    container(Space::new().width(6).height(6))
        .style(move |_| container::Style {
            background: Some(Background::Color(fill)),
            border: Border {
                color: ring,
                width: 1.0,
                radius: border::Radius::from(radius),
            },
            ..Default::default()
        })
        .into()
}

pub fn sidebar_nav_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    icon: &str,
    title: &str,
    selected: bool,
    stateful: bool,
    loaded: bool,
    badge: Option<&str>,
    compact_horizontal: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    sidebar_nav_btn_with_focus(
        tokens,
        icon,
        title,
        selected,
        false,
        stateful,
        loaded,
        badge,
        compact_horizontal,
        on_press,
    )
}

pub fn sidebar_nav_active_indicator_style(
    tokens: &StyleTokens,
    compact_horizontal: bool,
) -> (GlidingPillStyle, Option<GlidingEdgeBar>) {
    let state = WidgetState {
        selected: true,
        ..WidgetState::default()
    };
    let (idle, _, _) = tokens.secondary_btn_frame_styles(&["sidebar-nav-btn"], state, true);
    let ind_color = if tokens.button_variant == ButtonVariant::Solid {
        scale_color_alpha(tokens.on_accent_fg(), 0.85)
    } else {
        tokens.accent2(0.95)
    };
    let use_indicator = !compact_horizontal || tokens.button_variant != ButtonVariant::Ghost;
    let edge_bar = if use_indicator {
        Some(if compact_horizontal {
            GlidingEdgeBar::bottom(ind_color)
        } else {
            GlidingEdgeBar::left(ind_color)
        })
    } else {
        None
    };
    (GlidingPillStyle::from_frame_style(&idle), edge_bar)
}

#[allow(clippy::too_many_arguments)]
pub fn sidebar_nav_btn_with_focus<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    icon: &str,
    title: &str,
    selected: bool,
    focused: bool,
    stateful: bool,
    loaded: bool,
    badge: Option<&str>,
    compact_horizontal: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    sidebar_nav_btn_inner(
        tokens,
        icon,
        title,
        selected,
        focused,
        stateful,
        loaded,
        badge,
        compact_horizontal,
        on_press,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn sidebar_nav_btn_gliding<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    icon: &str,
    title: &str,
    selected: bool,
    focused: bool,
    stateful: bool,
    loaded: bool,
    badge: Option<&str>,
    compact_horizontal: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    sidebar_nav_btn_inner(
        tokens,
        icon,
        title,
        selected,
        focused,
        stateful,
        loaded,
        badge,
        compact_horizontal,
        on_press,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn sidebar_nav_btn_inner<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    icon: &str,
    title: &str,
    selected: bool,
    focused: bool,
    stateful: bool,
    loaded: bool,
    badge: Option<&str>,
    compact_horizontal: bool,
    on_press: M,
    gliding_managed: bool,
) -> StyledFrame<'a, M> {
    let mut r = row![].spacing(6).align_y(Alignment::Center);

    if compact_horizontal {
        r = r
            .push(icon_text(tokens, icon, 13.0))
            .push(
                text(title.to_string())
                    .font(tokens.ui_font_bold())
                    .size(tokens.fs(13.0)),
            );
    } else {
        r = r.push(
            text(title.to_string())
                .font(tokens.ui_font_bold())
                .size(tokens.fs(14.0))
                .width(Length::Fill),
        );
    }

    if let Some(b) = badge {
        r = r.push(pill_badge(tokens, b));
    }
    if stateful {
        r = r.push(stateful_pip(tokens, loaded, selected));
    }

    let state = WidgetState {
        selected,
        focused,
        ..WidgetState::default()
    };
    let (mut idle, hover, pressed) =
        tokens.secondary_btn_frame_styles(&["sidebar-nav-btn"], state, selected);
    if gliding_managed && selected {
        idle.background = None;
        idle.outer_shadows.clear();
        idle.inset_shadows.clear();
        if !focused {
            idle.borders = PerSideBorders::default();
        }
    }
    if focused {
        idle.borders = PerSideBorders::uniform(1.5, tokens.accent2(0.95));
    }

    let mut btn = StyledFrame::new(r)
        .on_press(on_press)
        .padding(if compact_horizontal { [5, 10] } else { [6, 10] })
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed);

    if !gliding_managed {
        let ind_color = if tokens.button_variant == ButtonVariant::Solid {
            scale_color_alpha(tokens.on_accent_fg(), 0.85)
        } else {
            tokens.accent2(0.95)
        };
        let use_indicator = !compact_horizontal || tokens.button_variant != ButtonVariant::Ghost;
        let indicator = if compact_horizontal {
            ActiveIndicator::bottom_pill(ind_color, selected)
        } else {
            ActiveIndicator::left_pill(ind_color, selected)
        };
        if use_indicator {
            btn = btn.active_indicator(indicator);
        }
    }

    if compact_horizontal {
        btn
    } else {
        btn.width(Length::Fill)
    }
}

fn child_text_input_focused(tree: &Tree) -> bool {
    type Para = <iced::Renderer as iced::advanced::text::Renderer>::Paragraph;
    if tree.tag == tree::Tag::of::<text_input::State<Para>>() {
        if tree
            .state
            .downcast_ref::<text_input::State<Para>>()
            .is_focused()
        {
            return true;
        }
    }
    tree.children.iter().any(child_text_input_focused)
}

#[derive(Clone, Copy, Debug)]
struct FocusAnimState {
    focus: MotionValue,
}

impl Default for FocusAnimState {
    fn default() -> Self {
        Self {
            focus: MotionValue::new(0.0, Duration::from_millis(110)),
        }
    }
}

/// `text_input` wrapper with smooth `110ms` cubic ease-out focus ring animation at `0 Hz` idle.
pub struct FocusInput<'a, Message> {
    inner: text_input::TextInput<'a, Message>,
    focus_t: Arc<AtomicU32>,
    glow_color: Color,
    radius: f32,
}

impl<'a, Message: Clone + 'a> FocusInput<'a, Message> {
    pub fn id(mut self, id: impl Into<WidgetId>) -> Self {
        self.inner = self.inner.id(id);
        self
    }

    pub fn on_submit(mut self, message: Message) -> Self {
        self.inner = self.inner.on_submit(message);
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.inner = self.inner.width(width);
        self
    }

    pub fn secure(mut self, is_secure: bool) -> Self {
        self.inner = self.inner.secure(is_secure);
        self
    }

    pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
        self.inner = self.inner.padding(padding);
        self
    }

    pub fn size(mut self, size: impl Into<Pixels>) -> Self {
        self.inner = self.inner.size(size);
        self
    }

    pub fn font(mut self, font: Font) -> Self {
        self.inner = self.inner.font(font);
        self
    }

    pub fn align_x(mut self, alignment: impl Into<iced::alignment::Horizontal>) -> Self {
        self.inner = self.inner.align_x(alignment);
        self
    }
}

impl<'a, Message: Clone + 'a> Widget<Message, iced::Theme, iced::Renderer>
    for FocusInput<'a, Message>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<FocusAnimState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(FocusAnimState::default())
    }

    fn children(&self) -> Vec<Tree> {
        let inner_w: &dyn Widget<Message, iced::Theme, iced::Renderer> = &self.inner;
        vec![Tree::new(inner_w)]
    }

    fn diff(&self, tree: &mut Tree) {
        let inner_w: &dyn Widget<Message, iced::Theme, iced::Renderer> = &self.inner;
        tree.diff_children(&[inner_w]);
    }

    fn size(&self) -> Size<Length> {
        Widget::<Message, iced::Theme, iced::Renderer>::size(&self.inner)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &iced_layout::Limits,
    ) -> iced_layout::Node {
        Widget::<Message, iced::Theme, iced::Renderer>::layout(
            &mut self.inner,
            &mut tree.children[0],
            renderer,
            limits,
        )
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: iced_layout::Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        Widget::<Message, iced::Theme, iced::Renderer>::operate(
            &mut self.inner,
            &mut tree.children[0],
            layout,
            renderer,
            operation,
        );
        let focused = child_text_input_focused(&tree.children[0]);
        let st = tree.state.downcast_mut::<FocusAnimState>();
        let _ = st.focus.set_target(if focused { 1.0 } else { 0.0 });
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        Widget::<Message, iced::Theme, iced::Renderer>::update(
            &mut self.inner,
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );

        let focused = child_text_input_focused(&tree.children[0]);
        let st = tree.state.downcast_mut::<FocusAnimState>();
        let mut redraw = st.focus.needs_initial_redraw();
        if st.focus.set_target(if focused { 1.0 } else { 0.0 }) {
            redraw = true;
        }
        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            if st.focus.advance(*now) {
                redraw = true;
            }
        }
        if redraw {
            shell.request_redraw();
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        Widget::<Message, iced::Theme, iced::Renderer>::mouse_interaction(
            &self.inner,
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        renderer_style: &renderer::Style,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        let st = *tree.state.downcast_ref::<FocusAnimState>();
        let t = clamp_alpha(st.focus.value());
        self.focus_t.store(t.to_bits(), Ordering::Relaxed);

        if t > 0.01 {
            let glow_col = scale_color_alpha(self.glow_color, 0.16 * t * current_popup_opacity());
            if glow_col.a > 0.002 {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: layout.bounds(),
                        border: Border {
                            radius: border::Radius::from(self.radius),
                            ..Border::default()
                        },
                        shadow: Shadow {
                            color: glow_col,
                            offset: Vector::ZERO,
                            blur_radius: 6.0 * t,
                        },
                        snap: true,
                    },
                    Background::Color(Color::TRANSPARENT),
                );
            }
        }

        Widget::<Message, iced::Theme, iced::Renderer>::draw(
            &self.inner,
            &tree.children[0],
            renderer,
            theme,
            renderer_style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: iced_layout::Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        Widget::<Message, iced::Theme, iced::Renderer>::overlay(
            &mut self.inner,
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, Message: Clone + 'a> From<FocusInput<'a, Message>> for Element<'a, Message> {
    fn from(f: FocusInput<'a, Message>) -> Self {
        Element::new(f)
    }
}

pub fn themed_input<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    placeholder: &str,
    value: &str,
    on_input: impl Fn(String) -> M + 'a,
) -> FocusInput<'a, M> {
    let focus_t = Arc::new(AtomicU32::new(0));
    let inner = text_input(placeholder, value)
        .on_input(on_input)
        .padding([7, 10])
        .size(tokens.fs(13.0))
        .style(tokens.animated_input_style(Arc::clone(&focus_t)));
    FocusInput {
        inner,
        focus_t,
        glow_color: tokens.accent(1.0),
        radius: (7.0 * tokens.rounding_scale).max(0.0),
    }
}

#[derive(Clone, Copy, Debug)]
struct FocusWellState {
    hovered: bool,
    focus: MotionValue,
}

impl Default for FocusWellState {
    fn default() -> Self {
        Self {
            hovered: false,
            focus: MotionValue::new(0.0, Duration::from_millis(110)),
        }
    }
}

struct FocusWell<'a, Message> {
    content: Element<'a, Message>,
    bg_idle: Color,
    bg_focus: Color,
    border_idle: Color,
    border_hover: Color,
    border_focus: Color,
    glow_color: Color,
    radius: f32,
    inset_top_alpha: f32,
    padding: Padding,
}

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer> for FocusWell<'a, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<FocusWellState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(FocusWellState::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &iced_layout::Limits,
    ) -> iced_layout::Node {
        iced_layout::positioned(
            limits,
            Length::Fill,
            Length::Shrink,
            self.padding,
            |inner_limits| {
                self.content
                    .as_widget_mut()
                    .layout(&mut tree.children[0], renderer, &inner_limits.loose())
            },
            |content, size| content.align(Alignment::Start, Alignment::Center, size),
        )
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: iced_layout::Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        if let Some(cl) = layout.children().next() {
            self.content
                .as_widget_mut()
                .operate(&mut tree.children[0], cl, renderer, operation);
        }
        let focused = child_text_input_focused(&tree.children[0]);
        let st = tree.state.downcast_mut::<FocusWellState>();
        let _ = st.focus.set_target(if focused { 1.0 } else { 0.0 });
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        if let Some(cl) = layout.children().next() {
            self.content.as_widget_mut().update(
                &mut tree.children[0],
                event,
                cl,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }

        let focused = child_text_input_focused(&tree.children[0]);
        let over = cursor.is_over(layout.bounds());
        let st = tree.state.downcast_mut::<FocusWellState>();
        let mut redraw = st.focus.needs_initial_redraw();
        if st.hovered != over {
            st.hovered = over;
            redraw = true;
        }
        if st.focus.set_target(if focused { 1.0 } else { 0.0 }) {
            redraw = true;
        }
        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            if st.focus.advance(*now) {
                redraw = true;
            }
        }
        if redraw {
            shell.request_redraw();
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        layout
            .children()
            .next()
            .map(|cl| {
                self.content.as_widget().mouse_interaction(
                    &tree.children[0],
                    cl,
                    cursor,
                    viewport,
                    renderer,
                )
            })
            .unwrap_or_default()
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        renderer_style: &renderer::Style,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        let bounds = layout.bounds();
        let st = *tree.state.downcast_ref::<FocusWellState>();
        let t = clamp_alpha(st.focus.value());
        let pop_op = current_popup_opacity();

        let bg = scale_color_alpha(lerp_color(self.bg_idle, self.bg_focus, t), pop_op);
        let rest_border = if st.hovered {
            self.border_hover
        } else {
            self.border_idle
        };
        let border_col = scale_color_alpha(lerp_color(rest_border, self.border_focus, t), pop_op);
        let glow_col = scale_color_alpha(self.glow_color, 0.16 * t * pop_op);

        renderer.fill_quad(
            renderer::Quad {
                bounds,
                border: Border {
                    color: border_col,
                    width: 1.0 + 0.35 * t,
                    radius: border::Radius::from(self.radius),
                },
                shadow: if glow_col.a > 0.002 {
                    Shadow {
                        color: glow_col,
                        offset: Vector::ZERO,
                        blur_radius: 6.0 * t,
                    }
                } else {
                    Shadow::default()
                },
                snap: true,
            },
            Background::Color(bg),
        );

        // Subtle 1px top inner recess shadow
        let inset_a = self.inset_top_alpha * pop_op;
        if inset_a > 0.002 && bounds.width > 4.0 && bounds.height > 4.0 {
            let trim = (self.radius * 0.45).min(bounds.width * 0.25);
            let sw = (bounds.width - trim * 2.0 - 2.0).max(0.0);
            if sw > 0.0 {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: Rectangle {
                            x: bounds.x + 1.0 + trim,
                            y: bounds.y + 1.0,
                            width: sw,
                            height: 1.0,
                        },
                        border: Border::default(),
                        shadow: Shadow::default(),
                        snap: true,
                    },
                    Background::Color(Color::from_rgba(0.0, 0.0, 0.0, inset_a)),
                );
            }
        }

        if let Some(cl) = layout.children().next() {
            let child_style = renderer::Style {
                text_color: scale_color_alpha(renderer_style.text_color, pop_op),
            };
            self.content.as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                &child_style,
                cl,
                cursor,
                viewport,
            );
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: iced_layout::Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        let cl = layout.children().next()?;
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            cl,
            renderer,
            viewport,
            translation,
        )
    }
}

pub fn search_bar<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    placeholder: &str,
    value: &str,
    id: Option<&'static str>,
    on_input: impl Fn(String) -> M + 'a,
    on_submit: Option<M>,
) -> Element<'a, M> {
    let mut input = text_input(placeholder, value)
        .on_input(on_input)
        .padding([2, 0])
        .size(tokens.fs(14.0))
        .style(tokens.search_input_style());
    if let Some(wid) = id {
        input = input.id(WidgetId::new(wid));
    }
    if let Some(sub) = on_submit {
        input = input.on_submit(sub);
    }

    let r = (10.0 * tokens.rounding_scale).max(0.0);
    let content = row![
        icon_text(tokens, "󰍉", 13.0).color(tokens.fg_muted()),
        input,
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let border_idle = if tokens.style_key.eq_ignore_ascii_case("tonal") {
        tokens.recessed_well_edge()
    } else {
        tokens.accent_tint(0.32)
    };
    let border_hover = if tokens.style_key.eq_ignore_ascii_case("tonal") {
        tokens.fg_tint(0.18)
    } else {
        tokens.accent_tint(0.50)
    };

    Element::new(FocusWell {
        content: content.into(),
        bg_idle: tokens.recessed_well_bg(0.84),
        bg_focus: tokens.recessed_well_bg(0.94),
        border_idle,
        border_hover,
        border_focus: tokens.accent(0.75),
        glow_color: tokens.accent(1.0),
        radius: r,
        inset_top_alpha: if tokens.is_light_theme() { 0.08 } else { 0.22 },
        padding: Padding::from([6, 12]),
    })
}

#[derive(Clone, Copy, Debug)]
struct SliderMotionState {
    hovered: bool,
    dragging: bool,
    hover_t: MotionValue,
    drag_t: MotionValue,
}

impl Default for SliderMotionState {
    fn default() -> Self {
        Self {
            hovered: false,
            dragging: false,
            hover_t: MotionValue::new(0.0, Duration::from_millis(100)),
            drag_t: MotionValue::new(0.0, Duration::from_millis(90)),
        }
    }
}

/// Smoothly animated slider wrapper (`f32` or `f64`) adding hover/drag thumb scaling and soft ring highlight
/// at strict `0 Hz` idle once settled.
pub struct SliderMotionWrapper<'a, Message> {
    inner: Element<'a, Message>,
    motion_bits: Arc<AtomicU64>,
    norm_value: f32,
    ring_color: Color,
    width: Length,
}

impl<'a, Message: 'a> SliderMotionWrapper<'a, Message> {
    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = width.into();
        self
    }
}

/// Builder matching `iced::widget::slider` for `f32` ranges with animated thumb hover/drag halo.
pub struct ThemedSliderF32<'a, Message> {
    tokens: &'a StyleTokens,
    range: std::ops::RangeInclusive<f32>,
    value: f32,
    on_change: Box<dyn Fn(f32) -> Message + 'a>,
    step: Option<f32>,
    on_release: Option<Message>,
    width: Length,
}

impl<'a, Message: Clone + 'a> ThemedSliderF32<'a, Message> {
    pub fn step(mut self, step: f32) -> Self {
        self.step = Some(step);
        self
    }

    pub fn on_release(mut self, msg: Message) -> Self {
        self.on_release = Some(msg);
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = width.into();
        self
    }
}

impl<'a, Message: Clone + 'a> From<ThemedSliderF32<'a, Message>> for Element<'a, Message> {
    fn from(s: ThemedSliderF32<'a, Message>) -> Self {
        let motion_bits = Arc::new(AtomicU64::new(0));
        let (start, end) = (*s.range.start(), *s.range.end());
        let norm = if end > start {
            ((s.value - start) / (end - start)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let mut sl = slider(s.range, s.value, s.on_change)
            .style(s.tokens.animated_slider_style(Arc::clone(&motion_bits)))
            .width(s.width);
        if let Some(step) = s.step {
            sl = sl.step(step);
        }
        if let Some(rel) = s.on_release {
            sl = sl.on_release(rel);
        }
        Element::new(SliderMotionWrapper {
            inner: sl.into(),
            motion_bits,
            norm_value: norm,
            ring_color: s.tokens.accent2(1.0),
            width: s.width,
        })
    }
}

/// Builder matching `iced::widget::slider` for `f64` ranges with animated thumb hover/drag halo.
pub struct ThemedSliderF64<'a, Message> {
    tokens: &'a StyleTokens,
    range: std::ops::RangeInclusive<f64>,
    value: f64,
    on_change: Box<dyn Fn(f64) -> Message + 'a>,
    step: Option<f64>,
    on_release: Option<Message>,
    width: Length,
}

impl<'a, Message: Clone + 'a> ThemedSliderF64<'a, Message> {
    pub fn step(mut self, step: f64) -> Self {
        self.step = Some(step);
        self
    }

    pub fn on_release(mut self, msg: Message) -> Self {
        self.on_release = Some(msg);
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = width.into();
        self
    }
}

impl<'a, Message: Clone + 'a> From<ThemedSliderF64<'a, Message>> for Element<'a, Message> {
    fn from(s: ThemedSliderF64<'a, Message>) -> Self {
        let motion_bits = Arc::new(AtomicU64::new(0));
        let (start, end) = (*s.range.start(), *s.range.end());
        let norm = if end > start {
            ((s.value - start) / (end - start)).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let mut sl = slider(s.range, s.value, s.on_change)
            .style(s.tokens.animated_slider_style(Arc::clone(&motion_bits)))
            .width(s.width);
        if let Some(step) = s.step {
            sl = sl.step(step);
        }
        if let Some(rel) = s.on_release {
            sl = sl.on_release(rel);
        }
        Element::new(SliderMotionWrapper {
            inner: sl.into(),
            motion_bits,
            norm_value: norm,
            ring_color: s.tokens.accent2(1.0),
            width: s.width,
        })
    }
}

pub fn themed_slider<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    range: std::ops::RangeInclusive<f32>,
    value: f32,
    on_change: impl Fn(f32) -> M + 'a,
) -> ThemedSliderF32<'a, M> {
    ThemedSliderF32 {
        tokens,
        range,
        value,
        on_change: Box::new(on_change),
        step: None,
        on_release: None,
        width: Length::Fill,
    }
}

pub fn themed_slider_f64<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    range: std::ops::RangeInclusive<f64>,
    value: f64,
    on_change: impl Fn(f64) -> M + 'a,
) -> ThemedSliderF64<'a, M> {
    ThemedSliderF64 {
        tokens,
        range,
        value,
        on_change: Box::new(on_change),
        step: None,
        on_release: None,
        width: Length::Fill,
    }
}

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer>
    for SliderMotionWrapper<'a, Message>
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<SliderMotionState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(SliderMotionState::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.inner)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.inner));
    }

    fn size(&self) -> Size<Length> {
        Size::new(self.width, Length::Shrink)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &iced_layout::Limits,
    ) -> iced_layout::Node {
        self.inner
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: iced_layout::Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        self.inner
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        self.inner.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );

        let st = tree.state.downcast_mut::<SliderMotionState>();
        let over = cursor.is_over(layout.bounds());
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
            | Event::Touch(touch::Event::FingerPressed { .. }) => {
                if over {
                    st.dragging = true;
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
            | Event::Touch(touch::Event::FingerLifted { .. } | touch::Event::FingerLost { .. }) => {
                st.dragging = false;
            }
            _ => {}
        }
        st.hovered = over;

        let mut redraw = st.hover_t.needs_initial_redraw() || st.drag_t.needs_initial_redraw();
        if st.hover_t.set_target(if st.hovered || st.dragging { 1.0 } else { 0.0 }) {
            redraw = true;
        }
        if st.drag_t.set_target(if st.dragging { 1.0 } else { 0.0 }) {
            redraw = true;
        }
        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            if st.hover_t.advance(*now) || st.drag_t.advance(*now) {
                redraw = true;
            }
        }
        if redraw {
            shell.request_redraw();
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.inner.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        renderer_style: &renderer::Style,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        let st = *tree.state.downcast_ref::<SliderMotionState>();
        let hover_t = clamp_alpha(st.hover_t.value());
        let drag_t = clamp_alpha(st.drag_t.value());
        let packed = (hover_t.to_bits() as u64) | ((drag_t.to_bits() as u64) << 32);
        self.motion_bits.store(packed, Ordering::Relaxed);

        let halo_t = (hover_t * 0.60 + drag_t * 0.40).clamp(0.0, 1.0);
        if halo_t > 0.01 {
            let bounds = layout.bounds();
            let handle_r = 6.0 + 1.4 * hover_t + 1.0 * drag_t;
            let handle_w = handle_r * 2.0;
            let cx = bounds.x + (bounds.width - handle_w).max(0.0) * self.norm_value + handle_r;
            let cy = bounds.y + bounds.height * 0.5;
            let halo_r = handle_r + 3.5 + 1.5 * drag_t;
            let halo_a = (0.14 * hover_t + 0.14 * drag_t) * current_popup_opacity();
            if halo_a > 0.002 {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: Rectangle {
                            x: cx - halo_r,
                            y: cy - halo_r,
                            width: halo_r * 2.0,
                            height: halo_r * 2.0,
                        },
                        border: Border {
                            color: scale_color_alpha(self.ring_color, halo_a * 1.4),
                            width: 1.0,
                            radius: border::Radius::from(999.0),
                        },
                        shadow: Shadow::default(),
                        snap: false,
                    },
                    Background::Color(scale_color_alpha(self.ring_color, halo_a)),
                );
            }
        }

        self.inner.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            renderer_style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: iced_layout::Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        self.inner.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

/// Positions a child element at arbitrary `(x, y)` stage coordinates (including
/// negative offscreen offsets during drawer slide-in / slide-out animations).
pub struct SlideOffset<'a, Message> {
    x: f32,
    y: f32,
    opacity: f32,
    child_width: Option<f32>,
    content: Element<'a, Message>,
}

impl<'a, Message: 'a> SlideOffset<'a, Message> {
    pub fn new(x: f32, y: f32, content: impl Into<Element<'a, Message>>) -> Self {
        Self {
            x,
            y,
            opacity: 1.0,
            child_width: None,
            content: content.into(),
        }
    }

    pub fn child_width(mut self, width: f32) -> Self {
        self.child_width = Some(width.max(1.0));
        self
    }

    pub fn opacity(mut self, opacity: f32) -> Self {
        self.opacity = clamp_alpha(opacity);
        self
    }
}

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer> for SlideOffset<'a, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::stateless()
    }

    fn state(&self) -> tree::State {
        tree::State::None
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &iced_layout::Limits,
    ) -> iced_layout::Node {
        let max_size = limits.max();
        let child_max = Size::new(
            self.child_width
                .map(|cw| cw.max(max_size.width))
                .unwrap_or(max_size.width),
            max_size.height,
        );
        let child_limits = iced_layout::Limits::new(Size::ZERO, child_max);
        let child_node = self
            .content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, &child_limits)
            .move_to(Point::new(self.x, self.y));
        iced_layout::Node::with_children(max_size, vec![child_node])
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: iced_layout::Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        if let Some(child_layout) = layout.children().next() {
            self.content.as_widget_mut().operate(
                &mut tree.children[0],
                child_layout,
                renderer,
                operation,
            );
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        if let Some(child_layout) = layout.children().next() {
            self.content.as_widget_mut().update(
                &mut tree.children[0],
                event,
                child_layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        layout
            .children()
            .next()
            .map(|child_layout| {
                self.content.as_widget().mouse_interaction(
                    &tree.children[0],
                    child_layout,
                    cursor,
                    viewport,
                    renderer,
                )
            })
            .unwrap_or_default()
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        renderer_style: &renderer::Style,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        if let Some(child_layout) = layout.children().next() {
            if child_layout.bounds().intersection(viewport).is_none() {
                return;
            }
            let op = clamp_alpha(self.opacity);
            if op <= 0.001 {
                return;
            }
            if op < 0.999 {
                let child_style = renderer::Style {
                    text_color: scale_color_alpha(renderer_style.text_color, op),
                };
                with_popup_opacity(op, || {
                    self.content.as_widget().draw(
                        &tree.children[0],
                        renderer,
                        theme,
                        &child_style,
                        child_layout,
                        cursor,
                        viewport,
                    );
                });
            } else {
                self.content.as_widget().draw(
                    &tree.children[0],
                    renderer,
                    theme,
                    renderer_style,
                    child_layout,
                    cursor,
                    viewport,
                );
            }
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: iced_layout::Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        let child_layout = layout.children().next()?;
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            child_layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, Message: 'a> From<SlideOffset<'a, Message>> for Element<'a, Message> {
    fn from(s: SlideOffset<'a, Message>) -> Self {
        Element::new(s)
    }
}

/// GTK `.trigger-btn` parity widget: tucked semicircular edge handle with zero text,
/// clipped at the screen/panel edge so the semicircular 1px accent border wraps cleanly.
pub struct TriggerHandle<M> {
    width: f32,
    height: f32,
    dock_edge: Option<DockEdge>,
    protrude: f32,
    hovered: bool,
    hover_progress: f32,
    fill_rest: Color,
    fill_hot: Color,
    border_col: Color,
    on_press: M,
    on_hover_change: Option<Box<dyn Fn(bool) -> M>>,
}

impl<M: Clone> TriggerHandle<M> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tokens: &StyleTokens,
        width: f32,
        height: f32,
        dock_edge: Option<DockEdge>,
        protrude: f32,
        hovered: bool,
        hover_progress: f32,
        on_press: M,
    ) -> Self {
        Self {
            width,
            height,
            dock_edge,
            protrude,
            hovered,
            hover_progress: hover_progress.clamp(0.0, 1.0),
            fill_rest: tokens.bg_pill(1.0),
            fill_hot: tokens.accent(1.0),
            border_col: tokens.accent(1.0),
            on_press,
            on_hover_change: None,
        }
    }

    pub fn on_hover_change(mut self, cb: impl Fn(bool) -> M + 'static) -> Self {
        self.on_hover_change = Some(Box::new(cb));
        self
    }
}

#[derive(Default)]
struct TriggerHandleState {
    last_hovered: bool,
}

impl<M: Clone> Widget<M, iced::Theme, iced::Renderer> for TriggerHandle<M> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<TriggerHandleState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(TriggerHandleState {
            last_hovered: self.hovered,
        })
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(self.width), Length::Fixed(self.height))
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &iced_layout::Limits,
    ) -> iced_layout::Node {
        iced_layout::Node::new(limits.resolve(
            Length::Fixed(self.width),
            Length::Fixed(self.height),
            Size::new(self.width, self.height),
        ))
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<TriggerHandleState>();
        let over = cursor.is_over(layout.bounds());
        if over != state.last_hovered {
            state.last_hovered = over;
            if let Some(ref cb) = self.on_hover_change {
                shell.publish(cb(over));
            }
            shell.request_redraw();
        }

        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
            | Event::Touch(touch::Event::FingerPressed { .. }) => {
                if over {
                    shell.publish(self.on_press.clone());
                    shell.capture_event();
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        _tree: &Tree,
        layout: iced_layout::Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if cursor.is_over(layout.bounds()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: iced_layout::Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        let bounds = layout.bounds();
        let t = self.hover_progress;
        let bg = Color {
            r: self.fill_rest.r + (self.fill_hot.r - self.fill_rest.r) * t,
            g: self.fill_rest.g + (self.fill_hot.g - self.fill_rest.g) * t,
            b: self.fill_rest.b + (self.fill_hot.b - self.fill_rest.b) * t,
            a: self.fill_rest.a + (self.fill_hot.a - self.fill_rest.a) * t,
        };
        let (tab_bounds, radius) = match self.dock_edge {
            Some(DockEdge::Left) => {
                let d = bounds.height.max(8.0);
                (
                    Rectangle {
                        x: bounds.x + self.protrude - d,
                        y: bounds.y,
                        width: d,
                        height: d,
                    },
                    d * 0.5,
                )
            }
            Some(DockEdge::Right) => {
                let d = bounds.height.max(8.0);
                (
                    Rectangle {
                        x: bounds.x + bounds.width - self.protrude,
                        y: bounds.y,
                        width: d,
                        height: d,
                    },
                    d * 0.5,
                )
            }
            Some(DockEdge::Top) => {
                let d = bounds.width.max(8.0);
                (
                    Rectangle {
                        x: bounds.x,
                        y: bounds.y + self.protrude - d,
                        width: d,
                        height: d,
                    },
                    d * 0.5,
                )
            }
            Some(DockEdge::Bottom) => {
                let d = bounds.width.max(8.0);
                (
                    Rectangle {
                        x: bounds.x,
                        y: bounds.y + bounds.height - self.protrude,
                        width: d,
                        height: d,
                    },
                    d * 0.5,
                )
            }
            None => (bounds, bounds.width.min(bounds.height) * 0.5),
        };
        let border_col = self.border_col;
        renderer.with_layer(bounds, |renderer| {
            renderer.fill_quad(
                renderer::Quad {
                    bounds: tab_bounds,
                    border: Border {
                        color: border_col,
                        width: 1.0,
                        radius: border::Radius::from(radius),
                    },
                    shadow: Shadow::default(),
                    snap: true,
                },
                Background::Color(bg),
            );
        });
    }
}

impl<'a, M: Clone + 'a> From<TriggerHandle<M>> for Element<'a, M> {
    fn from(h: TriggerHandle<M>) -> Self {
        Element::new(h)
    }
}
