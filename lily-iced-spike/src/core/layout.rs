#![allow(dead_code)]
//! Plain-English `.layout` parser, constraint solver, built-in presets, and live reloader.
//!
//! Style packages (`~/.config/lily-dashboard/styles/<stylename>/`) may include an optional
//! `<stylename>.layout` file using `[Block]` headers and `Key: value` lines (no semicolons).
//! On parse/validation failure or missing critical slots (`Main panel`, `Tab list`), this module
//! logs the error and falls back cleanly to the built-in Classic Sidebar layout.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutOrientation {
    Horizontal,
    Vertical,
}
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::sync::{Mutex, OnceLock};

use crate::core::config::{self, AppConfig};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SlotId {
    Trigger,
    TabList,
    MainPanel,
    DetailPane,
    Workspaces,
    Tray,
    Weather,
    PowerRow,
    ReloadButton,
}

impl SlotId {
    pub const ALL: &'static [SlotId] = &[
        SlotId::Trigger,
        SlotId::TabList,
        SlotId::MainPanel,
        SlotId::DetailPane,
        SlotId::Workspaces,
        SlotId::Tray,
        SlotId::Weather,
        SlotId::PowerRow,
        SlotId::ReloadButton,
    ];

    pub fn display_name(self) -> &'static str {
        match self {
            SlotId::Trigger => "Trigger",
            SlotId::TabList => "Tab list",
            SlotId::MainPanel => "Main panel",
            SlotId::DetailPane => "Detail pane",
            SlotId::Workspaces => "Workspaces",
            SlotId::Tray => "Tray",
            SlotId::Weather => "Weather",
            SlotId::PowerRow => "Power row",
            SlotId::ReloadButton => "Reload button",
        }
    }

    pub fn css_class(self) -> &'static str {
        match self {
            SlotId::Trigger => "slot-trigger",
            SlotId::TabList => "slot-tab-list",
            SlotId::MainPanel => "slot-main-panel",
            SlotId::DetailPane => "slot-detail-pane",
            SlotId::Workspaces => "slot-workspaces",
            SlotId::Tray => "slot-tray",
            SlotId::Weather => "slot-weather",
            SlotId::PowerRow => "slot-power-row",
            SlotId::ReloadButton => "slot-reload",
        }
    }

    pub fn from_name(raw: &str) -> Option<Self> {
        let norm: String = raw
            .trim()
            .to_ascii_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        match norm.as_str() {
            "trigger" | "handle" | "pill" => Some(SlotId::Trigger),
            "tablist" | "tabs" | "tabbar" | "sidebar" | "nav" | "navigation" => {
                Some(SlotId::TabList)
            }
            "mainpanel" | "main" | "panel" | "content" | "stack" => Some(SlotId::MainPanel),
            "detailpane" | "detail" | "details" | "inspector" => Some(SlotId::DetailPane),
            "workspaces" | "workspace" | "topbar" => Some(SlotId::Workspaces),
            "tray" | "systemtray" | "status" | "statusstrip" => Some(SlotId::Tray),
            "weather" | "clock" | "weatherclock" => Some(SlotId::Weather),
            "powerrow" | "power" | "session" => Some(SlotId::PowerRow),
            "reloadbutton" | "reload" => Some(SlotId::ReloadButton),
            _ => None,
        }
    }

    fn is_footer_alias(raw: &str) -> bool {
        let norm: String = raw
            .trim()
            .to_ascii_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        norm == "footer"
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Length {
    Px(f64),
    Percent(f64),
    Auto,
    Fill,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HAnchor {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VAnchor {
    Top,
    Center,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockEdge {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelDir {
    Below,
    Above,
    LeftOf,
    RightOf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockAlign {
    Start,
    Center,
    End,
    Stretch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlideDir {
    Left,
    Right,
    Top,
    Bottom,
    Fade,
    None,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TargetRef {
    Slot(SlotId),
    FooterAlias,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Placement {
    Docked {
        edge: DockEdge,
        align: BlockAlign,
        offset: Length,
    },
    Floating {
        h: HAnchor,
        v: VAnchor,
        offset_x: Length,
        offset_y: Length,
    },
    Relative {
        target: TargetRef,
        dir: RelDir,
        align: BlockAlign,
        gap: Length,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlockSpec {
    pub slot: SlotId,
    pub placement: Placement,
    pub width: Length,
    pub height: Length,
    pub gap: Option<Length>,
    pub orientation: Option<LayoutOrientation>,
    pub visible: bool,
    pub always_visible: bool,
    pub slide: Option<SlideDir>,
    pub extra_class: Option<String>,
}

impl BlockSpec {
    fn default_for(slot: SlotId) -> Self {
        let placement = match slot {
            SlotId::Trigger => Placement::Docked {
                edge: DockEdge::Left,
                align: BlockAlign::Center,
                offset: Length::Px(0.0),
            },
            _ => Placement::Floating {
                h: HAnchor::Center,
                v: VAnchor::Center,
                offset_x: Length::Px(0.0),
                offset_y: Length::Px(0.0),
            },
        };
        Self {
            slot,
            placement,
            width: Length::Auto,
            height: Length::Auto,
            gap: None,
            orientation: None,
            visible: true,
            always_visible: false,
            slide: None,
            extra_class: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutSpec {
    pub name: String,
    pub is_classic_sidebar: bool,
    pub default_slide: SlideDir,
    pub blocks: HashMap<SlotId, BlockSpec>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl ResolvedRect {
    pub fn contains(&self, px: f64, py: f64) -> bool {
        px >= self.x as f64
            && px <= (self.x + self.w) as f64
            && py >= self.y as f64
            && py <= (self.y + self.h) as f64
    }

}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedBlock {
    pub slot: SlotId,
    pub rect: ResolvedRect,
    pub orientation: LayoutOrientation,
    pub visible: bool,
    pub always_visible: bool,
    pub slide: SlideDir,
    pub dock_edge: Option<DockEdge>,
    pub extra_class: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedLayout {
    pub is_classic_sidebar: bool,
    pub name: String,
    pub slide: SlideDir,
    pub tab_orientation: LayoutOrientation,
    pub blocks: HashMap<SlotId, ResolvedBlock>,
}

pub const CLASSIC_PRESET_KEY: &str = "classic-sidebar";
pub const TOP_BAR_PRESET_KEY: &str = "top-command-bar";
pub const CENTERED_DOSSIER_PRESET_KEY: &str = "centered-dossier";
pub const FLOATING_HUD_PRESET_KEY: &str = "floating-hud";

pub const BUILTIN_PRESETS: &[(&str, &str, &str)] = &[
    (
        CLASSIC_PRESET_KEY,
        "Classic Sidebar",
        r#"[Layout]
Name: Classic Sidebar
Mode: classic
"#,
    ),
    (
        TOP_BAR_PRESET_KEY,
        "Top Command Bar",
        r#"[Layout]
Name: Top Command Bar
Slide: top

[Trigger]
Position: docked top, center
Size: 120px 10px
Visible: true

[Tab list]
Position: floating, top center, 0px 20px
Orientation: horizontal
Width: 46%
Height: 44px

[Workspaces]
Position: left of Tab list, center
Gap: 12px
Width: 320px
Height: 40px

[Weather]
Position: right of Tab list, center
Gap: 12px
Width: 190px
Height: 40px

[Main panel]
Position: below Tab list, center
Gap: 12px
Width: 580px
Height: 62%

[Detail pane]
Position: right of Main panel, stretch
Gap: 12px
Width: 400px

[Tray]
Position: below Main panel, start
Gap: 10px
Width: 162px
Height: 40px

[Power row]
Position: below Main panel, center
Gap: 10px
Width: 224px
Height: 40px

[Reload button]
Position: below Main panel, end
Gap: 10px
Width: 160px
Height: 40px
"#,
    ),
    (
        CENTERED_DOSSIER_PRESET_KEY,
        "Centered Dossier",
        r#"[Layout]
Name: Centered Dossier
Slide: fade

[Trigger]
Position: docked left, center
Size: 10px 100px
Visible: true

[Main panel]
Position: floating, center
Width: 580px
Height: 62%

[Tab list]
Position: above Main panel, stretch
Gap: 10px
Height: 44px
Orientation: horizontal

[Workspaces]
Position: above Tab list, stretch
Gap: 8px
Height: 40px

[Detail pane]
Position: right of Main panel, stretch
Gap: 12px
Width: 400px

[Weather]
Position: below Main panel, start
Gap: 10px
Width: 162px
Height: 40px

[Power row]
Position: below Main panel, center
Gap: 10px
Width: 224px
Height: 40px

[Reload button]
Position: below Main panel, end
Gap: 10px
Width: 160px
Height: 40px

[Tray]
Position: floating, top right, 20px 18px
Width: 210px
Height: 38px
"#,
    ),
    (
        FLOATING_HUD_PRESET_KEY,
        "Floating HUD",
        r#"[Layout]
Name: Floating HUD
Slide: left

[Trigger]
Position: docked left, center
Size: 10px 100px
Visible: true

[Workspaces]
Position: floating, top left, 24px 18px
Width: 340px
Height: 40px

[Tray]
Position: floating, top right, 24px 18px
Width: 220px
Height: 40px

[Weather]
Position: left of Tray, center
Gap: 10px
Width: 180px
Height: 40px

[Tab list]
Position: floating, left center, 24px 0px
Width: 148px
Height: 58%
Orientation: vertical

[Main panel]
Position: right of Tab list, stretch
Gap: 14px
Width: 470px

[Detail pane]
Position: right of Main panel, stretch
Gap: 14px
Width: 400px

[Power row]
Position: floating, bottom left, 24px 24px
Width: 224px
Height: 42px

[Reload button]
Position: right of Power row, center
Gap: 12px
Width: 160px
Height: 42px
"#,
    ),
];

pub const STARTER_LAYOUT_TEMPLATE: &str = r#"# Lily Dashboard custom layout (.layout)
# Plain-English syntax: [Block] headers and Key: value lines (no semicolons)
# Slots: Trigger, Tab list, Main panel, Detail pane, Workspaces, Tray, Weather, Power row, Reload button
# Units: px, %, auto, fill
# Relative anchors: below/above/left of/right of <Slot>[, start|center|end|stretch]
# Floating anchors: floating, <top|center|bottom> <left|center|right>[, <x> <y>]
# Docked anchors: docked <left|right|top|bottom>[, start|center|end][, <offset>]
# Tip: set Visible: false on [Trigger] for keybind-only use, or Always visible: true on HUD bars.

[Layout]
Name: Custom Floating HUD
Slide: left

[Trigger]
Position: docked left, center
Size: 10px 100px
Visible: true

[Workspaces]
Position: floating, top left, 24px 18px
Width: 340px
Height: 38px

[Tray]
Position: floating, top right, 24px 18px
Width: 220px
Height: 38px

[Weather]
Position: left of Tray, center
Gap: 10px
Width: 180px
Height: 38px

[Tab list]
Position: floating, left center, 24px 0px
Width: 148px
Height: 58%
Orientation: vertical

[Main panel]
Position: right of Tab list, stretch
Gap: 14px
Width: 470px

[Detail pane]
Position: right of Main panel, stretch
Gap: 14px
Width: 400px

[Power row]
Position: floating, bottom left, 24px 24px
Width: 224px
Height: 42px

[Reload button]
Position: right of Power row, center
Gap: 12px
Width: 160px
Height: 42px
"#;

pub fn classic_sidebar_spec() -> LayoutSpec {
    LayoutSpec {
        name: "Classic Sidebar".to_string(),
        is_classic_sidebar: true,
        default_slide: SlideDir::Left,
        blocks: HashMap::new(),
    }
}

fn strip_inline_comment(line: &str) -> &str {
    let mut out_end = line.len();
    if let Some(idx) = line.find(" #") {
        out_end = out_end.min(idx);
    }
    if let Some(idx) = line.find("\t#") {
        out_end = out_end.min(idx);
    }
    if let Some(idx) = line.find(" //") {
        out_end = out_end.min(idx);
    }
    line[..out_end].trim()
}

fn parse_bool(val: &str, line_no: usize) -> Result<bool, String> {
    match val.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Ok(true),
        "false" | "no" | "off" | "0" => Ok(false),
        _ => Err(format!(
            "Line {}: invalid boolean '{}' (expected true or false)",
            line_no, val
        )),
    }
}

fn parse_length(val: &str, line_no: usize) -> Result<Length, String> {
    let s = val.trim().to_ascii_lowercase();
    if s == "auto" {
        return Ok(Length::Auto);
    }
    if s == "fill" || s == "stretch" {
        return Ok(Length::Fill);
    }
    if s == "center" {
        return Ok(Length::Px(0.0));
    }
    if let Some(num_s) = s.strip_suffix("px") {
        let n: f64 = num_s
            .trim()
            .parse()
            .map_err(|_| format!("Line {}: invalid px length '{}'", line_no, val))?;
        if !n.is_finite() {
            return Err(format!("Line {}: non-finite length '{}'", line_no, val));
        }
        return Ok(Length::Px(n));
    }
    if let Some(num_s) = s.strip_suffix('%') {
        let n: f64 = num_s
            .trim()
            .parse()
            .map_err(|_| format!("Line {}: invalid percentage '{}'", line_no, val))?;
        if !n.is_finite() {
            return Err(format!("Line {}: non-finite percentage '{}'", line_no, val));
        }
        return Ok(Length::Percent(n));
    }
    let n: f64 = s
        .parse()
        .map_err(|_| format!("Line {}: invalid length '{}'", line_no, val))?;
    if !n.is_finite() {
        return Err(format!("Line {}: non-finite length '{}'", line_no, val));
    }
    Ok(Length::Px(n))
}

fn parse_two_lengths(val: &str, line_no: usize) -> Result<(Length, Length), String> {
    let parts: Vec<&str> = val.split_whitespace().collect();
    match parts.len() {
        1 => {
            let a = parse_length(parts[0], line_no)?;
            Ok((a, a))
        }
        2 => {
            let a = parse_length(parts[0], line_no)?;
            let b = parse_length(parts[1], line_no)?;
            Ok((a, b))
        }
        _ => Err(format!(
            "Line {}: expected '<x> <y>' or single length, got '{}'",
            line_no, val
        )),
    }
}

fn parse_align(raw: &str, line_no: usize) -> Result<BlockAlign, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "start" | "left" | "top" => Ok(BlockAlign::Start),
        "center" | "middle" => Ok(BlockAlign::Center),
        "end" | "right" | "bottom" => Ok(BlockAlign::End),
        "stretch" | "fill" => Ok(BlockAlign::Stretch),
        _ => Err(format!(
            "Line {}: unknown alignment '{}' (use start, center, end, or stretch)",
            line_no, raw
        )),
    }
}

fn parse_slide(raw: &str, line_no: usize) -> Result<SlideDir, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "left" => Ok(SlideDir::Left),
        "right" => Ok(SlideDir::Right),
        "top" | "up" => Ok(SlideDir::Top),
        "bottom" | "down" => Ok(SlideDir::Bottom),
        "fade" | "center" => Ok(SlideDir::Fade),
        "none" | "instant" => Ok(SlideDir::None),
        _ => Err(format!(
            "Line {}: unknown slide direction '{}' (use left, right, top, bottom, fade, or none)",
            line_no, raw
        )),
    }
}

fn parse_dock_edge(raw: &str, line_no: usize) -> Result<DockEdge, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "left" => Ok(DockEdge::Left),
        "right" => Ok(DockEdge::Right),
        "top" => Ok(DockEdge::Top),
        "bottom" => Ok(DockEdge::Bottom),
        _ => Err(format!("Line {}: unknown dock edge '{}'", line_no, raw)),
    }
}

fn parse_floating_anchors(raw: &str, line_no: usize) -> Result<(HAnchor, VAnchor), String> {
    let mut h: Option<HAnchor> = None;
    let mut v: Option<VAnchor> = None;
    let tokens: Vec<String> = raw
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .collect();
    if tokens.is_empty() {
        return Err(format!("Line {}: missing floating anchor", line_no));
    }
    if tokens.len() == 1 && tokens[0] == "center" {
        return Ok((HAnchor::Center, VAnchor::Center));
    }
    for tok in &tokens {
        match tok.as_str() {
            "left" => h = Some(HAnchor::Left),
            "right" => h = Some(HAnchor::Right),
            "top" => v = Some(VAnchor::Top),
            "bottom" => v = Some(VAnchor::Bottom),
            "center" | "middle" => {
                if h.is_none() && v.is_some() {
                    h = Some(HAnchor::Center);
                } else if v.is_none() && h.is_some() {
                    v = Some(VAnchor::Center);
                }
            }
            other => {
                return Err(format!(
                    "Line {}: unknown floating anchor word '{}'",
                    line_no, other
                ));
            }
        }
    }
    // Disambiguate "center top" / "center left" where "center" appeared first.
    if tokens.iter().any(|t| t == "center" || t == "middle") {
        if h.is_none() {
            h = Some(HAnchor::Center);
        }
        if v.is_none() {
            v = Some(VAnchor::Center);
        }
    }
    Ok((h.unwrap_or(HAnchor::Center), v.unwrap_or(VAnchor::Center)))
}

fn parse_target_ref(raw: &str, line_no: usize) -> Result<TargetRef, String> {
    if SlotId::is_footer_alias(raw) {
        return Ok(TargetRef::FooterAlias);
    }
    SlotId::from_name(raw)
        .map(TargetRef::Slot)
        .ok_or_else(|| format!("Line {}: unknown target block '{}'", line_no, raw))
}

fn parse_position(raw: &str, line_no: usize) -> Result<Placement, String> {
    let parts: Vec<&str> = raw
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(format!("Line {}: empty Position value", line_no));
    }

    let first = parts[0];
    let first_lower = first.to_ascii_lowercase();

    // 1. Floating placement: `floating, bottom left, 24px 24px` or `floating, center`
    if first_lower == "floating" || first_lower.starts_with("floating ") {
        let rest_first = first[8..].trim();
        let anchor_part = if !rest_first.is_empty() {
            rest_first
        } else {
            parts.get(1).copied().unwrap_or("center")
        };
        let (h, v) = parse_floating_anchors(anchor_part, line_no)?;
        let offset_idx = if rest_first.is_empty() { 2 } else { 1 };
        let (ox, oy) = if let Some(off_s) = parts.get(offset_idx) {
            parse_two_lengths(off_s, line_no)?
        } else {
            (Length::Px(0.0), Length::Px(0.0))
        };
        return Ok(Placement::Floating {
            h,
            v,
            offset_x: ox,
            offset_y: oy,
        });
    }

    // 2. Relative placement: `below Tab list`, `right of Main panel, top`
    let rel_prefixes: &[(&str, RelDir)] = &[
        ("below ", RelDir::Below),
        ("under ", RelDir::Below),
        ("above ", RelDir::Above),
        ("over ", RelDir::Above),
        ("right of ", RelDir::RightOf),
        ("after ", RelDir::RightOf),
        ("left of ", RelDir::LeftOf),
        ("before ", RelDir::LeftOf),
    ];
    for &(prefix, dir) in rel_prefixes {
        if first_lower.starts_with(prefix) {
            let target_raw = first[prefix.len()..].trim();
            if target_raw.is_empty() {
                return Err(format!(
                    "Line {}: missing target block after '{}'",
                    line_no,
                    prefix.trim()
                ));
            }
            let target = parse_target_ref(target_raw, line_no)?;
            let mut align = BlockAlign::Center;
            let mut gap = Length::Px(12.0);
            for extra in parts.iter().skip(1) {
                if let Ok(a) = parse_align(extra, line_no) {
                    align = a;
                } else {
                    gap = parse_length(extra, line_no)?;
                }
            }
            return Ok(Placement::Relative {
                target,
                dir,
                align,
                gap,
            });
        }
    }

    // 3. Shorthand corner/floating placement without the `floating,` keyword:
    //    e.g. `bottom left, 12px 24px`, `top center`, `center`
    if !first_lower.starts_with("docked")
        && (first_lower == "center"
            || first_lower == "middle"
            || first.split_whitespace().count() >= 2)
    {
        if let Ok((h, v)) = parse_floating_anchors(first, line_no) {
            let (ox, oy) = if let Some(off_s) = parts.get(1) {
                parse_two_lengths(off_s, line_no)?
            } else {
                (Length::Px(0.0), Length::Px(0.0))
            };
            return Ok(Placement::Floating {
                h,
                v,
                offset_x: ox,
                offset_y: oy,
            });
        }
    }

    // 4. Docked placement: `docked left, center` or bare `left` / `top`
    let edge_raw = if first_lower.starts_with("docked ") {
        first[7..].trim()
    } else if first_lower == "docked" {
        parts.get(1).copied().unwrap_or("left")
    } else {
        first
    };
    let edge = parse_dock_edge(edge_raw, line_no)?;
    let extra_start = if first_lower == "docked" { 2 } else { 1 };
    let mut align = BlockAlign::Center;
    let mut offset = Length::Px(0.0);
    for extra in parts.iter().skip(extra_start) {
        if let Ok(a) = parse_align(extra, line_no) {
            align = a;
        } else {
            offset = parse_length(extra, line_no)?;
        }
    }
    Ok(Placement::Docked {
        edge,
        align,
        offset,
    })
}

fn resolve_target_slot(
    self_slot: SlotId,
    target: &TargetRef,
    blocks: &HashMap<SlotId, BlockSpec>,
) -> Option<SlotId> {
    match target {
        TargetRef::Slot(s) => {
            if blocks.contains_key(s) {
                Some(*s)
            } else {
                None
            }
        }
        TargetRef::FooterAlias => {
            for cand in [SlotId::PowerRow, SlotId::ReloadButton, SlotId::Weather] {
                if cand != self_slot && blocks.contains_key(&cand) {
                    return Some(cand);
                }
            }
            None
        }
    }
}

pub fn parse_layout(source: &str, fallback_name: &str) -> Result<LayoutSpec, String> {
    let mut spec = LayoutSpec {
        name: fallback_name.to_string(),
        is_classic_sidebar: false,
        default_slide: SlideDir::Left,
        blocks: HashMap::new(),
    };

    enum Section {
        None,
        LayoutMeta,
        Block(SlotId),
    }
    let mut current = Section::None;

    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
            continue;
        }
        let line = strip_inline_comment(trimmed);
        if line.is_empty() {
            continue;
        }

        if line.starts_with('[') && line.ends_with(']') {
            let header = line[1..line.len() - 1].trim();
            let h_lower = header.to_ascii_lowercase();
            if h_lower == "layout" || h_lower == "meta" {
                current = Section::LayoutMeta;
                continue;
            }
            let slot = SlotId::from_name(header).ok_or_else(|| {
                format!("Line {}: unknown [Block] header '[{}]'", line_no, header)
            })?;
            spec.blocks
                .entry(slot)
                .or_insert_with(|| BlockSpec::default_for(slot));
            current = Section::Block(slot);
            continue;
        }

        let Some((k_raw, v_raw)) = line.split_once(':') else {
            return Err(format!(
                "Line {}: expected 'Key: value' line, got '{}'",
                line_no, line
            ));
        };
        let key = k_raw.trim().to_ascii_lowercase();
        let val = v_raw.trim();
        if val.is_empty() {
            return Err(format!(
                "Line {}: empty value for key '{}'",
                line_no,
                k_raw.trim()
            ));
        }

        match current {
            Section::None => {
                return Err(format!(
                    "Line {}: key '{}' appears before any [Block] header",
                    line_no,
                    k_raw.trim()
                ));
            }
            Section::LayoutMeta => match key.as_str() {
                "name" => spec.name = val.to_string(),
                "mode" => {
                    let m = val.to_ascii_lowercase();
                    if m == "classic" || m == "classic-sidebar" || m == "sidebar" {
                        spec.is_classic_sidebar = true;
                    } else if m == "custom" || m == "free" || m == "floating" {
                        spec.is_classic_sidebar = false;
                    } else {
                        return Err(format!("Line {}: unknown layout Mode '{}'", line_no, val));
                    }
                }
                "slide" | "animation" => spec.default_slide = parse_slide(val, line_no)?,
                _ => {
                    return Err(format!(
                        "Line {}: unknown [Layout] key '{}'",
                        line_no,
                        k_raw.trim()
                    ));
                }
            },
            Section::Block(slot) => {
                let block = spec
                    .blocks
                    .get_mut(&slot)
                    .expect("block inserted when header parsed");
                match key.as_str() {
                    "position" | "anchor" | "place" => {
                        let mut placement = parse_position(val, line_no)?;
                        if let Placement::Relative { ref mut gap, .. } = placement {
                            if let Some(explicit_gap) = block.gap {
                                *gap = explicit_gap;
                            }
                        }
                        block.placement = placement;
                    }
                    "gap" | "spacing" => {
                        let g = parse_length(val, line_no)?;
                        block.gap = Some(g);
                        if let Placement::Relative { ref mut gap, .. } = block.placement {
                            *gap = g;
                        }
                    }
                    "offset" | "margin" => {
                        let (ox, oy) = parse_two_lengths(val, line_no)?;
                        match &mut block.placement {
                            Placement::Floating {
                                offset_x, offset_y, ..
                            } => {
                                *offset_x = ox;
                                *offset_y = oy;
                            }
                            Placement::Docked { offset, .. } => {
                                *offset = ox;
                            }
                            Placement::Relative { gap, .. } => {
                                *gap = ox;
                            }
                        }
                    }
                    "size" => {
                        let (w, h) = parse_two_lengths(val, line_no)?;
                        block.width = w;
                        block.height = h;
                    }
                    "width" | "w" => {
                        block.width = parse_length(val, line_no)?;
                    }
                    "height" | "h" => {
                        block.height = parse_length(val, line_no)?;
                    }
                    "orientation" | "direction" => match val.to_ascii_lowercase().as_str() {
                        "horizontal" | "horiz" | "row" => {
                            block.orientation = Some(LayoutOrientation::Horizontal);
                        }
                        "vertical" | "vert" | "column" => {
                            block.orientation = Some(LayoutOrientation::Vertical);
                        }
                        "auto" => block.orientation = None,
                        _ => {
                            return Err(format!(
                                "Line {}: unknown Orientation '{}' (use horizontal, vertical, or auto)",
                                line_no, val
                            ));
                        }
                    },
                    "visible" | "enabled" | "show" => {
                        block.visible = parse_bool(val, line_no)?;
                    }
                    "always visible" | "always_visible" | "persistent" | "pinned" => {
                        block.always_visible = parse_bool(val, line_no)?;
                    }
                    "slide" | "animation" => {
                        block.slide = Some(parse_slide(val, line_no)?);
                    }
                    "class" | "css class" => {
                        block.extra_class = Some(val.to_string());
                    }
                    _ => {
                        return Err(format!(
                            "Line {}: unknown key '{}' in [{}]",
                            line_no,
                            k_raw.trim(),
                            slot.display_name()
                        ));
                    }
                }
            }
        }
    }

    if spec.is_classic_sidebar {
        return Ok(spec);
    }

    // Validate critical slots
    for critical in [SlotId::TabList, SlotId::MainPanel] {
        match spec.blocks.get(&critical) {
            None => {
                return Err(format!(
                    "Missing required [{}] block",
                    critical.display_name()
                ));
            }
            Some(b) if !b.visible => {
                return Err(format!(
                    "Critical block [{}] cannot have Visible: false",
                    critical.display_name()
                ));
            }
            _ => {}
        }
    }

    // Default [Trigger] to docked left, center if omitted
    spec.blocks
        .entry(SlotId::Trigger)
        .or_insert_with(|| BlockSpec::default_for(SlotId::Trigger));

    // Validate relative references and check for cycles via Kahn's algorithm
    let mut indegree: HashMap<SlotId, usize> = HashMap::new();
    let mut dependents: HashMap<SlotId, Vec<SlotId>> = HashMap::new();
    for &s in spec.blocks.keys() {
        indegree.insert(s, 0);
    }
    for (slot, block) in &spec.blocks {
        if let Placement::Relative { ref target, .. } = block.placement {
            let Some(resolved_target) = resolve_target_slot(*slot, target, &spec.blocks) else {
                return Err(format!(
                    "[{}] anchors relative to an undefined block",
                    slot.display_name()
                ));
            };
            if resolved_target == *slot {
                return Err(format!(
                    "[{}] cannot anchor relative to itself",
                    slot.display_name()
                ));
            }
            *indegree.get_mut(slot).unwrap() += 1;
            dependents.entry(resolved_target).or_default().push(*slot);
        }
    }

    let mut q: VecDeque<SlotId> = indegree
        .iter()
        .filter_map(|(&s, &deg)| if deg == 0 { Some(s) } else { None })
        .collect();
    let mut visited = 0usize;
    while let Some(u) = q.pop_front() {
        visited += 1;
        if let Some(deps) = dependents.get(&u) {
            for &v in deps {
                let d = indegree.get_mut(&v).unwrap();
                *d -= 1;
                if *d == 0 {
                    q.push_back(v);
                }
            }
        }
    }
    if visited != spec.blocks.len() {
        return Err("Relative anchor cycle detected between layout blocks".to_string());
    }

    Ok(spec)
}

fn eval_length(len: Length, axis_size: i32, default_px: i32) -> i32 {
    match len {
        Length::Px(v) => v.round() as i32,
        Length::Percent(p) => ((p / 100.0) * (axis_size as f64)).round() as i32,
        Length::Fill => axis_size,
        Length::Auto => default_px,
    }
}

fn default_block_size(slot: SlotId, block: &BlockSpec, mon_w: i32, mon_h: i32, ui_scale: f64) -> (i32, i32) {
    let sc = |v: f64| -> i32 { (v * ui_scale).round().max(8.0) as i32 };
    match slot {
        SlotId::Trigger => match block.placement {
            Placement::Docked {
                edge: DockEdge::Top | DockEdge::Bottom,
                ..
            } => (sc(110.0), 10),
            _ => (10, sc(100.0)),
        },
        SlotId::TabList => {
            if block.orientation == Some(LayoutOrientation::Horizontal) {
                (((mon_w as f64) * 0.62).round() as i32, sc(44.0))
            } else {
                (sc(144.0), ((mon_h as f64) * 0.60).round() as i32)
            }
        }
        SlotId::MainPanel => (sc(460.0), ((mon_h as f64) * 0.62).round() as i32),
        SlotId::DetailPane => (sc(390.0), ((mon_h as f64) * 0.62).round() as i32),
        SlotId::Workspaces => (sc(340.0), sc(38.0)),
        SlotId::Tray => (sc(210.0), sc(38.0)),
        SlotId::Weather => (sc(185.0), sc(38.0)),
        SlotId::PowerRow => (sc(180.0), sc(42.0)),
        SlotId::ReloadButton => (sc(150.0), sc(38.0)),
    }
}

fn align_coord(start: i32, span: i32, item: i32, align: BlockAlign) -> i32 {
    match align {
        BlockAlign::Start | BlockAlign::Stretch => start,
        BlockAlign::Center => start + (span - item) / 2,
        BlockAlign::End => start + span - item,
    }
}

fn topo_order(spec: &LayoutSpec) -> Vec<SlotId> {
    let mut indegree: HashMap<SlotId, usize> = spec.blocks.keys().map(|&s| (s, 0)).collect();
    let mut deps: HashMap<SlotId, Vec<SlotId>> = HashMap::new();
    for (&slot, block) in &spec.blocks {
        if let Placement::Relative { ref target, .. } = block.placement {
            if let Some(t) = resolve_target_slot(slot, target, &spec.blocks) {
                *indegree.get_mut(&slot).unwrap() += 1;
                deps.entry(t).or_default().push(slot);
            }
        }
    }
    let mut q: VecDeque<SlotId> = indegree
        .iter()
        .filter_map(|(&s, &d)| if d == 0 { Some(s) } else { None })
        .collect();
    let mut out = Vec::with_capacity(spec.blocks.len());
    while let Some(u) = q.pop_front() {
        out.push(u);
        if let Some(list) = deps.get(&u) {
            for &v in list {
                let d = indegree.get_mut(&v).unwrap();
                *d -= 1;
                if *d == 0 {
                    q.push_back(v);
                }
            }
        }
    }
    out
}

pub fn resolve_layout(
    spec: &LayoutSpec,
    mon_w: i32,
    mon_h: i32,
    ui_scale: f64,
    detail_visible: bool,
) -> ResolvedLayout {
    let mw = mon_w.max(320);
    let mh = mon_h.max(320);
    if spec.is_classic_sidebar {
        return ResolvedLayout {
            is_classic_sidebar: true,
            name: spec.name.clone(),
            slide: SlideDir::Left,
            tab_orientation: LayoutOrientation::Vertical,
            blocks: HashMap::new(),
        };
    }

    let mut rects: HashMap<SlotId, ResolvedRect> = HashMap::new();
    for slot in topo_order(spec) {
        let block = &spec.blocks[&slot];
        let (def_w, def_h) = default_block_size(slot, block, mw, mh, ui_scale);
        let min_dim = if slot == SlotId::Trigger { 8 } else { 28 };
        let mut w = eval_length(block.width, mw, def_w).clamp(min_dim, mw);
        let mut h = eval_length(block.height, mh, def_h).clamp(min_dim, mh);

        let (mut x, mut y) = match &block.placement {
            Placement::Docked {
                edge,
                align,
                offset,
            } => {
                let off = eval_length(
                    *offset,
                    match edge {
                        DockEdge::Left | DockEdge::Right => mw,
                        DockEdge::Top | DockEdge::Bottom => mh,
                    },
                    0,
                );
                match edge {
                    DockEdge::Left => {
                        if *align == BlockAlign::Stretch && block.height == Length::Auto {
                            h = mh;
                        }
                        (off, align_coord(0, mh, h, *align))
                    }
                    DockEdge::Right => {
                        if *align == BlockAlign::Stretch && block.height == Length::Auto {
                            h = mh;
                        }
                        (mw - w - off, align_coord(0, mh, h, *align))
                    }
                    DockEdge::Top => {
                        if *align == BlockAlign::Stretch && block.width == Length::Auto {
                            w = mw;
                        }
                        (align_coord(0, mw, w, *align), off)
                    }
                    DockEdge::Bottom => {
                        if *align == BlockAlign::Stretch && block.width == Length::Auto {
                            w = mw;
                        }
                        (align_coord(0, mw, w, *align), mh - h - off)
                    }
                }
            }
            Placement::Floating {
                h: ha,
                v: va,
                offset_x,
                offset_y,
            } => {
                let ox = eval_length(*offset_x, mw, 0);
                let oy = eval_length(*offset_y, mh, 0);
                let fx = match ha {
                    HAnchor::Left => ox,
                    HAnchor::Center => (mw - w) / 2 + ox,
                    HAnchor::Right => mw - w - ox,
                };
                let fy = match va {
                    VAnchor::Top => oy,
                    VAnchor::Center => (mh - h) / 2 + oy,
                    VAnchor::Bottom => mh - h - oy,
                };
                (fx, fy)
            }
            Placement::Relative {
                target,
                dir,
                align,
                gap,
            } => {
                let t_slot = resolve_target_slot(slot, target, &spec.blocks)
                    .expect("validated target slot");
                let tr = rects[&t_slot];
                let gap_axis = match dir {
                    RelDir::Below | RelDir::Above => mh,
                    RelDir::LeftOf | RelDir::RightOf => mw,
                };
                let g = eval_length(*gap, gap_axis, 12);
                match dir {
                    RelDir::Below => {
                        if *align == BlockAlign::Stretch && block.width == Length::Auto {
                            w = tr.w;
                        }
                        (align_coord(tr.x, tr.w, w, *align), tr.y + tr.h + g)
                    }
                    RelDir::Above => {
                        if *align == BlockAlign::Stretch && block.width == Length::Auto {
                            w = tr.w;
                        }
                        (align_coord(tr.x, tr.w, w, *align), tr.y - h - g)
                    }
                    RelDir::RightOf => {
                        if *align == BlockAlign::Stretch && block.height == Length::Auto {
                            h = tr.h;
                        }
                        (tr.x + tr.w + g, align_coord(tr.y, tr.h, h, *align))
                    }
                    RelDir::LeftOf => {
                        if *align == BlockAlign::Stretch && block.height == Length::Auto {
                            h = tr.h;
                        }
                        (tr.x - w - g, align_coord(tr.y, tr.h, h, *align))
                    }
                }
            }
        };

        // Clamp inside monitor bounds so fractional scaling or smaller displays stay reachable.
        if x < 0 {
            x = 0;
        }
        if y < 0 {
            y = 0;
        }
        if x + w > mw {
            x = (mw - w).max(0);
            if w > mw {
                w = mw;
            }
        }
        if y + h > mh {
            y = (mh - h).max(0);
            if h > mh {
                h = mh;
            }
        }
        rects.insert(slot, ResolvedRect { x, y, w, h });
    }

    let mut resolved_blocks = HashMap::new();
    let mut tab_orientation = LayoutOrientation::Vertical;

    for (&slot, block) in &spec.blocks {
        let rect = rects[&slot];
        let orientation = block.orientation.unwrap_or_else(|| match slot {
            SlotId::Workspaces | SlotId::Tray | SlotId::Weather | SlotId::PowerRow => {
                if rect.h > rect.w * 2 {
                    LayoutOrientation::Vertical
                } else {
                    LayoutOrientation::Horizontal
                }
            }
            SlotId::TabList => {
                if rect.w > rect.h * 2 {
                    LayoutOrientation::Horizontal
                } else {
                    LayoutOrientation::Vertical
                }
            }
            _ => LayoutOrientation::Vertical,
        });
        if slot == SlotId::TabList {
            tab_orientation = orientation;
        }
        let dock_edge = match block.placement {
            Placement::Docked { edge, .. } => Some(edge),
            _ => None,
        };
        let visible = if slot == SlotId::DetailPane {
            block.visible && detail_visible
        } else {
            block.visible
        };
        resolved_blocks.insert(
            slot,
            ResolvedBlock {
                slot,
                rect,
                orientation,
                visible,
                always_visible: block.always_visible && slot != SlotId::Trigger && slot != SlotId::DetailPane,
                slide: block.slide.unwrap_or(spec.default_slide),
                dock_edge,
                extra_class: block.extra_class.clone(),
            },
        );
    }

    ResolvedLayout {
        is_classic_sidebar: false,
        name: spec.name.clone(),
        slide: spec.default_slide,
        tab_orientation,
        blocks: resolved_blocks,
    }
}

struct LayoutRuntimeState {
    fingerprint: String,
    spec: LayoutSpec,
    active_label: String,
    last_error: Option<String>,
}

static LAYOUT_STATE: OnceLock<Mutex<LayoutRuntimeState>> = OnceLock::new();

fn state_lock() -> &'static Mutex<LayoutRuntimeState> {
    LAYOUT_STATE.get_or_init(|| {
        Mutex::new(LayoutRuntimeState {
            fingerprint: String::new(),
            spec: classic_sidebar_spec(),
            active_label: "Classic Sidebar".to_string(),
            last_error: None,
        })
    })
}

fn sha256_str(s: &str) -> String {
    crate::core::sha256_hex(s.as_bytes())
}

/// Resolves which layout source (`(source_id, label, raw_text)`) applies for `cfg`.
fn resolve_layout_source(cfg: &AppConfig) -> (String, String, Option<String>) {
    if cfg.layout_unlinked {
        let preset = cfg.layout_preset.trim();
        if let Some(style_key) = preset.strip_prefix("style:") {
            let p = config::style_layout_path(style_key);
            if p.is_file() {
                if let Ok(raw) = fs::read_to_string(&p) {
                    return (
                        format!("file:{}", p.display()),
                        format!("{} (.layout)", style_key),
                        Some(raw),
                    );
                }
            }
        }
        let target_key = if preset.is_empty() {
            CLASSIC_PRESET_KEY
        } else {
            preset
        };
        if let Some(&(k, name, body)) = BUILTIN_PRESETS.iter().find(|&&(k, _, _)| k == target_key) {
            return (
                format!("preset:{}", k),
                name.to_string(),
                Some(body.to_string()),
            );
        }
        return (
            "preset:classic-sidebar".to_string(),
            "Classic Sidebar".to_string(),
            None,
        );
    }

    let p = config::style_layout_path(&cfg.button_style);
    if p.is_file() {
        if let Ok(raw) = fs::read_to_string(&p) {
            return (
                format!("file:{}", p.display()),
                format!("{} (.layout)", cfg.button_style),
                Some(raw),
            );
        }
    }
    (
        "linked:classic-sidebar".to_string(),
        "Classic Sidebar".to_string(),
        None,
    )
}

/// Reloads and validates the active `.layout` or preset if its fingerprint changed.
/// Returns `true` when the active layout changed and the shell should reparent.
pub fn reload_if_changed() -> bool {
    let cfg = config::get();
    let (src_id, label, raw_opt) = resolve_layout_source(&cfg);
    let fp = match &raw_opt {
        Some(raw) => format!("{}#{}", src_id, sha256_str(raw)),
        None => src_id.clone(),
    };

    let mut guard = state_lock().lock().unwrap_or_else(|e| e.into_inner());
    if guard.fingerprint == fp {
        return false;
    }

    guard.fingerprint = fp;
    if let Some(raw) = raw_opt {
        match parse_layout(&raw, &label) {
            Ok(spec) => {
                guard.active_label = if spec.name.trim().is_empty() {
                    label
                } else {
                    spec.name.clone()
                };
                guard.spec = spec;
                guard.last_error = None;
            }
            Err(err) => {
                eprintln!(
                    "[lily-dashboard] Layout parse error ({}): {} — falling back to Classic Sidebar",
                    src_id, err
                );
                guard.spec = classic_sidebar_spec();
                guard.active_label = "Classic Sidebar (Fallback)".to_string();
                guard.last_error = Some(err);
            }
        }
    } else {
        guard.spec = classic_sidebar_spec();
        guard.active_label = label;
        guard.last_error = None;
    }
    true
}

pub fn force_reload() {
    {
        let mut guard = state_lock().lock().unwrap_or_else(|e| e.into_inner());
        guard.fingerprint.clear();
    }
    reload_if_changed();
}

pub fn current_spec() -> LayoutSpec {
    reload_if_changed();
    state_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .spec
        .clone()
}

pub fn last_error() -> Option<String> {
    state_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .last_error
        .clone()
}

pub fn active_layout_summary(cfg: &AppConfig) -> String {
    let active_shell = cfg.active_shell.trim();
    if !active_shell.is_empty() {
        return format!("Shell override: {} (@dash-kind: shell)", active_shell);
    }
    let (_, label, _) = resolve_layout_source(cfg);
    if cfg.layout_unlinked {
        format!("Unlinked ({})", label)
    } else if config::style_has_layout(&cfg.button_style) {
        format!("Linked to '{}' (.layout)", cfg.button_style)
    } else {
        format!("Linked to '{}' (Classic Sidebar)", cfg.button_style)
    }
}


const CLASSIC_TRIGGER_CLAMP_W: i32 = 56;
const CLASSIC_EXTENDED_PANE_W: f64 = 400.0;

/// Computes GTK4-parity `Classic Sidebar` detail pane width for a given monitor size & config.
pub fn classic_detail_width(mon_w: i32, mon_h: i32, cfg: &AppConfig) -> i32 {
    let mw = mon_w.max(480);
    let mh = mon_h.max(360);
    let ui_scale = if mh < 960 {
        (mh as f64 / 960.0).clamp(0.78, 1.0)
    } else {
        1.0
    };
    let mut panel_w = ((cfg.layout.panel_width.clamp(340, 560) as f64) * ui_scale)
        .round()
        .clamp(310.0, 560.0) as i32;
    panel_w = panel_w.min((mw - CLASSIC_TRIGGER_CLAMP_W - 16).max(300));

    let desired_detail = (CLASSIC_EXTENDED_PANE_W * ui_scale)
        .round()
        .clamp(280.0, CLASSIC_EXTENDED_PANE_W) as i32;
    let max_detail = (mw - panel_w - CLASSIC_TRIGGER_CLAMP_W - 8).max(240);
    let mut detail_w = desired_detail.min(max_detail).max(240);

    let max_total = (mw - 14).max(320);
    if panel_w + detail_w > max_total {
        let excess = panel_w + detail_w - max_total;
        let take_detail = (excess / 2).min((detail_w - 240).max(0));
        detail_w -= take_detail;
    }
    detail_w
}

/// Solves the unified GTK-parity Classic Sidebar silhouette into concrete `ResolvedRect` slots:
/// - Flush screen-edge panel (`x == 0` when left-docked, `x == mw - total_w` when right-docked)
/// - Top workspace/tools bar (`Workspaces`) spanning sidebar + main content
/// - Left (or right) vertical sidebar (`TabList`, containing nav, status, session, power, weather/clock, reload)
/// - Main content (`MainPanel`) immediately adjacent (0px gap)
/// - Full-height right (or left) detail pane (`DetailPane`) inside the same outer border (0px gap)
/// - Tucked edge handle (`Trigger`) 14px wide at rest
pub fn resolve_classic_multi_island(
    mon_w: i32,
    mon_h: i32,
    cfg: &AppConfig,
    detail_visible: bool,
) -> ResolvedLayout {
    let mw = mon_w.max(480);
    let mh = mon_h.max(360);
    let ui_scale = if mh < 960 {
        (mh as f64 / 960.0).clamp(0.78, 1.0)
    } else {
        1.0
    };
    let margin_top = if mh < 900 { 4 } else { 8 };
    let margin_bottom = if mh < 900 { 6 } else { 12 };
    let panel_h = (mh - margin_top - margin_bottom).max(320);
    let is_right = cfg.layout.side.eq_ignore_ascii_case("right");

    let top_h = if cfg.layout.chrome.show_top_bar {
        (38.0 * ui_scale * cfg.font_scale.clamp(1.0, 1.50))
            .round()
            .clamp(30.0, 52.0) as i32
    } else {
        0
    };

    let sidebar_w = (126.0 * ui_scale).round().clamp(100.0, 126.0) as i32;
    let mut panel_w = ((cfg.layout.panel_width.clamp(340, 560) as f64) * ui_scale)
        .round()
        .clamp(310.0, 560.0) as i32;
    panel_w = panel_w.min((mw - CLASSIC_TRIGGER_CLAMP_W - 16).max(300));

    let mut detail_w = if detail_visible {
        let desired_detail = (CLASSIC_EXTENDED_PANE_W * ui_scale)
            .round()
            .clamp(280.0, CLASSIC_EXTENDED_PANE_W) as i32;
        let max_detail = (mw - panel_w - CLASSIC_TRIGGER_CLAMP_W - 8).max(240);
        desired_detail.min(max_detail).max(240)
    } else {
        0
    };

    let max_total = (mw - 14).max(320);
    if panel_w + detail_w > max_total {
        let excess = panel_w + detail_w - max_total;
        if detail_visible {
            let take_detail = (excess / 2).min((detail_w - 240).max(0));
            detail_w -= take_detail;
            let rem = excess - take_detail;
            panel_w = (panel_w - rem).max(300);
        } else {
            panel_w = (panel_w - excess).max(300);
        }
    }

    let main_w = (panel_w - sidebar_w).max(196);
    let total_w = panel_w + detail_w;
    let outer_x = if is_right { (mw - total_w).max(0) } else { 0 };
    let primary_x = if is_right { outer_x + detail_w } else { outer_x };
    let (tab_x, main_x, detail_x) = if is_right {
        (primary_x + main_w, primary_x, outer_x)
    } else {
        (primary_x, primary_x + sidebar_w, primary_x + panel_w)
    };
    let body_y = margin_top + top_h;
    let body_h = (panel_h - top_h).max(220);

    let mut blocks = HashMap::new();

    // Tucked edge handle (14px visible at rest)
    let base_trig_h = match cfg.layout.trigger_size.as_str() {
        "small" => 72,
        "large" => 140,
        _ => 100,
    };
    let trig_h = ((base_trig_h as f64) * ui_scale)
        .round()
        .clamp(56.0, 140.0) as i32;
    let trig_h = trig_h.min((mh - 24).max(48));
    let trig_y = match cfg.layout.trigger_align.as_str() {
        "top" => margin_top + 16,
        "bottom" => (mh - margin_bottom - trig_h - 16).max(0),
        _ => ((mh - trig_h) / 2).max(0),
    };
    let trig_w = 14;
    let trig_x = if is_right { mw - trig_w } else { 0 };
    blocks.insert(
        SlotId::Trigger,
        ResolvedBlock {
            slot: SlotId::Trigger,
            rect: ResolvedRect {
                x: trig_x,
                y: trig_y,
                w: trig_w,
                h: trig_h,
            },
            orientation: LayoutOrientation::Vertical,
            visible: true,
            always_visible: false,
            slide: if is_right { SlideDir::Right } else { SlideDir::Left },
            dock_edge: Some(if is_right { DockEdge::Right } else { DockEdge::Left }),
            extra_class: None,
        },
    );

    if top_h > 0 {
        blocks.insert(
            SlotId::Workspaces,
            ResolvedBlock {
                slot: SlotId::Workspaces,
                rect: ResolvedRect {
                    x: primary_x,
                    y: margin_top,
                    w: panel_w,
                    h: top_h,
                },
                orientation: LayoutOrientation::Horizontal,
                visible: true,
                always_visible: false,
                slide: if is_right { SlideDir::Right } else { SlideDir::Left },
                dock_edge: None,
                extra_class: None,
            },
        );
    }

    blocks.insert(
        SlotId::TabList,
        ResolvedBlock {
            slot: SlotId::TabList,
            rect: ResolvedRect {
                x: tab_x,
                y: body_y,
                w: sidebar_w,
                h: body_h,
            },
            orientation: LayoutOrientation::Vertical,
            visible: true,
            always_visible: false,
            slide: if is_right { SlideDir::Right } else { SlideDir::Left },
            dock_edge: None,
            extra_class: None,
        },
    );

    blocks.insert(
        SlotId::MainPanel,
        ResolvedBlock {
            slot: SlotId::MainPanel,
            rect: ResolvedRect {
                x: main_x,
                y: body_y,
                w: main_w,
                h: body_h,
            },
            orientation: LayoutOrientation::Vertical,
            visible: true,
            always_visible: false,
            slide: if is_right { SlideDir::Right } else { SlideDir::Left },
            dock_edge: None,
            extra_class: None,
        },
    );

    if detail_visible {
        blocks.insert(
            SlotId::DetailPane,
            ResolvedBlock {
                slot: SlotId::DetailPane,
                rect: ResolvedRect {
                    x: detail_x,
                    y: margin_top,
                    w: detail_w,
                    h: panel_h,
                },
                orientation: LayoutOrientation::Vertical,
                visible: true,
                always_visible: false,
                slide: if is_right { SlideDir::Right } else { SlideDir::Left },
                dock_edge: None,
                extra_class: None,
            },
        );
    }

    ResolvedLayout {
        is_classic_sidebar: true,
        name: "Classic Sidebar".to_string(),
        slide: if is_right { SlideDir::Right } else { SlideDir::Left },
        tab_orientation: LayoutOrientation::Vertical,
        blocks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_presets_parse_and_resolve_cleanly() {
        for &(key, name, body) in BUILTIN_PRESETS {
            let spec = parse_layout(body, name).unwrap_or_else(|e| panic!("{} failed: {}", key, e));
            for (mw, mh) in [(1920, 1080), (1366, 768)] {
                let res = resolve_layout(&spec, mw, mh, 1.0, true);
                if key == CLASSIC_PRESET_KEY {
                    assert!(res.is_classic_sidebar);
                    continue;
                }
                assert!(!res.is_classic_sidebar);
                assert!(res.blocks.contains_key(&SlotId::MainPanel));
                assert!(res.blocks.contains_key(&SlotId::TabList));
                for (slot, b) in &res.blocks {
                    assert!(b.rect.x >= 0 && b.rect.y >= 0, "{:?} OOB neg: {:?}", slot, b.rect);
                    assert!(
                        b.rect.x + b.rect.w <= mw && b.rect.y + b.rect.h <= mh,
                        "{:?} OOB max on {}x{}: {:?}",
                        slot,
                        mw,
                        mh,
                        b.rect
                    );
                }
            }
        }
    }

    #[test]
    fn relative_chains_and_footer_alias_resolve_exact_coords() {
        let src = r#"
[Tab list]
Position: floating, top center, 0px 20px
Orientation: horizontal
Width: 600px
Height: 40px

[Main panel]
Position: below Tab list, center
Gap: 12px
Width: 500px
Height: 400px

[Detail pane]
Position: right of Main panel, stretch
Gap: 16px
Width: 300px

[Power row]
Position: floating, bottom left, 24px 24px
Width: 160px
Height: 40px

[Weather]
Position: above Footer, start
Gap: 8px
Width: 160px
Height: 32px
"#;
        let spec = parse_layout(src, "Test").expect("valid layout");
        let res = resolve_layout(&spec, 1920, 1080, 1.0, true);
        let tab = res.blocks[&SlotId::TabList].rect;
        let main = res.blocks[&SlotId::MainPanel].rect;
        let detail = res.blocks[&SlotId::DetailPane].rect;
        let power = res.blocks[&SlotId::PowerRow].rect;
        let weather = res.blocks[&SlotId::Weather].rect;

        assert_eq!(tab, ResolvedRect { x: 660, y: 20, w: 600, h: 40 });
        assert_eq!(main, ResolvedRect { x: 710, y: 72, w: 500, h: 400 });
        assert_eq!(detail, ResolvedRect { x: 1226, y: 72, w: 300, h: 400 });
        assert_eq!(power, ResolvedRect { x: 24, y: 1016, w: 160, h: 40 });
        assert_eq!(weather, ResolvedRect { x: 24, y: 976, w: 160, h: 32 });
    }

    #[test]
    fn trigger_hidden_and_always_visible_flags_parse() {
        let src = r#"
[Trigger]
Visible: false

[Workspaces]
Position: floating, top left, 16px 12px
Width: 300px
Height: 36px
Always visible: true

[Tab list]
Position: floating, center
Width: 400px
Height: 44px
Orientation: horizontal

[Main panel]
Position: below Tab list, center
Width: 500px
Height: 50%
"#;
        let spec = parse_layout(src, "Keybind").expect("valid");
        let res = resolve_layout(&spec, 2000, 1000, 1.0, false);
        assert!(!res.blocks[&SlotId::Trigger].visible);
        assert!(res.blocks[&SlotId::Workspaces].always_visible);
        assert_eq!(res.blocks[&SlotId::MainPanel].rect.h, 500);
        assert_eq!(res.tab_orientation, LayoutOrientation::Horizontal);
    }

    #[test]
    fn cycle_and_missing_critical_slots_error() {
        let cycle = r#"
[Tab list]
Position: left of Main panel, center
Width: 140px
Height: 400px

[Main panel]
Position: right of Tab list, center
Width: 400px
Height: 400px
"#;
        assert!(parse_layout(cycle, "Cycle").is_err());

        let missing_main = r#"
[Tab list]
Position: floating, top center, 0px 16px
Width: 500px
Height: 44px
"#;
        assert!(parse_layout(missing_main, "Missing").is_err());

        let hidden_tab = r#"
[Tab list]
Position: floating, top center, 0px 16px
Visible: false

[Main panel]
Position: floating, center
"#;
        assert!(parse_layout(hidden_tab, "Hidden").is_err());
    }

    #[test]
    fn shorthand_floating_and_preset_non_overlap() {
        let src = r#"
[Trigger]
Position: bottom left, 12px 24px

[Tab list]
Position: top center
Width: 500px
Height: 44px

[Main panel]
Position: center
Width: 500px
Height: 500px
"#;
        let spec = parse_layout(src, "Shorthand").expect("shorthand valid");
        let res = resolve_layout(&spec, 1920, 1080, 1.0, false);
        assert_eq!(res.blocks[&SlotId::Trigger].rect.x, 12);

        // Verify no two non-trigger blocks overlap in any built-in custom preset on 1920x1080
        let rects_overlap = |a: ResolvedRect, b: ResolvedRect| -> bool {
            a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
        };
        for &(key, name, body) in BUILTIN_PRESETS {
            if key == CLASSIC_PRESET_KEY {
                continue;
            }
            let spec = parse_layout(body, name).unwrap();
            let res = resolve_layout(&spec, 1920, 1080, 1.0, true);
            let list: Vec<(SlotId, ResolvedRect)> = res
                .blocks
                .iter()
                .filter(|(&s, b)| s != SlotId::Trigger && b.visible)
                .map(|(&s, b)| (s, b.rect))
                .collect();
            for i in 0..list.len() {
                for j in (i + 1)..list.len() {
                    assert!(
                        !rects_overlap(list[i].1, list[j].1),
                        "{}: {:?} ({:?}) overlaps {:?} ({:?})",
                        key,
                        list[i].0,
                        list[i].1,
                        list[j].0,
                        list[j].1
                    );
                }
            }
        }
    }

    #[test]
    fn classic_multi_island_non_overlapping_and_in_bounds() {
        let cfg = AppConfig::default();
        let rects_overlap = |a: ResolvedRect, b: ResolvedRect| -> bool {
            a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
        };
        for (mw, mh) in [(1920, 1080), (1366, 768)] {
            for detail in [false, true] {
                let res = resolve_classic_multi_island(mw, mh, &cfg, detail);
                let list: Vec<(SlotId, ResolvedRect)> = res
                    .blocks
                    .iter()
                    .filter(|(&s, b)| s != SlotId::Trigger && b.visible)
                    .map(|(&s, b)| (s, b.rect))
                    .collect();
                assert_eq!(res.blocks.contains_key(&SlotId::DetailPane), detail);
                assert!(!res.blocks.contains_key(&SlotId::PowerRow));
                assert!(!res.blocks.contains_key(&SlotId::ReloadButton));
                let tab = res.blocks[&SlotId::TabList].rect;
                let main = res.blocks[&SlotId::MainPanel].rect;
                let ws = res.blocks[&SlotId::Workspaces].rect;
                assert_eq!(tab.x, 0);
                assert_eq!(ws.x, 0);
                assert_eq!(tab.x + tab.w, main.x);
                assert_eq!(ws.w, tab.w + main.w);
                assert_eq!(ws.y + ws.h, tab.y);
                if detail {
                    let det = res.blocks[&SlotId::DetailPane].rect;
                    assert_eq!(main.x + main.w, det.x);
                    assert_eq!(det.y, ws.y);
                    assert_eq!(det.y + det.h, tab.y + tab.h);
                }
                for (slot, r) in &list {
                    assert!(r.x >= 0 && r.y >= 0, "{:?} neg: {:?}", slot, r);
                    assert!(
                        r.x + r.w <= mw && r.y + r.h <= mh,
                        "{:?} oob on {}x{}: {:?}",
                        slot,
                        mw,
                        mh,
                        r
                    );
                }
                for i in 0..list.len() {
                    for j in (i + 1)..list.len() {
                        assert!(
                            !rects_overlap(list[i].1, list[j].1),
                            "{:?} ({:?}) overlaps {:?} ({:?})",
                            list[i].0,
                            list[i].1,
                            list[j].0,
                            list[j].1
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn classic_sidebar_matches_gtk4_dash_metrics_at_1080p_and_scaled_768p() {
        let mut cfg = AppConfig::default();
        cfg.layout.panel_width = 400;
        let res_1080 = resolve_classic_multi_island(1920, 1080, &cfg, true);
        let tab = res_1080.blocks[&SlotId::TabList].rect;
        let main = res_1080.blocks[&SlotId::MainPanel].rect;
        let det = res_1080.blocks[&SlotId::DetailPane].rect;
        let ws = res_1080.blocks[&SlotId::Workspaces].rect;
        assert_eq!(tab.w, 126);
        assert_eq!(main.w, 274);
        assert_eq!(ws.w, 400);
        assert_eq!(ws.h, 38);
        assert_eq!(det.w, 400);
        assert_eq!(ws.w + det.w, 800);
        assert_eq!(det.h, 1080 - 8 - 12);
        assert_eq!(classic_detail_width(1920, 1080, &cfg), 400);

        let res_768 = resolve_classic_multi_island(1366, 768, &cfg, true);
        let tab_s = res_768.blocks[&SlotId::TabList].rect;
        let ws_s = res_768.blocks[&SlotId::Workspaces].rect;
        let det_s = res_768.blocks[&SlotId::DetailPane].rect;
        // ui_scale = 768 / 960 = 0.8
        assert_eq!(tab_s.w, 101);
        assert_eq!(ws_s.w, 320);
        assert_eq!(ws_s.h, 30);
        assert_eq!(det_s.w, 320);
        assert_eq!(det_s.h, 768 - 4 - 6);
        assert_eq!(classic_detail_width(1366, 768, &cfg), 320);
    }

}
