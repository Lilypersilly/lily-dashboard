// @dash-id: timers
// @dash-title: Timers
// @dash-icon: 󰔟
// @dash-lifecycle: stateful

//! Countdown timers and process-watcher alerts tab.
//!
//! Supports simple & compound durations (`15m`, `1h30m`, `45s`) as well as
//! watching a running PID until it exits or sits at `<1%` CPU for 3s, firing
//! `notify-send` + audio completion alert (`0 Hz` idle when no jobs active).

use iced::widget::{
    column, container, row, text, Id as WidgetId, Space,
};
use iced::{Alignment, Element, Length, Subscription, Task};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use crate::chrome::spawn_blocking_task;
use crate::core::events::{BusEvent, CoreEvent};
use crate::core::module::{
    DynTabModule, ModuleContext, ModuleKind, ModuleLifecycle, TabMeta, TabModule,
};
use crate::core::sounds::play_alert_sound;
use crate::core::storage::ModuleStorage;
use crate::style::widgets::{
    fav_item_btn, icon_text, line_del_btn, plan_fmt_btn, primary_btn, score_badge, search_bar,
    section_header, subnote, themed_input, themed_scrollable,
};
use crate::style::StyleTokens;

pub const TIMERS_DURATION_INPUT_ID: &str = "timers-duration-input";
pub const TIMERS_SEARCH_INPUT_ID: &str = "timers-search-input";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TimersSubTab {
    #[default]
    Timers,
    Watchers,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchCondition {
    OnClose,
    OnIdle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessCandidate {
    pub pid: String,
    pub cpu: String,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct ProcessJob {
    pub pid: String,
    pub name: String,
    pub condition: WatchCondition,
    pub idle_ticks: u8,
}

#[derive(Clone, Debug)]
pub struct TimerJob {
    pub id: u64,
    pub title: String,
    pub end_time: Instant,
    pub original_duration: Duration,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct TimersPersisted {
    sub_tab: TimersSubTab,
    presets: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum TimersMsg {
    SwitchSubTab(TimersSubTab),
    DurationInputChanged(String),
    StartTimer,
    StartPreset(String),
    CancelTimer(u64),
    ProcessSearchChanged(String),
    ProcessesLoaded(u64, Vec<ProcessCandidate>),
    AddWatcher(ProcessCandidate, WatchCondition),
    CancelWatcher(String),
    Tick,
    WatcherPollDone(Vec<(String, bool, Option<f32>)>),
    Persisted,
}

pub struct TimersTab {
    storage: ModuleStorage,
    sub_tab: TimersSubTab,
    duration_input: String,
    duration_error: Option<String>,
    presets: Vec<String>,
    next_id: u64,
    timer_jobs: Vec<TimerJob>,
    process_jobs: Vec<ProcessJob>,
    process_search: String,
    search_gen: u64,
    candidates: Vec<ProcessCandidate>,
    watcher_poll_in_flight: bool,
    last_badge: Option<String>,
}

impl TimersTab {
    pub fn new() -> Self {
        let storage = ModuleStorage::new("timers", false);
        let saved: TimersPersisted = storage.load().unwrap_or_default();
        let presets = if saved.presets.is_empty() {
            vec![
                "5m".to_string(),
                "15m".to_string(),
                "25m".to_string(),
                "1h".to_string(),
            ]
        } else {
            saved.presets
        };

        Self {
            storage,
            sub_tab: saved.sub_tab,
            duration_input: String::new(),
            duration_error: None,
            presets,
            next_id: 1,
            timer_jobs: Vec::new(),
            process_jobs: Vec::new(),
            process_search: String::new(),
            search_gen: 1,
            candidates: Vec::new(),
            watcher_poll_in_flight: false,
            last_badge: None,
        }
    }

    fn persist_task(&self) -> Task<TimersMsg> {
        let state = TimersPersisted {
            sub_tab: self.sub_tab,
            presets: self.presets.clone(),
        };
        self.storage.save_debounced(&state, TimersMsg::Persisted)
    }

    fn sync_badge(&mut self, ctx: &mut ModuleContext<'_>) {
        let now = Instant::now();
        let next_badge = if !self.timer_jobs.is_empty() {
            self.timer_jobs
                .iter()
                .map(|j| j.end_time.saturating_duration_since(now))
                .min()
                .map(format_duration)
        } else if !self.process_jobs.is_empty() {
            Some(format!("󰈈 {}", self.process_jobs.len()))
        } else {
            None
        };

        if next_badge != self.last_badge {
            self.last_badge = next_badge.clone();
            ctx.events.publish(CoreEvent::SidebarBadgeChanged {
                tab_id: "timers".to_string(),
                badge: next_badge,
            });
        }
    }

    #[allow(dead_code)]
    pub fn summary_line(&self) -> String {
        let now = Instant::now();
        if let Some(soonest) = self
            .timer_jobs
            .iter()
            .map(|j| (&j.title, j.end_time.saturating_duration_since(now)))
            .min_by_key(|(_, d)| *d)
        {
            format!("{} ({})", soonest.0, format_duration(soonest.1))
        } else if !self.process_jobs.is_empty() {
            format!("󰈈 {} watched", self.process_jobs.len())
        } else {
            "No active timers".to_string()
        }
    }
}

impl Default for TimersTab {
    fn default() -> Self {
        Self::new()
    }
}

impl TabModule for TimersTab {
    type Message = TimersMsg;

    fn meta(&self) -> TabMeta {
        TabMeta {
            id: "timers",
            title: "Timers",
            icon: "󰔟",
            lifecycle: ModuleLifecycle::Stateful,
            kind: ModuleKind::Tab,
            system_tab_title: None,
            has_detail_pane: false,
        }
    }

    fn shutdown(&mut self) {
        self.storage.flush();
    }

    fn badge(&self) -> Option<String> {
        self.last_badge.clone()
    }

    fn primary_input_id(&self, _search_first: bool) -> Option<&'static str> {
        Some(TimersTab::primary_input_id(self, _search_first))
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        match msg {
            TimersMsg::SwitchSubTab(tab) => {
                self.sub_tab = tab;
                ctx.play_sound("button_click");
                if tab == TimersSubTab::Watchers {
                    self.process_search.clear();
                    self.candidates.clear();
                    self.search_gen = self.search_gen.wrapping_add(1);
                }
                self.persist_task()
            }
            TimersMsg::DurationInputChanged(val) => {
                self.duration_input = val;
                self.duration_error = None;
                Task::none()
            }
            TimersMsg::StartTimer => {
                let raw = self.duration_input.trim().to_string();
                if let Some(dur) = parse_duration(&raw) {
                    let id = self.next_id;
                    self.next_id += 1;
                    self.timer_jobs.push(TimerJob {
                        id,
                        title: raw,
                        end_time: Instant::now() + dur,
                        original_duration: dur,
                    });
                    self.duration_input.clear();
                    self.duration_error = None;
                    self.sync_badge(ctx);
                    ctx.play_sound("button_click");
                } else {
                    self.duration_error = Some("Invalid! Use 15m, 1h30m, 45s, etc.".to_string());
                }
                Task::none()
            }
            TimersMsg::StartPreset(preset) => {
                if let Some(dur) = parse_duration(&preset) {
                    let id = self.next_id;
                    self.next_id += 1;
                    self.timer_jobs.push(TimerJob {
                        id,
                        title: preset,
                        end_time: Instant::now() + dur,
                        original_duration: dur,
                    });
                    self.duration_error = None;
                    self.sync_badge(ctx);
                    ctx.play_sound("button_click");
                }
                Task::none()
            }
            TimersMsg::CancelTimer(id) => {
                self.timer_jobs.retain(|t| t.id != id);
                self.sync_badge(ctx);
                ctx.play_sound("button_click");
                Task::none()
            }
            TimersMsg::ProcessSearchChanged(query) => {
                self.process_search = query.clone();
                self.search_gen = self.search_gen.wrapping_add(1);
                let gen = self.search_gen;
                if query.trim().is_empty() {
                    self.candidates.clear();
                    return Task::none();
                }
                spawn_blocking_task(move || {
                    TimersMsg::ProcessesLoaded(gen, scan_processes(&query))
                })
            }
            TimersMsg::ProcessesLoaded(gen, list) => {
                if gen == self.search_gen {
                    self.candidates = list;
                }
                Task::none()
            }
            TimersMsg::AddWatcher(cand, cond) => {
                if !self.process_jobs.iter().any(|p| p.pid == cand.pid) {
                    self.process_jobs.push(ProcessJob {
                        pid: cand.pid,
                        name: cand.name,
                        condition: cond,
                        idle_ticks: 0,
                    });
                }
                self.process_search.clear();
                self.candidates.clear();
                self.search_gen = self.search_gen.wrapping_add(1);
                self.sync_badge(ctx);
                ctx.play_sound("button_click");
                Task::none()
            }
            TimersMsg::CancelWatcher(pid) => {
                self.process_jobs.retain(|p| p.pid != pid);
                self.sync_badge(ctx);
                ctx.play_sound("button_click");
                Task::none()
            }
            TimersMsg::Tick => {
                let now = Instant::now();
                let mut i = 0;
                while i < self.timer_jobs.len() {
                    if now >= self.timer_jobs[i].end_time {
                        let job = self.timer_jobs.remove(i);
                        play_alert_sound(
                            "Timer Finished",
                            &format!("Your {} timer is up!", job.title),
                        );
                    } else {
                        i += 1;
                    }
                }
                self.sync_badge(ctx);

                if self.process_jobs.is_empty() || self.watcher_poll_in_flight {
                    Task::none()
                } else {
                    self.watcher_poll_in_flight = true;
                    let jobs: Vec<(String, WatchCondition)> = self
                        .process_jobs
                        .iter()
                        .map(|j| (j.pid.clone(), j.condition.clone()))
                        .collect();
                    spawn_blocking_task(move || {
                        TimersMsg::WatcherPollDone(poll_watched_processes(jobs))
                    })
                }
            }
            TimersMsg::WatcherPollDone(results) => {
                self.watcher_poll_in_flight = false;
                for (pid, alive, cpu_opt) in results {
                    if let Some(idx) = self.process_jobs.iter().position(|j| j.pid == pid) {
                        if !alive {
                            let job = self.process_jobs.remove(idx);
                            if job.condition == WatchCondition::OnClose {
                                play_alert_sound(
                                    "Process Closed",
                                    &format!("{} has finished running.", job.name),
                                );
                            } else {
                                play_alert_sound(
                                    "Process Finished",
                                    &format!("{} closed.", job.name),
                                );
                            }
                        } else if self.process_jobs[idx].condition == WatchCondition::OnIdle {
                            if let Some(cpu) = cpu_opt {
                                if cpu < 1.0 {
                                    self.process_jobs[idx].idle_ticks += 1;
                                    if self.process_jobs[idx].idle_ticks >= 3 {
                                        let job = self.process_jobs.remove(idx);
                                        play_alert_sound(
                                            "Process Idle",
                                            &format!(
                                                "{} has dropped to 0% CPU (Finished installing/downloading).",
                                                job.name
                                            ),
                                        );
                                    }
                                } else {
                                    self.process_jobs[idx].idle_ticks = 0;
                                }
                            }
                        }
                    }
                }
                self.sync_badge(ctx);
                Task::none()
            }
            TimersMsg::Persisted => Task::none(),
        }
    }

    fn on_event(
        &mut self,
        _event: &BusEvent,
        _ctx: &mut ModuleContext<'_>,
    ) -> Task<Self::Message> {
        Task::none()
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        let sub_nav = row![
            plan_fmt_btn(
                tokens,
                text("Standard Timers").size(tokens.fs(12.0)),
                self.sub_tab == TimersSubTab::Timers,
                TimersMsg::SwitchSubTab(TimersSubTab::Timers),
            )
            .width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text("Process Watchers").size(tokens.fs(12.0)),
                self.sub_tab == TimersSubTab::Watchers,
                TimersMsg::SwitchSubTab(TimersSubTab::Watchers),
            )
            .width(Length::Fill),
        ]
        .spacing(6);

        let body: Element<'a, TimersMsg> = match self.sub_tab {
            TimersSubTab::Timers => self.view_timers(tokens),
            TimersSubTab::Watchers => self.view_watchers(tokens),
        };

        column![sub_nav, body]
            .spacing(10)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn subscription(&self, _drawer_open: bool) -> Subscription<Self::Message> {
        // ZERO-IDLE: only tick when there is at least one active timer or process watcher.
        if self.timer_jobs.is_empty() && self.process_jobs.is_empty() {
            Subscription::none()
        } else {
            iced::time::every(Duration::from_secs(1)).map(|_| TimersMsg::Tick)
        }
    }
}

impl TimersTab {
    pub fn primary_input_id(&self, _search_first: bool) -> &'static str {
        if self.sub_tab == TimersSubTab::Watchers {
            TIMERS_SEARCH_INPUT_ID
        } else {
            TIMERS_DURATION_INPUT_ID
        }
    }

    fn view_timers<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, TimersMsg> {
        let input_row = row![
            themed_input(
                tokens,
                "e.g. '15m', '2h', or '45s'...",
                &self.duration_input,
                TimersMsg::DurationInputChanged,
            )
            .id(WidgetId::new(TIMERS_DURATION_INPUT_ID))
            .on_submit(TimersMsg::StartTimer)
            .width(Length::Fill),
            primary_btn(tokens, "Start Timer", TimersMsg::StartTimer),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let mut presets_row = row![].spacing(6);
        for p in &self.presets {
            presets_row = presets_row.push(plan_fmt_btn(
                tokens,
                text(p.as_str()).size(tokens.fs(11.0)),
                false,
                TimersMsg::StartPreset(p.clone()),
            ));
        }

        let mut list_col = column![].spacing(6);
        let now = Instant::now();
        if self.timer_jobs.is_empty() {
            list_col = list_col.push(subnote(tokens, "No active timers."));
        } else {
            for job in &self.timer_jobs {
                let rem = job.end_time.saturating_duration_since(now);
                let top_r = row![
                    text(&job.title)
                        .size(tokens.fs(12.0))
                        .color(tokens.fg_main())
                        .width(Length::Fill),
                    text(format_duration(rem))
                        .size(tokens.fs(14.0))
                        .font(tokens.mono_font_bold())
                        .color(tokens.accent2(1.0)),
                    line_del_btn(tokens, "×", TimersMsg::CancelTimer(job.id)),
                ]
                .spacing(8)
                .align_y(Alignment::Center);

                list_col = list_col.push(top_r);
            }
        }

        let mut content = column![input_row, presets_row].spacing(8);
        if let Some(err) = &self.duration_error {
            content = content.push(text(err.as_str()).size(tokens.fs(12.0)).color(tokens.accent(1.0)));
        }
        content = content
            .push(Space::new().height(2))
            .push(section_header(tokens, "ACTIVE TIMERS"))
            .push(themed_scrollable(tokens, list_col).height(Length::Fill));

        content.height(Length::Fill).into()
    }

    fn view_watchers<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, TimersMsg> {
        let search = search_bar(
            tokens,
            "Search running apps (e.g. firefox, cargo)...",
            &self.process_search,
            Some(TIMERS_SEARCH_INPUT_ID),
            TimersMsg::ProcessSearchChanged,
            None,
        );

        let mut list_col = column![].spacing(6);

        if self.process_jobs.is_empty() {
            list_col = list_col.push(subnote(tokens, "No active process watchers."));
        } else {
            for job in &self.process_jobs {
                let cond_txt = if job.condition == WatchCondition::OnClose {
                    "Until Closed".to_string()
                } else if job.idle_ticks > 0 {
                    format!("Until Idle ({}/3)", job.idle_ticks)
                } else {
                    "Until Idle".to_string()
                };
                let r = row![
                    icon_text(tokens, "󰈈", 13.0).color(tokens.accent2(0.95)),
                    text(format!("Watching {} (PID {})", job.name, job.pid))
                        .size(tokens.fs(12.0))
                        .width(Length::Fill),
                    score_badge(tokens, cond_txt),
                    line_del_btn(
                        tokens,
                        "×",
                        TimersMsg::CancelWatcher(job.pid.clone()),
                    ),
                ]
                .spacing(8)
                .align_y(Alignment::Center);
                list_col = list_col.push(r);
            }
        }

        if !self.candidates.is_empty() {
            list_col = list_col
                .push(Space::new().height(4))
                .push(section_header(tokens, "FOUND RUNNING APPS"));
            for cand in self.candidates.iter().take(24) {
                let r = row![
                    fav_item_btn(
                        tokens,
                        row![
                            text(&cand.name)
                                .size(tokens.fs(12.0))
                                .color(tokens.fg_main())
                                .width(Length::Fill),
                            subnote(tokens, format!("PID {}", cand.pid)),
                        ]
                        .spacing(6)
                        .align_y(Alignment::Center),
                        false,
                        TimersMsg::AddWatcher(cand.clone(), WatchCondition::OnClose),
                    )
                    .width(Length::Fill),
                    plan_fmt_btn(
                        tokens,
                        text("A-Close").size(tokens.fs(11.0)),
                        false,
                        TimersMsg::AddWatcher(cand.clone(), WatchCondition::OnClose),
                    ),
                    plan_fmt_btn(
                        tokens,
                        text("A-Idle").size(tokens.fs(11.0)),
                        false,
                        TimersMsg::AddWatcher(cand.clone(), WatchCondition::OnIdle),
                    ),
                ]
                .spacing(6)
                .align_y(Alignment::Center);
                list_col = list_col.push(r);
            }
        } else if !self.process_search.trim().is_empty() {
            list_col = list_col.push(
                container(subnote(tokens, "No matching running processes found."))
                    .padding([8, 4]),
            );
        }

        column![
            search,
            section_header(tokens, "ACTIVE WATCHERS"),
            themed_scrollable(tokens, list_col).height(Length::Fill),
        ]
        .spacing(8)
        .height(Length::Fill)
        .into()
    }
}

pub fn parse_duration(input: &str) -> Option<Duration> {
    let s = input.trim().to_lowercase();
    let mut total_secs = 0u64;
    let mut current_num = String::new();

    for c in s.chars() {
        if c.is_ascii_digit() {
            current_num.push(c);
        } else if c == 'h' || c == 'm' || c == 's' {
            if let Ok(val) = current_num.parse::<u64>() {
                match c {
                    'h' => total_secs += val * 3600,
                    'm' => total_secs += val * 60,
                    's' => total_secs += val,
                    _ => {}
                }
                current_num.clear();
            } else {
                return None;
            }
        } else if c.is_whitespace() {
            continue;
        } else {
            return None;
        }
    }

    if !current_num.is_empty() {
        return None;
    }

    if total_secs > 0 {
        Some(Duration::from_secs(total_secs))
    } else {
        None
    }
}

pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    if secs > 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

pub fn parse_process_scan_output(stdout: &str, query: &str) -> Vec<ProcessCandidate> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for line in stdout.lines().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 3 {
            let pid = parts[0].to_string();
            let cpu = parts[1].to_string();
            let cmd = parts[2..].join(" ");
            if (cmd.to_lowercase().contains(&q) || pid.contains(&q))
                && !cmd.contains("lily-dashboard")
                && !cmd.contains("lily-iced")
            {
                out.push(ProcessCandidate {
                    pid,
                    cpu,
                    name: cmd,
                });
            }
        }
    }
    out
}

fn scan_processes(query: &str) -> Vec<ProcessCandidate> {
    let Ok(output) = Command::new("ps")
        .args(["-e", "-o", "pid,pcpu,comm"])
        .output()
    else {
        return Vec::new();
    };
    parse_process_scan_output(&String::from_utf8_lossy(&output.stdout), query)
}

fn poll_watched_processes(jobs: Vec<(String, WatchCondition)>) -> Vec<(String, bool, Option<f32>)> {
    let mut results = Vec::with_capacity(jobs.len());
    for (pid, cond) in jobs {
        let proc_path = format!("/proc/{}", pid);
        if !Path::new(&proc_path).exists() {
            results.push((pid, false, None));
            continue;
        }
        let cpu = if cond == WatchCondition::OnIdle {
            Command::new("ps")
                .args(["-p", &pid, "-o", "pcpu="])
                .output()
                .ok()
                .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<f32>().ok())
        } else {
            None
        };
        results.push((pid, true, cpu));
    }
    results
}

pub fn build() -> Box<dyn DynTabModule> {
    Box::new(TimersTab::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_durations() {
        assert_eq!(parse_duration("15m"), Some(Duration::from_secs(900)));
        assert_eq!(parse_duration("1h 30m 5s"), Some(Duration::from_secs(5405)));
        assert_eq!(parse_duration("45s"), Some(Duration::from_secs(45)));
        assert_eq!(parse_duration("10"), None);
        assert_eq!(parse_duration("0s"), None);

        assert_eq!(format_duration(Duration::from_secs(900)), "15:00");
        assert_eq!(format_duration(Duration::from_secs(3600)), "60:00");
        assert_eq!(format_duration(Duration::from_secs(3661)), "1:01:01");
    }

    #[test]
    fn process_scan_filters_self_and_matches_name_or_pid() {
        let sample = "\
  PID %CPU COMMAND
  100 12.0 firefox
  101  5.0 lily-dashboard
  102  4.0 lily-iced-spike
  202  1.2 cargo build
";
        let res = parse_process_scan_output(sample, "lily");
        assert!(res.is_empty());

        let by_name = parse_process_scan_output(sample, "FIRE");
        assert_eq!(by_name.len(), 1);
        assert_eq!(by_name[0].pid, "100");

        let by_pid = parse_process_scan_output(sample, "202");
        assert_eq!(by_pid.len(), 1);
        assert_eq!(by_pid[0].name, "cargo build");
    }

    #[test]
    fn subscription_is_zero_hz_when_idle() {
        use iced::advanced::subscription::into_recipes;

        let mut tab = TimersTab::new();
        assert!(into_recipes(TabModule::subscription(&tab, true)).is_empty());
        tab.timer_jobs.push(TimerJob {
            id: 1,
            title: "5m".to_string(),
            end_time: Instant::now() + Duration::from_secs(300),
            original_duration: Duration::from_secs(300),
        });
        assert!(!into_recipes(TabModule::subscription(&tab, true)).is_empty());
    }
}
