// @dash-id: plans
// @dash-title: Plans
// @dash-icon: 󰠮
// @dash-lifecycle: stateful

//! Markdown / checklist notes editor (`Plans` tab + 400px `view_detail` pane).
//!
//! Reads and writes plain-text/markdown plan files in `paths.plans_dir`
//! (falling back to `~/Documents/plans`) with interactive checkboxes, inline
//! editing, line reordering, composer formatting prefixes, and 900ms debounced
//! atomic persistence (`PlanFileWriter` + `flush()`).

use iced::alignment;
use iced::widget::{
    column, container, mouse_area, row, stack, text, Id as WidgetId, Space,
};
use iced::{Alignment, Element, Length, Subscription, Task};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

use crate::core::events::{BusEvent, CoreEvent};
use crate::core::module::{
    DynTabModule, ModuleContext, ModuleKind, ModuleLifecycle, TabMeta, TabModule,
};
use crate::style::widgets::{
    destructive_btn, fav_item_btn, heading, line_del_btn, plan_fmt_btn, popover_card, primary_btn,
    score_badge, section_header, subheading, subnote, sys_card, themed_input, themed_scrollable,
};
use crate::style::StyleTokens;

pub const PLANS_NEW_INPUT_ID: &str = "plans-new-input";
const PLAN_DIVIDER_LINE: &str =
    "================================================================================";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FormatKind {
    #[default]
    Check,
    Bullet,
    H1,
    H2,
    Step,
    Subnote,
}

impl FormatKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Check => "[ ]",
            Self::Bullet => "-",
            Self::H1 => "H1",
            Self::H2 => "H2",
            Self::Step => "Step",
            Self::Subnote => "Note",
        }
    }

    pub fn placeholder(self) -> &'static str {
        match self {
            Self::Check => "Add checklist item (* [ ] ...)",
            Self::Bullet => "Add bullet point (* ...)",
            Self::H1 => "Add main title (# ...)",
            Self::H2 => "Add section header (## ...)",
            Self::Step => "Add workflow step (Step 1: ...)",
            Self::Subnote => "Add indented note (      ...)",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineKind {
    Empty,
    Divider,
    H1(String),
    H2(String),
    Checkbox { checked: bool, text: String },
    Bullet(String),
    Step(String),
    Subnote(String),
    Body(String),
}

pub fn parse_checkbox_line(trimmed: &str) -> Option<(bool, &str)> {
    for prefix in ["* [ ] ", "- [ ] "] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return Some((false, rest));
        }
    }
    for prefix in ["* [x] ", "- [x] ", "* [X] ", "- [X] "] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return Some((true, rest));
        }
    }
    None
}

pub fn classify_line(raw: &str) -> LineKind {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return LineKind::Empty;
    }
    if trimmed.len() > 3 && trimmed.chars().all(|c| c == '=' || c == '-') {
        return LineKind::Divider;
    }
    if let Some(h1) = trimmed.strip_prefix("# ") {
        return LineKind::H1(h1.to_string());
    }
    if let Some(h2) = trimmed.strip_prefix("## ") {
        return LineKind::H2(h2.to_string());
    }
    if let Some((checked, body)) = parse_checkbox_line(trimmed) {
        return LineKind::Checkbox {
            checked,
            text: body.to_string(),
        };
    }
    if let Some(bullet) = trimmed
        .strip_prefix("* ")
        .or_else(|| trimmed.strip_prefix("- "))
    {
        return LineKind::Bullet(bullet.to_string());
    }
    if trimmed.starts_with("Step ") {
        return LineKind::Step(trimmed.to_string());
    }
    if raw.starts_with("  ") || raw.starts_with('\t') {
        return LineKind::Subnote(trimmed.to_string());
    }
    LineKind::Body(trimmed.to_string())
}

pub fn sanitize_plan_stem(raw: &str) -> String {
    let mapped: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = mapped.trim_matches('_');
    if trimmed.is_empty() {
        "untitled".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn resolve_plans_dir_from(configured: &str, home: &Path) -> PathBuf {
    let trimmed = configured.trim();
    if trimmed.is_empty() {
        return home.join("Documents/plans");
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        home.join(rest)
    } else if trimmed == "~" {
        home.to_path_buf()
    } else {
        PathBuf::from(trimmed)
    }
}

pub fn resolve_plans_dir() -> PathBuf {
    let configured = crate::core::config::get().paths.plans_dir;
    let dir = resolve_plans_dir_from(&configured, &crate::core::home_dir());
    let _ = fs::create_dir_all(&dir);
    dir
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlanDocument {
    pub lines: Vec<String>,
    pub trailing_newline: bool,
}

impl PlanDocument {
    pub fn from_str(content: &str) -> Self {
        Self {
            lines: content.lines().map(ToString::to_string).collect(),
            trailing_newline: content.ends_with('\n'),
        }
    }

    pub fn to_file_string(&self) -> String {
        let mut out = self.lines.join("\n");
        if (self.trailing_newline || !self.lines.is_empty()) && !out.is_empty() && !out.ends_with('\n')
        {
            out.push('\n');
        }
        out
    }

    pub fn progress(&self) -> (usize, usize) {
        let mut checked = 0usize;
        let mut total = 0usize;
        for line in &self.lines {
            if let Some((done, _)) = parse_checkbox_line(line.trim()) {
                total += 1;
                if done {
                    checked += 1;
                }
            }
        }
        (checked, total)
    }

    pub fn toggle_checkbox(&mut self, idx: usize) -> bool {
        let Some(line) = self.lines.get_mut(idx) else {
            return false;
        };
        let Some((was_checked, _)) = parse_checkbox_line(line.trim()) else {
            return false;
        };
        if was_checked {
            *line = line.replacen("[x]", "[ ]", 1).replacen("[X]", "[ ]", 1);
        } else {
            *line = line.replacen("[ ]", "[x]", 1);
        }
        true
    }

    pub fn replace_line(&mut self, idx: usize, new_text: String) -> bool {
        let Some(line) = self.lines.get_mut(idx) else {
            return false;
        };
        *line = new_text;
        true
    }

    pub fn delete_line(&mut self, idx: usize) -> bool {
        if idx >= self.lines.len() {
            return false;
        }
        self.lines.remove(idx);
        true
    }

    pub fn move_line(&mut self, from_idx: usize, to_idx: usize) -> bool {
        if from_idx >= self.lines.len() || to_idx >= self.lines.len() || from_idx == to_idx {
            return false;
        }
        let item = self.lines.remove(from_idx);
        self.lines.insert(to_idx, item);
        true
    }

    pub fn move_line_up(&mut self, idx: usize) -> bool {
        if idx == 0 {
            return false;
        }
        self.move_line(idx, idx - 1)
    }

    pub fn move_line_down(&mut self, idx: usize) -> bool {
        if idx + 1 >= self.lines.len() {
            return false;
        }
        self.move_line(idx, idx + 1)
    }

    pub fn append_formatted(&mut self, kind: FormatKind, raw_text: &str) -> bool {
        let text = raw_text.trim();
        if text.is_empty() {
            return false;
        }
        match kind {
            FormatKind::Check => self.lines.push(format!("* [ ] {}", text)),
            FormatKind::Bullet => self.lines.push(format!("* {}", text)),
            FormatKind::H1 => {
                if !self.lines.is_empty() && !self.lines.last().is_some_and(String::is_empty) {
                    self.lines.push(String::new());
                }
                self.lines.push(format!("# {}", text));
            }
            FormatKind::H2 => {
                if !self.lines.is_empty() && !self.lines.last().is_some_and(String::is_empty) {
                    self.lines.push(String::new());
                }
                self.lines.push(format!("## {}", text));
            }
            FormatKind::Step => {
                if !self.lines.is_empty() && !self.lines.last().is_some_and(String::is_empty) {
                    self.lines.push(String::new());
                }
                if text.starts_with("Step ") {
                    self.lines.push(text.to_string());
                } else {
                    self.lines.push(format!("Step {}", text));
                }
            }
            FormatKind::Subnote => {
                let inner = text.trim_matches(|c| c == '(' || c == ')');
                self.lines.push(format!("      ({})", inner));
            }
        }
        self.trailing_newline = true;
        true
    }

    pub fn append_divider(&mut self) {
        self.lines.push(PLAN_DIVIDER_LINE.to_string());
        self.trailing_newline = true;
    }
}

pub fn write_text_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("plan.txt");
    let tmp = path.with_file_name(format!(".{}.tmp-{}", file_name, std::process::id()));
    fs::write(&tmp, content.as_bytes())?;
    fs::rename(&tmp, path)
}

#[derive(Clone, Debug)]
pub struct PlanFileWriter {
    debounce_ms: u64,
    gen: Arc<AtomicU64>,
    pending: Arc<Mutex<Option<(PathBuf, String)>>>,
}

impl Default for PlanFileWriter {
    fn default() -> Self {
        Self::new(900)
    }
}

impl PlanFileWriter {
    pub fn new(debounce_ms: u64) -> Self {
        Self {
            debounce_ms,
            gen: Arc::new(AtomicU64::new(0)),
            pending: Arc::new(Mutex::new(None)),
        }
    }

    pub fn save_debounced<M: Send + 'static>(
        &self,
        path: PathBuf,
        content: String,
        done_msg: M,
    ) -> Task<M> {
        if let Ok(mut guard) = self.pending.lock() {
            *guard = Some((path, content));
        }
        let ticket = self.gen.fetch_add(1, Ordering::AcqRel) + 1;
        let gen = self.gen.clone();
        let pending = self.pending.clone();
        let delay = self.debounce_ms;

        Task::perform(
            async move {
                let (tx, rx) = iced::futures::channel::oneshot::channel::<()>();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(delay));
                    if gen.load(Ordering::Acquire) == ticket {
                        let slot = pending.lock().ok().and_then(|mut g| g.take());
                        if let Some((p, body)) = slot {
                            let _ = write_text_atomic(&p, &body);
                        }
                    }
                    let _ = tx.send(());
                });
                let _ = rx.await;
            },
            move |_| done_msg,
        )
    }

    pub fn save_immediate(&self, path: &Path, content: &str) -> std::io::Result<()> {
        self.gen.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut guard) = self.pending.lock() {
            *guard = None;
        }
        write_text_atomic(path, content)
    }

    pub fn flush(&self) {
        self.gen.fetch_add(1, Ordering::AcqRel);
        let slot = self.pending.lock().ok().and_then(|mut g| g.take());
        if let Some((path, content)) = slot {
            let _ = write_text_atomic(&path, &content);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanEntry {
    pub path: PathBuf,
    pub file_name: String,
    pub title: String,
    pub checked: usize,
    pub total: usize,
}

fn scan_plans(dir: &Path) -> Vec<PlanEntry> {
    let mut paths = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                if ext == "txt" || ext == "md" {
                    paths.push(path);
                }
            }
        }
    }
    paths.sort();

    paths
        .into_iter()
        .map(|path| {
            let file_name = path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let title = path
                .file_stem()
                .map(|s| s.to_string_lossy().replace('_', " "))
                .unwrap_or_else(|| "Plan".to_string());
            let (checked, total) = fs::read_to_string(&path)
                .map(|c| PlanDocument::from_str(&c).progress())
                .unwrap_or((0, 0));
            PlanEntry {
                path,
                file_name,
                title,
                checked,
                total,
            }
        })
        .collect()
}

fn rename_plan_on_disk(old_path: &Path, new_title: &str) -> Option<PathBuf> {
    let stem = sanitize_plan_stem(new_title);
    let ext = old_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("txt");
    let new_path = old_path.with_file_name(format!("{}.{}", stem, ext));
    if new_path == old_path || new_path.exists() {
        return None;
    }
    fs::rename(old_path, &new_path).ok()?;
    Some(new_path)
}

#[derive(Clone, Debug)]
pub enum PlansMsg {
    RefreshList,
    NewPlanInputChanged(String),
    CreatePlan,
    OpenPlan { path: PathBuf, edit: bool },
    CloseDetail,
    ToggleEditMode,
    ToggleCheckbox(usize),
    StartEditLine(usize),
    EditLineInputChanged(String),
    CommitEditLine,
    CancelEditLine,
    MoveLineUp(usize),
    MoveLineDown(usize),
    DeleteLine(usize),
    SelectComposerFormat(FormatKind),
    ComposerInputChanged(String),
    AddComposerLine,
    InsertDivider,
    StartRename(PathBuf),
    RenameInputChanged(String),
    CommitRename,
    CancelRename,
    CopyPlan(PathBuf),
    OpenPlanMenu(PathBuf),
    ClosePlanMenu,
    RequestDeletePlan(PathBuf),
    CancelDeletePlan,
    ConfirmDeletePlan,
    Persisted,
}

pub struct PlansTab {
    plans_dir: PathBuf,
    entries: Vec<PlanEntry>,
    new_plan_input: String,
    active_plan: Option<PathBuf>,
    doc: PlanDocument,
    edit_mode: bool,
    editing_line: Option<usize>,
    editing_line_input: String,
    composer_format: FormatKind,
    composer_input: String,
    renaming_path: Option<PathBuf>,
    rename_input: String,
    action_menu: Option<PathBuf>,
    confirm_delete: Option<PathBuf>,
    status_note: Option<String>,
    writer: PlanFileWriter,
}

impl PlansTab {
    pub fn new() -> Self {
        Self::with_dir(resolve_plans_dir())
    }

    pub fn with_dir(plans_dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&plans_dir);
        let entries = scan_plans(&plans_dir);
        Self {
            plans_dir,
            entries,
            new_plan_input: String::new(),
            active_plan: None,
            doc: PlanDocument::default(),
            edit_mode: false,
            editing_line: None,
            editing_line_input: String::new(),
            composer_format: FormatKind::Check,
            composer_input: String::new(),
            renaming_path: None,
            rename_input: String::new(),
            action_menu: None,
            confirm_delete: None,
            status_note: None,
            writer: PlanFileWriter::default(),
        }
    }

    fn reload_entries(&mut self) {
        self.entries = scan_plans(&self.plans_dir);
    }

    fn sync_active_progress(&mut self) {
        let Some(ref active) = self.active_plan else {
            return;
        };
        let (checked, total) = self.doc.progress();
        if let Some(entry) = self.entries.iter_mut().find(|e| &e.path == active) {
            entry.checked = checked;
            entry.total = total;
        }
    }

    fn open_plan_internal(&mut self, path: PathBuf, edit: bool) {
        self.writer.flush();
        let content = fs::read_to_string(&path).unwrap_or_default();
        self.doc = PlanDocument::from_str(&content);
        self.active_plan = Some(path);
        self.edit_mode = edit;
        self.editing_line = None;
        self.editing_line_input.clear();
        self.confirm_delete = None;
        self.reload_entries();
    }

    fn schedule_doc_save(&mut self) -> Task<PlansMsg> {
        self.sync_active_progress();
        let Some(ref path) = self.active_plan else {
            return Task::none();
        };
        self.writer
            .save_debounced(path.clone(), self.doc.to_file_string(), PlansMsg::Persisted)
    }

    fn active_file_name(&self) -> String {
        self.active_plan
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "Plan".to_string())
    }

    fn view_line_row<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        idx: usize,
        raw_line: &'a str,
    ) -> Element<'a, PlansMsg> {
        let kind = classify_line(raw_line);
        if matches!(kind, LineKind::Empty) {
            return Space::new().height(6).into();
        }

        if self.edit_mode && self.editing_line == Some(idx) {
            return row![
                themed_input(
                    tokens,
                    "Edit line...",
                    &self.editing_line_input,
                    PlansMsg::EditLineInputChanged,
                )
                .on_submit(PlansMsg::CommitEditLine)
                .width(Length::Fill),
                line_del_btn(tokens, "Save", PlansMsg::CommitEditLine),
                line_del_btn(tokens, "×", PlansMsg::CancelEditLine),
            ]
            .spacing(4)
            .align_y(Alignment::Center)
            .into();
        }

        let item_el: Element<'a, PlansMsg> = match kind {
            LineKind::Empty => Space::new().height(6).into(),
            LineKind::Divider => container(
                container(Space::new().width(Length::Fill).height(1)).style(move |_| {
                    container::Style {
                        background: Some(iced::Background::Color(tokens.selection(0.85))),
                        ..Default::default()
                    }
                }),
            )
            .padding([4, 0])
            .width(Length::Fill)
            .into(),
            LineKind::H1(title) => heading(tokens, title),
            LineKind::H2(title) => subheading(tokens, title),
            LineKind::Checkbox { checked, text: body } => {
                let mark = if checked { "[×]" } else { "[ ]" };
                let label_color = if checked {
                    tokens.fg_muted()
                } else {
                    tokens.fg_main()
                };
                fav_item_btn(
                    tokens,
                    row![
                        text(mark.to_string())
                            .size(tokens.fs(12.0))
                            .color(if checked {
                                tokens.accent2(0.95)
                            } else {
                                tokens.fg_muted()
                            }),
                        text(body)
                            .size(tokens.fs(12.0))
                            .color(label_color)
                            .width(Length::Fill),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                    checked,
                    PlansMsg::ToggleCheckbox(idx),
                )
                .width(Length::Fill)
                .into()
            }
            LineKind::Bullet(body) => text(format!("• {}", body))
                .size(tokens.fs(12.0))
                .color(tokens.fg_main())
                .into(),
            LineKind::Step(step) => text(step).size(tokens.fs(12.0)).color(tokens.accent(1.0)).into(),
            LineKind::Subnote(note) => container(subnote(tokens, note))
                .padding(iced::Padding {
                    top: 0.0,
                    right: 0.0,
                    bottom: 0.0,
                    left: 14.0,
                })
                .into(),
            LineKind::Body(body) => text(body).size(tokens.fs(12.0)).color(tokens.fg_main()).into(),
        };

        if !self.edit_mode {
            return item_el;
        }

        let controls = row![
            plan_fmt_btn(tokens, text("↑").size(tokens.fs(11.0)), false, PlansMsg::MoveLineUp(idx)),
            plan_fmt_btn(tokens, text("↓").size(tokens.fs(11.0)), false, PlansMsg::MoveLineDown(idx)),
            plan_fmt_btn(tokens, text("Ed").size(tokens.fs(10.0)), false, PlansMsg::StartEditLine(idx)),
            line_del_btn(tokens, "×", PlansMsg::DeleteLine(idx)),
        ]
        .spacing(2)
        .align_y(Alignment::Center);

        row![
            container(item_el).width(Length::Fill),
            controls,
        ]
        .spacing(6)
        .align_y(Alignment::Center)
        .into()
    }

    fn view_detail_inner<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, PlansMsg> {
        let file_name = self.active_file_name();
        let mode_label = if self.edit_mode { "Done" } else { "Edit" };

        let top_bar = row![
            line_del_btn(tokens, "<- Close", PlansMsg::CloseDetail),
            plan_fmt_btn(
                tokens,
                text(mode_label).size(tokens.fs(11.0)),
                self.edit_mode,
                PlansMsg::ToggleEditMode,
            ),
            text(file_name)
                .size(tokens.fs(11.0))
                .color(tokens.fg_muted())
                .width(Length::Fill)
                .align_x(iced::alignment::Horizontal::Right),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let mut doc_col = column![].spacing(4).width(Length::Fill);
        if self.doc.lines.is_empty() {
            doc_col = doc_col.push(subnote(tokens, "Plan is empty. Switch to Edit to add items."));
        } else {
            for (idx, line) in self.doc.lines.iter().enumerate() {
                doc_col = doc_col.push(self.view_line_row(tokens, idx, line));
            }
        }

        let body_scroll =
            themed_scrollable(tokens, container(doc_col).padding([4, 2]).width(Length::Fill))
                .height(Length::Fill)
                .width(Length::Fill);

        let mut pane = column![top_bar, body_scroll].spacing(8).height(Length::Fill);

        if self.edit_mode {
            let mut fmt_bar = row![].spacing(4).align_y(Alignment::Center);
            for kind in [
                FormatKind::Check,
                FormatKind::Bullet,
                FormatKind::H1,
                FormatKind::H2,
                FormatKind::Step,
                FormatKind::Subnote,
            ] {
                fmt_bar = fmt_bar.push(plan_fmt_btn(
                    tokens,
                    text(kind.label()).size(tokens.fs(10.0)),
                    self.composer_format == kind,
                    PlansMsg::SelectComposerFormat(kind),
                ));
            }
            fmt_bar = fmt_bar.push(plan_fmt_btn(
                tokens,
                text("---").size(tokens.fs(10.0)),
                false,
                PlansMsg::InsertDivider,
            ));

            let input_row = row![
                themed_input(
                    tokens,
                    self.composer_format.placeholder(),
                    &self.composer_input,
                    PlansMsg::ComposerInputChanged,
                )
                .on_submit(PlansMsg::AddComposerLine)
                .width(Length::Fill),
                primary_btn(tokens, "+ Add", PlansMsg::AddComposerLine),
            ]
            .spacing(6)
            .align_y(Alignment::Center);

            pane = pane.push(sys_card(tokens, column![fmt_bar, input_row].spacing(6)));
        }

        pane.into()
    }
}

impl TabModule for PlansTab {
    type Message = PlansMsg;

    fn meta(&self) -> TabMeta {
        TabMeta {
            id: "plans",
            title: "Plans",
            icon: "󰠮",
            lifecycle: ModuleLifecycle::Stateful,
            kind: ModuleKind::Tab,
            system_tab_title: None,
            has_detail_pane: self.active_plan.is_some(),
        }
    }

    fn badge(&self) -> Option<String> {
        if self.entries.is_empty() {
            None
        } else {
            Some(self.entries.len().to_string())
        }
    }

    fn has_detail_pane(&self) -> bool {
        self.active_plan.is_some()
    }

    fn primary_input_id(&self, _search_first: bool) -> Option<&'static str> {
        Some(PLANS_NEW_INPUT_ID)
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        match msg {
            PlansMsg::RefreshList => {
                self.writer.flush();
                self.reload_entries();
                if let Some(ref active) = self.active_plan {
                    if active.is_file() {
                        let content = fs::read_to_string(active).unwrap_or_default();
                        self.doc = PlanDocument::from_str(&content);
                    } else {
                        self.active_plan = None;
                        self.doc = PlanDocument::default();
                    }
                }
                self.status_note = Some("Reloaded plans".to_string());
                ctx.play_sound("button_click");
                Task::none()
            }
            PlansMsg::NewPlanInputChanged(val) => {
                self.new_plan_input = val;
                Task::none()
            }
            PlansMsg::CreatePlan => {
                let raw = self.new_plan_input.trim().to_string();
                if raw.is_empty() {
                    return Task::none();
                }
                let stem = sanitize_plan_stem(&raw);
                let _ = fs::create_dir_all(&self.plans_dir);
                let file_path = self.plans_dir.join(format!("{}.txt", stem));
                if !file_path.exists() {
                    let initial = format!("# {}\n\n", raw.to_uppercase());
                    let _ = self.writer.save_immediate(&file_path, &initial);
                }
                self.new_plan_input.clear();
                self.open_plan_internal(file_path, true);
                self.status_note = Some(format!("Created {}", raw));
                ctx.play_sound("pane_open");
                Task::none()
            }
            PlansMsg::OpenPlan { path, edit } => {
                self.open_plan_internal(path, edit);
                self.status_note = None;
                ctx.play_sound("pane_open");
                Task::none()
            }
            PlansMsg::CloseDetail => {
                self.writer.flush();
                self.active_plan = None;
                self.edit_mode = false;
                self.editing_line = None;
                self.editing_line_input.clear();
                self.reload_entries();
                ctx.play_sound("pane_close");
                Task::none()
            }
            PlansMsg::ToggleEditMode => {
                self.edit_mode = !self.edit_mode;
                self.editing_line = None;
                self.editing_line_input.clear();
                ctx.play_sound("button_click");
                Task::none()
            }
            PlansMsg::ToggleCheckbox(idx) => {
                if self.doc.toggle_checkbox(idx) {
                    ctx.play_sound("button_click");
                    return self.schedule_doc_save();
                }
                Task::none()
            }
            PlansMsg::StartEditLine(idx) => {
                if let Some(line) = self.doc.lines.get(idx) {
                    self.editing_line = Some(idx);
                    self.editing_line_input = line.clone();
                }
                Task::none()
            }
            PlansMsg::EditLineInputChanged(val) => {
                self.editing_line_input = val;
                Task::none()
            }
            PlansMsg::CommitEditLine => {
                if let Some(idx) = self.editing_line.take() {
                    let new_text = self.editing_line_input.clone();
                    self.editing_line_input.clear();
                    if self.doc.replace_line(idx, new_text) {
                        ctx.play_sound("button_click");
                        return self.schedule_doc_save();
                    }
                }
                Task::none()
            }
            PlansMsg::CancelEditLine => {
                self.editing_line = None;
                self.editing_line_input.clear();
                Task::none()
            }
            PlansMsg::MoveLineUp(idx) => {
                if self.doc.move_line_up(idx) {
                    self.editing_line = None;
                    return self.schedule_doc_save();
                }
                Task::none()
            }
            PlansMsg::MoveLineDown(idx) => {
                if self.doc.move_line_down(idx) {
                    self.editing_line = None;
                    return self.schedule_doc_save();
                }
                Task::none()
            }
            PlansMsg::DeleteLine(idx) => {
                if self.doc.delete_line(idx) {
                    self.editing_line = None;
                    ctx.play_sound("destructive_click");
                    return self.schedule_doc_save();
                }
                Task::none()
            }
            PlansMsg::SelectComposerFormat(kind) => {
                self.composer_format = kind;
                Task::none()
            }
            PlansMsg::ComposerInputChanged(val) => {
                self.composer_input = val;
                Task::none()
            }
            PlansMsg::AddComposerLine => {
                let raw = self.composer_input.clone();
                if self.doc.append_formatted(self.composer_format, &raw) {
                    self.composer_input.clear();
                    ctx.play_sound("button_click");
                    return self.schedule_doc_save();
                }
                Task::none()
            }
            PlansMsg::InsertDivider => {
                self.doc.append_divider();
                ctx.play_sound("button_click");
                self.schedule_doc_save()
            }
            PlansMsg::StartRename(path) => {
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().replace('_', " "))
                    .unwrap_or_default();
                self.renaming_path = Some(path);
                self.rename_input = stem;
                Task::none()
            }
            PlansMsg::RenameInputChanged(val) => {
                self.rename_input = val;
                Task::none()
            }
            PlansMsg::CommitRename => {
                let Some(old_path) = self.renaming_path.take() else {
                    return Task::none();
                };
                let new_title = self.rename_input.trim().to_string();
                self.rename_input.clear();
                if new_title.is_empty() {
                    return Task::none();
                }
                self.writer.flush();
                if let Some(new_path) = rename_plan_on_disk(&old_path, &new_title) {
                    if self.active_plan.as_ref() == Some(&old_path) {
                        self.active_plan = Some(new_path);
                    }
                    self.reload_entries();
                    self.status_note = Some(format!("Renamed to {}", new_title));
                    ctx.play_sound("button_click");
                }
                Task::none()
            }
            PlansMsg::CancelRename => {
                self.renaming_path = None;
                self.rename_input.clear();
                Task::none()
            }
            PlansMsg::CopyPlan(path) => {
                self.writer.flush();
                let content = fs::read_to_string(&path).unwrap_or_default();
                if !content.is_empty() {
                    let copy_text = content.clone();
                    std::thread::spawn(move || {
                        if let Ok(mut child) = std::process::Command::new("wl-copy")
                            .stdin(std::process::Stdio::piped())
                            .spawn()
                        {
                            if let Some(mut stdin) = child.stdin.take() {
                                use std::io::Write;
                                let _ = stdin.write_all(copy_text.as_bytes());
                            }
                            let _ = child.wait();
                        }
                    });
                    self.status_note = Some("Copied plan to clipboard".to_string());
                    ctx.play_sound("button_click");
                    return iced::clipboard::write(content);
                }
                Task::none()
            }
            PlansMsg::OpenPlanMenu(path) => {
                self.action_menu = Some(path);
                ctx.play_sound("button_click");
                Task::none()
            }
            PlansMsg::ClosePlanMenu => {
                self.action_menu = None;
                Task::none()
            }
            PlansMsg::RequestDeletePlan(path) => {
                self.action_menu = None;
                self.confirm_delete = Some(path);
                Task::none()
            }
            PlansMsg::CancelDeletePlan => {
                self.confirm_delete = None;
                Task::none()
            }
            PlansMsg::ConfirmDeletePlan => {
                let Some(path) = self.confirm_delete.take() else {
                    return Task::none();
                };
                self.writer.flush();
                if fs::remove_file(&path).is_ok() {
                    if self.active_plan.as_ref() == Some(&path) {
                        self.active_plan = None;
                        self.doc = PlanDocument::default();
                        self.edit_mode = false;
                    }
                    self.reload_entries();
                    self.status_note = Some("Deleted plan".to_string());
                    ctx.play_sound("destructive_click");
                }
                Task::none()
            }
            PlansMsg::Persisted => Task::none(),
        }
    }

    fn on_event(&mut self, event: &BusEvent, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        if let BusEvent::Core(CoreEvent::DrawerToggled(false)) = event {
            self.writer.flush();
        }
        Task::none()
    }

    fn on_hide(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.writer.flush();
        Task::none()
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        let header = row![
            section_header(tokens, "ARCHIVE & PLANS"),
            Space::new().width(Length::Fill),
            line_del_btn(tokens, "Reload", PlansMsg::RefreshList),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let mut list_col = column![].spacing(6).width(Length::Fill);
        if self.entries.is_empty() {
            list_col = list_col.push(subnote(
                tokens,
                format!(
                    "No .txt/.md files found in\n{}",
                    self.plans_dir.display()
                ),
            ));
        } else {
            for entry in &self.entries {
                if self.renaming_path.as_ref() == Some(&entry.path) {
                    list_col = list_col.push(
                        row![
                            themed_input(
                                tokens,
                                "Plan name...",
                                &self.rename_input,
                                PlansMsg::RenameInputChanged,
                            )
                            .on_submit(PlansMsg::CommitRename)
                            .width(Length::Fill),
                            line_del_btn(tokens, "Save", PlansMsg::CommitRename),
                            line_del_btn(tokens, "×", PlansMsg::CancelRename),
                        ]
                        .spacing(4)
                        .align_y(Alignment::Center),
                    );
                    continue;
                }

                let is_selected = self.active_plan.as_ref() == Some(&entry.path);
                let prog_text = if entry.total > 0 {
                    format!("[{}/{}] ->", entry.checked, entry.total)
                } else {
                    "->".to_string()
                };

                let open_btn = fav_item_btn(
                    tokens,
                    row![
                        text(entry.title.clone())
                            .size(tokens.fs(12.0))
                            .color(tokens.fg_main())
                            .width(Length::Fill),
                        score_badge(tokens, prog_text),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                    is_selected,
                    PlansMsg::OpenPlan {
                        path: entry.path.clone(),
                        edit: false,
                    },
                )
                .width(Length::Fill);

                list_col = list_col.push(
                    mouse_area(open_btn).on_right_press(PlansMsg::OpenPlanMenu(entry.path.clone())),
                );
            }
        }

        let scroll = themed_scrollable(tokens, container(list_col).width(Length::Fill))
            .height(Length::Fill)
            .width(Length::Fill);

        let create_row = row![
            themed_input(
                tokens,
                "New plan name...",
                &self.new_plan_input,
                PlansMsg::NewPlanInputChanged,
            )
            .id(WidgetId::new(PLANS_NEW_INPUT_ID))
            .on_submit(PlansMsg::CreatePlan)
            .width(Length::Fill),
            primary_btn(tokens, "+", PlansMsg::CreatePlan),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let base = column![header, scroll, create_row]
            .spacing(8)
            .height(Length::Fill)
            .width(Length::Fill);

        if let Some(ref del_path) = self.confirm_delete {
            let name = del_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "plan".to_string());
            let dismiss = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
                .on_press(PlansMsg::CancelDeletePlan);
            let modal = container(popover_card(
                tokens,
                column![
                    subheading(tokens, "Delete Plan"),
                    subnote(tokens, format!("Remove '{}' from disk?", name)),
                    row![
                        Space::new().width(Length::Fill),
                        line_del_btn(tokens, "Cancel", PlansMsg::CancelDeletePlan),
                        destructive_btn(tokens, "Delete", PlansMsg::ConfirmDeletePlan),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                ]
                .spacing(8),
                260.0,
            ))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Center)
            .align_y(alignment::Vertical::Center);

            return stack![base, dismiss, modal]
                .width(Length::Fill)
                .height(Length::Fill)
                .into();
        }

        if let Some(ref menu_path) = self.action_menu {
            let title = self
                .entries
                .iter()
                .find(|e| &e.path == menu_path)
                .map(|e| e.title.clone())
                .unwrap_or_else(|| "Plan".to_string());
            let dismiss = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
                .on_press(PlansMsg::ClosePlanMenu)
                .on_right_press(PlansMsg::ClosePlanMenu);
            let menu_card = popover_card(
                tokens,
                column![
                    row![
                        text(title)
                            .size(tokens.fs(12.0))
                            .color(tokens.accent2(1.0))
                            .width(Length::Fill),
                        line_del_btn(tokens, "×", PlansMsg::ClosePlanMenu),
                    ]
                    .align_y(Alignment::Center),
                    fav_item_btn(
                        tokens,
                        text("Edit").size(tokens.fs(12.0)).width(Length::Fill),
                        false,
                        PlansMsg::OpenPlan {
                            path: menu_path.clone(),
                            edit: true,
                        },
                    )
                    .width(Length::Fill),
                    fav_item_btn(
                        tokens,
                        text("Rename").size(tokens.fs(12.0)).width(Length::Fill),
                        false,
                        PlansMsg::StartRename(menu_path.clone()),
                    )
                    .width(Length::Fill),
                    fav_item_btn(
                        tokens,
                        text("Copy").size(tokens.fs(12.0)).width(Length::Fill),
                        false,
                        PlansMsg::CopyPlan(menu_path.clone()),
                    )
                    .width(Length::Fill),
                    destructive_btn(
                        tokens,
                        "Delete",
                        PlansMsg::RequestDeletePlan(menu_path.clone()),
                    )
                    .width(Length::Fill),
                ]
                .spacing(5),
                220.0,
            );
            let modal = container(mouse_area(menu_card))
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(alignment::Horizontal::Center)
                .align_y(alignment::Vertical::Center);

            return stack![base, dismiss, modal]
                .width(Length::Fill)
                .height(Length::Fill)
                .into();
        }

        base.into()
    }

    fn view_detail<'a>(&'a self, tokens: &'a StyleTokens) -> Option<Element<'a, Self::Message>> {
        self.active_plan.as_ref()?;
        Some(self.view_detail_inner(tokens))
    }

    fn view_standalone<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        if self.active_plan.is_some() {
            row![
                container(TabModule::view(self, tokens)).width(Length::FillPortion(1)),
                container(self.view_detail_inner(tokens)).width(Length::FillPortion(1)),
            ]
            .spacing(12)
            .height(Length::Fill)
            .into()
        } else {
            TabModule::view(self, tokens)
        }
    }

    fn subscription(&self, _drawer_open: bool) -> Subscription<Self::Message> {
        Subscription::none()
    }

    fn shutdown(&mut self) {
        self.writer.flush();
    }
}

pub fn build() -> Box<dyn DynTabModule> {
    Box::new(PlansTab::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_plans_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "lily_iced_plans_{}_{}",
            tag,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn plans_dir_resolution_uses_config_or_falls_back_to_documents_plans() {
        let home = Path::new("/tmp/test_home");
        assert_eq!(
            resolve_plans_dir_from("", home),
            PathBuf::from("/tmp/test_home/Documents/plans")
        );
        assert_eq!(
            resolve_plans_dir_from("~/documents/plans", home),
            PathBuf::from("/tmp/test_home/documents/plans")
        );
        assert_eq!(
            resolve_plans_dir_from("/var/notes/plans", home),
            PathBuf::from("/var/notes/plans")
        );
    }

    #[test]
    fn checkbox_parsing_classification_and_progress_counting() {
        assert_eq!(parse_checkbox_line("* [ ] Milk"), Some((false, "Milk")));
        assert_eq!(parse_checkbox_line("- [x] Bread"), Some((true, "Bread")));
        assert_eq!(parse_checkbox_line("- [X] Eggs"), Some((true, "Eggs")));
        assert_eq!(parse_checkbox_line("* plain bullet"), None);

        assert_eq!(classify_line("# Header"), LineKind::H1("Header".into()));
        assert_eq!(classify_line("## Sub"), LineKind::H2("Sub".into()));
        assert_eq!(classify_line("======"), LineKind::Divider);
        assert_eq!(classify_line("Step 1: Go"), LineKind::Step("Step 1: Go".into()));
        assert_eq!(
            classify_line("      (indented note)"),
            LineKind::Subnote("(indented note)".into())
        );

        let doc = PlanDocument::from_str(
            "# GROCERIES\n* [ ] Apples\n- [x] Coffee\n* [X] Tea\n* Extra\n",
        );
        assert_eq!(doc.progress(), (2, 3));
    }

    #[test]
    fn document_mutations_toggle_edit_delete_reorder_and_composer_append() {
        let mut doc = PlanDocument::from_str("# TODO\n* [ ] First\n* [ ] Second\n");
        assert!(doc.toggle_checkbox(1));
        assert_eq!(doc.lines[1], "* [x] First");
        assert_eq!(doc.progress(), (1, 2));

        assert!(doc.toggle_checkbox(1));
        assert_eq!(doc.lines[1], "* [ ] First");

        assert!(doc.move_line_down(1));
        assert_eq!(doc.lines, vec!["# TODO", "* [ ] Second", "* [ ] First"]);

        assert!(doc.move_line_up(2));
        assert_eq!(doc.lines, vec!["# TODO", "* [ ] First", "* [ ] Second"]);

        assert!(doc.replace_line(2, "* [x] Edited".to_string()));
        assert_eq!(doc.lines[2], "* [x] Edited");

        assert!(doc.append_formatted(FormatKind::Check, "Third"));
        assert!(doc.append_formatted(FormatKind::Subnote, "detail"));
        doc.append_divider();
        assert_eq!(doc.lines[3], "* [ ] Third");
        assert_eq!(doc.lines[4], "      (detail)");
        assert_eq!(doc.lines[5], PLAN_DIVIDER_LINE);

        assert!(doc.delete_line(5));
        assert_eq!(doc.lines.len(), 5);
    }

    #[test]
    fn debounced_atomic_writer_flushes_cleanly_to_disk() {
        let dir = temp_plans_dir("writer");
        let file_path = dir.join("weekly.md");
        let writer = PlanFileWriter::new(5000);

        let _task = writer.save_debounced(
            file_path.clone(),
            "# WEEKLY\n* [x] Ship batch 4\n".to_string(),
            (),
        );
        writer.flush();

        let disk = fs::read_to_string(&file_path).unwrap();
        assert_eq!(disk, "# WEEKLY\n* [x] Ship batch 4\n");
        assert_eq!(sanitize_plan_stem("  My Cool Plan!  "), "my_cool_plan");

        let _ = fs::remove_dir_all(&dir);
    }
}
