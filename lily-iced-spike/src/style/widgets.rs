#![allow(dead_code)]

//! Shared styled-widget builders matching lily-dashboard's CSS classes:
//! `.dash-box`, `.layout-block`, `.plan-detail-pane`, `.sys-card`, `.fav-item-btn`,
//! `.primary-btn`, `.plan-fmt-btn`, `.plan-close-btn`, `.plan-delete-menu-btn`,
//! `.sidebar-nav-btn`, `.sidebar-stateful-pip`, `.power-btn`, `.ws-pill-btn`,
//! `.top-tool-btn`, `.floating-surface`, etc.
//!
//! All helpers use monochrome Nerd Font glyphs or plain Unicode/ASCII only (zero color emojis).

use iced::advanced::layout as iced_layout;
use iced::advanced::mouse;
use iced::advanced::overlay;
use iced::advanced::renderer;
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::widget::Operation;
use iced::advanced::{Clipboard, Shell, Widget};
use iced::touch;
use iced::widget::{container, row, scrollable, text, text_input, Id as WidgetId, Space};
use iced::{
    border, Alignment, Background, Border, Color, Element, Event, Font, Length, Point, Rectangle,
    Shadow, Size, Vector,
};

use crate::core::layout::DockEdge;
use super::css::WidgetState;
use super::frame::{PerSideBorders, StyledFrame};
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
        idle.text_color = Some(tokens.fg_main());
    } else {
        idle.borders = PerSideBorders::uniform(1.0, tokens.accent(0.55));
        idle.text_color = Some(tokens.accent2(0.95));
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
        .width(3)
        .scroller_width(2)
        .margin(1)
}

pub fn themed_scrollable<'a, M: 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
) -> scrollable::Scrollable<'a, M> {
    scrollable(content)
        .direction(scrollable::Direction::Vertical(thin_scrollbar()))
        .style(tokens.scrollable_style())
}

pub fn themed_scrollable_end<'a, M: 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
) -> scrollable::Scrollable<'a, M> {
    scrollable(content)
        .direction(scrollable::Direction::Vertical(
            thin_scrollbar().anchor(scrollable::Anchor::End),
        ))
        .style(tokens.scrollable_style())
}

pub fn section_header<'a, M: 'a>(tokens: &'a StyleTokens, label: &str) -> Element<'a, M> {
    text(label.to_ascii_uppercase())
        .font(tokens.mono_font_bold())
        .size(tokens.fs(12.0))
        .color(tokens.accent2(0.95))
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
        .color(tokens.fg_muted())
        .into()
}

pub fn fav_item_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    content: impl Into<Element<'a, M>>,
    pinned: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    let state = WidgetState {
        pinned,
        selected: pinned,
        active: pinned,
        ..WidgetState::default()
    };
    let (idle, hover, pressed) =
        tokens.secondary_btn_frame_styles(&["fav-item-btn"], state, pinned);
    StyledFrame::new(content)
        .on_press(on_press)
        .padding([7, 10])
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed)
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

pub fn ws_pill_btn<'a, M: Clone + 'a>(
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
        tokens.secondary_btn_frame_styles(&["ws-pill-btn"], state, active);
    StyledFrame::new(content)
        .on_press(on_press)
        .padding([2, 9])
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed)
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
    let state = WidgetState {
        active,
        ..WidgetState::default()
    };
    let (idle, hover, pressed) =
        tokens.secondary_btn_frame_styles(&["plan-fmt-btn"], state, active);
    StyledFrame::new(content)
        .on_press(on_press)
        .padding([6, 11])
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed)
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

pub fn sidebar_folder_btn<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    label: impl Into<String>,
    has_active: bool,
    on_press: M,
) -> StyledFrame<'a, M> {
    let state = WidgetState {
        selected: has_active,
        active: has_active,
        ..WidgetState::default()
    };
    let (idle, hover, pressed) =
        tokens.secondary_btn_frame_styles(&["sidebar-folder-btn"], state, has_active);
    StyledFrame::new(
        text(label.into())
            .font(tokens.ui_font_bold())
            .size(tokens.fs(13.0)),
    )
    .on_press(on_press)
    .padding([5, 8])
    .width(Length::Fill)
    .style(idle)
    .hover_style(hover)
    .pressed_style(pressed)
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
        .color(tokens.accent2(1.0))
        .into()
}

pub fn kbd_pill<'a, M: 'a>(tokens: &'a StyleTokens, label: impl Into<String>) -> Element<'a, M> {
    let bg = tokens.fg_alpha(0.08);
    let fg = tokens.accent2(1.0);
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
        idle.background = Some(Background::Color(tokens.accent(0.24)));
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
    if focused {
        idle.borders = PerSideBorders::uniform(1.5, tokens.accent2(0.95));
    }

    let btn = StyledFrame::new(r)
        .on_press(on_press)
        .padding(if compact_horizontal { [5, 10] } else { [6, 10] })
        .style(idle)
        .hover_style(hover)
        .pressed_style(pressed);

    if compact_horizontal {
        btn
    } else {
        btn.width(Length::Fill)
    }
}

pub fn themed_input<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    placeholder: &str,
    value: &str,
    on_input: impl Fn(String) -> M + 'a,
) -> text_input::TextInput<'a, M> {
    text_input(placeholder, value)
        .on_input(on_input)
        .padding([7, 10])
        .size(tokens.fs(13.0))
        .style(tokens.input_style())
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

    let bg = tokens.bg_contrast(0.65);
    let r = (10.0 * tokens.rounding_scale).max(0.0);
    let content = row![
        icon_text(tokens, "󰍉", 13.0).color(tokens.fg_muted()),
        input,
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    container(content)
        .padding([6, 12])
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(bg)),
            border: Border {
                color: Color::TRANSPARENT,
                width: 1.0,
                radius: border::Radius::from(r),
            },
            ..Default::default()
        })
        .into()
}

/// Positions a child element at arbitrary `(x, y)` stage coordinates (including
/// negative offscreen offsets during drawer slide-in / slide-out animations).
pub struct SlideOffset<'a, Message> {
    x: f32,
    y: f32,
    child_width: Option<f32>,
    content: Element<'a, Message>,
}

impl<'a, Message: 'a> SlideOffset<'a, Message> {
    pub fn new(x: f32, y: f32, content: impl Into<Element<'a, Message>>) -> Self {
        Self {
            x,
            y,
            child_width: None,
            content: content.into(),
        }
    }

    pub fn child_width(mut self, width: f32) -> Self {
        self.child_width = Some(width.max(1.0));
        self
    }
}

impl<'a, Message: 'a> Widget<Message, iced::Theme, iced::Renderer> for SlideOffset<'a, Message> {
    fn tag(&self) -> tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> tree::State {
        self.content.as_widget().state()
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
