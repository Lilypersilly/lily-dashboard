// @dash-id: calendar
// @dash-title: Calendar
// @dash-icon: 󰃭
// @dash-lifecycle: stateless

//! Monthly calendar grid with per-day notes and reminders.
//!
//! Dates with notes are marked on the monthly grid and persisted to
//! `~/.config/lily-dashboard/calendar_events.json` via `ModuleStorage`
//! (900ms debounced atomic writes + `flush()`).

use iced::widget::{column, container, row, text, Id as WidgetId, Space};
use iced::{Alignment, Element, Length, Subscription, Task};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::core::events::{BusEvent, CoreEvent};
use crate::core::lily_config_dir;
use crate::core::module::{
    DynTabModule, ModuleContext, ModuleKind, ModuleLifecycle, TabMeta, TabModule,
};
use crate::core::storage::ModuleStorage;
use crate::style::css::WidgetState;
use crate::style::frame::StyledFrame;
use crate::style::widgets::{
    fav_item_btn, line_del_btn, plan_fmt_btn, primary_btn, section_header, subnote, sys_card,
    themed_input, themed_scrollable,
};
use crate::style::StyleTokens;

pub const CALENDAR_INPUT_ID: &str = "calendar-note-input";

const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

const SHORT_MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

const SHORT_WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CivilDate {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl CivilDate {
    pub fn new(year: i32, month: u32, day: u32) -> Self {
        let m = month.clamp(1, 12);
        let d = day.clamp(1, days_in_month(year, m));
        Self {
            year,
            month: m,
            day: d,
        }
    }

    pub fn key(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    pub fn pretty(self) -> String {
        let wd = SHORT_WEEKDAYS[weekday_sun0(self.year, self.month, self.day) as usize];
        let mon = SHORT_MONTHS[(self.month.saturating_sub(1) as usize).min(11)];
        format!("{}, {:02} {} {}", wd, self.day, mon, self.year)
    }
}

pub fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = year as i64 - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Howard Hinnant's days-to-civil algorithm (from days since 1970-01-01).
pub fn civil_from_days(days_since_epoch: i64) -> CivilDate {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    CivilDate::new(year, m as u32, d as u32)
}

/// Day of week where Sunday = 0 .. Saturday = 6.
pub fn weekday_sun0(year: i32, month: u32, day: u32) -> u32 {
    // 1970-01-01 was a Thursday (4)
    (days_from_civil(year, month, day) + 4).rem_euclid(7) as u32
}

pub fn shift_month(year: i32, month: u32, delta: i32) -> (i32, u32) {
    let total_months = year * 12 + (month as i32 - 1) + delta;
    let next_year = total_months.div_euclid(12);
    let next_month = total_months.rem_euclid(12) as u32 + 1;
    (next_year, next_month)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalendarCell {
    pub date: CivilDate,
    pub in_current_month: bool,
}

pub fn month_grid(year: i32, month: u32) -> Vec<CalendarCell> {
    let first_wd = weekday_sun0(year, month, 1);
    let dim = days_in_month(year, month);
    let (prev_y, prev_m) = shift_month(year, month, -1);
    let prev_dim = days_in_month(prev_y, prev_m);
    let (next_y, next_m) = shift_month(year, month, 1);

    let mut cells = Vec::with_capacity(42);
    for i in 0..first_wd {
        let day = prev_dim - first_wd + 1 + i;
        cells.push(CalendarCell {
            date: CivilDate::new(prev_y, prev_m, day),
            in_current_month: false,
        });
    }
    for day in 1..=dim {
        cells.push(CalendarCell {
            date: CivilDate::new(year, month, day),
            in_current_month: true,
        });
    }
    let mut next_day = 1u32;
    while cells.len() < 42 {
        cells.push(CalendarCell {
            date: CivilDate::new(next_y, next_m, next_day),
            in_current_month: false,
        });
        next_day += 1;
    }
    cells
}

fn today_local() -> CivilDate {
    if let Ok(out) = Command::new("date").arg("+%Y-%m-%d").output() {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            let mut parts = s.trim().split('-');
            if let (Some(y), Some(m), Some(d)) = (
                parts.next().and_then(|v| v.parse::<i32>().ok()),
                parts.next().and_then(|v| v.parse::<u32>().ok()),
                parts.next().and_then(|v| v.parse::<u32>().ok()),
            ) {
                return CivilDate::new(y, m, d);
            }
        }
    }
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    civil_from_days(secs.div_euclid(86_400))
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq, Eq)]
pub struct CalendarStore {
    /// Map of "YYYY-MM-DD" -> list of reminder/event strings
    #[serde(default)]
    pub events: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug)]
pub enum CalendarMsg {
    PrevYear,
    PrevMonth,
    NextMonth,
    NextYear,
    JumpToday,
    SelectDate(CivilDate),
    NoteInputChanged(String),
    AddNote,
    StartEditNote(usize),
    EditNoteInputChanged(String),
    CommitEditNote,
    CancelEditNote,
    RemoveNote(usize),
    Persisted,
}

pub struct CalendarTab {
    storage: ModuleStorage,
    store: CalendarStore,
    today: CivilDate,
    view_year: i32,
    view_month: u32,
    selected: CivilDate,
    note_input: String,
    editing_idx: Option<usize>,
    editing_input: String,
}

impl CalendarTab {
    pub fn new() -> Self {
        let storage = ModuleStorage::at_path(lily_config_dir().join("calendar_events.json"), false);
        Self::with_storage(storage, today_local())
    }

    pub fn with_storage(storage: ModuleStorage, today: CivilDate) -> Self {
        let store: CalendarStore = storage.load().unwrap_or_default();
        Self {
            storage,
            store,
            today,
            view_year: today.year,
            view_month: today.month,
            selected: today,
            note_input: String::new(),
            editing_idx: None,
            editing_input: String::new(),
        }
    }

    pub fn notes_for_date(&self, date: CivilDate) -> &[String] {
        self.store
            .events
            .get(&date.key())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn has_notes(&self, date: CivilDate) -> bool {
        self.store
            .events
            .get(&date.key())
            .is_some_and(|v| !v.is_empty())
    }

    pub fn add_note_to_selected(&mut self, raw: &str) -> bool {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.store
            .events
            .entry(self.selected.key())
            .or_default()
            .push(trimmed.to_string());
        true
    }

    pub fn edit_note_on_selected(&mut self, idx: usize, raw: &str) -> bool {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        let key = self.selected.key();
        if let Some(list) = self.store.events.get_mut(&key) {
            if let Some(slot) = list.get_mut(idx) {
                *slot = trimmed.to_string();
                return true;
            }
        }
        false
    }

    pub fn remove_note_from_selected(&mut self, idx: usize) -> bool {
        let key = self.selected.key();
        let mut removed = false;
        let mut empty_now = false;
        if let Some(list) = self.store.events.get_mut(&key) {
            if idx < list.len() {
                list.remove(idx);
                removed = true;
            }
            empty_now = list.is_empty();
        }
        if empty_now {
            self.store.events.remove(&key);
        }
        removed
    }

    fn persist_task(&self) -> Task<CalendarMsg> {
        self.storage
            .save_debounced(&self.store, CalendarMsg::Persisted)
    }

    fn day_cell<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        cell: CalendarCell,
    ) -> Element<'a, CalendarMsg> {
        let is_selected = cell.date == self.selected;
        let is_today = cell.date == self.today;
        let marked = self.has_notes(cell.date);

        let state = WidgetState {
            selected: is_selected,
            active: is_selected || is_today,
            ..WidgetState::default()
        };

        let (idle, hover, pressed) = tokens.secondary_btn_frame_styles(
            &["lily-calendar", "plan-fmt-btn"],
            state,
            is_selected,
        );

        let mut idle = idle;
        if !cell.in_current_month {
            idle.opacity *= 0.55;
        }

        let num_color = if is_selected {
            idle.text_color.unwrap_or_else(|| tokens.bg_contrast(1.0))
        } else if !cell.in_current_month {
            tokens.fg_muted()
        } else if is_today {
            tokens.accent2(1.0)
        } else {
            tokens.fg_main()
        };

        let dot_str = if marked { "•" } else { " " };
        let dot_color = if is_selected {
            num_color
        } else {
            tokens.accent2(0.95)
        };

        let content = column![
            text(cell.date.day.to_string()).size(tokens.fs(11.0)).color(num_color),
            text(dot_str).size(tokens.fs(9.0)).color(dot_color),
        ]
        .spacing(0)
        .align_x(Alignment::Center);

        StyledFrame::new(content)
            .on_press(CalendarMsg::SelectDate(cell.date))
            .padding([3, 2])
            .width(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::Center)
            .style(idle)
            .hover_style(hover)
            .pressed_style(pressed)
            .into()
    }
}

impl TabModule for CalendarTab {
    type Message = CalendarMsg;

    fn meta(&self) -> TabMeta {
        TabMeta {
            id: "calendar",
            title: "Calendar",
            icon: "󰃭",
            lifecycle: ModuleLifecycle::Stateless,
            kind: ModuleKind::Tab,
            system_tab_title: None,
            has_detail_pane: false,
        }
    }

    fn primary_input_id(&self, _search_first: bool) -> Option<&'static str> {
        Some(CALENDAR_INPUT_ID)
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        match msg {
            CalendarMsg::PrevYear => {
                self.view_year -= 1;
                self.editing_idx = None;
                ctx.play_sound("button_click");
                Task::none()
            }
            CalendarMsg::PrevMonth => {
                let (y, m) = shift_month(self.view_year, self.view_month, -1);
                self.view_year = y;
                self.view_month = m;
                self.editing_idx = None;
                ctx.play_sound("button_click");
                Task::none()
            }
            CalendarMsg::NextMonth => {
                let (y, m) = shift_month(self.view_year, self.view_month, 1);
                self.view_year = y;
                self.view_month = m;
                self.editing_idx = None;
                ctx.play_sound("button_click");
                Task::none()
            }
            CalendarMsg::NextYear => {
                self.view_year += 1;
                self.editing_idx = None;
                ctx.play_sound("button_click");
                Task::none()
            }
            CalendarMsg::JumpToday => {
                self.selected = self.today;
                self.view_year = self.today.year;
                self.view_month = self.today.month;
                self.editing_idx = None;
                ctx.play_sound("button_click");
                Task::none()
            }
            CalendarMsg::SelectDate(date) => {
                self.selected = date;
                self.view_year = date.year;
                self.view_month = date.month;
                self.editing_idx = None;
                self.editing_input.clear();
                ctx.play_sound("button_click");
                Task::none()
            }
            CalendarMsg::NoteInputChanged(val) => {
                self.note_input = val;
                Task::none()
            }
            CalendarMsg::AddNote => {
                let txt = self.note_input.clone();
                if self.add_note_to_selected(&txt) {
                    self.note_input.clear();
                    ctx.play_sound("button_click");
                    return self.persist_task();
                }
                Task::none()
            }
            CalendarMsg::StartEditNote(idx) => {
                if let Some(existing) = self.notes_for_date(self.selected).get(idx).cloned() {
                    self.editing_idx = Some(idx);
                    self.editing_input = existing;
                }
                Task::none()
            }
            CalendarMsg::EditNoteInputChanged(val) => {
                self.editing_input = val;
                Task::none()
            }
            CalendarMsg::CommitEditNote => {
                if let Some(idx) = self.editing_idx.take() {
                    let updated = self.editing_input.clone();
                    self.editing_input.clear();
                    if self.edit_note_on_selected(idx, &updated) {
                        ctx.play_sound("button_click");
                        return self.persist_task();
                    }
                }
                Task::none()
            }
            CalendarMsg::CancelEditNote => {
                self.editing_idx = None;
                self.editing_input.clear();
                Task::none()
            }
            CalendarMsg::RemoveNote(idx) => {
                if self.remove_note_from_selected(idx) {
                    self.editing_idx = None;
                    self.editing_input.clear();
                    ctx.play_sound("destructive_click");
                    return self.persist_task();
                }
                Task::none()
            }
            CalendarMsg::Persisted => Task::none(),
        }
    }

    fn on_event(&mut self, event: &BusEvent, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        if let BusEvent::Core(CoreEvent::DrawerToggled(false)) = event {
            self.storage.flush();
        }
        Task::none()
    }

    fn on_hide(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.storage.flush();
        Task::none()
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        let header = row![
            section_header(tokens, &self.today.pretty()),
            Space::new().width(Length::Fill),
            line_del_btn(tokens, "Today", CalendarMsg::JumpToday),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let month_label = format!(
            "{} {}",
            MONTH_NAMES[(self.view_month.saturating_sub(1) as usize).min(11)],
            self.view_year
        );

        let nav_bar = row![
            plan_fmt_btn(tokens, text("«").size(tokens.fs(11.0)), false, CalendarMsg::PrevYear),
            plan_fmt_btn(tokens, text("‹").size(tokens.fs(11.0)), false, CalendarMsg::PrevMonth),
            text(month_label)
                .size(tokens.fs(13.0))
                .color(tokens.accent2(1.0))
                .width(Length::Fill)
                .align_x(iced::alignment::Horizontal::Center),
            plan_fmt_btn(tokens, text("›").size(tokens.fs(11.0)), false, CalendarMsg::NextMonth),
            plan_fmt_btn(tokens, text("»").size(tokens.fs(11.0)), false, CalendarMsg::NextYear),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        let mut weekday_row = row![].spacing(3).width(Length::Fill);
        for wd in ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"] {
            weekday_row = weekday_row.push(
                text(wd)
                    .size(tokens.fs(10.0))
                    .color(tokens.fg_muted())
                    .width(Length::Fill)
                    .align_x(iced::alignment::Horizontal::Center),
            );
        }

        let cells = month_grid(self.view_year, self.view_month);
        let mut grid_col = column![nav_bar, weekday_row].spacing(4).width(Length::Fill);
        for week in cells.chunks(7) {
            let mut week_row = row![].spacing(3).width(Length::Fill);
            for cell in week {
                week_row = week_row.push(self.day_cell(tokens, *cell));
            }
            grid_col = grid_col.push(week_row);
        }

        let cal_card = sys_card(tokens, grid_col);

        let notes = self.notes_for_date(self.selected);
        let notes_hdr = text(format!("NOTES • {}", self.selected.pretty()))
            .size(tokens.fs(11.0))
            .color(tokens.accent(1.0));

        let mut notes_col = column![].spacing(4).width(Length::Fill);
        if notes.is_empty() {
            notes_col = notes_col.push(subnote(tokens, "No notes for this day."));
        } else {
            for (idx, note) in notes.iter().enumerate() {
                if self.editing_idx == Some(idx) {
                    notes_col = notes_col.push(
                        row![
                            themed_input(
                                tokens,
                                "Edit note...",
                                &self.editing_input,
                                CalendarMsg::EditNoteInputChanged,
                            )
                            .on_submit(CalendarMsg::CommitEditNote)
                            .width(Length::Fill),
                            line_del_btn(tokens, "Save", CalendarMsg::CommitEditNote),
                            line_del_btn(tokens, "×", CalendarMsg::CancelEditNote),
                        ]
                        .spacing(4)
                        .align_y(Alignment::Center),
                    );
                } else {
                    notes_col = notes_col.push(
                        row![
                            fav_item_btn(
                                tokens,
                                text(note.clone())
                                    .size(tokens.fs(12.0))
                                    .color(tokens.fg_main())
                                    .width(Length::Fill),
                                false,
                                CalendarMsg::StartEditNote(idx),
                            )
                            .width(Length::Fill),
                            line_del_btn(tokens, "×", CalendarMsg::RemoveNote(idx)),
                        ]
                        .spacing(4)
                        .align_y(Alignment::Center),
                    );
                }
            }
        }

        let notes_scroll = themed_scrollable(tokens, container(notes_col).width(Length::Fill))
            .height(Length::Fill)
            .width(Length::Fill);

        let add_row = row![
            themed_input(
                tokens,
                "Add note / event for day...",
                &self.note_input,
                CalendarMsg::NoteInputChanged,
            )
            .id(WidgetId::new(CALENDAR_INPUT_ID))
            .on_submit(CalendarMsg::AddNote)
            .width(Length::Fill),
            primary_btn(tokens, "+", CalendarMsg::AddNote),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        column![header, cal_card, notes_hdr, notes_scroll, add_row]
            .spacing(8)
            .height(Length::Fill)
            .width(Length::Fill)
            .into()
    }

    fn subscription(&self, _drawer_open: bool) -> Subscription<Self::Message> {
        Subscription::none()
    }

    fn shutdown(&mut self) {
        self.storage.flush();
    }
}

pub fn build() -> Box<dyn DynTabModule> {
    Box::new(CalendarTab::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_cal_file(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lily_iced_cal_{}_{}",
            tag,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("calendar_events.json")
    }

    #[test]
    fn gregorian_leap_years_weekdays_and_month_grid_bounds() {
        assert!(is_leap_year(2024));
        assert!(!is_leap_year(2100));
        assert!(is_leap_year(2000));
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2025, 2), 28);

        // 2026-12-03 is Thursday (4)
        assert_eq!(weekday_sun0(2026, 12, 3), 4);
        assert_eq!(CivilDate::new(2026, 12, 3).pretty(), "Thu, 03 Dec 2026");

        assert_eq!(shift_month(2026, 1, -1), (2025, 12));
        assert_eq!(shift_month(2026, 12, 1), (2027, 1));

        let grid = month_grid(2026, 12);
        assert_eq!(grid.len(), 42);
        assert_eq!(grid[0].date, CivilDate::new(2026, 11, 29));
        assert!(!grid[0].in_current_month);
        assert_eq!(grid[2].date, CivilDate::new(2026, 12, 1));
        assert!(grid[2].in_current_month);
        assert_eq!(grid[32].date, CivilDate::new(2026, 12, 31));
        assert!(grid[32].in_current_month);
        assert_eq!(grid[33].date, CivilDate::new(2027, 1, 1));
        assert!(!grid[33].in_current_month);
    }

    #[test]
    fn calendar_events_json_persistence_add_edit_remove_and_flush() {
        let path = temp_cal_file("persistence");
        let today = CivilDate::new(2026, 12, 3);
        let storage = ModuleStorage::at_path(path.clone(), false).with_debounce(5000);
        let mut tab = CalendarTab::with_storage(storage.clone(), today);

        assert!(tab.add_note_to_selected("Dentist at 14:00"));
        assert!(tab.add_note_to_selected("Ship Batch 4"));
        assert!(!tab.add_note_to_selected("   "));
        assert!(tab.has_notes(today));
        assert_eq!(
            tab.notes_for_date(today),
            &["Dentist at 14:00", "Ship Batch 4"]
        );

        assert!(tab.edit_note_on_selected(0, "Dentist at 15:30"));
        let _ = tab.persist_task();
        TabModule::shutdown(&mut tab);

        let reloaded = CalendarTab::with_storage(
            ModuleStorage::at_path(path.clone(), false),
            today,
        );
        assert_eq!(
            reloaded.notes_for_date(today),
            &["Dentist at 15:30", "Ship Batch 4"]
        );

        let mut tab2 = reloaded;
        assert!(tab2.remove_note_from_selected(0));
        assert!(tab2.remove_note_from_selected(0));
        assert!(!tab2.has_notes(today));
        let _ = tab2.persist_task();
        TabModule::shutdown(&mut tab2);

        let raw = std::fs::read_to_string(&path).unwrap();
        let parsed: CalendarStore = serde_json::from_str(&raw).unwrap();
        assert!(parsed.events.is_empty());

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
