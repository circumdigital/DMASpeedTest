#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod backdrop;
mod i18n;
mod runtime;
#[cfg(windows)]
mod single_instance;
#[cfg(windows)]
mod symbols;

use dma_bench::{Algorithm, Mode, Stats};
use gpui::{
    App, Bounds, Context, FocusHandle, TitlebarOptions, Window, WindowBackgroundAppearance,
    WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

const MODES: [Mode; 4] = [Mode::Full, Mode::Speed, Mode::Throughput, Mode::Stress];
const TEST_SECONDS: [u64; 5] = [10, 30, 60, 300, 600];
const FULL_SPEED_SECONDS: u64 = 5;
const FULL_STRESS_SECONDS: u64 = 10;
const MAPLE_MONO: &str = "Maple Mono NF CN";
const BACKGROUND_OPACITY: f32 = 0.30;
const STARTUP_PAINT_DELAY: Duration = Duration::from_millis(250);
const COMPACT_NAV_WIDTH: f32 = 840.0;
const SIDEBAR_WIDTH: f32 = 216.0;
const WIDE_SIDEBAR_WIDTH: f32 = 232.0;
use ely_core::{
    buttons::{Button, ButtonVariant, IconButton},
    forms::{Checkbox, Switch},
    layout::Card,
    motion::ProgressBar,
    primitives::{FocusScope, Icon, IconName},
    theme::{ActiveTheme, Mode as ThemeMode, Palette, Theme},
    typography::Caption,
};
use i18n::{Locale, Message};
use runtime::{Installed, Preferences, Progress, Runtime};

enum UpdateEvent {
    Progress(Progress),
    Done(Result<Installed, String>),
}

enum Event {
    Connected(Result<(), String>),
    #[cfg(windows)]
    SymbolProgress(symbols::Progress),
    #[cfg(windows)]
    SymbolsReady(Result<bool, String>),
    Stats(Stats),
    Done(Result<bool, String>),
}

enum Startup {
    Resources,
    Dependencies,
    Connecting,
    CheckingSymbols,
    Downloading { received: u64, total: Option<u64> },
    SavingSymbols,
}

impl Startup {
    fn display(
        &self,
        locale: Locale,
        update_status: &Message,
        update_progress: Option<f32>,
    ) -> (String, Option<f32>) {
        let key = match self {
            Self::Resources => "loading_resources",
            Self::Dependencies => return (update_status.render(locale), update_progress),
            Self::Connecting => "connecting_device",
            Self::CheckingSymbols => "checking_symbols",
            Self::Downloading {
                received,
                total: Some(total),
            } if *total > 0 => {
                let ratio = (*received as f32 / *total as f32).clamp(0.0, 1.0);
                return (
                    locale.format(
                        "symbol_progress",
                        &[
                            ("percent", format!("{:.0}", ratio * 100.0)),
                            ("received", format!("{:.2}", *received as f64 / 1048576.0)),
                            ("total", format!("{:.2}", *total as f64 / 1048576.0)),
                        ],
                    ),
                    Some(ratio),
                );
            }
            Self::Downloading { received, .. } if *received > 0 => {
                return (
                    locale.format(
                        "symbol_received",
                        &[("received", format!("{:.2}", *received as f64 / 1048576.0))],
                    ),
                    None,
                );
            }
            Self::Downloading { .. } => "symbol_server",
            Self::SavingSymbols => return (locale.text("saving_symbols").into(), Some(1.0)),
        };
        (locale.text(key).into(), None)
    }
}

struct TestRequest {
    mode: Mode,
    algorithm: Algorithm,
    speed: Duration,
    stress: Duration,
    stop: Arc<AtomicBool>,
}

struct Dashboard {
    mode: Mode,
    speed_duration: usize,
    duration: usize,
    algorithm: usize,
    runtime: Option<Runtime>,
    preferences: Preferences,
    installed: Option<Installed>,
    settings: bool,
    update_status: Message,
    update_progress: Option<f32>,
    updating: bool,
    focus: FocusHandle,
    stop: Option<Arc<AtomicBool>>,
    commands: Option<mpsc::Sender<TestRequest>>,
    worker: Option<std::thread::JoinHandle<()>>,
    connected: bool,
    startup: Option<Startup>,
    first_frame: bool,
    connection_pending: bool,
    active_dll: Option<std::path::PathBuf>,
    status: Message,
    results: Vec<Stats>,
    logs: Vec<String>,
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        self.disconnect();
    }
}

impl Dashboard {
    fn disconnect(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
        self.connected = false;
        self.startup = None;
        self.connection_pending = false;
        self.active_dll = None;
        self.commands.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
    fn new(
        runtime: Option<Runtime>,
        preferences: Preferences,
        logs: Vec<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let dashboard = Self {
            mode: Mode::Full,
            speed_duration: 0,
            duration: 0,
            algorithm: 0,
            stop: None,
            commands: None,
            worker: None,
            connected: false,
            startup: Some(Startup::Resources),
            first_frame: true,
            connection_pending: false,
            active_dll: None,
            status: Message::Text("ready"),
            results: Vec::new(),
            logs,
            runtime,
            preferences,
            installed: None,
            settings: false,
            update_status: Message::Text("ready"),
            update_progress: None,
            updating: false,
            focus: cx.focus_handle(),
        };
        cx.on_app_quit(|this, _| {
            this.disconnect();
            std::future::ready(())
        })
        .detach();
        dashboard
    }

    fn initialize(&mut self, cx: &mut Context<Self>) {
        if let Some(runtime) = &self.runtime {
            self.installed = runtime.installed();
        }
        if self.installed.is_some() || self.runtime.is_none() {
            self.connect(cx);
        }
        if self.runtime.is_some() && (self.installed.is_none() || self.preferences.auto_update) {
            if self.installed.is_none() {
                self.startup = Some(Startup::Dependencies);
            }
            self.update_dependencies(cx);
        }
        cx.notify();
    }

    fn update_dependencies(&mut self, cx: &mut Context<Self>) {
        if self.updating || self.stop.is_some() {
            return;
        }
        let Some(runtime) = self.runtime.clone() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        if let Err(error) = std::thread::Builder::new()
            .name("memprocfs-update".into())
            .spawn(move || {
                let result = runtime.update(|progress| {
                    let _ = tx.send(UpdateEvent::Progress(progress));
                });
                let _ = tx.send(UpdateEvent::Done(result.map_err(|error| error.to_string())));
            })
        {
            self.update_status = Message::Value("update_worker_failed", "error", error.to_string());
            if matches!(self.startup, Some(Startup::Dependencies)) {
                self.connect(cx);
            }
            cx.notify();
            return;
        }
        self.updating = true;
        self.update_progress = None;
        self.update_status = Message::Text("update_checking");
        cx.notify();
        let timer = cx.background_executor().clone();
        cx.spawn(async move |view, cx| {
            loop {
                timer.timer(Duration::from_millis(80)).await;
                if !view
                    .update(cx, |this, cx| {
                        let mut changed = false;
                        loop {
                            match rx.try_recv() {
                                Ok(UpdateEvent::Progress(progress)) => {
                                    changed = true;
                                    match progress {
                                        Progress::Checking => {
                                            this.update_status = Message::Text("update_checking")
                                        }
                                        Progress::Downloading { received, total } => {
                                            let ratio = received as f32 / total as f32;
                                            if received == 0
                                                || ratio >= this.update_progress.unwrap_or(0.0)
                                            {
                                                this.update_progress = Some(ratio);
                                                this.update_status = Message::Value(
                                                    "update_downloading",
                                                    "percent",
                                                    format!("{:.0}", ratio * 100.0),
                                                );
                                            }
                                        }
                                        Progress::Installing => {
                                            this.update_progress = None;
                                            this.update_status = Message::Text("update_installing");
                                        }
                                    }
                                }
                                Ok(UpdateEvent::Done(result)) => {
                                    match result {
                                        Ok(installed) => {
                                            let key = if this
                                                .active_dll
                                                .as_ref()
                                                .is_some_and(|dll| dll != &installed.dll)
                                            {
                                                "update_ready_restart"
                                            } else {
                                                "update_ready"
                                            };
                                            this.update_status = Message::Value(
                                                key,
                                                "version",
                                                installed.version.clone().unwrap_or_default(),
                                            );
                                            this.installed = Some(installed);
                                        }
                                        Err(error) => {
                                            this.update_status = Message::Value(
                                                "update_failed",
                                                "error",
                                                error.to_string(),
                                            )
                                        }
                                    }
                                    this.updating = false;
                                    this.update_progress = None;
                                    if this.commands.is_none() {
                                        this.connect(cx);
                                    }
                                    changed = true;
                                    break;
                                }
                                Err(mpsc::TryRecvError::Empty) => break,
                                Err(mpsc::TryRecvError::Disconnected) => {
                                    this.updating = false;
                                    this.update_progress = None;
                                    this.update_status = Message::Text("update_worker_exited");
                                    if this.commands.is_none() {
                                        this.connect(cx);
                                    }
                                    changed = true;
                                    break;
                                }
                            }
                        }
                        if changed {
                            cx.notify();
                        }
                        this.updating
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn settings_page(&self, stack_actions: bool, cx: &Context<Self>) -> Card {
        let locale = self.preferences.locale;
        let version = self
            .installed
            .as_ref()
            .map(|installed| {
                installed
                    .version
                    .as_deref()
                    .unwrap_or_else(|| locale.text("local_dll"))
            })
            .unwrap_or(locale.text("dll_missing"));
        let change = cx.listener(|this, on, _, cx| {
            let preferences = Preferences {
                auto_update: *on,
                ..this.preferences
            };
            if let Some(runtime) = &this.runtime {
                match runtime.save_preferences(&preferences) {
                    Ok(()) => this.preferences = preferences,
                    Err(error) => {
                        this.update_status =
                            Message::Value("settings_save_failed", "error", error.to_string())
                    }
                }
            }
            cx.notify();
        });
        let toggle = Switch::new("startup-update", self.preferences.auto_update)
            .label(locale.text("auto_update"))
            .disabled(self.runtime.is_none())
            .on_change(move |on, window, app| change(&on, window, app));
        let refresh = Button::new("update-now", locale.text("check_update"))
            .primary()
            .loading(self.updating)
            .disabled(self.stop.is_some() || self.runtime.is_none())
            .on_click(cx.listener(|this, _, _, cx| this.update_dependencies(cx)));
        let mut languages = div().flex().flex_wrap().gap_2();
        for (index, (language, label)) in Locale::ALL.into_iter().enumerate() {
            let select = cx.listener(move |this, _: &(), window, cx| {
                let preferences = Preferences {
                    locale: language,
                    ..this.preferences
                };
                this.preferences = preferences;
                if let Some(runtime) = &this.runtime
                    && let Err(error) = runtime.save_preferences(&preferences)
                {
                    this.update_status =
                        Message::Value("settings_save_failed", "error", error.to_string());
                }
                window.set_window_title(language.text("app_title"));
                cx.notify();
            });
            languages = languages.child(choice(
                ("language", index),
                locale.text(label),
                language == locale,
                false,
                move |window, cx| select(&(), window, cx),
            ));
        }
        let version = locale.format("current_version", &[("version", version.to_owned())]);
        let header = panel_header("MemProcFS", Some(version), refresh, stack_actions, cx);
        Card::new()
            .child(header)
            .child(field(locale.text("language"), languages))
            .child(toggle)
            .child(wrapped_caption(self.update_status.render(locale)))
            .when_some(self.update_progress, |card, ratio| {
                card.child(ProgressBar::new("download-progress", ratio))
            })
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        if self.commands.is_some() || matches!(self.startup, Some(Startup::Connecting)) {
            return;
        }
        if self.installed.is_some() {
            self.startup = Some(Startup::Connecting);
            self.status = Message::Text("dma_connecting");
            self.connection_pending = true;
            cx.notify();
        } else {
            self.startup = None;
            self.status = Message::Text("dma_init_failed");
            self.logs
                .push("[FAIL] DMA Initialization: required DLLs are unavailable".into());
            cx.notify();
        }
    }

    fn open_connection(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.startup, Some(Startup::Connecting)) || self.commands.is_some() {
            return;
        }
        let Some(installed) = &self.installed else {
            self.startup = None;
            self.status = Message::Text("dma_init_failed");
            self.logs
                .push("[FAIL] DMA Initialization: required DLLs are unavailable".into());
            cx.notify();
            return;
        };
        let dll = installed.dll.clone();
        let worker_dll = dll.clone();
        let (commands, requests) = mpsc::channel::<TestRequest>();
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("dma-connection".into())
            .spawn(move || {
                #[cfg(windows)]
                {
                    let mut connection = match dma_bench::Connection::open(&worker_dll) {
                        Ok(connection) => connection,
                        Err(error) => {
                            let _ = tx.send(Event::Connected(Err(error)));
                            return;
                        }
                    };
                    if tx.send(Event::Connected(Ok(()))).is_err() {
                        return;
                    }
                    match symbols::kernel_key(
                        &worker_dll.with_file_name("vmm.dll"),
                        &connection.existing_device(),
                    ) {
                        Ok(key) => {
                            let symbol_events = tx.clone();
                            let download = std::thread::Builder::new()
                                .name("kernel-symbols".into())
                                .spawn(move || {
                                    let result = symbols::prepare(&key, |progress| {
                                        let _ = symbol_events.send(Event::SymbolProgress(progress));
                                    });
                                    let _ = symbol_events.send(Event::SymbolsReady(
                                        result.map_err(|error| error.to_string()),
                                    ));
                                });
                            if let Err(error) = download {
                                let _ = tx.send(Event::SymbolsReady(Err(error.to_string())));
                            }
                        }
                        Err(error) => {
                            let _ = tx.send(Event::SymbolsReady(Err(error.to_string())));
                        }
                    }
                    for request in requests {
                        if request.stop.load(Ordering::Relaxed) {
                            let _ = tx.send(Event::Done(Ok(false)));
                            continue;
                        }
                        let result = connection.run(
                            request.mode,
                            request.algorithm,
                            request.speed,
                            request.stress,
                            &request.stop,
                            |stats| {
                                let _ = tx.send(Event::Stats(stats));
                            },
                        );
                        if tx.send(Event::Done(result)).is_err() {
                            break;
                        }
                    }
                }
                #[cfg(not(windows))]
                {
                    let _ = (worker_dll, requests);
                    let _ = tx.send(Event::Connected(Err("DMA requires Windows".into())));
                }
            });
        match worker {
            Ok(worker) => {
                self.worker = Some(worker);
                self.commands = Some(commands);
                self.active_dll = Some(dll);
                self.logs.push("[i] Initializing DMA...".into());
            }
            Err(error) => {
                self.startup = None;
                self.status = Message::Text("dma_init_failed");
                self.logs
                    .push(format!("[FAIL] DMA Initialization: {error}"));
                cx.notify();
                return;
            }
        }
        cx.notify();
        let timer = cx.background_executor().clone();
        cx.spawn(async move |view, cx| {
            loop {
                timer.timer(Duration::from_millis(80)).await;
                let mut active = true;
                let mut changed = false;
                if view
                    .update(cx, |this, cx| {
                        loop {
                            match rx.try_recv() {
                                Ok(Event::Connected(result)) => {
                                    match result {
                                        Ok(()) => {
                                            this.connected = true;
                                            this.startup = Some(Startup::CheckingSymbols);
                                            this.status = Message::Text("dma_connected");
                                            this.logs.push("[OK] DMA Initialization".into());
                                        }
                                        Err(error) => {
                                            this.disconnect();
                                            this.status = Message::Text("dma_init_failed");
                                            this.logs.push(format!(
                                                "[FAIL] DMA Initialization: {error}"
                                            ));
                                            active = false;
                                        }
                                    }
                                    changed = true;
                                    if !active {
                                        break;
                                    }
                                }
                                #[cfg(windows)]
                                Ok(Event::SymbolProgress(progress)) => {
                                    match progress {
                                        symbols::Progress::Starting => {
                                            this.logs.push("[i] Downloading ntkrnlmp.pdb...".into());
                                            this.startup = Some(Startup::Downloading { received: 0, total: None });
                                        }
                                        symbols::Progress::Downloading { received, total } => {
                                            if !matches!(this.startup, Some(Startup::Downloading { received: previous, .. }) if previous > received) {
                                                this.startup = Some(Startup::Downloading { received, total });
                                            }
                                        }
                                        symbols::Progress::Saving => this.startup = Some(Startup::SavingSymbols),
                                    }
                                    changed = true;
                                }
                                #[cfg(windows)]
                                Ok(Event::SymbolsReady(result)) => {
                                    this.startup = None;
                                    match result {
                                        Ok(true) => this.logs.push("[OK] ntkrnlmp.pdb downloaded".into()),
                                        Ok(false) => this.logs.push("[OK] ntkrnlmp.pdb found in cache".into()),
                                        Err(error) => this.logs.push(format!("[WARN] Kernel symbols unavailable: {error}")),
                                    }
                                    changed = true;
                                }
                                Ok(Event::Stats(stats)) => {
                                    this.record_stats(&stats);
                                    let mode = stats.mode;
                                    if this
                                        .results
                                        .last()
                                        .is_some_and(|last| last.mode == stats.mode)
                                    {
                                        *this.results.last_mut().unwrap() = stats;
                                    } else {
                                        this.results.push(stats);
                                    }
                                    if !this
                                        .stop
                                        .as_ref()
                                        .is_some_and(|flag| flag.load(Ordering::Relaxed))
                                    {
                                        this.status = Message::Running(mode);
                                    }
                                    changed = true;
                                }
                                Ok(Event::Done(result)) => {
                                    this.stop = None;
                                    match &result {
                                        Err(error) => this.logs.push(format!("[FAIL] {error}")),
                                        Ok(false) => this.logs.push("[i] Test cancelled".into()),
                                        Ok(true) if this.mode == Mode::Full => {
                                            let passed = this
                                                .results
                                                .iter()
                                                .all(|stats| stats.passed > 0 && stats.failed == 0);
                                            this.logs.push(format!(
                                                "[i] Overall Test Result: {}",
                                                if passed { "[OK]" } else { "[FAIL]" }
                                            ));
                                        }
                                        Ok(true) => {}
                                    }
                                    this.status = match result {
                                        Ok(true)
                                            if this
                                                .results
                                                .iter()
                                                .any(|stats| stats.failed > 0) =>
                                        {
                                            Message::Text("test_read_failures")
                                        }
                                        Ok(true) => Message::Text("test_complete"),
                                        Ok(false) => Message::Text("test_cancelled"),
                                        Err(error) => Message::Value("test_failed", "error", error.to_string()),
                                    };
                                    changed = true;
                                }
                                Err(mpsc::TryRecvError::Empty) => break,
                                Err(mpsc::TryRecvError::Disconnected) => {
                                    this.stop = None;
                                    this.disconnect();
                                    this.status = Message::Text("connection_worker_exited");
                                    this.logs
                                        .push("[FAIL] Test worker exited unexpectedly".into());
                                    active = false;
                                    changed = true;
                                    break;
                                }
                            }
                        }
                        if changed {
                            cx.notify();
                        }
                    })
                    .is_err()
                    || !active
                {
                    break;
                }
            }
        })
        .detach();
    }
    fn test_durations(&self) -> (u64, u64) {
        if self.mode == Mode::Full {
            (FULL_SPEED_SECONDS, FULL_STRESS_SECONDS)
        } else {
            (
                TEST_SECONDS[self.speed_duration],
                TEST_SECONDS[self.duration],
            )
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.startup.is_some() || self.updating || !self.connected || self.stop.is_some() {
            return;
        }
        let Some(commands) = &self.commands else {
            return;
        };
        let stop = Arc::new(AtomicBool::new(false));
        let (speed_seconds, stress_seconds) = self.test_durations();
        let request = TestRequest {
            mode: self.mode,
            algorithm: Algorithm::ALL[self.algorithm],
            speed: Duration::from_secs(speed_seconds),
            stress: Duration::from_secs(stress_seconds),
            stop: stop.clone(),
        };
        if commands.send(request).is_err() {
            self.disconnect();
            self.status = Message::Text("dma_disconnected");
            self.logs
                .push("[FAIL] DMA connection is unavailable".into());
        } else {
            self.stop = Some(stop);
            self.results.clear();
            self.status = Message::Text("test_preparing");
        }
        cx.notify();
    }
}

fn apply_dark_theme(cx: &mut App) {
    let mut palette = Palette::dark(false);
    palette.bg = rgb(0x09090b).into();
    palette.glass = palette.bg.alpha(BACKGROUND_OPACITY);
    palette.surface = gpui::rgba(0xffffff04).into();
    palette.sunken = gpui::rgba(0x00000008).into();
    palette.overlay = gpui::rgba(0x18181bf5).into();
    palette.hover = gpui::rgba(0xffffff0f).into();
    palette.active = gpui::rgba(0xffffff1a).into();
    palette.border = gpui::rgba(0xffffff14).into();
    palette.border_strong = gpui::rgba(0xffffff26).into();
    palette.fg = rgb(0xfafafa).into();
    palette.fg_muted = rgb(0xa1a1aa).into();
    palette.fg_subtle = palette.fg_muted;
    palette.accent = rgb(0xf4f4f5).into();
    palette.accent_hover = rgb(0xd4d4d8).into();
    palette.on_accent = rgb(0x18181b).into();
    palette.focus = rgb(0x71717a).into();
    Theme::set_palette(ThemeMode::Dark, Some(palette), cx);
    Theme::set_mode_now(ThemeMode::Dark, cx);
}

fn choice(
    id: (&'static str, usize),
    label: impl Into<gpui::SharedString>,
    selected: bool,
    disabled: bool,
    select: impl Fn(&mut Window, &mut App) + 'static,
) -> Checkbox {
    Checkbox::new(id, selected)
        .label(label)
        .disabled(disabled)
        .on_change(move |checked, window, cx| {
            if checked {
                select(window, cx);
            }
        })
}

fn metric(label: &'static str, value: String) -> Card {
    Card::new()
        .min_w_0()
        .whitespace_normal()
        .child(wrapped_caption(label))
        .child(
            div()
                .text_xl()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(value),
        )
}

fn wrapped_caption(text: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .w_full()
        .min_w_0()
        .whitespace_normal()
        .child(Caption::new(text))
}

fn panel_header(
    title: &'static str,
    description: Option<String>,
    action: Button,
    stack: bool,
    cx: &App,
) -> gpui::Div {
    div()
        .flex()
        .min_w_0()
        .gap_3()
        .when(stack, |row| row.flex_col().items_start())
        .when(!stack, |row| row.items_start().justify_between())
        .child(
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(cx.theme().colors.fg)
                        .child(title),
                )
                .children(description.map(wrapped_caption)),
        )
        .child(div().flex_shrink_0().child(action))
}

fn field(label: &'static str, controls: gpui::Div) -> gpui::Div {
    div()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(label),
        )
        .child(controls)
}

impl Dashboard {
    fn controls(&self, stack_actions: bool, cx: &Context<Self>) -> Card {
        let locale = self.preferences.locale;
        let locked = self.startup.is_some() || self.stop.is_some() || self.updating;
        let mut modes = div().flex().flex_wrap().gap_2();
        for (index, mode) in MODES.into_iter().enumerate() {
            modes = modes.child({
                let select = cx.listener(move |this, _: &(), _, cx| {
                    this.mode = mode;
                    cx.notify();
                });
                choice(
                    ("mode", index),
                    locale.mode(mode),
                    self.mode == mode,
                    locked,
                    move |window, cx| select(&(), window, cx),
                )
            });
        }
        let mut algorithms = div().flex().flex_wrap().gap_2();
        for (index, algorithm) in Algorithm::ALL.into_iter().enumerate() {
            algorithms = algorithms.child({
                let select = cx.listener(move |this, _: &(), _, cx| {
                    this.algorithm = index;
                    cx.notify();
                });
                choice(
                    ("algorithm", index),
                    locale.algorithm(algorithm),
                    self.algorithm == index,
                    locked,
                    move |window, cx| select(&(), window, cx),
                )
            });
        }
        let action = if let Some(stop) = &self.stop {
            let cancelling = stop.load(Ordering::Relaxed);
            Button::new(
                "cancel",
                if cancelling {
                    locale.text("test_stopping")
                } else {
                    locale.text("stop_test")
                },
            )
            .icon(IconName::Square)
            .variant(ButtonVariant::Outline)
            .disabled(cancelling)
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(stop) = &this.stop {
                    stop.store(true, Ordering::Relaxed);
                    this.status = Message::Text("waiting_for_read");
                    cx.notify();
                }
            }))
        } else if !self.connected
            && self.commands.is_none()
            && self.installed.is_some()
            && !self.updating
        {
            Button::new("retry-dma", locale.text("retry_connection"))
                .primary()
                .on_click(cx.listener(|this, _, _, cx| this.connect(cx)))
        } else {
            Button::new("start", locale.text("start_test"))
                .primary()
                .icon(IconName::Play)
                .disabled(self.startup.is_some() || self.updating || !self.connected)
                .on_click(cx.listener(|this, _, _, cx| this.start(cx)))
        };
        let mut card = Card::new()
            .child(panel_header(
                locale.text("test_configuration"),
                None,
                action,
                stack_actions,
                cx,
            ))
            .child(field(locale.text("test_type"), modes))
            .child(field(locale.text("fpga_algorithm"), algorithms));
        for (mode, id, label, selected) in [
            (
                Mode::Speed,
                "speed-duration",
                locale.text("speed_duration"),
                self.speed_duration,
            ),
            (
                Mode::Stress,
                "stress-duration",
                locale.text("stress_duration"),
                self.duration,
            ),
        ] {
            if self.mode != mode {
                continue;
            }
            let mut durations = div().flex().flex_wrap().gap_2();
            for (index, seconds) in TEST_SECONDS.into_iter().enumerate() {
                durations = durations.child({
                    let select = cx.listener(move |this, _: &(), _, cx| {
                        if mode == Mode::Speed {
                            this.speed_duration = index;
                        } else {
                            this.duration = index;
                        }
                        cx.notify();
                    });
                    choice(
                        (id, index),
                        locale.format("seconds", &[("seconds", seconds.to_string())]),
                        selected == index,
                        locked,
                        move |window, cx| select(&(), window, cx),
                    )
                });
            }
            card = card.child(field(label, durations));
            if mode == Mode::Stress {
                card = card.child(wrapped_caption(locale.text("stress_description")));
            }
        }
        card
    }

    fn record_stats(&mut self, stats: &Stats) {
        let previous = self.results.last().filter(|last| last.mode == stats.mode);
        if previous.is_none() {
            let (speed_seconds, stress_seconds) = self.test_durations();
            if self.results.is_empty() {
                self.logs.push("[OK] Memory Map".into());
            }
            let line = match stats.mode {
                Mode::Speed => format!("[i] Running Speed Test for {} seconds...", speed_seconds),
                Mode::Throughput => format!(
                    "[i] Running Throughput Test on {} pages (this may take a moment)..",
                    stats.planned_pages
                ),
                Mode::Stress => {
                    format!("[i] Running Stress Test for {} seconds...", stress_seconds)
                }
                Mode::Full => return,
            };
            self.logs.push(line);
        }
        let logged_samples = previous.map_or(0, |last| last.speed_samples.len());
        for pages in stats.speed_samples.iter().skip(logged_samples) {
            self.logs.push(format!("[i] {pages}"));
        }
        if stats.finished {
            let status = if stats.failed == 0 && stats.passed > 0 {
                "OK"
            } else {
                "FAIL"
            };
            let test = match stats.mode {
                Mode::Speed => "Speed Test",
                Mode::Throughput => "Throughput Test",
                Mode::Stress => "Stress Test",
                Mode::Full => return,
            };
            if stats.mode == Mode::Stress {
                self.logs.push(format!("[i] Test Result: [{status}]"));
            }
            self.logs.push(format!("[{status}] {test}"));
        }
    }

    fn log_panel(&self, cx: &Context<Self>) -> gpui::Div {
        let locale = self.preferences.locale;
        let palette = &cx.theme().colors;
        let mut log = div()
            .id("test-log")
            .flex_1()
            .min_h(px(120.0))
            .w_full()
            .min_w_0()
            .overflow_y_scroll()
            .whitespace_normal()
            .rounded_md()
            .border_1()
            .border_color(palette.border)
            .bg(palette.sunken)
            .px_3()
            .py_2()
            .text_xs()
            .font_family(cx.theme().mono_family.clone());
        if self.logs.is_empty() {
            log = log.child(Caption::new(locale.text("log_empty")));
        }
        for line in &self.logs {
            let color = if line.starts_with("[OK]") {
                palette.success
            } else if line.starts_with("[WARN]") {
                palette.warning
            } else if line.starts_with("[FAIL]") {
                palette.danger
            } else {
                palette.fg
            };
            log = log.child(
                div()
                    .w_full()
                    .min_w_0()
                    .py_1()
                    .text_color(color)
                    .child(line.clone()),
            );
        }
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(200.0))
            .gap_3()
            .p_5()
            .rounded_lg()
            .border_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(locale.text("test_log")),
            )
            .child(log)
    }
}

fn speed_average(stats: &Stats) -> Option<f64> {
    (stats.finished && !stats.speed_samples.is_empty())
        .then(|| stats.speed_samples.iter().sum::<u64>() as f64 / stats.speed_samples.len() as f64)
}

impl Render for Dashboard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = self.preferences.locale;
        if std::mem::take(&mut self.first_frame) {
            after_progress_frame(window, cx, Self::initialize);
        }
        if std::mem::take(&mut self.connection_pending) {
            after_progress_frame(window, cx, Self::open_connection);
        }
        let palette = cx.theme().colors.clone();
        let viewport = window.viewport_size();
        let compact_nav = viewport.width < px(COMPACT_NAV_WIDTH);
        let sidebar_width = if viewport.width >= px(1120.0) {
            px(WIDE_SIDEBAR_WIDTH)
        } else {
            px(SIDEBAR_WIDTH)
        };
        let content_width = if compact_nav {
            viewport.width - px(24.0)
        } else {
            viewport.width - sidebar_width - px(40.0)
        };
        let stack_actions = content_width < px(540.0);
        let mut navigation = div()
            .flex_shrink_0()
            .bg(palette.surface)
            .border_color(palette.border)
            .flex()
            .gap_2()
            .p_3()
            .when(compact_nav, |nav| nav.w_full().border_b_1().flex_col())
            .when(!compact_nav, |nav| {
                nav.w(sidebar_width).h_full().border_r_1().flex_col()
            })
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .when(compact_nav, |brand| brand.py_1())
                    .when(!compact_nav, |brand| brand.py_3())
                    .child(div().flex_shrink_0().child(Icon::new(IconName::Cpu)))
                    .child(
                        div()
                            .min_w_0()
                            .whitespace_normal()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(locale.text("app_title")),
                    ),
            );
        let mut navigation_links = div()
            .min_w_0()
            .gap_2()
            .when(compact_nav, |links| links.grid().grid_cols(2))
            .when(!compact_nav, |links| links.flex().flex_col());
        for (settings, key, icon) in [
            (false, "overview", IconName::Gauge),
            (true, "settings", IconName::Settings),
        ] {
            let variant = if self.settings == settings {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Ghost
            };
            let button = Button::new(key, locale.text(key))
                .icon(icon)
                .variant(variant)
                .full_width()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.settings = settings;
                    cx.notify();
                }));
            navigation_links = navigation_links.child(button);
        }
        navigation = navigation.child(navigation_links);
        let title = if self.settings {
            locale.text("settings")
        } else {
            locale.text("overview")
        };
        let mut content = div()
            .id(if self.settings {
                "settings-page"
            } else {
                "overview-page"
            })
            .size_full()
            .min_w_0()
            .min_h_0()
            .whitespace_normal()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_4()
            .when(compact_nav, |page| page.p_3())
            .when(!compact_nav, |page| page.p_5())
            .child(
                div()
                    .text_2xl()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(title),
            );
        if self.settings {
            content = content.child(self.settings_page(stack_actions, cx));
        } else {
            let installed = self.installed.is_some();
            let status = if self.updating || !installed {
                &self.update_status
            } else {
                &self.status
            };
            let state = if self.updating {
                locale.text("updating")
            } else if self.connected {
                locale.text("dma_connected")
            } else if self.commands.is_some() {
                locale.text("dma_initializing")
            } else if installed {
                locale.text("dma_not_connected")
            } else {
                locale.text("dll_missing")
            };
            let mut header = div()
                .flex()
                .min_w_0()
                .gap_2()
                .when(stack_actions, |row| row.flex_col().items_start())
                .when(!stack_actions, |row| row.items_center())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(wrapped_caption(status.render(locale))),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .rounded_full()
                        .border_1()
                        .border_color(palette.border_strong)
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(palette.fg_muted)
                        .child(state),
                );
            if let Some(ratio) = self.update_progress {
                header = header.child(
                    div()
                        .w(px(100.0))
                        .flex_shrink_0()
                        .child(ProgressBar::new("overview-download", ratio)),
                );
            }
            let speed = self.results.iter().find(|stats| stats.mode == Mode::Speed);
            let scatter = self
                .results
                .iter()
                .find(|stats| stats.mode == Mode::Throughput);
            let stress = self.results.iter().find(|stats| stats.mode == Mode::Stress);
            let average = speed.and_then(speed_average).map(|value| {
                locale.format("pages_per_second", &[("value", format!("{value:.2}"))])
            });
            let throughput = scatter
                .filter(|stats| stats.elapsed > Duration::ZERO)
                .map(|stats| format!("{:.2} MB/s", stats.mb_per_sec()));
            let columns = if self.mode != Mode::Full || content_width < px(440.0) {
                1
            } else if content_width < px(690.0) {
                2
            } else {
                3
            };
            let mut metrics = div().grid().grid_cols(columns).min_w_0().gap_3();
            if matches!(self.mode, Mode::Full | Mode::Speed) {
                metrics = metrics.child(metric(
                    locale.text("speed_metric"),
                    average.unwrap_or_else(|| "—".into()),
                ));
            }
            if matches!(self.mode, Mode::Full | Mode::Throughput) {
                metrics = metrics.child(metric(
                    locale.text("throughput_metric"),
                    throughput.unwrap_or_else(|| "—".into()),
                ));
            }
            if matches!(self.mode, Mode::Full | Mode::Stress) {
                metrics = metrics.child(metric(
                    locale.text("stress_metric"),
                    stress
                        .map(|stats| stats.failed.to_string())
                        .unwrap_or_else(|| "—".into()),
                ));
            }
            content = content
                .child(header)
                .child(metrics)
                .child(self.controls(stack_actions, cx))
                .child(self.log_panel(cx));
        }
        FocusScope::new(&self.focus)
            .root()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .font_family(cx.theme().font_family.clone())
            .bg(palette.glass)
            .text_color(palette.fg)
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .h(px(40.0))
                    .items_center()
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        ely_core::shell::drag_region("window-title", window, cx)
                            .flex_1()
                            .h_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_4()
                            .text_xs()
                            .child(Icon::new(IconName::Cpu))
                            .child(locale.text("app_title")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .occlude()
                            .child(
                                IconButton::new("minimize-window", IconName::Minus)
                                    .tooltip(locale.text("window_minimize"))
                                    .on_click(|_, window, _| window.minimize_window()),
                            )
                            .child(
                                IconButton::new("close-window", IconName::X)
                                    .tooltip(locale.text("window_close"))
                                    .on_click(|_, window, _| window.remove_window()),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .when(compact_nav, |layout| layout.flex_col())
                    .child(navigation)
                    .child(div().flex_1().min_w_0().min_h_0().child(content)),
            )
            .children(self.startup.as_ref().map(|startup| {
                let (description, progress) =
                    startup.display(locale, &self.update_status, self.update_progress);
                let bar = match progress {
                    Some(progress) => ProgressBar::new("startup-progress", progress),
                    None => ProgressBar::indeterminate("startup-progress"),
                };
                div()
                    .id("startup-overlay")
                    .absolute()
                    .inset_0()
                    .top(px(40.0))
                    .occlude()
                    .bg(gpui::rgba(0x000000a6))
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_4()
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .max_w(px(470.0))
                            .flex()
                            .flex_col()
                            .gap_3()
                            .p_5()
                            .rounded_lg()
                            .border_1()
                            .border_color(palette.border_strong)
                            .bg(palette.overlay)
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(locale.text("startup_title")),
                            )
                            .child(bar)
                            .child(wrapped_caption(description)),
                    )
            }))
    }
}

fn after_progress_frame(
    window: &Window,
    cx: &Context<Dashboard>,
    action: fn(&mut Dashboard, &mut Context<Dashboard>),
) {
    let view = cx.weak_entity();
    let executor = cx.background_executor().clone();
    window.on_next_frame(move |_, cx| {
        // Next-frame callbacks can run before presentation. Yield to the event loop
        // so Windows can display the overlay before the next startup step begins.
        cx.spawn(async move |cx| {
            executor.timer(STARTUP_PAINT_DELAY).await;
            let _ = view.update(cx, action);
        })
        .detach();
    });
}

fn load_default_font(cx: &mut App) -> gpui::Result<()> {
    const FONTS: [&[u8]; 4] = [
        include_bytes!("../../../assets/fonts/maple-mono/MapleMono-NF-CN-Regular.ttf"),
        include_bytes!("../../../assets/fonts/maple-mono/MapleMono-NF-CN-Medium.ttf"),
        include_bytes!("../../../assets/fonts/maple-mono/MapleMono-NF-CN-SemiBold.ttf"),
        include_bytes!("../../../assets/fonts/maple-mono/MapleMono-NF-CN-Bold.ttf"),
    ];
    cx.text_system()
        .add_fonts(FONTS.into_iter().map(std::borrow::Cow::Borrowed).collect())?;
    Theme::update(cx, |theme| {
        theme.font_family = MAPLE_MONO.into();
        theme.mono_family = MAPLE_MONO.into();
    });
    Ok(())
}

fn main() {
    #[cfg(windows)]
    match single_instance::replace_previous() {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            single_instance::show_error(&error);
            return;
        }
    }
    gpui_platform::application()
        .with_assets(ely_core::Assets)
        .run(|cx: &mut App| {
            Theme::init(cx);
            let mut logs = Vec::new();
            if let Err(error) = ely_core::init(cx) {
                logs.push(format!("[WARN] Unable to load Ely assets: {error}"));
            }
            apply_dark_theme(cx);
            if let Err(error) = load_default_font(cx) {
                logs.push(format!("[WARN] Unable to load Maple Mono: {error}"));
            }
            let runtime = Runtime::discover().ok();
            let preferences = runtime
                .as_ref()
                .map(Runtime::preferences)
                .unwrap_or_default();
            let bounds = Bounds::centered(None, size(px(1080.0), px(860.0)), cx);
            cx.open_window(
                WindowOptions {
                    titlebar: Some(TitlebarOptions {
                        title: Some(preferences.locale.text("app_title").into()),
                        appears_transparent: true,
                        ..Default::default()
                    }),
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_background: WindowBackgroundAppearance::Blurred,
                    window_min_size: Some(size(px(1080.0), px(860.0))),
                    is_resizable: false,
                    ..Default::default()
                },
                move |window, cx| {
                    #[cfg(windows)]
                    if let Err(error) = backdrop::apply(window) {
                        logs.push(format!("[WARN] Unable to enable window blur: {error}"));
                    }
                    cx.new(|cx| Dashboard::new(runtime, preferences, logs, cx))
                },
            )
            .expect("failed to open the main window");
            cx.activate(true);
        });
}
