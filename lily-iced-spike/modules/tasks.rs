// @dash-id: tasks
// @dash-title: Tasks
// @dash-icon: 󰍛
// @dash-lifecycle: stateful

//! Live CPU & RAM process monitor with search, sort modes, freeze toggle,
//! per-process `SIGSTOP`/`SIGCONT` freeze/resume, and `SIGTERM`/`SIGKILL`
//! context actions.
//!
//! Runs `ps` off the UI thread via `spawn_blocking_task` and strictly pauses
//! its 1.5s refresh loop whenever the tab is hidden, the drawer is closed,
//! updates are frozen, or a context menu is open (`0 Hz` idle).

use iced::alignment;
use iced::widget::{
    column, container, mouse_area, progress_bar, row, stack, text, Space,
};
use iced::{Alignment, Element, Length, Subscription, Task};
use std::process::Command;
use std::time::Duration;

use crate::chrome::spawn_blocking_task;
use crate::core::events::{BusEvent, CoreEvent};
use crate::core::module::{
    DynTabModule, ModuleContext, ModuleKind, ModuleLifecycle, TabMeta, TabModule,
};
use crate::style::widgets::{
    destructive_btn, fav_item_btn, plan_fmt_btn, popover_card, score_badge, search_bar,
    section_header, subnote, themed_scrollable,
};
use crate::style::StyleTokens;

pub const TASKS_SEARCH_INPUT_ID: &str = "tasks-search-input";
const MAX_DISPLAY_PROCS: usize = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SortBy {
    #[default]
    Cpu,
    Ram,
}

impl SortBy {
    fn ps_flag(self) -> &'static str {
        match self {
            Self::Cpu => "-pcpu",
            Self::Ram => "-pmem",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcSignal {
    Stop,
    Cont,
    Term,
    Kill,
}

impl ProcSignal {
    fn flag(self) -> &'static str {
        match self {
            Self::Stop => "-STOP",
            Self::Cont => "-CONT",
            Self::Term => "-15",
            Self::Kill => "-9",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Stop => "SIGSTOP",
            Self::Cont => "SIGCONT",
            Self::Term => "SIGTERM",
            Self::Kill => "SIGKILL",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProcInfo {
    pub pid: String,
    pub cpu: f64,
    pub mem: f64,
    pub stat: String,
    pub name: String,
}

impl ProcInfo {
    pub fn is_stopped(&self) -> bool {
        self.stat.starts_with('T') || self.stat.starts_with('t')
    }
}

pub fn parse_ps_output(stdout: &str, query: &str, limit: usize) -> Vec<ProcInfo> {
    let mut results = Vec::new();
    let q = query.trim().to_lowercase();

    for line in stdout.lines().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 5 {
            let pid = parts[0].to_string();
            let cpu = parts[1].parse::<f64>().unwrap_or(0.0);
            let mem = parts[2].parse::<f64>().unwrap_or(0.0);
            let stat = parts[3].to_string();
            let name = parts[4..].join(" ");

            if !q.is_empty() && !name.to_lowercase().contains(&q) && !pid.contains(&q) {
                continue;
            }

            results.push(ProcInfo {
                pid,
                cpu,
                mem,
                stat,
                name,
            });

            if results.len() >= limit {
                break;
            }
        }
    }
    results
}

fn get_processes(sort_by: SortBy, query: &str) -> Vec<ProcInfo> {
    let Ok(out) = Command::new("ps")
        .args(["-eo", "pid,pcpu,pmem,stat,comm", "--sort", sort_by.ps_flag()])
        .output()
    else {
        return Vec::new();
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_ps_output(&stdout, query, MAX_DISPLAY_PROCS)
}

fn send_signal(pid: &str, sig: ProcSignal) -> Result<(), String> {
    let status = Command::new("kill")
        .arg(sig.flag())
        .arg(pid)
        .status()
        .map_err(|e| format!("Failed to invoke kill: {}", e))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("kill {} {} exited with {}", sig.flag(), pid, status))
    }
}

#[derive(Clone, Debug)]
pub enum TasksMsg {
    SetSort(SortBy),
    ToggleFreezeUpdates,
    SearchChanged(String),
    Tick,
    ScanDone {
        gen: u64,
        procs: Vec<ProcInfo>,
    },
    OpenProcMenu(ProcInfo),
    CloseProcMenu,
    SendSignal(ProcInfo, ProcSignal),
    SignalDone {
        gen: u64,
        name: String,
        pid: String,
        sig: ProcSignal,
        res: Result<(), String>,
    },
    DelayedRescan(u64),
}

pub struct TasksTab {
    sort_by: SortBy,
    search_query: String,
    updates_frozen: bool,
    is_visible: bool,
    drawer_open: bool,
    scan_in_flight: bool,
    scan_queued: bool,
    scan_gen: u64,
    processes: Vec<ProcInfo>,
    menu_proc: Option<ProcInfo>,
    status_note: Option<String>,
}

impl TasksTab {
    pub fn new() -> Self {
        Self {
            sort_by: SortBy::Cpu,
            search_query: String::new(),
            updates_frozen: false,
            is_visible: false,
            drawer_open: true,
            scan_in_flight: false,
            scan_queued: false,
            scan_gen: 1,
            processes: Vec::new(),
            menu_proc: None,
            status_note: None,
        }
    }

    fn trigger_scan(&mut self) -> Task<TasksMsg> {
        if self.scan_in_flight {
            self.scan_queued = true;
            return Task::none();
        }
        self.scan_in_flight = true;
        let gen = self.scan_gen;
        let sort_by = self.sort_by;
        let query = self.search_query.clone();
        spawn_blocking_task(move || {
            let procs = get_processes(sort_by, &query);
            TasksMsg::ScanDone { gen, procs }
        })
    }
}

impl Default for TasksTab {
    fn default() -> Self {
        Self::new()
    }
}

impl TabModule for TasksTab {
    type Message = TasksMsg;

    fn meta(&self) -> TabMeta {
        TabMeta {
            id: "tasks",
            title: "Tasks",
            icon: "󰍛",
            lifecycle: ModuleLifecycle::Stateful,
            kind: ModuleKind::Tab,
            system_tab_title: None,
            has_detail_pane: false,
        }
    }

    fn primary_input_id(&self, _search_first: bool) -> Option<&'static str> {
        Some(TASKS_SEARCH_INPUT_ID)
    }

    fn on_show(&mut self, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.is_visible = true;
        self.drawer_open = ctx.drawer_open;
        if !self.updates_frozen || self.processes.is_empty() {
            self.trigger_scan()
        } else {
            Task::none()
        }
    }

    fn on_hide(&mut self, _ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.is_visible = false;
        self.menu_proc = None;
        self.scan_in_flight = false;
        self.scan_queued = false;
        self.scan_gen = self.scan_gen.wrapping_add(1);
        Task::none()
    }

    fn shutdown(&mut self) {
        self.is_visible = false;
        self.menu_proc = None;
        self.scan_in_flight = false;
        self.scan_queued = false;
        self.scan_gen = self.scan_gen.wrapping_add(1);
    }

    fn on_event(
        &mut self,
        event: &BusEvent,
        _ctx: &mut ModuleContext<'_>,
    ) -> Task<Self::Message> {
        if let BusEvent::Core(CoreEvent::DrawerToggled(open)) = event {
            self.drawer_open = *open;
            if !*open {
                self.menu_proc = None;
                self.scan_in_flight = false;
                self.scan_queued = false;
                self.scan_gen = self.scan_gen.wrapping_add(1);
                return Task::none();
            } else if self.is_visible && !self.updates_frozen {
                return self.trigger_scan();
            }
        }
        Task::none()
    }

    fn update(&mut self, msg: Self::Message, ctx: &mut ModuleContext<'_>) -> Task<Self::Message> {
        self.drawer_open = ctx.drawer_open;
        match msg {
            TasksMsg::SetSort(mode) => {
                if self.sort_by != mode {
                    self.sort_by = mode;
                    ctx.play_sound("button_click");
                    return self.trigger_scan();
                }
                Task::none()
            }
            TasksMsg::ToggleFreezeUpdates => {
                self.updates_frozen = !self.updates_frozen;
                ctx.play_sound("button_click");
                if !self.updates_frozen {
                    self.trigger_scan()
                } else {
                    Task::none()
                }
            }
            TasksMsg::SearchChanged(q) => {
                self.search_query = q;
                self.trigger_scan()
            }
            TasksMsg::Tick => {
                if !self.is_visible
                    || !self.drawer_open
                    || self.updates_frozen
                    || self.menu_proc.is_some()
                {
                    return Task::none();
                }
                self.trigger_scan()
            }
            TasksMsg::ScanDone { gen, procs } => {
                self.scan_in_flight = false;
                if gen != self.scan_gen {
                    return Task::none();
                }
                if self.menu_proc.is_none() {
                    self.processes = procs;
                }
                if self.scan_queued {
                    self.scan_queued = false;
                    if self.is_visible && self.drawer_open {
                        return self.trigger_scan();
                    }
                }
                Task::none()
            }
            TasksMsg::OpenProcMenu(proc) => {
                self.menu_proc = Some(proc);
                Task::none()
            }
            TasksMsg::CloseProcMenu => {
                self.menu_proc = None;
                Task::none()
            }
            TasksMsg::SendSignal(proc, sig) => {
                self.menu_proc = None;
                if matches!(sig, ProcSignal::Term | ProcSignal::Kill) {
                    ctx.play_sound("destructive_click");
                } else {
                    ctx.play_sound("button_click");
                }
                let gen = self.scan_gen;
                let pid = proc.pid.clone();
                let name = proc.name.clone();
                spawn_blocking_task(move || {
                    let res = send_signal(&pid, sig);
                    TasksMsg::SignalDone {
                        gen,
                        name,
                        pid,
                        sig,
                        res,
                    }
                })
            }
            TasksMsg::SignalDone {
                gen,
                name,
                pid,
                sig,
                res,
            } => {
                self.status_note = Some(match res {
                    Ok(()) => format!("Sent {} to {} (PID {})", sig.label(), name, pid),
                    Err(e) => e,
                });
                if gen != self.scan_gen || !self.is_visible || !self.drawer_open {
                    return Task::none();
                }
                spawn_blocking_task(move || {
                    std::thread::sleep(Duration::from_millis(250));
                    TasksMsg::DelayedRescan(gen)
                })
            }
            TasksMsg::DelayedRescan(gen) => {
                if gen == self.scan_gen && self.is_visible && self.drawer_open {
                    self.trigger_scan()
                } else {
                    Task::none()
                }
            }
        }
    }

    fn view<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
        let toolbar = row![
            plan_fmt_btn(
                tokens,
                text("Sort: CPU").size(tokens.fs(12.0)),
                self.sort_by == SortBy::Cpu,
                TasksMsg::SetSort(SortBy::Cpu),
            ),
            plan_fmt_btn(
                tokens,
                text("Sort: RAM").size(tokens.fs(12.0)),
                self.sort_by == SortBy::Ram,
                TasksMsg::SetSort(SortBy::Ram),
            ),
            Space::new().width(Length::Fill),
            plan_fmt_btn(
                tokens,
                text(if self.updates_frozen {
                    "Unfreeze"
                } else {
                    "Freeze"
                })
                .size(tokens.fs(12.0)),
                self.updates_frozen,
                TasksMsg::ToggleFreezeUpdates,
            ),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let search = search_bar(
            tokens,
            "Search by app name or PID...",
            &self.search_query,
            Some(TASKS_SEARCH_INPUT_ID),
            TasksMsg::SearchChanged,
            None,
        );

        let mut list_col = column![].spacing(6);
        if self.processes.is_empty() {
            list_col = list_col.push(
                container(subnote(tokens, "No matching processes found."))
                    .padding([16, 8])
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center),
            );
        } else {
            for proc in &self.processes {
                let mut title_row = row![text(&proc.name).size(tokens.fs(13.0)).width(Length::Fill)]
                    .spacing(6)
                    .align_y(Alignment::Center);
                if proc.is_stopped() {
                    title_row = title_row.push(score_badge(tokens, "FROZEN"));
                }

                let left_col = column![title_row, subnote(tokens, format!("PID: {}", proc.pid))]
                    .spacing(2)
                    .width(Length::Fill);

                let cpu_frac = (proc.cpu as f32).clamp(0.0, 100.0);
                let cpu_col = column![
                    row![
                        Space::new().width(Length::Fill),
                        text(format!("{:.1}% CPU", proc.cpu))
                            .size(tokens.fs(10.0))
                            .color(tokens.fg_muted()),
                    ],
                    progress_bar(0.0..=100.0, cpu_frac)
                        .girth(5)
                        .style(tokens.progress_style()),
                ]
                .spacing(3)
                .width(Length::Fixed(76.0))
                .align_x(Alignment::End);

                let mem_frac = (proc.mem as f32).clamp(0.0, 100.0);
                let mem_col = column![
                    row![
                        Space::new().width(Length::Fill),
                        text(format!("{:.1}% RAM", proc.mem))
                            .size(tokens.fs(10.0))
                            .color(tokens.fg_muted()),
                    ],
                    progress_bar(0.0..=100.0, mem_frac)
                        .girth(5)
                        .style(tokens.progress_style()),
                ]
                .spacing(3)
                .width(Length::Fixed(76.0))
                .align_x(Alignment::End);

                let inner = row![left_col, cpu_col, mem_col]
                    .spacing(10)
                    .align_y(Alignment::Center);

                let btn = fav_item_btn(
                    tokens,
                    inner,
                    proc.is_stopped(),
                    TasksMsg::OpenProcMenu(proc.clone()),
                )
                .width(Length::Fill);

                let row_el = mouse_area(btn).on_right_press(TasksMsg::OpenProcMenu(proc.clone()));
                list_col = list_col.push(row_el);
            }
        }

        let root_col = column![
            section_header(tokens, "PROCESS MONITOR"),
            toolbar,
            search,
            themed_scrollable(tokens, list_col).height(Length::Fill),
        ]
        .spacing(8)
        .width(Length::Fill)
        .height(Length::Fill);

        let base: Element<'a, TasksMsg> = root_col.into();

        if let Some(ref proc) = self.menu_proc {
            let dismiss = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
                .on_press(TasksMsg::CloseProcMenu)
                .on_right_press(TasksMsg::CloseProcMenu);

            let (freeze_lbl, freeze_sig) = if proc.is_stopped() {
                ("Resume (SIGCONT)", ProcSignal::Cont)
            } else {
                ("Freeze (SIGSTOP)", ProcSignal::Stop)
            };

            let menu_col = column![
                text(&proc.name).size(tokens.fs(13.0)).color(tokens.fg_main()),
                subnote(tokens, format!("PID: {} · State: {}", proc.pid, proc.stat)),
                Space::new().height(2),
                plan_fmt_btn(
                    tokens,
                    text(freeze_lbl).size(tokens.fs(12.0)),
                    proc.is_stopped(),
                    TasksMsg::SendSignal(proc.clone(), freeze_sig),
                )
                .width(Length::Fill),
                plan_fmt_btn(
                    tokens,
                    text("Terminate (SIGTERM)").size(tokens.fs(12.0)),
                    false,
                    TasksMsg::SendSignal(proc.clone(), ProcSignal::Term),
                )
                .width(Length::Fill),
                destructive_btn(
                    tokens,
                    "Force Kill (SIGKILL)",
                    TasksMsg::SendSignal(proc.clone(), ProcSignal::Kill),
                )
                .width(Length::Fill),
            ]
            .spacing(5);

            let card = popover_card(tokens, menu_col, 232.0);
            let overlay = container(mouse_area(card))
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(alignment::Horizontal::Center)
                .align_y(alignment::Vertical::Center);

            return stack![base, dismiss, overlay].into();
        }

        base
    }

    fn subscription(&self, drawer_open: bool) -> Subscription<Self::Message> {
        // ZERO-IDLE: strictly pause polling when hidden, closed, frozen, or menu open.
        if !drawer_open || !self.is_visible || self.updates_frozen || self.menu_proc.is_some() {
            Subscription::none()
        } else {
            iced::time::every(Duration::from_millis(1500)).map(|_| TasksMsg::Tick)
        }
    }
}

pub fn build() -> Box<dyn DynTabModule> {
    Box::new(TasksTab::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_PS: &str = "\
  PID %CPU %MEM STAT COMMAND
  101 42.5  3.1 Rl   firefox
  202 12.0  1.5 T    cargo build
  303  0.2  0.4 S    systemd
  404  5.5  8.2 Sl   code --oss
";

    #[test]
    fn parse_ps_output_filters_by_name_or_pid_and_detects_stopped() {
        let all = parse_ps_output(SAMPLE_PS, "", 30);
        assert_eq!(all.len(), 4);
        assert!(!all[0].is_stopped());
        assert!(all[1].is_stopped());
        assert_eq!(all[1].name, "cargo build");

        let by_name = parse_ps_output(SAMPLE_PS, "CODE", 30);
        assert_eq!(by_name.len(), 1);
        assert_eq!(by_name[0].pid, "404");

        let by_pid = parse_ps_output(SAMPLE_PS, "202", 30);
        assert_eq!(by_pid.len(), 1);
        assert_eq!(by_pid[0].name, "cargo build");

        let capped = parse_ps_output(SAMPLE_PS, "", 2);
        assert_eq!(capped.len(), 2);
    }

    #[test]
    fn subscription_pauses_at_zero_hz_when_hidden_closed_frozen_or_menu_open() {
        use iced::advanced::subscription::into_recipes;

        let mut tab = TasksTab::new();
        assert!(into_recipes(TabModule::subscription(&tab, true)).is_empty());

        tab.is_visible = true;
        assert!(!into_recipes(TabModule::subscription(&tab, true)).is_empty());
        assert!(into_recipes(TabModule::subscription(&tab, false)).is_empty());

        tab.updates_frozen = true;
        assert!(into_recipes(TabModule::subscription(&tab, true)).is_empty());

        tab.updates_frozen = false;
        tab.menu_proc = Some(ProcInfo {
            pid: "1".to_string(),
            cpu: 0.0,
            mem: 0.0,
            stat: "S".to_string(),
            name: "init".to_string(),
        });
        assert!(into_recipes(TabModule::subscription(&tab, true)).is_empty());
    }
}
