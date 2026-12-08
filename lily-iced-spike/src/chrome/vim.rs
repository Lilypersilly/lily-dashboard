#![allow(dead_code)]

use std::time::Instant;

use iced::keyboard::key::Named;
use iced::keyboard::{Key, Modifiers};
use iced::widget::{column, row, text, Space};
use iced::{Alignment, Element, Length, Size};

use crate::core::config::{BindingsConfig, VimBindsConfig};
use crate::core::layout::ResolvedRect;
use crate::core::module::wrap_popover_with_style_shaders;
use crate::shader::{BackdropShader, OverlayShader};
use crate::style::widgets::{kbd_pill, line_del_btn, section_header};
use crate::style::StyleTokens;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VimMode {
    Normal,
    Insert,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VimPane {
    NavRail,
    MainPanel,
    DetailPane,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneDir {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VimAction {
    CloseDrawer,
    CloseDetailOrDrawer,
    ClosePopover,
    JumpTabIndex(usize),
    StepTab(isize),
    MoveDown(usize),
    MoveUp(usize),
    MoveLeft,
    MoveRight,
    JumpTop,
    JumpBottom,
    JumpPane(PaneDir),
    FocusSearch,
    EnterInsert,
    ExitInsert,
    OpenContextMenu,
    ActivateFocused,
    ToggleHelp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VimKeyOutcome {
    Ignored,
    ChordPending,
    Action(VimAction),
}

#[derive(Clone, Debug)]
pub struct VimState {
    pub mode: VimMode,
    pub active_pane: VimPane,
    pub nav_index: usize,
    pub menu_index: usize,
    pub pending_chord: Option<(char, Instant)>,
    pub help_open: bool,
}

impl Default for VimState {
    fn default() -> Self {
        Self::new()
    }
}

impl VimState {
    pub fn new() -> Self {
        Self {
            mode: VimMode::Normal,
            active_pane: VimPane::NavRail,
            nav_index: 0,
            menu_index: 0,
            pending_chord: None,
            help_open: false,
        }
    }

    pub fn sync_on_drawer_open(&mut self, cfg: &BindingsConfig) {
        self.pending_chord = None;
        self.help_open = false;
        if cfg.vim.enabled && cfg.vim.start_in_normal {
            self.mode = VimMode::Normal;
            self.active_pane = VimPane::NavRail;
        }
    }

    pub fn help_rect(&self, window_size: Size) -> Option<ResolvedRect> {
        if !self.help_open {
            return None;
        }
        let mw = window_size.width.max(640.0) as i32;
        let mh = window_size.height.max(480.0) as i32;
        let w = 316;
        let h = 336.min(mh - 24);
        let x = ((mw - w) / 2).max(8);
        let y = ((mh - h) / 2).max(8);
        Some(ResolvedRect { x, y, w, h })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_key(
        &mut self,
        key: &Key,
        modified_key: &Key,
        modifiers: Modifiers,
        text: Option<&str>,
        now: Instant,
        bcfg: &BindingsConfig,
        drawer_open: bool,
        popover_open: bool,
        detail_open: bool,
    ) -> VimKeyOutcome {
        if !drawer_open {
            return VimKeyOutcome::Ignored;
        }

        // 1. Ctrl+1..9 / Alt+1..9 quick tab jump (works in both Normal & Insert, even when Vim off)
        if bcfg.tab_jump_enabled {
            let want_mod = if bcfg.tab_jump_mod.eq_ignore_ascii_case("alt") {
                modifiers.alt()
            } else {
                modifiers.control()
            };
            if want_mod {
                if let Some(idx) = extract_digit_index(key)
                    .or_else(|| extract_digit_index(modified_key))
                {
                    self.pending_chord = None;
                    return VimKeyOutcome::Action(VimAction::JumpTabIndex(idx));
                }
            }
        }

        // 2. Classic non-Vim behavior when Vim mode is disabled
        if !bcfg.vim.enabled {
            if matches!(key, Key::Named(Named::Escape)) {
                if popover_open {
                    return VimKeyOutcome::Action(VimAction::ClosePopover);
                }
                if bcfg.esc_to_close {
                    return VimKeyOutcome::Action(VimAction::CloseDrawer);
                }
            }
            return VimKeyOutcome::Ignored;
        }

        // 3. Ignore bare modifier keys so chords aren't cleared when pressing Shift (e.g. `G`)
        if matches!(
            key,
            Key::Named(
                Named::Shift
                    | Named::Control
                    | Named::Alt
                    | Named::AltGraph
                    | Named::Super
                    | Named::CapsLock
            )
        ) {
            return VimKeyOutcome::Ignored;
        }

        let ctrl = modifiers.control();
        let alt = modifiers.alt();
        let sup = modifiers.logo();

        if alt || sup {
            self.pending_chord = None;
            return VimKeyOutcome::Ignored;
        }

        let raw_ch = extract_char(key, modified_key, text);
        let is_esc = matches!(key, Key::Named(Named::Escape))
            || (ctrl && raw_ch == Some('['));

        // --- A. OPEN POPOVER / MENU NAVIGATION ---
        if popover_open {
            self.pending_chord = None;
            if is_esc {
                return VimKeyOutcome::Action(VimAction::ClosePopover);
            }
            if self.mode == VimMode::Normal {
                let v = &bcfg.vim;
                if let Some(ch) = raw_ch {
                    let ch_s = ch.to_string();
                    if ch_s == v.close || ch == '?' {
                        return VimKeyOutcome::Action(VimAction::ClosePopover);
                    }
                    if ch_s == v.down || (ctrl && (ch == 'j' || ch == 'n')) {
                        return VimKeyOutcome::Action(VimAction::MoveDown(1));
                    }
                    if ch_s == v.up || (ctrl && (ch == 'k' || ch == 'p')) {
                        return VimKeyOutcome::Action(VimAction::MoveUp(1));
                    }
                    if ch_s == v.bottom {
                        return VimKeyOutcome::Action(VimAction::JumpBottom);
                    }
                    if ch_s == v.top {
                        return VimKeyOutcome::Action(VimAction::JumpTop);
                    }
                }
                match key {
                    Key::Named(Named::ArrowDown) => {
                        return VimKeyOutcome::Action(VimAction::MoveDown(1));
                    }
                    Key::Named(Named::ArrowUp) => {
                        return VimKeyOutcome::Action(VimAction::MoveUp(1));
                    }
                    Key::Named(Named::Enter) => {
                        return VimKeyOutcome::Action(VimAction::ActivateFocused);
                    }
                    _ => {}
                }
            }
            return VimKeyOutcome::Ignored;
        }

        // --- B. INSERT MODE (typing inside text inputs) ---
        if self.mode == VimMode::Insert {
            self.pending_chord = None;
            if is_esc {
                self.mode = VimMode::Normal;
                return VimKeyOutcome::Action(VimAction::ExitInsert);
            }
            if ctrl {
                if let Some(ch) = raw_ch {
                    let lc = ch.to_ascii_lowercase();
                    if matches!(lc, 'j' | 'n' | 'k' | 'p') {
                        self.mode = VimMode::Normal;
                        return VimKeyOutcome::Action(VimAction::ExitInsert);
                    }
                }
            }
            return VimKeyOutcome::Ignored;
        }

        // --- C. NORMAL MODE: ESC & CTRL SHORTCUTS ---
        if is_esc {
            self.pending_chord = None;
            if detail_open {
                return VimKeyOutcome::Action(VimAction::CloseDetailOrDrawer);
            }
            if bcfg.esc_to_close {
                return VimKeyOutcome::Action(VimAction::CloseDrawer);
            }
            return VimKeyOutcome::Ignored;
        }

        if ctrl {
            self.pending_chord = None;
            if let Some(ch) = raw_ch {
                return match ch.to_ascii_lowercase() {
                    'd' => VimKeyOutcome::Action(VimAction::MoveDown(6)),
                    'u' => VimKeyOutcome::Action(VimAction::MoveUp(6)),
                    'j' | 'n' => VimKeyOutcome::Action(VimAction::MoveDown(1)),
                    'k' | 'p' => VimKeyOutcome::Action(VimAction::MoveUp(1)),
                    _ => VimKeyOutcome::Ignored,
                };
            }
            return VimKeyOutcome::Ignored;
        }

        match key {
            Key::Named(Named::Enter) => {
                self.pending_chord = None;
                return VimKeyOutcome::Action(VimAction::ActivateFocused);
            }
            Key::Named(Named::ArrowDown) => {
                self.pending_chord = None;
                return VimKeyOutcome::Action(VimAction::MoveDown(1));
            }
            Key::Named(Named::ArrowUp) => {
                self.pending_chord = None;
                return VimKeyOutcome::Action(VimAction::MoveUp(1));
            }
            Key::Named(Named::ArrowLeft) => {
                self.pending_chord = None;
                return VimKeyOutcome::Action(VimAction::MoveLeft);
            }
            Key::Named(Named::ArrowRight) => {
                self.pending_chord = None;
                return VimKeyOutcome::Action(VimAction::MoveRight);
            }
            _ => {}
        }

        // --- D. NORMAL MODE: SINGLE-KEY & 2-KEY CHORD DISPATCH ---
        let Some(ch) = raw_ch.filter(|c| !c.is_control()) else {
            self.pending_chord = None;
            return VimKeyOutcome::Ignored;
        };

        let prev_char = self.pending_chord.take().and_then(|(pc, ts)| {
            if now.saturating_duration_since(ts).as_millis() <= 500 {
                Some(pc)
            } else {
                None
            }
        });

        let v = &bcfg.vim;
        let candidates: [(&str, VimAction); 14] = [
            (&v.down, VimAction::MoveDown(1)),
            (&v.up, VimAction::MoveUp(1)),
            (&v.left, VimAction::MoveLeft),
            (&v.right, VimAction::MoveRight),
            (&v.pane_left, VimAction::JumpPane(PaneDir::Left)),
            (&v.pane_right, VimAction::JumpPane(PaneDir::Right)),
            (&v.next_tab, VimAction::StepTab(1)),
            (&v.prev_tab, VimAction::StepTab(-1)),
            (&v.top, VimAction::JumpTop),
            (&v.bottom, VimAction::JumpBottom),
            (&v.search, VimAction::FocusSearch),
            (&v.insert, VimAction::EnterInsert),
            (&v.context_menu, VimAction::OpenContextMenu),
            (&v.close, VimAction::CloseDrawer),
        ];

        let mut matched: Option<VimAction> = None;
        if let Some(pc) = prev_char {
            let two = format!("{}{}", pc, ch);
            for (bind, act) in &candidates {
                if *bind == two {
                    matched = Some(*act);
                    break;
                }
            }
        }

        if matched.is_none() {
            let one = ch.to_string();
            for (bind, act) in &candidates {
                if *bind == one {
                    matched = Some(*act);
                    break;
                }
            }
            if matched.is_none() {
                let starts_chord = candidates.iter().any(|(bind, _)| {
                    let mut chars = bind.chars();
                    chars.next() == Some(ch) && chars.next().is_some() && chars.next().is_none()
                });
                if starts_chord {
                    self.pending_chord = Some((ch, now));
                    return VimKeyOutcome::ChordPending;
                }
            }
        }

        if let Some(act) = matched {
            return VimKeyOutcome::Action(act);
        }

        if ch == '?' {
            return VimKeyOutcome::Action(VimAction::ToggleHelp);
        }

        VimKeyOutcome::Ignored
    }
}

fn extract_digit_index(key: &Key) -> Option<usize> {
    if let Key::Character(s) = key {
        let mut chars = s.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            if ('1'..='9').contains(&c) {
                return Some((c as usize) - ('1' as usize));
            }
        }
    }
    None
}

fn extract_char(key: &Key, modified_key: &Key, text: Option<&str>) -> Option<char> {
    if let Some(t) = text {
        let mut chars = t.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            if !c.is_control() {
                return Some(c);
            }
        }
    }
    if let Key::Character(s) = modified_key {
        let mut chars = s.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return Some(c);
        }
    }
    if let Key::Character(s) = key {
        let mut chars = s.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return Some(c);
        }
    }
    None
}

/// 2D pane neighbor resolver matching parent `lily-dashboard`'s half-plane geometry scoring.
pub fn resolve_neighbor_pane(
    cur: VimPane,
    dir: PaneDir,
    panes: &[(VimPane, ResolvedRect)],
) -> Option<VimPane> {
    let (_, cur_r) = panes.iter().find(|(p, _)| *p == cur)?;
    let cur_cx = cur_r.x as f64 + cur_r.w as f64 * 0.5;
    let cur_cy = cur_r.y as f64 + cur_r.h as f64 * 0.5;
    let mut best: Option<(VimPane, f64)> = None;

    for &(pane, r) in panes {
        if pane == cur {
            continue;
        }
        let cx = r.x as f64 + r.w as f64 * 0.5;
        let cy = r.y as f64 + r.h as f64 * 0.5;
        let (in_half_plane, primary_gap, ortho_dist) = match dir {
            PaneDir::Left => (
                cx < cur_cx - 4.0,
                (cur_r.x - (r.x + r.w)).max(0) as f64 + (cur_cx - cx) * 0.01,
                (cy - cur_cy).abs(),
            ),
            PaneDir::Right => (
                cx > cur_cx + 4.0,
                (r.x - (cur_r.x + cur_r.w)).max(0) as f64 + (cx - cur_cx) * 0.01,
                (cy - cur_cy).abs(),
            ),
            PaneDir::Up => (
                cy < cur_cy - 4.0,
                (cur_r.y - (r.y + r.h)).max(0) as f64 + (cur_cy - cy) * 0.01,
                (cx - cur_cx).abs(),
            ),
            PaneDir::Down => (
                cy > cur_cy + 4.0,
                (r.y - (cur_r.y + cur_r.h)).max(0) as f64 + (cy - cur_cy) * 0.01,
                (cx - cur_cx).abs(),
            ),
        };
        if !in_half_plane {
            continue;
        }
        let score = primary_gap + 2.5 * ortho_dist;
        if best.map(|(_, bs)| score < bs).unwrap_or(true) {
            best = Some((pane, score));
        }
    }

    best.map(|(p, _)| p)
}

#[allow(clippy::too_many_arguments)]
pub fn view_help_popover<'a, M: Clone + 'a>(
    tokens: &'a StyleTokens,
    v: &VimBindsConfig,
    on_close: M,
    shaders_active: bool,
    backdrop: Option<&BackdropShader>,
    overlay: Option<&OverlayShader>,
    slot: usize,
) -> Element<'a, M> {
    let pairs: [(String, &str); 11] = [
        (format!("{} / {}", v.down, v.up), "Move Down / Up"),
        (format!("{} / {}", v.left, v.right), "Step Left / Right"),
        (
            format!("{} / {}", v.pane_left, v.pane_right),
            "Jump Pane ◂ / ▸",
        ),
        (
            format!("{} / {}", v.next_tab, v.prev_tab),
            "Next / Prev Tab",
        ),
        (format!("{} / {}", v.top, v.bottom), "Jump Top / Bottom"),
        ("Ctrl+d / Ctrl+u".to_string(), "Half-Page Scroll"),
        (
            format!("{} / {}", v.search, v.insert),
            "Search / Insert (INS)",
        ),
        ("Ctrl+j / Ctrl+k".to_string(), "Exit INS → NRM"),
        ("Esc / Ctrl+[".to_string(), "Exit INS / Close"),
        (v.context_menu.clone(), "Context Menu"),
        (format!("{} / ?", v.close), "Close Drawer / Help"),
    ];

    let mut col = column![
        row![
            section_header(tokens, "VIM NAVIGATION CHEAT-SHEET"),
            Space::new().width(Length::Fill),
            line_del_btn(tokens, "×", on_close),
        ]
        .align_y(Alignment::Center),
    ]
    .spacing(6);

    for (keys_str, desc) in pairs {
        col = col.push(
            row![
                kbd_pill(tokens, keys_str),
                Space::new().width(Length::Fill),
                text(desc).size(tokens.fs(13.0)).color(tokens.fg_main()),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
    }

    wrap_popover_with_style_shaders(
        col.into(),
        tokens.context_menu_frame_style(),
        8,
        316.0,
        slot,
        shaders_active,
        tokens,
        backdrop,
        overlay,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn char_key(s: &str) -> Key {
        Key::Character(s.into())
    }

    #[test]
    fn tab_jump_works_with_ctrl_or_alt() {
        let mut st = VimState::new();
        let mut cfg = BindingsConfig::default();
        cfg.tab_jump_mod = "ctrl".into();
        let now = Instant::now();

        let out = st.handle_key(
            &char_key("3"),
            &char_key("3"),
            Modifiers::CTRL,
            Some("3"),
            now,
            &cfg,
            true,
            false,
            false,
        );
        assert_eq!(out, VimKeyOutcome::Action(VimAction::JumpTabIndex(2)));

        cfg.tab_jump_mod = "alt".into();
        let out_alt = st.handle_key(
            &char_key("1"),
            &char_key("1"),
            Modifiers::ALT,
            Some("1"),
            now,
            &cfg,
            true,
            false,
            false,
        );
        assert_eq!(out_alt, VimKeyOutcome::Action(VimAction::JumpTabIndex(0)));
    }

    #[test]
    fn normal_insert_transitions_and_gg_chord_with_shift() {
        let mut st = VimState::new();
        let mut cfg = BindingsConfig::default();
        cfg.vim.enabled = true;
        let t0 = Instant::now();

        // First 'g' starts chord
        let o1 = st.handle_key(
            &char_key("g"),
            &char_key("g"),
            Modifiers::empty(),
            Some("g"),
            t0,
            &cfg,
            true,
            false,
            false,
        );
        assert_eq!(o1, VimKeyOutcome::ChordPending);

        // Bare Shift key does not clear pending chord
        let o_shift = st.handle_key(
            &Key::Named(Named::Shift),
            &Key::Named(Named::Shift),
            Modifiers::SHIFT,
            None,
            t0 + Duration::from_millis(50),
            &cfg,
            true,
            false,
            false,
        );
        assert_eq!(o_shift, VimKeyOutcome::Ignored);
        assert!(st.pending_chord.is_some());

        // Second 'g' completes JumpTop
        let o2 = st.handle_key(
            &char_key("g"),
            &char_key("g"),
            Modifiers::empty(),
            Some("g"),
            t0 + Duration::from_millis(120),
            &cfg,
            true,
            false,
            false,
        );
        assert_eq!(o2, VimKeyOutcome::Action(VimAction::JumpTop));

        // '/' enters search, 'Esc' exits Insert -> Normal
        let o_search = st.handle_key(
            &char_key("/"),
            &char_key("/"),
            Modifiers::empty(),
            Some("/"),
            t0 + Duration::from_millis(200),
            &cfg,
            true,
            false,
            false,
        );
        assert_eq!(o_search, VimKeyOutcome::Action(VimAction::FocusSearch));
        st.mode = VimMode::Insert;

        // While in Insert, typing 'q' is ignored by Vim engine so text_input receives it
        let o_typing = st.handle_key(
            &char_key("q"),
            &char_key("q"),
            Modifiers::empty(),
            Some("q"),
            t0 + Duration::from_millis(240),
            &cfg,
            true,
            false,
            false,
        );
        assert_eq!(o_typing, VimKeyOutcome::Ignored);

        // Esc exits Insert to Normal
        let o_esc = st.handle_key(
            &Key::Named(Named::Escape),
            &Key::Named(Named::Escape),
            Modifiers::empty(),
            None,
            t0 + Duration::from_millis(300),
            &cfg,
            true,
            false,
            false,
        );
        assert_eq!(o_esc, VimKeyOutcome::Action(VimAction::ExitInsert));
        assert_eq!(st.mode, VimMode::Normal);

        // 'm' opens context menu, 'q' closes drawer
        let o_m = st.handle_key(
            &char_key("m"),
            &char_key("m"),
            Modifiers::empty(),
            Some("m"),
            t0 + Duration::from_millis(350),
            &cfg,
            true,
            false,
            false,
        );
        assert_eq!(o_m, VimKeyOutcome::Action(VimAction::OpenContextMenu));

        let o_q = st.handle_key(
            &char_key("q"),
            &char_key("q"),
            Modifiers::empty(),
            Some("q"),
            t0 + Duration::from_millis(400),
            &cfg,
            true,
            false,
            false,
        );
        assert_eq!(o_q, VimKeyOutcome::Action(VimAction::CloseDrawer));
    }

    #[test]
    fn custom_vim_binds_and_2d_neighbor_panes() {
        let mut st = VimState::new();
        let mut cfg = BindingsConfig::default();
        cfg.vim.enabled = true;
        cfg.vim.next_tab = "n".into();
        cfg.vim.top = "tt".into();
        let t0 = Instant::now();

        let o_n = st.handle_key(
            &char_key("n"),
            &char_key("n"),
            Modifiers::empty(),
            Some("n"),
            t0,
            &cfg,
            true,
            false,
            false,
        );
        assert_eq!(o_n, VimKeyOutcome::Action(VimAction::StepTab(1)));

        let _ = st.handle_key(
            &char_key("t"),
            &char_key("t"),
            Modifiers::empty(),
            Some("t"),
            t0,
            &cfg,
            true,
            false,
            false,
        );
        let o_tt = st.handle_key(
            &char_key("t"),
            &char_key("t"),
            Modifiers::empty(),
            Some("t"),
            t0 + Duration::from_millis(600), // expired (> 500ms) -> starts new chord
            &cfg,
            true,
            false,
            false,
        );
        assert_eq!(o_tt, VimKeyOutcome::ChordPending);

        // 2D neighbor geometry (left-docked layout: NavRail -> MainPanel -> DetailPane)
        let panes = vec![
            (
                VimPane::NavRail,
                ResolvedRect {
                    x: 12,
                    y: 68,
                    w: 148,
                    h: 900,
                },
            ),
            (
                VimPane::MainPanel,
                ResolvedRect {
                    x: 172,
                    y: 68,
                    w: 400,
                    h: 900,
                },
            ),
            (
                VimPane::DetailPane,
                ResolvedRect {
                    x: 584,
                    y: 68,
                    w: 400,
                    h: 900,
                },
            ),
        ];
        assert_eq!(
            resolve_neighbor_pane(VimPane::NavRail, PaneDir::Right, &panes),
            Some(VimPane::MainPanel)
        );
        assert_eq!(
            resolve_neighbor_pane(VimPane::MainPanel, PaneDir::Right, &panes),
            Some(VimPane::DetailPane)
        );
        assert_eq!(
            resolve_neighbor_pane(VimPane::DetailPane, PaneDir::Left, &panes),
            Some(VimPane::MainPanel)
        );
    }
}
