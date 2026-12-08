#![allow(dead_code)]

//! Pure-Rust CSS subset parser & cascade resolver for Lily Dashboard style packages.
//!
//! Supports:
//! - All 17 live `@define-color` variables (`@bg_main`, `@bg_pill`, `@bg_recessed`,
//!   `@bg_contrast`, `@fg_main`, `@fg_muted`, `@accent`, `@accent2`, `@selection`,
//!   `@accent_15`, `@accent_24`, `@accent_38`, `@accent_55`, `@fg_04`, `@fg_06`, `@fg_08`,
//!   `@fg_15`) plus custom `@define-color name expr;` inside `.css` files.
//! - `#RGB`, `#RGBA`, `#RRGGBB`, `#RRGGBBAA`, `rgb(...)`, `rgba(...)`, `alpha(c, a)`,
//!   `transparent`, `white`, `black`.
//! - Semantic classes (`.dash-box`, `.layout-block`, `.plan-detail-pane`, `.sys-card`,
//!   `.fav-item-btn`, `.primary-btn`, `.plan-fmt-btn`, `.plan-close-btn`,
//!   `.plan-line-del-btn`, `.plan-delete-menu-btn`, `.sidebar-nav-btn`,
//!   `.sidebar-stateful-pip`, `.power-btn`, `.ws-pill-btn`, `.top-tool-btn`,
//!   `.floating-surface`, etc.) and pseudo/modifier states (`:hover`, `:focus`,
//!   `:focus-within`, `:active`, `.active`, `.selected`, `.pinned`, `.armed`,
//!   `.loaded`, `.unloaded`).
//! - Properties: `background-color`, `background`, `background-image` (`linear-gradient`,
//!   `repeating-linear-gradient`, `url(...)`, `none`), `color`, `border`, `border-top`,
//!   `border-right`, `border-bottom`, `border-left`, `border-color`, per-side
//!   `border-*-color`, `border-width`, `border-radius` (1–4 corners), `box-shadow`
//!   (outer glow and `inset`), `padding` (1–4 sides + per-side), `opacity`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use iced::gradient::{ColorStop, Linear};
use iced::{font, Background, Color, Gradient, Padding, Radians};

#[derive(Clone, Debug, PartialEq)]
pub struct CssPalette {
    pub bg_main: Color,
    pub bg_pill: Color,
    pub bg_recessed: Color,
    pub bg_contrast: Color,
    pub fg_main: Color,
    pub fg_muted: Color,
    pub accent: Color,
    pub accent2: Color,
    pub selection: Color,
}

impl Default for CssPalette {
    fn default() -> Self {
        Self {
            bg_main: Color::from_rgba8(0x1c, 0x16, 0x1e, 1.0),
            bg_pill: Color::from_rgba8(0x2a, 0x20, 0x2d, 1.0),
            bg_recessed: Color::from_rgba8(0x14, 0x0f, 0x16, 1.0),
            bg_contrast: Color::from_rgba8(0x11, 0x0d, 0x13, 1.0),
            fg_main: Color::from_rgba8(0xfe, 0xe4, 0xff, 1.0),
            fg_muted: Color::from_rgba8(0xb9, 0x9e, 0xc0, 1.0),
            accent: Color::from_rgba8(0xe9, 0x75, 0xca, 1.0),
            accent2: Color::from_rgba8(0xff, 0xc2, 0xff, 1.0),
            selection: Color::from_rgba8(0xbf, 0x40, 0xa1, 1.0),
        }
    }
}

impl CssPalette {
    pub fn define_map(&self) -> HashMap<String, Color> {
        let mut m = HashMap::with_capacity(20);
        m.insert("bg_main".to_string(), self.bg_main);
        m.insert("bg_pill".to_string(), self.bg_pill);
        m.insert("bg_recessed".to_string(), self.bg_recessed);
        m.insert("bg_contrast".to_string(), self.bg_contrast);
        m.insert("fg_main".to_string(), self.fg_main);
        m.insert("fg_muted".to_string(), self.fg_muted);
        m.insert("accent".to_string(), self.accent);
        m.insert("accent2".to_string(), self.accent2);
        m.insert("magenta".to_string(), self.accent2);
        m.insert("selection".to_string(), self.selection);
        m.insert("accent_15".to_string(), with_alpha(self.accent, 0.15));
        m.insert("accent_24".to_string(), with_alpha(self.accent, 0.24));
        m.insert("accent_38".to_string(), with_alpha(self.accent, 0.38));
        m.insert("accent_55".to_string(), with_alpha(self.accent, 0.55));
        m.insert("fg_04".to_string(), with_alpha(self.fg_main, 0.04));
        m.insert("fg_06".to_string(), with_alpha(self.fg_main, 0.06));
        m.insert("fg_08".to_string(), with_alpha(self.fg_main, 0.08));
        m.insert("fg_15".to_string(), with_alpha(self.fg_main, 0.15));
        m
    }
}

#[inline]
pub fn with_alpha(c: Color, alpha: f32) -> Color {
    Color {
        a: (c.a * alpha).clamp(0.0, 1.0),
        ..c
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WidgetState {
    pub hover: bool,
    pub active: bool,
    pub selected: bool,
    pub pinned: bool,
    pub armed: bool,
    pub loaded: bool,
    pub unloaded: bool,
    pub focused: bool,
}

impl WidgetState {
    pub fn has_class_or_pseudo(&self, name: &str) -> bool {
        match name {
            "hover" => self.hover,
            "active" => self.active,
            "selected" => self.selected,
            "pinned" => self.pinned,
            "armed" => self.armed,
            "loaded" => self.loaded,
            "unloaded" => self.unloaded,
            "focus" | "focused" | "focus-within" => self.focused,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CssSideBorder {
    pub width: f32,
    pub color: Color,
}

impl Default for CssSideBorder {
    fn default() -> Self {
        Self {
            width: 0.0,
            color: Color::TRANSPARENT,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CssCornerRadii {
    pub top_left: f32,
    pub top_right: f32,
    pub bottom_right: f32,
    pub bottom_left: f32,
}

impl CssCornerRadii {
    pub fn uniform(v: f32) -> Self {
        Self {
            top_left: v,
            top_right: v,
            bottom_right: v,
            bottom_left: v,
        }
    }

    pub fn to_array(self) -> [f32; 4] {
        [
            self.top_left,
            self.top_right,
            self.bottom_right,
            self.bottom_left,
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CssShadow {
    pub inset: bool,
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CssGradient {
    pub angle_deg: f32,
    pub stops: Vec<(Color, Option<f32>)>,
}

impl CssGradient {
    pub fn to_iced_background(&self, opacity: f32) -> Background {
        let mut linear = Linear::new(Radians(self.angle_deg.to_radians()));
        let n = self.stops.len();
        if n == 0 {
            return Background::Color(Color::TRANSPARENT);
        }
        let mut resolved = Vec::with_capacity(n.min(8));
        for (idx, (col, pos)) in self.stops.iter().take(8).enumerate() {
            let offset = pos.unwrap_or_else(|| {
                if n <= 1 {
                    0.0
                } else {
                    idx as f32 / (n - 1) as f32
                }
            });
            resolved.push(ColorStop {
                offset: offset.clamp(0.0, 1.0),
                color: with_alpha(*col, opacity),
            });
        }
        linear = linear.add_stops(resolved);
        Background::Gradient(Gradient::Linear(linear))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResolvedCssStyle {
    pub background_color: Option<Color>,
    pub background_gradient: Option<CssGradient>,
    pub background_image_path: Option<PathBuf>,
    pub color: Option<Color>,
    pub border_top: Option<CssSideBorder>,
    pub border_right: Option<CssSideBorder>,
    pub border_bottom: Option<CssSideBorder>,
    pub border_left: Option<CssSideBorder>,
    pub border_radius: Option<CssCornerRadii>,
    pub shadows: Option<Vec<CssShadow>>,
    pub padding: Option<Padding>,
    pub opacity: Option<f32>,
    pub font_weight: Option<font::Weight>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct DeclarationBlock {
    background_color: Option<Color>,
    background_gradient: Option<Option<CssGradient>>,
    background_image_path: Option<Option<PathBuf>>,
    color: Option<Color>,
    border_all: Option<CssSideBorder>,
    border_top: Option<CssSideBorder>,
    border_right: Option<CssSideBorder>,
    border_bottom: Option<CssSideBorder>,
    border_left: Option<CssSideBorder>,
    border_color_all: Option<Color>,
    border_top_color: Option<Color>,
    border_right_color: Option<Color>,
    border_bottom_color: Option<Color>,
    border_left_color: Option<Color>,
    border_width_all: Option<[f32; 4]>,
    border_radius: Option<CssCornerRadii>,
    shadows: Option<Vec<CssShadow>>,
    padding_top: Option<f32>,
    padding_right: Option<f32>,
    padding_bottom: Option<f32>,
    padding_left: Option<f32>,
    opacity: Option<f32>,
    font_weight: Option<font::Weight>,
}

#[derive(Clone, Debug, PartialEq)]
struct SimpleSelector {
    element: Option<String>,
    classes: Vec<String>,
    pseudos: Vec<String>,
}

impl SimpleSelector {
    fn is_empty(&self) -> bool {
        self.element.is_none() && self.classes.is_empty() && self.pseudos.is_empty()
    }

    fn specificity(&self) -> u32 {
        let mut s = 0u32;
        if self.element.is_some() {
            s += 1;
        }
        s += (self.classes.len() as u32) * 10;
        s += (self.pseudos.len() as u32) * 10;
        s
    }

    fn matches(&self, element: Option<&str>, classes: &[&str], state: WidgetState) -> bool {
        if let Some(ref req_el) = self.element {
            match element {
                Some(el) if el.eq_ignore_ascii_case(req_el) => {}
                _ => return false,
            }
        }
        for cls in &self.classes {
            let in_classes = classes.iter().any(|c| c.eq_ignore_ascii_case(cls));
            let in_state = state.has_class_or_pseudo(&cls.to_ascii_lowercase());
            if !in_classes && !in_state {
                return false;
            }
        }
        for p in &self.pseudos {
            if !state.has_class_or_pseudo(&p.to_ascii_lowercase()) {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Debug)]
struct CssRule {
    chain: Vec<SimpleSelector>,
    specificity: u32,
    order: usize,
    decls: DeclarationBlock,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StyleSheet {
    pub style_name: Option<String>,
    pub defines: HashMap<String, Color>,
    rules: Vec<CssRuleStub>,
}

#[derive(Clone, Debug, PartialEq)]
struct CssRuleStub {
    chain: Vec<SimpleSelector>,
    specificity: u32,
    order: usize,
    decls: DeclarationBlock,
}

impl StyleSheet {
    pub fn empty(palette: &CssPalette) -> Self {
        Self {
            style_name: None,
            defines: palette.define_map(),
            rules: Vec::new(),
        }
    }

    pub fn parse(raw: &str, palette: &CssPalette, style_dir: Option<&Path>) -> Self {
        let mut defines = palette.define_map();
        let style_name = extract_style_name_comment(raw);
        let stripped = strip_css_comments(raw);
        let mut rules = Vec::new();
        let mut order = 0usize;

        let bytes = stripped.as_bytes();
        let mut idx = 0usize;
        let len = bytes.len();

        while idx < len {
            idx = skip_ws(bytes, idx);
            if idx >= len {
                break;
            }

            if bytes[idx] == b'@' {
                let at_start = idx;
                // Find either ';' or '{' at top level
                let mut found_brace = None;
                let mut found_semi = None;
                let mut paren_depth = 0usize;
                let mut in_quote: Option<u8> = None;
                let mut j = idx;
                while j < len {
                    let b = bytes[j];
                    if let Some(q) = in_quote {
                        if b == q && (j == 0 || bytes[j - 1] != b'\\') {
                            in_quote = None;
                        }
                        j += 1;
                        continue;
                    }
                    match b {
                        b'"' | b'\'' => in_quote = Some(b),
                        b'(' => paren_depth += 1,
                        b')' => paren_depth = paren_depth.saturating_sub(1),
                        b';' if paren_depth == 0 => {
                            found_semi = Some(j);
                            break;
                        }
                        b'{' if paren_depth == 0 => {
                            found_brace = Some(j);
                            break;
                        }
                        _ => {}
                    }
                    j += 1;
                }

                if let Some(semi) = found_semi {
                    let stmt = stripped[at_start..semi].trim();
                    if let Some(rest) = stmt.strip_prefix("@define-color") {
                        let rest = rest.trim();
                        if let Some((name, val)) = split_first_ws(rest) {
                            if let Some(c) = parse_color(val.trim(), &defines) {
                                defines.insert(name.trim().to_string(), c);
                            }
                        }
                    }
                    idx = semi + 1;
                    continue;
                } else if let Some(brace) = found_brace {
                    idx = skip_balanced_braces(bytes, brace);
                    continue;
                } else {
                    break;
                }
            }

            // Regular rule: selector_list { declarations }
            let sel_start = idx;
            let mut brace_pos = None;
            let mut in_quote: Option<u8> = None;
            while idx < len {
                let b = bytes[idx];
                if let Some(q) = in_quote {
                    if b == q && (idx == 0 || bytes[idx - 1] != b'\\') {
                        in_quote = None;
                    }
                    idx += 1;
                    continue;
                }
                match b {
                    b'"' | b'\'' => in_quote = Some(b),
                    b'{' => {
                        brace_pos = Some(idx);
                        break;
                    }
                    b'}' => {
                        // Stray closing brace, skip it
                        idx += 1;
                        break;
                    }
                    _ => {}
                }
                idx += 1;
            }

            let Some(open_brace) = brace_pos else {
                continue;
            };
            let close_brace = find_matching_brace(bytes, open_brace);
            let sel_raw = stripped[sel_start..open_brace].trim();
            let body_end = close_brace.unwrap_or(len);
            let body_raw = &stripped[open_brace + 1..body_end];
            idx = close_brace.map(|c| c + 1).unwrap_or(len);

            if sel_raw.is_empty() {
                continue;
            }

            let decls = parse_declaration_block(body_raw, &defines, style_dir);
            for raw_sel in split_top_level(sel_raw, ',') {
                if let Some(chain) = parse_selector_chain(raw_sel.trim()) {
                    let specificity: u32 = chain.iter().map(|s| s.specificity()).sum();
                    rules.push(CssRuleStub {
                        chain,
                        specificity,
                        order,
                        decls: decls.clone(),
                    });
                    order += 1;
                }
            }
        }

        Self {
            style_name,
            defines,
            rules,
        }
    }

    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    pub fn resolve(&self, classes: &[&str], state: WidgetState) -> ResolvedCssStyle {
        self.resolve_with_context(None, classes, &[], state)
    }

    pub fn resolve_with_context(
        &self,
        element: Option<&str>,
        classes: &[&str],
        ancestors: &[(&[&str], WidgetState)],
        state: WidgetState,
    ) -> ResolvedCssStyle {
        let elem_ancestors: Vec<(Option<&str>, &[&str], WidgetState)> = ancestors
            .iter()
            .map(|(cls, st)| (None, *cls, *st))
            .collect();
        self.resolve_with_element_ancestors(element, classes, &elem_ancestors, state)
    }

    fn resolve_with_element_ancestors(
        &self,
        element: Option<&str>,
        classes: &[&str],
        ancestors: &[(Option<&str>, &[&str], WidgetState)],
        state: WidgetState,
    ) -> ResolvedCssStyle {
        let mut matched: Vec<&CssRuleStub> = self
            .rules
            .iter()
            .filter(|rule| rule_matches(rule, element, classes, ancestors, state))
            .collect();

        matched.sort_by_key(|r| (r.specificity, r.order));

        let mut out = ResolvedCssStyle::default();
        for rule in matched {
            apply_declarations(&mut out, &rule.decls);
        }
        out
    }

    /// Resolves a button/widget plus descendant `label` / `.power-btn-lbl` text color & weight overrides
    /// (e.g. `.sidebar-nav-btn.selected label { color: @accent2; }`).
    pub fn resolve_interactive(
        &self,
        classes: &[&str],
        state: WidgetState,
    ) -> ResolvedCssStyle {
        let mut base = self.resolve_with_element_ancestors(Some("button"), classes, &[], state);
        let ancestor = [(Some("button"), classes, state)];
        let label_style = self.resolve_with_element_ancestors(
            Some("label"),
            &[],
            &ancestor,
            WidgetState::default(),
        );
        let power_lbl_style = self.resolve_with_element_ancestors(
            None,
            &["power-btn-lbl"],
            &ancestor,
            WidgetState::default(),
        );
        if let Some(c) = power_lbl_style.color.or(label_style.color) {
            base.color = Some(c);
        }
        if let Some(w) = power_lbl_style.font_weight.or(label_style.font_weight) {
            base.font_weight = Some(w);
        }
        base
    }

    /// Resolves `.sidebar-stateful-pip` with optional parent `.sidebar-nav-btn` context.
    pub fn resolve_pip(
        &self,
        loaded: bool,
        nav_selected: bool,
        nav_hovered: bool,
    ) -> ResolvedCssStyle {
        let pip_state = WidgetState {
            loaded,
            unloaded: !loaded,
            ..WidgetState::default()
        };
        let nav_state = WidgetState {
            selected: nav_selected,
            hover: nav_hovered,
            ..WidgetState::default()
        };
        let classes: &[&str] = if loaded {
            &["sidebar-stateful-pip", "loaded"]
        } else {
            &["sidebar-stateful-pip", "unloaded"]
        };
        self.resolve_with_context(None, classes, &[(&["sidebar-nav-btn"], nav_state)], pip_state)
    }
}

fn rule_matches(
    rule: &CssRuleStub,
    element: Option<&str>,
    classes: &[&str],
    ancestors: &[(Option<&str>, &[&str], WidgetState)],
    state: WidgetState,
) -> bool {
    let Some(last) = rule.chain.last() else {
        return false;
    };
    if !last.matches(element, classes, state) {
        return false;
    }
    if rule.chain.len() == 1 {
        return true;
    }
    // Check ancestor selectors right-to-left against provided ancestors
    let mut anc_idx = ancestors.len();
    for sel in rule.chain[..rule.chain.len() - 1].iter().rev() {
        let mut found = false;
        while anc_idx > 0 {
            anc_idx -= 1;
            let (anc_el, anc_classes, anc_state) = ancestors[anc_idx];
            if sel.matches(anc_el, anc_classes, anc_state) {
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
    }
    true
}

fn apply_declarations(out: &mut ResolvedCssStyle, d: &DeclarationBlock) {
    if let Some(c) = d.background_color {
        out.background_color = Some(c);
    }
    if let Some(ref g) = d.background_gradient {
        out.background_gradient = g.clone();
    }
    if let Some(ref p) = d.background_image_path {
        out.background_image_path = p.clone();
    }
    if let Some(c) = d.color {
        out.color = Some(c);
    }
    if let Some(b) = d.border_all {
        out.border_top = Some(b);
        out.border_right = Some(b);
        out.border_bottom = Some(b);
        out.border_left = Some(b);
    }
    if let Some(w) = d.border_width_all {
        let set_w = |slot: &mut Option<CssSideBorder>, width: f32| {
            let cur = slot.unwrap_or_default();
            *slot = Some(CssSideBorder {
                width,
                color: cur.color,
            });
        };
        set_w(&mut out.border_top, w[0]);
        set_w(&mut out.border_right, w[1]);
        set_w(&mut out.border_bottom, w[2]);
        set_w(&mut out.border_left, w[3]);
    }
    if let Some(c) = d.border_color_all {
        let set_c = |slot: &mut Option<CssSideBorder>| {
            let cur = slot.unwrap_or(CssSideBorder {
                width: 1.0,
                color: c,
            });
            *slot = Some(CssSideBorder {
                width: cur.width,
                color: c,
            });
        };
        set_c(&mut out.border_top);
        set_c(&mut out.border_right);
        set_c(&mut out.border_bottom);
        set_c(&mut out.border_left);
    }
    if let Some(b) = d.border_top {
        out.border_top = Some(b);
    }
    if let Some(b) = d.border_right {
        out.border_right = Some(b);
    }
    if let Some(b) = d.border_bottom {
        out.border_bottom = Some(b);
    }
    if let Some(b) = d.border_left {
        out.border_left = Some(b);
    }
    if let Some(c) = d.border_top_color {
        let cur = out.border_top.unwrap_or(CssSideBorder {
            width: 1.0,
            color: c,
        });
        out.border_top = Some(CssSideBorder {
            width: cur.width,
            color: c,
        });
    }
    if let Some(c) = d.border_right_color {
        let cur = out.border_right.unwrap_or(CssSideBorder {
            width: 1.0,
            color: c,
        });
        out.border_right = Some(CssSideBorder {
            width: cur.width,
            color: c,
        });
    }
    if let Some(c) = d.border_bottom_color {
        let cur = out.border_bottom.unwrap_or(CssSideBorder {
            width: 1.0,
            color: c,
        });
        out.border_bottom = Some(CssSideBorder {
            width: cur.width,
            color: c,
        });
    }
    if let Some(c) = d.border_left_color {
        let cur = out.border_left.unwrap_or(CssSideBorder {
            width: 1.0,
            color: c,
        });
        out.border_left = Some(CssSideBorder {
            width: cur.width,
            color: c,
        });
    }
    if let Some(r) = d.border_radius {
        out.border_radius = Some(r);
    }
    if let Some(ref s) = d.shadows {
        out.shadows = Some(s.clone());
    }
    if d.padding_top.is_some()
        || d.padding_right.is_some()
        || d.padding_bottom.is_some()
        || d.padding_left.is_some()
    {
        let mut cur = out.padding.unwrap_or(Padding::ZERO);
        if let Some(v) = d.padding_top {
            cur.top = v;
        }
        if let Some(v) = d.padding_right {
            cur.right = v;
        }
        if let Some(v) = d.padding_bottom {
            cur.bottom = v;
        }
        if let Some(v) = d.padding_left {
            cur.left = v;
        }
        out.padding = Some(cur);
    }
    if let Some(op) = d.opacity {
        out.opacity = Some(op.clamp(0.0, 1.0));
    }
    if let Some(w) = d.font_weight {
        out.font_weight = Some(w);
    }
}

fn parse_declaration_block(
    body: &str,
    defines: &HashMap<String, Color>,
    style_dir: Option<&Path>,
) -> DeclarationBlock {
    let mut decls = DeclarationBlock::default();
    for raw_decl in split_top_level(body, ';') {
        let decl = raw_decl.trim();
        if decl.is_empty() {
            continue;
        }
        let Some((prop_raw, val_raw)) = decl.split_once(':') else {
            continue;
        };
        let prop = prop_raw.trim().to_ascii_lowercase();
        let val = strip_important(val_raw.trim());
        if val.is_empty() {
            continue;
        }

        match prop.as_str() {
            "background-color" => {
                if val.eq_ignore_ascii_case("none") || val.eq_ignore_ascii_case("transparent") {
                    decls.background_color = Some(Color::TRANSPARENT);
                } else if let Some(c) = parse_color(val, defines) {
                    decls.background_color = Some(c);
                }
            }
            "background-image" => {
                parse_background_image(val, defines, style_dir, &mut decls);
            }
            "background" => {
                if val.eq_ignore_ascii_case("none") || val.eq_ignore_ascii_case("transparent") {
                    decls.background_color = Some(Color::TRANSPARENT);
                    decls.background_gradient = Some(None);
                    decls.background_image_path = Some(None);
                } else {
                    parse_background_image(val, defines, style_dir, &mut decls);
                    if decls.background_gradient.is_none() && decls.background_image_path.is_none()
                    {
                        if let Some(c) = parse_color(val, defines) {
                            decls.background_color = Some(c);
                            decls.background_gradient = Some(None);
                            decls.background_image_path = Some(None);
                        }
                    } else if let Some(last_tok) = split_ws_respecting_parens(val).last() {
                        if let Some(c) = parse_color(last_tok, defines) {
                            decls.background_color = Some(c);
                        }
                    }
                }
            }
            "color" => {
                if let Some(c) = parse_color(val, defines) {
                    decls.color = Some(c);
                }
            }
            "border" => {
                if let Some(b) = parse_border_shorthand(val, defines) {
                    decls.border_all = Some(b);
                }
            }
            "border-top" => {
                if let Some(b) = parse_border_shorthand(val, defines) {
                    decls.border_top = Some(b);
                }
            }
            "border-right" => {
                if let Some(b) = parse_border_shorthand(val, defines) {
                    decls.border_right = Some(b);
                }
            }
            "border-bottom" => {
                if let Some(b) = parse_border_shorthand(val, defines) {
                    decls.border_bottom = Some(b);
                }
            }
            "border-left" => {
                if let Some(b) = parse_border_shorthand(val, defines) {
                    decls.border_left = Some(b);
                }
            }
            "border-color" => {
                if let Some(c) = parse_color(val, defines) {
                    decls.border_color_all = Some(c);
                }
            }
            "border-top-color" => {
                if let Some(c) = parse_color(val, defines) {
                    decls.border_top_color = Some(c);
                }
            }
            "border-right-color" => {
                if let Some(c) = parse_color(val, defines) {
                    decls.border_right_color = Some(c);
                }
            }
            "border-bottom-color" => {
                if let Some(c) = parse_color(val, defines) {
                    decls.border_bottom_color = Some(c);
                }
            }
            "border-left-color" => {
                if let Some(c) = parse_color(val, defines) {
                    decls.border_left_color = Some(c);
                }
            }
            "border-width" => {
                if let Some(quad) = parse_four_lengths(val) {
                    decls.border_width_all = Some(quad);
                }
            }
            "border-radius" => {
                if let Some(r) = parse_border_radius(val) {
                    decls.border_radius = Some(r);
                }
            }
            "box-shadow" => {
                if let Some(shadows) = parse_box_shadows(val, defines) {
                    decls.shadows = Some(shadows);
                }
            }
            "padding" => {
                if let Some([t, r, b, l]) = parse_four_lengths(val) {
                    decls.padding_top = Some(t.max(0.0));
                    decls.padding_right = Some(r.max(0.0));
                    decls.padding_bottom = Some(b.max(0.0));
                    decls.padding_left = Some(l.max(0.0));
                }
            }
            "padding-top" => {
                if let Some(v) = parse_px_or_num(val) {
                    decls.padding_top = Some(v.max(0.0));
                }
            }
            "padding-right" => {
                if let Some(v) = parse_px_or_num(val) {
                    decls.padding_right = Some(v.max(0.0));
                }
            }
            "padding-bottom" => {
                if let Some(v) = parse_px_or_num(val) {
                    decls.padding_bottom = Some(v.max(0.0));
                }
            }
            "padding-left" => {
                if let Some(v) = parse_px_or_num(val) {
                    decls.padding_left = Some(v.max(0.0));
                }
            }
            "opacity" => {
                if let Ok(v) = val.parse::<f32>() {
                    if v.is_finite() {
                        decls.opacity = Some(v.clamp(0.0, 1.0));
                    }
                }
            }
            "font-weight" => {
                if let Some(w) = parse_font_weight(val) {
                    decls.font_weight = Some(w);
                }
            }
            _ => {}
        }
    }
    decls
}

fn parse_font_weight(raw: &str) -> Option<font::Weight> {
    let tok = raw.trim().to_ascii_lowercase();
    match tok.as_str() {
        "thin" | "100" => Some(font::Weight::Thin),
        "extralight" | "ultralight" | "200" => Some(font::Weight::ExtraLight),
        "light" | "300" => Some(font::Weight::Light),
        "normal" | "regular" | "400" => Some(font::Weight::Normal),
        "medium" | "500" => Some(font::Weight::Medium),
        "semibold" | "demibold" | "600" => Some(font::Weight::Semibold),
        "bold" | "bolder" | "700" => Some(font::Weight::Bold),
        "extrabold" | "ultrabold" | "800" => Some(font::Weight::ExtraBold),
        "black" | "heavy" | "900" => Some(font::Weight::Black),
        _ => None,
    }
}

fn parse_background_image(
    val: &str,
    defines: &HashMap<String, Color>,
    style_dir: Option<&Path>,
    decls: &mut DeclarationBlock,
) {
    if val.eq_ignore_ascii_case("none") {
        decls.background_gradient = Some(None);
        decls.background_image_path = Some(None);
        return;
    }

    for layer in split_top_level(val, ',') {
        let l = layer.trim();
        let lower = l.to_ascii_lowercase();
        if lower.starts_with("url(") && l.ends_with(')') {
            let inner = l[4..l.len() - 1]
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .trim();
            if !inner.is_empty() {
                let p = PathBuf::from(inner);
                let resolved = if p.is_absolute() {
                    p
                } else if let Some(dir) = style_dir {
                    dir.join(p)
                } else {
                    p
                };
                decls.background_image_path = Some(Some(resolved));
            }
        } else if (lower.starts_with("linear-gradient(")
            || lower.starts_with("repeating-linear-gradient("))
            && l.ends_with(')')
        {
            if let Some(grad) = parse_linear_gradient(l, defines) {
                if decls.background_gradient.is_none() {
                    decls.background_gradient = Some(Some(grad));
                }
            }
        }
    }
}

fn parse_linear_gradient(raw: &str, defines: &HashMap<String, Color>) -> Option<CssGradient> {
    let open = raw.find('(')?;
    if !raw.ends_with(')') {
        return None;
    }
    let inner = &raw[open + 1..raw.len() - 1];
    let parts: Vec<&str> = split_top_level(inner, ',')
        .into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }

    let mut angle_deg = 180.0_f32;
    let mut start_idx = 0usize;
    if let Some(a) = parse_gradient_direction(parts[0]) {
        angle_deg = a;
        start_idx = 1;
    }

    let mut stops = Vec::new();
    for part in &parts[start_idx..] {
        let tokens = split_ws_respecting_parens(part);
        if tokens.is_empty() {
            continue;
        }
        let Some(col) = parse_color(tokens[0], defines) else {
            continue;
        };
        let pos = tokens.get(1).and_then(|t| {
            let t = t.trim();
            if let Some(pct) = t.strip_suffix('%') {
                pct.trim().parse::<f32>().ok().map(|v| (v / 100.0).clamp(0.0, 1.0))
            } else {
                None
            }
        });
        stops.push((col, pos));
    }

    if stops.len() < 2 {
        return None;
    }
    Some(CssGradient { angle_deg, stops })
}

fn parse_gradient_direction(tok: &str) -> Option<f32> {
    let lower = tok.trim().to_ascii_lowercase();
    if let Some(deg) = lower.strip_suffix("deg") {
        return deg.trim().parse::<f32>().ok();
    }
    match lower.as_str() {
        "to top" => Some(0.0),
        "to top right" | "to right top" => Some(45.0),
        "to right" => Some(90.0),
        "to bottom right" | "to right bottom" => Some(135.0),
        "to bottom" => Some(180.0),
        "to bottom left" | "to left bottom" => Some(225.0),
        "to left" => Some(270.0),
        "to top left" | "to left top" => Some(315.0),
        _ => None,
    }
}

fn parse_border_shorthand(val: &str, defines: &HashMap<String, Color>) -> Option<CssSideBorder> {
    let trimmed = val.trim();
    if trimmed.eq_ignore_ascii_case("none") || trimmed == "0" || trimmed == "0px" {
        return Some(CssSideBorder {
            width: 0.0,
            color: Color::TRANSPARENT,
        });
    }
    let tokens = split_ws_respecting_parens(trimmed);
    let mut width: Option<f32> = None;
    let mut color: Option<Color> = None;
    let mut is_none_style = false;
    for tok in tokens {
        let lower = tok.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge"
        ) {
            continue;
        }
        if lower == "none" || lower == "hidden" {
            is_none_style = true;
            continue;
        }
        if width.is_none() {
            if let Some(w) = parse_px_or_num(tok) {
                width = Some(w.max(0.0));
                continue;
            }
        }
        if color.is_none() {
            if let Some(c) = parse_color(tok, defines) {
                color = Some(c);
            }
        }
    }
    if is_none_style && width.is_none() {
        return Some(CssSideBorder {
            width: 0.0,
            color: Color::TRANSPARENT,
        });
    }
    Some(CssSideBorder {
        width: width.unwrap_or(1.0),
        color: color.unwrap_or(Color::TRANSPARENT),
    })
}

fn parse_four_lengths(val: &str) -> Option<[f32; 4]> {
    let mut nums = Vec::with_capacity(4);
    for tok in split_ws_respecting_parens(val) {
        if let Some(n) = parse_px_or_num(tok) {
            nums.push(n);
        }
    }
    match nums.len() {
        1 => Some([nums[0], nums[0], nums[0], nums[0]]),
        2 => Some([nums[0], nums[1], nums[0], nums[1]]),
        3 => Some([nums[0], nums[1], nums[2], nums[1]]),
        4 => Some([nums[0], nums[1], nums[2], nums[3]]),
        _ => None,
    }
}

fn parse_border_radius(val: &str) -> Option<CssCornerRadii> {
    let [tl, tr, br, bl] = parse_four_lengths(val)?;
    Some(CssCornerRadii {
        top_left: tl.max(0.0),
        top_right: tr.max(0.0),
        bottom_right: br.max(0.0),
        bottom_left: bl.max(0.0),
    })
}

fn parse_box_shadows(val: &str, defines: &HashMap<String, Color>) -> Option<Vec<CssShadow>> {
    let trimmed = val.trim();
    if trimmed.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for item in split_top_level(trimmed, ',') {
        let part = item.trim();
        if part.is_empty() || part.eq_ignore_ascii_case("none") {
            continue;
        }
        let mut inset = false;
        let mut nums = Vec::new();
        let mut color: Option<Color> = None;
        for tok in split_ws_respecting_parens(part) {
            if tok.eq_ignore_ascii_case("inset") {
                inset = true;
            } else if let Some(n) = parse_px_or_num(tok) {
                nums.push(n);
            } else if color.is_none() {
                if let Some(c) = parse_color(tok, defines) {
                    color = Some(c);
                }
            }
        }
        if nums.len() >= 2 {
            out.push(CssShadow {
                inset,
                offset_x: nums[0],
                offset_y: nums[1],
                blur: nums.get(2).copied().unwrap_or(0.0).max(0.0),
                spread: nums.get(3).copied().unwrap_or(0.0),
                color: color.unwrap_or(Color::from_rgba(0.0, 0.0, 0.0, 0.45)),
            });
        }
    }
    Some(out)
}

pub fn parse_color(raw: &str, defines: &HashMap<String, Color>) -> Option<Color> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.eq_ignore_ascii_case("transparent") {
        return Some(Color::TRANSPARENT);
    }
    if s.eq_ignore_ascii_case("white") {
        return Some(Color::WHITE);
    }
    if s.eq_ignore_ascii_case("black") {
        return Some(Color::BLACK);
    }
    if let Some(var_name) = s.strip_prefix('@') {
        return defines.get(var_name.trim()).copied();
    }
    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex_color(hex);
    }

    let lower = s.to_ascii_lowercase();
    if lower.starts_with("alpha(") && s.ends_with(')') {
        let inner = &s[6..s.len() - 1];
        let parts = split_top_level(inner, ',');
        if parts.len() == 2 {
            let base = parse_color(parts[0], defines)?;
            let factor = parts[1].trim().parse::<f32>().ok()?;
            return Some(with_alpha(base, factor));
        }
        return None;
    }
    if lower.starts_with("rgba(") && s.ends_with(')') {
        let inner = &s[5..s.len() - 1];
        let parts = split_top_level(inner, ',');
        if parts.len() == 2 {
            // GTK allows rgba(@var, 0.5)
            let base = parse_color(parts[0], defines)?;
            let alpha = parse_alpha_component(parts[1])?;
            return Some(Color {
                a: alpha,
                ..base
            });
        }
        if parts.len() == 4 {
            let r = parse_rgb_component(parts[0])?;
            let g = parse_rgb_component(parts[1])?;
            let b = parse_rgb_component(parts[2])?;
            let a = parse_alpha_component(parts[3])?;
            return Some(Color::from_rgba(r, g, b, a));
        }
        return None;
    }
    if lower.starts_with("rgb(") && s.ends_with(')') {
        let inner = &s[4..s.len() - 1];
        let parts = split_top_level(inner, ',');
        if parts.len() == 3 {
            let r = parse_rgb_component(parts[0])?;
            let g = parse_rgb_component(parts[1])?;
            let b = parse_rgb_component(parts[2])?;
            return Some(Color::from_rgb(r, g, b));
        }
        return None;
    }
    None
}

fn parse_hex_color(hex: &str) -> Option<Color> {
    let h = hex.trim();
    match h.len() {
        3 => {
            let r = u8::from_str_radix(&h[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&h[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&h[2..3], 16).ok()? * 17;
            Some(Color::from_rgb8(r, g, b))
        }
        4 => {
            let r = u8::from_str_radix(&h[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&h[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&h[2..3], 16).ok()? * 17;
            let a = u8::from_str_radix(&h[3..4], 16).ok()? * 17;
            Some(Color::from_rgba8(r, g, b, a as f32 / 255.0))
        }
        6 => {
            let r = u8::from_str_radix(&h[0..2], 16).ok()?;
            let g = u8::from_str_radix(&h[2..4], 16).ok()?;
            let b = u8::from_str_radix(&h[4..6], 16).ok()?;
            Some(Color::from_rgb8(r, g, b))
        }
        8 => {
            let r = u8::from_str_radix(&h[0..2], 16).ok()?;
            let g = u8::from_str_radix(&h[2..4], 16).ok()?;
            let b = u8::from_str_radix(&h[4..6], 16).ok()?;
            let a = u8::from_str_radix(&h[6..8], 16).ok()?;
            Some(Color::from_rgba8(r, g, b, a as f32 / 255.0))
        }
        _ => None,
    }
}

fn parse_rgb_component(raw: &str) -> Option<f32> {
    let s = raw.trim();
    if let Some(pct) = s.strip_suffix('%') {
        return pct.trim().parse::<f32>().ok().map(|v| (v / 100.0).clamp(0.0, 1.0));
    }
    let v = s.parse::<f32>().ok()?;
    if !v.is_finite() {
        return None;
    }
    Some((v / 255.0).clamp(0.0, 1.0))
}

fn parse_alpha_component(raw: &str) -> Option<f32> {
    let s = raw.trim();
    if let Some(pct) = s.strip_suffix('%') {
        return pct.trim().parse::<f32>().ok().map(|v| (v / 100.0).clamp(0.0, 1.0));
    }
    let v = s.parse::<f32>().ok()?;
    if !v.is_finite() {
        return None;
    }
    Some(v.clamp(0.0, 1.0))
}

fn parse_px_or_num(tok: &str) -> Option<f32> {
    let s = tok.trim();
    if let Some(n) = s.strip_suffix("px") {
        let v = n.trim().parse::<f32>().ok()?;
        return v.is_finite().then_some(v);
    }
    if s == "0" {
        return Some(0.0);
    }
    let v = s.parse::<f32>().ok()?;
    v.is_finite().then_some(v)
}

fn parse_selector_chain(raw: &str) -> Option<Vec<SimpleSelector>> {
    let mut chain = Vec::new();
    for part in raw.replace('>', " ").split_whitespace() {
        let sel = parse_simple_selector(part)?;
        if !sel.is_empty() {
            chain.push(sel);
        }
    }
    if chain.is_empty() {
        None
    } else {
        Some(chain)
    }
}

fn parse_simple_selector(raw: &str) -> Option<SimpleSelector> {
    let s = raw.trim();
    if s.is_empty() || s == "*" {
        return Some(SimpleSelector {
            element: None,
            classes: Vec::new(),
            pseudos: Vec::new(),
        });
    }
    let mut element = None;
    let mut classes = Vec::new();
    let mut pseudos = Vec::new();

    let mut mode = 0u8; // 0 = element, 1 = class, 2 = pseudo
    let mut buf = String::new();

    let flush = |mode: u8,
                 buf: &mut String,
                 element: &mut Option<String>,
                 classes: &mut Vec<String>,
                 pseudos: &mut Vec<String>| {
        if buf.is_empty() {
            return;
        }
        let tok = std::mem::take(buf);
        match mode {
            0 => *element = Some(tok),
            1 => classes.push(tok),
            2 => pseudos.push(tok),
            _ => {}
        }
    };

    for ch in s.chars() {
        match ch {
            '.' => {
                flush(mode, &mut buf, &mut element, &mut classes, &mut pseudos);
                mode = 1;
            }
            ':' => {
                flush(mode, &mut buf, &mut element, &mut classes, &mut pseudos);
                mode = 2;
            }
            _ if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' => {
                buf.push(ch);
            }
            _ => return None,
        }
    }
    flush(mode, &mut buf, &mut element, &mut classes, &mut pseudos);

    Some(SimpleSelector {
        element,
        classes,
        pseudos,
    })
}

fn extract_style_name_comment(raw: &str) -> Option<String> {
    for line in raw.lines().take(8) {
        if let Some(pos) = line.find("@name") {
            let tail = line[pos + 5..].trim();
            let cleaned = tail
                .trim_end_matches("*/")
                .trim()
                .trim_matches('*')
                .trim();
            if !cleaned.is_empty() {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

fn strip_css_comments(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    let mut in_quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            out.push(b as char);
            if b == q && (i == 0 || bytes[i - 1] != b'\\') {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(' ');
            continue;
        }
        // Handle utf-8 cleanly by iterating char boundaries via raw slice when non-ascii
        if b.is_ascii() {
            out.push(b as char);
            i += 1;
        } else {
            let ch = raw[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn skip_balanced_braces(bytes: &[u8], open_brace: usize) -> usize {
    find_matching_brace(bytes, open_brace)
        .map(|c| c + 1)
        .unwrap_or(bytes.len())
}

fn find_matching_brace(bytes: &[u8], open_brace: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_quote: Option<u8> = None;
    let mut i = open_brace;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == q && (i == 0 || bytes[i - 1] != b'\\') {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => in_quote = Some(b),
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_first_ws(s: &str) -> Option<(&str, &str)> {
    let s = s.trim();
    let idx = s.find(char::is_whitespace)?;
    Some((&s[..idx], s[idx..].trim_start()))
}

fn strip_important(val: &str) -> &str {
    val.strip_suffix("!important")
        .or_else(|| val.strip_suffix("!IMPORTANT"))
        .map(str::trim)
        .unwrap_or(val)
}

fn split_top_level(input: &str, delim: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut in_quote: Option<char> = None;
    let mut start = 0usize;
    let mut prev = '\0';

    for (idx, ch) in input.char_indices() {
        if let Some(q) = in_quote {
            if ch == q && prev != '\\' {
                in_quote = None;
            }
        } else if ch == '"' || ch == '\'' {
            in_quote = Some(ch);
        } else if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth = depth.saturating_sub(1);
        } else if ch == delim && depth == 0 {
            parts.push(&input[start..idx]);
            start = idx + ch.len_utf8();
        }
        prev = ch;
    }
    if start <= input.len() {
        parts.push(&input[start..]);
    }
    parts
}

fn split_ws_respecting_parens(input: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut depth = 0usize;
    let mut in_quote: Option<char> = None;
    let mut tok_start: Option<usize> = None;
    let mut prev = '\0';

    for (idx, ch) in input.char_indices() {
        if let Some(q) = in_quote {
            if ch == q && prev != '\\' {
                in_quote = None;
            }
        } else if ch == '"' || ch == '\'' {
            if tok_start.is_none() {
                tok_start = Some(idx);
            }
            in_quote = Some(ch);
        } else if ch == '(' {
            if tok_start.is_none() {
                tok_start = Some(idx);
            }
            depth += 1;
        } else if ch == ')' {
            depth = depth.saturating_sub(1);
        } else if ch.is_whitespace() && depth == 0 {
            if let Some(s) = tok_start.take() {
                tokens.push(&input[s..idx]);
            }
        } else if tok_start.is_none() {
            tok_start = Some(idx);
        }
        prev = ch;
    }
    if let Some(s) = tok_start {
        tokens.push(&input[s..]);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx_color(a: Color, b: Color) -> bool {
        (a.r - b.r).abs() < 0.015
            && (a.g - b.g).abs() < 0.015
            && (a.b - b.b).abs() < 0.015
            && (a.a - b.a).abs() < 0.015
    }

    #[test]
    fn all_17_define_color_variables_and_formats_resolve() {
        let pal = CssPalette::default();
        let sheet = StyleSheet::empty(&pal);
        for var in [
            "@bg_main",
            "@bg_pill",
            "@bg_recessed",
            "@bg_contrast",
            "@fg_main",
            "@fg_muted",
            "@accent",
            "@accent2",
            "@selection",
            "@accent_15",
            "@accent_24",
            "@accent_38",
            "@accent_55",
            "@fg_04",
            "@fg_06",
            "@fg_08",
            "@fg_15",
        ] {
            assert!(
                parse_color(var, &sheet.defines).is_some(),
                "expected {} to resolve",
                var
            );
        }

        // Hex 3/4/6/8, rgb, rgba, transparent, alpha()
        assert!(approx_color(
            parse_color("#f0a", &sheet.defines).unwrap(),
            Color::from_rgb8(255, 0, 170)
        ));
        assert!(approx_color(
            parse_color("#f38ba8", &sheet.defines).unwrap(),
            Color::from_rgb8(0xf3, 0x8b, 0xa8)
        ));
        assert!(approx_color(
            parse_color("#ff000080", &sheet.defines).unwrap(),
            Color::from_rgba8(255, 0, 0, 128.0 / 255.0)
        ));
        assert!(approx_color(
            parse_color("rgba(243, 139, 168, 0.45)", &sheet.defines).unwrap(),
            Color::from_rgba(243.0 / 255.0, 139.0 / 255.0, 168.0 / 255.0, 0.45)
        ));
        assert!(approx_color(
            parse_color("rgb(10, 20, 30)", &sheet.defines).unwrap(),
            Color::from_rgb8(10, 20, 30)
        ));
        assert_eq!(parse_color("transparent", &sheet.defines), Some(Color::TRANSPARENT));
        assert!(approx_color(
            parse_color("alpha(@accent, 0.5)", &sheet.defines).unwrap(),
            with_alpha(pal.accent, 0.5)
        ));
    }

    #[test]
    fn stock_ghost_css_resolves_per_side_border_bottom_and_radii() {
        let pal = CssPalette::default();
        let css = include_str!("../../../assets/css/ghost.css");
        let sheet = StyleSheet::parse(css, &pal, None);
        assert_eq!(sheet.style_name.as_deref(), Some("Ghost"));

        let base = sheet.resolve_interactive(&["power-btn"], WidgetState::default());
        assert_eq!(base.background_color, Some(Color::TRANSPARENT));
        assert_eq!(base.border_top.unwrap().width, 1.0);
        assert_eq!(base.border_top.unwrap().color, Color::TRANSPARENT);

        let hovered = sheet.resolve_interactive(
            &["power-btn"],
            WidgetState {
                hover: true,
                ..WidgetState::default()
            },
        );
        assert!(approx_color(
            hovered.background_color.unwrap(),
            with_alpha(pal.fg_main, 0.08)
        ));

        let selected = sheet.resolve_interactive(
            &["sidebar-nav-btn"],
            WidgetState {
                selected: true,
                ..WidgetState::default()
            },
        );
        assert!(approx_color(
            selected.background_color.unwrap(),
            with_alpha(pal.fg_main, 0.06)
        ));
        assert_eq!(selected.border_top.unwrap().width, 0.0);
        assert_eq!(selected.border_left.unwrap().width, 0.0);
        assert_eq!(selected.border_right.unwrap().width, 0.0);
        assert_eq!(selected.border_bottom.unwrap().width, 2.0);
        assert!(approx_color(selected.border_bottom.unwrap().color, pal.accent2));
        assert_eq!(
            selected.border_radius,
            Some(CssCornerRadii {
                top_left: 5.0,
                top_right: 5.0,
                bottom_right: 2.0,
                bottom_left: 2.0,
            })
        );
        assert!(approx_color(selected.color.unwrap(), pal.accent2));
    }

    #[test]
    fn stock_neon_css_resolves_glow_shadows_and_armed_state() {
        let pal = CssPalette::default();
        let css = include_str!("../../../assets/css/neon.css");
        let sheet = StyleSheet::parse(css, &pal, None);
        assert_eq!(sheet.style_name.as_deref(), Some("Neon Glow"));

        let nav_hover = sheet.resolve_interactive(
            &["sidebar-nav-btn"],
            WidgetState {
                hover: true,
                ..WidgetState::default()
            },
        );
        let shadows = nav_hover.shadows.expect("neon hover shadow");
        assert_eq!(shadows.len(), 1);
        assert!(!shadows[0].inset);
        assert_eq!(shadows[0].blur, 6.0);
        assert!(approx_color(shadows[0].color, with_alpha(pal.accent, 0.38)));

        let primary = sheet.resolve_interactive(&["primary-btn"], WidgetState::default());
        assert!(approx_color(
            primary.background_color.unwrap(),
            with_alpha(pal.accent, 0.24)
        ));
        assert!(approx_color(primary.border_top.unwrap().color, pal.accent2));
        let p_shadows = primary.shadows.unwrap();
        assert_eq!(p_shadows[0].blur, 9.0);
        assert!(approx_color(p_shadows[0].color, with_alpha(pal.accent, 0.55)));

        let armed = sheet.resolve_interactive(
            &["power-btn"],
            WidgetState {
                armed: true,
                ..WidgetState::default()
            },
        );
        assert!(approx_color(
            armed.border_top.unwrap().color,
            Color::from_rgb8(0xf3, 0x8b, 0xa8)
        ));
    }

    #[test]
    fn stock_pill_solid_outlined_tonal_css_parse_cleanly() {
        let pal = CssPalette::default();

        // Pill
        let pill = StyleSheet::parse(include_str!("../../../assets/css/pill.css"), &pal, None);
        let pill_btn = pill.resolve_interactive(&["primary-btn"], WidgetState::default());
        assert_eq!(pill_btn.border_radius, Some(CssCornerRadii::uniform(999.0)));
        assert!(approx_color(
            pill_btn.border_top.unwrap().color,
            with_alpha(pal.accent, 0.55)
        ));

        // Solid
        let solid = StyleSheet::parse(include_str!("../../../assets/css/solid.css"), &pal, None);
        let solid_sel = solid.resolve_interactive(
            &["sidebar-nav-btn"],
            WidgetState {
                selected: true,
                ..WidgetState::default()
            },
        );
        assert!(approx_color(solid_sel.background_color.unwrap(), pal.accent2));
        assert!(approx_color(solid_sel.color.unwrap(), pal.bg_contrast));

        // Outlined
        let outlined =
            StyleSheet::parse(include_str!("../../../assets/css/outlined.css"), &pal, None);
        let out_hover = outlined.resolve_interactive(
            &["ws-pill-btn"],
            WidgetState {
                hover: true,
                ..WidgetState::default()
            },
        );
        assert!(approx_color(out_hover.border_top.unwrap().color, pal.accent2));
        assert!(approx_color(
            out_hover.background_color.unwrap(),
            with_alpha(pal.accent, 0.15)
        ));

        // Tonal
        let tonal = StyleSheet::parse(include_str!("../../../assets/css/tonal.css"), &pal, None);
        let tonal_base = tonal.resolve_interactive(&["top-tool-btn"], WidgetState::default());
        assert!(approx_color(
            tonal_base.background_color.unwrap(),
            with_alpha(pal.fg_main, 0.08)
        ));
        assert_eq!(tonal_base.border_top.unwrap().color, Color::TRANSPARENT);
        assert_eq!(tonal_base.shadows, Some(Vec::new()));
    }

    #[test]
    fn advanced_css_features_and_malformed_fallbacks() {
        let pal = CssPalette::default();
        let raw = r#"
            @define-color custom_glow #123456;
            @keyframes pulse { 0% { opacity: 0.2; } 100% { opacity: 1.0; } }
            .layout-block {
                background-image: linear-gradient(135deg, @accent 0%, @bg_main 100%);
                border: 1px solid alpha(@accent, 0.72);
                border-top: 3px solid @accent2;
                border-radius: 0px;
                padding: 10px 14px;
                opacity: 0.92;
                box-shadow: 0px 0px 8px @custom_glow, inset 0px 2px 0px 0px @fg_main;
            }
            .sys-card {
                background-image: url("assets/images/grid.png");
            }
            .broken {
                unknown-prop: ???;
                border-radius: not_a_number;
            }
        "#;
        let dir = Path::new("/tmp/test-style");
        let sheet = StyleSheet::parse(raw, &pal, Some(dir));

        let blk = sheet.resolve(&["layout-block"], WidgetState::default());
        assert!(blk.background_gradient.is_some());
        let g = blk.background_gradient.as_ref().unwrap();
        assert_eq!(g.angle_deg, 135.0);
        assert_eq!(g.stops.len(), 2);
        assert_eq!(blk.border_top.unwrap().width, 3.0);
        assert!(approx_color(blk.border_top.unwrap().color, pal.accent2));
        assert_eq!(blk.border_left.unwrap().width, 1.0);
        assert!(approx_color(
            blk.border_left.unwrap().color,
            with_alpha(pal.accent, 0.72)
        ));
        assert_eq!(blk.border_radius, Some(CssCornerRadii::uniform(0.0)));
        assert_eq!(
            blk.padding,
            Some(Padding {
                top: 10.0,
                right: 14.0,
                bottom: 10.0,
                left: 14.0
            })
        );
        assert_eq!(blk.opacity, Some(0.92));
        let shadows = blk.shadows.unwrap();
        assert_eq!(shadows.len(), 2);
        assert!(!shadows[0].inset);
        assert!(shadows[1].inset);

        let card = sheet.resolve(&["sys-card"], WidgetState::default());
        assert_eq!(
            card.background_image_path,
            Some(PathBuf::from("/tmp/test-style/assets/images/grid.png"))
        );

        let broken = sheet.resolve(&["broken"], WidgetState::default());
        assert_eq!(broken.border_radius, None);
    }

    #[test]
    fn font_weight_and_button_element_selector_resolve_cleanly() {
        let pal = CssPalette::default();
        let raw = r#"
            button {
                border: 1px solid @accent;
                font-weight: 500;
            }
            button.plan-fmt-btn.active {
                background-color: @accent2;
            }
            button label {
                color: @fg_main;
                font-weight: 600;
            }
            .plan-fmt-btn.active label {
                color: @bg_contrast;
                font-weight: bold;
            }
        "#;
        let sheet = StyleSheet::parse(raw, &pal, None);
        let idle = sheet.resolve_interactive(&["plan-fmt-btn"], WidgetState::default());
        assert_eq!(idle.border_top.unwrap().width, 1.0);
        assert!(approx_color(idle.color.unwrap(), pal.fg_main));
        assert_eq!(idle.font_weight, Some(font::Weight::Semibold));

        let active = sheet.resolve_interactive(
            &["plan-fmt-btn"],
            WidgetState {
                active: true,
                ..WidgetState::default()
            },
        );
        assert!(approx_color(active.background_color.unwrap(), pal.accent2));
        assert!(approx_color(active.color.unwrap(), pal.bg_contrast));
        assert_eq!(active.font_weight, Some(font::Weight::Bold));
    }
}
