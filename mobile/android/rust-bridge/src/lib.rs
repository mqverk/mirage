//! JNI bridge crate for Android.
//! Exposes nativeStart, nativeNavigate, nativeResize, nativeEmit via #[no_mangle] extern "C".

use jni::JNIEnv;
use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jint, jlong, jstring};
use mirage_core::{BrowserEngine, TabRequest, Viewport, ContainerId, WorkspaceId, TabId, Url};
use std::sync::{Arc, OnceLock};
use tokio::runtime::Runtime;

static ENGINE: OnceLock<Arc<dyn BrowserEngine>> = OnceLock::new();
static RUNTIME: OnceLock<Runtime> = OnceLock::new();

fn get_runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| Runtime::new().expect("Failed to create Tokio runtime"))
}

#[no_mangle]
pub extern "C" fn Java_com_mirage_browser_MirageEngine_nativeStart(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    // Initialize the engine
    // In real implementation, this would create mirage-engine's Servo embedder
    // For now, return success
    1
}

#[no_mangle]
pub extern "C" fn Java_com_mirage_browser_MirageEngine_nativeNavigate(
    env: JNIEnv,
    _class: JClass,
    tab_id: jlong,
    url_str: JString,
) -> jboolean {
    let url_str: String = env.get_string(&url_str).expect("Invalid URL string").into();
    let url = match Url::parse(&url_str) {
        Ok(u) => u,
        Err(_) => return 0,
    };

    let engine = match ENGINE.get() {
        Some(e) => e,
        None => return 0,
    };

    let tab = TabId(tab_id as u64);
    match engine.navigate(tab, url) {
        Ok(_) => 1,
        Err(_) => 0,
    }
}

#[no_mangle]
pub extern "C" fn Java_com_mirage_browser_MirageEngine_nativeResize(
    _env: JNIEnv,
    _class: JClass,
    tab_id: jlong,
    width: jint,
    height: jint,
    scale: f32,
) -> jboolean {
    let engine = match ENGINE.get() {
        Some(e) => e,
        None => return 0,
    };

    let tab = TabId(tab_id as u64);
    let viewport = Viewport {
        width: width as u32,
        height: height as u32,
        scale,
    };

    match engine.set_viewport(tab, viewport) {
        Ok(_) => 1,
        Err(_) => 0,
    }
}

#[no_mangle]
pub extern "C" fn Java_com_mirage_browser_MirageEngine_nativeEmit(
    env: JNIEnv,
    _class: JClass,
    event_json: JString,
) -> jboolean {
    let event_str: String = env.get_string(&event_json).expect("Invalid JSON string").into();
    // In real implementation, this would parse and emit to the engine's event channel
    // For now, just acknowledge
    let _ = event_str;
    1
}

#[no_mangle]
pub extern "C" fn Java_com_mirage_browser_MirageEngine_nativeCreateTab(
    env: JNIEnv,
    _class: JClass,
    container_id: jlong,
    workspace_id: jlong,
    url_str: JString,
    ephemeral: jboolean,
    width: jint,
    height: jint,
    scale: f32,
) -> jlong {
    let url_str: String = env.get_string(&url_str).expect("Invalid URL string").into();
    let url = if url_str.is_empty() { None } else { Some(Url::parse(&url_str).expect("Invalid URL")) };

    let engine = match ENGINE.get() {
        Some(e) => e,
        None => return 0,
    };

    let request = TabRequest {
        container: ContainerId(container_id as u64),
        workspace: WorkspaceId(workspace_id as u64),
        url,
        ephemeral: ephemeral != 0,
        viewport: Viewport {
            width: width as u32,
            height: height as u32,
            scale,
        },
    };

    match engine.create_tab(request) {
        Ok(tab_id) => tab_id.0 as jlong,
        Err(_) => 0,
    }
}

#[no_mangle]
pub extern "C" fn Java_com_mirage_browser_MirageEngine_nativeCloseTab(
    _env: JNIEnv,
    _class: JClass,
    tab_id: jlong,
) -> jboolean {
    let engine = match ENGINE.get() {
        Some(e) => e,
        None => return 0,
    };

    let tab = TabId(tab_id as u64);
    match engine.close_tab(tab) {
        Ok(_) => 1,
        Err(_) => 0,
    }
}
