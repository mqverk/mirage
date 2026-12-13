//! The winit application: window, egui integration, event loop, and the wiring
//! between the shell, the engine and the developer tools.
//!
//! # Frame
//!
//! 1. `ServoHost::pump()` executes queued engine commands and spins Servo.
//! 2. New page frames are uploaded to the compositor's texture cache.
//! 3. The shell runs inside `egui::Context::run`, producing actions, pane
//!    rectangles and the list of panels that need frosting.
//! 4. Pages are drawn into an offscreen backdrop, blitted to the swapchain, the
//!    glass pass frosts the panels by sampling that backdrop, and egui draws the
//!    chrome on top.
//!
//! Nothing here blocks the UI thread: engine calls are message-passing, and the
//! only synchronous work is the per-frame readback Servo already produced.

use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mirage_core::{
    BrowserEngine, ContainerId, EngineError, EngineEvent, SecurityState, TabId, TabRequest,
    TabState, Viewport, WorkspaceId,
};
use mirage_engine::compositor::{Compositor, CompositorError, PageQuad};
use mirage_engine::default_filter;
use mirage_engine::devtools::{RequestRecorder, StorageInspector, ViewportMatrix};
use mirage_engine::servo_engine::{ServoEngine, ServoHost};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key as WinitKey, NamedKey};
use winit::window::{Window, WindowId};

use crate::glass::{apply_palette, GlassMaterial, GlassPanel, GlassPipeline, Palette, OBSIDIAN};
use crate::shell::{ExitInfo, Shell, ShellAction, ShellData, ShellState, SplitOrientation};

/// What the CLI asked for.
#[derive(Debug, Clone, Default)]
pub struct LaunchOptions {
    pub private: bool,
    pub container: Option<String>,
    pub zen: bool,
    pub headless: bool,
    pub url: Option<String>,
}

/// Servo's waker: a winit user event that makes the loop spin Servo again.
#[derive(Debug, Clone)]
struct Waker(EventLoopProxy<Wake>);

impl servo::EventLoopWaker for Waker {
    fn clone_box(&self) -> Box<dyn servo::EventLoopWaker> {
        Box::new(self.clone())
    }

    fn wake(&self) {
        // A closed loop means the app is exiting; nothing to wake.
        let _ = self.0.send_event(Wake);
    }
}

/// The user event Servo wakes us with.
#[derive(Debug, Clone, Copy)]
struct Wake;

/// Launch the desktop shell, or run headless.
pub fn run(options: LaunchOptions) -> Result<(), Box<dyn Error>> {
    if options.headless {
        return run_headless(options);
    }

    let event_loop = EventLoop::<Wake>::with_user_event().build()?;
    event_loop.set_control_flow(winit::event_loop::ControlFlow::Wait);

    let waker = Waker(event_loop.create_proxy());
    let (engine, host) = ServoEngine::start_offscreen_with_waker(default_filter(), Box::new(waker))
        .map_err(|e| format!("failed to start the Servo engine: {e}"))?;

    let mut app = MirageApp::new(engine, host, options);
    event_loop.run_app(&mut app)?;
    Ok(())
}

/// Run the engine with no window: load the URL, wait for the load to finish,
/// print the title and exit. Used by `mirage --headless` and by CI.
fn run_headless(options: LaunchOptions) -> Result<(), Box<dyn Error>> {
    let (engine, mut host) = ServoEngine::start_headless(default_filter())
        .map_err(|e| format!("failed to start the Servo engine: {e}"))?;
    let mut events = engine.events();

    let container = container_from_arg(options.container.as_deref());
    let url = options
        .url
        .as_deref()
        .and_then(|u| normalize_url(u))
        .unwrap_or_else(|| "about:blank".to_string());

    let tab = engine.create_tab(TabRequest {
        container,
        workspace: WorkspaceId::new(1),
        url: url::Url::parse(&url).ok(),
        ephemeral: options.private,
        viewport: Viewport::default(),
    })?;

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut finished = false;
    while Instant::now() < deadline && !finished {
        host.pump();
        host.paint();
        while let Ok(event) = events.try_recv() {
            match event {
                EngineEvent::LoadFinished {
                    tab: t, success, ..
                } if t == tab => {
                    println!("load finished: success={success}");
                    finished = true;
                }
                EngineEvent::TitleChanged { tab: t, title } if t == tab => {
                    println!("title: {title}");
                }
                EngineEvent::ConsoleMessage { level, message, .. } => {
                    println!("console[{level:?}]: {message}");
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(16));
    }

    let state = engine.state(tab)?;
    println!(
        "url: {}",
        state.url.map(|u| u.to_string()).unwrap_or_default()
    );
    println!("title: {}", state.title);
    engine.shutdown();
    if !finished {
        eprintln!("mirage: headless load did not finish within 30s");
        return Err("headless load timed out".into());
    }
    Ok(())
}

/// Turn CLI text into a URL, adding `https://` when the scheme is missing.
#[must_use]
pub fn normalize_url(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") || trimmed.starts_with("about:") || trimmed.starts_with("data:") {
        return Some(trimmed.to_string());
    }
    if trimmed.contains('.') && !trimmed.contains(' ') {
        return Some(format!("https://{trimmed}"));
    }
    // Anything else is a search.
    Some(format!(
        "https://duckduckgo.com/?q={}",
        url::form_urlencoded::byte_serialize(trimmed.as_bytes()).collect::<String>()
    ))
}

/// Parse `--container` (`ctr-3`, `3`, or a name we cannot resolve here).
fn container_from_arg(arg: Option<&str>) -> ContainerId {
    let Some(arg) = arg else {
        return ContainerId::new(1);
    };
    let digits = arg.trim_start_matches("ctr-");
    digits
        .parse::<u64>()
        .map_or_else(|_| ContainerId::new(1), ContainerId::new)
}

// ---------------------------------------------------------------------------
// Devtools overlay
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DevTab {
    Requests,
    Storage,
    Matrix,
}

#[derive(Debug)]
struct DevTools {
    open: bool,
    tab: DevTab,
    recorder: RequestRecorder,
    storage: StorageInspector,
    matrix: ViewportMatrix,
    selected_request: Option<usize>,
    status: Option<String>,
}

impl DevTools {
    fn new() -> Self {
        Self {
            open: false,
            tab: DevTab::Requests,
            recorder: RequestRecorder::new(512),
            storage: StorageInspector::new(),
            matrix: ViewportMatrix::new(),
            selected_request: None,
            status: None,
        }
    }

    fn ui(&mut self, ctx: &egui::Context, palette: &Palette) {
        if !self.open {
            return;
        }
        let screen = ctx.content_rect();
        let rect = egui::Rect::from_min_size(
            egui::Pos2::new(screen.max.x - 460.0, screen.min.y + 64.0),
            egui::Vec2::new(440.0, (screen.height() - 96.0).max(240.0)),
        );
        egui::Area::new(egui::Id::unique("mirage-devtools"))
            .fixed_pos(rect.min)
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                ui.set_width(rect.width());
                egui::Frame::new()
                    .fill(palette.surface_high)
                    .stroke(egui::Stroke::new(1.0, palette.rim))
                    .corner_radius(egui::CornerRadius::same(12))
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(rect.width() - 20.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new("Developer tools")
                                    .color(palette.text)
                                    .size(13.0),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.add(egui::Button::new("✕").frame(false)).clicked() {
                                        self.open = false;
                                    }
                                },
                            );
                        });
                        ui.horizontal(|ui| {
                            for (tab, label) in [
                                (DevTab::Requests, "Requests"),
                                (DevTab::Storage, "Storage"),
                                (DevTab::Matrix, "Viewports"),
                            ] {
                                let selected = self.tab == tab;
                                let text =
                                    egui::RichText::new(label).size(12.0).color(if selected {
                                        palette.accent
                                    } else {
                                        palette.text_dim
                                    });
                                if ui.add(egui::Button::new(text).frame(selected)).clicked() {
                                    self.tab = tab;
                                }
                            }
                        });
                        ui.separator();
                        match self.tab {
                            DevTab::Requests => self.requests_ui(ui, palette),
                            DevTab::Storage => self.storage_ui(ui, palette),
                            DevTab::Matrix => self.matrix_ui(ui, palette),
                        }
                        if let Some(status) = self.status.clone() {
                            ui.label(egui::RichText::new(status).color(palette.danger).size(11.0));
                        }
                    });
            });
    }

    fn requests_ui(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        if self.recorder.entries().is_empty() {
            ui.label(
                egui::RichText::new("No requests recorded yet.")
                    .color(palette.text_dim)
                    .size(12.0),
            );
            return;
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            let entries: Vec<(usize, String, String)> = self
                .recorder
                .entries()
                .iter()
                .enumerate()
                .map(|(index, request)| (index, request.method.clone(), request.url.to_string()))
                .collect();
            for (index, method, url) in entries {
                let selected = self.selected_request == Some(index);
                let text = format!("{method} {url}");
                let short = if text.chars().count() > 56 {
                    format!("{}…", text.chars().take(55).collect::<String>())
                } else {
                    text
                };
                if ui
                    .add(
                        egui::Button::new(egui::RichText::new(short).size(11.0).color(
                            if selected {
                                palette.accent
                            } else {
                                palette.text
                            },
                        ))
                        .frame(selected),
                    )
                    .clicked()
                {
                    self.selected_request = Some(index);
                }
            }
        });
        if let Some(index) = self.selected_request {
            if let Some(request) = self.recorder.entries().get(index) {
                ui.separator();
                let curl = request.to_curl();
                ui.label(
                    egui::RichText::new(&curl)
                        .monospace()
                        .size(10.0)
                        .color(palette.text_dim),
                );
                if ui.button("Copy as cURL").clicked() {
                    self.status = Some(match arboard::Clipboard::new() {
                        Ok(mut clipboard) => match clipboard.set_text(curl) {
                            Ok(()) => "cURL command copied".to_string(),
                            Err(e) => format!("clipboard error: {e}"),
                        },
                        Err(e) => format!("clipboard unavailable: {e}"),
                    });
                }
            }
        }
    }

    fn storage_ui(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        ui.label(
            egui::RichText::new(format!(
                "{} cookies · {} localStorage entries",
                self.storage.cookies().len(),
                self.storage.local_storage().len()
            ))
            .color(palette.text_dim)
            .size(12.0),
        );
        egui::ScrollArea::vertical()
            .max_height(240.0)
            .show(ui, |ui| {
                for cookie in self.storage.cookies() {
                    ui.label(
                        egui::RichText::new(format!(
                            "{} {}={}",
                            cookie.domain, cookie.name, cookie.value
                        ))
                        .monospace()
                        .size(10.0)
                        .color(palette.text),
                    );
                }
                for record in self.storage.local_storage() {
                    ui.label(
                        egui::RichText::new(format!(
                            "{} :: {} = {}",
                            record.origin, record.key, record.value
                        ))
                        .monospace()
                        .size(10.0)
                        .color(palette.text_dim),
                    );
                }
            });
        ui.horizontal(|ui| {
            if ui.button("Export JSON").clicked() {
                match self.storage.export_json() {
                    Ok(json) => {
                        let file = rfd::FileDialog::new()
                            .set_file_name("mirage-storage.json")
                            .save_file();
                        self.status = Some(match file {
                            Some(path) => match std::fs::write(&path, json) {
                                Ok(()) => format!("exported to {}", path.display()),
                                Err(e) => format!("write failed: {e}"),
                            },
                            None => "export cancelled".to_string(),
                        });
                    }
                    Err(e) => self.status = Some(format!("serialise failed: {e}")),
                }
            }
            if ui.button("Import JSON").clicked() {
                let file = rfd::FileDialog::new()
                    .add_filter("JSON", &["json"])
                    .pick_file();
                self.status = Some(match file {
                    Some(path) => match std::fs::read_to_string(&path) {
                        Ok(text) => match self.storage.import_json(&text) {
                            Ok(count) => format!("imported {count} records"),
                            Err(e) => format!("parse failed: {e}"),
                        },
                        Err(e) => format!("read failed: {e}"),
                    },
                    None => "import cancelled".to_string(),
                });
            }
        });
    }

    fn matrix_ui(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        let (x, y) = self.matrix.scroll();
        ui.label(
            egui::RichText::new(format!("shared scroll: {x:.0}, {y:.0}"))
                .color(palette.text_dim)
                .size(12.0),
        );
        for (class, viewport) in [
            ("desktop", self.matrix.viewports()[0]),
            ("tablet", self.matrix.viewports()[1]),
            ("mobile", self.matrix.viewports()[2]),
        ] {
            ui.label(
                egui::RichText::new(format!(
                    "{class}: {}×{} @ {:.2}",
                    viewport.width, viewport.height, viewport.scale
                ))
                .monospace()
                .size(11.0)
                .color(palette.text),
            );
        }
        ui.horizontal(|ui| {
            if ui.button("Scroll down").clicked() {
                self.matrix.scroll_by(0.0, 200.0);
            }
            if ui.button("Scroll up").clicked() {
                self.matrix.scroll_by(0.0, -200.0);
            }
            if ui.button("Reset").clicked() {
                self.matrix.scroll_to(0.0, 0.0);
            }
        });
    }
}

// ---------------------------------------------------------------------------
// The app
// ---------------------------------------------------------------------------

/// The winit application.
pub struct MirageApp {
    engine: Arc<ServoEngine>,
    host: ServoHost,
    compositor: Option<Compositor>,
    glass: Option<GlassPipeline>,
    egui_ctx: egui::Context,
    egui_state: Option<egui_winit::State>,
    egui_renderer: Option<egui_wgpu::Renderer>,
    backdrop: Option<(wgpu::Texture, wgpu::TextureView)>,
    window: Option<Arc<Window>>,
    shell: Shell,
    state: ShellState,
    devtools: DevTools,
    events: tokio::sync::broadcast::Receiver<EngineEvent>,
    tabs: Vec<TabState>,
    active: Option<TabId>,
    options: LaunchOptions,
    pending: Vec<ShellAction>,
    pane_rects: Vec<(TabId, egui::Rect)>,
    glass_panels: Vec<(egui::Rect, GlassMaterial)>,
    pointer: Option<PhysicalPosition<f64>>,
    last_frame: Instant,
    frames_drawn: u64,
}

impl MirageApp {
    fn new(engine: ServoEngine, host: ServoHost, options: LaunchOptions) -> Self {
        let events = engine.events();
        let mut state = ShellState::default();
        state.zen = options.zen;
        let mut app = Self {
            engine: Arc::new(engine),
            host,
            compositor: None,
            glass: None,
            egui_ctx: egui::Context::default(),
            egui_state: None,
            egui_renderer: None,
            backdrop: None,
            window: None,
            shell: Shell::new(),
            state,
            devtools: DevTools::new(),
            events,
            tabs: Vec::new(),
            active: None,
            options,
            pending: Vec::new(),
            pane_rects: Vec::new(),
            glass_panels: Vec::new(),
            pointer: None,
            last_frame: Instant::now(),
            frames_drawn: 0,
        };
        apply_palette(&app.egui_ctx, &OBSIDIAN);
        app
    }

    fn create_window(&mut self, event_loop: &ActiveEventLoop) -> Result<(), Box<dyn Error>> {
        let attributes = Window::default_attributes()
            .with_title("Mirage")
            .with_inner_size(LogicalSize::new(1440.0, 900.0))
            .with_min_inner_size(LogicalSize::new(640.0, 420.0))
            .with_transparent(false);
        let window = Arc::new(event_loop.create_window(attributes)?);

        let compositor = Compositor::new(window.clone())?;
        let glass = GlassPipeline::new(compositor.device(), compositor.format());
        let (width, height) = compositor.size();
        let backdrop = Some(compositor.create_offscreen(width, height));

        let egui_state = egui_winit::State::new(
            self.egui_ctx.clone(),
            egui::ViewportId::ROOT,
            window.as_ref(),
            Some(window.scale_factor() as f32),
            window.theme(),
            None,
        );
        let egui_renderer = egui_wgpu::Renderer::new(
            compositor.device(),
            compositor.format(),
            egui_wgpu::RendererOptions::default(),
        );

        self.window = Some(window);
        self.compositor = Some(compositor);
        self.glass = Some(glass);
        self.backdrop = backdrop;
        self.egui_state = Some(egui_state);
        self.egui_renderer = Some(egui_renderer);

        // Open the first tab.
        let container = container_from_arg(self.options.container.as_deref());
        let url = self
            .options
            .url
            .as_deref()
            .and_then(normalize_url)
            .and_then(|u| url::Url::parse(&u).ok());
        let tab = self.engine.create_tab(TabRequest {
            container,
            workspace: WorkspaceId::new(1),
            url,
            ephemeral: self.options.private,
            viewport: Viewport::default(),
        })?;
        self.active = Some(tab);
        self.state.split.set_panes(vec![tab]);
        self.host.set_active(tab);
        self.refresh_tabs();
        Ok(())
    }

    fn refresh_tabs(&mut self) {
        self.tabs = self.engine.tabs();
        if let Some(active) = self.active {
            if let Some(tab) = self.tabs.iter().find(|t| t.id == active) {
                self.state.security = tab.security;
                self.state.blocked = tab.blocked_requests;
                if !self.state.url_focused {
                    self.state.url_input =
                        tab.url.as_ref().map(|u| u.to_string()).unwrap_or_default();
                }
            }
        }
    }

    fn drain_events(&mut self) {
        loop {
            match self.events.try_recv() {
                Ok(event) => self.handle_event(event),
                Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "engine event bus lagged");
                }
                Err(tokio::sync::broadcast::error::TryRecvError::Closed) => break,
            }
        }
    }

    fn handle_event(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::TitleChanged { tab, title } => {
                if let Some(entry) = self.tabs.iter_mut().find(|t| t.id == tab) {
                    entry.title = title;
                }
            }
            EngineEvent::LoadStarted { tab, url } => {
                if let Some(entry) = self.tabs.iter_mut().find(|t| t.id == tab) {
                    entry.loading = true;
                    entry.url = Some(url);
                }
            }
            EngineEvent::LoadFinished { tab, success, .. } => {
                if let Some(entry) = self.tabs.iter_mut().find(|t| t.id == tab) {
                    entry.loading = false;
                }
                if !success {
                    self.state.status = Some(format!("{tab} failed to load"));
                }
            }
            EngineEvent::RequestSeen { request, .. } => {
                self.devtools.recorder.record(
                    request.method.clone(),
                    request.url.clone(),
                    Vec::new(),
                    None,
                );
            }
            EngineEvent::RequestBlocked { tab, reason, .. } => {
                if let Some(entry) = self.tabs.iter_mut().find(|t| t.id == tab) {
                    entry.blocked_requests = entry.blocked_requests.saturating_add(1);
                    self.state.blocked = entry.blocked_requests;
                }
                tracing::debug!(%tab, ?reason, "request blocked");
            }
            EngineEvent::AmbientColor { rgba, .. } => {
                self.state.ambient = rgba;
            }
            EngineEvent::MediaDetected { candidate, .. } => {
                self.state.media_chip = candidate.title.clone();
            }
            EngineEvent::ConsoleMessage { level, message, .. } => {
                tracing::debug!(?level, "{message}");
            }
            EngineEvent::Closed { tab } => {
                if self.active == Some(tab) {
                    self.active = self.tabs.first().map(|t| t.id);
                }
            }
            EngineEvent::Crashed { tab, reason } => {
                self.state.status = Some(format!("{tab} crashed: {reason}"));
            }
            _ => {}
        }
    }

    fn apply_actions(&mut self) {
        let actions = std::mem::take(&mut self.pending);
        for action in actions {
            let result = self.apply_action(action);
            if let Err(error) = result {
                self.state.status = Some(error.to_string());
            }
        }
    }

    fn apply_action(&mut self, action: ShellAction) -> Result<(), EngineError> {
        match action {
            ShellAction::Navigate(text) => {
                let Some(tab) = self.active else {
                    return Ok(());
                };
                let Some(url) = normalize_url(&text).and_then(|u| url::Url::parse(&u).ok()) else {
                    self.state.status = Some(format!("not a valid address: {text}"));
                    return Ok(());
                };
                self.engine.navigate(tab, url)?;
            }
            ShellAction::NewTab => {
                let container = container_from_arg(self.options.container.as_deref());
                let tab = self.engine.create_tab(TabRequest {
                    container,
                    workspace: WorkspaceId::new(1),
                    url: None,
                    ephemeral: self.options.private,
                    viewport: Viewport::default(),
                })?;
                self.active = Some(tab);
                self.host.set_active(tab);
                let mut panes = self.state.split.panes.clone();
                panes.push(tab);
                self.state.split.set_panes(panes);
            }
            ShellAction::CloseTab(tab) => {
                self.engine.close_tab(tab)?;
                if let Some(compositor) = &mut self.compositor {
                    compositor.forget_tab(tab);
                }
                let panes: Vec<TabId> = self
                    .state
                    .split
                    .panes
                    .iter()
                    .copied()
                    .filter(|t| *t != tab)
                    .collect();
                if panes.is_empty() {
                    self.state.split.set_panes(Vec::new());
                } else {
                    self.state.split.set_panes(panes);
                }
                if self.active == Some(tab) {
                    self.active = self.state.split.panes.first().copied();
                    if let Some(active) = self.active {
                        self.host.set_active(active);
                    }
                }
            }
            ShellAction::FocusTab(tab) => {
                if self.tabs.iter().any(|t| t.id == tab) {
                    self.active = Some(tab);
                    self.host.set_active(tab);
                    self.state.split.set_panes(vec![tab]);
                }
            }
            ShellAction::Reload => {
                if let Some(tab) = self.active {
                    self.engine.reload(tab, false)?;
                }
            }
            ShellAction::ReloadBypassCache => {
                if let Some(tab) = self.active {
                    self.engine.reload(tab, true)?;
                }
            }
            ShellAction::Back => {
                if let Some(tab) = self.active {
                    self.engine.go_back(tab)?;
                }
            }
            ShellAction::Forward => {
                if let Some(tab) = self.active {
                    self.engine.go_forward(tab)?;
                }
            }
            ShellAction::Stop => {
                if let Some(tab) = self.active {
                    self.engine.stop(tab)?;
                }
            }
            ShellAction::ToggleZen => {}
            ShellAction::ToggleRailPin => {}
            ShellAction::SetSplit(count) => {
                let available: Vec<TabId> = self.tabs.iter().map(|t| t.id).collect();
                self.state.split.set_count(count, &available);
            }
            ShellAction::RotateExit => {
                // The exit node is owned by mirage-net; until it is linked the
                // shell says so instead of pretending to rotate.
                self.state.status = Some(
                    "exit rotation is owned by mirage-net, which is not linked into this build"
                        .to_string(),
                );
            }
            ShellAction::OpenPalette | ShellAction::ClosePalette => {}
            ShellAction::QuickPeek(tab) => self.state.quick_peek = Some(tab),
            ShellAction::CloseQuickPeek => self.state.quick_peek = None,
            ShellAction::ToggleDevTools => self.devtools.open = !self.devtools.open,
            ShellAction::CopyUrl => {
                if let Some(tab) = self.active {
                    if let Some(url) = self
                        .tabs
                        .iter()
                        .find(|t| t.id == tab)
                        .and_then(|t| t.url.clone())
                    {
                        match arboard::Clipboard::new() {
                            Ok(mut clipboard) => {
                                if let Err(e) = clipboard.set_text(url.to_string()) {
                                    self.state.status = Some(format!("clipboard error: {e}"));
                                }
                            }
                            Err(e) => {
                                self.state.status = Some(format!("clipboard unavailable: {e}"));
                            }
                        }
                    }
                }
            }
            ShellAction::HibernateTab(tab) => {
                self.engine.hibernate(tab)?;
            }
        }
        Ok(())
    }

    fn resize(&mut self, width: u32, height: u32) {
        let Some(compositor) = &mut self.compositor else {
            return;
        };
        compositor.resize(width, height);
        self.backdrop = Some(compositor.create_offscreen(width, height));
        self.host.resize_active(width, height);
    }

    fn redraw(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        if self.compositor.is_none() {
            return;
        }

        // 1. Engine progress.
        self.host.pump();
        self.host.paint();
        self.drain_events();
        self.refresh_tabs();

        // 2. Upload new frames.
        if let Some(compositor) = &mut self.compositor {
            for (tab, _) in &self.pane_rects {
                if let Some(frame) = self.engine.take_frame(*tab) {
                    compositor.upload_frame(*tab, &frame);
                }
            }
        }

        // 3. Shell.
        let raw_input = match &mut self.egui_state {
            Some(state) => state.take_egui_input(&window),
            None => return,
        };
        let mut actions = Vec::new();
        let mut pane_rects = Vec::new();
        let mut glass_panels = Vec::new();
        let full_output = self.egui_ctx.clone().run_pass(raw_input, |ctx| {
            let data = ShellData::new(&self.tabs, self.active);
            let output = self.shell.ui(ctx, &mut self.state, &data);
            actions.extend(output.actions);
            pane_rects = output.pane_rects;
            glass_panels = output.glass_panels;
            self.devtools.ui(ctx, &self.state.palette);
        });
        self.pending.extend(actions);
        self.pane_rects = pane_rects;
        self.glass_panels = glass_panels;
        self.apply_actions();

        if let Some(state) = &mut self.egui_state {
            state.handle_platform_output(&window, full_output.platform_output.clone());
        }
        let pixels_per_point = full_output.pixels_per_point;
        let primitives = self
            .egui_ctx
            .tessellate(full_output.shapes, pixels_per_point);

        let Some(compositor) = self.compositor.as_mut() else {
            return;
        };

        // 4. Textures.
        if let Some(renderer) = &mut self.egui_renderer {
            for (id, deltas) in &full_output.textures_delta.set {
                for delta in deltas {
                    renderer.update_texture(compositor.device(), compositor.queue(), *id, delta);
                }
            }
        }

        // 5. Acquire the swapchain image.
        let surface_frame = match compositor.acquire() {
            Ok(frame) => frame,
            Err(CompositorError::SkipFrame) => return,
            Err(error) => {
                self.state.status = Some(error.to_string());
                return;
            }
        };
        let surface_view = surface_frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let (width, height) = compositor.size();

        // 6. Pages into the backdrop, blit, frost.
        let quads: Vec<PageQuad> = self
            .pane_rects
            .iter()
            .map(|(tab, rect)| {
                PageQuad::new(
                    *tab,
                    rect.min.x * pixels_per_point,
                    rect.min.y * pixels_per_point,
                    rect.width() * pixels_per_point,
                    rect.height() * pixels_per_point,
                )
            })
            .collect();

        let mut encoder =
            compositor
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mirage-frame"),
                });

        if let Some((_, backdrop_view)) = &self.backdrop {
            compositor.draw_pages(
                &mut encoder,
                backdrop_view,
                wgpu::Color {
                    r: 0.043,
                    g: 0.047,
                    b: 0.063,
                    a: 1.0,
                },
                &quads,
            );
            compositor.blit(&mut encoder, &surface_view, backdrop_view);

            if let Some(glass) = &self.glass {
                let panels: Vec<GlassPanel> = self
                    .glass_panels
                    .iter()
                    .map(|(rect, material)| {
                        GlassPanel::new(*rect, pixels_per_point, &material.scaled(pixels_per_point))
                    })
                    .collect();
                glass.draw(
                    compositor.device(),
                    compositor.queue(),
                    &mut encoder,
                    &surface_view,
                    backdrop_view,
                    &panels,
                    (width, height),
                );
            }
        }

        let screen_descriptor = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [width, height],
            pixels_per_point,
        };
        let user_buffers = match &mut self.egui_renderer {
            Some(renderer) => renderer.update_buffers(
                compositor.device(),
                compositor.queue(),
                &mut encoder,
                &primitives,
                &screen_descriptor,
            ),
            None => Vec::new(),
        };
        compositor.queue().submit(
            user_buffers
                .into_iter()
                .chain(std::iter::once(encoder.finish())),
        );

        // 7. egui on top.
        let mut ui_encoder =
            compositor
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mirage-egui"),
                });
        {
            let pass = ui_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("mirage-egui-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &surface_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if let Some(renderer) = &self.egui_renderer {
                renderer.render(&mut pass.forget_lifetime(), &primitives, &screen_descriptor);
            }
        }
        compositor.queue().submit(Some(ui_encoder.finish()));

        if let Some(renderer) = &mut self.egui_renderer {
            for id in &full_output.textures_delta.free {
                renderer.free_texture(id);
            }
        }

        compositor.present(surface_frame);
        self.frames_drawn += 1;
        self.last_frame = Instant::now();
    }
}

impl ApplicationHandler<Wake> for MirageApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        if let Err(error) = self.create_window(event_loop) {
            eprintln!("mirage: failed to create the window: {error}");
            event_loop.exit();
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: Wake) {
        // Servo has work: spin it, then draw.
        self.host.pump();
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        if let Some(state) = &mut self.egui_state {
            if let Some(window) = &self.window {
                let response = state.on_window_event(window, &event);
                if response.repaint {
                    window.request_redraw();
                }
            }
        }

        match event {
            WindowEvent::CloseRequested => {
                self.engine.shutdown();
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                self.resize(size.width, size.height);
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(compositor) = &mut self.compositor {
                    compositor.set_scale_factor(scale_factor as f32);
                }
            }
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::CursorMoved { position, .. } => {
                self.pointer = Some(position);
                if !self.state.url_focused && !self.state.palette_open {
                    if let Some((tab, rect)) = self.pane_rects.first().copied() {
                        if rect.contains(egui::Pos2::new(position.x as f32, position.y as f32)) {
                            let scale = self
                                .compositor
                                .as_ref()
                                .map_or(1.0, Compositor::scale_factor);
                            self.host.mouse_move(
                                (position.x as f32 - rect.min.x) * scale,
                                (position.y as f32 - rect.min.y) * scale,
                            );
                            let _ = tab;
                        }
                    }
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if self.state.url_focused || self.state.palette_open {
                    return;
                }
                let Some((_, rect)) = self.pane_rects.first().copied() else {
                    return;
                };
                let Some(position) = self.pointer else { return };
                let point = egui::Pos2::new(position.x as f32, position.y as f32);
                if !rect.contains(point) {
                    return;
                }
                let scale = self
                    .compositor
                    .as_ref()
                    .map_or(1.0, Compositor::scale_factor);
                let servo_button = match button {
                    MouseButton::Left => servo::MouseButton::Primary,
                    MouseButton::Right => servo::MouseButton::Secondary,
                    MouseButton::Middle => servo::MouseButton::Auxiliary,
                    MouseButton::Back => servo::MouseButton::Back,
                    MouseButton::Forward => servo::MouseButton::Forward,
                    MouseButton::Other(_) => servo::MouseButton::Other(0),
                };
                self.host.mouse_button(
                    state == ElementState::Pressed,
                    servo_button,
                    (point.x - rect.min.x) * scale,
                    (point.y - rect.min.y) * scale,
                );
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.state.url_focused || self.state.palette_open {
                    return;
                }
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (f64::from(x) * 40.0, f64::from(y) * 40.0),
                    MouseScrollDelta::PixelDelta(pos) => (pos.x, pos.y),
                };
                self.host.scroll(dx, dy);
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if self.state.url_focused || self.state.palette_open {
                    return;
                }
                if event.state == ElementState::Pressed {
                    if let Some(text) = &event.text {
                        if !text.is_empty() && !text.chars().any(char::is_control) {
                            self.host.text_input(text);
                        }
                    }
                }
                let key = match &event.logical_key {
                    WinitKey::Named(NamedKey::Enter) => {
                        Some(servo::Key::Named(servo::NamedKey::Enter))
                    }
                    WinitKey::Named(NamedKey::Tab) => Some(servo::Key::Named(servo::NamedKey::Tab)),
                    WinitKey::Named(NamedKey::Backspace) => {
                        Some(servo::Key::Named(servo::NamedKey::Backspace))
                    }
                    WinitKey::Named(NamedKey::Escape) => {
                        Some(servo::Key::Named(servo::NamedKey::Escape))
                    }
                    WinitKey::Named(NamedKey::ArrowLeft) => {
                        Some(servo::Key::Named(servo::NamedKey::ArrowLeft))
                    }
                    WinitKey::Named(NamedKey::ArrowRight) => {
                        Some(servo::Key::Named(servo::NamedKey::ArrowRight))
                    }
                    WinitKey::Named(NamedKey::ArrowUp) => {
                        Some(servo::Key::Named(servo::NamedKey::ArrowUp))
                    }
                    WinitKey::Named(NamedKey::ArrowDown) => {
                        Some(servo::Key::Named(servo::NamedKey::ArrowDown))
                    }
                    WinitKey::Named(NamedKey::Delete) => {
                        Some(servo::Key::Named(servo::NamedKey::Delete))
                    }
                    WinitKey::Character(text) => Some(servo::Key::Character(text.to_string())),
                    _ => None,
                };
                if let Some(key) = key {
                    self.host.key(
                        event.state == ElementState::Pressed,
                        key,
                        servo::Code::Unidentified,
                        servo::Modifiers::default(),
                        event.repeat,
                    );
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        // Servo needs a regular tick even when no input arrives.
        self.host.pump();
        if let Some(window) = &self.window {
            if self.engine.take_dirty() {
                window.request_redraw();
            }
        }
    }
}

impl std::fmt::Debug for MirageApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MirageApp")
            .field("tabs", &self.tabs.len())
            .field("active", &self.active)
            .field("frames_drawn", &self.frames_drawn)
            .field("has_window", &self.window.is_some())
            .finish_non_exhaustive()
    }
}

impl Drop for MirageApp {
    fn drop(&mut self) {
        self.engine.shutdown();
    }
}

/// The palette the shell starts with, for callers that want to theme the window
/// before the first frame.
#[must_use]
pub fn default_palette() -> Palette {
    OBSIDIAN
}

/// The split orientation the shell starts with.
#[must_use]
pub fn default_split_orientation() -> SplitOrientation {
    SplitOrientation::Horizontal
}

/// A tab's security state, for the window title.
#[must_use]
pub fn security_label(state: SecurityState) -> &'static str {
    match state {
        SecurityState::Secure => "secure",
        SecurityState::Insecure => "insecure",
        SecurityState::Local => "local",
        SecurityState::Unknown => "unknown",
    }
}

/// The exit summary shown in the pill, for tests and for the CLI banner.
#[must_use]
pub fn exit_banner(exit: &ExitInfo) -> String {
    exit.summary()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_adds_https_to_bare_hosts() {
        assert_eq!(
            normalize_url("example.com"),
            Some("https://example.com".to_string())
        );
        assert_eq!(
            normalize_url("https://example.com/a?b=c"),
            Some("https://example.com/a?b=c".to_string())
        );
    }

    #[test]
    fn normalize_keeps_internal_schemes() {
        assert_eq!(
            normalize_url("about:blank"),
            Some("about:blank".to_string())
        );
        assert_eq!(
            normalize_url("data:text/plain,hi"),
            Some("data:text/plain,hi".to_string())
        );
    }

    #[test]
    fn normalize_turns_phrases_into_searches() {
        let url = normalize_url("liquid glass css").unwrap();
        assert!(url.starts_with("https://duckduckgo.com/?q=liquid+glass+css"));
    }

    #[test]
    fn normalize_rejects_empty_input() {
        assert_eq!(normalize_url("   "), None);
    }

    #[test]
    fn container_arg_accepts_prefix_and_bare_numbers() {
        assert_eq!(container_from_arg(Some("ctr-7")), ContainerId::new(7));
        assert_eq!(container_from_arg(Some("7")), ContainerId::new(7));
        assert_eq!(container_from_arg(None), ContainerId::new(1));
        assert_eq!(container_from_arg(Some("personal")), ContainerId::new(1));
    }

    #[test]
    fn security_labels_are_honest() {
        assert_eq!(security_label(SecurityState::Secure), "secure");
        assert_eq!(security_label(SecurityState::Insecure), "insecure");
    }

    #[test]
    fn exit_banner_matches_the_pill() {
        let exit = ExitInfo {
            label: "WireGuard".into(),
            ip: Some("10.2.0.1".into()),
            country: None,
        };
        assert_eq!(exit_banner(&exit), "WireGuard · 10.2.0.1");
    }

    #[test]
    fn devtools_start_closed_with_empty_data() {
        let devtools = DevTools::new();
        assert!(!devtools.open);
        assert!(devtools.recorder.entries().is_empty());
        assert!(devtools.storage.cookies().is_empty());
    }

    #[test]
    fn viewport_matrix_has_three_panes() {
        let matrix = ViewportMatrix::new();
        let viewports = matrix.viewports();
        assert_eq!(viewports.len(), 3);
        assert!(viewports[0].width > viewports[1].width);
        assert!(viewports[1].width > viewports[2].width);
    }
}
