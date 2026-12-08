#![allow(dead_code)]

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use iced::widget::{column, container, mouse_area, row, text, Id, Space};
use iced::{Alignment, Element, Length, Point, Size, Subscription, Task};
use serde::{Deserialize, Serialize};

use crate::chrome::spawn_blocking_task;
use crate::core::config::AppConfig;
use crate::core::layout::ResolvedRect;
use crate::core::module::wrap_popover_with_style_shaders;
use crate::core::sounds::{self, SoundEvent};
use crate::shader::{BackdropShader, OverlayShader};
use crate::style::widgets::{
    fav_item_btn, icon_text, line_del_btn, pill_badge, primary_btn, section_header,
    sidebar_footer_btn, subheading, subnote, sys_card, themed_input, themed_scrollable,
    top_tool_btn,
};
use crate::style::{PopupEntrance, StyleTokens};

pub const WEATHER_SEARCH_INPUT_ID: &str = "weather-city-search";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct WeatherConfig {
    pub city_name: String,
    pub lat: f64,
    pub lon: f64,
}

#[derive(Deserialize, Debug)]
struct GeoResponse {
    results: Option<Vec<GeoResult>>,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct GeoResult {
    pub name: String,
    pub latitude: f64,
    pub longitude: f64,
    pub country: Option<String>,
    pub admin1: Option<String>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct CurrentData {
    pub temperature_2m: f64,
    pub weather_code: u8,
    #[serde(default)]
    pub precipitation: f64,
    pub wind_speed_10m: f64,
    pub relative_humidity_2m: f64,
    pub apparent_temperature: f64,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct DailyData {
    pub time: Vec<String>,
    pub weather_code: Vec<u8>,
    pub temperature_2m_max: Vec<f64>,
    pub temperature_2m_min: Vec<f64>,
    pub precipitation_probability_max: Vec<u8>,
    pub wind_speed_10m_max: Vec<f64>,
    pub uv_index_max: Vec<f64>,
    pub sunrise: Vec<String>,
    pub sunset: Vec<String>,
}

#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct WeatherResponse {
    pub current: CurrentData,
    pub daily: DailyData,
}

#[derive(Clone, Debug)]
pub enum WeatherMsg {
    ClockTick,
    ClockSampled {
        hh_mm: String,
        date_str: String,
        wait_secs: u64,
    },
    ClockLeftClick,
    ClockRightClick,
    TogglePopover,
    ClosePopover,
    SelectDay(usize),
    ToggleSearchPage(bool),
    CityQueryChanged(String),
    SubmitCitySearch,
    SearchResults(Option<Vec<GeoResult>>),
    PickCity(GeoResult),
    RefreshForecast,
    ForecastLoaded(Option<WeatherResponse>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WeatherAction {
    #[default]
    None,
    RegionsChanged,
    OpenCalendarTab,
    FocusSearchInput,
    StatusNote(String),
}

pub struct WeatherState {
    pub config: Option<WeatherConfig>,
    pub forecast: Option<WeatherResponse>,
    pub last_fetch: Option<Instant>,
    pub selected_day: usize,
    pub popover_open: bool,
    pub popover_anchor: Option<Point>,
    pub search_mode: bool,
    pub city_query: String,
    pub search_results: Vec<GeoResult>,
    pub search_error: Option<String>,
    pub loading: bool,
    pub fetch_error: Option<String>,
    pub clock_hhmm: String,
    pub clock_date: String,
    pub next_clock_wait_secs: u64,
}

impl Default for WeatherState {
    fn default() -> Self {
        Self::new()
    }
}

impl WeatherState {
    pub fn new() -> Self {
        let config = load_weather_config();
        let search_mode = config.is_none();
        let (clock_hhmm, clock_date, next_clock_wait_secs) = read_local_clock();
        Self {
            config,
            forecast: None,
            last_fetch: None,
            selected_day: 0,
            popover_open: false,
            popover_anchor: None,
            search_mode,
            city_query: String::new(),
            search_results: Vec::new(),
            search_error: None,
            loading: false,
            fetch_error: None,
            clock_hhmm,
            clock_date,
            next_clock_wait_secs,
        }
    }

    pub fn popover_rect(&self, window_size: Size) -> Option<ResolvedRect> {
        if !self.popover_open {
            return None;
        }
        let mw = window_size.width.max(640.0) as i32;
        let mh = window_size.height.max(480.0) as i32;
        let w = 328;
        let h = 392.min(mh - 24);
        let anchor = self.popover_anchor.unwrap_or(Point::new(16.0, 58.0));
        let x = (anchor.x.round() as i32).clamp(8, (mw - w - 8).max(8));
        let y = (anchor.y.round() as i32).clamp(8, (mh - h - 8).max(8));
        Some(ResolvedRect { x, y, w, h })
    }

    pub fn refresh_on_open(&mut self) -> Task<WeatherMsg> {
        let mut tasks = Vec::new();
        let (hh_mm, date_str, wait_secs) = read_local_clock();
        self.clock_hhmm = hh_mm;
        self.clock_date = date_str;
        self.next_clock_wait_secs = wait_secs;

        let stale = self
            .last_fetch
            .map(|t| t.elapsed() >= Duration::from_secs(1800))
            .unwrap_or(true);
        if stale {
            if let Some(cfg) = self.config.clone() {
                if !self.loading {
                    self.loading = true;
                    tasks.push(fetch_forecast_task(cfg));
                }
            }
        }
        Task::batch(tasks)
    }

    pub fn subscription(&self, drawer_open: bool, weather_always_visible: bool) -> Subscription<WeatherMsg> {
        let active = drawer_open || weather_always_visible;
        if !active {
            return Subscription::none();
        }
        let mut subs = Vec::new();
        let wait = self.next_clock_wait_secs.clamp(1, 60);
        subs.push(iced::time::every(Duration::from_secs(wait)).map(|_| WeatherMsg::ClockTick));
        if self.config.is_some() {
            subs.push(
                iced::time::every(Duration::from_secs(1800)).map(|_| WeatherMsg::RefreshForecast),
            );
        }
        Subscription::batch(subs)
    }

    pub fn update(
        &mut self,
        msg: WeatherMsg,
        cfg: &AppConfig,
        cursor_pos: Point,
    ) -> (Task<WeatherMsg>, WeatherAction) {
        match msg {
            WeatherMsg::ClockTick => {
                let task = spawn_blocking_task(|| {
                    let (hh_mm, date_str, wait_secs) = read_local_clock();
                    WeatherMsg::ClockSampled {
                        hh_mm,
                        date_str,
                        wait_secs,
                    }
                });
                (task, WeatherAction::None)
            }
            WeatherMsg::ClockSampled {
                hh_mm,
                date_str,
                wait_secs,
            } => {
                self.clock_hhmm = hh_mm;
                self.clock_date = date_str;
                self.next_clock_wait_secs = wait_secs;
                (Task::none(), WeatherAction::None)
            }
            WeatherMsg::ClockLeftClick => {
                if cfg.tools.clock_click_mode == "custom"
                    && !cfg.tools.clock_click_cmd.trim().is_empty()
                {
                    sounds::play(SoundEvent::ButtonClick);
                    let cmd = cfg.tools.clock_click_cmd.clone();
                    std::thread::spawn(move || {
                        let _ = Command::new("sh")
                            .args(["-c", &cmd])
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .spawn();
                    });
                    (
                        Task::none(),
                        WeatherAction::StatusNote("Spawned clock action".to_string()),
                    )
                } else {
                    (Task::none(), WeatherAction::OpenCalendarTab)
                }
            }
            WeatherMsg::ClockRightClick => (Task::none(), WeatherAction::OpenCalendarTab),
            WeatherMsg::TogglePopover => {
                self.popover_open = !self.popover_open;
                if self.popover_open {
                    self.popover_anchor = Some(Point::new(
                        (cursor_pos.x - 40.0).max(12.0),
                        (cursor_pos.y + 18.0).max(58.0),
                    ));
                    sounds::play(SoundEvent::PaneOpen);
                    let mut tasks = Vec::new();
                    if self.config.is_some() && self.forecast.is_none() && !self.loading {
                        self.loading = true;
                        if let Some(wc) = self.config.clone() {
                            tasks.push(fetch_forecast_task(wc));
                        }
                    }
                    return (Task::batch(tasks), WeatherAction::RegionsChanged);
                }
                sounds::play(SoundEvent::PaneClose);
                (Task::none(), WeatherAction::RegionsChanged)
            }
            WeatherMsg::ClosePopover => {
                if self.popover_open {
                    self.popover_open = false;
                    sounds::play(SoundEvent::PaneClose);
                    (Task::none(), WeatherAction::RegionsChanged)
                } else {
                    (Task::none(), WeatherAction::None)
                }
            }
            WeatherMsg::SelectDay(idx) => {
                self.selected_day = idx;
                sounds::play(SoundEvent::ButtonClick);
                (Task::none(), WeatherAction::None)
            }
            WeatherMsg::ToggleSearchPage(search) => {
                self.search_mode = search;
                self.search_error = None;
                sounds::play(SoundEvent::ButtonClick);
                let act = if search {
                    WeatherAction::FocusSearchInput
                } else {
                    WeatherAction::None
                };
                (Task::none(), act)
            }
            WeatherMsg::CityQueryChanged(q) => {
                self.city_query = q;
                (Task::none(), WeatherAction::None)
            }
            WeatherMsg::SubmitCitySearch => {
                let q = self.city_query.trim().to_string();
                if q.is_empty() {
                    return (Task::none(), WeatherAction::None);
                }
                self.loading = true;
                self.search_error = None;
                let task = spawn_blocking_task(move || WeatherMsg::SearchResults(search_city(&q)));
                (task, WeatherAction::None)
            }
            WeatherMsg::SearchResults(res) => {
                self.loading = false;
                match res {
                    Some(list) => {
                        self.search_results = list;
                        if self.search_results.is_empty() {
                            self.search_error = Some("No matching cities found.".to_string());
                        }
                    }
                    None => {
                        self.search_results.clear();
                        self.search_error = Some("City lookup failed (network offline?).".to_string());
                    }
                }
                (Task::none(), WeatherAction::None)
            }
            WeatherMsg::PickCity(city) => {
                let new_cfg = WeatherConfig {
                    city_name: city.name,
                    lat: city.latitude,
                    lon: city.longitude,
                };
                save_weather_config(&new_cfg);
                self.config = Some(new_cfg.clone());
                self.search_mode = false;
                self.selected_day = 0;
                self.loading = true;
                self.fetch_error = None;
                sounds::play(SoundEvent::ButtonClick);
                (fetch_forecast_task(new_cfg), WeatherAction::None)
            }
            WeatherMsg::RefreshForecast => {
                if let Some(wc) = self.config.clone() {
                    if !self.loading {
                        self.loading = true;
                        return (fetch_forecast_task(wc), WeatherAction::None);
                    }
                }
                (Task::none(), WeatherAction::None)
            }
            WeatherMsg::ForecastLoaded(resp) => {
                self.loading = false;
                match resp {
                    Some(data) => {
                        self.forecast = Some(data);
                        self.last_fetch = Some(Instant::now());
                        self.fetch_error = None;
                        if let Some(ref f) = self.forecast {
                            if self.selected_day >= f.daily.time.len() {
                                self.selected_day = 0;
                            }
                        }
                    }
                    None => {
                        self.fetch_error = Some("Weather offline".to_string());
                    }
                }
                (Task::none(), WeatherAction::None)
            }
        }
    }

    pub fn view_badges<'a>(&'a self, tokens: &'a StyleTokens, cfg: &AppConfig) -> Element<'a, WeatherMsg> {
        let mut r = row![].spacing(4).align_y(Alignment::Center).width(Length::Fill);

        if cfg.layout.chrome.show_weather {
            let (glyph, temp_txt) = match &self.forecast {
                Some(data) => {
                    let (g, _) = wmo_to_text(data.current.weather_code);
                    (g, format!("{:.0}°C", data.current.temperature_2m))
                }
                None if self.loading => ("󰖐", "...".to_string()),
                None if self.fetch_error.is_some() => ("󰅙", "Off".to_string()),
                None if self.config.is_some() => ("󰖐", "--°C".to_string()),
                None => ("󰖐", "Set".to_string()),
            };
            r = r.push(sidebar_footer_btn(
                tokens,
                row![
                    text(temp_txt)
                        .font(tokens.ui_font_bold())
                        .size(tokens.fs(13.0))
                        .color(tokens.accent2(1.0)),
                    icon_text(tokens, glyph, 13.0).color(tokens.accent2(1.0)),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
                WeatherMsg::TogglePopover,
            ));
        }

        if cfg.layout.chrome.show_weather && cfg.layout.chrome.show_clock {
            r = r.push(Space::new().width(Length::Fill));
        }

        if cfg.layout.chrome.show_clock {
            let clock_btn = sidebar_footer_btn(
                tokens,
                text(self.clock_hhmm.as_str())
                    .font(tokens.mono_font_bold())
                    .size(tokens.fs(12.0))
                    .color(tokens.fg_main()),
                WeatherMsg::ClockLeftClick,
            );
            r = r.push(mouse_area(clock_btn).on_right_press(WeatherMsg::ClockRightClick));
        }

        r.into()
    }

    pub fn view_panel<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, WeatherMsg> {
        self.view_content(tokens)
    }

    pub fn view_popover<'a>(
        &'a self,
        tokens: &'a StyleTokens,
        shaders_active: bool,
        backdrop: Option<&BackdropShader>,
        overlay: Option<&OverlayShader>,
        slot: usize,
    ) -> Option<Element<'a, WeatherMsg>> {
        if !self.popover_open {
            return None;
        }
        Some(
            PopupEntrance::new(
                8,
                wrap_popover_with_style_shaders(
                    container(self.view_content(tokens))
                        .height(Length::Fixed(376.0))
                        .into(),
                    tokens.context_menu_frame_style(),
                    8,
                    328.0,
                    slot,
                    shaders_active,
                    tokens,
                    backdrop,
                    overlay,
                ),
            )
            .into(),
        )
    }

    fn view_content<'a>(&'a self, tokens: &'a StyleTokens) -> Element<'a, WeatherMsg> {
        let title_str = if self.search_mode {
            "CITY SEARCH".to_string()
        } else if let Some(ref wc) = self.config {
            wc.city_name.to_uppercase()
        } else {
            "WEATHER".to_string()
        };

        let mut hdr = row![
            section_header(tokens, &title_str),
            Space::new().width(Length::Fill),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        if !self.search_mode {
            hdr = hdr
                .push(top_tool_btn(
                    tokens,
                    icon_text(tokens, "󰑐", 12.0),
                    false,
                    WeatherMsg::RefreshForecast,
                ))
                .push(top_tool_btn(
                    tokens,
                    text("City").size(tokens.fs(11.0)),
                    false,
                    WeatherMsg::ToggleSearchPage(true),
                ));
        } else if self.config.is_some() {
            hdr = hdr.push(top_tool_btn(
                tokens,
                text("Back").size(tokens.fs(11.0)),
                false,
                WeatherMsg::ToggleSearchPage(false),
            ));
        }
        hdr = hdr.push(line_del_btn(tokens, "×", WeatherMsg::ClosePopover));

        let body: Element<'a, WeatherMsg> = if self.search_mode {
            let search_row = row![
                themed_input(tokens, "e.g. Stockholm, Tokyo...", &self.city_query, WeatherMsg::CityQueryChanged)
                    .id(Id::new(WEATHER_SEARCH_INPUT_ID))
                    .on_submit(WeatherMsg::SubmitCitySearch)
                    .width(Length::Fill),
                primary_btn(tokens, "Find", WeatherMsg::SubmitCitySearch),
            ]
            .spacing(6)
            .align_y(Alignment::Center);

            let mut results_col = column![].spacing(4);
            if self.loading {
                results_col = results_col.push(subnote(tokens, "Searching Open-Meteo..."));
            } else if let Some(ref err) = self.search_error {
                results_col = results_col.push(subnote(tokens, err.as_str()));
            } else {
                for res in &self.search_results {
                    let region = res
                        .admin1
                        .as_deref()
                        .or(res.country.as_deref())
                        .unwrap_or("");
                    let lbl = if region.is_empty() {
                        res.name.clone()
                    } else {
                        format!("{}, {}", res.name, region)
                    };
                    results_col = results_col.push(
                        fav_item_btn(
                            tokens,
                            text(lbl).size(tokens.fs(12.0)),
                            false,
                            WeatherMsg::PickCity(res.clone()),
                        )
                        .width(Length::Fill),
                    );
                }
            }

            column![
                search_row,
                themed_scrollable(tokens, results_col).height(Length::Fill),
            ]
            .spacing(8)
            .height(Length::Fill)
            .into()
        } else if let Some(ref data) = self.forecast {
            let idx = self.selected_day.min(data.daily.time.len().saturating_sub(1));
            let (glyph, desc) = if idx == 0 {
                wmo_to_text(data.current.weather_code)
            } else {
                let code = data.daily.weather_code.get(idx).copied().unwrap_or(0);
                wmo_to_text(code)
            };

            let day_label = if idx == 0 {
                "Today's Conditions".to_string()
            } else if idx == 1 {
                "Tomorrow's Forecast".to_string()
            } else {
                format!(
                    "Forecast {}",
                    data.daily
                        .time
                        .get(idx)
                        .map(|d| format_date(d))
                        .unwrap_or_default()
                )
            };

            let temp_main = if idx == 0 {
                format!("{:.1}°C", data.current.temperature_2m)
            } else {
                let hi = data.daily.temperature_2m_max.get(idx).copied().unwrap_or(0.0);
                let lo = data.daily.temperature_2m_min.get(idx).copied().unwrap_or(0.0);
                format!("{:.0}° / {:.0}°C", hi, lo)
            };

            let wind_line = if idx == 0 {
                format!("󰖝 {:.1} km/h", data.current.wind_speed_10m)
            } else {
                format!(
                    "󰖝 Max {:.1} km/h",
                    data.daily.wind_speed_10m_max.get(idx).copied().unwrap_or(0.0)
                )
            };
            let sec_line = if idx == 0 {
                format!(
                    "󰖎 {:.0}% • Feels {:.0}°C",
                    data.current.relative_humidity_2m, data.current.apparent_temperature
                )
            } else {
                format!(
                    "󰖙 UV {:.1}",
                    data.daily.uv_index_max.get(idx).copied().unwrap_or(0.0)
                )
            };
            let sun_line = format!(
                "󰖙 {} – {}",
                data.daily
                    .sunrise
                    .get(idx)
                    .map(|s| extract_time(s))
                    .unwrap_or("--:--"),
                data.daily
                    .sunset
                    .get(idx)
                    .map(|s| extract_time(s))
                    .unwrap_or("--:--"),
            );
            let rain_line = format!(
                "󰖗 {}% Rain",
                data.daily
                    .precipitation_probability_max
                    .get(idx)
                    .copied()
                    .unwrap_or(0)
            );

            let detail_card = sys_card(
                tokens,
                column![
                    row![
                        subnote(tokens, day_label),
                        Space::new().width(Length::Fill),
                        pill_badge(tokens, desc),
                    ]
                    .align_y(Alignment::Center),
                    row![
                        icon_text(tokens, glyph, 26.0).color(tokens.accent2(1.0)),
                        text(temp_main)
                            .font(tokens.ui_font_bold())
                            .size(tokens.fs(22.0))
                            .color(tokens.fg_main()),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                    row![
                        subnote(tokens, wind_line),
                        Space::new().width(Length::Fill),
                        subnote(tokens, rain_line),
                    ]
                    .spacing(6),
                    row![
                        subnote(tokens, sec_line),
                        Space::new().width(Length::Fill),
                        subnote(tokens, sun_line),
                    ]
                    .spacing(6),
                ]
                .spacing(6),
            );

            let mut days_col = column![].spacing(4);
            for i in 0..data.daily.time.len().min(7) {
                let d_lbl = if i == 0 {
                    "Today".to_string()
                } else if i == 1 {
                    "Tmrw".to_string()
                } else {
                    format_date(&data.daily.time[i])
                };
                let (dg, dd) = wmo_to_text(data.daily.weather_code[i]);
                let hi = data.daily.temperature_2m_max[i];
                let lo = data.daily.temperature_2m_min[i];
                let rain = data.daily.precipitation_probability_max[i];

                let selected = i == idx;
                let mut r = row![
                    text(d_lbl).size(tokens.fs(12.0)).width(Length::Fixed(42.0)),
                    icon_text(tokens, dg, 12.0).color(if selected {
                        tokens.on_selection_fg()
                    } else {
                        tokens.contrast_accent2()
                    }),
                    text(dd).size(tokens.fs(12.0)).width(Length::Fill),
                ]
                .spacing(6)
                .align_y(Alignment::Center);

                if rain > 0 {
                    if selected {
                        r = r.push(
                            text(format!("{}%", rain))
                                .size(tokens.fs(12.0))
                                .color(tokens.on_selection_fg()),
                        );
                    } else {
                        r = r.push(subnote(tokens, format!("{}%", rain)));
                    }
                }
                r = r.push(text(format!("{:.0}°/{:.0}°", hi, lo)).size(tokens.fs(12.0)));

                days_col = days_col.push(
                    fav_item_btn(tokens, r, selected, WeatherMsg::SelectDay(i))
                        .width(Length::Fill),
                );
            }

            column![
                detail_card,
                themed_scrollable(tokens, days_col).height(Length::Fill),
            ]
            .spacing(8)
            .height(Length::Fill)
            .into()
        } else {
            let msg = if self.loading {
                "Fetching Open-Meteo forecast..."
            } else if let Some(ref err) = self.fetch_error {
                err.as_str()
            } else {
                "Select a city to load weather."
            };
            container(
                column![
                    subheading(tokens, msg),
                    primary_btn(tokens, "Choose City", WeatherMsg::ToggleSearchPage(true)),
                ]
                .spacing(8)
                .align_x(Alignment::Center),
            )
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .height(Length::Fill)
            .into()
        };

        column![hdr, body]
            .spacing(8)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}

// ==========================================
// PURE HELPERS & OPEN-METEO CLIENTS
// ==========================================

fn weather_config_path() -> PathBuf {
    let mut path = crate::core::xdg_config_dir();
    path.push("lily-dashboard");
    let _ = fs::create_dir_all(&path);
    path.push("weather.json");
    path
}

fn load_weather_config() -> Option<WeatherConfig> {
    let data = fs::read_to_string(weather_config_path()).ok()?;
    serde_json::from_str(&data).ok()
}

fn save_weather_config(cfg: &WeatherConfig) {
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        let _ = fs::write(weather_config_path(), json);
    }
}

pub fn wmo_to_text(code: u8) -> (&'static str, &'static str) {
    match code {
        0 => ("󰖙", "Clear"),
        1 => ("󰖙", "Mostly Clear"),
        2 => ("󰖕", "Partly Cloudy"),
        3 => ("󰖐", "Overcast"),
        45 | 48 => ("󰖑", "Fog"),
        51 | 53 | 55 => ("󰖗", "Drizzle"),
        56 | 57 => ("󰖗", "Frz Drizzle"),
        61 | 63 | 65 => ("󰖖", "Rain"),
        66 | 67 => ("󰖖", "Frz Rain"),
        71 | 73 | 75 => ("󰖘", "Snow"),
        77 => ("󰖘", "Snow Grains"),
        80 | 81 | 82 => ("󰖗", "Showers"),
        85 | 86 => ("󰖘", "Snow Showers"),
        95 | 96 | 99 => ("󰖓", "Thunderstorm"),
        _ => ("󰋗", "Unknown"),
    }
}

pub fn format_date(date: &str) -> String {
    let parts: Vec<&str> = date.split('-').collect();
    if parts.len() == 3 {
        format!("{}/{}", parts[1], parts[2])
    } else {
        date.to_string()
    }
}

pub fn extract_time(datetime: &str) -> &str {
    datetime.split('T').nth(1).unwrap_or(datetime)
}

pub fn seconds_until_next_minute(second_of_minute: u32) -> u64 {
    let sec = second_of_minute.min(59) as u64;
    (60 - sec).clamp(1, 60)
}

pub fn read_local_clock() -> (String, String, u64) {
    if let Ok(out) = Command::new("date")
        .arg("+%H:%M|%a %d %b %Y|%S")
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            let parts: Vec<&str> = s.trim().split('|').collect();
            if parts.len() == 3 {
                let sec = parts[2].parse::<u32>().unwrap_or(0);
                return (
                    parts[0].to_string(),
                    parts[1].to_string(),
                    seconds_until_next_minute(sec),
                );
            }
        }
    }
    ("--:--".to_string(), String::new(), 60)
}

fn url_encode_query(q: &str) -> String {
    let mut out = String::with_capacity(q.len());
    for b in q.trim().as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => {
                out.push(*b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

pub fn parse_forecast_json(bytes: &[u8]) -> Option<WeatherResponse> {
    serde_json::from_slice::<WeatherResponse>(bytes).ok()
}

fn fetch_forecast_sync(cfg: &WeatherConfig) -> Option<WeatherResponse> {
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={}&longitude={}&current=temperature_2m,relative_humidity_2m,apparent_temperature,precipitation,weather_code,wind_speed_10m&daily=weather_code,temperature_2m_max,temperature_2m_min,sunrise,sunset,uv_index_max,precipitation_probability_max,wind_speed_10m_max&timezone=auto&forecast_days=7",
        cfg.lat, cfg.lon
    );
    let out = Command::new("curl")
        .args(["-sL", "--max-time", "5", &url])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_forecast_json(&out.stdout)
}

fn fetch_forecast_task(cfg: WeatherConfig) -> Task<WeatherMsg> {
    spawn_blocking_task(move || WeatherMsg::ForecastLoaded(fetch_forecast_sync(&cfg)))
}

fn search_city(query: &str) -> Option<Vec<GeoResult>> {
    let encoded = url_encode_query(query);
    if encoded.is_empty() {
        return Some(Vec::new());
    }
    let url = format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count=5&language=en&format=json",
        encoded
    );
    let out = Command::new("curl")
        .args(["-sL", "--max-time", "5", &url])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let parsed = serde_json::from_slice::<GeoResponse>(&out.stdout).ok()?;
    Some(parsed.results.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wmo_codes_use_monochrome_glyphs_only() {
        for code in [0, 1, 2, 3, 45, 51, 61, 71, 80, 95, 255] {
            let (glyph, desc) = wmo_to_text(code);
            assert!(!glyph.is_empty() && !desc.is_empty());
            for ch in glyph.chars() {
                let cp = ch as u32;
                // Ensure no Unicode color emoji blocks (U+1F300..U+1FAFF or variation selector)
                assert!(
                    !(0x1F300..=0x1FAFF).contains(&cp) && cp != 0xFE0F,
                    "unexpected emoji codepoint U+{:X}",
                    cp
                );
            }
        }
    }

    #[test]
    fn parses_open_meteo_forecast_and_date_helpers() {
        let sample = br#"{
            "current": {
                "temperature_2m": 12.4,
                "weather_code": 2,
                "precipitation": 0.0,
                "wind_speed_10m": 14.2,
                "relative_humidity_2m": 68.0,
                "apparent_temperature": 10.5
            },
            "daily": {
                "time": ["2026-12-03", "2026-12-04"],
                "weather_code": [2, 61],
                "temperature_2m_max": [13.0, 9.5],
                "temperature_2m_min": [6.0, 4.0],
                "precipitation_probability_max": [10, 80],
                "wind_speed_10m_max": [18.0, 24.5],
                "uv_index_max": [2.1, 1.3],
                "sunrise": ["2026-12-03T07:45", "2026-12-04T07:47"],
                "sunset": ["2026-12-03T15:52", "2026-12-04T15:51"]
            }
        }"#;
        let parsed = parse_forecast_json(sample).expect("valid open-meteo json");
        assert_eq!(parsed.current.weather_code, 2);
        assert_eq!(parsed.daily.time.len(), 2);
        assert_eq!(extract_time(&parsed.daily.sunrise[0]), "07:45");
        assert_eq!(format_date(&parsed.daily.time[1]), "12/04");
        assert_eq!(seconds_until_next_minute(0), 60);
        assert_eq!(seconds_until_next_minute(42), 18);
        assert_eq!(seconds_until_next_minute(59), 1);
    }
}
