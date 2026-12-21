#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod backdrop;
mod i18n;
mod leaderboard;
mod runtime;
#[cfg(windows)]
mod single_instance;
#[cfg(windows)]
mod symbols;

use dma_bench::{Algorithm, Mode, Stats};
use gpui::{
    Animation, AnimationExt, App, Bounds, Context, FocusHandle, ScrollHandle, TitlebarOptions,
    Window, WindowBackgroundAppearance, WindowBounds, WindowOptions, div, prelude::*, px, rgb,
    size,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

const TEST_SECONDS: [u64; 5] = [10, 30, 60, 300, 600];
const FULL_SPEED_SECONDS: u64 = 5;
const FULL_STRESS_SECONDS: u64 = 10;
const DEFAULT_FONT: &str = "DingTalk JinBuTi";

fn font_for_locale(locale: Locale) -> &'static str {
    match locale {
        Locale::RuRu => "Baumans",
        Locale::EnUs | Locale::ZhCn => DEFAULT_FONT,
    }
}

fn apply_locale_font(locale: Locale, cx: &mut App) {
    let family = font_for_locale(locale);
    Theme::update(cx, |theme| {
        theme.font_family = family.into();
        theme.mono_family = if locale == Locale::RuRu {
            "JetBrains Mono"
        } else {
            DEFAULT_FONT
        }
        .into();
    });
}
const BACKGROUND_OPACITY: f32 = 0.70;
const STARTUP_PAINT_DELAY: Duration = Duration::from_millis(250);
const TITLEBAR_HEIGHT: f32 = 44.0;
const APP_VERSION: &str = match option_env!("DMA_APP_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};
use ely_core::{
    buttons::{Button, ButtonGroup, ButtonVariant, IconButton, SegmentedControl},
    data_display::{Badge, Tone},
    forms::{Choice, Select, Switch},
    layout::ScrollArea,
    motion::{LoadingOverlay, ProgressBar},
    overlays::Dialog,
    primitives::{FocusScope, Icon, IconName},
    shell::{StatusBar, drag_region},
    theme::{ActiveTheme, ControlSize, IconSize, Mode as ThemeMode, Palette, TextSize, Theme},
    typography::{AnimatedNumber, Caption},
};
use i18n::{Locale, Message};
use runtime::{AppRelease, Installed, Preferences, Progress, Runtime};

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

enum AppUpdateEvent {
    Checking,
    Available(AppRelease),
    Downloading { received: u64, total: u64 },
    Ready(std::path::PathBuf),
    UpToDate,
    Failed(String),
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

struct LogEntry {
    time: String,
    message: String,
}

impl LogEntry {
    fn new(message: String) -> Self {
        Self {
            time: log_time(),
            message,
        }
    }
}

#[cfg(windows)]
fn log_time() -> String {
    let mut clock = windows_sys::Win32::Foundation::SYSTEMTIME::default();
    // GetLocalTime fills a caller-owned SYSTEMTIME synchronously.
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut clock) };
    format!(
        "[{:02}:{:02}:{:02}]",
        clock.wHour, clock.wMinute, clock.wSecond
    )
}

#[cfg(not(windows))]
fn log_time() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        % 86_400;
    format!(
        "[{:02}:{:02}:{:02}]",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    )
}

struct Dashboard {
    logo: Arc<gpui::Image>,
    mode: Mode,
    duration: usize,
    algorithm: usize,
    runtime: Option<Runtime>,
    preferences: Preferences,
    installed: Option<Installed>,
    symbol_status: Option<&'static str>,
    settings: bool,
    board: leaderboard::Board,
    update_status: Message,
    update_progress: Option<f32>,
    updating: bool,
    app_updating: bool,
    app_update_status: Message,
    pending_installer: Option<std::path::PathBuf>,
    focus: FocusHandle,
    stop: Option<Arc<AtomicBool>>,
    commands: Option<mpsc::Sender<TestRequest>>,
    worker: Option<std::thread::JoinHandle<()>>,
    connected: bool,
    startup: Option<Startup>,
    log_scroll: ScrollHandle,
    page_revision: u64,
    first_frame: bool,
    connection_pending: bool,
    active_dll: Option<std::path::PathBuf>,
    status: Message,
    results: Vec<Stats>,
    logs: Vec<LogEntry>,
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
        self.symbol_status = None;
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
            logo: Arc::new(gpui::Image::from_bytes(
                gpui::ImageFormat::Ico,
                include_bytes!("../../../assets/images/logo.ico").to_vec(),
            )),
            mode: Mode::Full,
            duration: 0,
            algorithm: 0,
            stop: None,
            commands: None,
            worker: None,
            connected: false,
            startup: Some(Startup::Resources),
            log_scroll: ScrollHandle::new(),
            page_revision: 0,
            first_frame: true,
            connection_pending: false,
            active_dll: None,
            status: Message::Text("ready"),
            results: Vec::new(),
            logs: logs.into_iter().map(LogEntry::new).collect(),
            board: leaderboard::Board::new(runtime.as_ref()),
            runtime,
            preferences,
            installed: None,
            symbol_status: None,
            settings: false,
            update_status: Message::Text("ready"),
            update_progress: None,
            updating: false,
            app_updating: false,
            app_update_status: Message::Text("app_update_ready"),
            pending_installer: None,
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
        if self.runtime.is_some() && self.preferences.auto_app_update {
            self.check_app_update(cx);
        }
        cx.notify();
    }

    fn check_app_update(&mut self, cx: &mut Context<Self>) {
        if self.app_updating || self.updating || self.runtime.is_none() {
            return;
        }
        self.app_updating = true;
        self.app_update_status = Message::Text("app_update_checking");
        let runtime = self.runtime.clone().unwrap();
        let (tx, rx) = mpsc::channel();
        if let Err(error) = std::thread::Builder::new()
            .name("application-update".into())
            .spawn(move || {
                let _ = tx.send(AppUpdateEvent::Checking);
                match runtime.check_app_update() {
                    Ok(None) => {
                        let _ = tx.send(AppUpdateEvent::UpToDate);
                    }
                    Ok(Some(release)) => {
                        if tx.send(AppUpdateEvent::Available(release.clone())).is_err() {
                            return;
                        }
                        let result = runtime.download_app_update(&release, |received, total| {
                            let _ = tx.send(AppUpdateEvent::Downloading { received, total });
                        });
                        match result {
                            Ok(path) => {
                                let _ = tx.send(AppUpdateEvent::Ready(path));
                            }
                            Err(error) => {
                                let _ = tx.send(AppUpdateEvent::Failed(error.to_string()));
                            }
                        }
                    }
                    Err(error) => {
                        let _ = tx.send(AppUpdateEvent::Failed(error.to_string()));
                    }
                }
            })
        {
            self.app_updating = false;
            self.app_update_status =
                Message::Value("app_update_failed", "error", error.to_string());
            cx.notify();
            return;
        }
        cx.notify();
        let timer = cx.background_executor().clone();
        cx.spawn(async move |view, cx| {
            loop {
                timer.timer(Duration::from_millis(80)).await;
                let keep_running = view
                    .update(cx, |this, cx| {
                        let mut changed = false;
                        while let Ok(event) = rx.try_recv() {
                            changed = true;
                            match event {
                                AppUpdateEvent::Checking => {
                                    this.app_update_status = Message::Text("app_update_checking")
                                }
                                AppUpdateEvent::Available(release) => {
                                    this.app_update_status = Message::Value(
                                        "app_update_downloading",
                                        "version",
                                        release.version,
                                    );
                                }
                                AppUpdateEvent::Downloading { received, total } => {
                                    let percent = received as f64 / total.max(1) as f64 * 100.0;
                                    this.app_update_status = Message::Value(
                                        "app_update_downloading_progress",
                                        "percent",
                                        format!("{percent:.0}"),
                                    );
                                }
                                AppUpdateEvent::Ready(path) => {
                                    this.pending_installer = Some(path);
                                    this.app_updating = false;
                                    this.app_update_status = Message::Text("app_update_confirm");
                                }
                                AppUpdateEvent::UpToDate => {
                                    this.app_updating = false;
                                    this.app_update_status = Message::Text("app_update_current");
                                }
                                AppUpdateEvent::Failed(error) => {
                                    this.app_updating = false;
                                    this.app_update_status =
                                        Message::Value("app_update_failed", "error", error);
                                }
                            }
                        }
                        if changed {
                            cx.notify();
                        }
                        this.app_updating
                    })
                    .unwrap_or(false);
                if !keep_running {
                    break;
                }
            }
        })
        .detach();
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

    fn settings_page(&self, cx: &Context<Self>) -> impl IntoElement {
        let locale = self.preferences.locale;
        let refresh = Button::new("update-now", locale.text("check_update"))
            .variant(ButtonVariant::Secondary)
            .loading(self.updating)
            .disabled(self.stop.is_some() || self.runtime.is_none())
            .on_click(cx.listener(|this, _, _, cx| this.update_dependencies(cx)));
        let change = cx.listener(|this, on, _, cx| {
            let preferences = Preferences {
                auto_update: *on,
                ..this.preferences.clone()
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
        let app_update_change = cx.listener(|this, on, _, cx| {
            let preferences = Preferences {
                auto_app_update: *on,
                ..this.preferences.clone()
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
        let selected_locale = match locale {
            Locale::EnUs => "en",
            Locale::ZhCn => "zh-cn",
            Locale::RuRu => "ru",
        };
        let language_control = Locale::ALL
            .into_iter()
            .fold(
                SegmentedControl::new("language", selected_locale),
                |control, (language, label)| {
                    let value = match language {
                        Locale::EnUs => "en",
                        Locale::ZhCn => "zh-cn",
                        Locale::RuRu => "ru",
                    };
                    control.segment(value, locale.text(label), None)
                },
            )
            .size(ControlSize::Sm)
            .on_change(cx.listener(|this, value: &gpui::SharedString, window, cx| {
                let language = match value.as_ref() {
                    "zh-cn" => Locale::ZhCn,
                    "ru" => Locale::RuRu,
                    _ => Locale::EnUs,
                };
                this.preferences.locale = language;
                if let Some(runtime) = &this.runtime
                    && let Err(error) = runtime.save_preferences(&this.preferences)
                {
                    this.update_status =
                        Message::Value("settings_save_failed", "error", error.to_string());
                }
                apply_locale_font(language, cx);
                window.set_window_title(language.text("app_title"));
                cx.notify();
            }));
        let back = Button::new("back-dashboard", locale.text("back_dashboard"))
            .icon(IconName::ArrowLeft)
            .size(ControlSize::Sm)
            .variant(ButtonVariant::Secondary)
            .on_click(cx.listener(|this, _, _, cx| {
                this.settings = false;
                this.page_revision += 1;
                cx.notify();
            }));
        let navigation = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap_2()
            .px_4()
            .py_4()
            .border_b_1()
            .border_color(cx.theme().colors.border)
            .text_size(px(18.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(back)
            .child(locale.text("settings"));
        let palette = &cx.theme().colors;
        let card = || {
            surface(cx)
                .bg(palette.surface)
                .p_3()
                .gap_2()
                .flex_shrink_0()
        };
        let title = |key| {
            div()
                .text_size(px(15.))
                .line_height(px(22.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(locale.text(key))
        };
        let note = |value: String| {
            div()
                .text_size(px(13.))
                .line_height(px(18.))
                .text_color(palette.fg_muted)
                .child(value)
        };
        let row = || div().flex().items_center().justify_between().gap_3();
        let toggle_row = |key, toggle: Switch| {
            row()
                .pt_2()
                .border_t_1()
                .border_color(palette.border)
                .child(
                    div()
                        .flex_1()
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .child(locale.text(key)),
                )
                .child(toggle.name(locale.text(key)))
        };
        let dependency_version = self
            .installed
            .as_ref()
            .and_then(|runtime| runtime.version.as_ref())
            .map(|version| {
                locale.format(
                    "current_version",
                    &[("version", format!("v{}", version.trim_start_matches('v')))],
                )
            })
            .unwrap_or_else(|| locale.text("local_dll").into());
        let settings_view = div()
            .flex()
            .flex_col()
            .gap_3()
            .px_4()
            .pb_4()
            .child(
                card()
                    .child(
                        div()
                            .child(title("language"))
                            .child(note(locale.text("language_description").into())),
                    )
                    .child(language_control),
            )
            .child(
                card()
                    .child(
                        row()
                            .child(
                                div()
                                    .child(title("dependencies_title"))
                                    .child(note(dependency_version)),
                            )
                            .child(refresh),
                    )
                    .child(toggle_row(
                        "auto_update",
                        Switch::new("startup-update", self.preferences.auto_update)
                            .disabled(self.runtime.is_none())
                            .on_change(move |on, window, app| change(&on, window, app)),
                    ))
                    .when(
                        self.updating || matches!(self.update_status, Message::Value(_, _, _)),
                        |card| card.child(note(self.update_status.render(locale))),
                    )
                    .when_some(self.update_progress, |card, ratio| {
                        card.child(ProgressBar::new("dependency-progress", ratio))
                    }),
            )
            .child(
                card()
                    .child(
                        row().child(title("application_update")).child(
                            Button::new("check-app-update", locale.text("check_app_update"))
                                .variant(ButtonVariant::Secondary)
                                .size(ControlSize::Md)
                                .loading(self.app_updating)
                                .disabled(
                                    self.runtime.is_none() || self.app_updating || self.updating,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.check_app_update(cx))),
                        ),
                    )
                    .child(toggle_row(
                        "auto_app_update",
                        Switch::new("startup-app-update", self.preferences.auto_app_update)
                            .disabled(self.runtime.is_none())
                            .on_change(move |on, window, app| app_update_change(&on, window, app)),
                    ))
                    .child(note(self.app_update_status.render(locale))),
            )
            .child(
                card()
                    .child(title("fpga_algorithm"))
                    .child(self.algorithm_select(cx)),
            );
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(navigation)
            .child(
                ScrollArea::new("settings-scroll")
                    .vertical()
                    .flex_1()
                    .min_h_0()
                    .child(settings_view),
            )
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
            self.log("[FAIL] DMA Initialization: required DLLs are unavailable".into());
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
            self.log("[FAIL] DMA Initialization: required DLLs are unavailable".into());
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
                self.log("[i] Initializing DMA...".into());
            }
            Err(error) => {
                self.startup = None;
                self.status = Message::Text("dma_init_failed");
                self.log(format!("[FAIL] DMA Initialization: {error}"));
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
                                            this.log("[OK] DMA Initialization".into());
                                        }
                                        Err(error) => {
                                            this.disconnect();
                                            this.status = Message::Text("dma_init_failed");
                                            this.log(format!(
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
                                            this.log("[i] Downloading ntkrnlmp.pdb...".into());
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
                                    this.symbol_status = Some(if result.is_ok() { "symbol_cached" } else { "symbol_unavailable" });
                                    match result {
                                        Ok(true) => this.log("[OK] ntkrnlmp.pdb downloaded".into()),
                                        Ok(false) => this.log("[OK] ntkrnlmp.pdb found in cache".into()),
                                        Err(error) => this.log(format!("[WARN] Kernel symbols unavailable: {error}")),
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
                                        Err(error) => this.log(format!("[FAIL] {error}")),
                                        Ok(false) => this.log("[i] Test cancelled".into()),
                                        Ok(true) if this.mode == Mode::Full => {
                                            let passed = this
                                                .results
                                                .iter()
                                                .all(|stats| stats.passed > 0 && stats.failed == 0);
                                            if passed {
                                                this.board.observe_full(&this.results);
                                            }
                                            this.log(format!(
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
                                    this.log("[FAIL] Test worker exited unexpectedly".into());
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
            let seconds = TEST_SECONDS[self.duration];
            (seconds, seconds)
        }
    }

    fn start(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if self.startup.is_some() || self.updating || !self.connected || self.stop.is_some() {
            return;
        }
        let Some(commands) = &self.commands else {
            return;
        };
        self.mode = mode;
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
            self.log("[FAIL] DMA connection is unavailable".into());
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
    palette.bg = rgb(0x141414).into();
    palette.glass = palette.bg.alpha(BACKGROUND_OPACITY);
    palette.surface = gpui::rgba(0x1f1f1f99).into();
    palette.sunken = gpui::rgba(0x0c0c0ca6).into();
    palette.overlay = gpui::rgba(0x1f1f1f99).into();
    palette.hover = rgb(0x333333).into();
    palette.border = rgb(0x333333).into();
    palette.border_strong = palette.border;
    palette.fg = rgb(0xf5f5f5).into();
    palette.fg_muted = rgb(0xa3a3a3).into();
    palette.fg_subtle = palette.fg_muted;
    palette.accent = rgb(0xffffff).into();
    palette.accent_hover = rgb(0xe5e5e5).into();
    palette.on_accent = rgb(0x111111).into();
    palette.focus = rgb(0x8a8a8a).into();
    palette.success = rgb(0x22c55e).into();
    Theme::set_palette(ThemeMode::Dark, Some(palette), cx);
    Theme::set_mode_now(ThemeMode::Dark, cx);
}

fn metric(mode: Mode, stats: Option<&Stats>, locale: Locale, cx: &App) -> impl IntoElement {
    let (title, value, unit) = match mode {
        Mode::Speed => (
            "speed_short",
            stats.and_then(speed_average),
            locale.text("unit_pages"),
        ),
        Mode::Throughput => (
            "scatter_short",
            stats
                .filter(|stats| stats.elapsed > Duration::ZERO)
                .map(|stats| stats.mb_per_sec()),
            "MB/s",
        ),
        Mode::Stress => (
            "stress_short",
            stats
                .filter(|stats| !stats.max_batch_time.is_zero())
                .map(|stats| stats.max_batch_time.as_secs_f64() * 1000.0),
            "ms",
        ),
        Mode::Full => unreachable!(),
    };
    let (number_id, decimals): (u32, usize) = match mode {
        Mode::Speed => (0, 0),
        Mode::Throughput => (1, 2),
        Mode::Stress => (2, 1),
        Mode::Full => unreachable!(),
    };
    let details = stats.map_or_else(
        || "—".to_owned(),
        |stats| match mode {
            Mode::Throughput if stats.passed + stats.failed > 0 => {
                let valid = stats.passed as f64 / (stats.passed + stats.failed) as f64 * 100.0;
                locale.format("valid_reads", &[("percent", format!("{valid:.1}"))])
            }
            Mode::Throughput => "—".into(),
            Mode::Stress => format!(
                "{} {} / {} {}",
                locale.text("passed_count"),
                stats.passed,
                locale.text("failed_count"),
                stats.failed
            ),
            _ => format!(
                "{:.1}s · {}",
                stats.elapsed.as_secs_f64(),
                locale.format("pages_read", &[("pages", stats.passed.to_string())])
            ),
        },
    );
    let icon = match mode {
        Mode::Speed => IconName::Gauge,
        Mode::Throughput => IconName::Network,
        Mode::Stress => IconName::Activity,
        Mode::Full => unreachable!(),
    };
    let palette = &cx.theme().colors;
    surface(cx)
        .bg(palette.surface)
        .p_3()
        .gap_1()
        .min_w_0()
        .text_color(palette.fg_muted)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .h(px(18.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(locale.text(title).to_uppercase())
                .child(Icon::new(icon).size(IconSize::Sm)),
        )
        .child(
            div()
                .flex()
                .items_baseline()
                .gap_1()
                .h(px(34.))
                .child(
                    div()
                        .font_family(cx.theme().mono_family.clone())
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(
                            AnimatedNumber::new(
                                ("metric-value", number_id),
                                value.unwrap_or_default(),
                            )
                            .size(TextSize::Xxl)
                            .decimals(decimals),
                        ),
                )
                .child(unit),
        )
        .child(
            div()
                .border_t_1()
                .border_color(palette.border)
                .pt_1()
                .truncate()
                .child(details),
        )
}

fn surface(cx: &App) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .rounded(px(8.))
        .border_1()
        .border_color(cx.theme().colors.border)
        .text_size(px(13.))
        .line_height(px(18.))
}

impl Dashboard {
    fn algorithm_select(&self, cx: &Context<Self>) -> Select {
        let locale = self.preferences.locale;
        let locked = self.startup.is_some()
            || self.stop.is_some()
            || self.updating
            || self.commands.is_none();
        Select::new(
            "algorithm",
            Algorithm::ALL
                .into_iter()
                .enumerate()
                .map(|(index, algorithm)| {
                    Choice::new(index.to_string(), locale.algorithm(algorithm))
                }),
        )
        .label(locale.text("fpga_algorithm"))
        .selected(self.algorithm.to_string())
        .disabled(locked)
        .on_change(cx.listener(|this, value: &gpui::SharedString, _, cx| {
            if let Ok(index) = value.parse::<usize>()
                && index < Algorithm::ALL.len()
            {
                this.algorithm = index;
                cx.notify();
            }
        }))
    }

    fn controls(&self, cx: &Context<Self>) -> impl IntoElement {
        let locale = self.preferences.locale;
        let locked = self.startup.is_some() || self.stop.is_some() || self.updating;
        let can_retry =
            !locked && !self.connected && self.commands.is_none() && self.installed.is_some();
        let cancelling = self
            .stop
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::Relaxed));
        let full = Button::new(
            "full-test",
            locale.text(if can_retry {
                "retry_connection"
            } else {
                "run_full_test"
            }),
        )
        .primary()
        .icon(IconName::Play)
        .size(ControlSize::Lg)
        .disabled(!can_retry && (locked || !self.connected))
        .on_click(cx.listener(move |this, _, _, cx| {
            if can_retry {
                this.connect(cx);
            } else {
                this.start(Mode::Full, cx);
            }
        }));
        let stop = Button::new("stop-test", locale.text("stop_short"))
            .icon(IconName::Square)
            .variant(ButtonVariant::Secondary)
            .size(ControlSize::Lg)
            .disabled(self.stop.is_none() || cancelling)
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(stop) = &this.stop {
                    stop.store(true, Ordering::Relaxed);
                    this.status = Message::Text("waiting_for_read");
                    cx.notify();
                }
            }));
        let individual = ButtonGroup::new()
            .button(
                Button::new("speed-test", locale.text("run_speed"))
                    .size(ControlSize::Lg)
                    .variant(ButtonVariant::Secondary)
                    .disabled(locked || !self.connected)
                    .on_click(cx.listener(|this, _, _, cx| this.start(Mode::Speed, cx))),
            )
            .button(
                Button::new("scatter-test", locale.text("run_scatter"))
                    .size(ControlSize::Lg)
                    .variant(ButtonVariant::Secondary)
                    .disabled(locked || !self.connected)
                    .on_click(cx.listener(|this, _, _, cx| this.start(Mode::Throughput, cx))),
            )
            .button(
                Button::new("stress-test", locale.text("run_stress"))
                    .size(ControlSize::Lg)
                    .variant(ButtonVariant::Secondary)
                    .disabled(locked || !self.connected)
                    .on_click(cx.listener(|this, _, _, cx| this.start(Mode::Stress, cx))),
            );
        let selected_duration = TEST_SECONDS[self.duration].to_string();
        let durations = TEST_SECONDS
            .into_iter()
            .fold(
                SegmentedControl::new("duration", selected_duration),
                |control, seconds| {
                    control.segment(seconds.to_string(), format!("{seconds}s"), None)
                },
            )
            .size(ControlSize::Sm)
            .on_change(cx.listener(|this, value: &gpui::SharedString, _, cx| {
                if let Some(index) = TEST_SECONDS
                    .iter()
                    .position(|seconds| seconds.to_string() == value.as_ref())
                {
                    this.duration = index;
                    cx.notify();
                }
            }));
        surface(cx)
            .p_3()
            .gap_3()
            .bg(gpui::rgba(0x18181899))
            .flex_shrink_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(div().flex().items_center().gap_2().child(full).child(stop))
                    .child(individual),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().colors.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_color(cx.theme().colors.fg_muted)
                            .child(locale.text("duration"))
                            .child(durations),
                    )
                    .child(self.progress_panel(cx)),
            )
    }

    fn status_footer(&self, cx: &Context<Self>) -> impl IntoElement {
        let memprocfs = self
            .installed
            .as_ref()
            .and_then(|runtime| runtime.version.as_ref())
            .map(|version| format!("v{}", version.trim_start_matches('v')))
            .unwrap_or_default();
        let locale = self.preferences.locale;
        let symbols = self.symbol_status.unwrap_or("symbol_unavailable");
        let footer_text = |text: String| {
            div()
                .font_family(cx.theme().mono_family.clone())
                .text_size(px(13.))
                .line_height(px(18.))
                .text_color(cx.theme().colors.fg_muted)
                .child(text)
        };
        StatusBar::new()
            .left(footer_text(format!("LeechCore · MemProcFS {memprocfs}")))
            .right(footer_text(format!(
                "ntkrnlmp.pdb ({})",
                locale.text(symbols)
            )))
            .right(div().pl_2().child(footer_text(format!("v{APP_VERSION}"))))
            .h(px(28.))
            .flex_shrink_0()
    }

    fn progress_panel(&self, cx: &Context<Self>) -> gpui::Div {
        let locale = self.preferences.locale;
        let palette = &cx.theme().colors;
        let (status, progress) = if self.updating {
            (
                &self.update_status,
                self.update_progress.unwrap_or_default(),
            )
        } else {
            let progress = self.results.last().map_or_else(
                || f32::from(self.connected),
                |stats| {
                    if self.mode == Mode::Full {
                        (self.results.len().saturating_sub(1) as f32 + stats.progress) / 3.0
                    } else {
                        stats.progress
                    }
                },
            );
            (&self.status, progress)
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .w(px(210.))
            .justify_end()
            .text_xs()
            .child(
                div()
                    .max_w(px(116.))
                    .truncate()
                    .text_color(palette.fg_muted)
                    .child(status.render(locale)),
            )
            .child(
                div()
                    .flex_1()
                    .max_w(px(85.))
                    .min_w(px(36.0))
                    .child(ProgressBar::new("test-progress", progress)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .child(format!("{:.0}%", progress * 100.0)),
            )
    }

    fn record_stats(&mut self, stats: &Stats) {
        let previous = self
            .results
            .last()
            .filter(|last| last.mode == stats.mode)
            .map(|last| last.speed_samples.len());
        if previous.is_none() {
            let (speed_seconds, stress_seconds) = self.test_durations();
            if self.results.is_empty() {
                self.log("[OK] Memory Map".into());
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
            self.log(line);
        }
        let logged_samples = previous.unwrap_or(0);
        for pages in stats.speed_samples.iter().skip(logged_samples) {
            self.log(format!("[i] {pages}"));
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
                self.log(format!("[i] Test Result: [{status}]"));
            }
            self.log(format!("[{status}] {test}"));
        }
    }

    fn log(&mut self, message: String) {
        self.logs.push(LogEntry::new(message));
    }

    fn log_panel(&self, cx: &Context<Self>) -> impl IntoElement {
        let locale = self.preferences.locale;
        let palette = &cx.theme().colors;
        let mut log = div()
            .flex()
            .flex_col()
            .gap_1()
            .w_full()
            .p_3()
            .font_family(cx.theme().mono_family.clone())
            .text_size(px(13.))
            .line_height(px(19.));
        if self.logs.is_empty() {
            log = log.child(Caption::new(locale.text("log_empty")));
        }
        for entry in &self.logs {
            let line = &entry.message;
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
                    .flex_shrink_0()
                    .flex()
                    .gap_2()
                    .items_start()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(palette.fg_muted)
                            .child(entry.time.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(color)
                            .child(line.clone()),
                    ),
            );
        }
        let copy = Button::new("copy-log", locale.text("copy_log"))
            .icon(IconName::Copy)
            .variant(ButtonVariant::Ghost)
            .size(ControlSize::Sm)
            .disabled(self.logs.is_empty())
            .on_click(cx.listener(|this, _, _, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                    this.logs
                        .iter()
                        .map(|entry| format!("{} {}", entry.time, entry.message))
                        .collect::<Vec<_>>()
                        .join("\n"),
                ))
            }));
        let clear = Button::new("clear-log", locale.text("clear_log"))
            .icon(IconName::Trash2)
            .variant(ButtonVariant::Ghost)
            .size(ControlSize::Sm)
            .disabled(self.logs.is_empty())
            .on_click(cx.listener(|this, _, _, cx| {
                this.logs.clear();
                cx.notify();
            }));
        surface(cx)
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(palette.sunken)
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(33.))
                    .flex_shrink_0()
                    .px_3()
                    .gap_2()
                    .bg(gpui::rgba(0x18181899))
                    .border_b_1()
                    .border_color(palette.border)
                    .child(Icon::new(IconName::Terminal).size(IconSize::Sm))
                    .child(
                        div()
                            .flex_1()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(locale.text("live_log").to_uppercase()),
                    )
                    .child(copy)
                    .child(clear),
            )
            .child(
                ScrollArea::new("test-log")
                    .vertical()
                    .track_scroll(&self.log_scroll)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(log),
            )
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
        let content: gpui::AnyElement = if self.board.open {
            self.board_page(cx).into_any_element()
        } else if self.settings {
            self.settings_page(cx).into_any_element()
        } else {
            let metrics = div().grid().grid_cols(3).flex_shrink_0().gap_3().children(
                [Mode::Speed, Mode::Throughput, Mode::Stress]
                    .into_iter()
                    .map(|mode| {
                        metric(
                            mode,
                            self.results.iter().find(|stats| stats.mode == mode),
                            locale,
                            cx,
                        )
                    }),
            );
            div()
                .id("dashboard-workspace")
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .gap_3()
                .p_4()
                .whitespace_normal()
                .child(self.controls(cx))
                .child(metrics)
                .child(self.log_panel(cx))
                .into_any_element()
        };
        let state = if self.updating {
            "updating"
        } else if self.connected {
            "dma_connected"
        } else if self.startup.is_some() {
            "dma_initializing"
        } else if self.installed.is_some() {
            "dma_not_connected"
        } else {
            "dll_missing"
        };
        let badge_tone = if self.connected && !self.updating {
            Tone::Success
        } else {
            Tone::Neutral
        };
        let install_update_view = cx.weak_entity();
        FocusScope::new(&self.focus)
            .root()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .font_family(cx.theme().font_family.clone())
            .bg(palette.glass)
            .border_1()
            .border_color(palette.border)
            .rounded(px(10.0))
            .overflow_hidden()
            .text_color(palette.fg)
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_4()
                    .gap_2()
                    .h(px(TITLEBAR_HEIGHT))
                    .flex_shrink_0()
                    .bg(gpui::rgba(0x18181899))
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        drag_region("title-drag-region", window, cx)
                            .flex()
                            .flex_1()
                            .h_full()
                            .items_center()
                            .gap_2()
                            .child(
                                gpui::img(self.logo.clone())
                                    .size(px(24.))
                                    .object_fit(gpui::ObjectFit::Contain),
                            )
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(locale.text("app_title")),
                            ),
                    )
                    .child(Badge::new(locale.text(state)).tone(badge_tone).dot())
                    .child(
                        Button::new("leaderboard", locale.text("lb_title"))
                            .size(ControlSize::Sm)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.page_revision += 1;
                                this.load_board(cx)
                            })),
                    )
                    .child(
                        IconButton::new("settings-toggle", IconName::Settings)
                            .variant(ButtonVariant::Secondary)
                            .size(ControlSize::Sm)
                            .tooltip(locale.text(if self.settings {
                                "overview"
                            } else {
                                "settings"
                            }))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.board.open = false;
                                this.settings = !this.settings;
                                this.page_revision += 1;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .pl_2()
                            .border_l_1()
                            .border_color(palette.border)
                            .child(
                                IconButton::new("minimize-window", IconName::Minus)
                                    .variant(ButtonVariant::Secondary)
                                    .size(ControlSize::Sm)
                                    .tooltip(locale.text("window_minimize"))
                                    .on_click(|_, window, _| window.minimize_window()),
                            )
                            .child(
                                IconButton::new("close-window", IconName::X)
                                    .variant(ButtonVariant::Secondary)
                                    .size(ControlSize::Sm)
                                    .tooltip(locale.text("window_close"))
                                    .on_click(|_, window, _| window.remove_window()),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(content)
                    .with_animation(
                        ("dashboard-page", self.page_revision),
                        Animation::new(Duration::from_millis(200))
                            .with_easing(ely_core::motion::ease_out_cubic),
                        |page, progress| page.opacity(progress).mt(px(-4.0 * (1.0 - progress))),
                    ),
            )
            .children(self.board_footer(cx))
            .child(self.status_footer(cx))
            .children(self.pending_installer.as_ref().map(|_| {
                let message = locale.text("app_update_confirm");
                let dismiss_view = install_update_view.clone();
                Dialog::new(
                    "app-update-dialog",
                    locale.text("app_update_available"),
                    move |_, cx| {
                        let _ = dismiss_view.update(cx, |this, cx| {
                            this.pending_installer = None;
                            this.app_update_status = Message::Text("app_update_later");
                            cx.notify();
                        });
                    },
                )
                .detail(message)
                .action(move |_| {
                    let install_view = install_update_view.clone();
                    Button::new("install-app-update", locale.text("install_update"))
                        .primary()
                        .on_click(move |_, window, cx| {
                            let _ = install_view.update(cx, |this, cx| {
                                let Some(installer) = &this.pending_installer else {
                                    return;
                                };
                                match std::process::Command::new(installer).spawn() {
                                    Ok(_) => window.remove_window(),
                                    Err(error) => {
                                        this.app_update_status = Message::Value(
                                            "app_update_failed",
                                            "error",
                                            error.to_string(),
                                        );
                                        this.pending_installer = None;
                                        cx.notify();
                                    }
                                }
                            });
                        })
                })
            }))
            .children(self.startup.as_ref().map(|startup| {
                let (description, progress) =
                    startup.display(locale, &self.update_status, self.update_progress);
                let bar = match progress {
                    Some(progress) => ProgressBar::new("startup-progress", progress),
                    None => ProgressBar::indeterminate("startup-progress"),
                };
                LoadingOverlay::new("startup-overlay", true)
                    .absolute()
                    .inset_0()
                    .top(px(TITLEBAR_HEIGHT))
                    .label(description)
                    .child(bar)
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

fn load_fonts(cx: &mut App) -> gpui::Result<()> {
    cx.text_system().add_fonts(vec![
        std::borrow::Cow::Borrowed(
            include_bytes!("../../../assets/fonts/JetBrainsMono.ttf").as_slice(),
        ),
        std::borrow::Cow::Borrowed(
            include_bytes!("../../../assets/fonts/dingding/DingTalk JinBuTi.ttf").as_slice(),
        ),
        std::borrow::Cow::Borrowed(
            include_bytes!("../../../assets/fonts/openhuninn/jf-openhuninn-2.1.ttf").as_slice(),
        ),
        std::borrow::Cow::Borrowed(
            include_bytes!("../../../assets/fonts/Baumans/Baumans-Regular.ttf").as_slice(),
        ),
    ])?;
    Theme::update(cx, |theme| {
        theme.font_family = font_for_locale(Locale::default()).into();
        theme.mono_family = "JetBrains Mono".into();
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
            if let Err(error) = load_fonts(cx) {
                logs.push(format!("[WARN] Unable to load bundled fonts: {error}"));
            }
            let runtime = Runtime::discover().ok();
            let preferences = runtime
                .as_ref()
                .map(Runtime::preferences)
                .unwrap_or_default();
            apply_locale_font(preferences.locale, cx);
            let bounds = Bounds::centered(None, size(px(648.0), px(516.0)), cx);
            cx.open_window(
                WindowOptions {
                    titlebar: Some(TitlebarOptions {
                        title: Some(preferences.locale.text("app_title").into()),
                        appears_transparent: true,
                        ..Default::default()
                    }),
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_background: WindowBackgroundAppearance::Blurred,
                    window_min_size: Some(size(px(648.0), px(516.0))),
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
