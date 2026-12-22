mod chrome;
mod core;
mod modules_gen;
mod shader;
mod style;
mod surfaces;
mod widgets;

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use iced::keyboard;
use iced::keyboard::key::Named;
use iced::mouse;
use iced::widget::{
    column, container, mouse_area, operation as widget_op, row, scrollable, stack, text,
    Id as WidgetId, Space,
};
use iced::window::Id;
use iced::{Alignment, Color, Element, Event, Length, Padding, Point, Size, Subscription, Task};
use iced_exwlshell::actions::RegionActionCB;
use iced_exwlshell::daemon;
use iced_exwlshell::reexport::{
    Anchor, BlurOption, KeyboardInteractivity, Layer, LayerSize, Margin, NewLayerShellSettings,
    OutputOption,
};
use iced_exwlshell::settings::{LayerShellSettings, StartMode};
use iced_exwlshell::shell::{ShellInfo, ShellType};
use iced_exwlshell::to_exwlshell_message;

use crate::chrome::session::{SessionMsg, SessionState};
use crate::chrome::tray::{TrayAction, TrayMsg, TrayState};
use crate::chrome::vim::{
    self, PaneDir, VimAction, VimKeyOutcome, VimMode, VimPane, VimState,
};
use crate::chrome::weather::{
    WeatherAction, WeatherMsg, WeatherState, WEATHER_SEARCH_INPUT_ID,
};
use crate::core::blur::{self, BlurPath};
use crate::core::config::{self, AppConfig};
use crate::core::dbus::{self, CliCommand};
use crate::core::events::{BusEvent, CoreEvent, EventBus};
use crate::core::layout::{
    self, DockEdge, LayoutOrientation, ResolvedBlock, ResolvedLayout, ResolvedRect, SlideDir,
    SlotId,
};
use crate::core::module::{
    self, wrap_element_with_style_shaders, wrap_element_with_style_shaders_clipped,
    wrap_popover_with_style_shaders, DynOverlayModule, DynShellModule, DynTabModule, ErasedMsg,
    ModuleContext, ModuleDescriptor, ModuleKind, ModuleLifecycle, MonitorInfo, SearchProvider,
    SearchRegistry, SearchResult, ShellAction, ShellContext, ShellHandle, ShellModuleInfo,
    SystemTabEntry, TabInfo, TabMeta, ThemeModule, ThemeModuleInfo,
};
use crate::core::module_loader::{self, ModuleScanResult};
use crate::core::sounds::{self, SoundEvent};
use crate::core::themes;
use crate::shader::{BackdropShader, OverlayShader, ShaderClock};
use crate::style::motion::scale_color_alpha;
use crate::style::widgets::{
    destructive_btn, fav_item_btn, icon_text, pill_badge, plan_close_btn, power_btn, primary_btn,
    section_header, sidebar_folder_btn_gliding, sidebar_footer_btn,
    sidebar_nav_active_indicator_style, sidebar_nav_btn_gliding, subnote, sys_card, themed_input,
    themed_scrollable, top_tool_btn, vim_mode_pill, SlideOffset, TriggerHandle,
};
use crate::style::{
    resolve_tokens_from_config, watch_style_packages, FrameStyle, PerSideBorders, PopupEntrance,
    SideBorder, StyleTokens, StyleWatchEvent, StyledFrame,
};
use crate::widgets::{
    gliding_hash, gliding_indicator, gliding_target, GLIDING_SIDEBAR_DURATION,
};
use crate::surfaces::media_popout::{self, MediaPopoutAction, MediaPopoutMsg, MediaPopoutState};
use crate::surfaces::notifications::{self, NotifAction, NotifMsg, NotificationsState};
use crate::surfaces::osd::{self, OsdAction, OsdMsg, OsdState};
use crate::surfaces::polkit::{self, PolkitAction, PolkitMsg, PolkitState};
use crate::surfaces::popout::{self, PopoutFadeTransition, PopoutStore, PopoutWindowState};
use crate::surfaces::stickies::{self, StickiesMsg, StickiesState, StickyAction};
use crate::surfaces::switcher::{self, SwitcherMsg, SwitcherState, SwitcherUiAction};

const TRUST_INPUT_ID: &str = "trust-confirm-input";

/// Evaluates GTK4's `cubic-bezier(0.25, 0.8, 0.25, 1.0)` ease-out curve for `t` in `0.0..=1.0`.
fn cubic_bezier_ease_out(t: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let (x1, y1, x2, y2) = (0.25_f32, 0.8_f32, 0.25_f32, 1.0_f32);
    let sample_x = |u: f32| -> f32 {
        let inv = 1.0 - u;
        3.0 * inv * inv * u * x1 + 3.0 * inv * u * u * x2 + u * u * u
    };
    let sample_y = |u: f32| -> f32 {
        let inv = 1.0 - u;
        3.0 * inv * inv * u * y1 + 3.0 * inv * u * u * y2 + u * u * u
    };
    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    let mut u = t;
    for _ in 0..8 {
        let x = sample_x(u);
        if (x - t).abs() < 1e-4 {
            break;
        }
        if x < t {
            lo = u;
        } else {
            hi = u;
        }
        u = 0.5 * (lo + hi);
    }
    sample_y(u).clamp(0.0, 1.0)
}

pub fn main() -> iced_exwlshell::Result {
    let is_reloaded = std::env::var_os(dbus::RELOAD_ENV_VAR).is_some();
    if is_reloaded {
        std::env::remove_var(dbus::RELOAD_ENV_VAR);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !is_reloaded && dbus::try_forward_to_running_instance(&args) {
        return Ok(());
    }
    dbus::set_startup_commands(dbus::parse_cli_args(&args));

    config::ensure_bundled_fonts();
    config::ensure_builtin_styles();
    let cfg = config::get();
    sounds::reload_active_pack();

    let startup_blur_path = blur::apply_surface_blur("lily-iced-dashboard");
    eprintln!("[lily-iced] blur: {}", startup_blur_path.label());

    let ui_font_name = config::resolved_ui_font_name(&cfg);
    let default_font = style::font_for_family(&ui_font_name);
    let text_size = (14.0 * (cfg.font_scale as f32).clamp(0.75, 1.50))
        .round()
        .max(8.0);

    let mut app_builder = daemon(
        LilyIcedApp::new,
        "lily-iced-dashboard",
        LilyIcedApp::update,
        LilyIcedApp::view,
    )
    .title(LilyIcedApp::title)
    .theme(LilyIcedApp::app_theme)
    .style(LilyIcedApp::app_style)
    .subscription(LilyIcedApp::subscription)
    .on_new_shell(|info| {
        matches!(info.shell, ShellType::LayerShell).then_some(Message::ShellCreated(info))
    })
    .layer_settings(LayerShellSettings {
        anchor: Anchor::all(),
        layer: Layer::Top,
        exclusive_zone: -1,
        size: LayerSize::FILL,
        keyboard_interactivity: KeyboardInteractivity::OnDemand,
        start_mode: StartMode::Active,
        ..Default::default()
    })
    .default_font(default_font)
    .default_text_size(text_size);

    for font_bytes in config::load_josefin_font_bytes() {
        app_builder = app_builder.font(font_bytes);
    }

    app_builder.run()
}

struct TabSlot {
    id: &'static str,
    title: &'static str,
    icon: &'static str,
    lifecycle: ModuleLifecycle,
    is_system_group: bool,
    builder: fn() -> Box<dyn DynTabModule>,
    instance: Option<Box<dyn DynTabModule>>,
    loaded: bool,
}

impl TabSlot {
    fn meta(&self) -> TabMeta {
        if let Some(ref inst) = self.instance {
            inst.meta()
        } else {
            TabMeta {
                id: self.id,
                title: self.title,
                icon: self.icon,
                lifecycle: self.lifecycle,
                kind: ModuleKind::Tab,
                system_tab_title: None,
                has_detail_pane: false,
            }
        }
    }
}

struct OverlaySlot {
    id: &'static str,
    is_headless: bool,
    instance: Box<dyn DynOverlayModule>,
}

struct ShellDescriptorSlot {
    id: &'static str,
    title: &'static str,
    builder: Option<fn() -> Box<dyn DynShellModule>>,
}

struct ActiveShell {
    id: &'static str,
    instance: Box<dyn DynShellModule>,
}

#[derive(Clone, Debug)]
struct TrustModalState {
    repo_dir: PathBuf,
    scan: ModuleScanResult,
    input: String,
    error: Option<String>,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
enum WindowKind {
    MainDashboard,
    FloatingSurface {
        surface: String,
        namespace: String,
    },
    StandaloneTabPopout {
        tab_id: &'static str,
        title: String,
    },
}

#[derive(Clone, Debug)]
struct WindowEntry {
    kind: WindowKind,
    size: Size,
}

#[derive(Clone, Debug)]
struct TabPopoutRecord {
    title: String,
    window_id: Option<Id>,
    width: u32,
    height: u32,
    state: PopoutWindowState,
    fade: PopoutFadeTransition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivePopoutDrag {
    TabPopout {
        window_id: Id,
        tab_id: &'static str,
    },
    Sticky,
}

#[derive(Clone, Debug)]
struct TabContextMenu {
    tab: &'static str,
    pos: Point,
}

#[to_exwlshell_message]
#[derive(Debug, Clone)]
enum Message {
    ShellCreated(ShellInfo),
    IcedEvent(Event, Id, bool),
    CliCommand(CliCommand),
    ToggleDrawer,
    CloseDrawer,
    TriggerHovered(bool),
    AnimationTick(Instant),
    ToggleDetailPane,
    SelectTab(&'static str),
    ToggleGroup(String),
    OpenTabContextMenu(&'static str),
    CloseTabContextMenu,
    ContextOpenTab(&'static str),
    ContextRestartTab(&'static str),
    ContextKillTab(&'static str),
    ContextPopoutTab(&'static str),
    ClosePopoutWindow(Id),
    ToggleTabPopoutPin(&'static str),
    StartTabPopoutDrag(Id, &'static str, Point),
    PopoutDragMove(Id, Point),
    PopoutDragEnd(Id),
    RunPowerAction(String),
    PowerSlotPressed(usize, String),
    DisarmPower(u64),
    TogglePowerMenu,
    ExecutePowerMenuAction(String),
    ReloadDashboard,
    TrustInputChanged(String),
    TrustConfirmSubmit,
    TrustCancel,
    ReloadProgressTick,
    ReloadTelemetrySampled(module_loader::BuildTelemetrySample),
    ReloadBuildFinished(Result<PathBuf, String>),
    StyleFileChanged(StyleWatchEvent),
    Tray(TrayMsg),
    Weather(WeatherMsg),
    Session(SessionMsg),
    Osd(OsdMsg),
    Polkit(PolkitMsg),
    Switcher(SwitcherMsg),
    Notifications(NotifMsg),
    MediaPopout(MediaPopoutMsg),
    Stickies(StickiesMsg),
    CloseAllPopovers,
    ToggleVimMode,
    ToggleVimHelp,
    LaunchCapture { monitor: bool },
    LaunchColorPicker,
    KeyboardCapturedSync,
    SecondarySurfacePressed(Id),
    TabMod(&'static str, ErasedMsg),
    OverlayMod(&'static str, ErasedMsg),
    ShellMod(&'static str, ErasedMsg),
    ShaderClickPulse(Id),
    Noop,
    QuitApp,
}

struct LilyIcedApp {
    main_window_id: Option<Id>,
    main_shell_initialized: bool,
    main_window_focused: bool,
    run_focus_pending: bool,
    last_main_keyboard_interactivity: Option<KeyboardInteractivity>,
    deferred_popout_keyboard_ids: HashSet<Id>,
    #[cfg(test)]
    run_focus_assert_count: usize,
    #[cfg(test)]
    main_kb_change_count: usize,
    run_follow_mouse: config::RunFollowMouseOverride,
    windows: HashMap<Id, WindowEntry>,
    window_size: Size,
    drawer_open: bool,
    drawer_progress: f32,
    drawer_anim_target: f32,
    drawer_anim_last_tick: Option<Instant>,
    trigger_hovered: bool,
    handle_hover_progress: f32,
    handle_hover_target: f32,
    handle_anim_last_tick: Option<Instant>,
    tab_transition_progress: f32,
    tab_transition_dir: f32,
    tab_anim_last_tick: Option<Instant>,
    detail_content_progress: f32,
    detail_content_last_tick: Option<Instant>,
    detail_slide_progress: f32,
    detail_slide_target: f32,
    detail_slide_last_tick: Option<Instant>,
    detail_open: bool,
    active_tab: Option<&'static str>,
    collapsed_groups: Vec<String>,
    context_menu: Option<TabContextMenu>,
    power_menu_open: bool,
    armed_power_slot: Option<usize>,
    armed_power_gen: u64,
    trust_modal: Option<TrustModalState>,
    reload_in_progress: bool,
    reload_failed: bool,
    reload_pid: Arc<AtomicU32>,
    reload_started_at: Option<Instant>,
    reload_tracker: module_loader::ReloadProgressTracker,
    cfg: AppConfig,
    tokens: StyleTokens,
    cached_layout: ResolvedLayout,
    backdrop: BackdropShader,
    overlay: OverlayShader,
    shader_clock: Arc<Mutex<ShaderClock>>,
    shaders_enabled: bool,
    shader_fps: u32,
    blur_path: BlurPath,
    event_bus: EventBus,
    search_registry: SearchRegistry,
    badges: HashMap<String, String>,
    status_note: String,
    tray: TrayState,
    weather: WeatherState,
    session: SessionState,
    osd: OsdState,
    polkit: PolkitState,
    switcher: SwitcherState,
    notifications: NotificationsState,
    media_popout: MediaPopoutState,
    stickies: StickiesState,
    tab_popouts: HashMap<&'static str, TabPopoutRecord>,
    popout_store: PopoutStore,
    active_drag: Option<ActivePopoutDrag>,
    vim: VimState,
    tabs: Vec<TabSlot>,
    overlays: Vec<OverlaySlot>,
    theme_modules: Vec<Box<dyn ThemeModule>>,
    shell_descriptors: Vec<ShellDescriptorSlot>,
    active_shell: Option<ActiveShell>,
}

impl LilyIcedApp {
    fn resolve_tokens_with_themes(cfg: &AppConfig, theme_modules: &[Box<dyn ThemeModule>]) -> StyleTokens {
        let mut tokens = resolve_tokens_from_config(cfg);
        let active_style = cfg.button_style.trim();
        let active_theme = cfg.theme_preset.trim();
        for tm in theme_modules {
            if tm.id().eq_ignore_ascii_case(active_style)
                || active_style
                    .strip_prefix("theme:")
                    .is_some_and(|s| tm.id().eq_ignore_ascii_case(s))
                || tm.id().eq_ignore_ascii_case(active_theme)
            {
                tm.patch_tokens(&mut tokens);
            }
        }
        tokens
    }

    fn new() -> (Self, Task<Message>) {
        Self::new_with_descriptors(modules_gen::all_modules(), true)
    }

    fn new_with_descriptors(
        descriptors: Vec<ModuleDescriptor>,
        init_surfaces: bool,
    ) -> (Self, Task<Message>) {
        let cfg = config::get();
        let backdrop_error = crate::shader::backdrop_error_slot();
        let overlay_error = crate::shader::overlay_error_slot();

        let mut theme_modules: Vec<Box<dyn ThemeModule>> = Vec::new();
        let mut theme_infos: Vec<ThemeModuleInfo> = Vec::new();
        let mut shell_descriptors: Vec<ShellDescriptorSlot> = Vec::new();
        let mut shell_infos: Vec<ShellModuleInfo> = Vec::new();
        let mut sys_tab_entries: Vec<SystemTabEntry> = Vec::new();
        let mut tabs: Vec<TabSlot> = Vec::new();
        let mut overlay_builders: Vec<(&'static str, bool, fn() -> Box<dyn DynOverlayModule>)> =
            Vec::new();
        let search_registry = SearchRegistry::new();

        for desc in &descriptors {
            if let Some(init_fn) = desc.init {
                init_fn();
            }
            if let Some(reg) = desc.register_search {
                reg(&search_registry);
            }
            if desc.system_tab_title.is_some() || desc.build_system_tab.is_some() {
                sys_tab_entries.push(SystemTabEntry {
                    module_id: desc.id,
                    title: desc.system_tab_title.unwrap_or(desc.title),
                    icon: desc.icon,
                    has_dedicated_builder: desc.build_system_tab.is_some(),
                });
            }
            match desc.kind {
                ModuleKind::Tab => {
                    if let Some(builder) = desc.build_tab {
                        let is_system_group =
                            desc.id == "system" || desc.system_tab_title.is_some();
                        tabs.push(TabSlot {
                            id: desc.id,
                            title: desc.title,
                            icon: desc.icon,
                            lifecycle: desc.lifecycle,
                            is_system_group,
                            builder,
                            instance: None,
                            loaded: false,
                        });
                    }
                }
                ModuleKind::Overlay => {
                    if let Some(builder) = desc.build_overlay {
                        overlay_builders.push((desc.id, desc.is_headless, builder));
                    }
                    if let Some(sys_builder) = desc.build_system_tab {
                        tabs.push(TabSlot {
                            id: desc.id,
                            title: desc.system_tab_title.unwrap_or(desc.title),
                            icon: desc.icon,
                            lifecycle: ModuleLifecycle::Stateful,
                            is_system_group: true,
                            builder: sys_builder,
                            instance: None,
                            loaded: false,
                        });
                    }
                }
                ModuleKind::Shell => {
                    shell_descriptors.push(ShellDescriptorSlot {
                        id: desc.id,
                        title: desc.title,
                        builder: desc.build_shell,
                    });
                    shell_infos.push(ShellModuleInfo {
                        id: desc.id,
                        title: desc.title,
                    });
                    if let Some(sys_builder) = desc.build_system_tab {
                        tabs.push(TabSlot {
                            id: desc.id,
                            title: desc.system_tab_title.unwrap_or(desc.title),
                            icon: desc.icon,
                            lifecycle: ModuleLifecycle::Stateful,
                            is_system_group: true,
                            builder: sys_builder,
                            instance: None,
                            loaded: false,
                        });
                    }
                }
                ModuleKind::Theme => {
                    if let Some(builder) = desc.build_theme {
                        let tm = builder();
                        theme_infos.push(ThemeModuleInfo {
                            id: tm.id(),
                            name: tm.name(),
                        });
                        theme_modules.push(tm);
                    }
                }
            }
        }

        module::set_registered_system_tabs(sys_tab_entries);
        module::set_loaded_theme_modules(theme_infos);
        module::set_loaded_shell_modules(shell_infos);

        // Register built-in "tabs" SearchRegistry provider for Run omnibar `tab <name>` jumps.
        let tab_list: Vec<(String, String, String)> = tabs
            .iter()
            .map(|t| (t.id.to_string(), t.title.to_string(), t.icon.to_string()))
            .collect();
        search_registry.register(
            SearchProvider::new(
                "tabs",
                "Dashboard Tabs",
                ["tab"],
                move |q| {
                    let ql = q.trim().to_ascii_lowercase();
                    tab_list
                        .iter()
                        .filter(|(id, title, _)| {
                            ql.is_empty()
                                || id.to_ascii_lowercase().contains(&ql)
                                || title.to_ascii_lowercase().contains(&ql)
                        })
                        .map(|(id, title, icon)| {
                            SearchResult::new(title.clone(), id.clone())
                                .subtitle(format!("Switch to {} tab", title))
                                .icon(icon.clone())
                                .score(80)
                        })
                        .collect()
                },
                |_id| {},
            )
            .global(true),
        );

        let tokens = Self::resolve_tokens_with_themes(&cfg, &theme_modules);

        let shader_fps = if cfg.shader_fps_cap.trim() == "30" {
            30
        } else {
            60
        };
        let window_size = Size::new(1920.0, 1080.0);
        let shader_clock = Arc::new(Mutex::new(ShaderClock::new(shader_fps)));

        let mut backdrop = BackdropShader {
            window_size,
            clock: shader_clock.clone(),
            last_error: backdrop_error,
            shader_revision: 1,
            ..Default::default()
        };
        let mut overlay = OverlayShader {
            window_size,
            clock: shader_clock.clone(),
            last_error: overlay_error,
            shader_revision: 1,
            ..Default::default()
        };
        sync_shader_uniforms(&mut backdrop, &mut overlay, &tokens);

        let default_tab = cfg.layout.default_tab.trim().to_ascii_lowercase();
        let active_tab = tabs
            .iter()
            .find(|t| t.id.eq_ignore_ascii_case(&default_tab))
            .or_else(|| tabs.first())
            .map(|t| t.id);

        if let Some(active_id) = active_tab {
            if let Some(slot) = tabs.iter_mut().find(|t| t.id == active_id) {
                let inst = (slot.builder)();
                inst.register_search(&search_registry);
                slot.instance = Some(inst);
                slot.loaded = true;
            }
        }

        let mut event_bus = EventBus::new();
        let mut overlays = Vec::with_capacity(overlay_builders.len());
        let init_monitor = MonitorInfo {
            logical_width: window_size.width.round() as i32,
            logical_height: window_size.height.round() as i32,
            scale_factor: 1.0,
            connector: cfg.layout.pinned_monitor.clone(),
        };
        let mut startup_tasks = Vec::new();
        for (ov_id, is_headless, builder) in overlay_builders {
            let mut ov = builder();
            ov.register_search(&search_registry);
            let t = {
                let mut ctx = ModuleContext {
                    events: &mut event_bus,
                    tokens: &tokens,
                    search: &search_registry,
                    monitor: init_monitor.clone(),
                    drawer_open: true,
                    shaders_enabled: cfg.shaders_enabled,
                    shader_fps,
                };
                ov.on_drawer_state(true, &mut ctx)
            };
            startup_tasks.push(t.map(move |m| Message::OverlayMod(ov_id, m)));
            overlays.push(OverlaySlot {
                id: ov_id,
                is_headless,
                instance: ov,
            });
        }

        let detail_open = active_tab
            .and_then(|id| tabs.iter().find(|t| t.id == id))
            .and_then(|t| t.instance.as_ref())
            .is_some_and(|inst| inst.has_detail_pane());

        if init_surfaces {
            polkit::init(cfg.tools.polkit_agent);
            notifications::init();
            media_popout::init(cfg.layout.chrome.show_media_popout);
        }
        let media_enabled = cfg.layout.chrome.show_media_popout;
        let initial_dnd = cfg.notifications.dnd;
        let mut tray = TrayState::new();
        tray.sync_native_notif(0, initial_dnd);

        let cached_layout = Self::solve_layout_for(window_size, &cfg, detail_open);
        let mut vim = VimState::new();
        vim.sync_on_drawer_open(&cfg.bindings);

        let popout_store = PopoutStore::load();

        let mut app = Self {
            main_window_id: None,
            main_shell_initialized: false,
            main_window_focused: false,
            run_focus_pending: false,
            last_main_keyboard_interactivity: None,
            deferred_popout_keyboard_ids: HashSet::new(),
            #[cfg(test)]
            run_focus_assert_count: 0,
            #[cfg(test)]
            main_kb_change_count: 0,
            run_follow_mouse: config::RunFollowMouseOverride::new(init_surfaces),
            windows: HashMap::new(),
            window_size,
            drawer_open: true,
            drawer_progress: 1.0,
            drawer_anim_target: 1.0,
            drawer_anim_last_tick: None,
            trigger_hovered: false,
            handle_hover_progress: 0.0,
            handle_hover_target: 0.0,
            handle_anim_last_tick: None,
            tab_transition_progress: 1.0,
            tab_transition_dir: 1.0,
            tab_anim_last_tick: None,
            detail_content_progress: 1.0,
            detail_content_last_tick: None,
            detail_slide_progress: if detail_open { 1.0 } else { 0.0 },
            detail_slide_target: if detail_open { 1.0 } else { 0.0 },
            detail_slide_last_tick: None,
            detail_open,
            active_tab,
            collapsed_groups: cfg.layout.collapsed_folders.clone(),
            context_menu: None,
            power_menu_open: false,
            armed_power_slot: None,
            armed_power_gen: 0,
            trust_modal: None,
            reload_in_progress: false,
            reload_failed: false,
            reload_pid: Arc::new(AtomicU32::new(0)),
            reload_started_at: None,
            reload_tracker: module_loader::ReloadProgressTracker::default(),
            shaders_enabled: cfg.shaders_enabled,
            shader_fps,
            blur_path: blur::current_blur_path(),
            cfg,
            tokens,
            cached_layout,
            backdrop,
            overlay,
            shader_clock,
            event_bus,
            search_registry,
            badges: HashMap::new(),
            status_note: if tabs.is_empty() {
                "Shell ready (0 modules)".to_string()
            } else {
                "Ready".to_string()
            },
            tray,
            weather: WeatherState::new(),
            session: SessionState::new(),
            osd: OsdState::new(),
            polkit: PolkitState::new(),
            switcher: SwitcherState::new(),
            notifications: NotificationsState::new(),
            media_popout: MediaPopoutState::new(media_enabled),
            stickies: StickiesState::load(),
            tab_popouts: HashMap::new(),
            popout_store,
            active_drag: None,
            vim,
            tabs,
            overlays,
            theme_modules,
            shell_descriptors,
            active_shell: None,
        };

        if let Some(active_id) = app.active_tab {
            let mon = app.monitor_info();
            if let Some(slot) = app.tabs.iter_mut().find(|t| t.id == active_id) {
                if let Some(ref mut inst) = slot.instance {
                    let mut ctx = ModuleContext {
                        events: &mut app.event_bus,
                        tokens: &app.tokens,
                        search: &app.search_registry,
                        monitor: mon,
                        drawer_open: app.drawer_open,
                        shaders_enabled: app.shaders_enabled,
                        shader_fps: app.shader_fps,
                    };
                    let t = inst.on_show(&mut ctx);
                    startup_tasks.push(t.map(move |m| Message::TabMod(active_id, m)));
                }
            }
        }
        app.sync_run_follow_mouse_override();
        startup_tasks.push(app.request_run_focus());
        startup_tasks.push(app.reconcile_active_shell());
        startup_tasks.push(app.drain_events());

        (app, Task::batch(startup_tasks))
    }

    fn title(&self, id: Id) -> Option<String> {
        match self.windows.get(&id).map(|w| &w.kind) {
            Some(WindowKind::StandaloneTabPopout { title, .. }) => {
                Some(format!("Lily — {}", title))
            }
            Some(WindowKind::FloatingSurface { surface, .. }) => Some(surface.clone()),
            _ => Some("Lily Iced Dashboard".to_string()),
        }
    }

    fn app_theme(&self, _id: Id) -> iced::Theme {
        self.tokens.iced_theme()
    }

    fn app_style(&self, _theme: &iced::Theme) -> iced::theme::Style {
        iced::theme::Style {
            background_color: Color::TRANSPARENT,
            text_color: self.tokens.fg_main(),
        }
    }

    fn monitor_info(&self) -> MonitorInfo {
        MonitorInfo {
            logical_width: self.window_size.width.round() as i32,
            logical_height: self.window_size.height.round() as i32,
            scale_factor: 1.0,
            connector: self.cfg.layout.pinned_monitor.clone(),
        }
    }

    fn sync_from_config(&mut self, bump_shaders: bool) {
        self.cfg = config::get();
        self.collapsed_groups = self.cfg.layout.collapsed_folders.clone();
        self.shaders_enabled = self.cfg.shaders_enabled;
        self.shader_fps = if self.cfg.shader_fps_cap.trim() == "30" {
            30
        } else {
            60
        };
        self.tokens = Self::resolve_tokens_with_themes(&self.cfg, &self.theme_modules);
        if let Ok(mut clk) = self.shader_clock.lock() {
            clk.set_fps_cap(self.shader_fps);
            if !self.shaders_enabled || self.tokens.active_shader_key.is_none() {
                clk.reset();
            }
        }
        sync_shader_uniforms(&mut self.backdrop, &mut self.overlay, &self.tokens);
        if bump_shaders {
            self.backdrop.shader_revision = self.backdrop.shader_revision.wrapping_add(1);
            self.overlay.shader_revision = self.overlay.shader_revision.wrapping_add(1);
        }
        self.refresh_cached_layout();
    }

    fn trigger_shader_pulse(&self, strength: f32) {
        if let Ok(mut clk) = self.shader_clock.lock() {
            clk.trigger_pulse(strength);
        }
    }

    fn reset_shader_clock(&self) {
        if let Ok(mut clk) = self.shader_clock.lock() {
            clk.reset();
        }
    }

    fn reset_shader_clock_if_idle(&self) {
        let any_active = self.main_shaders_active()
            || (self.popout_shaders_active() && self.has_any_shaded_secondary_window());
        if !any_active {
            self.reset_shader_clock();
        }
    }

    fn monitor_bounds(&self) -> (i32, i32) {
        let w = self.window_size.width.round() as i32;
        let h = self.window_size.height.round() as i32;
        if w >= 320 && h >= 240 {
            (w, h)
        } else {
            (1920, 1080)
        }
    }

    fn has_active_popout_drag(&self) -> bool {
        self.active_drag.is_some() || self.stickies.has_active_drag()
    }

    fn is_tab_popout_visible(&self, tab_id: &str) -> bool {
        self.tab_popouts
            .get(tab_id)
            .is_some_and(|rec| rec.state.is_visible(self.drawer_open))
    }

    fn popouts_animated(&self) -> bool {
        self.cfg.layout.anim_duration_ms > 0
    }

    fn has_animating_tab_popouts(&self) -> bool {
        self.tab_popouts.values().any(|rec| rec.fade.is_animating())
    }

    fn is_popout_window_hiding(&self, id: Id) -> bool {
        self.tab_popouts
            .values()
            .any(|rec| rec.window_id == Some(id) && rec.fade.is_hiding())
            || self.stickies.is_window_hiding(id)
    }

    fn tick_tab_popout_animations(&mut self, now: Instant) -> Task<Message> {
        let mut keys: Vec<&'static str> = self.tab_popouts.keys().copied().collect();
        keys.sort_unstable();
        let mut tasks = Vec::new();
        let mut closed_any = false;
        for tab_id in keys {
            let mut finished_wid = None;
            if let Some(rec) = self.tab_popouts.get_mut(&tab_id) {
                if rec.fade.advance(now) {
                    rec.state.drag = None;
                    finished_wid = rec.window_id.take();
                }
            }
            if let Some(wid) = finished_wid {
                closed_any = true;
                tasks.push(self.close_floating_surface(wid));
            }
        }
        if closed_any {
            self.reset_shader_clock_if_idle();
        }
        Task::batch(tasks)
    }

    fn is_animating(&self) -> bool {
        (self.drawer_progress - self.drawer_anim_target).abs() > f32::EPSILON
            || (self.handle_hover_progress - self.handle_hover_target).abs() > f32::EPSILON
            || (self.tab_transition_progress - 1.0).abs() > f32::EPSILON
            || (self.detail_content_progress - 1.0).abs() > f32::EPSILON
            || (self.detail_slide_progress - self.detail_slide_target).abs() > f32::EPSILON
            || self.notifications.is_animating()
            || self.has_animating_tab_popouts()
            || self.stickies.is_animating()
    }

    fn sync_shader_drawer_progress(&mut self) {
        let eased = cubic_bezier_ease_out(self.drawer_progress);
        self.backdrop.drawer_progress = eased;
        self.overlay.drawer_progress = eased;
    }

    fn start_drawer_transition(&mut self, open: bool) {
        self.drawer_open = open;
        self.drawer_anim_target = if open { 1.0 } else { 0.0 };
        self.trigger_hovered = false;
        self.handle_hover_target = 0.0;
        self.handle_hover_progress = 0.0;
        self.handle_anim_last_tick = None;
        if self.cfg.layout.anim_duration_ms == 0 || self.active_shell.is_some() {
            self.drawer_progress = self.drawer_anim_target;
            self.drawer_anim_last_tick = None;
            self.sync_shader_drawer_progress();
        } else {
            self.drawer_anim_last_tick = Some(Instant::now());
        }
    }

    fn start_tab_transition(&mut self, prev_tab: Option<&'static str>, next_tab: &'static str) {
        if prev_tab == Some(next_tab) || self.cfg.layout.anim_duration_ms == 0 || self.active_shell.is_some() {
            self.tab_transition_progress = 1.0;
            self.tab_anim_last_tick = None;
            return;
        }
        let order = self.visible_tab_order();
        let prev_idx = prev_tab.and_then(|p| order.iter().position(|&t| t == p));
        let next_idx = order.iter().position(|&t| t == next_tab);
        self.tab_transition_dir = match (prev_idx, next_idx) {
            (Some(p), Some(n)) if n < p => -1.0,
            _ => 1.0,
        };
        self.tab_transition_progress = 0.0;
        self.tab_anim_last_tick = Some(Instant::now());
    }

    fn start_detail_content_transition(&mut self) {
        if self.cfg.layout.anim_duration_ms == 0 || self.active_shell.is_some() {
            self.detail_content_progress = 1.0;
            self.detail_content_last_tick = None;
            return;
        }
        self.detail_content_progress = 0.0;
        self.detail_content_last_tick = Some(Instant::now());
    }

    fn start_detail_slide(&mut self, open: bool) {
        let target = if open { 1.0 } else { 0.0 };
        self.detail_slide_target = target;
        if self.cfg.layout.anim_duration_ms == 0 || self.active_shell.is_some() {
            self.detail_slide_progress = target;
            self.detail_slide_last_tick = None;
        } else if (self.detail_slide_progress - target).abs() > f32::EPSILON {
            self.detail_slide_last_tick = Some(Instant::now());
        }
    }

    fn tab_slot(&self, tab_id: &str) -> Option<&TabSlot> {
        self.tabs.iter().find(|t| t.id == tab_id)
    }

    fn tab_slot_mut(&mut self, tab_id: &str) -> Option<&mut TabSlot> {
        self.tabs.iter_mut().find(|t| t.id == tab_id)
    }

    fn find_tab_id(&self, id: &str) -> Option<&'static str> {
        self.tabs
            .iter()
            .find(|t| t.id.eq_ignore_ascii_case(id.trim()))
            .map(|t| t.id)
    }

    fn tab_has_detail(&self, tab_id: Option<&'static str>) -> bool {
        if self.weather.popover_open {
            return false;
        }
        let Some(id) = tab_id else {
            return false;
        };
        self.tab_slot(id)
            .and_then(|s| s.instance.as_ref())
            .is_some_and(|inst| inst.has_detail_pane())
    }

    fn ensure_tab_loaded(&mut self, tab_id: &'static str) {
        let search = self.search_registry.clone();
        if let Some(slot) = self.tab_slot_mut(tab_id) {
            if slot.instance.is_none() {
                let inst = (slot.builder)();
                inst.register_search(&search);
                slot.instance = Some(inst);
            }
            slot.loaded = true;
        }
    }

    fn shutdown_all_modules(&mut self) {
        self.run_follow_mouse.restore_live();
        self.teardown_active_shell();
        polkit::shutdown();
        notifications::shutdown();
        media_popout::shutdown();
        self.stickies.flush_now();
        self.popout_store.flush();
        let _ = self.polkit.cancel_all();
        for slot in &mut self.tabs {
            if let Some(ref mut inst) = slot.instance {
                inst.shutdown();
            }
        }
        for ov in &mut self.overlays {
            ov.instance.shutdown();
        }
        crate::core::audio_ctl::shutdown();
        crate::core::module::trigger_ram_wipe();
    }

    fn solve_layout_for(window_size: Size, cfg: &AppConfig, detail_visible: bool) -> ResolvedLayout {
        let mw = window_size.width.max(640.0).round() as i32;
        let mh = window_size.height.max(480.0).round() as i32;
        let spec = layout::current_spec();
        if spec.is_classic_sidebar {
            layout::resolve_classic_multi_island(mw, mh, cfg, detail_visible)
        } else {
            layout::resolve_layout(&spec, mw, mh, 1.0, detail_visible)
        }
    }

    fn refresh_cached_layout(&mut self) {
        let detail_visible = self.detail_open && self.tab_has_detail(self.active_tab);
        self.cached_layout = Self::solve_layout_for(self.window_size, &self.cfg, detail_visible);
    }

    fn context_menu_rect(&self) -> Option<ResolvedRect> {
        let menu = self.context_menu.as_ref()?;
        let mw = self.window_size.width.max(640.0);
        let mh = self.window_size.height.max(480.0);
        let w = 186;
        let h = 148;
        let x = (menu.pos.x as i32).clamp(8, (mw as i32 - w - 8).max(8));
        let y = (menu.pos.y as i32).clamp(8, (mh as i32 - h - 8).max(8));
        Some(ResolvedRect { x, y, w, h })
    }

    fn trust_modal_rect(&self) -> Option<ResolvedRect> {
        let _ = self.trust_modal.as_ref()?;
        let mw = self.window_size.width.max(640.0).round() as i32;
        let mh = self.window_size.height.max(480.0).round() as i32;
        let w = 540.min(mw - 32);
        let h = 380.min(mh - 32);
        Some(ResolvedRect {
            x: ((mw - w) / 2).max(16),
            y: ((mh - h) / 2).max(16),
            w,
            h,
        })
    }

    fn power_menu_rect(&self) -> Option<ResolvedRect> {
        if !self.power_menu_open {
            return None;
        }
        let mw = self.window_size.width.max(640.0).round() as i32;
        let mh = self.window_size.height.max(480.0).round() as i32;
        let w = 186;
        let h = 196;
        let (x, y) = if let Some(tab_b) = self.cached_layout.blocks.get(&SlotId::TabList) {
            (
                (tab_b.rect.x + 6).clamp(8, (mw - w - 8).max(8)),
                (tab_b.rect.y + tab_b.rect.h - h - 72).clamp(8, (mh - h - 8).max(8)),
            )
        } else {
            (16, (mh - h - 72).max(8))
        };
        Some(ResolvedRect { x, y, w, h })
    }

    fn has_any_popover(&self) -> bool {
        self.trust_modal.is_some()
            || self.context_menu.is_some()
            || self.power_menu_open
            || self.tray.has_open_popover()
            || self.weather.popover_open
            || self.vim.help_open
    }

    fn close_all_popovers(&mut self) -> bool {
        let mut changed = self.trust_modal.take().is_some();
        changed |= self.context_menu.take().is_some();
        if self.power_menu_open {
            self.power_menu_open = false;
            changed = true;
        }
        changed |= self.tray.close_popovers();
        if self.weather.popover_open {
            self.weather.popover_open = false;
            changed = true;
        }
        if self.vim.help_open {
            self.vim.help_open = false;
            changed = true;
        }
        self.event_bus.publish_custom("popovers:close", "");
        changed
    }

    fn active_popover_rect(&self) -> Option<ResolvedRect> {
        self.trust_modal_rect()
            .or_else(|| self.context_menu_rect())
            .or_else(|| self.power_menu_rect())
            .or_else(|| self.tray.ws_preview_rect(self.window_size))
            .or_else(|| self.tray.tray_menu_rect(self.window_size))
            .or_else(|| self.vim.help_rect(self.window_size))
    }

    fn build_tab_infos(&self) -> Vec<TabInfo> {
        let visible = self.visible_tab_order();
        self.tabs
            .iter()
            .map(|slot| {
                let meta = slot.meta();
                TabInfo {
                    id: slot.id.to_string(),
                    title: meta.title.to_string(),
                    lifecycle: meta.lifecycle,
                    in_sidebar: visible.contains(&slot.id),
                    is_loaded: slot.loaded,
                    badge: self.badges.get(slot.id).cloned(),
                }
            })
            .collect()
    }

    fn build_shell_handle(&self) -> ShellHandle {
        ShellHandle::new(
            self.build_tab_infos(),
            self.active_tab.map(str::to_string),
            self.drawer_open,
            self.badges.clone(),
        )
    }

    fn build_shell_context(&self) -> ShellContext<'_> {
        ShellContext::new(
            &self.tokens,
            &self.search_registry,
            self.monitor_info(),
            self.drawer_open,
            self.shaders_enabled,
            self.shader_fps,
            self.window_size,
            self.build_shell_handle(),
        )
        .with_shaders(&self.backdrop, &self.overlay)
    }

    fn teardown_active_shell(&mut self) -> bool {
        if let Some(mut shell) = self.active_shell.take() {
            shell.instance.on_teardown();
            true
        } else {
            false
        }
    }

    fn fallback_to_standard_shell(&mut self, reason: Option<String>) -> Task<Message> {
        self.teardown_active_shell();
        config::update(|c| {
            c.active_shell.clear();
        });
        self.cfg.active_shell.clear();
        layout::force_reload();
        self.refresh_cached_layout();
        self.blur_path = blur::apply_surface_blur("lily-iced-dashboard");
        self.status_note = match reason {
            Some(ref r) if !r.trim().is_empty() => {
                format!("Shell: standard (fallback: {})", r.trim())
            }
            _ => "Shell: standard".to_string(),
        };
        self.event_bus.publish(CoreEvent::LayoutChanged);
        self.event_bus.publish(CoreEvent::StyleReloaded);
        let drain = self.drain_events();
        Task::batch([drain, self.apply_input_region_task()])
    }

    fn reconcile_active_shell(&mut self) -> Task<Message> {
        let requested = self.cfg.active_shell.trim().to_string();
        if requested.is_empty() {
            if self.teardown_active_shell() {
                layout::force_reload();
                self.refresh_cached_layout();
                self.status_note = "Shell: standard".to_string();
            }
            return Task::none();
        }

        if self
            .active_shell
            .as_ref()
            .is_some_and(|s| s.id.eq_ignore_ascii_case(&requested))
        {
            return self
                .run_active_shell_hook(0, |shell, ctx| shell.instance.on_layout_refresh(ctx));
        }

        let Some((desc_id, desc_title, builder)) = self
            .shell_descriptors
            .iter()
            .find(|d| d.id.eq_ignore_ascii_case(&requested))
            .and_then(|d| d.builder.map(|b| (d.id, d.title, b)))
        else {
            let had_custom = self.teardown_active_shell();
            eprintln!(
                "[lily-iced] Shell override '{}' not found or missing build_shell(); using standard shell",
                requested
            );
            if had_custom {
                layout::force_reload();
                self.refresh_cached_layout();
            }
            self.status_note =
                format!("Shell '{}' not installed — using standard shell", requested);
            return Task::none();
        };

        self.teardown_active_shell();
        let mut instance = builder();
        let (mount_res, mount_actions) = {
            let ctx = self.build_shell_context();
            let res = instance.on_mount(&ctx);
            let actions = ctx.drain_actions();
            (res, actions)
        };

        match mount_res {
            Ok(mount_task) => {
                self.active_shell = Some(ActiveShell {
                    id: desc_id,
                    instance,
                });
                self.status_note = format!("Shell: {}", desc_title);
                let mut tasks = vec![
                    mount_task.map(move |m| Message::ShellMod(desc_id, m)),
                    self.process_shell_actions(mount_actions, 0),
                ];
                if self.drawer_open {
                    let open_task = self.run_active_shell_hook(0, |shell, ctx| {
                        shell.instance.on_open_changed(true, ctx)
                    });
                    tasks.push(open_task);
                }
                Task::batch(tasks)
            }
            Err(err) => {
                instance.on_teardown();
                eprintln!(
                    "[lily-iced] Shell '{}' on_mount failed ({}); falling back to standard shell",
                    desc_id, err
                );
                self.fallback_to_standard_shell(Some(err))
            }
        }
    }

    fn run_active_shell_hook(
        &mut self,
        depth: u8,
        f: impl FnOnce(&mut ActiveShell, &ShellContext<'_>) -> Task<ErasedMsg>,
    ) -> Task<Message> {
        let Some(mut shell) = self.active_shell.take() else {
            return Task::none();
        };
        let shell_id = shell.id;
        let (task, actions) = {
            let ctx = self.build_shell_context();
            let t = f(&mut shell, &ctx);
            let acts = ctx.drain_actions();
            (t, acts)
        };
        self.active_shell = Some(shell);
        let action_task = self.process_shell_actions(actions, depth);
        Task::batch([task.map(move |m| Message::ShellMod(shell_id, m)), action_task])
    }

    fn process_shell_actions(&mut self, actions: Vec<ShellAction>, depth: u8) -> Task<Message> {
        if actions.is_empty() || depth >= 4 {
            return Task::none();
        }
        let mut tasks = Vec::new();
        let mut need_region = false;
        let mut need_drain = false;

        for action in actions {
            match action {
                ShellAction::SwitchTab(tab_id) => {
                    if let Some(id) = self.find_tab_id(&tab_id) {
                        tasks.push(self.select_tab_internal(id));
                        self.trigger_shader_pulse(0.85);
                        sounds::play(SoundEvent::TabSwitch);
                        self.event_bus.publish(CoreEvent::TabChanged(id.to_string()));
                        need_drain = true;
                        need_region = true;
                    }
                }
                ShellAction::EnsureTabLoaded(tab_id) => {
                    if let Some(id) = self.find_tab_id(&tab_id) {
                        self.ensure_tab_loaded(id);
                    }
                }
                ShellAction::KillTab { tab_id, reopen } => {
                    if let Some(id) = self.find_tab_id(&tab_id) {
                        if reopen {
                            self.restart_tab(id);
                            sounds::play(SoundEvent::ButtonClick);
                        } else {
                            self.kill_tab(id);
                            sounds::play(SoundEvent::DestructiveClick);
                        }
                        let next_detail = self.tab_has_detail(self.active_tab);
                        self.detail_open = next_detail;
                        self.start_detail_slide(next_detail);
                        self.refresh_cached_layout();
                        need_region = true;
                    }
                }
                ShellAction::MountTabStandalone {
                    tab_id,
                    width,
                    height,
                } => {
                    if let Some(id) = self.find_tab_id(&tab_id) {
                        sounds::play(SoundEvent::PaneOpen);
                        tasks.push(self.spawn_tab_popout_sized(
                            id,
                            width.unwrap_or(480),
                            height.unwrap_or(580),
                        ));
                        need_region = true;
                    }
                }
                ShellAction::SetOpen(open) => {
                    if self.drawer_open != open {
                        self.start_drawer_transition(open);
                        self.close_all_popovers();
                        if !open {
                            self.clear_focus_on_close();
                            if self.drawer_progress == 0.0 {
                                self.reset_shader_clock_if_idle();
                            }
                            sounds::play(SoundEvent::DashClose);
                        } else {
                            self.vim.sync_on_drawer_open(&self.cfg.bindings);
                            self.trigger_shader_pulse(1.0);
                            sounds::play(SoundEvent::DashOpen);
                            tasks.push(self.tray.refresh_on_open(&self.cfg).map(Message::Tray));
                            tasks.push(self.weather.refresh_on_open().map(Message::Weather));
                            tasks.push(self.request_run_focus());
                        }
                        self.event_bus.publish(CoreEvent::DrawerToggled(open));
                        need_drain = true;
                        need_region = true;
                    }
                }
                ShellAction::ToggleOpen => {
                    let next = !self.drawer_open;
                    self.start_drawer_transition(next);
                    self.close_all_popovers();
                    if !next {
                        self.clear_focus_on_close();
                        if self.drawer_progress == 0.0 {
                            self.reset_shader_clock_if_idle();
                        }
                        sounds::play(SoundEvent::DashClose);
                    } else {
                        self.vim.sync_on_drawer_open(&self.cfg.bindings);
                        self.trigger_shader_pulse(1.0);
                        sounds::play(SoundEvent::DashOpen);
                        tasks.push(self.tray.refresh_on_open(&self.cfg).map(Message::Tray));
                        tasks.push(self.weather.refresh_on_open().map(Message::Weather));
                        tasks.push(self.request_run_focus());
                    }
                    self.event_bus.publish(CoreEvent::DrawerToggled(next));
                    need_drain = true;
                    need_region = true;
                }
                ShellAction::PlaySound(name) => {
                    sounds::play_by_name(&name);
                }
                ShellAction::PublishCustomEvent { topic, payload } => {
                    self.event_bus.publish_custom(topic, payload);
                    need_drain = true;
                }
                ShellAction::ReloadDashboard => {
                    tasks.push(Task::done(Message::ReloadDashboard));
                }
                ShellAction::RefreshRegions => {
                    need_region = true;
                }
                ShellAction::FallbackToStandardShell { reason } => {
                    tasks.push(self.fallback_to_standard_shell(reason));
                    return Task::batch(tasks);
                }
            }
        }

        if need_drain {
            tasks.push(self.drain_events_with_depth(depth + 1));
        }
        if need_region {
            tasks.push(self.apply_input_region_task());
        }
        Task::batch(tasks)
    }

    fn input_rects(&self) -> Vec<ResolvedRect> {
        if let Some(ref shell) = self.active_shell {
            let ctx = self.build_shell_context();
            let mut rects = if let Some(custom) = shell.instance.input_rects(&ctx) {
                custom
            } else if self.drawer_open {
                vec![ResolvedRect {
                    x: 0,
                    y: 0,
                    w: self.window_size.width.max(640.0).round() as i32,
                    h: self.window_size.height.max(480.0).round() as i32,
                }]
            } else {
                Vec::new()
            };
            if self.drawer_open {
                if let Some(tab_rect) = shell.instance.active_tab_rect(&ctx) {
                    rects.push(tab_rect);
                }
                if let Some(detail_rect) = shell.instance.detail_pane_rect(&ctx) {
                    rects.push(detail_rect);
                }
                if let Some(pop_rect) = self.active_popover_rect() {
                    rects.push(pop_rect);
                }
            } else if let Some(pop_rect) = self.trust_modal_rect() {
                rects.push(pop_rect);
            }
            return rects;
        }

        let resolved = &self.cached_layout;
        let mut rects = Vec::new();
        if self.drawer_open && resolved.is_classic_sidebar {
            if let Some(unified) = self.classic_unified_rect(resolved) {
                rects.push(unified);
                if let Some(trig) = resolved.blocks.get(&SlotId::Trigger) {
                    if trig.visible {
                        rects.push(self.classic_riding_trigger_rect(unified, trig));
                    }
                }
            }
            if let Some(pop_rect) = self.active_popover_rect() {
                rects.push(pop_rect);
            }
            return rects;
        }

        for (&slot, block) in &resolved.blocks {
            if !block.visible {
                continue;
            }
            if self.drawer_open {
                if slot != SlotId::Trigger {
                    rects.push(block.rect);
                }
            } else if slot == SlotId::Trigger {
                rects.push(self.closed_trigger_rect(block));
            } else if block.always_visible {
                rects.push(block.rect);
            }
        }
        if self.drawer_open {
            if let Some(pop_rect) = self.active_popover_rect() {
                rects.push(pop_rect);
            }
        }
        rects
    }

    fn closed_trigger_rect(&self, block: &ResolvedBlock) -> ResolvedRect {
        let mw = self.window_size.width.max(640.0).round() as i32;
        let mh = self.window_size.height.max(480.0).round() as i32;
        if !self.trigger_hovered && self.handle_hover_progress <= 0.001 {
            return block.rect;
        }
        let target_w = ((block.rect.h as f32 * 0.36).clamp(24.0, 38.0)).ceil() as i32;
        let target_h = ((block.rect.w as f32 * 0.36).clamp(24.0, 38.0)).ceil() as i32;
        match block.dock_edge {
            Some(DockEdge::Left) => ResolvedRect {
                x: 0,
                y: block.rect.y,
                w: target_w,
                h: block.rect.h,
            },
            Some(DockEdge::Right) => ResolvedRect {
                x: (mw - target_w).max(0),
                y: block.rect.y,
                w: target_w,
                h: block.rect.h,
            },
            Some(DockEdge::Top) => ResolvedRect {
                x: block.rect.x,
                y: 0,
                w: block.rect.w,
                h: target_h,
            },
            Some(DockEdge::Bottom) => ResolvedRect {
                x: block.rect.x,
                y: (mh - target_h).max(0),
                w: block.rect.w,
                h: target_h,
            },
            None => block.rect,
        }
    }

    fn classic_unified_rect(&self, resolved: &ResolvedLayout) -> Option<ResolvedRect> {
        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        for slot in [
            SlotId::Workspaces,
            SlotId::TabList,
            SlotId::MainPanel,
            SlotId::DetailPane,
        ] {
            if let Some(b) = resolved.blocks.get(&slot) {
                if b.visible {
                    min_x = min_x.min(b.rect.x);
                    min_y = min_y.min(b.rect.y);
                    max_x = max_x.max(b.rect.x + b.rect.w);
                    max_y = max_y.max(b.rect.y + b.rect.h);
                }
            }
        }
        if min_x < max_x && min_y < max_y {
            Some(ResolvedRect {
                x: min_x,
                y: min_y,
                w: max_x - min_x,
                h: max_y - min_y,
            })
        } else {
            None
        }
    }

    fn trigger_protrude_px(&self, span: f32, riding: bool) -> f32 {
        let hover_eased = cubic_bezier_ease_out(self.handle_hover_progress);
        if riding {
            12.0 + (16.0 - 12.0) * hover_eased
        } else {
            let target = (span * 0.36).clamp(24.0, 38.0);
            14.0 + (target - 14.0) * hover_eased
        }
    }

    fn classic_riding_trigger_rect(
        &self,
        unified: ResolvedRect,
        trig: &ResolvedBlock,
    ) -> ResolvedRect {
        let is_right = self.cfg.layout.side.eq_ignore_ascii_case("right");
        let protrude = self.trigger_protrude_px(trig.rect.h.max(40) as f32, true);
        let w = (protrude + 1.0).ceil() as i32;
        let x = if is_right {
            (unified.x - protrude.round() as i32).max(0)
        } else {
            (unified.x + unified.w - 1).max(0)
        };
        ResolvedRect {
            x,
            y: trig.rect.y,
            w,
            h: trig.rect.h,
        }
    }

    fn slot_blur_radii(&self, block: &ResolvedBlock) -> [f32; 4] {
        let extra = block
            .extra_class
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_start_matches('.'));
        match (block.slot, extra) {
            (SlotId::MainPanel, Some(ex)) => {
                self.tokens.panel_corner_radii(&["dash-box", "layout-block", ex])
            }
            (SlotId::MainPanel, None) => {
                self.tokens.panel_corner_radii(&["dash-box", "layout-block"])
            }
            (SlotId::DetailPane, Some(ex)) => {
                self.tokens.panel_corner_radii(&["plan-detail-pane", "layout-block", ex])
            }
            (SlotId::DetailPane, None) => {
                self.tokens.panel_corner_radii(&["plan-detail-pane", "layout-block"])
            }
            (_, Some(ex)) => self.tokens.panel_corner_radii(&["layout-block", ex]),
            (_, None) => self.tokens.panel_corner_radii(&["layout-block"]),
        }
    }

    fn blur_rects(&self) -> Vec<(ResolvedRect, [f32; 4])> {
        if let Some(ref shell) = self.active_shell {
            let ctx = self.build_shell_context();
            let r = self.tokens.panel_radius;
            let mut rects = if let Some(custom) = shell.instance.blur_rects(&ctx) {
                custom
                    .into_iter()
                    .map(|b| (b.rect, b.corner_radii))
                    .collect()
            } else if let Some(custom_input) = shell.instance.input_rects(&ctx) {
                custom_input
                    .into_iter()
                    .map(|rect| (rect, [r; 4]))
                    .collect()
            } else if self.drawer_open {
                vec![(
                    ResolvedRect {
                        x: 0,
                        y: 0,
                        w: self.window_size.width.max(640.0).round() as i32,
                        h: self.window_size.height.max(480.0).round() as i32,
                    },
                    [r; 4],
                )]
            } else {
                Vec::new()
            };
            if self.drawer_open {
                if let Some(tab_rect) = shell.instance.active_tab_rect(&ctx) {
                    rects.push((tab_rect, [r; 4]));
                }
                if let Some(detail_rect) = shell.instance.detail_pane_rect(&ctx) {
                    rects.push((detail_rect, [r; 4]));
                }
                if let Some(pop_rect) = self.active_popover_rect() {
                    let cr = self.tokens.context_menu_frame_style().radius;
                    rects.push((
                        pop_rect,
                        [cr.top_left, cr.top_right, cr.bottom_right, cr.bottom_left],
                    ));
                }
            } else if let Some(pop_rect) = self.trust_modal_rect() {
                let cr = self.tokens.context_menu_frame_style().radius;
                rects.push((
                    pop_rect,
                    [cr.top_left, cr.top_right, cr.bottom_right, cr.bottom_left],
                ));
            }
            return rects;
        }

        let resolved = &self.cached_layout;
        let mut rects = Vec::new();
        let drawer_settled = self.drawer_open && self.drawer_progress >= 0.999;
        if drawer_settled && resolved.is_classic_sidebar {
            if let Some(unified) = self.classic_unified_rect(resolved) {
                let r = self.tokens.panel_radius;
                let is_right = self.cfg.layout.side.eq_ignore_ascii_case("right");
                let radii = if is_right {
                    [r, 0.0, 0.0, r]
                } else {
                    [0.0, r, r, 0.0]
                };
                rects.push((unified, radii));
            }
            if let Some(pop_rect) = self.active_popover_rect() {
                let r = self.tokens.context_menu_frame_style().radius;
                rects.push((
                    pop_rect,
                    [r.top_left, r.top_right, r.bottom_right, r.bottom_left],
                ));
            }
            return rects;
        }
        if resolved.is_classic_sidebar {
            return rects;
        }
        for (&slot, block) in &resolved.blocks {
            if !block.visible || slot == SlotId::Trigger {
                continue;
            }
            if block.always_visible || drawer_settled {
                rects.push((block.rect, self.slot_blur_radii(block)));
            }
        }
        if drawer_settled {
            if let Some(pop_rect) = self.active_popover_rect() {
                let r = self.tokens.context_menu_frame_style().radius;
                rects.push((
                    pop_rect,
                    [r.top_left, r.top_right, r.bottom_right, r.bottom_left],
                ));
            }
        }
        rects
    }

    fn main_keyboard_interactivity(&self) -> KeyboardInteractivity {
        let want_exclusive = self.trust_modal.is_some()
            || (self.drawer_open
                && self.active_tab == Some("run")
                && !self.has_any_popover()
                && !(self.cfg.bindings.vim.enabled && self.cfg.bindings.vim.start_in_normal));
        if let Some(ref shell) = self.active_shell {
            if shell.instance.wants_keyboard(self.drawer_open) || self.trust_modal.is_some() {
                if want_exclusive {
                    KeyboardInteractivity::Exclusive
                } else {
                    KeyboardInteractivity::OnDemand
                }
            } else {
                KeyboardInteractivity::None
            }
        } else if want_exclusive {
            KeyboardInteractivity::Exclusive
        } else if self.drawer_open {
            KeyboardInteractivity::OnDemand
        } else {
            KeyboardInteractivity::None
        }
    }

    fn apply_input_region_task(&mut self) -> Task<Message> {
        self.sync_run_follow_mouse_override();
        let mut tasks = Vec::new();
        if !self.should_auto_focus_run() && !self.deferred_popout_keyboard_ids.is_empty() {
            tasks.push(self.flush_deferred_popout_keyboard_interactivity());
        }
        let Some(id) = self.main_window_id else {
            return Task::batch(tasks);
        };
        let rects = self.input_rects();
        // exwlshellev-0.21.4 attaches ext_background_effect_surface_v1 unconditionally, so always
        // submit rounded-corner BlurOption::Region (or BlurOption::None when closed with no
        // always_visible islands) even under Hyprland 0.56+.
        let blur_opt = blur::blur_option_for_rounded_rects(&self.blur_rects());
        let interactivity = self.main_keyboard_interactivity();
        tasks.push(Task::done(Message::SetInputRegion {
            id,
            callback: RegionActionCB::new(move |region| {
                for r in &rects {
                    let _ = region.add(r.x, r.y, r.w, r.h);
                }
            }),
        }));
        if self.last_main_keyboard_interactivity != Some(interactivity) {
            self.last_main_keyboard_interactivity = Some(interactivity);
            #[cfg(test)]
            {
                self.main_kb_change_count += 1;
            }
            tasks.push(Task::done(Message::KeyboardInteractivityChange {
                id,
                keyboard_interactivity: interactivity,
            }));
        }
        tasks.push(Task::done(Message::BlurOptionChange {
            id,
            option: blur_opt,
        }));
        Task::batch(tasks)
    }

    fn flush_deferred_popout_keyboard_interactivity(&mut self) -> Task<Message> {
        let mut ids: Vec<Id> = self.deferred_popout_keyboard_ids.drain().collect();
        ids.sort();
        let tasks: Vec<Task<Message>> = ids
            .into_iter()
            .filter(|id| self.windows.contains_key(id))
            .map(|id| {
                Task::done(Message::KeyboardInteractivityChange {
                    id,
                    keyboard_interactivity: KeyboardInteractivity::OnDemand,
                })
            })
            .collect();
        Task::batch(tasks)
    }

    fn promote_deferred_popout_keyboard(&mut self, id: Id) -> Task<Message> {
        if self.deferred_popout_keyboard_ids.remove(&id) && self.windows.contains_key(&id) {
            self.run_focus_pending = false;
            Task::done(Message::KeyboardInteractivityChange {
                id,
                keyboard_interactivity: KeyboardInteractivity::OnDemand,
            })
        } else {
            Task::none()
        }
    }

    fn spawn_floating_surface(
        &mut self,
        surface: impl Into<String>,
        namespace: impl Into<String>,
        mut settings: NewLayerShellSettings,
    ) -> (Id, Task<Message>) {
        let id = Id::unique();
        let surface_s = surface.into();
        let ns_s = namespace.into();
        let _surface_blur = blur::apply_surface_blur(&ns_s);
        settings.namespace = Some(ns_s.clone());
        let (init_w, init_h) = settings.size.to_set();
        if matches!(
            settings.blur_option,
            BlurOption::None | BlurOption::FullRegion
        ) {
            settings.blur_option = if init_w > 0 && init_h > 0 {
                blur::blur_option_for_rects_with_radius(
                    &[ResolvedRect {
                        x: 0,
                        y: 0,
                        w: init_w as i32,
                        h: init_h as i32,
                    }],
                    self.tokens.panel_radius,
                )
            } else {
                BlurOption::FullRegion
            };
        }
        let size = if init_w > 0 && init_h > 0 {
            Size::new(init_w as f32, init_h as f32)
        } else {
            Size::new(420.0, 260.0)
        };
        self.windows.insert(
            id,
            WindowEntry {
                kind: WindowKind::FloatingSurface {
                    surface: surface_s,
                    namespace: ns_s,
                },
                size,
            },
        );
        (id, Task::done(Message::NewLayerShell { settings, id }))
    }

    fn close_floating_surface(&mut self, id: Id) -> Task<Message> {
        self.windows.remove(&id);
        self.deferred_popout_keyboard_ids.remove(&id);
        match self.active_drag {
            Some(ActivePopoutDrag::TabPopout { window_id, .. }) if window_id == id => {
                self.active_drag = None;
            }
            _ => {}
        }
        Task::batch([
            Task::done(Message::SetInputRegion {
                id,
                callback: RegionActionCB::new(|_| {}),
            }),
            Task::done(Message::BlurOptionChange {
                id,
                option: BlurOption::None,
            }),
            Task::done(Message::KeyboardInteractivityChange {
                id,
                keyboard_interactivity: KeyboardInteractivity::None,
            }),
            Task::done(Message::RemoveWindow(id)),
        ])
    }

    fn resize_floating_surface(
        &mut self,
        id: Id,
        anchor: Anchor,
        margin: Option<Margin>,
        width: u32,
        height: u32,
    ) -> Task<Message> {
        if let Some(entry) = self.windows.get_mut(&id) {
            entry.size = Size::new(width as f32, height as f32);
        }
        let blur_opt = blur::blur_option_for_rects_with_radius(
            &[ResolvedRect {
                x: 0,
                y: 0,
                w: width as i32,
                h: height as i32,
            }],
            self.tokens.panel_radius,
        );
        let mut tasks = vec![
            Task::done(Message::LayoutChange {
                id,
                anchor,
                size: LayerSize::px(width, height),
            }),
            Task::done(Message::BlurOptionChange {
                id,
                option: blur_opt,
            }),
        ];
        if let Some(m) = margin {
            tasks.push(Task::done(Message::MarginChange { id, margin: m }));
        }
        Task::batch(tasks)
    }

    fn refresh_floating_surface_blur(&self) -> Task<Message> {
        let mut tasks = Vec::new();
        for (&id, entry) in &self.windows {
            match entry.kind {
                WindowKind::FloatingSurface { ref namespace, .. } => {
                    let _ = blur::apply_surface_blur(namespace);
                    if namespace == notifications::NOTIF_TOAST_NAMESPACE {
                        let (_, _, blur_rects) = self.notifications.toast_surface_regions();
                        let option = blur::blur_option_for_rects_with_radius(
                            &blur_rects,
                            self.tokens.panel_radius,
                        );
                        tasks.push(Task::done(Message::BlurOptionChange { id, option }));
                    } else if namespace == media_popout::MEDIA_POPOUT_NAMESPACE {
                        let (_, _, parts) = self
                            .media_popout
                            .layout_geometry(self.tokens.panel_radius);
                        let option = media_popout::blur_option_for_parts(&parts);
                        tasks.push(Task::done(Message::BlurOptionChange { id, option }));
                    } else if !self.is_popout_window_hiding(id) {
                        let w = entry.size.width.round() as i32;
                        let h = entry.size.height.round() as i32;
                        let option = blur::blur_option_for_rects_with_radius(
                            &[ResolvedRect { x: 0, y: 0, w, h }],
                            self.tokens.panel_radius,
                        );
                        tasks.push(Task::done(Message::BlurOptionChange { id, option }));
                    }
                }
                WindowKind::StandaloneTabPopout { .. } => {
                    let _ = blur::apply_surface_blur("lily-iced-popout");
                    if !self.is_popout_window_hiding(id) {
                        let w = entry.size.width.round() as i32;
                        let h = entry.size.height.round() as i32;
                        let option = blur::blur_option_for_rects_with_radius(
                            &[ResolvedRect { x: 0, y: 0, w, h }],
                            self.tokens.panel_radius,
                        );
                        tasks.push(Task::done(Message::BlurOptionChange { id, option }));
                    }
                }
                WindowKind::MainDashboard => {}
            }
        }
        Task::batch(tasks)
    }

    fn handle_notif_action(&mut self, action: NotifAction) -> Task<Message> {
        match action {
            NotifAction::None => Task::none(),
            NotifAction::Batch(list) => {
                let tasks: Vec<Task<Message>> =
                    list.into_iter().map(|a| self.handle_notif_action(a)).collect();
                Task::batch(tasks)
            }
            NotifAction::SpawnToast {
                corner,
                height,
                rects,
            } => {
                let settings = notifications::toast_layer_settings(
                    &corner,
                    height,
                    &rects,
                    self.tokens.panel_radius,
                );
                let (id, spawn_task) = self.spawn_floating_surface(
                    "Lily Notifications",
                    notifications::NOTIF_TOAST_NAMESPACE,
                    settings,
                );
                self.notifications.toast_window_id = Some(id);
                let input_rects = rects.clone();
                let blur_opt =
                    blur::blur_option_for_rects_with_radius(&rects, self.tokens.panel_radius);
                Task::batch([
                    spawn_task,
                    Task::done(Message::SetInputRegion {
                        id,
                        callback: RegionActionCB::new(move |region| {
                            for r in &input_rects {
                                let _ = region.add(r.x, r.y, r.w, r.h);
                            }
                        }),
                    }),
                    Task::done(Message::BlurOptionChange {
                        id,
                        option: blur_opt,
                    }),
                ])
            }
            NotifAction::UpdateToast {
                id,
                corner,
                height,
                input_rects,
                blur_rects,
            } => {
                let (anchor, margin, _) = notifications::corner_anchor_and_margin(&corner);
                if let Some(entry) = self.windows.get_mut(&id) {
                    entry.size = Size::new(notifications::TOAST_WIDTH as f32, height as f32);
                }
                let blur_opt =
                    blur::blur_option_for_rects_with_radius(&blur_rects, self.tokens.panel_radius);
                Task::batch([
                    Task::done(Message::LayoutChange {
                        id,
                        anchor,
                        size: LayerSize::px(notifications::TOAST_WIDTH, height.max(1)),
                    }),
                    Task::done(Message::MarginChange { id, margin }),
                    Task::done(Message::SetInputRegion {
                        id,
                        callback: RegionActionCB::new(move |region| {
                            for r in &input_rects {
                                let _ = region.add(r.x, r.y, r.w, r.h);
                            }
                        }),
                    }),
                    Task::done(Message::BlurOptionChange {
                        id,
                        option: blur_opt,
                    }),
                ])
            }
            NotifAction::UpdateToastRegions {
                id,
                input_rects,
                blur_rects,
            } => {
                let blur_opt =
                    blur::blur_option_for_rects_with_radius(&blur_rects, self.tokens.panel_radius);
                Task::batch([
                    Task::done(Message::SetInputRegion {
                        id,
                        callback: RegionActionCB::new(move |region| {
                            for r in &input_rects {
                                let _ = region.add(r.x, r.y, r.w, r.h);
                            }
                        }),
                    }),
                    Task::done(Message::BlurOptionChange {
                        id,
                        option: blur_opt,
                    }),
                ])
            }
            NotifAction::CloseToast(id) => self.close_floating_surface(id),
            NotifAction::SpawnCenter { corner, height } => {
                let settings = notifications::center_layer_settings(
                    &corner,
                    height,
                    self.tokens.panel_radius,
                );
                let (id, task) = self.spawn_floating_surface(
                    "Lily Notification Center",
                    notifications::NOTIF_CENTER_NAMESPACE,
                    settings,
                );
                self.notifications.center_window_id = Some(id);
                task
            }
            NotifAction::UpdateCenter { id, corner, height } => {
                let (anchor, margin, _) = notifications::corner_anchor_and_margin(&corner);
                self.resize_floating_surface(
                    id,
                    anchor,
                    Some(margin),
                    notifications::CENTER_WIDTH,
                    height,
                )
            }
            NotifAction::CloseCenter(id) => self.close_floating_surface(id),
            NotifAction::BadgeChanged { unread, dnd } => {
                self.cfg.notifications.dnd = dnd;
                self.tray.sync_native_notif(unread, dnd);
                Task::none()
            }
        }
    }

    fn handle_media_popout_action(&mut self, action: MediaPopoutAction) -> Task<Message> {
        match action {
            MediaPopoutAction::None => Task::none(),
            MediaPopoutAction::Spawn {
                width,
                height,
                parts,
            } => {
                let settings = media_popout::layer_settings(width, height, &parts);
                let (id, spawn_task) = self.spawn_floating_surface(
                    "Lily Media Popout",
                    media_popout::MEDIA_POPOUT_NAMESPACE,
                    settings,
                );
                self.media_popout.window_id = Some(id);
                let rects: Vec<ResolvedRect> = parts.iter().map(|(r, _)| *r).collect();
                let blur_opt = media_popout::blur_option_for_parts(&parts);
                Task::batch([
                    spawn_task,
                    Task::done(Message::SetInputRegion {
                        id,
                        callback: RegionActionCB::new(move |region| {
                            for r in &rects {
                                let _ = region.add(r.x, r.y, r.w, r.h);
                            }
                        }),
                    }),
                    Task::done(Message::BlurOptionChange {
                        id,
                        option: blur_opt,
                    }),
                ])
            }
            MediaPopoutAction::Resize {
                id,
                width,
                height,
                parts,
            } => {
                if let Some(entry) = self.windows.get_mut(&id) {
                    entry.size = Size::new(width as f32, height as f32);
                }
                let rects: Vec<ResolvedRect> = parts.iter().map(|(r, _)| *r).collect();
                let blur_opt = media_popout::blur_option_for_parts(&parts);
                Task::batch([
                    Task::done(Message::LayoutChange {
                        id,
                        anchor: Anchor::Bottom | Anchor::Right,
                        size: LayerSize::px(width.max(1), height.max(1)),
                    }),
                    Task::done(Message::MarginChange {
                        id,
                        margin: media_popout::popout_margin(),
                    }),
                    Task::done(Message::SetInputRegion {
                        id,
                        callback: RegionActionCB::new(move |region| {
                            for r in &rects {
                                let _ = region.add(r.x, r.y, r.w, r.h);
                            }
                        }),
                    }),
                    Task::done(Message::BlurOptionChange {
                        id,
                        option: blur_opt,
                    }),
                ])
            }
            MediaPopoutAction::Close(id) => self.close_floating_surface(id),
        }
    }

    fn handle_sticky_action(&mut self, action: StickyAction) -> Task<Message> {
        self.handle_sticky_action_inner(action, false)
    }

    fn handle_sticky_action_inner(
        &mut self,
        action: StickyAction,
        defer_keyboard: bool,
    ) -> Task<Message> {
        match action {
            StickyAction::None => Task::none(),
            StickyAction::Batch(list) => {
                let tasks: Vec<Task<Message>> = list
                    .into_iter()
                    .map(|a| self.handle_sticky_action_inner(a, defer_keyboard))
                    .collect();
                Task::batch(tasks)
            }
            StickyAction::Spawn {
                note_id,
                x,
                y,
                w,
                h,
            } => {
                let mut settings =
                    stickies::layer_settings(x, y, w, h, self.tokens.card_radius);
                if defer_keyboard {
                    settings.keyboard_interactivity = KeyboardInteractivity::None;
                }
                let (id, task) = self.spawn_floating_surface(
                    format!("Lily Sticky {}", note_id),
                    stickies::STICKY_NAMESPACE,
                    settings,
                );
                if defer_keyboard {
                    self.deferred_popout_keyboard_ids.insert(id);
                }
                self.stickies.register_window(note_id, id);
                task
            }
            StickyAction::Move { id, x, y } => Task::done(Message::MarginChange {
                id,
                margin: Margin {
                    top: y.max(0),
                    right: 0,
                    bottom: 0,
                    left: x.max(0),
                },
            }),
            StickyAction::MoveResize { id, x, y, w, h } => {
                if let Some(entry) = self.windows.get_mut(&id) {
                    entry.size = Size::new(w as f32, h as f32);
                }
                let blur_opt = blur::blur_option_for_rects_with_radius(
                    &[ResolvedRect {
                        x: 0,
                        y: 0,
                        w: w as i32,
                        h: h as i32,
                    }],
                    self.tokens.card_radius,
                );
                Task::batch([
                    Task::done(Message::LayoutChange {
                        id,
                        anchor: Anchor::Top | Anchor::Left,
                        size: LayerSize::px(w.max(200), h.max(160)),
                    }),
                    Task::done(Message::MarginChange {
                        id,
                        margin: Margin {
                            top: y.max(0),
                            right: 0,
                            bottom: 0,
                            left: x.max(0),
                        },
                    }),
                    Task::done(Message::BlurOptionChange {
                        id,
                        option: blur_opt,
                    }),
                ])
            }
            StickyAction::BeginHide { id } => {
                self.deferred_popout_keyboard_ids.remove(&id);
                if matches!(self.active_drag, Some(ActivePopoutDrag::Sticky))
                    && !self.stickies.has_active_drag()
                {
                    self.active_drag = None;
                }
                Task::batch([
                    Task::done(Message::SetInputRegion {
                        id,
                        callback: RegionActionCB::new(|_| {}),
                    }),
                    Task::done(Message::BlurOptionChange {
                        id,
                        option: BlurOption::None,
                    }),
                    Task::done(Message::KeyboardInteractivityChange {
                        id,
                        keyboard_interactivity: KeyboardInteractivity::None,
                    }),
                ])
            }
            StickyAction::RestoreSurface { id, w, h } => {
                let cw = w.max(200) as i32;
                let ch = h.max(160) as i32;
                let blur_opt = blur::blur_option_for_rects_with_radius(
                    &[ResolvedRect {
                        x: 0,
                        y: 0,
                        w: cw,
                        h: ch,
                    }],
                    self.tokens.card_radius,
                );
                let kb = if defer_keyboard {
                    self.deferred_popout_keyboard_ids.insert(id);
                    KeyboardInteractivity::None
                } else {
                    self.deferred_popout_keyboard_ids.remove(&id);
                    KeyboardInteractivity::OnDemand
                };
                Task::batch([
                    Task::done(Message::SetInputRegion {
                        id,
                        callback: RegionActionCB::new(move |region| {
                            let _ = region.add(0, 0, cw, ch);
                        }),
                    }),
                    Task::done(Message::BlurOptionChange {
                        id,
                        option: blur_opt,
                    }),
                    Task::done(Message::KeyboardInteractivityChange {
                        id,
                        keyboard_interactivity: kb,
                    }),
                ])
            }
            StickyAction::Close(id) => {
                let task = self.close_floating_surface(id);
                self.reset_shader_clock_if_idle();
                task
            }
        }
    }

    fn handle_osd_action(&mut self, action: OsdAction) -> Task<Message> {
        match action {
            OsdAction::None => Task::none(),
            OsdAction::Spawn { height } => {
                let settings = osd::layer_settings(height, self.tokens.panel_radius);
                let (id, task) = self.spawn_floating_surface("Lily OSD", osd::OSD_NAMESPACE, settings);
                self.osd.window_id = Some(id);
                task
            }
            OsdAction::Resize { id, height } => self.resize_floating_surface(
                id,
                Anchor::Bottom,
                Some(Margin {
                    top: 0,
                    right: 0,
                    bottom: 72,
                    left: 0,
                }),
                osd::OSD_WIDTH,
                height,
            ),
            OsdAction::Close(id) => self.close_floating_surface(id),
            OsdAction::Error(err) => {
                self.status_note = format!("OSD error: {}", err);
                Task::none()
            }
        }
    }

    fn handle_polkit_action(&mut self, action: PolkitAction) -> Task<Message> {
        match action {
            PolkitAction::None => Task::none(),
            PolkitAction::Spawn { height } => {
                let settings = polkit::layer_settings(height, self.tokens.panel_radius);
                let (id, task) = self.spawn_floating_surface(
                    "Lily Polkit Authentication",
                    polkit::POLKIT_NAMESPACE,
                    settings,
                );
                self.polkit.window_id = Some(id);
                Task::batch([task, widget_op::focus(WidgetId::new(polkit::POLKIT_INPUT_ID))])
            }
            PolkitAction::Resize { id, height } => self.resize_floating_surface(
                id,
                Anchor::empty(),
                None,
                polkit::POLKIT_WIDTH,
                height,
            ),
            PolkitAction::ResizeAndFocus { id, height } => Task::batch([
                self.resize_floating_surface(
                    id,
                    Anchor::empty(),
                    None,
                    polkit::POLKIT_WIDTH,
                    height,
                ),
                widget_op::focus(WidgetId::new(polkit::POLKIT_INPUT_ID)),
            ]),
            PolkitAction::FocusInput => widget_op::focus(WidgetId::new(polkit::POLKIT_INPUT_ID)),
            PolkitAction::Close(id) => self.close_floating_surface(id),
        }
    }

    fn handle_switcher_action(&mut self, action: SwitcherUiAction) -> Task<Message> {
        match action {
            SwitcherUiAction::None => Task::none(),
            SwitcherUiAction::Spawn { width, height } => {
                let settings = switcher::layer_settings(width, height, self.tokens.panel_radius);
                let (id, task) = self.spawn_floating_surface(
                    "Lily Window Switcher",
                    switcher::SWITCHER_NAMESPACE,
                    settings,
                );
                self.switcher.window_id = Some(id);
                task
            }
            SwitcherUiAction::Resize { id, width, height } => {
                self.resize_floating_surface(id, Anchor::empty(), None, width, height)
            }
            SwitcherUiAction::Close(id) => self.close_floating_surface(id),
            SwitcherUiAction::FocusFilter => {
                widget_op::focus(WidgetId::new(switcher::SWITCHER_FILTER_ID))
            }
            SwitcherUiAction::FocusFilterEnd => {
                let wid = WidgetId::new(switcher::SWITCHER_FILTER_ID);
                Task::batch([
                    widget_op::focus(wid.clone()),
                    widget_op::move_cursor_to_end(wid),
                ])
            }
            SwitcherUiAction::UnfocusFilter => {
                widget_op::focus(WidgetId::new("__lily_switcher_unfocus"))
            }
        }
    }

    fn spawn_tab_popout(&mut self, tab_id: &'static str) -> Task<Message> {
        self.spawn_tab_popout_sized(tab_id, 480, 580)
    }

    fn spawn_tab_popout_sized(
        &mut self,
        tab_id: &'static str,
        width: u32,
        height: u32,
    ) -> Task<Message> {
        self.ensure_tab_loaded(tab_id);
        let title = self
            .tab_slot(tab_id)
            .map(|s| s.meta().title.to_string())
            .unwrap_or_else(|| tab_id.to_string());
        let w = width.clamp(280, 1600);
        let h = height.clamp(220, 1200);
        let bounds = self.monitor_bounds();
        let store_key = format!("tab:{}", tab_id);
        let saved = self.popout_store.get(&store_key).copied();

        let animate = self.popouts_animated();
        let mut restore_wid: Option<(Id, u32, u32)> = None;
        let rec = self
            .tab_popouts
            .entry(tab_id)
            .or_insert_with(|| {
                let mut state = PopoutWindowState::new(true, false);
                if let Some(ref entry) = saved {
                    state.apply_persisted(entry);
                }
                TabPopoutRecord {
                    title: title.clone(),
                    window_id: None,
                    width: w,
                    height: h,
                    state,
                    fade: PopoutFadeTransition::hidden(),
                }
            });

        rec.title = title;
        rec.width = w;
        rec.height = h;
        rec.state.visibility.open();
        rec.state.clamp_saved_pos((w as i32, h as i32), bounds);

        if let Some(wid) = rec.window_id {
            if rec.fade.is_hiding() {
                rec.fade.begin_show(animate);
                restore_wid = Some((wid, w, h));
            } else {
                self.status_note = format!("{} popout already open", tab_id);
                return Task::none();
            }
        }
        if let Some((wid, rw, rh)) = restore_wid {
            let cw = rw as i32;
            let ch = rh as i32;
            let blur_opt = blur::blur_option_for_rects_with_radius(
                &[ResolvedRect {
                    x: 0,
                    y: 0,
                    w: cw,
                    h: ch,
                }],
                self.tokens.panel_radius,
            );
            return Task::batch([
                Task::done(Message::SetInputRegion {
                    id: wid,
                    callback: RegionActionCB::new(move |region| {
                        let _ = region.add(0, 0, cw, ch);
                    }),
                }),
                Task::done(Message::BlurOptionChange {
                    id: wid,
                    option: blur_opt,
                }),
                Task::done(Message::KeyboardInteractivityChange {
                    id: wid,
                    keyboard_interactivity: KeyboardInteractivity::OnDemand,
                }),
            ]);
        }
        if rec.state.is_visible(self.drawer_open) {
            return self.map_tab_popout_window(tab_id, false);
        }
        Task::none()
    }

    fn map_tab_popout_window(
        &mut self,
        tab_id: &'static str,
        defer_keyboard: bool,
    ) -> Task<Message> {
        self.ensure_tab_loaded(tab_id);
        let bounds = self.monitor_bounds();
        let animate = self.popouts_animated();
        let Some(rec) = self.tab_popouts.get_mut(&tab_id) else {
            return Task::none();
        };
        if rec.window_id.is_some() {
            return Task::none();
        }
        let w = rec.width.clamp(280, 1600);
        let h = rec.height.clamp(220, 1200);
        let def_pos = popout::default_centered_pos(bounds.0, bounds.1, w as i32, h as i32);
        let (x, y) = rec.state.resolved_pos(def_pos, (w as i32, h as i32), bounds);
        rec.state.pos = Some((x, y));
        rec.fade.begin_show(animate);
        let title = rec.title.clone();

        let id = Id::unique();
        let popout_ns = "lily-iced-popout";
        let _popout_blur = blur::apply_surface_blur(popout_ns);
        let blur_option = blur::blur_option_for_rects_with_radius(
            &[ResolvedRect {
                x: 0,
                y: 0,
                w: w as i32,
                h: h as i32,
            }],
            self.tokens.panel_radius,
        );
        let settings = NewLayerShellSettings {
            size: LayerSize::px(w, h),
            layer: Layer::Overlay,
            anchor: Anchor::Top | Anchor::Left,
            exclusive_zone: Some(0),
            margin: Some(popout::top_left_margin(x, y)),
            keyboard_interactivity: if defer_keyboard {
                KeyboardInteractivity::None
            } else {
                KeyboardInteractivity::OnDemand
            },
            output_option: OutputOption::Active,
            events_transparent: false,
            namespace: Some(popout_ns.to_string()),
            blur_option,
        };
        rec.window_id = Some(id);
        if defer_keyboard {
            self.deferred_popout_keyboard_ids.insert(id);
        }
        self.windows.insert(
            id,
            WindowEntry {
                kind: WindowKind::StandaloneTabPopout { tab_id, title },
                size: Size::new(w as f32, h as f32),
            },
        );
        Task::done(Message::NewLayerShell { settings, id })
    }

    fn sync_tab_popouts_visibility(&mut self) -> Task<Message> {
        let mut keys: Vec<&'static str> = self.tab_popouts.keys().copied().collect();
        keys.sort_unstable();
        let defer_keyboard = self.drawer_open && self.should_auto_focus_run();
        let animate = self.popouts_animated();
        let mut tasks = Vec::new();
        for tab_id in keys {
            let (should_show, win_id, is_hiding, w, h) = match self.tab_popouts.get(&tab_id) {
                Some(rec) => (
                    rec.state.is_visible(self.drawer_open),
                    rec.window_id,
                    rec.fade.is_hiding(),
                    rec.width.clamp(280, 1600) as i32,
                    rec.height.clamp(220, 1200) as i32,
                ),
                None => continue,
            };
            if should_show && win_id.is_none() {
                tasks.push(self.map_tab_popout_window(tab_id, defer_keyboard));
            } else if should_show && is_hiding {
                if let Some(wid) = win_id {
                    if let Some(rec) = self.tab_popouts.get_mut(&tab_id) {
                        rec.fade.begin_show(animate);
                    }
                    let blur_opt = blur::blur_option_for_rects_with_radius(
                        &[ResolvedRect {
                            x: 0,
                            y: 0,
                            w,
                            h,
                        }],
                        self.tokens.panel_radius,
                    );
                    let kb = if defer_keyboard {
                        self.deferred_popout_keyboard_ids.insert(wid);
                        KeyboardInteractivity::None
                    } else {
                        self.deferred_popout_keyboard_ids.remove(&wid);
                        KeyboardInteractivity::OnDemand
                    };
                    tasks.push(Task::done(Message::SetInputRegion {
                        id: wid,
                        callback: RegionActionCB::new(move |region| {
                            let _ = region.add(0, 0, w, h);
                        }),
                    }));
                    tasks.push(Task::done(Message::BlurOptionChange {
                        id: wid,
                        option: blur_opt,
                    }));
                    tasks.push(Task::done(Message::KeyboardInteractivityChange {
                        id: wid,
                        keyboard_interactivity: kb,
                    }));
                }
            } else if !should_show {
                if let Some(wid) = win_id {
                    let close_now = if let Some(rec) = self.tab_popouts.get_mut(&tab_id) {
                        rec.state.drag = None;
                        if matches!(
                            self.active_drag,
                            Some(ActivePopoutDrag::TabPopout { window_id, .. }) if window_id == wid
                        ) {
                            self.active_drag = None;
                        }
                        let immediate = rec.fade.begin_hide(animate);
                        if immediate {
                            rec.window_id = None;
                        }
                        immediate
                    } else {
                        true
                    };
                    if close_now {
                        tasks.push(self.close_floating_surface(wid));
                    } else {
                        self.deferred_popout_keyboard_ids.remove(&wid);
                        tasks.push(Task::done(Message::SetInputRegion {
                            id: wid,
                            callback: RegionActionCB::new(|_| {}),
                        }));
                        tasks.push(Task::done(Message::BlurOptionChange {
                            id: wid,
                            option: BlurOption::None,
                        }));
                        tasks.push(Task::done(Message::KeyboardInteractivityChange {
                            id: wid,
                            keyboard_interactivity: KeyboardInteractivity::None,
                        }));
                    }
                }
            }
        }
        Task::batch(tasks)
    }

    fn close_tab_popout_explicit(&mut self, id: Id) -> Task<Message> {
        let tab_id = self.windows.get(&id).and_then(|e| match e.kind {
            WindowKind::StandaloneTabPopout { tab_id, .. } => Some(tab_id),
            _ => None,
        });
        if let Some(tid) = tab_id {
            if let Some(rec) = self.tab_popouts.get_mut(&tid) {
                rec.state.visibility.close_explicit();
                rec.state.drag = None;
                rec.fade.snap_hidden();
                rec.window_id = None;
            }
        }
        let task = self.close_floating_surface(id);
        self.reset_shader_clock_if_idle();
        task
    }

    fn reclamp_popouts_to_monitor(&mut self) -> Task<Message> {
        let bounds = self.monitor_bounds();
        let mut tasks = Vec::new();
        let st_act = self.stickies.set_monitor_bounds(bounds);
        tasks.push(self.handle_sticky_action(st_act));

        let mut tab_keys: Vec<&'static str> = self.tab_popouts.keys().copied().collect();
        tab_keys.sort_unstable();
        for tid in tab_keys {
            if let Some(rec) = self.tab_popouts.get_mut(&tid) {
                if rec
                    .state
                    .clamp_saved_pos((rec.width as i32, rec.height as i32), bounds)
                {
                    if let (Some(id), Some((x, y))) = (rec.window_id, rec.state.pos) {
                        tasks.push(Task::done(Message::MarginChange {
                            id,
                            margin: popout::top_left_margin(x, y),
                        }));
                    }
                }
            }
        }
        Task::batch(tasks)
    }

    fn close_window(&mut self, id: Id) -> Task<Message> {
        if self.windows.get(&id).is_some_and(|e| {
            matches!(e.kind, WindowKind::StandaloneTabPopout { .. })
        }) {
            return self.close_tab_popout_explicit(id);
        }
        self.close_floating_surface(id)
    }

    fn select_tab_internal(&mut self, next_id: &'static str) -> Task<Message> {
        let mut tasks = Vec::new();
        let prev_id = self.active_tab;
        if prev_id != Some(next_id) {
            if let Some(pid) = prev_id {
                let monitor = self.monitor_info();
                if let Some(prev_slot) = self.tabs.iter_mut().find(|t| t.id == pid) {
                    match prev_slot.lifecycle {
                        ModuleLifecycle::Stateless => {
                            if let Some(mut inst) = prev_slot.instance.take() {
                                inst.shutdown();
                            }
                            prev_slot.loaded = false;
                        }
                        ModuleLifecycle::VisibleOnly | ModuleLifecycle::Stateful => {
                            if let Some(ref mut inst) = prev_slot.instance {
                                let mut ctx = ModuleContext {
                                    events: &mut self.event_bus,
                                    tokens: &self.tokens,
                                    search: &self.search_registry,
                                    monitor,
                                    drawer_open: self.drawer_open,
                                    shaders_enabled: self.shaders_enabled,
                                    shader_fps: self.shader_fps,
                                };
                                tasks.push(
                                    inst.on_hide(&mut ctx)
                                        .map(move |m| Message::TabMod(pid, m)),
                                );
                            }
                        }
                    }
                }
            }
        }

        let prev_tab = self.active_tab;
        self.active_tab = Some(next_id);
        self.ensure_tab_loaded(next_id);
        let monitor = self.monitor_info();
        if let Some(slot) = self.tabs.iter_mut().find(|t| t.id == next_id) {
            if let Some(ref mut inst) = slot.instance {
                let mut ctx = ModuleContext {
                    events: &mut self.event_bus,
                    tokens: &self.tokens,
                    search: &self.search_registry,
                    monitor,
                    drawer_open: self.drawer_open,
                    shaders_enabled: self.shaders_enabled,
                    shader_fps: self.shader_fps,
                };
                tasks.push(
                    inst.on_show(&mut ctx)
                        .map(move |m| Message::TabMod(next_id, m)),
                );
            }
        }

        let next_detail = self.tab_has_detail(Some(next_id));
        self.detail_open = next_detail;
        self.start_tab_transition(prev_tab, next_id);
        self.start_detail_slide(next_detail);
        if let Some(pos) = self.visible_tab_order().iter().position(|&t| t == next_id) {
            self.vim.nav_index = pos;
        }
        self.refresh_cached_layout();
        tasks.push(self.request_run_focus());
        Task::batch(tasks)
    }

    fn drain_events(&mut self) -> Task<Message> {
        self.drain_events_with_depth(0)
    }

    fn drain_events_with_depth(&mut self, depth: u8) -> Task<Message> {
        let mut tasks = Vec::new();
        let mut need_region_update = false;
        let mut need_token_sync = false;
        let mut bump_shader = false;
        let mut reload_requested = false;
        let mut layout_changed = false;

        let events = self.event_bus.drain();
        let monitor = self.monitor_info();
        for ev in events {
            match &ev {
                BusEvent::Core(CoreEvent::SidebarBadgeChanged { tab_id, badge }) => {
                    if let Some(b) = badge {
                        self.badges.insert(tab_id.clone(), b.clone());
                    } else {
                        self.badges.remove(tab_id);
                    }
                }
                BusEvent::Core(CoreEvent::TabChanged(tab_id)) => {
                    if let Some(id) = self.find_tab_id(tab_id) {
                        if self.active_tab != Some(id) {
                            tasks.push(self.select_tab_internal(id));
                        }
                        need_region_update = true;
                    }
                    if self.active_shell.is_some() {
                        let tab_clone = tab_id.clone();
                        tasks.push(self.run_active_shell_hook(depth + 1, |shell, ctx| {
                            shell.instance.on_tab_changed(&tab_clone, ctx)
                        }));
                    }
                }
                BusEvent::Core(CoreEvent::LayoutChanged) => {
                    self.cfg = config::get();
                    self.collapsed_groups = self.cfg.layout.collapsed_folders.clone();
                    layout::force_reload();
                    self.refresh_cached_layout();
                    let (mp_t, mp_act) = self.media_popout.update(
                        MediaPopoutMsg::SetEnabled(self.cfg.layout.chrome.show_media_popout),
                        self.tokens.panel_radius,
                    );
                    tasks.push(mp_t.map(Message::MediaPopout));
                    tasks.push(self.handle_media_popout_action(mp_act));
                    layout_changed = true;
                    need_region_update = true;
                }
                BusEvent::Core(CoreEvent::StyleReloaded) => {
                    need_token_sync = true;
                    need_region_update = true;
                    bump_shader = true;
                    self.trigger_shader_pulse(1.0);
                    let (n_t, n_act) = self.notifications.update(NotifMsg::SyncConfig);
                    tasks.push(n_t.map(Message::Notifications));
                    tasks.push(self.handle_notif_action(n_act));
                    tasks.push(self.refresh_floating_surface_blur());
                }
                BusEvent::Core(CoreEvent::ThemeChanged) => {
                    need_token_sync = true;
                    need_region_update = true;
                    self.trigger_shader_pulse(1.0);
                    tasks.push(self.refresh_floating_surface_blur());
                }
                BusEvent::Core(CoreEvent::DrawerToggled(open)) => {
                    let was_open = self.drawer_open;
                    if self.drawer_open != *open {
                        self.start_drawer_transition(*open);
                    }
                    if !*open {
                        self.clear_focus_on_close();
                        self.context_menu = None;
                        self.trust_modal = None;
                        self.active_drag = None;
                        if self.drawer_progress == 0.0 {
                            self.reset_shader_clock_if_idle();
                        }
                    } else if !was_open {
                        tasks.push(self.request_run_focus());
                    }
                    let (mp_t, mp_act) = self.media_popout.update(
                        MediaPopoutMsg::DashboardOpen(*open),
                        self.tokens.panel_radius,
                    );
                    tasks.push(mp_t.map(Message::MediaPopout));
                    tasks.push(self.handle_media_popout_action(mp_act));
                    self.stickies.set_animate_transitions(self.popouts_animated());
                    let (st_t, st_act) = self.stickies.update(StickiesMsg::DashboardOpen(*open));
                    tasks.push(st_t.map(Message::Stickies));
                    tasks.push(
                        self.handle_sticky_action_inner(
                            st_act,
                            *open && self.should_auto_focus_run(),
                        ),
                    );
                    tasks.push(self.sync_tab_popouts_visibility());
                    self.reset_shader_clock_if_idle();
                    if self.active_shell.is_some() {
                        let is_open = *open;
                        tasks.push(self.run_active_shell_hook(depth + 1, |shell, ctx| {
                            shell.instance.on_open_changed(is_open, ctx)
                        }));
                    }
                    need_region_update = true;
                }
                BusEvent::Core(CoreEvent::PlaySound(name)) => {
                    sounds::play_by_name(name);
                }
                BusEvent::Core(CoreEvent::ReloadRequested) => {
                    reload_requested = true;
                }
                BusEvent::Custom { topic, .. } if topic == "system.section_changed" => {
                    self.start_detail_content_transition();
                }
                _ => {}
            }

            let mut dummy_bus = EventBus::new();
            let mut ctx = ModuleContext {
                events: &mut dummy_bus,
                tokens: &self.tokens,
                search: &self.search_registry,
                monitor: monitor.clone(),
                drawer_open: self.drawer_open,
                shaders_enabled: self.shaders_enabled,
                shader_fps: self.shader_fps,
            };
            for slot in &mut self.tabs {
                if let Some(ref mut inst) = slot.instance {
                    let id = slot.id;
                    tasks.push(inst.on_event(&ev, &mut ctx).map(move |m| Message::TabMod(id, m)));
                }
            }
            for ov in &mut self.overlays {
                let id = ov.id;
                if let BusEvent::Core(CoreEvent::DrawerToggled(open)) = &ev {
                    tasks.push(
                        ov.instance
                            .on_drawer_state(*open, &mut ctx)
                            .map(move |m| Message::OverlayMod(id, m)),
                    );
                }
                tasks.push(
                    ov.instance
                        .on_event(&ev, &mut ctx)
                        .map(move |m| Message::OverlayMod(id, m)),
                );
            }
            if self.active_shell.is_some() {
                tasks.push(
                    self.run_active_shell_hook(depth + 1, |shell, sctx| {
                        shell.instance.on_event(&ev, sctx)
                    }),
                );
            }
        }

        if need_token_sync {
            self.sync_from_config(bump_shader);
        }
        if layout_changed {
            tasks.push(self.reconcile_active_shell());
        } else if need_token_sync && self.active_shell.is_some() {
            tasks.push(
                self.run_active_shell_hook(depth + 1, |shell, ctx| {
                    shell.instance.on_layout_refresh(ctx)
                }),
            );
        }
        if need_region_update {
            tasks.push(self.apply_input_region_task());
        }
        if reload_requested {
            tasks.push(Task::done(Message::ReloadDashboard));
        }

        Task::batch(tasks)
    }

    fn apply_cli_command(&mut self, cmd: CliCommand) -> Task<Message> {
        match cmd {
            CliCommand::Toggle => self.update(Message::ToggleDrawer),
            CliCommand::Open => {
                if !self.drawer_open {
                    self.update(Message::ToggleDrawer)
                } else {
                    let reg = self.apply_input_region_task();
                    let focus = self.request_run_focus();
                    Task::batch([reg, focus])
                }
            }
            CliCommand::Close => self.update(Message::CloseDrawer),
            CliCommand::Tab(id) => {
                let target_tab = self.find_tab_id(&id);
                let was_closed = !self.drawer_open;
                let mut tasks = Vec::new();
                if was_closed {
                    self.armed_power_slot = None;
                    self.close_all_popovers();
                    self.start_drawer_transition(true);
                    self.vim.sync_on_drawer_open(&self.cfg.bindings);
                    self.trigger_shader_pulse(1.0);
                    sounds::play(SoundEvent::DashOpen);
                    tasks.push(self.tray.refresh_on_open(&self.cfg).map(Message::Tray));
                    tasks.push(self.weather.refresh_on_open().map(Message::Weather));
                }
                if let Some(tab) = target_tab {
                    if was_closed {
                        tasks.push(self.select_tab_internal(tab));
                        self.event_bus.publish(CoreEvent::TabChanged(tab.to_string()));
                        self.event_bus.publish(CoreEvent::DrawerToggled(true));
                        tasks.push(self.drain_events());
                        tasks.push(self.apply_input_region_task());
                    } else {
                        tasks.push(self.update(Message::SelectTab(tab)));
                    }
                } else {
                    if was_closed {
                        self.event_bus.publish(CoreEvent::DrawerToggled(true));
                        tasks.push(self.drain_events());
                    }
                    self.status_note = format!("Tab '{}' pending batch port", id);
                    eprintln!("[lily-iced] CLI --tab '{}' is not yet ported (see PARITY_CHECKLIST.md)", id);
                    tasks.push(self.request_run_focus());
                    tasks.push(self.apply_input_region_task());
                }
                Task::batch(tasks)
            }
            CliCommand::Shell(shell) => {
                let next_shell = if shell.eq_ignore_ascii_case("default")
                    || shell.eq_ignore_ascii_case("standard")
                {
                    String::new()
                } else {
                    shell.clone()
                };
                config::update(|c| {
                    c.active_shell = next_shell.clone();
                });
                layout::force_reload();
                self.sync_from_config(false);
                let reconcile_task = self.reconcile_active_shell();
                Task::batch([reconcile_task, self.apply_input_region_task()])
            }
            CliCommand::Theme { key, dash_only } => {
                let all = themes::list_all_themes();
                if let Some(found) = all.into_iter().find(|t| t.key == key) {
                    if dash_only {
                        themes::apply_dash_only(&found);
                    } else {
                        let _ = themes::apply_global(&found);
                    }
                } else {
                    config::update(|c| {
                        c.theme_preset = key.clone();
                    });
                }
                self.event_bus.publish(CoreEvent::ThemeChanged);
                self.sync_from_config(false);
                self.status_note = format!("Theme: {}", key);
                self.drain_events()
            }
            CliCommand::Osd { kind, value } => {
                self.update(Message::Osd(OsdMsg::ResolveCli { kind, value }))
            }
            CliCommand::Notifications => {
                self.update(Message::Notifications(NotifMsg::ToggleCenter))
            }
            CliCommand::Dnd => self.update(Message::Notifications(NotifMsg::ToggleDnd)),
            CliCommand::Switcher { action } => self.update(Message::Switcher(
                SwitcherMsg::Trigger(switcher::SwitcherAction::from_cli(&action)),
            )),
        }
    }

    fn restart_tab(&mut self, tab: &'static str) {
        let search = self.search_registry.clone();
        let mut title = tab.to_string();
        if let Some(slot) = self.tab_slot_mut(tab) {
            if let Some(mut inst) = slot.instance.take() {
                inst.shutdown();
            }
            let inst = (slot.builder)();
            inst.register_search(&search);
            title = inst.meta().title.to_string();
            slot.instance = Some(inst);
            slot.loaded = true;
        }
        self.status_note = format!("Restarted {}", title);
    }

    fn visible_tab_order(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if !self.cfg.layout.sidebar_items.is_empty() {
            let mut active_folder: Option<String> = None;
            let mut folder_collapsed = false;
            for item in &self.cfg.layout.sidebar_items {
                if let Some(raw) = item.strip_prefix("folder:") {
                    let name = raw.trim().to_string();
                    folder_collapsed = self.collapsed_groups.iter().any(|g| g == &name);
                    active_folder = Some(name);
                } else if item == "/folder" {
                    active_folder = None;
                    folder_collapsed = false;
                } else if item == "---" {
                    continue;
                } else if !(active_folder.is_some() && folder_collapsed) {
                    if let Some(slot) = self.tabs.iter().find(|t| t.id == item.as_str()) {
                        out.push(slot.id);
                    }
                }
            }
        }
        if out.is_empty() {
            let misc_collapsed = self.collapsed_groups.iter().any(|g| g == "Misc");
            let sys_collapsed = self.collapsed_groups.iter().any(|g| g == "System");
            for slot in &self.tabs {
                if (!slot.is_system_group && !misc_collapsed)
                    || (slot.is_system_group && !sys_collapsed)
                {
                    out.push(slot.id);
                }
            }
        }
        if out.is_empty() {
            out.extend(self.tabs.iter().map(|t| t.id));
        }
        out
    }

    fn all_tab_order(&self) -> Vec<&'static str> {
        self.tabs.iter().map(|t| t.id).collect()
    }

    fn focus_tab_input(&self, search_first: bool) -> Option<Task<Message>> {
        if self.trust_modal.is_some() {
            return Some(widget_op::focus(WidgetId::new(TRUST_INPUT_ID)));
        }
        if self.weather.popover_open && self.weather.search_mode {
            return Some(widget_op::focus(WidgetId::new(WEATHER_SEARCH_INPUT_ID)));
        }
        let active_id = self.active_tab?;
        self.tab_slot(active_id)
            .and_then(|s| s.instance.as_ref())
            .and_then(|inst| inst.primary_input_id(search_first))
            .map(|id| widget_op::focus(WidgetId::new(id)))
    }

    fn should_auto_focus_run(&self) -> bool {
        self.drawer_open
            && self.active_tab == Some("run")
            && self.trust_modal.is_none()
            && !self.has_any_popover()
            && !(self.cfg.bindings.vim.enabled && self.cfg.bindings.vim.start_in_normal)
    }

    fn sync_run_follow_mouse_override(&mut self) {
        let _ = self.run_follow_mouse.sync_live(self.should_auto_focus_run());
    }

    fn focus_run_input_task(&mut self) -> Task<Message> {
        if !self.should_auto_focus_run() {
            return Task::none();
        }
        let Some(input_id) = self
            .tab_slot("run")
            .and_then(|s| s.instance.as_ref())
            .and_then(|inst| inst.primary_input_id(true))
        else {
            return Task::none();
        };
        if self.cfg.bindings.vim.enabled && !self.cfg.bindings.vim.start_in_normal {
            self.vim.mode = VimMode::Insert;
            self.vim.active_pane = VimPane::MainPanel;
        }
        #[cfg(test)]
        {
            self.run_focus_assert_count += 1;
        }
        widget_op::focus(WidgetId::new(input_id))
    }

    fn is_run_open_transitioning(&self) -> bool {
        (self.drawer_open && (self.drawer_progress - 1.0).abs() > f32::EPSILON)
            || (self.tab_transition_progress - 1.0).abs() > f32::EPSILON
    }

    fn request_run_focus(&mut self) -> Task<Message> {
        if self.should_auto_focus_run() {
            self.run_focus_pending =
                !self.main_window_focused || self.is_run_open_transitioning();
            self.focus_run_input_task()
        } else {
            self.run_focus_pending = false;
            Task::none()
        }
    }

    fn handle_main_window_focused(&mut self) -> Task<Message> {
        self.main_window_focused = true;
        if self.run_focus_pending && self.should_auto_focus_run() {
            if !self.is_run_open_transitioning() {
                self.run_focus_pending = false;
            }
            return self.focus_run_input_task();
        }
        self.run_focus_pending = false;
        Task::none()
    }

    fn handle_run_transition_settled(&mut self) -> Task<Message> {
        if self.run_focus_pending {
            if self.should_auto_focus_run() {
                if self.main_window_focused {
                    self.run_focus_pending = false;
                }
                return self.focus_run_input_task();
            }
            self.run_focus_pending = false;
        }
        Task::none()
    }

    fn handle_main_window_unfocused(&mut self) {
        self.main_window_focused = false;
    }

    fn clear_focus_on_close(&mut self) {
        self.main_window_focused = false;
        self.run_focus_pending = false;
    }

    fn should_route_run_keys(&self, modifiers: keyboard::Modifiers) -> bool {
        self.drawer_open
            && self.active_tab == Some("run")
            && self.trust_modal.is_none()
            && !self.has_any_popover()
            && !modifiers.control()
            && !modifiers.alt()
            && !modifiers.logo()
            && !(self.cfg.bindings.vim.enabled
                && self.vim.mode == VimMode::Normal
                && self.vim.active_pane == VimPane::NavRail)
    }

    fn should_route_clipboard_keys(&self, modifiers: keyboard::Modifiers) -> bool {
        self.drawer_open
            && self.active_tab == Some("clipboard")
            && self.trust_modal.is_none()
            && !self.has_any_popover()
            && !modifiers.control()
            && !modifiers.alt()
            && !modifiers.logo()
            && !(self.cfg.bindings.vim.enabled
                && self.vim.mode == VimMode::Normal
                && self.vim.active_pane == VimPane::NavRail)
    }

    fn dispatch_tab_custom_event(
        &mut self,
        tab_id: &'static str,
        topic: &str,
        payload: &str,
    ) -> Task<Message> {
        let ev = BusEvent::Custom {
            topic: topic.to_string(),
            payload: payload.to_string(),
        };
        let monitor = self.monitor_info();
        let mut tab_task = Task::none();
        if let Some(slot) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            if let Some(ref mut inst) = slot.instance {
                let mut ctx = ModuleContext {
                    events: &mut self.event_bus,
                    tokens: &self.tokens,
                    search: &self.search_registry,
                    monitor,
                    drawer_open: self.drawer_open,
                    shaders_enabled: self.shaders_enabled,
                    shader_fps: self.shader_fps,
                };
                tab_task = inst
                    .on_event(&ev, &mut ctx)
                    .map(move |m| Message::TabMod(tab_id, m));
            }
        }
        let drain_task = self.drain_events();
        Task::batch([tab_task, drain_task])
    }

    fn dispatch_run_custom_event(&mut self, topic: &str, payload: &str) -> Task<Message> {
        self.dispatch_tab_custom_event("run", topic, payload)
    }

    fn slot_always_visible(&self, slot: SlotId) -> bool {
        self.cached_layout
            .blocks
            .get(&slot)
            .is_some_and(|b| b.visible && b.always_visible)
    }

    fn pane_rects_for_vim(&self) -> Vec<(VimPane, ResolvedRect)> {
        let mut panes = Vec::with_capacity(3);
        if let Some(b) = self.cached_layout.blocks.get(&SlotId::TabList) {
            if b.visible {
                panes.push((VimPane::NavRail, b.rect));
            }
        }
        if let Some(b) = self.cached_layout.blocks.get(&SlotId::MainPanel) {
            if b.visible {
                panes.push((VimPane::MainPanel, b.rect));
            }
        }
        if let Some(b) = self.cached_layout.blocks.get(&SlotId::DetailPane) {
            if b.visible && self.detail_open && self.tab_has_detail(self.active_tab) {
                panes.push((VimPane::DetailPane, b.rect));
            }
        }
        panes
    }

    fn execute_vim_action(&mut self, action: VimAction) -> Task<Message> {
        match action {
            VimAction::CloseDrawer => self.update(Message::CloseDrawer),
            VimAction::CloseDetailOrDrawer => {
                if self.detail_open && self.tab_has_detail(self.active_tab) {
                    self.detail_open = false;
                    self.start_detail_slide(false);
                    self.refresh_cached_layout();
                    sounds::play(SoundEvent::PaneClose);
                    if self.vim.active_pane == VimPane::DetailPane {
                        self.vim.active_pane = VimPane::MainPanel;
                    }
                    self.apply_input_region_task()
                } else if self.cfg.bindings.esc_to_close {
                    self.update(Message::CloseDrawer)
                } else {
                    Task::none()
                }
            }
            VimAction::ClosePopover => {
                let closed = self.close_all_popovers();
                let mut tasks = vec![self.drain_events()];
                if closed {
                    let next_detail = self.tab_has_detail(self.active_tab);
                    if next_detail != self.detail_open {
                        self.detail_open = next_detail;
                        self.start_detail_slide(next_detail);
                        self.refresh_cached_layout();
                    }
                    sounds::play(SoundEvent::PaneClose);
                    tasks.push(self.apply_input_region_task());
                }
                Task::batch(tasks)
            }
            VimAction::JumpTabIndex(idx) => {
                let tabs = self.all_tab_order();
                if let Some(&tab) = tabs.get(idx) {
                    self.vim.nav_index = idx;
                    return self.update(Message::SelectTab(tab));
                }
                Task::none()
            }
            VimAction::StepTab(delta) => {
                let tabs = self.all_tab_order();
                if tabs.is_empty() {
                    return Task::none();
                }
                let cur_idx = self
                    .active_tab
                    .and_then(|aid| tabs.iter().position(|&t| t == aid))
                    .unwrap_or(0);
                let len = tabs.len() as isize;
                let next_idx = ((cur_idx as isize + delta) % len + len) as usize % tabs.len();
                self.vim.nav_index = next_idx;
                self.update(Message::SelectTab(tabs[next_idx]))
            }
            VimAction::JumpPane(dir) => {
                let panes = self.pane_rects_for_vim();
                if let Some(next_pane) = vim::resolve_neighbor_pane(self.vim.active_pane, dir, &panes) {
                    self.vim.active_pane = next_pane;
                    sounds::play(SoundEvent::ButtonClick);
                    if next_pane == VimPane::NavRail {
                        let vis = self.visible_tab_order();
                        if let Some(aid) = self.active_tab {
                            if let Some(pos) = vis.iter().position(|&t| t == aid) {
                                self.vim.nav_index = pos;
                            }
                        }
                        return widget_op::focus(iced::widget::Id::new("__lily_unfocus"));
                    }
                    return widget_op::focus_next();
                }
                let is_horiz = self
                    .cached_layout
                    .blocks
                    .get(&SlotId::TabList)
                    .is_some_and(|b| b.orientation == LayoutOrientation::Horizontal);
                if is_horiz {
                    let delta = if dir == PaneDir::Left { -1 } else { 1 };
                    return self.execute_vim_action(VimAction::StepTab(delta));
                }
                Task::none()
            }
            VimAction::MoveDown(step) => {
                if self.context_menu.is_some() {
                    self.vim.menu_index = (self.vim.menu_index + step).min(3);
                    return Task::none();
                }
                if self.vim.active_pane == VimPane::NavRail && !self.has_any_popover() {
                    let vis = self.visible_tab_order();
                    if !vis.is_empty() {
                        self.vim.nav_index = (self.vim.nav_index + step).min(vis.len() - 1);
                    }
                    return Task::none();
                }
                let count = step.min(6);
                Task::batch((0..count).map(|_| widget_op::focus_next::<Message>()))
            }
            VimAction::MoveUp(step) => {
                if self.context_menu.is_some() {
                    self.vim.menu_index = self.vim.menu_index.saturating_sub(step);
                    return Task::none();
                }
                if self.vim.active_pane == VimPane::NavRail && !self.has_any_popover() {
                    self.vim.nav_index = self.vim.nav_index.saturating_sub(step);
                    return Task::none();
                }
                let count = step.min(6);
                Task::batch((0..count).map(|_| widget_op::focus_previous::<Message>()))
            }
            VimAction::MoveLeft => {
                if self.vim.active_pane == VimPane::NavRail {
                    self.execute_vim_action(VimAction::JumpPane(PaneDir::Left))
                } else {
                    widget_op::focus_previous()
                }
            }
            VimAction::MoveRight => {
                if self.vim.active_pane == VimPane::NavRail {
                    self.execute_vim_action(VimAction::JumpPane(PaneDir::Right))
                } else {
                    widget_op::focus_next()
                }
            }
            VimAction::JumpTop => {
                if self.context_menu.is_some() {
                    self.vim.menu_index = 0;
                    return Task::none();
                }
                if self.vim.active_pane == VimPane::NavRail {
                    self.vim.nav_index = 0;
                    return Task::none();
                }
                widget_op::focus_previous()
            }
            VimAction::JumpBottom => {
                if self.context_menu.is_some() {
                    self.vim.menu_index = 3;
                    return Task::none();
                }
                if self.vim.active_pane == VimPane::NavRail {
                    let len = self.visible_tab_order().len();
                    self.vim.nav_index = len.saturating_sub(1);
                    return Task::none();
                }
                widget_op::focus_next()
            }
            VimAction::FocusSearch | VimAction::EnterInsert => {
                let search_first = matches!(action, VimAction::FocusSearch);
                if let Some(focus_task) = self.focus_tab_input(search_first) {
                    self.vim.mode = VimMode::Insert;
                    sounds::play(SoundEvent::VimMode);
                    self.event_bus.publish_custom("vim:mode", "insert");
                    return Task::batch([focus_task, self.drain_events()]);
                }
                Task::none()
            }
            VimAction::ExitInsert => {
                self.vim.mode = VimMode::Normal;
                sounds::play(SoundEvent::VimMode);
                self.event_bus.publish_custom("vim:mode", "normal");
                Task::batch([
                    widget_op::focus(iced::widget::Id::new("__lily_unfocus")),
                    self.drain_events(),
                ])
            }
            VimAction::OpenContextMenu => {
                let vis = self.visible_tab_order();
                let target_tab = if self.vim.active_pane == VimPane::NavRail {
                    vis.get(self.vim.nav_index).copied().or(self.active_tab)
                } else {
                    self.active_tab
                };
                if let Some(tab) = target_tab {
                    self.vim.menu_index = 0;
                    return self.update(Message::OpenTabContextMenu(tab));
                }
                Task::none()
            }
            VimAction::ActivateFocused => {
                if let Some(ref menu) = self.context_menu.clone() {
                    return match self.vim.menu_index {
                        0 => self.update(Message::ContextOpenTab(menu.tab)),
                        1 => self.update(Message::ContextRestartTab(menu.tab)),
                        2 => self.update(Message::ContextKillTab(menu.tab)),
                        _ => self.update(Message::ContextPopoutTab(menu.tab)),
                    };
                }
                if self.vim.active_pane == VimPane::NavRail {
                    let vis = self.visible_tab_order();
                    if let Some(&tab) = vis.get(self.vim.nav_index) {
                        return self.update(Message::SelectTab(tab));
                    }
                }
                Task::none()
            }
            VimAction::ToggleHelp => self.update(Message::ToggleVimHelp),
        }
    }

    fn kill_tab(&mut self, tab: &'static str) {
        let mut title = tab.to_string();
        if let Some(slot) = self.tab_slot_mut(tab) {
            if let Some(mut inst) = slot.instance.take() {
                title = inst.meta().title.to_string();
                inst.shutdown();
            } else {
                title = slot.title.to_string();
            }
            slot.loaded = false;
        }
        self.status_note = format!("Killed {}", title);
    }

    fn start_reload_build(&mut self, repo_dir: PathBuf, modules: Vec<module_loader::ScannedModule>) -> Task<Message> {
        self.reload_in_progress = true;
        self.reload_failed = false;
        self.reload_started_at = Some(Instant::now());
        self.reload_pid.store(0, Ordering::Release);
        self.reload_tracker =
            module_loader::ReloadProgressTracker::new(module_loader::load_cached_step_peaks());
        self.status_note = format!("Building {} module(s)...", modules.len());
        let pid_slot = self.reload_pid.clone();
        crate::chrome::spawn_blocking_task(move || {
            module_loader::sync_and_build_release_with_pid(&repo_dir, &modules, pid_slot)
        })
        .map(Message::ReloadBuildFinished)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::ShellCreated(info) => {
                if !self.main_shell_initialized {
                    self.main_shell_initialized = true;
                    self.main_window_id = Some(info.window);
                    self.windows.insert(
                        info.window,
                        WindowEntry {
                            kind: WindowKind::MainDashboard,
                            size: self.window_size,
                        },
                    );
                    self.refresh_cached_layout();
                    let mut tasks = vec![
                        self.tray.refresh_on_open(&self.cfg).map(Message::Tray),
                        self.weather.refresh_on_open().map(Message::Weather),
                    ];
                    for cmd in dbus::take_startup_commands() {
                        tasks.push(self.apply_cli_command(cmd));
                    }
                    let (mp_t, mp_act) = self.media_popout.update(
                        MediaPopoutMsg::DashboardOpen(self.drawer_open),
                        self.tokens.panel_radius,
                    );
                    tasks.push(mp_t.map(Message::MediaPopout));
                    tasks.push(self.handle_media_popout_action(mp_act));
                    self.stickies.set_animate_transitions(self.popouts_animated());
                    let (st_t, st_act) = self
                        .stickies
                        .update(StickiesMsg::DashboardOpen(self.drawer_open));
                    tasks.push(st_t.map(Message::Stickies));
                    tasks.push(
                        self.handle_sticky_action_inner(
                            st_act,
                            self.drawer_open && self.should_auto_focus_run(),
                        ),
                    );
                    tasks.push(self.sync_tab_popouts_visibility());
                    tasks.push(self.apply_input_region_task());
                    return Task::batch(tasks);
                }
                Task::none()
            }
            Message::IcedEvent(event, id, captured) => match event {
                Event::Window(iced::window::Event::Opened { size, .. })
                | Event::Window(iced::window::Event::Resized(size)) => {
                    let is_opened =
                        matches!(event, Event::Window(iced::window::Event::Opened { .. }));
                    let mut float_ns: Option<String> = None;
                    let mut is_popout = false;
                    if let Some(entry) = self.windows.get_mut(&id) {
                        entry.size = size;
                        match entry.kind {
                            WindowKind::FloatingSurface { ref namespace, .. } => {
                                float_ns = Some(namespace.clone());
                            }
                            WindowKind::StandaloneTabPopout { .. } => {
                                is_popout = true;
                            }
                            WindowKind::MainDashboard => {}
                        }
                    }
                    if Some(id) == self.main_window_id
                        || (self.main_window_id.is_none() && !self.windows.contains_key(&id))
                    {
                        if is_opened || self.main_window_id != Some(id) {
                            self.last_main_keyboard_interactivity = None;
                        }
                        self.main_window_id = Some(id);
                        self.windows.entry(id).or_insert(WindowEntry {
                            kind: WindowKind::MainDashboard,
                            size,
                        });
                        self.window_size = size;
                        self.backdrop.window_size = size;
                        self.overlay.window_size = size;
                        self.refresh_cached_layout();
                        let shell_task = if self.active_shell.is_some() {
                            self.run_active_shell_hook(0, |shell, ctx| {
                                shell.instance.on_monitor_changed(ctx)
                            })
                        } else {
                            Task::none()
                        };
                        let clamp_task = self.reclamp_popouts_to_monitor();
                        return Task::batch([shell_task, clamp_task, self.apply_input_region_task()]);
                    }
                    if is_popout {
                        if self.is_popout_window_hiding(id) {
                            return Task::none();
                        }
                        let option = blur::blur_option_for_rects_with_radius(
                            &[ResolvedRect {
                                x: 0,
                                y: 0,
                                w: size.width.round() as i32,
                                h: size.height.round() as i32,
                            }],
                            self.tokens.panel_radius,
                        );
                        return Task::done(Message::BlurOptionChange { id, option });
                    }
                    if let Some(ns) = float_ns {
                        if ns == notifications::NOTIF_TOAST_NAMESPACE {
                            let (_, input_rects, blur_rects) =
                                self.notifications.toast_surface_regions();
                            let blur_opt = blur::blur_option_for_rects_with_radius(
                                &blur_rects,
                                self.tokens.panel_radius,
                            );
                            return Task::batch([
                                Task::done(Message::BlurOptionChange {
                                    id,
                                    option: blur_opt,
                                }),
                                Task::done(Message::SetInputRegion {
                                    id,
                                    callback: RegionActionCB::new(move |region| {
                                        for r in &input_rects {
                                            let _ = region.add(r.x, r.y, r.w, r.h);
                                        }
                                    }),
                                }),
                            ]);
                        }
                        if ns == media_popout::MEDIA_POPOUT_NAMESPACE {
                            let (_, _, parts) = self
                                .media_popout
                                .layout_geometry(self.tokens.panel_radius);
                            let blur_opt = media_popout::blur_option_for_parts(&parts);
                            let rects: Vec<ResolvedRect> =
                                parts.iter().map(|(r, _)| *r).collect();
                            return Task::batch([
                                Task::done(Message::BlurOptionChange {
                                    id,
                                    option: blur_opt,
                                }),
                                Task::done(Message::SetInputRegion {
                                    id,
                                    callback: RegionActionCB::new(move |region| {
                                        for r in &rects {
                                            let _ = region.add(r.x, r.y, r.w, r.h);
                                        }
                                    }),
                                }),
                            ]);
                        }
                        let radius = if ns == stickies::STICKY_NAMESPACE {
                            self.tokens.card_radius
                        } else {
                            self.tokens.panel_radius
                        };
                        if ns == stickies::STICKY_NAMESPACE && self.is_popout_window_hiding(id) {
                            return Task::none();
                        }
                        let option = blur::blur_option_for_rects_with_radius(
                            &[ResolvedRect {
                                x: 0,
                                y: 0,
                                w: size.width.round() as i32,
                                h: size.height.round() as i32,
                            }],
                            radius,
                        );
                        let mut tasks = vec![Task::done(Message::BlurOptionChange { id, option })];
                        if ns == osd::OSD_NAMESPACE {
                            tasks.push(Task::done(Message::SetInputRegion {
                                id,
                                callback: RegionActionCB::new(|_| {}),
                            }));
                            tasks.push(Task::done(Message::KeyboardInteractivityChange {
                                id,
                                keyboard_interactivity: KeyboardInteractivity::None,
                            }));
                        } else if is_opened && ns == polkit::POLKIT_NAMESPACE {
                            tasks.push(widget_op::focus(WidgetId::new(polkit::POLKIT_INPUT_ID)));
                        }
                        return Task::batch(tasks);
                    }
                    Task::none()
                }
                Event::Window(iced::window::Event::Focused) => {
                    if Some(id) == self.main_window_id {
                        self.handle_main_window_focused()
                    } else {
                        Task::none()
                    }
                }
                Event::Window(iced::window::Event::Unfocused) => {
                    if Some(id) == self.main_window_id {
                        self.handle_main_window_unfocused();
                    }
                    Task::none()
                }
                Event::Window(iced::window::Event::CloseRequested) => {
                    if Some(id) == self.main_window_id {
                        return Task::none();
                    }
                    if self.windows.get(&id).is_some_and(|e| {
                        matches!(e.kind, WindowKind::StandaloneTabPopout { .. })
                    }) {
                        return self.close_tab_popout_explicit(id);
                    }
                    let removed = self.windows.remove(&id);
                    if let Some(entry) = removed {
                        if let WindowKind::FloatingSurface { ref namespace, .. } = entry.kind {
                            if namespace == osd::OSD_NAMESPACE {
                                self.osd.handle_window_closed();
                            } else if namespace == polkit::POLKIT_NAMESPACE {
                                let act = self.polkit.handle_window_closed();
                                return Task::batch([
                                    Task::done(Message::RemoveWindow(id)),
                                    self.handle_polkit_action(act),
                                ]);
                            } else if namespace == switcher::SWITCHER_NAMESPACE {
                                self.switcher.handle_window_closed();
                            } else if namespace == notifications::NOTIF_TOAST_NAMESPACE {
                                self.notifications.handle_toast_window_closed();
                            } else if namespace == notifications::NOTIF_CENTER_NAMESPACE {
                                self.notifications.handle_center_window_closed();
                            } else if namespace == media_popout::MEDIA_POPOUT_NAMESPACE {
                                self.media_popout.handle_window_closed();
                            } else if namespace == stickies::STICKY_NAMESPACE {
                                self.stickies.handle_window_closed(id);
                            }
                        }
                    }
                    self.close_floating_surface(id)
                }
                Event::Keyboard(keyboard::Event::KeyPressed {
                    key,
                    modified_key,
                    modifiers,
                    text,
                    ..
                }) => {
                    if Some(id) != self.main_window_id {
                        let float_ns = self.windows.get(&id).and_then(|e| match &e.kind {
                            WindowKind::FloatingSurface { namespace, .. } => Some(namespace.as_str()),
                            _ => None,
                        });
                        if float_ns == Some(polkit::POLKIT_NAMESPACE) {
                            if matches!(key, keyboard::Key::Named(Named::Escape)) {
                                return self.update(Message::Polkit(PolkitMsg::Cancel));
                            }
                            return Task::none();
                        }
                        if float_ns == Some(switcher::SWITCHER_NAMESPACE) {
                            if let Some((task, act)) = self.switcher.handle_key_pressed(
                                &key,
                                modifiers,
                                text.as_deref(),
                                captured,
                                &self.cfg.switcher,
                            ) {
                                return Task::batch([
                                    task.map(Message::Switcher),
                                    self.handle_switcher_action(act),
                                ]);
                            }
                            return Task::none();
                        }
                        if float_ns == Some(notifications::NOTIF_CENTER_NAMESPACE) {
                            if matches!(key, keyboard::Key::Named(Named::Escape)) {
                                return self.update(Message::Notifications(NotifMsg::CloseCenter));
                            }
                            return Task::none();
                        }
                        if float_ns == Some(media_popout::MEDIA_POPOUT_NAMESPACE) {
                            if matches!(key, keyboard::Key::Named(Named::Escape)) {
                                return self.update(Message::MediaPopout(MediaPopoutMsg::Collapse));
                            }
                            return Task::none();
                        }
                        if float_ns == Some(stickies::STICKY_NAMESPACE)
                            || float_ns == Some(notifications::NOTIF_TOAST_NAMESPACE)
                        {
                            return Task::none();
                        }
                        if matches!(key, keyboard::Key::Named(Named::Escape)) {
                            return self.close_window(id);
                        }
                        return Task::none();
                    }
                    if self.active_shell.is_some() && self.trust_modal.is_none() {
                        if self.should_route_run_keys(modifiers) {
                            match key {
                                keyboard::Key::Named(Named::ArrowUp) => {
                                    return self.dispatch_run_custom_event("run:nav", "up");
                                }
                                keyboard::Key::Named(Named::ArrowDown) => {
                                    return self.dispatch_run_custom_event("run:nav", "down");
                                }
                                keyboard::Key::Named(Named::Enter) if !captured => {
                                    return self.dispatch_run_custom_event("run:submit", "");
                                }
                                keyboard::Key::Named(Named::Escape)
                                    if !self.cfg.bindings.vim.enabled
                                        && !self.cfg.bindings.esc_to_close =>
                                {
                                    return self.dispatch_run_custom_event("run:clear", "");
                                }
                                _ => {}
                            }
                        } else if self.should_route_clipboard_keys(modifiers) {
                            match key {
                                keyboard::Key::Named(Named::ArrowUp) => {
                                    return self.dispatch_tab_custom_event(
                                        "clipboard",
                                        "clipboard:nav",
                                        "up",
                                    );
                                }
                                keyboard::Key::Named(Named::ArrowDown) => {
                                    return self.dispatch_tab_custom_event(
                                        "clipboard",
                                        "clipboard:nav",
                                        "down",
                                    );
                                }
                                keyboard::Key::Named(Named::Enter) if !captured => {
                                    return self.dispatch_tab_custom_event(
                                        "clipboard",
                                        "clipboard:submit",
                                        "",
                                    );
                                }
                                _ => {}
                            }
                        }
                        if matches!(key, keyboard::Key::Named(Named::Escape))
                            && self.drawer_open
                            && self.cfg.bindings.esc_to_close
                            && (!captured || !self.cfg.bindings.vim.enabled)
                        {
                            return self.update(Message::CloseDrawer);
                        }
                        if modifiers.control() || modifiers.alt() {
                            let digit_idx = match &key {
                                keyboard::Key::Character(s) => s
                                    .chars()
                                    .next()
                                    .and_then(|c| c.to_digit(10))
                                    .filter(|&d| (1..=9).contains(&d))
                                    .map(|d| (d - 1) as usize),
                                _ => None,
                            };
                            if let Some(idx) = digit_idx {
                                let tabs = self.all_tab_order();
                                if let Some(&tab) = tabs.get(idx) {
                                    self.vim.nav_index = idx;
                                    return self.update(Message::SelectTab(tab));
                                }
                            }
                        }
                        return Task::none();
                    }
                    if self.should_route_run_keys(modifiers) {
                        match key {
                            keyboard::Key::Named(Named::ArrowUp) => {
                                return self.dispatch_run_custom_event("run:nav", "up");
                            }
                            keyboard::Key::Named(Named::ArrowDown) => {
                                return self.dispatch_run_custom_event("run:nav", "down");
                            }
                            keyboard::Key::Named(Named::Enter) if !captured => {
                                return self.dispatch_run_custom_event("run:submit", "");
                            }
                            keyboard::Key::Named(Named::Escape)
                                if !self.cfg.bindings.vim.enabled
                                    && !self.cfg.bindings.esc_to_close =>
                            {
                                return self.dispatch_run_custom_event("run:clear", "");
                            }
                            _ => {}
                        }
                    } else if self.should_route_clipboard_keys(modifiers) {
                        match key {
                            keyboard::Key::Named(Named::ArrowUp) => {
                                return self.dispatch_tab_custom_event(
                                    "clipboard",
                                    "clipboard:nav",
                                    "up",
                                );
                            }
                            keyboard::Key::Named(Named::ArrowDown) => {
                                return self.dispatch_tab_custom_event(
                                    "clipboard",
                                    "clipboard:nav",
                                    "down",
                                );
                            }
                            keyboard::Key::Named(Named::Enter) if !captured => {
                                return self.dispatch_tab_custom_event(
                                    "clipboard",
                                    "clipboard:submit",
                                    "",
                                );
                            }
                            _ => {}
                        }
                    }
                    if captured
                        && !(matches!(key, keyboard::Key::Named(Named::Escape))
                            || modifiers.control()
                            || modifiers.alt())
                    {
                        return self.update(Message::KeyboardCapturedSync);
                    }
                    let prev_mode = self.vim.mode;
                    let outcome = self.vim.handle_key(
                        &key,
                        &modified_key,
                        modifiers,
                        text.as_deref(),
                        Instant::now(),
                        &self.cfg.bindings,
                        self.drawer_open,
                        self.has_any_popover(),
                        self.detail_open && self.tab_has_detail(self.active_tab),
                    );
                    let mut task = match outcome {
                        VimKeyOutcome::Action(act) => self.execute_vim_action(act),
                        VimKeyOutcome::ChordPending | VimKeyOutcome::Ignored => Task::none(),
                    };
                    if self.vim.mode != prev_mode {
                        task = Task::batch([task]);
                    }
                    task
                }
                Event::Keyboard(keyboard::Event::KeyReleased {
                    key, physical_key, ..
                }) => {
                    if self.switcher.window_id == Some(id) {
                        if let Some((task, act)) = self.switcher.handle_key_released(
                            &key,
                            physical_key,
                            &self.cfg.switcher,
                        ) {
                            return Task::batch([
                                task.map(Message::Switcher),
                                self.handle_switcher_action(act),
                            ]);
                        }
                    }
                    Task::none()
                }
                _ => Task::none(),
            },
            Message::CliCommand(cmd) => self.apply_cli_command(cmd),
            Message::ToggleDrawer => {
                let next = !self.drawer_open;
                self.start_drawer_transition(next);
                self.armed_power_slot = None;
                self.close_all_popovers();
                let mut extra_tasks = Vec::new();
                if !self.drawer_open {
                    self.clear_focus_on_close();
                    if self.drawer_progress == 0.0 {
                        self.reset_shader_clock_if_idle();
                    }
                    sounds::play(SoundEvent::DashClose);
                } else {
                    self.vim.sync_on_drawer_open(&self.cfg.bindings);
                    self.trigger_shader_pulse(1.0);
                    sounds::play(SoundEvent::DashOpen);
                    extra_tasks.push(self.tray.refresh_on_open(&self.cfg).map(Message::Tray));
                    extra_tasks.push(self.weather.refresh_on_open().map(Message::Weather));
                    extra_tasks.push(self.request_run_focus());
                }
                self.event_bus
                    .publish(CoreEvent::DrawerToggled(self.drawer_open));
                let t = self.drain_events();
                extra_tasks.push(t);
                extra_tasks.push(self.apply_input_region_task());
                Task::batch(extra_tasks)
            }
            Message::CloseDrawer => {
                if self.drawer_open {
                    self.start_drawer_transition(false);
                    self.clear_focus_on_close();
                    self.armed_power_slot = None;
                    self.close_all_popovers();
                    if self.drawer_progress == 0.0 {
                        self.reset_shader_clock_if_idle();
                    }
                    sounds::play(SoundEvent::DashClose);
                    self.event_bus.publish(CoreEvent::DrawerToggled(false));
                    let t = self.drain_events();
                    return Task::batch([t, self.apply_input_region_task()]);
                }
                Task::none()
            }
            Message::TriggerHovered(hovered) => {
                if self.trigger_hovered != hovered {
                    self.trigger_hovered = hovered;
                    self.handle_hover_target = if hovered { 1.0 } else { 0.0 };
                    self.handle_anim_last_tick = Some(Instant::now());
                    if !self.drawer_open && hovered {
                        return self.apply_input_region_task();
                    }
                }
                Task::none()
            }
            Message::AnimationTick(now) => {
                let was_run_transitioning = self.is_run_open_transitioning();
                let mut region_settled = false;
                let mut detail_settled = false;

                let step_toward = |val: &mut f32,
                                   target: f32,
                                   last_tick: &mut Option<Instant>,
                                   dur_s: f32|
                 -> bool {
                    if (*val - target).abs() > f32::EPSILON {
                        let dt = last_tick
                            .map(|prev| now.saturating_duration_since(prev).as_secs_f32())
                            .unwrap_or(1.0 / 120.0)
                            .min(0.05);
                        *last_tick = Some(now);
                        let step = dt / dur_s.max(0.016);
                        if target > *val {
                            *val = (*val + step).min(target);
                        } else {
                            *val = (*val - step).max(target);
                        }
                        if (*val - target).abs() <= f32::EPSILON {
                            *val = target;
                            *last_tick = None;
                            return true;
                        }
                    } else {
                        *val = target;
                        *last_tick = None;
                    }
                    false
                };

                let base_dur_ms = self.cfg.layout.anim_duration_ms.max(16) as f32;
                let drawer_dur_s = base_dur_ms / 1000.0;
                if step_toward(
                    &mut self.drawer_progress,
                    self.drawer_anim_target,
                    &mut self.drawer_anim_last_tick,
                    drawer_dur_s,
                ) {
                    region_settled = true;
                }
                if (self.drawer_progress - self.drawer_anim_target).abs() > f32::EPSILON
                    || region_settled
                {
                    self.sync_shader_drawer_progress();
                }

                if step_toward(
                    &mut self.handle_hover_progress,
                    self.handle_hover_target,
                    &mut self.handle_anim_last_tick,
                    0.18,
                ) {
                    region_settled = true;
                }

                let tab_dur_s = (base_dur_ms * 0.35).clamp(90.0, 120.0) / 1000.0;
                step_toward(
                    &mut self.tab_transition_progress,
                    1.0,
                    &mut self.tab_anim_last_tick,
                    tab_dur_s,
                );

                step_toward(
                    &mut self.detail_content_progress,
                    1.0,
                    &mut self.detail_content_last_tick,
                    tab_dur_s,
                );

                let detail_dur_s = (base_dur_ms * 0.85).clamp(140.0, 260.0) / 1000.0;
                if step_toward(
                    &mut self.detail_slide_progress,
                    self.detail_slide_target,
                    &mut self.detail_slide_last_tick,
                    detail_dur_s,
                ) {
                    detail_settled = true;
                    region_settled = true;
                }

                if detail_settled {
                    self.refresh_cached_layout();
                }
                if !self.drawer_open && self.drawer_progress == 0.0 && region_settled {
                    self.reset_shader_clock_if_idle();
                }
                let mut tasks = Vec::new();
                if region_settled {
                    tasks.push(self.apply_input_region_task());
                }
                if was_run_transitioning && !self.is_run_open_transitioning() {
                    tasks.push(self.handle_run_transition_settled());
                }
                let notif_act = self.notifications.tick_animations(now);
                if notif_act != NotifAction::None {
                    tasks.push(self.handle_notif_action(notif_act));
                }
                tasks.push(self.tick_tab_popout_animations(now));
                let sticky_act = self.stickies.tick_animations(now);
                if sticky_act != StickyAction::None {
                    tasks.push(self.handle_sticky_action(sticky_act));
                }
                Task::batch(tasks)
            }
            Message::ToggleDetailPane => {
                self.detail_open = !self.detail_open;
                let slide_open = self.detail_open && self.tab_has_detail(self.active_tab);
                self.start_detail_slide(slide_open);
                self.refresh_cached_layout();
                sounds::play(if self.detail_open {
                    SoundEvent::PaneOpen
                } else {
                    SoundEvent::PaneClose
                });
                self.apply_input_region_task()
            }
            Message::SelectTab(tab) => {
                self.close_all_popovers();
                let select_task = self.select_tab_internal(tab);
                self.trigger_shader_pulse(0.85);
                sounds::play(SoundEvent::TabSwitch);
                self.event_bus
                    .publish(CoreEvent::TabChanged(tab.to_string()));
                let t = self.drain_events();
                Task::batch([select_task, t, self.apply_input_region_task()])
            }
            Message::ToggleGroup(group) => {
                if let Some(pos) = self.collapsed_groups.iter().position(|g| g == &group) {
                    self.collapsed_groups.remove(pos);
                } else {
                    self.collapsed_groups.push(group);
                }
                let saved = self.collapsed_groups.clone();
                config::update(|c| {
                    c.layout.collapsed_folders = saved;
                });
                sounds::play(SoundEvent::ButtonClick);
                Task::none()
            }
            Message::OpenTabContextMenu(tab) => {
                self.close_all_popovers();
                self.run_focus_pending = false;
                self.vim.menu_index = 0;
                self.context_menu = Some(TabContextMenu {
                    tab,
                    pos: shader::cursor_pos(),
                });
                sounds::play(SoundEvent::ButtonClick);
                self.apply_input_region_task()
            }
            Message::CloseTabContextMenu => {
                self.context_menu = None;
                self.apply_input_region_task()
            }
            Message::CloseAllPopovers => {
                let closed = self.close_all_popovers();
                let mut tasks = vec![self.drain_events()];
                if closed {
                    let next_detail = self.tab_has_detail(self.active_tab);
                    if next_detail != self.detail_open {
                        self.detail_open = next_detail;
                        self.start_detail_slide(next_detail);
                        self.refresh_cached_layout();
                    }
                    sounds::play(SoundEvent::PaneClose);
                    tasks.push(self.apply_input_region_task());
                }
                Task::batch(tasks)
            }
            Message::ToggleVimMode => {
                if self.cfg.bindings.vim.enabled {
                    if self.vim.mode == VimMode::Insert {
                        self.execute_vim_action(VimAction::ExitInsert)
                    } else {
                        self.execute_vim_action(VimAction::EnterInsert)
                    }
                } else {
                    Task::none()
                }
            }
            Message::ToggleVimHelp => {
                let next = !self.vim.help_open;
                self.close_all_popovers();
                if next {
                    self.run_focus_pending = false;
                }
                self.vim.help_open = next;
                sounds::play(if next {
                    SoundEvent::PaneOpen
                } else {
                    SoundEvent::PaneClose
                });
                self.apply_input_region_task()
            }
            Message::KeyboardCapturedSync => {
                self.run_focus_pending = false;
                if self.cfg.bindings.vim.enabled && self.vim.mode != VimMode::Insert {
                    self.vim.mode = VimMode::Insert;
                    sounds::play(SoundEvent::VimMode);
                    self.event_bus.publish_custom("vim:mode", "insert");
                    return self.drain_events();
                }
                Task::none()
            }
            Message::Tray(m) => {
                if matches!(m, TrayMsg::HoverWsPreview(..))
                    && (self.context_menu.is_some() || self.vim.help_open)
                {
                    return Task::none();
                }
                let opens_pop = matches!(
                    m,
                    TrayMsg::RequestWsPreview(..) | TrayMsg::OpenTrayItemMenu(..)
                );
                if opens_pop {
                    self.context_menu = None;
                    self.vim.help_open = false;
                    self.run_focus_pending = false;
                }
                let (task, act) = self.tray.update(m, &self.cfg, shader::cursor_pos());
                let mut tasks = vec![task.map(Message::Tray)];
                match act {
                    TrayAction::RegionsChanged => {
                        tasks.push(self.apply_input_region_task());
                    }
                    TrayAction::StatusNote(note) => {
                        self.status_note = note;
                    }
                    TrayAction::DndToggled(_dnd) => {
                        tasks.push(self.update(Message::Notifications(NotifMsg::ToggleDnd)));
                    }
                    TrayAction::ToggleNotifCenter => {
                        tasks.push(self.update(Message::Notifications(NotifMsg::ToggleCenter)));
                    }
                    TrayAction::None => {}
                }
                Task::batch(tasks)
            }
            Message::Weather(m) => {
                let was_open = self.weather.popover_open;
                let mut opened_drawer = false;
                if matches!(m, WeatherMsg::TogglePopover) && !was_open {
                    self.context_menu = None;
                    self.power_menu_open = false;
                    self.tray.close_popovers();
                    self.vim.help_open = false;
                    if !self.drawer_open {
                        self.start_drawer_transition(true);
                        self.trigger_shader_pulse(1.0);
                        self.event_bus.publish(CoreEvent::DrawerToggled(true));
                        opened_drawer = true;
                    }
                }
                let (task, act) = self.weather.update(m, &self.cfg, shader::cursor_pos());
                let mut tasks = vec![task.map(Message::Weather)];
                if opened_drawer {
                    tasks.push(self.drain_events());
                }
                if self.weather.popover_open != was_open {
                    let next_detail = self.tab_has_detail(self.active_tab);
                    if next_detail != self.detail_open {
                        self.detail_open = next_detail;
                        self.start_detail_slide(next_detail);
                        self.refresh_cached_layout();
                    }
                    if self.weather.popover_open {
                        self.run_focus_pending = false;
                        if self.weather.search_mode {
                            self.vim.mode = VimMode::Insert;
                            tasks.push(widget_op::focus(WidgetId::new(WEATHER_SEARCH_INPUT_ID)));
                        }
                    }
                }
                match act {
                    WeatherAction::RegionsChanged => {
                        self.trigger_shader_pulse(0.85);
                        tasks.push(self.apply_input_region_task());
                    }
                    WeatherAction::OpenCalendarTab => {
                        self.weather.popover_open = false;
                        if !self.drawer_open {
                            self.start_drawer_transition(true);
                            self.trigger_shader_pulse(1.0);
                            self.event_bus.publish(CoreEvent::DrawerToggled(true));
                            tasks.push(self.drain_events());
                        }
                        if let Some(cal_tab) = self.find_tab_id("calendar") {
                            tasks.push(self.update(Message::SelectTab(cal_tab)));
                        } else {
                            self.status_note = "Calendar module not installed".to_string();
                            tasks.push(self.apply_input_region_task());
                        }
                    }
                    WeatherAction::FocusSearchInput => {
                        self.vim.mode = VimMode::Insert;
                        tasks.push(widget_op::focus(WidgetId::new(WEATHER_SEARCH_INPUT_ID)));
                    }
                    WeatherAction::StatusNote(note) => {
                        self.status_note = note;
                    }
                    WeatherAction::None => {}
                }
                Task::batch(tasks)
            }
            Message::Session(m) => {
                let (task, note) = self.session.update(m);
                if let Some(n) = note {
                    self.status_note = n;
                }
                task.map(Message::Session)
            }
            Message::Osd(m) => {
                let (task, act) = self.osd.update(m);
                Task::batch([task.map(Message::Osd), self.handle_osd_action(act)])
            }
            Message::Polkit(m) => {
                let (task, act) = self.polkit.update(m);
                Task::batch([task.map(Message::Polkit), self.handle_polkit_action(act)])
            }
            Message::Switcher(m) => {
                let (task, act) = self.switcher.update(m, &self.cfg.switcher);
                let tasks = vec![task.map(Message::Switcher), self.handle_switcher_action(act)];
                self.cfg.switcher = config::get().switcher;
                Task::batch(tasks)
            }
            Message::Notifications(m) => {
                let (task, act) = self.notifications.update(m);
                Task::batch([
                    task.map(Message::Notifications),
                    self.handle_notif_action(act),
                ])
            }
            Message::MediaPopout(m) => {
                let (task, act) = self.media_popout.update(m, self.tokens.panel_radius);
                Task::batch([
                    task.map(Message::MediaPopout),
                    self.handle_media_popout_action(act),
                ])
            }
            Message::Stickies(m) => {
                let is_drag_start = matches!(
                    m,
                    StickiesMsg::MoveStart(..) | StickiesMsg::ResizeStart(..)
                );
                let is_drag_end =
                    matches!(m, StickiesMsg::MoveEnd(_) | StickiesMsg::ResizeEnd(_));
                let should_check_clock =
                    matches!(m, StickiesMsg::TogglePin(_) | StickiesMsg::DeleteSticky(_));
                self.stickies.set_animate_transitions(self.popouts_animated());
                let (task, act) = self.stickies.update(m);
                if is_drag_start && self.stickies.has_active_drag() {
                    self.active_drag = Some(ActivePopoutDrag::Sticky);
                } else if is_drag_end && !self.stickies.has_active_drag() {
                    if matches!(self.active_drag, Some(ActivePopoutDrag::Sticky)) {
                        self.active_drag = None;
                    }
                }
                let action_task = self.handle_sticky_action(act);
                if should_check_clock {
                    self.reset_shader_clock_if_idle();
                }
                Task::batch([task.map(Message::Stickies), action_task])
            }
            Message::ContextOpenTab(tab) => {
                self.context_menu = None;
                self.update(Message::SelectTab(tab))
            }
            Message::ContextRestartTab(tab) => {
                self.context_menu = None;
                self.restart_tab(tab);
                let next_detail = self.tab_has_detail(self.active_tab);
                if next_detail != self.detail_open {
                    self.detail_open = next_detail;
                    self.start_detail_slide(next_detail);
                    self.refresh_cached_layout();
                }
                sounds::play(SoundEvent::ButtonClick);
                self.apply_input_region_task()
            }
            Message::ContextKillTab(tab) => {
                self.context_menu = None;
                self.kill_tab(tab);
                let next_detail = self.tab_has_detail(self.active_tab);
                if next_detail != self.detail_open {
                    self.detail_open = next_detail;
                    self.start_detail_slide(next_detail);
                    self.refresh_cached_layout();
                }
                sounds::play(SoundEvent::DestructiveClick);
                self.apply_input_region_task()
            }
            Message::ContextPopoutTab(tab) => {
                self.context_menu = None;
                sounds::play(SoundEvent::PaneOpen);
                let pop = self.spawn_tab_popout(tab);
                Task::batch([pop, self.apply_input_region_task()])
            }
            Message::ClosePopoutWindow(id) => {
                sounds::play(SoundEvent::PaneClose);
                self.close_window(id)
            }
            Message::ToggleTabPopoutPin(tab_id) => {
                if let Some(rec) = self.tab_popouts.get_mut(&tab_id) {
                    rec.state.toggle_pinned();
                    let entry = rec.state.to_persisted();
                    self.popout_store
                        .save_entry(format!("tab:{}", tab_id), entry);
                }
                sounds::play(SoundEvent::ButtonClick);
                let task = self.sync_tab_popouts_visibility();
                self.reset_shader_clock_if_idle();
                task
            }
            Message::StartTabPopoutDrag(win_id, tab_id, local_pos) => {
                let bounds = self.monitor_bounds();
                if let Some(rec) = self.tab_popouts.get_mut(&tab_id) {
                    if rec.window_id == Some(win_id) {
                        let def_pos = popout::default_centered_pos(
                            bounds.0,
                            bounds.1,
                            rec.width as i32,
                            rec.height as i32,
                        );
                        let cur_pos = rec.state.resolved_pos(
                            def_pos,
                            (rec.width as i32, rec.height as i32),
                            bounds,
                        );
                        rec.state
                            .start_drag(cur_pos, local_pos, popout::hypr_cursor_pos());
                        self.active_drag = Some(ActivePopoutDrag::TabPopout {
                            window_id: win_id,
                            tab_id,
                        });
                    }
                }
                Task::none()
            }
            Message::PopoutDragMove(event_win_id, local_pos) => match self.active_drag {
                Some(ActivePopoutDrag::TabPopout { window_id, tab_id }) => {
                    let bounds = self.monitor_bounds();
                    if let Some(rec) = self.tab_popouts.get_mut(&tab_id) {
                        if let Some((nx, ny)) = rec.state.update_drag(
                            (rec.width as i32, rec.height as i32),
                            bounds,
                            event_win_id == window_id,
                            local_pos,
                            popout::hypr_cursor_pos(),
                        ) {
                            return Task::done(Message::MarginChange {
                                id: window_id,
                                margin: popout::top_left_margin(nx, ny),
                            });
                        }
                    }
                    Task::none()
                }
                Some(ActivePopoutDrag::Sticky) => {
                    let act = self.stickies.handle_global_drag_move(event_win_id, local_pos);
                    self.handle_sticky_action(act)
                }
                None => Task::none(),
            },
            Message::PopoutDragEnd(_event_win_id) => {
                let drag = self.active_drag.take();
                match drag {
                    Some(ActivePopoutDrag::TabPopout { tab_id, .. }) => {
                        if let Some(rec) = self.tab_popouts.get_mut(&tab_id) {
                            rec.state.end_drag();
                            let entry = rec.state.to_persisted();
                            self.popout_store
                                .save_entry(format!("tab:{}", tab_id), entry);
                        }
                        Task::none()
                    }
                    Some(ActivePopoutDrag::Sticky) => {
                        self.stickies.handle_global_drag_end().map(Message::Stickies)
                    }
                    None => Task::none(),
                }
            }
            Message::RunPowerAction(action) => {
                sounds::play(SoundEvent::DestructiveClick);
                config::run_power_action(&action);
                self.status_note = format!("Power: {}", action);
                Task::none()
            }
            Message::PowerSlotPressed(idx, act) => {
                if act == "menu" {
                    let next = !self.power_menu_open;
                    self.close_all_popovers();
                    if next {
                        self.run_focus_pending = false;
                    }
                    self.power_menu_open = next;
                    sounds::play(SoundEvent::ButtonClick);
                    return self.apply_input_region_task();
                }
                let needs_confirm = matches!(act.as_str(), "shutdown" | "reboot" | "logout");
                if needs_confirm {
                    if self.armed_power_slot == Some(idx) {
                        self.armed_power_slot = None;
                        sounds::play(SoundEvent::DestructiveClick);
                        config::run_power_action(&act);
                        self.status_note = format!("Power: {}", act);
                        Task::none()
                    } else {
                        self.armed_power_slot = Some(idx);
                        self.armed_power_gen = self.armed_power_gen.wrapping_add(1);
                        let gen = self.armed_power_gen;
                        sounds::play(SoundEvent::ButtonClick);
                        crate::chrome::spawn_blocking_task(move || {
                            std::thread::sleep(std::time::Duration::from_secs(3));
                            Message::DisarmPower(gen)
                        })
                    }
                } else {
                    self.armed_power_slot = None;
                    sounds::play(SoundEvent::ButtonClick);
                    config::run_power_action(&act);
                    self.status_note = format!("Power: {}", act);
                    Task::none()
                }
            }
            Message::DisarmPower(gen) => {
                if self.armed_power_gen == gen {
                    self.armed_power_slot = None;
                }
                Task::none()
            }
            Message::TogglePowerMenu => {
                let next = !self.power_menu_open;
                self.close_all_popovers();
                if next {
                    self.run_focus_pending = false;
                }
                self.power_menu_open = next;
                self.apply_input_region_task()
            }
            Message::ExecutePowerMenuAction(act) => {
                self.power_menu_open = false;
                sounds::play(SoundEvent::DestructiveClick);
                config::run_power_action(&act);
                self.status_note = format!("Power: {}", act);
                self.apply_input_region_task()
            }
            Message::ReloadDashboard => {
                if self.reload_in_progress {
                    return Task::none();
                }
                let _ = config::reload_from_disk();
                layout::force_reload();
                sounds::reload_active_pack();
                self.blur_path = blur::apply_surface_blur("lily-iced-dashboard");
                self.sync_from_config(true);
                let float_blur = self.refresh_floating_surface_blur();
                self.trigger_shader_pulse(1.0);
                sounds::play(SoundEvent::ButtonClick);

                if let Some(repo_dir) = module_loader::resolve_spike_repo_dir(&self.cfg) {
                    let scan = module_loader::scan_modules(&repo_dir);
                    if !scan.untrusted.is_empty() {
                        self.start_drawer_transition(true);
                        self.close_all_popovers();
                        self.run_focus_pending = false;
                        self.trust_modal = Some(TrustModalState {
                            repo_dir,
                            scan,
                            input: String::new(),
                            error: None,
                        });
                        self.vim.mode = VimMode::Insert;
                        self.status_note = "Trust verification required".to_string();
                        return Task::batch([
                            float_blur,
                            self.apply_input_region_task(),
                            widget_op::focus(WidgetId::new(TRUST_INPUT_ID)),
                        ]);
                    }
                    let build_task = self.start_reload_build(repo_dir, scan.modules);
                    self.event_bus.publish(CoreEvent::LayoutChanged);
                    self.event_bus.publish(CoreEvent::StyleReloaded);
                    self.event_bus.publish(CoreEvent::ThemeChanged);
                    let t = self.drain_events();
                    return Task::batch([build_task, t, float_blur, self.apply_input_region_task()]);
                }

                self.status_note = "Reloaded config & styles".to_string();
                let shell_task = self.reconcile_active_shell();
                self.event_bus.publish(CoreEvent::LayoutChanged);
                self.event_bus.publish(CoreEvent::StyleReloaded);
                self.event_bus.publish(CoreEvent::ThemeChanged);
                let t = self.drain_events();
                Task::batch([shell_task, t, float_blur, self.apply_input_region_task()])
            }
            Message::TrustInputChanged(val) => {
                if let Some(ref mut modal) = self.trust_modal {
                    modal.input = val;
                    modal.error = None;
                }
                Task::none()
            }
            Message::TrustConfirmSubmit => {
                let Some(modal) = self.trust_modal.as_mut() else {
                    return Task::none();
                };
                let entered = modal.input.trim();
                let trust_all = entered == module_loader::CONFIRM_PHRASE_PERMANENT;
                if entered != module_loader::CONFIRM_PHRASE && !trust_all {
                    modal.error = Some(format!(
                        "Type exactly: {}",
                        module_loader::CONFIRM_PHRASE
                    ));
                    sounds::play(SoundEvent::DestructiveClick);
                    return widget_op::focus(WidgetId::new(TRUST_INPUT_ID));
                }
                if trust_all {
                    module_loader::trust_all_permanently();
                } else {
                    module_loader::trust_modules(&modal.scan.untrusted);
                }
                let modal = self.trust_modal.take().unwrap();
                self.vim.sync_on_drawer_open(&self.cfg.bindings);
                sounds::play(SoundEvent::ButtonClick);
                let build_task = self.start_reload_build(modal.repo_dir, modal.scan.modules);
                Task::batch([build_task, self.apply_input_region_task()])
            }
            Message::TrustCancel => {
                self.trust_modal = None;
                self.vim.sync_on_drawer_open(&self.cfg.bindings);
                self.status_note = "Reload cancelled (untrusted modules)".to_string();
                sounds::play(SoundEvent::PaneClose);
                self.apply_input_region_task()
            }
            Message::ReloadProgressTick => {
                if !self.reload_in_progress {
                    return Task::none();
                }
                let pid = self.reload_pid.load(Ordering::Acquire);
                if pid > 0 {
                    crate::chrome::spawn_blocking_task(move || {
                        module_loader::collect_build_telemetry(pid)
                    })
                    .map(Message::ReloadTelemetrySampled)
                } else {
                    let elapsed = self
                        .reload_started_at
                        .map(|t| t.elapsed().as_secs_f32())
                        .unwrap_or(0.0);
                    self.reload_tracker
                        .sample(&module_loader::BuildTelemetrySample::default(), elapsed);
                    Task::none()
                }
            }
            Message::ReloadTelemetrySampled(sample) => {
                if self.reload_in_progress {
                    let elapsed = self
                        .reload_started_at
                        .map(|t| t.elapsed().as_secs_f32())
                        .unwrap_or(0.0);
                    self.reload_tracker.sample(&sample, elapsed);
                }
                Task::none()
            }
            Message::ReloadBuildFinished(res) => {
                self.reload_in_progress = false;
                self.reload_pid.store(0, Ordering::Release);
                self.reload_started_at = None;
                match res {
                    Ok(bin_path) => {
                        self.reload_failed = false;
                        let updated_peaks = self.reload_tracker.mark_finished();
                        module_loader::save_cached_step_peaks(&updated_peaks);
                        self.shutdown_all_modules();
                        dbus::release_instance();
                        std::thread::sleep(std::time::Duration::from_millis(30));
                        if let Err(err) = module_loader::exec_replace_process(&bin_path, &["--open"])
                        {
                            self.status_note = format!("Reload exec error: {}", err);
                        }
                        Task::none()
                    }
                    Err(err) => {
                        self.reload_failed = true;
                        self.reload_tracker.mark_failed();
                        self.status_note = err;
                        sounds::play(SoundEvent::DestructiveClick);
                        Task::none()
                    }
                }
            }
            Message::StyleFileChanged(StyleWatchEvent::Changed(path)) => {
                let name = path
                    .file_name()
                    .map(|f| f.to_string_lossy().to_string())
                    .unwrap_or_else(|| "style".to_string());
                layout::force_reload();
                sounds::reload_active_pack();
                self.sync_from_config(true);
                self.event_bus.publish_custom("style:watched", name);
                self.event_bus.publish(CoreEvent::LayoutChanged);
                self.event_bus.publish(CoreEvent::StyleReloaded);
                self.event_bus.publish(CoreEvent::ThemeChanged);
                self.drain_events()
            }
            Message::TabMod(tab_id, m) => {
                let prev_has_detail = self.tab_has_detail(self.active_tab);
                let monitor = self.monitor_info();
                let mut task = Task::none();
                if let Some(slot) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    if let Some(ref mut inst) = slot.instance {
                        let mut ctx = ModuleContext {
                            events: &mut self.event_bus,
                            tokens: &self.tokens,
                            search: &self.search_registry,
                            monitor,
                            drawer_open: self.drawer_open,
                            shaders_enabled: self.shaders_enabled,
                            shader_fps: self.shader_fps,
                        };
                        task = inst.update(m, &mut ctx).map(move |msg| Message::TabMod(tab_id, msg));
                    }
                }
                let next_has_detail = self.tab_has_detail(self.active_tab);
                let mut batch = vec![task, self.drain_events()];
                if next_has_detail != prev_has_detail {
                    self.detail_open = next_has_detail;
                    self.start_detail_slide(next_has_detail);
                    self.refresh_cached_layout();
                    batch.push(self.apply_input_region_task());
                }
                Task::batch(batch)
            }
            Message::OverlayMod(ov_id, m) => {
                let monitor = self.monitor_info();
                let mut task = Task::none();
                if let Some(ov) = self.overlays.iter_mut().find(|o| o.id == ov_id) {
                    let mut ctx = ModuleContext {
                        events: &mut self.event_bus,
                        tokens: &self.tokens,
                        search: &self.search_registry,
                        monitor,
                        drawer_open: self.drawer_open,
                        shaders_enabled: self.shaders_enabled,
                        shader_fps: self.shader_fps,
                    };
                    task = ov
                        .instance
                        .update(m, &mut ctx)
                        .map(move |msg| Message::OverlayMod(ov_id, msg));
                }
                Task::batch([task, self.drain_events()])
            }
            Message::ShellMod(shell_id, m) => {
                let task = if self
                    .active_shell
                    .as_ref()
                    .is_some_and(|s| s.id == shell_id)
                {
                    self.run_active_shell_hook(0, |shell, ctx| shell.instance.update(m, ctx))
                } else {
                    Task::none()
                };
                Task::batch([task, self.drain_events()])
            }
            Message::LaunchCapture { monitor } => {
                let tools = self.cfg.tools.clone();
                let cmd = match tools.screenshot_tool.as_str() {
                    "lumine-capture" => {
                        if monitor {
                            "lumine-capture -m".to_string()
                        } else {
                            "lumine-capture".to_string()
                        }
                    }
                    "hyprshot" => {
                        if monitor {
                            "hyprshot -m output --clipboard-only".to_string()
                        } else {
                            "hyprshot -m region --clipboard-only".to_string()
                        }
                    }
                    "grimblast" => {
                        if monitor {
                            "grimblast copy output".to_string()
                        } else {
                            "grimblast copy area".to_string()
                        }
                    }
                    "grim-slurp" => {
                        if monitor {
                            "grim - | wl-copy".to_string()
                        } else {
                            "grim -g \"$(slurp)\" - | wl-copy".to_string()
                        }
                    }
                    _ => {
                        if monitor {
                            tools.screenshot_monitor_cmd
                        } else {
                            tools.screenshot_region_cmd
                        }
                    }
                };
                if !cmd.trim().is_empty() {
                    std::thread::spawn(move || {
                        let _ = std::process::Command::new("sh")
                            .args(["-c", &cmd])
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .spawn();
                    });
                }
                self.update(Message::CloseDrawer)
            }
            Message::LaunchColorPicker => {
                let tools = self.cfg.tools.clone();
                std::thread::spawn(move || {
                    match tools.color_picker_tool.as_str() {
                        "hyprpicker" => {
                            let _ = std::process::Command::new("hyprpicker")
                                .args(["-a", "-f", "hex"])
                                .status();
                        }
                        "custom" if !tools.color_picker_cmd.trim().is_empty() => {
                            let _ = std::process::Command::new("sh")
                                .args(["-c", &tools.color_picker_cmd])
                                .status();
                        }
                        _ => {
                            let _ = std::process::Command::new("sh")
                                .args(["-c", "grim -g \"$(slurp -p)\" -t ppm - | tail -c 3 | od -An -tx1 | awk '{printf \"#%s%s%s\", $1, $2, $3}' | wl-copy"])
                                .status();
                        }
                    }
                });
                self.update(Message::CloseDrawer)
            }
            Message::SecondarySurfacePressed(id) => self.promote_deferred_popout_keyboard(id),
            Message::ShaderClickPulse(win_id) => {
                let allow = if self.main_window_id == Some(win_id) {
                    self.main_shaders_active()
                } else {
                    self.popout_shaders_active() && self.is_shaded_secondary_window(win_id)
                };
                if allow {
                    self.trigger_shader_pulse(1.0);
                }
                Task::none()
            }
            Message::QuitApp => {
                self.shutdown_all_modules();
                iced::exit()
            }
            _ => Task::none(),
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        // ZERO-IDLE RULE: No shader timer subscription; when drawer is open and shaders are
        // enabled, `BackdropShader::update` schedules lightweight `RedrawRequested` frames at
        // the configured FPS cap without rebuilding `view()`. When closed or off, no shader
        // widgets are mounted and shader redraw cadence is strictly 0 Hz (`Subscription::none()`).
        let ws_always = self.slot_always_visible(SlotId::Workspaces);
        let tray_always = self.slot_always_visible(SlotId::Tray)
            || self.slot_always_visible(SlotId::TabList);
        let weather_always = self.slot_always_visible(SlotId::Weather)
            || self.slot_always_visible(SlotId::TabList);

        let mut subs = vec![
            iced::event::listen_with(|event, status, id| match event {
                Event::Window(iced::window::Event::Opened { .. })
                | Event::Window(iced::window::Event::Resized(_))
                | Event::Window(iced::window::Event::Focused)
                | Event::Window(iced::window::Event::Unfocused)
                | Event::Window(iced::window::Event::CloseRequested) => {
                    Some(Message::IcedEvent(event, id, false))
                }
                Event::Mouse(mouse::Event::CursorMoved { position }) => {
                    shader::set_cursor_pos(position);
                    None
                }
                Event::Keyboard(keyboard::Event::KeyPressed {
                    ref key,
                    modifiers,
                    ..
                }) => {
                    if status == iced::event::Status::Ignored {
                        Some(Message::IcedEvent(event, id, false))
                    } else {
                        let intercept = matches!(
                            key,
                            keyboard::Key::Named(
                                Named::Escape | Named::Tab | Named::ArrowUp | Named::ArrowDown
                            )
                        ) || modifiers.control()
                            || modifiers.alt();
                        if intercept {
                            Some(Message::IcedEvent(event, id, true))
                        } else {
                            Some(Message::KeyboardCapturedSync)
                        }
                    }
                }
                Event::Keyboard(keyboard::Event::KeyReleased {
                    ref key,
                    physical_key,
                    ..
                }) => {
                    let is_alt = matches!(
                        key,
                        keyboard::Key::Named(Named::Alt | Named::AltGraph | Named::Meta)
                    ) || matches!(
                        physical_key,
                        keyboard::key::Physical::Code(
                            keyboard::key::Code::AltLeft | keyboard::key::Code::AltRight
                        )
                    );
                    is_alt.then_some(Message::IcedEvent(event, id, false))
                }
                _ => None,
            }),
            dbus::listen_cli_commands().map(Message::CliCommand),
            watch_style_packages().map(Message::StyleFileChanged),
            self.tray
                .subscription(self.drawer_open, ws_always, tray_always, &self.cfg)
                .map(Message::Tray),
            self.weather
                .subscription(self.drawer_open, weather_always)
                .map(Message::Weather),
            self.session.subscription().map(Message::Session),
            polkit::subscription().map(Message::Polkit),
            notifications::subscription().map(Message::Notifications),
            media_popout::subscription().map(Message::MediaPopout),
        ];

        for slot in &self.tabs {
            if let Some(ref inst) = slot.instance {
                let active_visible =
                    self.drawer_open || self.is_tab_popout_visible(slot.id);
                subs.push(
                    inst.subscription(active_visible)
                        .with(slot.id)
                        .map(map_tab_sub),
                );
            }
        }
        for ov in &self.overlays {
            subs.push(ov.instance.subscription().with(ov.id).map(map_overlay_sub));
        }
        let any_shaders_active = self.main_shaders_active()
            || (self.popout_shaders_active() && self.has_any_shaded_secondary_window());
        if any_shaders_active {
            subs.push(iced::event::listen_with(listen_shader_click));
        }
        if self.has_active_popout_drag() {
            subs.push(iced::event::listen_with(listen_popout_drag_events));
        }
        if !self.deferred_popout_keyboard_ids.is_empty() {
            subs.push(iced::event::listen_with(listen_deferred_popout_press));
        }
        if let Some(ref shell) = self.active_shell {
            subs.push(
                shell
                    .instance
                    .subscription(self.drawer_open)
                    .with(shell.id)
                    .map(map_shell_sub),
            );
        }

        if self.reload_in_progress {
            subs.push(
                iced::time::every(std::time::Duration::from_millis(250))
                    .map(|_| Message::ReloadProgressTick),
            );
        }

        if self.is_animating() {
            subs.push(iced::window::frames().map(Message::AnimationTick));
        }

        Subscription::batch(subs)
    }

    fn view(&self, id: Id) -> Element<'_, Message> {
        if let Some(entry) = self.windows.get(&id) {
            match &entry.kind {
                WindowKind::MainDashboard => return self.view_main_dashboard(),
                WindowKind::StandaloneTabPopout { tab_id, title } => {
                    return self.view_tab_popout(id, tab_id, title, entry.size);
                }
                WindowKind::FloatingSurface {
                    surface, namespace, ..
                } => {
                    let shaders_active = self.popout_shaders_active();
                    let (bd_float, ov_float) = self.floating_shaders();
                    let (bd_ref, ov_ref) = if shaders_active {
                        (Some(&bd_float), Some(&ov_float))
                    } else {
                        (None, None)
                    };
                    match namespace.as_str() {
                        osd::OSD_NAMESPACE => {
                            let style = self.panel_style_for_classes(
                                &["layout-block", "floating-surface", "osd-card", "lily-osd-card"],
                                None,
                                shaders_active,
                            );
                            return self.wrap_floating_with_shaders(
                                self.osd.view_card(&self.tokens).map(Message::Osd),
                                style,
                                [12, 16],
                                true,
                                entry.size.width.max(240.0),
                                entry.size.height.max(48.0),
                                9,
                                shaders_active,
                                bd_ref,
                                ov_ref,
                            );
                        }
                        polkit::POLKIT_NAMESPACE => {
                            let style = self.panel_style_for_classes(
                                &["layout-block", "floating-surface", "polkit-card"],
                                None,
                                shaders_active,
                            );
                            return self.wrap_floating_with_shaders(
                                self.polkit
                                    .view_card(&self.tokens, shaders_active, bd_ref, ov_ref)
                                    .map(Message::Polkit),
                                style,
                                [18, 20],
                                false,
                                entry.size.width.max(360.0),
                                entry.size.height.max(240.0),
                                10,
                                shaders_active,
                                bd_ref,
                                ov_ref,
                            );
                        }
                        switcher::SWITCHER_NAMESPACE => {
                            let style = self.panel_style_for_classes(
                                &["layout-block", "floating-surface", "switcher-card"],
                                None,
                                shaders_active,
                            );
                            return self.wrap_floating_with_shaders(
                                self.switcher
                                    .view_card(&self.tokens, &self.cfg.switcher)
                                    .map(Message::Switcher),
                                style,
                                [14, 16],
                                false,
                                entry.size.width.max(480.0),
                                entry.size.height.max(180.0),
                                12,
                                shaders_active,
                                bd_ref,
                                ov_ref,
                            );
                        }
                        notifications::NOTIF_TOAST_NAMESPACE => {
                            return self
                                .notifications
                                .view_toasts(&self.tokens, shaders_active, bd_ref, ov_ref)
                                .map(Message::Notifications);
                        }
                        notifications::NOTIF_CENTER_NAMESPACE => {
                            let style = self.panel_style_for_classes(
                                &["layout-block", "floating-surface", "notif-center-card"],
                                None,
                                shaders_active,
                            );
                            return self.wrap_floating_with_shaders(
                                self.notifications
                                    .view_center(&self.tokens, &self.cfg)
                                    .map(Message::Notifications),
                                style,
                                14,
                                false,
                                entry.size.width.max(notifications::CENTER_WIDTH as f32),
                                entry.size.height.max(176.0),
                                13,
                                shaders_active,
                                bd_ref,
                                ov_ref,
                            );
                        }
                        media_popout::MEDIA_POPOUT_NAMESPACE => {
                            return self
                                .media_popout
                                .view(&self.tokens, shaders_active, bd_ref, ov_ref)
                                .map(Message::MediaPopout);
                        }
                        stickies::STICKY_NAMESPACE => {
                            if let Some(note_id) = self.stickies.note_id_for_window(id) {
                                return self
                                    .stickies
                                    .view_note(
                                        note_id,
                                        &self.tokens,
                                        entry.size,
                                        shaders_active,
                                        bd_ref,
                                        ov_ref,
                                    )
                                    .map(Message::Stickies);
                            }
                            return Space::new().width(Length::Fill).height(Length::Fill).into();
                        }
                        _ => {
                            let body = column![
                                section_header(&self.tokens, surface),
                                subnote(&self.tokens, "Floating surface shell ready"),
                            ]
                            .spacing(8);
                            let style = self.panel_style_for_classes(
                                &["dash-box", "layout-block"],
                                None,
                                shaders_active,
                            );
                            return self.wrap_floating_with_shaders(
                                body.into(),
                                style,
                                16,
                                false,
                                entry.size.width,
                                entry.size.height,
                                64,
                                shaders_active,
                                bd_ref,
                                ov_ref,
                            );
                        }
                    }
                }
            }
        }
        self.view_main_dashboard()
    }
}

fn listen_shader_click(
    event: Event,
    _status: iced::event::Status,
    id: Id,
) -> Option<Message> {
    match event {
        Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
            Some(Message::ShaderClickPulse(id))
        }
        _ => None,
    }
}

fn listen_popout_drag_events(
    event: Event,
    _status: iced::event::Status,
    id: Id,
) -> Option<Message> {
    match event {
        Event::Mouse(mouse::Event::CursorMoved { position }) => {
            Some(Message::PopoutDragMove(id, position))
        }
        Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
            Some(Message::PopoutDragEnd(id))
        }
        _ => None,
    }
}

fn listen_deferred_popout_press(
    event: Event,
    _status: iced::event::Status,
    id: Id,
) -> Option<Message> {
    match event {
        Event::Mouse(mouse::Event::ButtonPressed(_)) => {
            Some(Message::SecondarySurfacePressed(id))
        }
        _ => None,
    }
}

fn map_tab_sub((id, msg): (&'static str, ErasedMsg)) -> Message {
    Message::TabMod(id, msg)
}

fn map_overlay_sub((id, msg): (&'static str, ErasedMsg)) -> Message {
    Message::OverlayMod(id, msg)
}

fn map_shell_sub((id, msg): (&'static str, ErasedMsg)) -> Message {
    Message::ShellMod(id, msg)
}

impl LilyIcedApp {
    fn view_tab_body(&self, tab_id: Option<&'static str>) -> Element<'_, Message> {
        if self.weather.popover_open {
            return PopupEntrance::new(
                7,
                self.weather.view_panel(&self.tokens).map(Message::Weather),
            )
            .into();
        }
        let Some(id) = tab_id else {
            return container(
                column![
                    section_header(&self.tokens, "NO MODULES LOADED"),
                    subnote(
                        &self.tokens,
                        "Drop .rs modules into lily-iced-spike/modules/ and press Reload Dashboard."
                    ),
                    primary_btn(
                        &self.tokens,
                        if self.reload_in_progress {
                            self.reload_tracker.format_label()
                        } else {
                            "󰑓 Reload Dashboard".to_string()
                        },
                        Message::ReloadDashboard,
                    ),
                ]
                .spacing(10)
                .align_x(Alignment::Center),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .into();
        };

        let Some(slot) = self.tab_slot(id) else {
            return container(subnote(&self.tokens, "Tab unavailable"))
                .width(Length::Fill)
                .height(Length::Fill)
                .into();
        };

        if !slot.loaded || slot.instance.is_none() {
            let meta = slot.meta();
            return container(
                column![
                    section_header(&self.tokens, meta.title),
                    subnote(&self.tokens, "Tab process killed / idle in memory."),
                    primary_btn(&self.tokens, "Restart Tab", Message::ContextRestartTab(slot.id)),
                ]
                .spacing(10)
                .align_x(Alignment::Center),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .into();
        }

        let inst = slot.instance.as_ref().unwrap();
        inst.view(&self.tokens)
            .map(move |m| Message::TabMod(id, m))
    }

    fn view_tab_detail(&self, tab_id: Option<&'static str>) -> Option<Element<'_, Message>> {
        if self.weather.popover_open {
            return None;
        }
        let id = tab_id?;
        let slot = self.tab_slot(id)?;
        if !slot.loaded {
            return None;
        }
        slot.instance
            .as_ref()?
            .view_detail(&self.tokens)
            .map(|el| el.map(move |m| Message::TabMod(id, m)))
    }

    fn view_tab_popout<'a>(
        &'a self,
        id: Id,
        tab_id: &'static str,
        title: &'a str,
        size: Size,
    ) -> Element<'a, Message> {
        let rec = self.tab_popouts.get(&tab_id);
        let pinned = rec.is_some_and(|r| r.state.visibility.pinned);
        let is_dragging = rec.is_some_and(|r| r.state.is_dragging());
        let opacity = rec.map_or(1.0, |r| r.fade.opacity());
        let offset_y = rec.map_or(0.0, |r| r.fade.offset_y());
        let interactive = rec.is_none_or(|r| !r.fade.is_hiding());

        let drag_title = popout::popout_drag_handle(
            row![
                text(title)
                    .font(self.tokens.ui_font_bold())
                    .size(self.tokens.fs(16.0))
                    .color(scale_color_alpha(self.tokens.accent2(1.0), opacity)),
                Space::new().width(Length::Fill),
            ]
            .align_y(Alignment::Center)
            .width(Length::Fill),
            is_dragging,
            move |pos| Message::StartTabPopoutDrag(id, tab_id, pos),
        );

        let header = row![
            drag_title,
            popout::popout_pin_btn(&self.tokens, pinned, Message::ToggleTabPopoutPin(tab_id))
                .key(tab_id),
            plan_close_btn(
                &self.tokens,
                text("×").size(self.tokens.fs(13.0)),
                Message::ClosePopoutWindow(id),
            ),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let inner = if let Some(inst) = self.tab_slot(tab_id).and_then(|s| s.instance.as_ref()) {
            inst.view_standalone(&self.tokens)
                .map(move |m| Message::TabMod(tab_id, m))
        } else {
            subnote(&self.tokens, "Tab is unloaded.")
        };

        let body = column![header, inner].spacing(10).height(Length::Fill);
        let shaders_active = self.popout_shaders_active();
        let mut style = self.panel_style_for_classes(
            &["dash-box", "layout-block"],
            None,
            shaders_active,
        );
        style.outer_shadows = vec![self.tokens.floating_elevation_shadow()];
        if style.inset_shadows.is_empty() {
            style.inset_shadows.push(self.tokens.floating_top_highlight());
        }
        let (bd_float, ov_float) = if shaders_active {
            (
                self.backdrop.with_drawer_progress(opacity),
                self.overlay.with_drawer_progress(opacity),
            )
        } else {
            self.floating_shaders()
        };
        let (bd_ref, ov_ref) = if shaders_active {
            (Some(&bd_float), Some(&ov_float))
        } else {
            (None, None)
        };
        let pop_slot = 16
            + self
                .tabs
                .iter()
                .position(|t| t.id == tab_id)
                .map(|i| i % 4)
                .unwrap_or(0);
        let card_el = self.wrap_floating_with_shaders(
            body.into(),
            style,
            16,
            false,
            size.width.max(320.0),
            size.height.max(320.0),
            pop_slot,
            shaders_active,
            bd_ref,
            ov_ref,
        );
        popout::popout_fade_frame(opacity, offset_y, interactive, card_el)
    }

    fn main_shaders_active(&self) -> bool {
        self.shaders_enabled
            && (self.drawer_open || self.drawer_progress > 0.0005)
            && self.tokens.active_shader_key.is_some()
    }

    fn popout_shaders_active(&self) -> bool {
        self.shaders_enabled && self.tokens.active_shader_key.is_some()
    }

    fn floating_shaders(&self) -> (BackdropShader, OverlayShader) {
        (
            self.backdrop.with_drawer_progress(1.0),
            self.overlay.with_drawer_progress(1.0),
        )
    }

    fn is_shaded_secondary_window(&self, win_id: Id) -> bool {
        let Some(entry) = self.windows.get(&win_id) else {
            return false;
        };
        match &entry.kind {
            WindowKind::MainDashboard => false,
            WindowKind::StandaloneTabPopout { .. } => true,
            WindowKind::FloatingSurface { namespace, .. } => match namespace.as_str() {
                media_popout::MEDIA_POPOUT_NAMESPACE => self.media_popout.is_revealed(),
                notifications::NOTIF_TOAST_NAMESPACE => self.notifications.has_live_toasts(),
                _ => true,
            },
        }
    }

    fn has_any_shaded_secondary_window(&self) -> bool {
        self.windows
            .keys()
            .copied()
            .any(|id| self.is_shaded_secondary_window(id))
    }

    #[allow(clippy::too_many_arguments)]
    fn wrap_floating_with_shaders<'a>(
        &'a self,
        content: Element<'a, Message>,
        style: FrameStyle,
        padding: impl Into<Padding>,
        center_y: bool,
        width: f32,
        height: f32,
        slot: usize,
        shaders_active: bool,
        backdrop: Option<&BackdropShader>,
        overlay: Option<&OverlayShader>,
    ) -> Element<'a, Message> {
        wrap_element_with_style_shaders(
            content,
            style,
            padding,
            center_y,
            width,
            height,
            slot,
            shaders_active,
            &self.tokens,
            backdrop,
            overlay,
        )
    }

    fn panel_style_for_classes(
        &self,
        base_classes: &[&str],
        extra_class: Option<&str>,
        shaders_active: bool,
    ) -> FrameStyle {
        let clean_extra = extra_class
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_start_matches('.'));
        if let Some(ex) = clean_extra {
            let mut classes = Vec::with_capacity(base_classes.len() + 1);
            classes.extend_from_slice(base_classes);
            classes.push(ex);
            self.tokens.panel_frame_style(&classes, shaders_active)
        } else {
            self.tokens.panel_frame_style(base_classes, shaders_active)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn wrap_island_with_shaders<'a>(
        &'a self,
        content: Element<'a, Message>,
        style: FrameStyle,
        padding: impl Into<Padding>,
        center_y: bool,
        width: f32,
        height: f32,
        slot: usize,
        shaders_active: bool,
    ) -> Element<'a, Message> {
        wrap_element_with_style_shaders(
            content,
            style,
            padding,
            center_y,
            width,
            height,
            slot,
            shaders_active,
            &self.tokens,
            Some(&self.backdrop),
            Some(&self.overlay),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn wrap_island_with_shaders_at<'a>(
        &'a self,
        content: Element<'a, Message>,
        style: FrameStyle,
        padding: impl Into<Padding>,
        center_y: bool,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        slot: usize,
        shaders_active: bool,
    ) -> Element<'a, Message> {
        let win_w = self.window_size.width.max(640.0);
        let win_h = self.window_size.height.max(480.0);
        let inset = style.borders.max_width();
        let visible_clip = if x >= 0.0 && y >= 0.0 && x + width <= win_w && y + height <= win_h {
            None
        } else {
            let vx0 = (x + inset).max(0.0).ceil();
            let vy0 = (y + inset).max(0.0).ceil();
            let vx1 = (x + width - inset).min(win_w).floor();
            let vy1 = (y + height - inset).min(win_h).floor();
            let cw = (vx1 - vx0).max(0.0);
            let ch = (vy1 - vy0).max(0.0);
            Some((vx0 - x, vy0 - y, cw, ch))
        };
        wrap_element_with_style_shaders_clipped(
            content,
            style,
            padding,
            center_y,
            width,
            height,
            slot,
            shaders_active,
            &self.tokens,
            Some(&self.backdrop),
            Some(&self.overlay),
            visible_clip,
        )
    }

    fn place_block<'a>(&'a self, block: &ResolvedBlock, inner: Element<'a, Message>) -> Element<'a, Message> {
        container(inner)
            .padding(Padding {
                top: block.rect.y.max(0) as f32,
                left: block.rect.x.max(0) as f32,
                right: 0.0,
                bottom: 0.0,
            })
            .width(Length::Fill)
            .height(Length::Fill)
            .style(container::transparent)
            .into()
    }

    fn place_rect<'a>(&'a self, rect: ResolvedRect, inner: Element<'a, Message>) -> Element<'a, Message> {
        container(inner)
            .padding(Padding {
                top: rect.y.max(0) as f32,
                left: rect.x.max(0) as f32,
                right: 0.0,
                bottom: 0.0,
            })
            .width(Length::Fill)
            .height(Length::Fill)
            .style(container::transparent)
            .into()
    }

    fn view_main_dashboard(&self) -> Element<'_, Message> {
        if let Some(ref shell) = self.active_shell {
            let ctx = self.build_shell_context();
            let shell_id = shell.id;
            let mut stage = stack![shell
                .instance
                .view(&ctx)
                .map(move |m| Message::ShellMod(shell_id, m))];

            if self.drawer_open {
                let shaders_active = self.main_shaders_active();
                if let Some(tab_rect) = shell.instance.active_tab_rect(&ctx) {
                    let style = self.panel_style_for_classes(
                        &["dash-box", "layout-block"],
                        None,
                        shaders_active,
                    );
                    let tab_card = self.wrap_island_with_shaders(
                        self.view_tab_body(self.active_tab),
                        style,
                        16,
                        false,
                        tab_rect.w.max(200) as f32,
                        tab_rect.h.max(180) as f32,
                        0,
                        shaders_active,
                    );
                    stage = stage.push(self.place_rect(tab_rect, tab_card));
                }

                if let Some(detail_rect) = shell.instance.detail_pane_rect(&ctx) {
                    if let Some(detail_el) = self.view_tab_detail(self.active_tab) {
                        let style = self.panel_style_for_classes(
                            &["plan-detail-pane", "layout-block"],
                            None,
                            shaders_active,
                        );
                        let detail_card = self.wrap_island_with_shaders(
                            detail_el,
                            style,
                            14,
                            false,
                            detail_rect.w.max(180) as f32,
                            detail_rect.h.max(180) as f32,
                            1,
                            shaders_active,
                        );
                        stage = stage.push(self.place_rect(detail_rect, detail_card));
                    }
                }

                for ov in &self.overlays {
                    if !ov.is_headless {
                        let ov_id = ov.id;
                        if let Some(el) = ov.instance.view(&self.tokens) {
                            stage = stage.push(el.map(move |m| Message::OverlayMod(ov_id, m)));
                        }
                    }
                }

                if let Some(pop_rect) = self.active_popover_rect() {
                    let dismiss_msg = if self.trust_modal.is_some() {
                        Message::TrustCancel
                    } else {
                        Message::CloseAllPopovers
                    };
                    let dismiss_layer =
                        mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
                            .on_press(dismiss_msg);
                    stage = stage.push(dismiss_layer);

                    if let Some(ref modal) = self.trust_modal {
                        let placed = self.place_rect(pop_rect, self.view_trust_modal_overlay(modal, pop_rect));
                        stage = stage.push(placed);
                    }
                }
            } else if let (Some(ref modal), Some(pop_rect)) =
                (&self.trust_modal, self.trust_modal_rect())
            {
                let dismiss_layer =
                    mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
                        .on_press(Message::TrustCancel);
                stage = stage.push(dismiss_layer);
                stage = stage.push(self.place_rect(pop_rect, self.view_trust_modal_overlay(modal, pop_rect)));
            }

            return stage.width(Length::Fill).height(Length::Fill).into();
        }

        let resolved = &self.cached_layout;
        let mut stage = stack![];
        let show_drawer = self.drawer_open || self.drawer_progress > 0.0005;

        if !show_drawer {
            if let Some(trig) = resolved.blocks.get(&SlotId::Trigger) {
                if trig.visible {
                    let hit = self.closed_trigger_rect(trig);
                    let trigger_ui = self.view_trigger_slot(trig, hit, false);
                    stage = stage.push(self.place_rect(hit, trigger_ui));
                }
            }
            for slot in [
                SlotId::Workspaces,
                SlotId::Tray,
                SlotId::Weather,
                SlotId::TabList,
                SlotId::PowerRow,
                SlotId::ReloadButton,
            ] {
                if let Some(block) = resolved.blocks.get(&slot) {
                    if block.visible && block.always_visible {
                        if let Some(el) = self.view_slot(resolved, block) {
                            stage = stage.push(self.place_block(block, el));
                        }
                    }
                }
            }
            return stage.width(Length::Fill).height(Length::Fill).into();
        }

        let eased = cubic_bezier_ease_out(self.drawer_progress);
        let is_right = self.cfg.layout.side.eq_ignore_ascii_case("right");
        let mw = self.window_size.width.max(640.0);
        let mh = self.window_size.height.max(480.0);

        if resolved.is_classic_sidebar {
            if let Some(base_unified) = self.classic_unified_rect(resolved) {
                let tab_w = resolved.blocks.get(&SlotId::TabList).map(|b| b.rect.w).unwrap_or(126);
                let main_w = resolved.blocks.get(&SlotId::MainPanel).map(|b| b.rect.w).unwrap_or(274);
                let base_panel_w = (tab_w + main_w).max(200);
                let detail_eased = cubic_bezier_ease_out(self.detail_slide_progress);
                let full_detail_w = resolved
                    .blocks
                    .get(&SlotId::DetailPane)
                    .map(|b| b.rect.w)
                    .unwrap_or_else(|| {
                        layout::classic_detail_width(mw.round() as i32, mh.round() as i32, &self.cfg)
                    });
                let visible_detail_w = if self.detail_slide_progress > f32::EPSILON {
                    ((full_detail_w as f32) * detail_eased).round() as i32
                } else {
                    0
                };
                let animated_w = base_panel_w + visible_detail_w;
                let animated_unified = ResolvedRect {
                    x: if is_right {
                        (mw.round() as i32 - animated_w).max(0)
                    } else {
                        0
                    },
                    y: base_unified.y,
                    w: animated_w,
                    h: base_unified.h,
                };
                let dx = if is_right {
                    (1.0 - eased) * (animated_unified.w as f32)
                } else {
                    -(1.0 - eased) * (animated_unified.w as f32)
                };
                let px = animated_unified.x as f32 + dx;
                let py = animated_unified.y as f32;
                let panel_el = self.view_classic_unified_at(
                    resolved,
                    animated_unified,
                    full_detail_w as f32,
                    visible_detail_w as f32,
                    detail_eased,
                    px,
                    py,
                );
                stage = stage.push(SlideOffset::new(px, py, panel_el));
                if let Some(trig) = resolved.blocks.get(&SlotId::Trigger) {
                    if trig.visible {
                        let protrude = self.trigger_protrude_px(trig.rect.h.max(40) as f32, true);
                        let handle_w = protrude + 1.0;
                        let handle_x = if is_right {
                            px - protrude
                        } else {
                            px + (animated_unified.w as f32) - 1.0
                        };
                        let handle_y = trig.rect.y as f32;
                        let trigger_ui = self.view_trigger_slot_protrude(
                            trig,
                            handle_w,
                            trig.rect.h.max(40) as f32,
                            handle_w,
                        );
                        stage = stage.push(SlideOffset::new(handle_x, handle_y, trigger_ui));
                    }
                }
            }
        } else {
            let order = [
                SlotId::Workspaces,
                SlotId::Weather,
                SlotId::Tray,
                SlotId::TabList,
                SlotId::MainPanel,
                SlotId::DetailPane,
                SlotId::PowerRow,
                SlotId::ReloadButton,
            ];
            let detail_eased = cubic_bezier_ease_out(self.detail_slide_progress);
            for slot in order {
                if let Some(block) = resolved.blocks.get(&slot) {
                    if block.visible {
                        let (mut dx, dy) = if block.always_visible || eased >= 0.999 {
                            (0.0, 0.0)
                        } else {
                            match block.slide {
                                SlideDir::Left => (
                                    -(1.0 - eased) * (block.rect.x + block.rect.w) as f32,
                                    0.0,
                                ),
                                SlideDir::Right => (
                                    (1.0 - eased) * (mw - block.rect.x as f32),
                                    0.0,
                                ),
                                SlideDir::Top => (
                                    0.0,
                                    -(1.0 - eased) * (block.rect.y + block.rect.h) as f32,
                                ),
                                SlideDir::Bottom => (
                                    0.0,
                                    (1.0 - eased) * (mh - block.rect.y as f32),
                                ),
                                SlideDir::Fade => (0.0, -(1.0 - eased) * 18.0),
                                SlideDir::None => (0.0, 0.0),
                            }
                        };
                        if slot == SlotId::DetailPane && detail_eased < 0.999 {
                            if detail_eased <= 0.001 {
                                continue;
                            }
                            dx += (1.0 - detail_eased) * 24.0;
                        }
                        let px = block.rect.x as f32 + dx;
                        let py = block.rect.y as f32 + dy;
                        if let Some(el) = self.view_slot_at(resolved, block, px, py) {
                            stage = stage.push(SlideOffset::new(px, py, el));
                        }
                    }
                }
            }
        }

        // Mount non-headless OverlayModule views above layout islands.
        for ov in &self.overlays {
            if !ov.is_headless {
                let ov_id = ov.id;
                if let Some(el) = ov.instance.view(&self.tokens) {
                    stage = stage.push(el.map(move |m| Message::OverlayMod(ov_id, m)));
                }
            }
        }

        // Iced overlay for active popover or untrusted module trust modal — never xdg_popup.
        if let Some(pop_rect) = self.active_popover_rect() {
            let dismiss_msg = if self.trust_modal.is_some() {
                Message::TrustCancel
            } else {
                Message::CloseAllPopovers
            };
            let dismiss_layer = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
                .on_press(dismiss_msg);
            stage = stage.push(dismiss_layer);

            let pop_shaders = self.main_shaders_active();
            let mut pop_key: u64 = 1;
            let pop_el: Option<Element<'_, Message>> = if let Some(ref modal) = self.trust_modal {
                pop_key = 1;
                Some(self.view_trust_modal_overlay(modal, pop_rect))
            } else if let Some(menu) = &self.context_menu {
                pop_key = 2_u64.wrapping_add(
                    menu.tab
                        .bytes()
                        .fold(0_u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64)),
                );
                let title = self
                    .tab_slot(menu.tab)
                    .map(|s| s.meta().title)
                    .unwrap_or(menu.tab);
                let menu_col = column![
                    text(title.to_ascii_uppercase())
                        .size(self.tokens.fs(10.0))
                        .color(self.tokens.fg_muted()),
                    fav_item_btn(
                        &self.tokens,
                        text("Open Tab").size(self.tokens.fs(12.0)),
                        self.cfg.bindings.vim.enabled && self.vim.menu_index == 0,
                        Message::ContextOpenTab(menu.tab),
                    )
                    .width(Length::Fill),
                    fav_item_btn(
                        &self.tokens,
                        text("Restart Tab").size(self.tokens.fs(12.0)),
                        self.cfg.bindings.vim.enabled && self.vim.menu_index == 1,
                        Message::ContextRestartTab(menu.tab),
                    )
                    .width(Length::Fill),
                    destructive_btn(&self.tokens, "Kill Tab", Message::ContextKillTab(menu.tab))
                        .width(Length::Fill),
                    fav_item_btn(
                        &self.tokens,
                        text("Popout Window").size(self.tokens.fs(12.0)),
                        self.cfg.bindings.vim.enabled && self.vim.menu_index == 3,
                        Message::ContextPopoutTab(menu.tab),
                    )
                    .width(Length::Fill),
                ]
                .spacing(4);
                Some(wrap_popover_with_style_shaders(
                    menu_col.into(),
                    self.tokens.context_menu_frame_style(),
                    6,
                    186.0,
                    8,
                    pop_shaders,
                    &self.tokens,
                    Some(&self.backdrop),
                    Some(&self.overlay),
                ))
            } else if self.power_menu_open {
                pop_key = 3;
                let pcfg = &self.cfg.power;
                let items: &[(&str, &str, bool, bool)] = &[
                    ("lock", "󰌾  Lock", pcfg.menu_lock, false),
                    ("suspend", "󰤄  Suspend", pcfg.menu_suspend, false),
                    ("logout", "󰍃  Log Out", pcfg.menu_logout, true),
                    ("reboot", "󰜉  Reboot", pcfg.menu_reboot, true),
                    ("shutdown", "  Shutdown", pcfg.menu_shutdown, true),
                ];
                let mut menu_col = column![].spacing(4);
                for &(act_key, title, enabled, destructive) in items {
                    if !enabled {
                        continue;
                    }
                    let btn: Element<'_, Message> = if destructive {
                        destructive_btn(
                            &self.tokens,
                            title,
                            Message::ExecutePowerMenuAction(act_key.to_string()),
                        )
                        .width(Length::Fill)
                        .into()
                    } else {
                        fav_item_btn(
                            &self.tokens,
                            text(title)
                                .font(self.tokens.mono_font_face())
                                .size(self.tokens.fs(12.0)),
                            false,
                            Message::ExecutePowerMenuAction(act_key.to_string()),
                        )
                        .width(Length::Fill)
                        .into()
                    };
                    menu_col = menu_col.push(btn);
                }
                Some(wrap_popover_with_style_shaders(
                    menu_col.into(),
                    self.tokens.context_menu_frame_style(),
                    6,
                    186.0,
                    8,
                    pop_shaders,
                    &self.tokens,
                    Some(&self.backdrop),
                    Some(&self.overlay),
                ))
            } else if let Some(ws_pop) = self.tray.view_ws_preview_popover(
                &self.tokens,
                pop_shaders,
                Some(&self.backdrop),
                Some(&self.overlay),
                8,
            ) {
                pop_key = 4_u64.wrapping_add(
                    self.tray
                        .ws_preview
                        .as_ref()
                        .map(|w| w.ws_id as u64 * 17 + 1)
                        .unwrap_or(0),
                );
                Some(ws_pop.map(Message::Tray))
            } else if let Some(tray_pop) = self.tray.view_tray_menu_popover(
                &self.tokens,
                pop_shaders,
                Some(&self.backdrop),
                Some(&self.overlay),
                8,
            ) {
                pop_key = 5_u64.wrapping_add(
                    self.tray
                        .tray_menu
                        .as_ref()
                        .map(|m| {
                            m.service
                                .bytes()
                                .chain(m.path.bytes())
                                .fold(0_u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64))
                        })
                        .unwrap_or(0),
                );
                Some(tray_pop.map(Message::Tray))
            } else if self.vim.help_open {
                pop_key = 6;
                Some(vim::view_help_popover(
                    &self.tokens,
                    &self.cfg.bindings.vim,
                    Message::ToggleVimHelp,
                    pop_shaders,
                    Some(&self.backdrop),
                    Some(&self.overlay),
                    8,
                ))
            } else {
                None
            };

            if let Some(pop_content) = pop_el {
                let animated_pop = PopupEntrance::new(pop_key, pop_content);
                let placed = container(animated_pop)
                    .padding(Padding {
                        top: pop_rect.y.max(0) as f32,
                        left: pop_rect.x.max(0) as f32,
                        right: 0.0,
                        bottom: 0.0,
                    })
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .style(container::transparent);
                stage = stage.push(placed);
            }
        }

        stage.width(Length::Fill).height(Length::Fill).into()
    }

    fn view_trigger_slot(
        &self,
        block: &ResolvedBlock,
        rect: ResolvedRect,
        riding: bool,
    ) -> Element<'_, Message> {
        let w = rect.w.max(10) as f32;
        let h = rect.h.max(40) as f32;
        let span = match block.dock_edge {
            Some(DockEdge::Top | DockEdge::Bottom) => w,
            _ => h,
        };
        let protrude = if riding {
            w
        } else {
            self.trigger_protrude_px(span, false)
        };
        self.view_trigger_slot_protrude(block, w, h, protrude)
    }

    fn view_trigger_slot_protrude(
        &self,
        block: &ResolvedBlock,
        w: f32,
        h: f32,
        protrude: f32,
    ) -> Element<'_, Message> {
        let hover_eased = cubic_bezier_ease_out(self.handle_hover_progress);
        TriggerHandle::new(
            &self.tokens,
            w,
            h,
            block.dock_edge,
            protrude,
            self.trigger_hovered,
            hover_eased,
            Message::ToggleDrawer,
        )
        .on_hover_change(Message::TriggerHovered)
        .into()
    }

    #[allow(clippy::too_many_arguments)]
    fn view_classic_unified_at<'a>(
        &'a self,
        resolved: &'a ResolvedLayout,
        unified: ResolvedRect,
        full_detail_w: f32,
        visible_detail_w: f32,
        detail_eased: f32,
        x: f32,
        y: f32,
    ) -> Element<'a, Message> {
        let is_right = self.cfg.layout.side.eq_ignore_ascii_case("right");
        let shaders_active = self.main_shaders_active();
        let style = self
            .tokens
            .classic_outer_frame_style(is_right, shaders_active);
        let bt = style.borders.top.width;
        let br = style.borders.right.width;
        let bb = style.borders.bottom.width;
        let bl = style.borders.left.width;
        let outer_padding = Padding {
            top: bt,
            right: br,
            bottom: bb,
            left: bl,
        };
        let inner_tl = (style.radius.top_left - bt.max(bl)).max(0.0);
        let inner_tr = (style.radius.top_right - bt.max(br)).max(0.0);
        let inner_br = (style.radius.bottom_right - bb.max(br)).max(0.0);
        let inner_bl = (style.radius.bottom_left - bb.max(bl)).max(0.0);

        let recessed_a = if shaders_active {
            (self.tokens.surface_alpha * 0.80 + 0.06).clamp(0.38, 0.84)
        } else {
            (self.tokens.surface_alpha + 0.07).min(0.98)
        };
        let tab_body_bg = None;
        let detail_bg = None;

        let tab_block = resolved.blocks.get(&SlotId::TabList);
        let main_block = resolved.blocks.get(&SlotId::MainPanel);
        let ws_block = resolved.blocks.get(&SlotId::Workspaces);

        let sidebar_w = tab_block.map(|b| b.rect.w.max(100) as f32).unwrap_or(126.0);
        let main_w = main_block.map(|b| b.rect.w.max(196) as f32).unwrap_or(274.0);
        let main_col_w = (sidebar_w + main_w - (bl + br)).max(200.0);

        let has_detail = visible_detail_w >= 1.0;
        let has_top_bar = ws_block.is_some_and(|ws| ws.visible);

        let sidebar_col = self.view_classic_sidebar_col(sidebar_w, is_right, recessed_a);
        let tab_body_radius = iced::border::Radius {
            top_left: if is_right && !has_detail && !has_top_bar {
                inner_tl
            } else {
                0.0
            },
            top_right: if !is_right && !has_detail && !has_top_bar {
                inner_tr
            } else {
                0.0
            },
            bottom_right: if !is_right && !has_detail {
                inner_br
            } else {
                0.0
            },
            bottom_left: if is_right && !has_detail {
                inner_bl
            } else {
                0.0
            },
        };
        let raw_tab_body = self.view_tab_body(self.active_tab);
        let (tab_dy, tab_opacity) = if self.tab_transition_progress < 1.0 {
            let t_eased = cubic_bezier_ease_out(self.tab_transition_progress);
            (
                (1.0 - t_eased) * 6.0 * self.tab_transition_dir,
                0.20 + 0.80 * t_eased,
            )
        } else {
            (0.0, 1.0)
        };
        let tab_body_inner: Element<'a, Message> = SlideOffset::new(0.0, tab_dy, raw_tab_body)
            .opacity(tab_opacity)
            .into();
        let tab_body = StyledFrame::new(tab_body_inner)
            .style(FrameStyle {
                background: tab_body_bg,
                radius: tab_body_radius,
                ..FrameStyle::default()
            })
            .padding(12)
            .width(Length::Fill)
            .height(Length::Fill)
            .clip(true);

        let body_row: Element<'a, Message> = if is_right {
            row![tab_body, sidebar_col]
                .spacing(0)
                .height(Length::Fill)
                .into()
        } else {
            row![sidebar_col, tab_body]
                .spacing(0)
                .height(Length::Fill)
                .into()
        };

        let mut main_col = column![]
            .spacing(0)
            .width(Length::Fixed(main_col_w))
            .height(Length::Fill);
        if let Some(ws) = ws_block {
            if ws.visible {
                let top_radius = iced::border::Radius {
                    top_left: if is_right && !has_detail { inner_tl } else { 0.0 },
                    top_right: if !is_right && !has_detail { inner_tr } else { 0.0 },
                    bottom_right: 0.0,
                    bottom_left: 0.0,
                };
                main_col = main_col.push(self.view_classic_top_bar(
                    ws.rect.h.max(30) as f32,
                    recessed_a,
                    top_radius,
                ));
            }
        }
        main_col = main_col.push(body_row);

        let outer_row: Element<'a, Message> = if has_detail {
            let div_side = SideBorder {
                width: 1.0,
                color: self.tokens.selection(0.90),
            };
            let detail_radius = iced::border::Radius {
                top_left: if is_right { inner_tl } else { 0.0 },
                top_right: if !is_right { inner_tr } else { 0.0 },
                bottom_right: if !is_right { inner_br } else { 0.0 },
                bottom_left: if is_right { inner_bl } else { 0.0 },
            };
            let detail_style = FrameStyle {
                background: detail_bg,
                radius: detail_radius,
                borders: if is_right {
                    PerSideBorders {
                        right: div_side,
                        ..PerSideBorders::default()
                    }
                } else {
                    PerSideBorders {
                        left: div_side,
                        ..PerSideBorders::default()
                    }
                },
                ..FrameStyle::default()
            };
            let raw_detail = self
                .view_tab_detail(self.active_tab)
                .unwrap_or_else(|| Space::new().width(Length::Fill).height(Length::Fill).into());
            let inner_detail_w = (full_detail_w - 24.0).max(180.0);
            let (content_dy, content_opacity) = if self.detail_content_progress < 1.0 {
                let c_eased = cubic_bezier_ease_out(self.detail_content_progress);
                ((1.0 - c_eased) * 5.0, 0.20 + 0.80 * c_eased)
            } else {
                (0.0, 1.0)
            };
            let detail_inner: Element<'a, Message> = if detail_eased < 0.999 {
                let slide_x = if is_right {
                    0.0
                } else {
                    visible_detail_w - full_detail_w
                };
                SlideOffset::new(slide_x, content_dy, raw_detail)
                    .child_width(inner_detail_w)
                    .opacity(content_opacity)
                    .into()
            } else {
                SlideOffset::new(0.0, content_dy, raw_detail)
                    .opacity(content_opacity)
                    .into()
            };
            let detail_pane = StyledFrame::new(detail_inner)
                .padding(12)
                .width(Length::Fixed(visible_detail_w))
                .height(Length::Fill)
                .clip(true)
                .style(detail_style);
            if is_right {
                row![detail_pane, main_col]
                    .spacing(0)
                    .height(Length::Fill)
                    .into()
            } else {
                row![main_col, detail_pane]
                    .spacing(0)
                    .height(Length::Fill)
                    .into()
            }
        } else if is_right {
            row![Space::new().width(Length::Fixed(0.0)), main_col]
                .spacing(0)
                .height(Length::Fill)
                .into()
        } else {
            row![main_col]
                .spacing(0)
                .height(Length::Fill)
                .into()
        };

        self.wrap_island_with_shaders_at(
            outer_row,
            style,
            outer_padding,
            false,
            x,
            y,
            unified.w.max(300) as f32,
            unified.h.max(300) as f32,
            0,
            shaders_active,
        )
    }

    fn view_top_bar_inner(&self) -> Element<'_, Message> {
        let ws_row = self.tray.view_workspace_pills(&self.tokens).map(Message::Tray);
        let mut bar = row![ws_row, Space::new().width(Length::Fill)]
            .spacing(5)
            .align_y(Alignment::Center);

        if self.cfg.bindings.vim.enabled && self.cfg.bindings.vim.show_mode_badge {
            let pill = vim_mode_pill(
                &self.tokens,
                self.vim.mode == VimMode::Insert,
                Message::ToggleVimMode,
            );
            bar = bar.push(mouse_area(pill).on_right_press(Message::ToggleVimHelp));
        }

        if self.cfg.notifications.dnd {
            bar = bar.push(pill_badge(&self.tokens, "DND"));
        }

        let cap_btn = top_tool_btn(
            &self.tokens,
            icon_text(&self.tokens, "󰄀", 12.0),
            false,
            Message::LaunchCapture { monitor: false },
        );

        bar = bar
            .push(top_tool_btn(
                &self.tokens,
                icon_text(&self.tokens, "󰠮", 12.0),
                false,
                Message::Stickies(StickiesMsg::NewSticky),
            ))
            .push(
                mouse_area(cap_btn).on_right_press(Message::LaunchCapture { monitor: true }),
            )
            .push(top_tool_btn(
                &self.tokens,
                icon_text(&self.tokens, "󰈊", 12.0),
                false,
                Message::LaunchColorPicker,
            ));

        bar.into()
    }

    fn view_classic_top_bar(
        &self,
        h: f32,
        recessed_a: f32,
        radius: iced::border::Radius,
    ) -> Element<'_, Message> {
        let style = FrameStyle {
            background: Some(iced::Background::Color(self.tokens.bg_recessed(recessed_a))),
            radius,
            borders: PerSideBorders {
                bottom: SideBorder {
                    width: 1.0,
                    color: self.tokens.accent(0.35),
                },
                ..PerSideBorders::default()
            },
            ..FrameStyle::default()
        };
        StyledFrame::new(self.view_top_bar_inner())
            .style(style)
            .padding([5, 10])
            .width(Length::Fill)
            .height(Length::Fixed(h))
            .align_y(Alignment::Center)
            .into()
    }

    fn view_power_buttons_row(&self) -> Element<'_, Message> {
        let count = self.cfg.power.count.clamp(1, 3);
        let mut r = row![].spacing(4).align_y(Alignment::Center);
        for (idx, slot) in self.cfg.power.slots.iter().take(count).enumerate() {
            let armed = self.armed_power_slot == Some(idx);
            let glyph = match slot.as_str() {
                "shutdown" => "",
                "reboot" => "󰜉",
                "logout" => "󰍃",
                "suspend" => "󰤄",
                "lock" => "󰌾",
                "menu" => " ▾",
                _ => "",
            };
            let content: Element<'_, Message> = if armed {
                text("Sure?")
                    .font(self.tokens.ui_font_bold())
                    .size(self.tokens.fs(11.0))
                    .color(Color::from_rgb8(0xf3, 0x8b, 0xa8))
                    .into()
            } else {
                text(glyph)
                    .font(self.tokens.mono_font_bold())
                    .size(self.tokens.fs(14.0))
                    .into()
            };
            r = r.push(
                power_btn(
                    &self.tokens,
                    content,
                    armed,
                    Message::PowerSlotPressed(idx, slot.clone()),
                )
                .width(Length::Fill),
            );
        }
        r.width(Length::Fill).into()
    }

    fn view_reload_progress_bar(&self) -> Element<'_, Message> {
        let r = self.tokens.card_radius.min(10.0);
        let inner_r = r.min(3.0);
        let bar_h = self.tokens.row_h(24.0);
        let label_col = if self.reload_failed {
            Color::from_rgb8(0xf3, 0x8b, 0xa8)
        } else {
            self.tokens.fg_main()
        };

        let mut segments_row = row![]
            .spacing(3)
            .width(Length::Fill)
            .height(Length::Fixed(bar_h));

        for (idx, step) in module_loader::BuildStep::ALL.into_iter().enumerate() {
            let seg_prog = self.reload_tracker.segment_progress(step);
            let pct = (seg_prog * 1000.0).round().clamp(0.0, 1000.0) as u16;
            let seg_radius = match idx {
                0 => iced::border::Radius {
                    top_left: r,
                    bottom_left: r,
                    top_right: inner_r,
                    bottom_right: inner_r,
                },
                2 => iced::border::Radius {
                    top_left: inner_r,
                    bottom_left: inner_r,
                    top_right: r,
                    bottom_right: r,
                },
                _ => iced::border::Radius::from(inner_r),
            };
            let fill_radius = iced::border::Radius {
                top_left: seg_radius.top_left,
                bottom_left: seg_radius.bottom_left,
                top_right: inner_r.min(2.0),
                bottom_right: inner_r.min(2.0),
            };

            let (track_bg, seg_border, fill_bg) = if self.reload_failed {
                (
                    Color::from_rgba(0.953, 0.545, 0.659, 0.22),
                    Color::from_rgba(0.953, 0.545, 0.659, 0.55),
                    Color::from_rgba(0.953, 0.545, 0.659, 0.38),
                )
            } else {
                let completed = self.reload_tracker.finished || step < self.reload_tracker.step;
                let active = !self.reload_tracker.finished && step == self.reload_tracker.step;
                let border = if active {
                    self.tokens.accent(0.65)
                } else if completed {
                    self.tokens.accent(0.45)
                } else {
                    self.tokens.accent(0.25)
                };
                let fill = if completed {
                    self.tokens.accent(0.62)
                } else {
                    self.tokens.accent(0.55)
                };
                (self.tokens.bg_contrast(0.65), border, fill)
            };

            let seg_track = StyledFrame::new(Space::new().width(Length::Fill).height(Length::Fill))
                .width(Length::Fill)
                .height(Length::Fixed(bar_h))
                .style(FrameStyle {
                    background: Some(iced::Background::Color(track_bg)),
                    borders: PerSideBorders::uniform(1.0, seg_border),
                    radius: seg_radius,
                    ..FrameStyle::default()
                });

            let seg_fill: Element<'_, Message> = if pct == 0 {
                Space::new()
                    .width(Length::Fill)
                    .height(Length::Fixed(bar_h))
                    .into()
            } else if pct >= 1000 {
                StyledFrame::new(Space::new().width(Length::Fill).height(Length::Fill))
                    .width(Length::Fill)
                    .height(Length::Fixed(bar_h))
                    .style(FrameStyle {
                        background: Some(iced::Background::Color(fill_bg)),
                        radius: seg_radius,
                        ..FrameStyle::default()
                    })
                    .into()
            } else {
                let fill = StyledFrame::new(Space::new().width(Length::Fill).height(Length::Fill))
                    .width(Length::FillPortion(pct))
                    .height(Length::Fixed(bar_h))
                    .style(FrameStyle {
                        background: Some(iced::Background::Color(fill_bg)),
                        radius: fill_radius,
                        ..FrameStyle::default()
                    });
                let rest = Space::new()
                    .width(Length::FillPortion(1000 - pct))
                    .height(Length::Fixed(bar_h));
                row![fill, rest]
                    .width(Length::Fill)
                    .height(Length::Fixed(bar_h))
                    .into()
            };

            let seg = stack![seg_track, seg_fill]
                .width(Length::FillPortion(1))
                .height(Length::Fixed(bar_h));
            segments_row = segments_row.push(seg);
        }

        let label = container(
            text(self.reload_tracker.format_label())
                .font(self.tokens.mono_font_bold())
                .size(self.tokens.fs(10.5))
                .color(label_col),
        )
        .width(Length::Fill)
        .height(Length::Fixed(bar_h))
        .center_x(Length::Fill)
        .center_y(Length::Fill);

        let bar = stack![segments_row, label]
            .width(Length::Fill)
            .height(Length::Fixed(bar_h));

        if self.reload_failed {
            mouse_area(bar).on_press(Message::ReloadDashboard).into()
        } else {
            bar.into()
        }
    }

    fn view_classic_reload_button(&self) -> Element<'_, Message> {
        if self.reload_in_progress || self.reload_failed {
            return self.view_reload_progress_bar();
        }
        let btn = sidebar_footer_btn(
            &self.tokens,
            text("Reload Dashboard")
                .font(self.tokens.ui_font_bold())
                .size(self.tokens.fs(11.0))
                .color(self.tokens.fg_main()),
            Message::ReloadDashboard,
        );
        container(btn)
            .width(Length::Fill)
            .align_x(iced::alignment::Horizontal::Left)
            .into()
    }

    fn view_classic_sidebar_col(
        &self,
        w: f32,
        is_right: bool,
        recessed_a: f32,
    ) -> Element<'_, Message> {
        let rail = self.build_sidebar_rail_items();
        let rail_scroll = themed_scrollable(&self.tokens, rail).height(Length::Fill);

        let mut bottom = column![].spacing(2).width(Length::Fill);

        if self.cfg.layout.chrome.show_tray && !self.tray.tray_items.is_empty() {
            bottom = bottom.push(
                container(
                    self.tray
                        .view_tray_items_row(&self.tokens, 4)
                        .map(Message::Tray),
                )
                .padding([2, 6])
                .width(Length::Fill),
            );
        }

        if self.cfg.layout.chrome.show_status_strip || self.cfg.tools.notification_daemon != "none" {
            bottom = bottom.push(
                container(
                    self.tray
                        .view_status_badges(&self.tokens, &self.cfg)
                        .map(Message::Tray),
                )
                .padding([2, 8])
                .width(Length::Fill),
            );
        }

        if self.cfg.layout.chrome.show_session_row {
            bottom = bottom.push(
                container(self.session.view_controls(&self.tokens).map(Message::Session))
                    .padding(Padding {
                        top: 4.0,
                        right: 8.0,
                        bottom: 2.0,
                        left: 8.0,
                    })
                    .width(Length::Fill),
            );
        }

        if self.cfg.layout.chrome.show_power_row {
            bottom = bottom.push(
                container(self.view_power_buttons_row())
                    .padding(Padding {
                        top: 2.0,
                        right: 6.0,
                        bottom: 10.0,
                        left: 6.0,
                    })
                    .width(Length::Fill),
            );
        }

        if self.cfg.layout.chrome.show_weather || self.cfg.layout.chrome.show_clock {
            bottom = bottom.push(
                container(
                    self.weather
                        .view_badges(&self.tokens, &self.cfg)
                        .map(Message::Weather),
                )
                .padding([0, 6])
                .width(Length::Fill),
            );
        }

        if self.cfg.layout.chrome.show_reload_btn {
            bottom = bottom.push(
                container(self.view_classic_reload_button())
                    .padding(Padding {
                        top: 0.0,
                        right: 6.0,
                        bottom: 8.0,
                        left: 6.0,
                    })
                    .width(Length::Fill),
            );
        }

        let inner = column![rail_scroll, bottom]
            .spacing(2)
            .width(Length::Fill)
            .height(Length::Fill);

        let div_side = SideBorder {
            width: 1.0,
            color: self.tokens.accent(0.95),
        };
        let style = FrameStyle {
            background: Some(iced::Background::Color(self.tokens.bg_recessed(recessed_a))),
            borders: if is_right {
                PerSideBorders {
                    left: div_side,
                    ..PerSideBorders::default()
                }
            } else {
                PerSideBorders {
                    right: div_side,
                    ..PerSideBorders::default()
                }
            },
            ..FrameStyle::default()
        };

        StyledFrame::new(inner)
            .style(style)
            .width(Length::Fixed(w))
            .height(Length::Fill)
            .into()
    }

    fn view_slot<'a>(
        &'a self,
        resolved: &ResolvedLayout,
        block: &ResolvedBlock,
    ) -> Option<Element<'a, Message>> {
        self.view_slot_at(resolved, block, block.rect.x as f32, block.rect.y as f32)
    }

    fn view_slot_at<'a>(
        &'a self,
        _resolved: &ResolvedLayout,
        block: &ResolvedBlock,
        x: f32,
        y: f32,
    ) -> Option<Element<'a, Message>> {
        let w = block.rect.w.max(32) as f32;
        let h = block.rect.h.max(28) as f32;
        let extra = block.extra_class.as_deref();
        match block.slot {
            SlotId::Workspaces => Some(self.view_workspaces_pill_at(x, y, w, h, extra)),
            SlotId::TabList => Some(self.view_tab_rail_at(x, y, w, h, block.orientation, extra)),
            SlotId::MainPanel => {
                let shaders_active = self.main_shaders_active();
                let style = self.panel_style_for_classes(
                    &["dash-box", "layout-block"],
                    extra,
                    shaders_active,
                );
                let raw_body = self.view_tab_body(self.active_tab);
                let (tab_dy, tab_opacity) = if self.tab_transition_progress < 1.0 {
                    let t_eased = cubic_bezier_ease_out(self.tab_transition_progress);
                    (
                        (1.0 - t_eased) * 6.0 * self.tab_transition_dir,
                        0.20 + 0.80 * t_eased,
                    )
                } else {
                    (0.0, 1.0)
                };
                let body: Element<'a, Message> = SlideOffset::new(0.0, tab_dy, raw_body)
                    .opacity(tab_opacity)
                    .into();
                Some(self.wrap_island_with_shaders_at(
                    body,
                    style,
                    14,
                    false,
                    x,
                    y,
                    w,
                    h,
                    0,
                    shaders_active,
                ))
            }
            SlotId::DetailPane => self.view_tab_detail(self.active_tab).map(|raw_detail| {
                let shaders_active = self.main_shaders_active();
                let style = self.panel_style_for_classes(
                    &["plan-detail-pane", "layout-block"],
                    extra,
                    shaders_active,
                );
                let (dy, content_opacity) = if self.detail_content_progress < 1.0 {
                    let c_eased = cubic_bezier_ease_out(self.detail_content_progress);
                    ((1.0 - c_eased) * 5.0, 0.20 + 0.80 * c_eased)
                } else {
                    (0.0, 1.0)
                };
                let detail: Element<'a, Message> = SlideOffset::new(0.0, dy, raw_detail)
                    .opacity(content_opacity)
                    .into();
                self.wrap_island_with_shaders_at(
                    detail,
                    style,
                    14,
                    false,
                    x,
                    y,
                    w,
                    h,
                    1,
                    shaders_active,
                )
            }),
            SlotId::Tray => Some(self.view_tray_pill_at(x, y, w, h, extra)),
            SlotId::Weather => Some(self.view_weather_pill_at(x, y, w, h, extra)),
            SlotId::PowerRow => Some(self.view_power_capsule_at(x, y, w, h, extra)),
            SlotId::ReloadButton => Some(self.view_reload_capsule_at(x, y, w, h, extra)),
            SlotId::Trigger => None,
        }
    }

    fn view_workspaces_pill_at(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        extra_class: Option<&str>,
    ) -> Element<'_, Message> {
        let shaders_active = self.main_shaders_active();
        let style = self.panel_style_for_classes(
            &["layout-block", "slot-workspaces"],
            extra_class,
            shaders_active,
        );
        self.wrap_island_with_shaders_at(
            self.view_top_bar_inner(),
            style,
            [5, 10],
            true,
            x,
            y,
            w,
            h,
            3,
            shaders_active,
        )
    }

    fn view_tab_button<'a>(
        &'a self,
        slot: &'a TabSlot,
        horizontal: bool,
    ) -> Element<'a, Message> {
        let meta = slot.meta();
        let selected = !self.weather.popover_open && self.active_tab == Some(slot.id);
        let focused = self.cfg.bindings.vim.enabled
            && self.vim.mode == VimMode::Normal
            && self.vim.active_pane == VimPane::NavRail
            && self.visible_tab_order().get(self.vim.nav_index) == Some(&slot.id);
        let stateful = meta.lifecycle == ModuleLifecycle::Stateful;
        let loaded = slot.loaded;
        let badge = self.badges.get(meta.id).map(|s| s.as_str());
        let btn = sidebar_nav_btn_gliding(
            &self.tokens,
            meta.icon,
            meta.title,
            selected,
            focused,
            stateful,
            loaded,
            badge,
            horizontal,
            Message::SelectTab(slot.id),
        );
        let item = mouse_area(btn).on_right_press(Message::OpenTabContextMenu(slot.id));
        gliding_target(item, selected).into()
    }

    fn wrap_folder_children<'a>(
        &'a self,
        children: Vec<Element<'a, Message>>,
    ) -> Element<'a, Message> {
        let mut col = column![].spacing(1).width(Length::Fill);
        for ch in children {
            col = col.push(ch);
        }
        let guide_style = FrameStyle {
            borders: PerSideBorders {
                left: SideBorder {
                    width: 1.5,
                    color: self.tokens.accent(0.35),
                },
                ..PerSideBorders::default()
            },
            ..FrameStyle::default()
        };
        container(
            StyledFrame::new(col)
                .style(guide_style)
                .width(Length::Fill)
                .padding(Padding {
                    top: 0.0,
                    right: 0.0,
                    bottom: 0.0,
                    left: 6.0,
                }),
        )
        .width(Length::Fill)
        .padding(Padding {
            top: 0.0,
            right: 0.0,
            bottom: 2.0,
            left: 8.0,
        })
        .into()
    }

    fn build_sidebar_rail_items<'a>(&'a self) -> Element<'a, Message> {
        let mut rail = column![].spacing(1).padding([4, 0]).width(Length::Fill);
        let mut sig_hasher = DefaultHasher::new();
        let mut active_key: Option<u64> = None;
        let popover_open = self.weather.popover_open;

        let has_custom_items = !self.cfg.layout.sidebar_items.is_empty()
            && self.cfg.layout.sidebar_items.iter().any(|it| {
                config::is_sidebar_tab_id(it) && self.tabs.iter().any(|t| t.id == it.as_str())
            });
        has_custom_items.hash(&mut sig_hasher);

        let make_sep = || -> Element<'a, Message> {
            let sep_color = self.tokens.accent(0.35);
            container(
                container(Space::new().width(Length::Fill).height(1)).style(move |_| {
                    container::Style {
                        background: Some(iced::Background::Color(sep_color)),
                        ..Default::default()
                    }
                }),
            )
            .width(Length::Fill)
            .padding([4, 10])
            .into()
        };

        if has_custom_items {
            struct FolderAccum<'a> {
                name: String,
                collapsed: bool,
                has_active: bool,
                children: Vec<Element<'a, Message>>,
            }
            let flush_folder = |tokens: &'a StyleTokens,
                                rail: iced::widget::Column<'a, Message>,
                                prev: FolderAccum<'a>,
                                sig_hasher: &mut DefaultHasher,
                                active_key: &mut Option<u64>|
             -> iced::widget::Column<'a, Message> {
                "folder".hash(sig_hasher);
                prev.name.hash(sig_hasher);
                prev.collapsed.hash(sig_hasher);
                let folder_active = prev.collapsed && prev.has_active && !popover_open;
                if folder_active && active_key.is_none() {
                    *active_key = Some(gliding_hash(("folder", prev.name.as_str())));
                }
                let btn = sidebar_folder_btn_gliding(
                    tokens,
                    prev.name.clone(),
                    !prev.collapsed,
                    folder_active,
                    Message::ToggleGroup(prev.name),
                );
                let mut grp = column![gliding_target(btn, folder_active)]
                    .spacing(1)
                    .width(Length::Fill);
                if !prev.collapsed && !prev.children.is_empty() {
                    grp = grp.push(self.wrap_folder_children(prev.children));
                }
                rail.push(grp)
            };
            let mut cur_folder: Option<FolderAccum<'a>> = None;

            for item in &self.cfg.layout.sidebar_items {
                if let Some(raw) = item.strip_prefix("folder:") {
                    if let Some(prev) = cur_folder.take() {
                        rail = flush_folder(
                            &self.tokens,
                            rail,
                            prev,
                            &mut sig_hasher,
                            &mut active_key,
                        );
                    }
                    let name = if raw.trim().is_empty() {
                        "Folder".to_string()
                    } else {
                        raw.trim().to_string()
                    };
                    let collapsed = self.collapsed_groups.iter().any(|g| g == &name);
                    cur_folder = Some(FolderAccum {
                        name,
                        collapsed,
                        has_active: false,
                        children: Vec::new(),
                    });
                } else if item == "/folder" {
                    if let Some(prev) = cur_folder.take() {
                        rail = flush_folder(
                            &self.tokens,
                            rail,
                            prev,
                            &mut sig_hasher,
                            &mut active_key,
                        );
                    }
                } else if item == "---" {
                    if let Some(ref mut f) = cur_folder {
                        if !f.collapsed {
                            "sep".hash(&mut sig_hasher);
                            f.children.push(make_sep());
                        }
                    } else {
                        "sep".hash(&mut sig_hasher);
                        rail = rail.push(make_sep());
                    }
                } else if let Some(slot) = self.tabs.iter().find(|t| t.id == item.as_str()) {
                    let is_active = self.active_tab == Some(slot.id);
                    if let Some(ref mut f) = cur_folder {
                        if is_active {
                            f.has_active = true;
                        }
                        if !f.collapsed {
                            "tab".hash(&mut sig_hasher);
                            slot.id.hash(&mut sig_hasher);
                            if is_active && !popover_open && active_key.is_none() {
                                active_key = Some(gliding_hash(("tab", slot.id)));
                            }
                            f.children.push(self.view_tab_button(slot, false));
                        }
                    } else {
                        "tab".hash(&mut sig_hasher);
                        slot.id.hash(&mut sig_hasher);
                        if is_active && !popover_open && active_key.is_none() {
                            active_key = Some(gliding_hash(("tab", slot.id)));
                        }
                        rail = rail.push(self.view_tab_button(slot, false));
                    }
                }
            }
            if let Some(prev) = cur_folder.take() {
                rail = flush_folder(
                    &self.tokens,
                    rail,
                    prev,
                    &mut sig_hasher,
                    &mut active_key,
                );
            }
        } else {
            let misc_collapsed = self.collapsed_groups.iter().any(|g| g == "Misc");
            let sys_collapsed = self.collapsed_groups.iter().any(|g| g == "System");
            let misc_tabs: Vec<&TabSlot> =
                self.tabs.iter().filter(|t| !t.is_system_group).collect();
            let sys_tabs: Vec<&TabSlot> =
                self.tabs.iter().filter(|t| t.is_system_group).collect();

            if !misc_tabs.is_empty() {
                let misc_has_active = misc_tabs.iter().any(|t| self.active_tab == Some(t.id));
                let folder_active = misc_collapsed && misc_has_active && !popover_open;
                "folder".hash(&mut sig_hasher);
                "Misc".hash(&mut sig_hasher);
                misc_collapsed.hash(&mut sig_hasher);
                if folder_active && active_key.is_none() {
                    active_key = Some(gliding_hash(("folder", "Misc")));
                }
                let btn = sidebar_folder_btn_gliding(
                    &self.tokens,
                    "Misc",
                    !misc_collapsed,
                    folder_active,
                    Message::ToggleGroup("Misc".to_string()),
                );
                let mut misc_col = column![gliding_target(btn, folder_active)]
                    .spacing(1)
                    .width(Length::Fill);
                if !misc_collapsed {
                    let ch = misc_tabs
                        .into_iter()
                        .map(|s| {
                            "tab".hash(&mut sig_hasher);
                            s.id.hash(&mut sig_hasher);
                            if !popover_open && self.active_tab == Some(s.id) && active_key.is_none()
                            {
                                active_key = Some(gliding_hash(("tab", s.id)));
                            }
                            self.view_tab_button(s, false)
                        })
                        .collect();
                    misc_col = misc_col.push(self.wrap_folder_children(ch));
                }
                rail = rail.push(misc_col);
            }

            if !sys_tabs.is_empty() {
                let sys_has_active = sys_tabs.iter().any(|t| self.active_tab == Some(t.id));
                let folder_active = sys_collapsed && sys_has_active && !popover_open;
                "folder".hash(&mut sig_hasher);
                "System".hash(&mut sig_hasher);
                sys_collapsed.hash(&mut sig_hasher);
                if folder_active && active_key.is_none() {
                    active_key = Some(gliding_hash(("folder", "System")));
                }
                rail = rail.push(Space::new().height(2));
                let btn = sidebar_folder_btn_gliding(
                    &self.tokens,
                    "System",
                    !sys_collapsed,
                    folder_active,
                    Message::ToggleGroup("System".to_string()),
                );
                let mut sys_col = column![gliding_target(btn, folder_active)]
                    .spacing(1)
                    .width(Length::Fill);
                if !sys_collapsed {
                    let ch = sys_tabs
                        .into_iter()
                        .map(|s| {
                            "tab".hash(&mut sig_hasher);
                            s.id.hash(&mut sig_hasher);
                            if !popover_open && self.active_tab == Some(s.id) && active_key.is_none()
                            {
                                active_key = Some(gliding_hash(("tab", s.id)));
                            }
                            self.view_tab_button(s, false)
                        })
                        .collect();
                    sys_col = sys_col.push(self.wrap_folder_children(ch));
                }
                rail = rail.push(sys_col);
            }
        }

        if self.tabs.is_empty() {
            "empty".hash(&mut sig_hasher);
            rail = rail.push(subnote(&self.tokens, "0 modules in modules/"));
        }

        let list_sig = sig_hasher.finish();
        let (pill_style, edge_bar) = sidebar_nav_active_indicator_style(&self.tokens, false);
        gliding_indicator(rail, list_sig, active_key)
            .pill_style(pill_style)
            .maybe_edge_bar(edge_bar)
            .duration(GLIDING_SIDEBAR_DURATION)
            .into()
    }

    fn view_tab_rail_at(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        orientation: LayoutOrientation,
        extra_class: Option<&str>,
    ) -> Element<'_, Message> {
        if orientation == LayoutOrientation::Horizontal {
            let mut r = row![].spacing(4).align_y(Alignment::Center);
            let mut sig_hasher = DefaultHasher::new();
            "horiz".hash(&mut sig_hasher);
            self.tabs.len().hash(&mut sig_hasher);
            let mut active_key = None;
            for slot in &self.tabs {
                slot.id.hash(&mut sig_hasher);
                if !self.weather.popover_open
                    && self.active_tab == Some(slot.id)
                    && active_key.is_none()
                {
                    active_key = Some(gliding_hash(("tab", slot.id)));
                }
                r = r.push(self.view_tab_button(slot, true));
            }
            if self.tabs.is_empty() {
                "empty".hash(&mut sig_hasher);
                r = r.push(subnote(&self.tokens, "No modules"));
            }
            let list_sig = sig_hasher.finish();
            let (pill_style, edge_bar) = sidebar_nav_active_indicator_style(&self.tokens, true);
            let gliding = gliding_indicator(r, list_sig, active_key)
                .pill_style(pill_style)
                .maybe_edge_bar(edge_bar)
                .duration(GLIDING_SIDEBAR_DURATION);
            let shaders_active = self.main_shaders_active();
            let style = self.panel_style_for_classes(
                &["layout-block", "slot-tab-list"],
                extra_class,
                shaders_active,
            );
            return self.wrap_island_with_shaders_at(
                scrollable(gliding)
                    .direction(scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::hidden(),
                    ))
                    .into(),
                style,
                [4, 8],
                true,
                x,
                y,
                w,
                h,
                2,
                shaders_active,
            );
        }

        let rail = self.build_sidebar_rail_items();

        let has_tray_slot = self
            .cached_layout
            .blocks
            .get(&SlotId::Tray)
            .is_some_and(|b| b.visible);
        let has_weather_slot = self
            .cached_layout
            .blocks
            .get(&SlotId::Weather)
            .is_some_and(|b| b.visible);

        let mut footer = column![].spacing(4).width(Length::Fill);
        let mut has_footer = false;

        if !has_tray_slot && self.cfg.layout.chrome.show_tray && !self.tray.tray_items.is_empty()
        {
            footer = footer.push(
                self.tray
                    .view_tray_items_row(&self.tokens, 4)
                    .map(Message::Tray),
            );
            has_footer = true;
        }
        if !has_tray_slot
            && (self.cfg.layout.chrome.show_status_strip
                || self.cfg.tools.notification_daemon != "none")
        {
            footer = footer.push(
                self.tray
                    .view_status_badges(&self.tokens, &self.cfg)
                    .map(Message::Tray),
            );
            has_footer = true;
        }
        if self.cfg.layout.chrome.show_session_row {
            footer = footer.push(self.session.view_controls(&self.tokens).map(Message::Session));
            has_footer = true;
        }
        if !has_weather_slot
            && (self.cfg.layout.chrome.show_weather || self.cfg.layout.chrome.show_clock)
        {
            footer = footer.push(
                self.weather
                    .view_badges(&self.tokens, &self.cfg)
                    .map(Message::Weather),
            );
            has_footer = true;
        }

        let rail_scroll = themed_scrollable(&self.tokens, rail).height(Length::Fill);

        let body: Element<'_, Message> = if has_footer {
            column![rail_scroll, footer]
                .spacing(6)
                .height(Length::Fill)
                .into()
        } else {
            rail_scroll.into()
        };

        let shaders_active = self.main_shaders_active();
        let style = self.panel_style_for_classes(
            &["layout-block", "slot-tab-list"],
            extra_class,
            shaders_active,
        );
        self.wrap_island_with_shaders_at(body, style, [8, 6], false, x, y, w, h, 2, shaders_active)
    }

    fn view_tray_pill_at(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        extra_class: Option<&str>,
    ) -> Element<'_, Message> {
        let mut r = row![].spacing(6).align_y(Alignment::Center);
        let has_items = self.cfg.layout.chrome.show_tray && !self.tray.tray_items.is_empty();
        if has_items {
            r = r.push(
                self.tray
                    .view_tray_items_row(&self.tokens, 4)
                    .map(Message::Tray),
            );
        }
        let has_badges = self.cfg.layout.chrome.show_status_strip
            || self.cfg.tools.notification_daemon != "none";
        if has_badges {
            if has_items {
                r = r.push(Space::new().width(6));
            }
            r = r.push(
                self.tray
                    .view_status_badges(&self.tokens, &self.cfg)
                    .map(Message::Tray),
            );
        } else {
            r = r.push(Space::new().width(Length::Fill));
        }
        let shaders_active = self.main_shaders_active();
        let style =
            self.panel_style_for_classes(&["layout-block", "slot-tray"], extra_class, shaders_active);
        self.wrap_island_with_shaders_at(r.into(), style, [6, 10], true, x, y, w, h, 4, shaders_active)
    }

    fn view_weather_pill_at(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        extra_class: Option<&str>,
    ) -> Element<'_, Message> {
        let shaders_active = self.main_shaders_active();
        let style = self.panel_style_for_classes(
            &["layout-block", "slot-weather"],
            extra_class,
            shaders_active,
        );
        self.wrap_island_with_shaders_at(
            self.weather
                .view_badges(&self.tokens, &self.cfg)
                .map(Message::Weather),
            style,
            [6, 10],
            true,
            x,
            y,
            w,
            h,
            5,
            shaders_active,
        )
    }

    fn view_power_capsule_at(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        extra_class: Option<&str>,
    ) -> Element<'_, Message> {
        let mut r = row![].spacing(6).align_y(Alignment::Center);
        let rail_is_horiz = self
            .cached_layout
            .blocks
            .get(&SlotId::TabList)
            .is_some_and(|b| b.orientation == LayoutOrientation::Horizontal);
        if rail_is_horiz && self.cfg.layout.chrome.show_session_row {
            r = r.push(self.session.view_controls(&self.tokens).map(Message::Session));
        }
        r = r.push(self.view_power_buttons_row());
        let shaders_active = self.main_shaders_active();
        let style = self.panel_style_for_classes(
            &["layout-block", "slot-power-row"],
            extra_class,
            shaders_active,
        );
        self.wrap_island_with_shaders_at(r.into(), style, [5, 8], true, x, y, w, h, 6, shaders_active)
    }

    fn view_reload_capsule_at(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        extra_class: Option<&str>,
    ) -> Element<'_, Message> {
        let shaders_active = self.main_shaders_active();
        let style = self.panel_style_for_classes(
            &["layout-block", "slot-reload"],
            extra_class,
            shaders_active,
        );
        let inner: Element<'_, Message> = if self.reload_in_progress || self.reload_failed {
            self.view_reload_progress_bar()
        } else {
            sidebar_footer_btn(
                &self.tokens,
                text("Reload Dashboard")
                    .font(self.tokens.ui_font_bold())
                    .size(self.tokens.fs(11.0))
                    .color(self.tokens.fg_main()),
                Message::ReloadDashboard,
            )
            .width(Length::Fill)
            .into()
        };
        self.wrap_island_with_shaders_at(
            inner,
            style,
            [4, 8],
            true,
            x,
            y,
            w,
            h,
            7,
            shaders_active,
        )
    }

    fn view_trust_modal_overlay<'a>(
        &'a self,
        modal: &'a TrustModalState,
        rect: ResolvedRect,
    ) -> Element<'a, Message> {
        let mut mod_list = column![].spacing(6);
        for m in &modal.scan.untrusted {
            let short_hash = &m.sha256[..12.min(m.sha256.len())];
            let deps = if m.dashpendencies.is_empty() {
                String::new()
            } else {
                let names: Vec<&str> = m.dashpendencies.iter().map(|(k, _)| k.as_str()).collect();
                format!(" | deps: {}", names.join(", "))
            };
            mod_list = mod_list.push(sys_card(
                &self.tokens,
                column![
                    text(format!("{} ({}) [{}]", m.title, m.file_name, m.kind))
                        .size(self.tokens.fs(12.0))
                        .color(self.tokens.fg_main()),
                    subnote(&self.tokens, format!("sha256: {}...{}", short_hash, deps)),
                ]
                .spacing(2),
            ));
        }

        let input = themed_input(
            &self.tokens,
            module_loader::CONFIRM_PHRASE,
            &modal.input,
            Message::TrustInputChanged,
        )
        .id(WidgetId::new(TRUST_INPUT_ID))
        .on_submit(Message::TrustConfirmSubmit)
        .width(Length::Fill);

        let mut content = column![
            row![
                section_header(&self.tokens, "󰀦 UNTRUSTED MODULES DETECTED"),
                Space::new().width(Length::Fill),
                plan_close_btn(
                    &self.tokens,
                    text("×").size(self.tokens.fs(12.0)),
                    Message::TrustCancel,
                ),
            ]
            .align_y(Alignment::Center),
            subnote(
                &self.tokens,
                "Review custom or modified modules before compiling them into lily-iced-dashboard:"
            ),
            themed_scrollable(&self.tokens, mod_list).height(Length::Fill),
            subnote(
                &self.tokens,
                format!(
                    "Type \"{}\" to trust these hashes (or \"{}\" to trust all).",
                    module_loader::CONFIRM_PHRASE,
                    module_loader::CONFIRM_PHRASE_PERMANENT
                )
            ),
            input,
        ]
        .spacing(8);

        if let Some(ref err) = modal.error {
            content = content.push(
                text(err.as_str())
                    .size(self.tokens.fs(11.0))
                    .color(self.tokens.accent(1.0)),
            );
        }

        content = content.push(
            row![
                Space::new().width(Length::Fill),
                destructive_btn(&self.tokens, "Cancel", Message::TrustCancel),
                primary_btn(&self.tokens, "Trust & Build", Message::TrustConfirmSubmit),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );

        let shaders_active = self.main_shaders_active();
        self.wrap_island_with_shaders(
            content.into(),
            self.tokens.context_menu_frame_style(),
            8,
            false,
            rect.w as f32,
            rect.h as f32,
            8,
            shaders_active,
        )
    }
}

fn sync_shader_uniforms(
    backdrop: &mut BackdropShader,
    overlay: &mut OverlayShader,
    tokens: &StyleTokens,
) {
    let bg_main = StyleTokens::color_vec4(tokens.bg_main(tokens.surface_alpha));
    let bg_pill = StyleTokens::color_vec4(tokens.bg_pill(tokens.surface_alpha));
    let fg_main = StyleTokens::color_vec4(tokens.fg_main());
    let accent = StyleTokens::color_vec4(tokens.accent(1.0));
    let accent2 = StyleTokens::color_vec4(tokens.accent2(1.0));
    let selection = StyleTokens::color_vec4(tokens.selection(1.0));

    backdrop.bg_main = bg_main;
    backdrop.bg_pill = bg_pill;
    backdrop.fg_main = fg_main;
    backdrop.accent = accent;
    backdrop.accent2 = accent2;
    backdrop.selection = selection;
    backdrop.custom_shader = tokens.backdrop_shader.clone();

    overlay.bg_main = bg_main;
    overlay.bg_pill = bg_pill;
    overlay.fg_main = fg_main;
    overlay.accent = accent;
    overlay.accent2 = accent2;
    overlay.selection = selection;
    overlay.custom_shader = tokens.overlay_shader.clone();
}

#[cfg(test)]
mod tests {
    use std::time::Duration;
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    static SHELL_TEST_LOCK: Mutex<()> = Mutex::new(());
    static FAIL_NEXT_MOUNT: AtomicBool = AtomicBool::new(false);
    static TEARDOWN_COUNT: AtomicUsize = AtomicUsize::new(0);
    static OPEN_EVENT_COUNT: AtomicUsize = AtomicUsize::new(0);
    static TAB_EVENT_COUNT: AtomicUsize = AtomicUsize::new(0);

    #[allow(dead_code)]
    #[derive(Clone, Debug)]
    enum TestTabMsg {
        Ping,
    }

    struct TestTab {
        id: &'static str,
        title: &'static str,
    }

    impl module::TabModule for TestTab {
        type Message = TestTabMsg;

        fn meta(&self) -> TabMeta {
            TabMeta {
                id: self.id,
                title: self.title,
                icon: "󰀻",
                lifecycle: ModuleLifecycle::Stateful,
                kind: ModuleKind::Tab,
                system_tab_title: None,
                has_detail_pane: false,
            }
        }

        fn update(
            &mut self,
            _msg: Self::Message,
            _ctx: &mut ModuleContext<'_>,
        ) -> Task<Self::Message> {
            Task::none()
        }

        fn view<'a>(&'a self, _tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
            text(self.title).into()
        }
    }

    struct RunTestTab;

    impl module::TabModule for RunTestTab {
        type Message = ();

        fn meta(&self) -> TabMeta {
            TabMeta {
                id: "run",
                title: "Run",
                icon: "󰀻",
                lifecycle: ModuleLifecycle::Stateless,
                kind: ModuleKind::Tab,
                system_tab_title: None,
                has_detail_pane: false,
            }
        }

        fn primary_input_id(&self, _search_first: bool) -> Option<&'static str> {
            Some("launcher-search-input")
        }

        fn update(
            &mut self,
            _msg: Self::Message,
            _ctx: &mut ModuleContext<'_>,
        ) -> Task<Self::Message> {
            Task::none()
        }

        fn view<'a>(&'a self, _tokens: &'a StyleTokens) -> Element<'a, Self::Message> {
            text("Run").into()
        }
    }

    fn build_run_test_tab() -> Box<dyn DynTabModule> {
        Box::new(RunTestTab)
    }

    fn build_alpha_tab() -> Box<dyn DynTabModule> {
        Box::new(TestTab {
            id: "alpha",
            title: "Alpha",
        })
    }

    fn build_beta_tab() -> Box<dyn DynTabModule> {
        Box::new(TestTab {
            id: "beta",
            title: "Beta",
        })
    }

    #[derive(Clone, Debug)]
    enum TestShellMsg {
        SwitchTo(&'static str),
        Kill(&'static str, bool),
        Popout(&'static str),
        Fallback(&'static str),
    }

    struct TestShell;

    impl module::ShellModule for TestShell {
        type Message = TestShellMsg;

        fn id(&self) -> &'static str {
            "test_shell"
        }

        fn title(&self) -> &'static str {
            "Test Shell"
        }

        fn on_mount(&mut self, _ctx: &ShellContext<'_>) -> Result<Task<Self::Message>, String> {
            if FAIL_NEXT_MOUNT.swap(false, Ordering::SeqCst) {
                return Err("mount rejected".to_string());
            }
            Ok(Task::none())
        }

        fn on_open_changed(
            &mut self,
            _open: bool,
            _ctx: &ShellContext<'_>,
        ) -> Task<Self::Message> {
            OPEN_EVENT_COUNT.fetch_add(1, Ordering::SeqCst);
            Task::none()
        }

        fn on_tab_changed(
            &mut self,
            _tab_id: &str,
            _ctx: &ShellContext<'_>,
        ) -> Task<Self::Message> {
            TAB_EVENT_COUNT.fetch_add(1, Ordering::SeqCst);
            Task::none()
        }

        fn update(&mut self, msg: Self::Message, ctx: &ShellContext<'_>) -> Task<Self::Message> {
            match msg {
                TestShellMsg::SwitchTo(id) => ctx.switch_tab(id),
                TestShellMsg::Kill(id, reopen) => ctx.kill_tab(id, reopen),
                TestShellMsg::Popout(id) => {
                    let _ = ctx.mount_tab_standalone_sized(id, 520, 620);
                }
                TestShellMsg::Fallback(reason) => {
                    ctx.fallback_to_standard_shell_with_reason(reason);
                }
            }
            Task::none()
        }

        fn view<'a>(&'a self, ctx: &ShellContext<'a>) -> Element<'a, Self::Message> {
            let label = format!("Test Shell ({} tabs)", ctx.tabs().len());
            let style = ctx.panel_style(&["dash-box"]);
            ctx.wrap_with_style_shaders(text(label).into(), style, 12, 360.0, 220.0, 0)
        }

        fn input_rects(&self, ctx: &ShellContext<'_>) -> Option<Vec<ResolvedRect>> {
            if ctx.is_open() {
                Some(vec![ResolvedRect {
                    x: 120,
                    y: 80,
                    w: 640,
                    h: 420,
                }])
            } else {
                Some(Vec::new())
            }
        }

        fn blur_rects(&self, ctx: &ShellContext<'_>) -> Option<Vec<module::ShellBlurRect>> {
            <Self as module::ShellModule>::input_rects(self, ctx).map(|rects| {
                rects
                    .into_iter()
                    .map(|r| module::ShellBlurRect::uniform(r, 18.0))
                    .collect()
            })
        }

        fn on_teardown(&mut self) {
            TEARDOWN_COUNT.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn build_test_shell() -> Box<dyn DynShellModule> {
        Box::new(TestShell)
    }

    fn test_descriptors() -> Vec<ModuleDescriptor> {
        vec![
            ModuleDescriptor {
                id: "alpha",
                title: "Alpha",
                icon: "󰀻",
                lifecycle: ModuleLifecycle::Stateful,
                kind: ModuleKind::Tab,
                is_headless: false,
                system_tab_title: None,
                build_tab: Some(build_alpha_tab),
                build_overlay: None,
                build_shell: None,
                build_theme: None,
                build_system_tab: None,
                register_search: None,
                init: None,
            },
            ModuleDescriptor {
                id: "beta",
                title: "Beta",
                icon: "󰝚",
                lifecycle: ModuleLifecycle::Stateful,
                kind: ModuleKind::Tab,
                is_headless: false,
                system_tab_title: None,
                build_tab: Some(build_beta_tab),
                build_overlay: None,
                build_shell: None,
                build_theme: None,
                build_system_tab: None,
                register_search: None,
                init: None,
            },
            ModuleDescriptor {
                id: "test_shell",
                title: "Test Shell",
                icon: "󰕮",
                lifecycle: ModuleLifecycle::Stateful,
                kind: ModuleKind::Shell,
                is_headless: false,
                system_tab_title: None,
                build_tab: None,
                build_overlay: None,
                build_shell: Some(build_test_shell),
                build_theme: None,
                build_system_tab: None,
                register_search: None,
                init: None,
            },
        ]
    }

    #[test]
    fn custom_shell_lifecycle_regions_and_handle_actions() {
        let _guard = SHELL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        FAIL_NEXT_MOUNT.store(false, Ordering::SeqCst);
        TEARDOWN_COUNT.store(0, Ordering::SeqCst);
        OPEN_EVENT_COUNT.store(0, Ordering::SeqCst);
        TAB_EVENT_COUNT.store(0, Ordering::SeqCst);

        config::update(|c| c.active_shell.clear());
        let (mut app, _) = LilyIcedApp::new_with_descriptors(test_descriptors(), false);
        assert!(app.active_shell.is_none());
        let std_rects = app.input_rects();
        assert!(!std_rects.is_empty());

        // Switch via single-instance D-Bus CLI command
        let _ = app.apply_cli_command(CliCommand::Shell("test_shell".to_string()));
        assert_eq!(
            app.active_shell.as_ref().map(|s| s.id),
            Some("test_shell")
        );
        assert_eq!(
            app.input_rects(),
            vec![ResolvedRect {
                x: 120,
                y: 80,
                w: 640,
                h: 420,
            }]
        );
        assert_eq!(app.blur_rects().len(), 1);
        assert_eq!(app.blur_rects()[0].1, [18.0, 18.0, 18.0, 18.0]);
        assert!(OPEN_EVENT_COUNT.load(Ordering::SeqCst) >= 1);

        // Toggle closed: custom shell yields empty WlRegion and 0 Hz idle shaders
        let _ = app.apply_cli_command(CliCommand::Toggle);
        assert!(!app.drawer_open);
        assert!(app.input_rects().is_empty());
        assert!(!app.main_shaders_active());

        // --tab CLI command re-opens and switches tab while shell stays active
        let _ = app.apply_cli_command(CliCommand::Tab("beta".to_string()));
        assert!(app.drawer_open);
        assert_eq!(app.active_tab, Some("beta"));
        assert!(TAB_EVENT_COUNT.load(Ordering::SeqCst) >= 1);

        // ShellHandle switch_tab + kill_tab (unload & reopen)
        let _ = app.update(Message::ShellMod(
            "test_shell",
            ErasedMsg::new(TestShellMsg::SwitchTo("alpha")),
        ));
        assert_eq!(app.active_tab, Some("alpha"));

        let _ = app.update(Message::ShellMod(
            "test_shell",
            ErasedMsg::new(TestShellMsg::Kill("beta", false)),
        ));
        assert!(!app.tab_slot("beta").unwrap().loaded);

        let _ = app.update(Message::ShellMod(
            "test_shell",
            ErasedMsg::new(TestShellMsg::Kill("beta", true)),
        ));
        assert!(app.tab_slot("beta").unwrap().loaded);

        // ShellHandle mount_tab_standalone spawns WindowKind::StandaloneTabPopout idempotently
        let _ = app.update(Message::ShellMod(
            "test_shell",
            ErasedMsg::new(TestShellMsg::Popout("beta")),
        ));
        let popout_ids: Vec<Id> = app
            .windows
            .iter()
            .filter_map(|(&id, entry)| match entry.kind {
                WindowKind::StandaloneTabPopout { tab_id: "beta", .. } => Some(id),
                _ => None,
            })
            .collect();
        assert_eq!(popout_ids.len(), 1);

        // Second popout request for same tab does not duplicate window
        let _ = app.update(Message::ShellMod(
            "test_shell",
            ErasedMsg::new(TestShellMsg::Popout("beta")),
        ));
        assert_eq!(
            app.windows
                .values()
                .filter(|e| matches!(e.kind, WindowKind::StandaloneTabPopout { tab_id: "beta", .. }))
                .count(),
            1
        );

        let _ = app.update(Message::ClosePopoutWindow(popout_ids[0]));
        assert!(!app.windows.contains_key(&popout_ids[0]));

        // ShellHandle fallback_to_standard_shell tears down cleanly & restores standard layout
        let _ = app.update(Message::ShellMod(
            "test_shell",
            ErasedMsg::new(TestShellMsg::Fallback("user toggle")),
        ));
        assert!(app.active_shell.is_none());
        assert_eq!(config::get().active_shell, "");
        assert_eq!(TEARDOWN_COUNT.load(Ordering::SeqCst), 1);
        let mut actual_rects: Vec<(i32, i32, i32, i32)> = app
            .input_rects()
            .into_iter()
            .map(|r| (r.x, r.y, r.w, r.h))
            .collect();
        let mut expected_rects: Vec<(i32, i32, i32, i32)> = std_rects
            .into_iter()
            .map(|r| (r.x, r.y, r.w, r.h))
            .collect();
        actual_rects.sort_unstable();
        expected_rects.sort_unstable();
        assert_eq!(actual_rects, expected_rects);
        assert!(app.status_note.contains("fallback: user toggle"));
    }

    #[test]
    fn shell_mount_error_falls_back_to_standard_shell() {
        let _guard = SHELL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        FAIL_NEXT_MOUNT.store(true, Ordering::SeqCst);
        TEARDOWN_COUNT.store(0, Ordering::SeqCst);

        config::update(|c| c.active_shell = "test_shell".to_string());
        let (app, _) = LilyIcedApp::new_with_descriptors(test_descriptors(), false);
        assert!(app.active_shell.is_none());
        assert_eq!(config::get().active_shell, "");
        assert_eq!(TEARDOWN_COUNT.load(Ordering::SeqCst), 1);
        assert!(app.status_note.contains("mount rejected"));

        config::update(|c| c.active_shell.clear());
    }

    #[test]
    fn drawer_transition_and_zero_hz_settle() {
        let _guard = SHELL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(cubic_bezier_ease_out(0.0), 0.0);
        assert_eq!(cubic_bezier_ease_out(1.0), 1.0);
        let mid = cubic_bezier_ease_out(0.5);
        assert!(mid > 0.75 && mid < 1.0, "expected ease-out > 0.75, got {}", mid);

        config::update(|c| {
            c.active_shell.clear();
            c.layout.anim_duration_ms = 200;
        });
        let (mut app, _) = LilyIcedApp::new_with_descriptors(test_descriptors(), false);
        assert!(!app.is_animating());

        // Close transition begins animating toward 0.0, then settles to 0 Hz idle
        let _ = app.update(Message::CloseDrawer);
        assert!(!app.drawer_open);
        assert!(app.is_animating());

        let mut now = Instant::now();
        app.drawer_anim_last_tick = Some(now);
        for _ in 0..4 {
            now += Duration::from_millis(50);
            let _ = app.update(Message::AnimationTick(now));
        }
        assert_eq!(app.drawer_progress, 0.0);
        assert!(!app.is_animating());
        assert!(!app.main_shaders_active());

        // Instant snap when anim_duration_ms == 0
        config::update(|c| c.layout.anim_duration_ms = 0);
        app.cfg.layout.anim_duration_ms = 0;
        let _ = app.update(Message::ToggleDrawer);
        assert!(app.drawer_open);
        assert_eq!(app.drawer_progress, 1.0);
        assert!(!app.is_animating());

        // Tab, System sub-tab content, handle hover, and detail-pane slide animations settle to 0 Hz idle
        config::update(|c| c.layout.anim_duration_ms = 200);
        app.cfg.layout.anim_duration_ms = 200;
        app.start_tab_transition(Some("system"), "music");
        app.start_detail_content_transition();
        app.start_detail_slide(true);
        let _ = app.update(Message::TriggerHovered(true));
        assert!(app.is_animating());

        for _ in 0..20 {
            now += Duration::from_millis(16);
            let _ = app.update(Message::AnimationTick(now));
        }
        assert_eq!(app.tab_transition_progress, 1.0);
        assert_eq!(app.detail_content_progress, 1.0);
        assert_eq!(app.detail_slide_progress, 1.0);
        assert_eq!(app.handle_hover_progress, 1.0);
        assert!(!app.is_animating());

        config::update(|c| c.layout.anim_duration_ms = 350);
    }

    #[test]
    fn tab_popout_visibility_pin_drag_and_explicit_close() {
        let _guard = SHELL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        config::update(|c| {
            c.active_shell.clear();
            c.layout.anim_duration_ms = 0;
        });
        let (mut app, _) = LilyIcedApp::new_with_descriptors(test_descriptors(), false);
        app.window_size = Size::new(1920.0, 1080.0);
        app.cfg.layout.anim_duration_ms = 0;
        assert!(!app.has_active_popout_drag());

        // Pop out "alpha"
        let _ = app.update(Message::ContextPopoutTab("alpha"));
        let win1 = app
            .tab_popouts
            .get(&"alpha")
            .and_then(|r| r.window_id)
            .expect("alpha popout should be mapped");
        assert!(app.windows.contains_key(&win1));

        // Drag popout by header and clamp within monitor bounds
        let _ = app.update(Message::StartTabPopoutDrag(
            win1,
            "alpha",
            Point::new(40.0, 12.0),
        ));
        assert!(app.has_active_popout_drag());
        let _ = app.update(Message::PopoutDragMove(win1, Point::new(-2000.0, -2000.0)));
        assert_eq!(app.tab_popouts.get(&"alpha").unwrap().state.pos, Some((0, 0)));
        let _ = app.update(Message::PopoutDragMove(win1, Point::new(5040.0, 5012.0)));
        assert_eq!(
            app.tab_popouts.get(&"alpha").unwrap().state.pos,
            Some((1920 - 480, 1080 - 580))
        );
        let _ = app.update(Message::PopoutDragEnd(win1));
        assert!(!app.has_active_popout_drag());
        let saved_pos = app.tab_popouts.get(&"alpha").unwrap().state.pos;

        // Unpinned popout hides when dashboard closes and restores at last position on reopen
        let _ = app.update(Message::CloseDrawer);
        assert!(!app.drawer_open);
        assert_eq!(app.tab_popouts.get(&"alpha").unwrap().window_id, None);
        assert!(!app.windows.contains_key(&win1));
        assert!(!app.is_tab_popout_visible("alpha"));

        let _ = app.update(Message::ToggleDrawer);
        assert!(app.drawer_open);
        let win2 = app
            .tab_popouts
            .get(&"alpha")
            .and_then(|r| r.window_id)
            .expect("unpinned alpha popout should restore on reopen");
        assert_eq!(app.tab_popouts.get(&"alpha").unwrap().state.pos, saved_pos);
        assert!(app.is_tab_popout_visible("alpha"));

        // Pinning keeps popout open, mapped, and shaded when dashboard closes
        let _ = app.update(Message::ToggleTabPopoutPin("alpha"));
        assert!(app.tab_popouts.get(&"alpha").unwrap().state.visibility.pinned);
        let _ = app.update(Message::CloseDrawer);
        assert!(!app.drawer_open);
        assert_eq!(app.tab_popouts.get(&"alpha").unwrap().window_id, Some(win2));
        assert!(app.windows.contains_key(&win2));
        assert!(app.is_tab_popout_visible("alpha"));
        assert!(app.has_any_shaded_secondary_window());

        // Explicit close sets user_open = false so it stays closed even when dashboard reopens
        let _ = app.update(Message::ClosePopoutWindow(win2));
        assert_eq!(app.tab_popouts.get(&"alpha").unwrap().window_id, None);
        assert!(
            !app.tab_popouts
                .get(&"alpha")
                .unwrap()
                .state
                .visibility
                .user_open
        );
        let _ = app.update(Message::ToggleDrawer);
        assert!(app.drawer_open);
        assert_eq!(app.tab_popouts.get(&"alpha").unwrap().window_id, None);
        assert!(!app.is_tab_popout_visible("alpha"));

        config::update(|c| c.layout.anim_duration_ms = 350);
    }

    #[test]
    fn tab_popout_animated_hide_restore_lifecycle_and_pinned_unaffected() {
        let _guard = SHELL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let orig_cfg = config::get();
        config::update(|c| {
            c.active_shell.clear();
            c.layout.anim_duration_ms = 350;
        });
        let (mut app, _) = LilyIcedApp::new_with_descriptors(test_descriptors(), false);
        app.window_size = Size::new(1920.0, 1080.0);
        app.cfg.layout.anim_duration_ms = 350;

        // Open unpinned "alpha" and pinned "beta"
        let _ = app.update(Message::ContextPopoutTab("alpha"));
        let _ = app.update(Message::ContextPopoutTab("beta"));
        let _ = app.update(Message::ToggleTabPopoutPin("beta"));
        let alpha_win = app
            .tab_popouts
            .get(&"alpha")
            .and_then(|r| r.window_id)
            .expect("alpha popout mapped");
        let beta_win = app
            .tab_popouts
            .get(&"beta")
            .and_then(|r| r.window_id)
            .expect("beta popout mapped");

        // Settle entrance fades to 0 Hz idle
        let mut now = Instant::now();
        let _ = app.update(Message::AnimationTick(now));
        for _ in 0..4 {
            now += Duration::from_millis(35);
            let _ = app.update(Message::AnimationTick(now));
        }
        assert!(!app.has_animating_tab_popouts());
        assert!(!app.is_animating());

        // Closing drawer begins hide fade on unpinned "alpha"; pinned "beta" stays visible & untouched
        let _ = app.update(Message::CloseDrawer);
        assert!(!app.drawer_open);
        assert!(app.is_animating());
        assert!(app.has_animating_tab_popouts());
        assert!(app.is_popout_window_hiding(alpha_win));
        assert!(!app.is_popout_window_hiding(beta_win));
        assert_eq!(app.tab_popouts.get(&"beta").unwrap().fade.opacity(), 1.0);
        assert_eq!(app.tab_popouts.get(&"beta").unwrap().window_id, Some(beta_win));

        // Step past 100ms hide fade + 350ms drawer close -> unpinned "alpha" unmaps & settles to 0 Hz idle
        app.drawer_anim_last_tick = Some(now);
        let _ = app.update(Message::AnimationTick(now));
        for _ in 0..10 {
            now += Duration::from_millis(45);
            let _ = app.update(Message::AnimationTick(now));
        }
        assert_eq!(app.tab_popouts.get(&"alpha").unwrap().window_id, None);
        assert!(!app.windows.contains_key(&alpha_win));
        assert!(app.tab_popouts.get(&"alpha").unwrap().fade.is_hidden());
        assert_eq!(app.tab_popouts.get(&"beta").unwrap().window_id, Some(beta_win));
        assert_eq!(app.tab_popouts.get(&"beta").unwrap().fade.opacity(), 1.0);
        assert!(!app.has_animating_tab_popouts());
        assert!(!app.is_animating());

        // Reopening drawer restores unpinned "alpha" with entrance fade and settles back to 0 Hz idle
        let _ = app.update(Message::ToggleDrawer);
        assert!(app.drawer_open);
        let alpha_win_2 = app
            .tab_popouts
            .get(&"alpha")
            .and_then(|r| r.window_id)
            .expect("unpinned alpha should remap on restore");
        assert!(app.windows.contains_key(&alpha_win_2));
        assert!(app.is_animating());
        assert!(app.has_animating_tab_popouts());
        assert!(!app.is_popout_window_hiding(alpha_win_2));

        app.drawer_anim_last_tick = Some(now);
        let _ = app.update(Message::AnimationTick(now));
        for _ in 0..10 {
            now += Duration::from_millis(45);
            let _ = app.update(Message::AnimationTick(now));
        }
        assert!(!app.has_animating_tab_popouts());
        assert!(!app.is_animating());
        assert_eq!(app.tab_popouts.get(&"alpha").unwrap().fade.opacity(), 1.0);

        config::update(|c| *c = orig_cfg);
    }

    #[test]
    fn run_focus_pending_and_keyboard_interactivity_transitions() {
        let _guard = SHELL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let orig_cfg = config::get();
        config::update(|c| {
            c.active_shell.clear();
            c.layout.anim_duration_ms = 0;
            c.layout.default_tab = "run".to_string();
            c.bindings.esc_to_close = true;
            c.bindings.vim.enabled = false;
            c.bindings.vim.start_in_normal = false;
        });

        let mut descriptors = vec![ModuleDescriptor {
            id: "run",
            title: "Run",
            icon: "󰀻",
            lifecycle: ModuleLifecycle::Stateless,
            kind: ModuleKind::Tab,
            is_headless: false,
            system_tab_title: None,
            build_tab: Some(build_run_test_tab),
            build_overlay: None,
            build_shell: None,
            build_theme: None,
            build_system_tab: None,
            register_search: None,
            init: None,
        }];
        descriptors.extend(test_descriptors());

        let (mut app, _) = LilyIcedApp::new_with_descriptors(descriptors, false);
        let main_id = Id::unique();
        app.main_window_id = Some(main_id);

        assert_eq!(app.active_tab, Some("run"));
        assert!(app.drawer_open);
        assert!(app.run_focus_pending);
        assert!(app.run_follow_mouse.is_active());
        assert_eq!(app.main_keyboard_interactivity(), KeyboardInteractivity::Exclusive);

        // Window::Event::Focused consumes pending auto-focus request once
        let _ = app.update(Message::IcedEvent(
            Event::Window(iced::window::Event::Focused),
            main_id,
            false,
        ));
        assert!(app.main_window_focused);
        assert!(!app.run_focus_pending);

        // Subsequent Unfocused -> Focused does not hijack focus back to search input
        let _ = app.update(Message::IcedEvent(
            Event::Window(iced::window::Event::Unfocused),
            main_id,
            false,
        ));
        assert!(!app.main_window_focused);
        let _ = app.update(Message::IcedEvent(
            Event::Window(iced::window::Event::Focused),
            main_id,
            false,
        ));
        assert!(app.main_window_focused);
        assert!(!app.run_focus_pending);

        // Closing via Escape restores KeyboardInteractivity::None, drops follow_mouse override, and clears focus flags
        let _ = app.update(Message::IcedEvent(
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Named(Named::Escape),
                modified_key: keyboard::Key::Named(Named::Escape),
                physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Escape),
                location: keyboard::Location::Standard,
                modifiers: keyboard::Modifiers::NONE,
                text: None,
                repeat: false,
            }),
            main_id,
            true,
        ));
        assert!(!app.drawer_open);
        assert!(!app.main_window_focused);
        assert!(!app.run_focus_pending);
        assert!(!app.run_follow_mouse.is_active());
        assert_eq!(app.main_keyboard_interactivity(), KeyboardInteractivity::None);

        // Hovering edge handle while closed must keep KeyboardInteractivity::None
        let _ = app.update(Message::TriggerHovered(true));
        assert!(!app.run_follow_mouse.is_active());
        assert_eq!(app.main_keyboard_interactivity(), KeyboardInteractivity::None);

        // Opening via ToggleDrawer restores Exclusive interactivity and follow_mouse override
        let _ = app.update(Message::ToggleDrawer);
        assert!(app.drawer_open);
        assert!(app.run_focus_pending);
        assert!(app.run_follow_mouse.is_active());
        assert_eq!(app.main_keyboard_interactivity(), KeyboardInteractivity::Exclusive);

        // Switching away from Run drops follow_mouse override and uses OnDemand (preserving focus-follows-mouse on other tabs)
        let _ = app.update(Message::SelectTab("alpha"));
        assert!(!app.run_focus_pending);
        assert!(!app.run_follow_mouse.is_active());
        assert_eq!(app.main_keyboard_interactivity(), KeyboardInteractivity::OnDemand);
        let _ = app.update(Message::CloseDrawer);
        assert!(!app.drawer_open);
        assert!(!app.run_follow_mouse.is_active());
        assert_eq!(app.main_keyboard_interactivity(), KeyboardInteractivity::None);

        // Opening via CLI --tab run restores Exclusive interactivity and follow_mouse override
        let _ = app.apply_cli_command(CliCommand::Tab("run".to_string()));
        assert!(app.drawer_open);
        assert_eq!(app.active_tab, Some("run"));
        assert!(app.run_focus_pending);
        assert!(app.run_follow_mouse.is_active());
        assert_eq!(app.main_keyboard_interactivity(), KeyboardInteractivity::Exclusive);

        // Opening a popover clears pending auto-focus and drops follow_mouse override
        let _ = app.update(Message::TogglePowerMenu);
        assert!(!app.run_focus_pending);
        assert!(!app.run_follow_mouse.is_active());
        assert_eq!(app.main_keyboard_interactivity(), KeyboardInteractivity::OnDemand);
        let _ = app.update(Message::CloseAllPopovers);
        assert!(app.run_follow_mouse.is_active());

        // Closing and reopening via CliCommand::Open when closed works identically
        let _ = app.apply_cli_command(CliCommand::Close);
        assert!(!app.drawer_open);
        assert!(!app.run_follow_mouse.is_active());
        assert_eq!(app.main_keyboard_interactivity(), KeyboardInteractivity::None);
        let _ = app.apply_cli_command(CliCommand::Open);
        assert!(app.drawer_open);
        assert!(app.run_focus_pending);
        assert!(app.run_follow_mouse.is_active());
        assert_eq!(app.main_keyboard_interactivity(), KeyboardInteractivity::Exclusive);

        // Shutdown clears follow_mouse override cleanly
        app.shutdown_all_modules();
        assert!(!app.run_follow_mouse.is_active());

        // Vim start_in_normal suppresses Run search auto-focus and follow_mouse override
        let _ = app.update(Message::CloseDrawer);
        app.cfg.bindings.vim.enabled = true;
        app.cfg.bindings.vim.start_in_normal = true;
        let _ = app.update(Message::ToggleDrawer);
        assert!(app.drawer_open);
        assert!(!app.run_focus_pending);
        assert!(!app.run_follow_mouse.is_active());
        assert_eq!(app.main_keyboard_interactivity(), KeyboardInteractivity::OnDemand);

        config::update(|c| *c = orig_cfg);
    }

    fn run_test_descriptors() -> Vec<ModuleDescriptor> {
        let mut descriptors = vec![ModuleDescriptor {
            id: "run",
            title: "Run",
            icon: "󰀻",
            lifecycle: ModuleLifecycle::Stateless,
            kind: ModuleKind::Tab,
            is_headless: false,
            system_tab_title: None,
            build_tab: Some(build_run_test_tab),
            build_overlay: None,
            build_shell: None,
            build_theme: None,
            build_system_tab: None,
            register_search: None,
            init: None,
        }];
        descriptors.extend(test_descriptors());
        descriptors
    }

    #[test]
    fn run_focus_persists_across_drawer_slide_and_reasserts_on_settle() {
        let _guard = SHELL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let orig_cfg = config::get();
        config::update(|c| {
            c.active_shell.clear();
            c.layout.anim_duration_ms = 350;
            c.layout.default_tab = "alpha".to_string();
            c.bindings.esc_to_close = true;
            c.bindings.vim.enabled = false;
            c.bindings.vim.start_in_normal = false;
        });

        let (mut app, _) = LilyIcedApp::new_with_descriptors(run_test_descriptors(), false);
        let main_id = Id::unique();
        app.main_window_id = Some(main_id);
        let _ = app.apply_input_region_task();

        // Close drawer cleanly and settle to 0.0
        let _ = app.update(Message::CloseDrawer);
        let mut now = Instant::now();
        app.drawer_anim_last_tick = Some(now);
        for _ in 0..25 {
            now += Duration::from_millis(20);
            let _ = app.update(Message::AnimationTick(now));
        }
        assert!(!app.drawer_open);
        assert_eq!(app.drawer_progress, 0.0);
        assert!(!app.is_animating());
        assert_eq!(app.main_keyboard_interactivity(), KeyboardInteractivity::None);

        app.run_focus_assert_count = 0;
        app.main_kb_change_count = 0;

        // Open via --tab run while closed
        let _ = app.apply_cli_command(CliCommand::Tab("run".to_string()));
        assert!(app.drawer_open);
        assert_eq!(app.active_tab, Some("run"));
        assert_eq!(app.drawer_progress, 0.0);
        assert!(app.run_focus_pending);
        assert!(app.run_focus_assert_count >= 1);
        assert_eq!(app.main_keyboard_interactivity(), KeyboardInteractivity::Exclusive);
        assert_eq!(app.main_kb_change_count, 1);

        // Early Window::Event::Focused mid-slide must NOT clear run_focus_pending prematurely
        let before_early_focus = app.run_focus_assert_count;
        let _ = app.update(Message::IcedEvent(
            Event::Window(iced::window::Event::Focused),
            main_id,
            false,
        ));
        assert!(app.main_window_focused);
        assert!(app.run_focus_assert_count > before_early_focus);
        assert!(app.run_focus_pending);

        // Mid-slide Unfocused -> Focused keeps pending intent intact
        let _ = app.update(Message::IcedEvent(
            Event::Window(iced::window::Event::Unfocused),
            main_id,
            false,
        ));
        let _ = app.update(Message::IcedEvent(
            Event::Window(iced::window::Event::Focused),
            main_id,
            false,
        ));
        assert!(app.run_focus_pending);

        // Halfway through drawer slide: still pending, no redundant KeyboardInteractivityChange
        app.drawer_anim_last_tick = Some(now);
        app.tab_anim_last_tick = Some(now);
        for _ in 0..8 {
            now += Duration::from_millis(20);
            let _ = app.update(Message::AnimationTick(now));
        }
        assert!(app.drawer_progress < 1.0);
        assert!(app.run_focus_pending);
        assert_eq!(app.main_kb_change_count, 1);

        // Finish settling: focus re-asserted on settle, flag cleared, no extra interactivity churn, 0 Hz idle
        let before_settle = app.run_focus_assert_count;
        for _ in 0..20 {
            now += Duration::from_millis(20);
            let _ = app.update(Message::AnimationTick(now));
        }
        assert_eq!(app.drawer_progress, 1.0);
        assert_eq!(app.tab_transition_progress, 1.0);
        assert!(!app.is_animating());
        assert!(!app.run_focus_pending);
        assert_eq!(app.run_focus_assert_count, before_settle + 1);
        assert_eq!(app.main_kb_change_count, 1);

        // Subsequent Unfocused -> Focused once settled must not re-assert focus
        let after_settle = app.run_focus_assert_count;
        let _ = app.update(Message::IcedEvent(
            Event::Window(iced::window::Event::Unfocused),
            main_id,
            false,
        ));
        let _ = app.update(Message::IcedEvent(
            Event::Window(iced::window::Event::Focused),
            main_id,
            false,
        ));
        assert_eq!(app.run_focus_assert_count, after_settle);

        // Closing restores KeyboardInteractivity::None
        let _ = app.update(Message::CloseDrawer);
        assert!(!app.drawer_open);
        assert!(!app.run_focus_pending);
        assert_eq!(app.main_keyboard_interactivity(), KeyboardInteractivity::None);
        assert_eq!(app.main_kb_change_count, 2);

        config::update(|c| *c = orig_cfg);
    }

    #[test]
    fn run_focus_on_settle_cancelled_by_tab_switch_close_or_popover_and_slow_compositor() {
        let _guard = SHELL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let orig_cfg = config::get();
        config::update(|c| {
            c.active_shell.clear();
            c.layout.anim_duration_ms = 350;
            c.layout.default_tab = "alpha".to_string();
            c.bindings.esc_to_close = true;
            c.bindings.vim.enabled = false;
            c.bindings.vim.start_in_normal = false;
        });

        let (mut app, _) = LilyIcedApp::new_with_descriptors(run_test_descriptors(), false);
        let main_id = Id::unique();
        app.main_window_id = Some(main_id);
        let mut now = Instant::now();

        let settle_all = |app: &mut LilyIcedApp, now: &mut Instant| {
            app.drawer_anim_last_tick = Some(*now);
            app.tab_anim_last_tick = Some(*now);
            app.detail_slide_last_tick = Some(*now);
            for _ in 0..30 {
                *now += Duration::from_millis(20);
                let _ = app.update(Message::AnimationTick(*now));
            }
        };

        // Case A: tab switch before settle cancels focus re-assertion
        let _ = app.update(Message::CloseDrawer);
        settle_all(&mut app, &mut now);
        let _ = app.apply_cli_command(CliCommand::Tab("run".to_string()));
        let _ = app.update(Message::IcedEvent(
            Event::Window(iced::window::Event::Focused),
            main_id,
            false,
        ));
        let _ = app.update(Message::SelectTab("alpha"));
        assert!(!app.run_focus_pending);
        let before_a = app.run_focus_assert_count;
        settle_all(&mut app, &mut now);
        assert_eq!(app.run_focus_assert_count, before_a);

        // Case B: closing drawer before settle cancels focus re-assertion and settles to 0 Hz
        let _ = app.update(Message::CloseDrawer);
        settle_all(&mut app, &mut now);
        let _ = app.apply_cli_command(CliCommand::Tab("run".to_string()));
        assert!(app.run_focus_pending);
        let _ = app.update(Message::CloseDrawer);
        assert!(!app.run_focus_pending);
        let before_b = app.run_focus_assert_count;
        settle_all(&mut app, &mut now);
        assert_eq!(app.run_focus_assert_count, before_b);
        assert!(!app.is_animating());

        // Case C: opening popover before settle cancels focus re-assertion
        let _ = app.apply_cli_command(CliCommand::Tab("run".to_string()));
        assert!(app.run_focus_pending);
        let _ = app.update(Message::TogglePowerMenu);
        assert!(!app.run_focus_pending);
        let before_c = app.run_focus_assert_count;
        settle_all(&mut app, &mut now);
        assert_eq!(app.run_focus_assert_count, before_c);
        let _ = app.update(Message::CloseAllPopovers);

        // Case D: drawer settles before compositor sends Window::Event::Focused
        let _ = app.update(Message::CloseDrawer);
        settle_all(&mut app, &mut now);
        let _ = app.apply_cli_command(CliCommand::Tab("run".to_string()));
        assert!(!app.main_window_focused);
        assert!(app.run_focus_pending);
        let before_d_settle = app.run_focus_assert_count;
        settle_all(&mut app, &mut now);
        assert_eq!(app.run_focus_assert_count, before_d_settle + 1);
        assert!(app.run_focus_pending);
        let _ = app.update(Message::IcedEvent(
            Event::Window(iced::window::Event::Focused),
            main_id,
            false,
        ));
        assert_eq!(app.run_focus_assert_count, before_d_settle + 2);
        assert!(!app.run_focus_pending);

        config::update(|c| *c = orig_cfg);
    }

    #[test]
    fn unpinned_popouts_and_stickies_defer_keyboard_focus_on_run_open() {
        let _guard = SHELL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let orig_cfg = config::get();
        config::update(|c| {
            c.active_shell.clear();
            c.layout.anim_duration_ms = 0;
            c.layout.default_tab = "alpha".to_string();
            c.bindings.vim.enabled = false;
            c.bindings.vim.start_in_normal = false;
        });

        let (mut app, _) = LilyIcedApp::new_with_descriptors(run_test_descriptors(), false);
        app.window_size = Size::new(1920.0, 1080.0);
        let main_id = Id::unique();
        app.main_window_id = Some(main_id);

        let sticky_win = |app: &LilyIcedApp| -> Option<Id> {
            app.windows.iter().find_map(|(&id, entry)| match &entry.kind {
                WindowKind::FloatingSurface { namespace, .. }
                    if namespace == stickies::STICKY_NAMESPACE =>
                {
                    Some(id)
                }
                _ => None,
            })
        };

        // Spawn an unpinned tab popout and an unpinned sticky note, then close dashboard
        let _ = app.update(Message::Stickies(StickiesMsg::DashboardOpen(true)));
        let _ = app.update(Message::ContextPopoutTab("alpha"));
        let _ = app.update(Message::Stickies(StickiesMsg::NewSticky));
        assert!(app.tab_popouts.get(&"alpha").and_then(|r| r.window_id).is_some());
        assert!(sticky_win(&app).is_some());

        let _ = app.update(Message::CloseDrawer);
        assert_eq!(app.tab_popouts.get(&"alpha").and_then(|r| r.window_id), None);
        assert!(sticky_win(&app).is_none());

        // Reopening onto --tab run remaps both, deferring their keyboard interactivity
        let _ = app.apply_cli_command(CliCommand::Tab("run".to_string()));
        let pop_id = app
            .tab_popouts
            .get(&"alpha")
            .and_then(|r| r.window_id)
            .expect("unpinned popout should remap on open");
        let sticky_id = sticky_win(&app).expect("unpinned sticky should remap on open");
        assert!(app.deferred_popout_keyboard_ids.contains(&pop_id));
        assert!(app.deferred_popout_keyboard_ids.contains(&sticky_id));

        // Pressing a deferred secondary surface promotes it and clears run_focus_pending
        app.run_focus_pending = true;
        let _ = app.update(Message::SecondarySurfacePressed(sticky_id));
        assert!(!app.deferred_popout_keyboard_ids.contains(&sticky_id));
        assert!(!app.run_focus_pending);
        assert!(app.deferred_popout_keyboard_ids.contains(&pop_id));

        // Switching away from Run flushes remaining deferred surfaces back to OnDemand
        let _ = app.update(Message::SelectTab("alpha"));
        assert!(app.deferred_popout_keyboard_ids.is_empty());

        config::update(|c| *c = orig_cfg);
    }

    #[test]
    fn slide_offset_tag_is_stateless_for_tree_stability() {
        use iced::advanced::Widget;
        let a = SlideOffset::new(0.0, 0.0, StyledFrame::new(text("x"))).opacity(1.0);
        let b = SlideOffset::new(10.0, 0.0, container(text("x"))).opacity(0.25);
        assert_eq!(
            Widget::<Message, iced::Theme, iced::Renderer>::tag(&a),
            iced::advanced::widget::tree::Tag::stateless()
        );
        assert_eq!(
            Widget::<Message, iced::Theme, iced::Renderer>::tag(&b),
            iced::advanced::widget::tree::Tag::stateless()
        );
    }
}
