//! Real Servo 0.9.0 embedding.
//!
//! # Threading model
//!
//! Servo's [`Servo`] and [`WebView`] types are `Rc`-based and therefore `!Send`.
//! [`mirage_core::BrowserEngine`] requires `Send + Sync`, so the two are split:
//!
//! * [`ServoEngine`] is the `Send + Sync` handle the UI holds. It owns a command
//!   channel, the shared tab registry, the frame store and the event bus.
//! * [`ServoHost`] owns the actual `Servo` instance and every `WebView`. It is
//!   `!Send` and must be driven from the thread that created the window (the
//!   winit event-loop thread), because Servo's paint path uses a GL context that
//!   is bound to that thread.
//!
//! The UI calls `host.pump()` once per event-loop iteration and `host.paint()`
//! when a frame is wanted. Commands queued through [`ServoEngine`] are executed
//! by the next `pump()`.
//!
//! # Rendering
//!
//! Each tab owns a [`SoftwareRenderingContext`] sized to its viewport. Servo
//! paints into that context and we read the pixels back into a [`Frame`], which
//! the wgpu compositor (`compositor.rs`) uploads as a texture. This keeps wgpu
//! as the sole owner of the window surface, which is what lets the Liquid Glass
//! chrome composite over page content and lets split view show several tabs at
//! once. `WindowRenderingContext` exists in Servo 0.9.0 but presents through
//! surfman/GL directly, which would contend with the wgpu swapchain for the same
//! window; see `docs` in the crate root.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use crossbeam_channel::{unbounded, Receiver, Sender, TryRecvError};
use parking_lot::Mutex;
use tokio::sync::broadcast;
use url::Url;

use mirage_core::{
    BlockReason, BrowserEngine, ConsoleLevel, ContainerId, EngineError, EngineEvent,
    FilterDecision, MediaCandidate, RequestFilter, RequestMeta, ResourceType, TabId, TabRequest,
    TabState, Viewport,
};

use content_security_policy::Destination;
use servo::WebResourceResponse;
use servo::{
    ConsoleLogLevel, DeviceIntPoint, DeviceIntRect, DeviceIntSize, EventLoopWaker, LoadStatus,
    NavigationRequest, RenderingContext, Servo, ServoBuilder, SoftwareRenderingContext,
    WebResourceLoad, WebView, WebViewBuilder, WebViewDelegate,
};

/// One rendered page frame, RGBA8, top-left origin.
#[derive(Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Monotonic counter so the compositor can skip re-uploading unchanged frames.
    pub seq: u64,
}

/// Media element discovered on a page.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MediaElement {
    id: u64,
    tab: TabId,
    candidate: MediaCandidate,
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.rgba.len())
            .field("seq", &self.seq)
            .finish()
    }
}

/// Commands queued by [`ServoEngine`] and executed by [`ServoHost::pump`].
#[derive(Debug)]
enum EngineCommand {
    CreateTab { id: TabId, request: TabRequest },
    CloseTab(TabId),
    Navigate { tab: TabId, url: Url },
    Reload { tab: TabId, bypass_cache: bool },
    Back(TabId),
    Forward(TabId),
    Stop(TabId),
    SetViewport { tab: TabId, viewport: Viewport },
    SetVisible { tab: TabId, visible: bool },
    Hibernate(TabId),
    Wake(TabId),
    Eval { tab: TabId, script: String },
    Shutdown,
}

/// Shared state between the handle and the host.
struct Shared {
    tabs: Mutex<HashMap<TabId, TabState>>,
    frames: Mutex<HashMap<TabId, Frame>>,
    events: broadcast::Sender<EngineEvent>,
    frame_seq: AtomicU64,
    dirty: AtomicBool,
    closed: AtomicBool,
    /// Discovered media elements per tab.
    media_elements: Mutex<HashMap<TabId, HashMap<u64, MediaElement>>>,
    /// Next media element ID.
    next_media_id: AtomicU64,
    /// Monotonic request id shared by the engine and every tab delegate.
    next_request: AtomicU64,
}

impl Shared {
    fn emit(&self, event: EngineEvent) {
        // A send error only means no receiver is currently subscribed.
        let _ = self.events.send(event);
    }

    fn with_tab<R>(&self, tab: TabId, f: impl FnOnce(&mut TabState) -> R) -> Option<R> {
        self.tabs.lock().get_mut(&tab).map(f)
    }

    fn add_media_element(&self, tab: TabId, candidate: MediaCandidate) {
        let id = self.next_media_id.fetch_add(1, Ordering::AcqRel);
        let element = MediaElement {
            id,
            tab,
            candidate: candidate.clone(),
        };
        self.media_elements
            .lock()
            .entry(tab)
            .or_default()
            .insert(id, element);
        self.emit(EngineEvent::MediaDetected { tab, candidate });
    }

    fn remove_media_element(&self, tab: TabId, id: u64) {
        self.media_elements.lock().entry(tab).and_modify(|m| {
            m.remove(&id);
        });
    }

    fn sample_ambient_color(&self, tab: TabId, frame: &Frame) {
        // Simple dominant color sampling: downsample to 16x16 and find most common color
        // For performance, sample every Nth pixel
        let stride = (frame.width * frame.height / 256).max(1) as usize;
        let mut counts: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();

        for (i, chunk) in frame.rgba.chunks_exact(4).enumerate() {
            if i % stride != 0 {
                continue;
            }
            // Skip transparent/black/white pixels
            let alpha = chunk[3];
            if alpha < 32 {
                continue;
            }
            let r = chunk[0];
            let g = chunk[1];
            let b = chunk[2];
            // Quantize to reduce color space
            let key = ((r as u32 / 32) << 10) | ((g as u32 / 32) << 5) | (b as u32 / 32);
            *counts.entry(key).or_insert(0) += 1;
        }

        if let Some((key, _)) = counts.into_iter().max_by_key(|(_, c)| *c) {
            let r = ((key >> 10) & 0x1F) as u8 * 32 + 16;
            let g = ((key >> 5) & 0x1F) as u8 * 32 + 16;
            let b = (key & 0x1F) as u8 * 32 + 16;
            self.emit(EngineEvent::AmbientColor {
                tab,
                rgba: [r, g, b, 255],
            });
        }
    }
}

/// `Send + Sync` handle implementing [`BrowserEngine`].
pub struct ServoEngine {
    tx: Sender<EngineCommand>,
    shared: Arc<Shared>,
    filter: Arc<dyn RequestFilter>,
    next_tab: AtomicU64,
}

impl std::fmt::Debug for ServoEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServoEngine")
            .field("tabs", &self.tabs().len())
            .field("shutdown", &self.shared.closed.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl ServoEngine {
    /// Start a headless engine: Servo runs, pages load, frames are produced, but
    /// no window is involved. Used by `mirage --headless` and by integration
    /// tests.
    pub fn start_headless(
        filter: Arc<dyn RequestFilter>,
    ) -> Result<(Self, ServoHost), EngineError> {
        ServoHost::start(filter, HostMode::Headless, None)
    }

    /// Start an engine whose frames are read back for a wgpu compositor.
    ///
    /// This is the mode the desktop shell uses: Servo renders offscreen and the
    /// `compositor` module owns the window surface.
    pub fn start_offscreen(
        filter: Arc<dyn RequestFilter>,
    ) -> Result<(Self, ServoHost), EngineError> {
        ServoHost::start(filter, HostMode::Offscreen, None)
    }

    /// Like [`Self::start_offscreen`], but Servo can wake the embedder's event
    /// loop when it has work (a load finished, a frame is ready, a timer fired).
    ///
    /// The desktop shell passes a waker backed by `EventLoopProxy`; without one
    /// Servo would only make progress while the loop happens to be spinning.
    pub fn start_offscreen_with_waker(
        filter: Arc<dyn RequestFilter>,
        waker: Box<dyn EventLoopWaker>,
    ) -> Result<(Self, ServoHost), EngineError> {
        ServoHost::start(filter, HostMode::Offscreen, Some(waker))
    }

    /// The request filter every navigation is checked against.
    #[must_use]
    pub fn filter(&self) -> &Arc<dyn RequestFilter> {
        &self.filter
    }

    /// Take the most recent frame for a tab, if one has been rendered.
    #[must_use]
    pub fn take_frame(&self, tab: TabId) -> Option<Frame> {
        self.shared.frames.lock().remove(&tab)
    }

    /// Peek at the most recent frame without consuming it.
    #[must_use]
    pub fn frame(&self, tab: TabId) -> Option<Frame> {
        self.shared.frames.lock().get(&tab).cloned()
    }

    /// True when Servo produced a new frame since the last call.
    pub fn take_dirty(&self) -> bool {
        self.shared.dirty.swap(false, Ordering::AcqRel)
    }

    fn send(&self, cmd: EngineCommand) -> Result<(), EngineError> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(EngineError::Shutdown);
        }
        self.tx.send(cmd).map_err(|_| EngineError::Shutdown)
    }

    fn check_tab(&self, tab: TabId) -> Result<(), EngineError> {
        if self.shared.tabs.lock().contains_key(&tab) {
            Ok(())
        } else {
            Err(EngineError::TabNotFound(tab))
        }
    }
}

impl BrowserEngine for ServoEngine {
    fn create_tab(&self, request: TabRequest) -> Result<TabId, EngineError> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(EngineError::Shutdown);
        }
        let raw = self.next_tab.fetch_add(1, Ordering::AcqRel);
        let id = TabId::new(raw);

        let mut state = TabState::empty(id, request.container);
        state.url = request.url.clone();
        state.loading = request.url.is_some();
        state.security = request
            .url
            .as_ref()
            .map_or(mirage_core::SecurityState::Unknown, security_for);
        self.shared.tabs.lock().insert(id, state);

        self.send(EngineCommand::CreateTab { id, request })?;
        Ok(id)
    }

    fn close_tab(&self, tab: TabId) -> Result<(), EngineError> {
        self.check_tab(tab)?;
        self.shared.tabs.lock().remove(&tab);
        self.shared.frames.lock().remove(&tab);
        self.send(EngineCommand::CloseTab(tab))?;
        self.shared.emit(EngineEvent::Closed { tab });
        Ok(())
    }

    fn navigate(&self, tab: TabId, url: Url) -> Result<(), EngineError> {
        self.check_tab(tab)?;

        // Every navigation is consulted against the privacy filter before it
        // reaches Servo. `Block` short-circuits, `Rewrite` mutates the URL.
        let container = self
            .shared
            .tabs
            .lock()
            .get(&tab)
            .map_or(ContainerId::new(0), |s| s.container);
        let meta = mirage_core::RequestMeta {
            id: mirage_core::RequestId::new(
                self.shared.next_request.fetch_add(1, Ordering::AcqRel),
            ),
            url: url.clone(),
            host: url.host_str().unwrap_or_default().to_string(),
            method: "GET".to_string(),
            resource_type: mirage_core::ResourceType::Document,
            is_third_party: false,
            container,
            tab,
            initiator: None,
        };
        let url = match self.filter.decide(&meta) {
            mirage_core::FilterDecision::Allow => url,
            mirage_core::FilterDecision::Block(reason) => {
                self.shared.with_tab(tab, |s| {
                    s.loading = false;
                    s.blocked_requests = s.blocked_requests.saturating_add(1);
                });
                self.shared.emit(EngineEvent::RequestBlocked {
                    tab,
                    request: meta,
                    reason,
                });
                return Ok(());
            }
            mirage_core::FilterDecision::Rewrite(rewritten) => rewritten,
        };

        self.shared.with_tab(tab, |s| {
            s.url = Some(url.clone());
            s.loading = true;
            s.security = security_for(&url);
        });
        self.shared.emit(EngineEvent::LoadStarted {
            tab,
            url: url.clone(),
        });
        self.send(EngineCommand::Navigate { tab, url })
    }

    fn reload(&self, tab: TabId, bypass_cache: bool) -> Result<(), EngineError> {
        self.check_tab(tab)?;
        self.shared.with_tab(tab, |s| s.loading = true);
        self.send(EngineCommand::Reload { tab, bypass_cache })
    }

    fn go_back(&self, tab: TabId) -> Result<(), EngineError> {
        self.check_tab(tab)?;
        self.send(EngineCommand::Back(tab))
    }

    fn go_forward(&self, tab: TabId) -> Result<(), EngineError> {
        self.check_tab(tab)?;
        self.send(EngineCommand::Forward(tab))
    }

    fn stop(&self, tab: TabId) -> Result<(), EngineError> {
        self.check_tab(tab)?;
        self.send(EngineCommand::Stop(tab))
    }

    fn set_viewport(&self, tab: TabId, viewport: Viewport) -> Result<(), EngineError> {
        if viewport.width == 0 || viewport.height == 0 {
            return Err(EngineError::Backend(
                "viewport must be at least 1x1".to_string(),
            ));
        }
        self.check_tab(tab)?;
        self.send(EngineCommand::SetViewport { tab, viewport })
    }

    fn set_visible(&self, tab: TabId, visible: bool) -> Result<(), EngineError> {
        self.check_tab(tab)?;
        self.send(EngineCommand::SetVisible { tab, visible })
    }

    fn hibernate(&self, tab: TabId) -> Result<(), EngineError> {
        self.check_tab(tab)?;
        self.shared.with_tab(tab, |s| s.hibernated = true);
        self.send(EngineCommand::Hibernate(tab))
    }

    fn wake(&self, tab: TabId) -> Result<(), EngineError> {
        self.check_tab(tab)?;
        self.shared.with_tab(tab, |s| s.hibernated = false);
        self.send(EngineCommand::Wake(tab))
    }

    fn eval(&self, tab: TabId, script: &str) -> Result<(), EngineError> {
        self.check_tab(tab)?;
        self.send(EngineCommand::Eval {
            tab,
            script: script.to_string(),
        })
    }

    fn state(&self, tab: TabId) -> Result<TabState, EngineError> {
        self.shared
            .tabs
            .lock()
            .get(&tab)
            .cloned()
            .ok_or(EngineError::TabNotFound(tab))
    }

    fn tabs(&self) -> Vec<TabState> {
        let mut tabs: Vec<TabState> = self.shared.tabs.lock().values().cloned().collect();
        tabs.sort_by_key(|s| s.id.raw());
        tabs
    }

    fn events(&self) -> broadcast::Receiver<EngineEvent> {
        self.shared.events.subscribe()
    }

    fn shutdown(&self) {
        if self.shared.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = self.tx.send(EngineCommand::Shutdown);
        self.shared.tabs.lock().clear();
        self.shared.frames.lock().clear();
    }
}

/// How the host obtains a rendering context for each tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostMode {
    /// Software GL context per tab, pixels read back for a GPU compositor.
    Offscreen,
    /// Same, but the host is never asked to paint (no consumer).
    Headless,
}

/// Owns `Servo` and every `WebView`. `!Send`; drive it from the UI thread.
pub struct ServoHost {
    servo: Servo,
    mode: HostMode,
    rx: Receiver<EngineCommand>,
    tx: Sender<EngineCommand>,
    shared: Arc<Shared>,
    filter: Arc<dyn RequestFilter>,
    views: HashMap<TabId, TabView>,
    visible: HashSet<TabId>,
    active: Option<TabId>,
    next_request: u64,
    shutdown: bool,
}

struct TabView {
    webview: WebView,
    context: std::rc::Rc<dyn RenderingContext>,
    viewport: Viewport,
}

impl std::fmt::Debug for ServoHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServoHost")
            .field("mode", &self.mode)
            .field("views", &self.views.len())
            .field("active", &self.active)
            .finish_non_exhaustive()
    }
}

impl ServoHost {
    fn start(
        filter: Arc<dyn RequestFilter>,
        mode: HostMode,
        waker: Option<Box<dyn EventLoopWaker>>,
    ) -> Result<(ServoEngine, ServoHost), EngineError> {
        let (tx, rx) = unbounded();
        let (events, _) = broadcast::channel(2048);
        let shared = Arc::new(Shared {
            tabs: Mutex::new(HashMap::new()),
            frames: Mutex::new(HashMap::new()),
            events,
            frame_seq: AtomicU64::new(0),
            dirty: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            media_elements: Mutex::new(HashMap::new()),
            next_media_id: AtomicU64::new(1),
            next_request: AtomicU64::new(1),
        });

        let mut builder = ServoBuilder::default();
        if let Some(waker) = waker {
            builder = builder.event_loop_waker(waker);
        }
        let servo = builder.build();

        let engine = ServoEngine {
            tx: tx.clone(),
            shared: shared.clone(),
            filter: filter.clone(),
            next_tab: AtomicU64::new(1),
        };
        let host = ServoHost {
            servo,
            mode,
            rx,
            tx,
            shared,
            filter,
            views: HashMap::new(),
            visible: HashSet::new(),
            active: None,
            next_request: 1,
            shutdown: false,
        };
        Ok((engine, host))
    }

    /// The Servo instance, for callers that need `site_data_manager` etc.
    #[must_use]
    pub fn servo(&self) -> &Servo {
        &self.servo
    }

    /// The tab currently receiving input.
    #[must_use]
    pub fn active(&self) -> Option<TabId> {
        self.active
    }

    /// Make `tab` the tab that receives input and is painted.
    pub fn set_active(&mut self, tab: TabId) {
        if !self.views.contains_key(&tab) {
            return;
        }
        self.active = Some(tab);
        for (id, view) in &self.views {
            view.webview.set_focused(*id == tab);
        }
    }

    /// Execute queued commands, then let Servo process its own event queue.
    ///
    /// Returns the number of commands executed.
    pub fn pump(&mut self) -> usize {
        let mut executed = 0;
        loop {
            match self.rx.try_recv() {
                Ok(cmd) => {
                    self.execute(cmd);
                    executed += 1;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.shutdown = true;
                    break;
                }
            }
        }
        if !self.shutdown {
            self.servo.spin_event_loop();
        }
        executed
    }

    fn execute(&mut self, cmd: EngineCommand) {
        match cmd {
            EngineCommand::CreateTab { id, request } => self.create_tab(id, request),
            EngineCommand::CloseTab(tab) => {
                self.views.remove(&tab);
                self.visible.remove(&tab);
                if self.active == Some(tab) {
                    self.active = None;
                }
            }
            EngineCommand::Navigate { tab, url } => {
                if let Some(view) = self.views.get(&tab) {
                    view.webview.load(url);
                }
            }
            EngineCommand::Reload { tab, bypass_cache } => {
                if let Some(view) = self.views.get(&tab) {
                    if bypass_cache {
                        view.webview
                            .evaluate_javascript("location.reload(true)", |_| {});
                    } else {
                        view.webview.reload();
                    }
                }
            }
            EngineCommand::Back(tab) => {
                if let Some(view) = self.views.get(&tab) {
                    if view.webview.can_go_back() {
                        view.webview.go_back(1);
                    }
                }
            }
            EngineCommand::Forward(tab) => {
                if let Some(view) = self.views.get(&tab) {
                    if view.webview.can_go_forward() {
                        view.webview.go_forward(1);
                    }
                }
            }
            EngineCommand::Stop(tab) => {
                if let Some(view) = self.views.get(&tab) {
                    // Servo 0.9.0 has no `WebView::stop`; `window.stop()` is the
                    // spec-defined way to abort an in-flight load and it is
                    // implemented by Servo's script thread.
                    view.webview.evaluate_javascript("window.stop()", |_| {});
                }
            }
            EngineCommand::SetViewport { tab, viewport } => {
                if let Some(view) = self.views.get_mut(&tab) {
                    view.viewport = viewport;
                    let size = winit::dpi::PhysicalSize::new(viewport.width, viewport.height);
                    view.context.resize(size);
                    view.webview.resize(size);
                    let _ = view.context.make_current();
                }
            }
            EngineCommand::SetVisible { tab, visible } => {
                if visible {
                    self.visible.insert(tab);
                    self.active = Some(tab);
                } else {
                    self.visible.remove(&tab);
                }
                if let Some(view) = self.views.get(&tab) {
                    if visible {
                        view.webview.show();
                    } else {
                        view.webview.hide();
                    }
                }
            }
            EngineCommand::Hibernate(tab) => {
                if let Some(view) = self.views.get(&tab) {
                    view.webview.hide();
                }
                self.visible.remove(&tab);
            }
            EngineCommand::Wake(tab) => {
                if let Some(view) = self.views.get(&tab) {
                    view.webview.show();
                }
                self.visible.insert(tab);
            }
            EngineCommand::Eval { tab, script } => {
                if let Some(view) = self.views.get(&tab) {
                    view.webview.evaluate_javascript(script, |_| {});
                }
            }
            EngineCommand::Shutdown => {
                self.views.clear();
                self.visible.clear();
                self.shutdown = true;
            }
        }
    }

    fn create_tab(&mut self, id: TabId, request: TabRequest) {
        let viewport = request.viewport;
        let size = winit::dpi::PhysicalSize::new(viewport.width.max(1), viewport.height.max(1));

        let context: std::rc::Rc<dyn RenderingContext> = match SoftwareRenderingContext::new(size) {
            Ok(ctx) => std::rc::Rc::new(ctx),
            Err(err) => {
                self.shared.emit(EngineEvent::Crashed {
                    tab: id,
                    reason: format!("could not create a software rendering context: {err:?}"),
                });
                self.shared.with_tab(id, |s| s.loading = false);
                return;
            }
        };
        let _ = context.make_current();

        let delegate = std::rc::Rc::new(TabDelegate {
            tab: id,
            shared: self.shared.clone(),
            filter: self.filter.clone(),
            tx: self.tx.clone(),
        });

        let mut builder = WebViewBuilder::new(&self.servo, context.clone())
            .delegate(delegate)
            .hidpi_scale_factor(euclid::Scale::new(viewport.scale.max(0.1)));

        if let Some(url) = request.url.clone() {
            builder = builder.url(url);
        }

        let webview = builder.build();
        let tab_view = TabView {
            webview,
            context,
            viewport,
        };
        self.views.insert(id, tab_view);
        self.visible.insert(id);
        self.active = Some(id);
        self.shared.with_tab(id, |s| s.loading = true);
    }

    /// Paint every visible tab and store the resulting frames.
    ///
    /// Returns the number of frames produced. Call this after [`Self::pump`].
    pub fn paint(&mut self) -> usize {
        if self.mode == HostMode::Headless {
            return 0;
        }
        let mut produced = 0;
        let ids: Vec<TabId> = self.visible.iter().copied().collect();
        for id in ids {
            let Some(view) = self.views.get(&id) else {
                continue;
            };
            if view.context.make_current().is_err() {
                continue;
            }
            view.webview.paint();

            let rect = DeviceIntRect::from_origin_and_size(
                DeviceIntPoint::origin(),
                DeviceIntSize::new(view.viewport.width as i32, view.viewport.height as i32),
            );
            let Some(image) = view.context.read_to_image(rect) else {
                continue;
            };
            let seq = self.shared.frame_seq.fetch_add(1, Ordering::AcqRel);
            let frame = Frame {
                width: image.width(),
                height: image.height(),
                rgba: image.into_raw(),
                seq,
            };
            self.shared.frames.lock().insert(id, frame);
            produced += 1;
        }
        if produced > 0 {
            self.shared.dirty.store(true, Ordering::Release);
        }
        produced
    }

    /// Forward a wheel scroll to the active tab.
    pub fn scroll(&self, dx: f64, dy: f64) {
        use servo::{InputEvent, Modifiers, WheelDelta, WheelEvent, WheelMode};
        let Some(id) = self.active else { return };
        let Some(view) = self.views.get(&id) else {
            return;
        };
        view.webview
            .notify_input_event(InputEvent::Wheel(WheelEvent::new(
                WheelDelta {
                    x: dx,
                    y: dy,
                    z: 0.0,
                    mode: WheelMode::DeltaPixel,
                },
                servo::DevicePoint::default().into(),
                Modifiers::default(),
            )));
    }

    /// Forward a wheel scroll at a specific point to the active tab.
    pub fn scroll_at(&self, dx: f64, dy: f64, x: f32, y: f32) {
        use servo::{InputEvent, Modifiers, WheelDelta, WheelEvent, WheelMode};
        let Some(id) = self.active else { return };
        let Some(view) = self.views.get(&id) else {
            return;
        };
        view.webview
            .notify_input_event(InputEvent::Wheel(WheelEvent::new(
                WheelDelta {
                    x: dx,
                    y: dy,
                    z: 0.0,
                    mode: WheelMode::DeltaPixel,
                },
                servo::DevicePoint::new(x, y).into(),
                Modifiers::default(),
            )));
    }

    /// Move the pointer over the active tab, in device pixels.
    pub fn mouse_move(&self, x: f32, y: f32) {
        use servo::{InputEvent, MouseMoveEvent};
        let Some(id) = self.active else { return };
        let Some(view) = self.views.get(&id) else {
            return;
        };
        view.webview
            .notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(
                servo::DevicePoint::new(x, y).into(),
            )));
    }

    /// Press or release a mouse button over the active tab.
    pub fn mouse_button(&self, pressed: bool, button: servo::MouseButton, x: f32, y: f32) {
        use servo::{InputEvent, MouseButtonAction, MouseButtonEvent};
        let Some(id) = self.active else { return };
        let Some(view) = self.views.get(&id) else {
            return;
        };
        let action = if pressed {
            MouseButtonAction::Down
        } else {
            MouseButtonAction::Up
        };
        view.webview
            .notify_input_event(InputEvent::MouseButton(MouseButtonEvent::new(
                action,
                button,
                servo::DevicePoint::new(x, y).into(),
            )));
    }

    /// Forward a key press or release to the active tab.
    pub fn key(
        &self,
        pressed: bool,
        key: servo::Key,
        code: servo::Code,
        modifiers: servo::Modifiers,
        repeat: bool,
    ) {
        use servo::{InputEvent, KeyState, KeyboardEvent, Location};
        let Some(id) = self.active else { return };
        let Some(view) = self.views.get(&id) else {
            return;
        };
        let state = if pressed {
            KeyState::Down
        } else {
            KeyState::Up
        };
        view.webview
            .notify_input_event(InputEvent::Keyboard(KeyboardEvent::new_without_event(
                state,
                key,
                code,
                Location::Standard,
                modifiers,
                repeat,
                false,
            )));
    }

    /// Forward committed text (IME / character input) to the active tab.
    pub fn text_input(&self, text: &str) {
        use servo::{InputEvent, Key, KeyState, KeyboardEvent, Location, Modifiers};
        let Some(id) = self.active else { return };
        let Some(view) = self.views.get(&id) else {
            return;
        };
        for ch in text.chars() {
            view.webview.notify_input_event(InputEvent::Keyboard(
                KeyboardEvent::new_without_event(
                    KeyState::Down,
                    Key::Character(ch.to_string()),
                    servo::Code::Unidentified,
                    Location::Standard,
                    Modifiers::default(),
                    false,
                    false,
                ),
            ));
            view.webview.notify_input_event(InputEvent::Keyboard(
                KeyboardEvent::new_without_event(
                    KeyState::Up,
                    Key::Character(ch.to_string()),
                    servo::Code::Unidentified,
                    Location::Standard,
                    Modifiers::default(),
                    false,
                    false,
                ),
            ));
        }
    }

    /// Resize the active tab's viewport.
    pub fn resize_active(&mut self, width: u32, height: u32) {
        let Some(id) = self.active else { return };
        let Some(view) = self.views.get_mut(&id) else {
            return;
        };
        let size = winit::dpi::PhysicalSize::new(width.max(1), height.max(1));
        view.viewport.width = size.width;
        view.viewport.height = size.height;
        view.context.resize(size);
        view.webview.resize(size);
    }

    /// True once `shutdown()` has been observed.
    #[must_use]
    pub fn is_shutdown(&self) -> bool {
        self.shutdown
    }
}

impl Drop for ServoHost {
    fn drop(&mut self) {
        self.views.clear();
    }
}

/// Per-tab delegate translating Servo callbacks into [`EngineEvent`]s.
struct TabDelegate {
    tab: TabId,
    shared: Arc<Shared>,
    filter: Arc<dyn RequestFilter>,
    /// Command channel back into the host, used to re-issue a rewritten
    /// main-frame navigation.
    tx: Sender<EngineCommand>,
}

impl TabDelegate {
    fn set_url(&self, url: &Url) {
        self.shared
            .with_tab(self.tab, |s| s.url = Some(url.clone()));
    }

    fn check_request(&self, url: &Url, resource_type: ResourceType) -> FilterDecision {
        let container = self
            .shared
            .tabs
            .lock()
            .get(&self.tab)
            .map_or(ContainerId::new(0), |s| s.container);
        let meta = RequestMeta {
            id: mirage_core::RequestId::new(
                self.shared.next_request.fetch_add(1, Ordering::AcqRel),
            ),
            url: url.clone(),
            host: url.host_str().unwrap_or_default().to_string(),
            method: "GET".to_string(),
            resource_type,
            is_third_party: false,
            container,
            tab: self.tab,
            initiator: None,
        };
        self.filter.decide(&meta)
    }

    /// Build the [`RequestMeta`] recorded for a request this tab made.
    fn meta_for(&self, url: &Url, resource_type: ResourceType) -> RequestMeta {
        let container = self
            .shared
            .tabs
            .lock()
            .get(&self.tab)
            .map_or(ContainerId::new(0), |s| s.container);
        RequestMeta {
            id: mirage_core::RequestId::new(
                self.shared.next_request.fetch_add(1, Ordering::AcqRel),
            ),
            url: url.clone(),
            host: url.host_str().unwrap_or_default().to_string(),
            method: "GET".to_string(),
            resource_type,
            is_third_party: false,
            container,
            tab: self.tab,
            initiator: None,
        }
    }
}

impl WebViewDelegate for TabDelegate {
    fn notify_url_changed(&self, _webview: WebView, url: Url) {
        self.set_url(&url);
        self.shared
            .emit(EngineEvent::LoadCommitted { tab: self.tab, url });
    }

    fn notify_page_title_changed(&self, _webview: WebView, title: Option<String>) {
        let title = title.unwrap_or_default();
        self.shared.with_tab(self.tab, |s| s.title = title.clone());
        self.shared.emit(EngineEvent::TitleChanged {
            tab: self.tab,
            title,
        });
    }

    fn notify_load_status_changed(&self, webview: WebView, status: LoadStatus) {
        let url = webview.url();
        match status {
            LoadStatus::Started => {
                self.shared.with_tab(self.tab, |s| s.loading = true);
                if let Some(url) = url {
                    self.set_url(&url);
                    self.shared
                        .emit(EngineEvent::LoadStarted { tab: self.tab, url });
                }
            }
            LoadStatus::HeadParsed => {
                if let Some(url) = url {
                    self.set_url(&url);
                    self.shared
                        .emit(EngineEvent::LoadCommitted { tab: self.tab, url });
                }
            }
            LoadStatus::Complete => {
                self.shared.with_tab(self.tab, |s| s.loading = false);
                if let Some(url) = url {
                    self.shared.emit(EngineEvent::LoadFinished {
                        tab: self.tab,
                        url,
                        success: true,
                    });
                }
            }
            LoadStatus::Stopped => {
                self.shared.with_tab(self.tab, |s| s.loading = false);
                if let Some(url) = url {
                    self.shared.emit(EngineEvent::LoadFinished {
                        tab: self.tab,
                        url,
                        success: false,
                    });
                }
            }
        }
    }

    fn notify_history_changed(&self, _webview: WebView, _entries: Vec<Url>, _current: usize) {
        let (back, forward) = self
            .shared
            .with_tab(self.tab, |s| (s.can_go_back, s.can_go_forward))
            .unwrap_or((false, false));
        self.shared.emit(EngineEvent::HistoryChanged {
            tab: self.tab,
            can_go_back: back,
            can_go_forward: forward,
        });
    }

    fn notify_new_frame_ready(&self, _webview: WebView) {
        self.shared.dirty.store(true, Ordering::Release);
    }

    fn notify_crashed(&self, _webview: WebView, reason: String, _backtrace: Option<String>) {
        self.shared.with_tab(self.tab, |s| s.loading = false);
        self.shared.emit(EngineEvent::Crashed {
            tab: self.tab,
            reason,
        });
    }

    fn notify_closed(&self, _webview: WebView) {
        self.shared.emit(EngineEvent::Closed { tab: self.tab });
    }

    fn show_console_message(&self, _webview: WebView, level: ConsoleLogLevel, message: String) {
        let level = match level {
            ConsoleLogLevel::Log | ConsoleLogLevel::Dir | ConsoleLogLevel::Table => {
                ConsoleLevel::Log
            }
            ConsoleLogLevel::Info => ConsoleLevel::Info,
            ConsoleLogLevel::Warn => ConsoleLevel::Warn,
            ConsoleLogLevel::Error => ConsoleLevel::Error,
            ConsoleLogLevel::Debug | ConsoleLogLevel::Trace => ConsoleLevel::Debug,
        };
        self.shared.emit(EngineEvent::ConsoleMessage {
            tab: self.tab,
            level,
            message,
        });
    }

    fn request_navigation(&self, _webview: WebView, request: NavigationRequest) {
        let url = request.url.clone();
        match self.check_request(&url, ResourceType::Document) {
            FilterDecision::Allow => request.allow(),
            FilterDecision::Block(reason) => {
                self.shared.with_tab(self.tab, |s| {
                    s.blocked_requests = s.blocked_requests.saturating_add(1);
                });
                self.shared.emit(EngineEvent::RequestBlocked {
                    tab: self.tab,
                    request: self.meta_for(&url, ResourceType::Document),
                    reason,
                });
                request.deny();
            }
            FilterDecision::Rewrite(rewritten) => {
                // Servo 0.9.0's `NavigationRequest` can only be allowed or
                // denied, so the rewrite is applied by denying this request and
                // asking the host to load the rewritten URL instead.
                request.deny();
                self.shared.emit(EngineEvent::RequestBlocked {
                    tab: self.tab,
                    request: self.meta_for(&url, ResourceType::Document),
                    reason: BlockReason::UrlHygiene,
                });
                let _ = self.tx.send(EngineCommand::Navigate {
                    tab: self.tab,
                    url: rewritten,
                });
            }
        }
    }

    fn load_web_resource(&self, _webview: WebView, load: WebResourceLoad) {
        let request = load.request();
        let url = request.url.as_url().clone();
        let resource_type = resource_type_for(request.destination, request.is_for_main_frame);
        match self.check_request(&url, resource_type) {
            // Dropping the `WebResourceLoad` without intercepting it tells
            // Servo to continue the load unchanged.
            FilterDecision::Allow => {}
            FilterDecision::Block(reason) => {
                self.shared.with_tab(self.tab, |s| {
                    s.blocked_requests = s.blocked_requests.saturating_add(1);
                });
                self.shared.emit(EngineEvent::RequestBlocked {
                    tab: self.tab,
                    request: self.meta_for(&url, resource_type),
                    reason,
                });
                // The only way to abort a load in Servo 0.9.0 is to intercept
                // it and then cancel the interception.
                load.intercept(WebResourceResponse::new(url.clone()))
                    .cancel();
            }
            FilterDecision::Rewrite(rewritten) => {
                // Servo 0.9.0 exposes no way to re-issue a subresource request
                // against a different URL, so the load proceeds unmodified and
                // the embedder is told about it rather than silently dropping
                // the rewrite.
                self.shared.emit(EngineEvent::ConsoleMessage {
                    tab: self.tab,
                    level: ConsoleLevel::Warn,
                    message: format!(
                        "mirage: URL rewrite {url} -> {rewritten} not applied: \
                         Servo 0.9.0 has no in-flight subresource redirect"
                    ),
                });
            }
        }
    }
}

/// Map a Servo resource destination onto Mirage's coarser resource classes.
fn resource_type_for(destination: Destination, is_for_main_frame: bool) -> ResourceType {
    if is_for_main_frame {
        return ResourceType::Document;
    }
    match destination {
        Destination::Document | Destination::IFrame | Destination::Frame => ResourceType::Document,
        Destination::Style => ResourceType::Stylesheet,
        Destination::Script
        | Destination::ServiceWorker
        | Destination::SharedWorker
        | Destination::Worker
        | Destination::AudioWorklet
        | Destination::PaintWorklet => ResourceType::Script,
        Destination::Image => ResourceType::Image,
        Destination::Font => ResourceType::Font,
        Destination::Audio | Destination::Video | Destination::Track => ResourceType::Media,
        Destination::None
        | Destination::Embed
        | Destination::Json
        | Destination::Manifest
        | Destination::Object
        | Destination::Report
        | Destination::Text
        | Destination::WebIdentity
        | Destination::Xslt => ResourceType::Other,
    }
}

/// Map a URL scheme to the security indicator the UI shows.
#[must_use]
pub fn security_for(url: &Url) -> mirage_core::SecurityState {
    match url.scheme() {
        "https" => mirage_core::SecurityState::Secure,
        "http" => mirage_core::SecurityState::Insecure,
        "about" | "data" | "blob" | "file" => mirage_core::SecurityState::Local,
        _ => mirage_core::SecurityState::Unknown,
    }
}

/// Convenience: a `TabRequest` for a fresh tab in the default container.
#[must_use]
pub fn default_tab_request(url: Option<Url>, viewport: Viewport) -> TabRequest {
    TabRequest {
        container: ContainerId::new(1),
        workspace: mirage_core::WorkspaceId::new(1),
        url,
        ephemeral: false,
        viewport,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_debug_is_bounded() {
        let frame = Frame {
            width: 2,
            height: 2,
            rgba: vec![0; 16],
            seq: 7,
        };
        let text = format!("{frame:?}");
        assert!(text.contains("width: 2"));
        assert!(text.contains("seq: 7"));
    }

    #[test]
    fn default_request_uses_default_container() {
        let req = default_tab_request(None, Viewport::default());
        assert_eq!(req.container, ContainerId::new(1));
        assert!(!req.ephemeral);
    }
}
