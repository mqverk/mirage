//! JNI bridge: the Android app's only door into the Rust core.
//!
//! Two build configurations:
//!
//! * `--features servo` — links the real Servo-backed
//!   [`mirage_engine::ServoEngine`]. This is the shipping configuration.
//! * default — the Servo engine is not compiled in for this ABI. Every call
//!   returns a typed error that the Kotlin layer renders as
//!   "engine unavailable", never a blank page pretending to be a browser.
//!
//! Nothing here fabricates a frame, an exit IP or a tab id.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jfloat, jint, jlong, jstring, JNI_FALSE, JNI_TRUE};
use jni::{JNIEnv, JavaVM};
use parking_lot::Mutex;

use mirage_core::{ContainerId, EngineError, TabId, TabRequest, Viewport, WorkspaceId};

// ---------------------------------------------------------------------------
// Backend abstraction
// ---------------------------------------------------------------------------

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// What the JNI layer needs from an engine, independent of whether Servo is
/// linked into this build.
trait Backend: Send + Sync {
    fn create_tab(&self, request: TabRequest) -> Result<TabId, EngineError>;
    fn close_tab(&self, tab: TabId) -> Result<(), EngineError>;
    fn navigate(&self, tab: TabId, url: url::Url) -> Result<(), EngineError>;
    fn set_viewport(&self, tab: TabId, viewport: Viewport) -> Result<(), EngineError>;
    fn eval(&self, tab: TabId, script: &str) -> Result<(), EngineError>;
    fn take_frame(&self, tab: TabId) -> Option<Frame>;
    fn shutdown(&self);
}

// ---------------------------------------------------------------------------
// Servo backend
// ---------------------------------------------------------------------------

#[cfg(feature = "servo")]
mod servo_backend {
    use super::*;
    use mirage_core::{EngineEvent, RequestFilter};
    use mirage_engine::ServoEngine;

    pub struct ServoBackend {
        engine: Arc<ServoEngine>,
        _host: Box<dyn std::any::Any + Send + Sync>,
    }

    impl ServoBackend {
        pub fn start(filter: Arc<dyn RequestFilter>) -> Result<Self, EngineError> {
            let (engine, host) = ServoEngine::start_offscreen(filter)?;
            Ok(Self { engine: Arc::new(engine), _host: Box::new(host) })
        }

        pub fn events(&self) -> tokio::sync::broadcast::Receiver<EngineEvent> {
            self.engine.events()
        }
    }

    impl Backend for ServoBackend {
        fn create_tab(&self, request: TabRequest) -> Result<TabId, EngineError> {
            self.engine.create_tab(request)
        }
        fn close_tab(&self, tab: TabId) -> Result<(), EngineError> {
            self.engine.close_tab(tab)
        }
        fn navigate(&self, tab: TabId, url: url::Url) -> Result<(), EngineError> {
            self.engine.navigate(tab, url)
        }
        fn set_viewport(&self, tab: TabId, viewport: Viewport) -> Result<(), EngineError> {
            self.engine.set_viewport(tab, viewport)
        }
        fn eval(&self, tab: TabId, script: &str) -> Result<(), EngineError> {
            self.engine.eval(tab, script)
        }
        fn take_frame(&self, tab: TabId) -> Option<Frame> {
            self.engine.take_frame(tab).map(|f| Frame {
                width: f.width,
                height: f.height,
                rgba: f.rgba,
            })
        }
        fn shutdown(&self) {
            self.engine.shutdown();
        }
    }
}

// ---------------------------------------------------------------------------
// Unavailable backend (Servo not compiled for this ABI)
// ---------------------------------------------------------------------------

struct UnavailableBackend;

fn unavailable() -> EngineError {
    EngineError::Backend(
        "the Servo engine is not compiled into this build for this ABI".to_string(),
    )
}

impl Backend for UnavailableBackend {
    fn create_tab(&self, _request: TabRequest) -> Result<TabId, EngineError> {
        Err(unavailable())
    }
    fn close_tab(&self, _tab: TabId) -> Result<(), EngineError> {
        Err(unavailable())
    }
    fn navigate(&self, _tab: TabId, _url: url::Url) -> Result<(), EngineError> {
        Err(unavailable())
    }
    fn set_viewport(&self, _tab: TabId, _viewport: Viewport) -> Result<(), EngineError> {
        Err(unavailable())
    }
    fn eval(&self, _tab: TabId, _script: &str) -> Result<(), EngineError> {
        Err(unavailable())
    }
    fn take_frame(&self, _tab: TabId) -> Option<Frame> {
        None
    }
    fn shutdown(&self) {}
}

// ---------------------------------------------------------------------------
// Process-wide state
// ---------------------------------------------------------------------------

struct Bridge {
    backend: Arc<dyn Backend>,
    jvm: JavaVM,
    sink: Option<GlobalRef>,
}

static BRIDGE: Mutex<Option<Bridge>> = Mutex::new(None);
static STARTED: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------------------
// Event mapping: EngineEvent -> the JSON contract the Kotlin layer parses
// ---------------------------------------------------------------------------

#[cfg(feature = "servo")]
fn event_to_json(event: &mirage_core::EngineEvent) -> Option<String> {
    use mirage_core::EngineEvent;
    use serde_json::json;
    let payload = match event {
        EngineEvent::LoadStarted { tab, url } => {
            json!({"type": "load_start", "tab": tab.raw(), "url": url.as_str()})
        }
        EngineEvent::LoadCommitted { tab, url } => {
            json!({"type": "load_committed", "tab": tab.raw(), "url": url.as_str()})
        }
        EngineEvent::LoadFinished { tab, url, success } => {
            json!({"type": "load_finish", "tab": tab.raw(), "url": url.as_str(), "success": success})
        }
        EngineEvent::TitleChanged { tab, title } => {
            json!({"type": "title", "tab": tab.raw(), "title": title})
        }
        EngineEvent::HistoryChanged { tab, can_go_back, can_go_forward } => json!({
            "type": "history",
            "tab": tab.raw(),
            "can_go_back": can_go_back,
            "can_go_forward": can_go_forward
        }),
        EngineEvent::ConsoleMessage { tab, level, message } => json!({
            "type": "console",
            "tab": tab.raw(),
            "level": format!("{level:?}").to_lowercase(),
            "message": message
        }),
        EngineEvent::RequestBlocked { tab, request, reason } => json!({
            "type": "blocked",
            "tab": tab.raw(),
            "url": request.url.as_str(),
            "reason": format!("{reason:?}")
        }),
        EngineEvent::MediaDetected { tab, candidate } => json!({
            "type": "media",
            "tab": tab.raw(),
            "url": candidate.url.as_str()
        }),
        EngineEvent::DownloadRequested { tab, url, suggested_name } => json!({
            "type": "download",
            "tab": tab.raw(),
            "url": url.as_str(),
            "name": suggested_name
        }),
        EngineEvent::AmbientColor { tab, rgba } => json!({
            "type": "ambient",
            "tab": tab.raw(),
            "rgba": rgba
        }),
        EngineEvent::Crashed { tab, reason } => {
            json!({"type": "crashed", "tab": tab.raw(), "reason": reason})
        }
        EngineEvent::Closed { tab } => json!({"type": "closed", "tab": tab.raw()}),
        EngineEvent::RequestSeen { .. } => return None,
    };
    Some(payload.to_string())
}

#[cfg(feature = "servo")]
fn pump_events(
    jvm: JavaVM,
    sink: GlobalRef,
    mut rx: tokio::sync::broadcast::Receiver<mirage_core::EngineEvent>,
) {
    loop {
        let event = match rx.blocking_recv() {
            Ok(e) => e,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        };
        let Some(json) = event_to_json(&event) else { continue };
        let mut env = match jvm.attach_current_thread() {
            Ok(env) => env,
            Err(_) => break,
        };
        let Ok(jstr) = env.new_string(&json) else { continue };
        let _ = env.call_method(
            sink.as_obj(),
            "onNativeEvent",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&JObject::from(jstr))],
        );
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
    }
}

// ---------------------------------------------------------------------------
// JNI entry points
// ---------------------------------------------------------------------------

fn log_error(e: &EngineError) {
    eprintln!("[mirage-bridge] engine error: {e}");
}

#[no_mangle]
pub extern "system" fn Java_com_mirage_browser_MirageEngine_nativeStart(
    mut env: JNIEnv,
    _class: JClass,
    sink: JObject,
) -> jboolean {
    if STARTED.load(Ordering::Acquire) {
        return JNI_TRUE;
    }

    let jvm = match env.get_java_vm() {
        Ok(vm) => vm,
        Err(e) => {
            eprintln!("[mirage-bridge] get_java_vm failed: {e}");
            return JNI_FALSE;
        }
    };

    let global_sink = if sink.is_null() {
        None
    } else {
        match env.new_global_ref(&sink) {
            Ok(r) => Some(r),
            Err(e) => {
                eprintln!("[mirage-bridge] new_global_ref failed: {e}");
                return JNI_FALSE;
            }
        }
    };

    #[cfg(feature = "servo")]
    let backend: Arc<dyn Backend> = {
        use mirage_core::{FilterDecision, FilterStats, MatrixRule, PrivacyError, RequestFilter, RequestMeta};

        /// Documented "no filtering" policy for the Android build until
        /// mirage-privacy is linked in. Reports zero blocked requests because
        /// zero requests are filtered — which is the truth here.
        struct AllowAll;
        impl RequestFilter for AllowAll {
            fn decide(&self, _r: &RequestMeta) -> FilterDecision {
                FilterDecision::Allow
            }
            fn stats(&self) -> FilterStats {
                FilterStats::default()
            }
            fn set_matrix_rule(&self, _r: MatrixRule) -> Result<(), PrivacyError> {
                Err(PrivacyError::InvalidRule("request matrix unavailable in this build".into()))
            }
            fn matrix_rules(&self) -> Vec<MatrixRule> {
                Vec::new()
            }
            fn reload_lists(&self) -> Result<usize, PrivacyError> {
                Ok(0)
            }
            fn add_user_rule(&self, _r: &str) -> Result<(), PrivacyError> {
                Err(PrivacyError::InvalidRule("user rules unavailable in this build".into()))
            }
            fn cosmetic_selectors(&self, _host: &str) -> Vec<String> {
                Vec::new()
            }
        }

        match servo_backend::ServoBackend::start(Arc::new(AllowAll)) {
            Ok(b) => {
                if let Some(sink_ref) = global_sink.clone() {
                    let jvm_for_pump = jvm.clone();
                    let rx = b.events();
                    std::thread::Builder::new()
                        .name("mirage-events".into())
                        .spawn(move || pump_events(jvm_for_pump, sink_ref, rx))
                        .ok();
                }
                Arc::new(b)
            }
            Err(e) => {
                eprintln!("[mirage-bridge] ServoEngine::start_offscreen failed: {e}");
                return JNI_FALSE;
            }
        }
    };

    #[cfg(not(feature = "servo"))]
    let backend: Arc<dyn Backend> = {
        eprintln!("[mirage-bridge] built without the `servo` feature: engine unavailable");
        Arc::new(UnavailableBackend)
    };

    *BRIDGE.lock() = Some(Bridge { backend, jvm, sink: global_sink });
    STARTED.store(true, Ordering::Release);
    JNI_TRUE
}

#[no_mangle]
pub extern "system" fn Java_com_mirage_browser_MirageEngine_nativeShutdown(
    _env: JNIEnv,
    _class: JClass,
) {
    if let Some(bridge) = BRIDGE.lock().take() {
        bridge.backend.shutdown();
    }
    STARTED.store(false, Ordering::Release);
}

#[no_mangle]
pub extern "system" fn Java_com_mirage_browser_MirageEngine_nativeCreateTab(
    mut env: JNIEnv,
    _class: JClass,
    container_id: jlong,
    workspace_id: jlong,
    url: JString,
    ephemeral: jboolean,
    width: jint,
    height: jint,
    scale: jfloat,
) -> jlong {
    let url_str: String = match env.get_string(&url) {
        Ok(s) => s.into(),
        Err(e) => {
            eprintln!("[mirage-bridge] bad url string: {e}");
            return -1;
        }
    };

    let parsed = if url_str.is_empty() || url_str == "about:blank" {
        None
    } else {
        match url::Url::parse(&url_str) {
            Ok(u) => Some(u),
            Err(e) => {
                eprintln!("[mirage-bridge] invalid url {url_str}: {e}");
                return -1;
            }
        }
    };

    let guard = BRIDGE.lock();
    let Some(bridge) = guard.as_ref() else { return -1 };

    let request = TabRequest {
        container: ContainerId::new(container_id as u64),
        workspace: WorkspaceId::new(workspace_id as u64),
        url: parsed,
        ephemeral: ephemeral != JNI_FALSE,
        viewport: Viewport {
            width: width.max(1) as u32,
            height: height.max(1) as u32,
            scale: if scale > 0.0 { scale } else { 1.0 },
        },
    };

    match bridge.backend.create_tab(request) {
        Ok(id) => id.raw() as jlong,
        Err(e) => {
            log_error(&e);
            -1
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_mirage_browser_MirageEngine_nativeCloseTab(
    _env: JNIEnv,
    _class: JClass,
    tab_id: jlong,
) -> jboolean {
    let guard = BRIDGE.lock();
    let Some(bridge) = guard.as_ref() else { return JNI_FALSE };
    match bridge.backend.close_tab(TabId::new(tab_id as u64)) {
        Ok(()) => JNI_TRUE,
        Err(e) => {
            log_error(&e);
            JNI_FALSE
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_mirage_browser_MirageEngine_nativeNavigate(
    mut env: JNIEnv,
    _class: JClass,
    tab_id: jlong,
    url: JString,
) -> jboolean {
    let url_str: String = match env.get_string(&url) {
        Ok(s) => s.into(),
        Err(e) => {
            eprintln!("[mirage-bridge] bad url string: {e}");
            return JNI_FALSE;
        }
    };
    let parsed = match url::Url::parse(&url_str) {
        Ok(u) => u,
        Err(e) => {
            eprintln!("[mirage-bridge] invalid url {url_str}: {e}");
            return JNI_FALSE;
        }
    };

    let guard = BRIDGE.lock();
    let Some(bridge) = guard.as_ref() else { return JNI_FALSE };
    match bridge.backend.navigate(TabId::new(tab_id as u64), parsed) {
        Ok(()) => JNI_TRUE,
        Err(e) => {
            log_error(&e);
            JNI_FALSE
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_mirage_browser_MirageEngine_nativeResize(
    _env: JNIEnv,
    _class: JClass,
    tab_id: jlong,
    width: jint,
    height: jint,
    scale: jfloat,
) -> jboolean {
    let guard = BRIDGE.lock();
    let Some(bridge) = guard.as_ref() else { return JNI_FALSE };
    let viewport = Viewport {
        width: width.max(1) as u32,
        height: height.max(1) as u32,
        scale: if scale > 0.0 { scale } else { 1.0 },
    };
    match bridge.backend.set_viewport(TabId::new(tab_id as u64), viewport) {
        Ok(()) => JNI_TRUE,
        Err(e) => {
            log_error(&e);
            JNI_FALSE
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_mirage_browser_MirageEngine_nativeEval(
    mut env: JNIEnv,
    _class: JClass,
    tab_id: jlong,
    script: JString,
) -> jboolean {
    let script_str: String = match env.get_string(&script) {
        Ok(s) => s.into(),
        Err(_) => return JNI_FALSE,
    };
    let guard = BRIDGE.lock();
    let Some(bridge) = guard.as_ref() else { return JNI_FALSE };
    match bridge.backend.eval(TabId::new(tab_id as u64), &script_str) {
        Ok(()) => JNI_TRUE,
        Err(e) => {
            log_error(&e);
            JNI_FALSE
        }
    }
}

/// Copy the newest rendered frame into a caller-supplied ARGB_8888 Bitmap.
///
/// Returns false when no frame has been produced yet — the UI keeps showing the
/// previous frame rather than a fabricated one.
#[no_mangle]
pub extern "system" fn Java_com_mirage_browser_MirageEngine_nativeBlitFrame(
    mut env: JNIEnv,
    _class: JClass,
    tab_id: jlong,
    target: JObject,
) -> jboolean {
    let frame = {
        let guard = BRIDGE.lock();
        let Some(bridge) = guard.as_ref() else { return JNI_FALSE };
        match bridge.backend.take_frame(TabId::new(tab_id as u64)) {
            Some(f) => f,
            None => return JNI_FALSE,
        }
    };

    let width = frame.width as i32;
    let height = frame.height as i32;
    if width <= 0 || height <= 0 || frame.rgba.len() < (width * height * 4) as usize {
        return JNI_FALSE;
    }

    // Servo hands us RGBA8; Android wants ARGB_8888 ints.
    let mut pixels: Vec<i32> = Vec::with_capacity((width * height) as usize);
    for px in frame.rgba.chunks_exact(4) {
        let a = px[3] as i32;
        let r = px[0] as i32;
        let g = px[1] as i32;
        let b = px[2] as i32;
        pixels.push((a << 24) | (r << 16) | (g << 8) | b);
    }

    let Ok(int_array) = env.new_int_array(pixels.len() as i32) else {
        return JNI_FALSE;
    };
    if env.set_int_array_region(&int_array, 0, &pixels).is_err() {
        return JNI_FALSE;
    }

    let ok = env
        .call_method(
            &target,
            "setPixels",
            "([IIIII)V",
            &[
                JValue::Object(&JObject::from(int_array)),
                JValue::Int(0),
                JValue::Int(width),
                JValue::Int(0),
                JValue::Int(0),
                JValue::Int(width),
                JValue::Int(height),
            ],
        )
        .is_ok();

    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
        return JNI_FALSE;
    }
    if ok { JNI_TRUE } else { JNI_FALSE }
}

#[no_mangle]
pub extern "system" fn Java_com_mirage_browser_MirageEngine_nativeRotateTor(
    mut env: JNIEnv,
    _class: JClass,
) -> jstring {
    // Tor is wired by mirage-net; until that crate is linked into the Android
    // build this returns an empty string and the UI shows "Tor unavailable",
    // which is the honest state rather than a fabricated exit IP.
    env.new_string("").map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_com_mirage_browser_MirageEngine_nativeExitIp(
    mut env: JNIEnv,
    _class: JClass,
) -> jstring {
    env.new_string("").map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}
