package com.mirage.browser

import androidx.lifecycle.ViewModel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update

/** One browser tab. Mirrors mirage_core::TabSnapshot. */
data class Tab(
    val id: Long,
    val containerId: Long,
    val url: String,
    val title: String,
    val pinned: Boolean = false,
    val ephemeral: Boolean = false,
)

/** Which glass sheet is currently raised from the bottom pill. */
enum class Sheet { None, Tabs, Tor, Shield, Downloads }

data class BrowserState(
    val tabs: List<Tab> = emptyList(),
    val activeTabId: Long = -1,
    val addressText: String = "",
    val loading: Boolean = false,
    val progress: Float = 0f,
    val torEnabled: Boolean = false,
    val torBootstrapped: Boolean = false,
    val exitIp: String? = null,
    val blockedCount: Int = 0,
    val sheet: Sheet = Sheet.None,
    val engineAvailable: Boolean = true,
    val engineError: String? = null,
)

/**
 * Owns all browser state and is the only place that talks to the native
 * bridge. Every native call is guarded: if the .so is missing we surface
 * [BrowserState.engineError] rather than pretending the page loaded.
 */
class BrowserViewModel : ViewModel() {

    private val _state = MutableStateFlow(BrowserState())
    val state: StateFlow<BrowserState> = _state.asStateFlow()

    private var nativeReady = false

    init {
        nativeReady = try {
            MirageEngine.nativeStart { json -> onNativeEvent(json) }
        } catch (e: UnsatisfiedLinkError) {
            _state.update {
                it.copy(
                    engineAvailable = false,
                    engineError = "libmirage_android_bridge.so not loaded: ${e.message}",
                )
            }
            false
        }
    }

    fun openUrl(raw: String) {
        val url = normalise(raw)
        if (!nativeReady) return
        val current = _state.value
        val tabId = if (current.activeTabId >= 0) {
            current.activeTabId
        } else {
            newTab(url, containerId = 1L)
        }
        val ok = MirageEngine.nativeNavigate(tabId, url)
        if (!ok) {
            _state.update { it.copy(engineError = "navigate failed for $url") }
            return
        }
        _state.update { st ->
            st.copy(
                addressText = url,
                loading = true,
                progress = 0f,
                tabs = st.tabs.map { if (it.id == tabId) it.copy(url = url) else it },
            )
        }
    }

    fun newTab(url: String = "about:blank", containerId: Long = 1L, ephemeral: Boolean = false): Long {
        if (!nativeReady) return -1L
        val id = MirageEngine.nativeCreateTab(
            containerId,
            /* workspaceId = */ 1L,
            url,
            ephemeral,
            /* width = */ 1080,
            /* height = */ 1920,
            /* scale = */ 1f,
        )
        if (id < 0) {
            _state.update { it.copy(engineError = "nativeCreateTab returned $id") }
            return -1L
        }
        _state.update { st ->
            st.copy(
                tabs = st.tabs + Tab(id, containerId, url, url, ephemeral = ephemeral),
                activeTabId = id,
                addressText = url,
            )
        }
        return id
    }

    fun closeTab(id: Long) {
        if (nativeReady) MirageEngine.nativeCloseTab(id)
        _state.update { st ->
            val remaining = st.tabs.filterNot { it.id == id }
            val nextActive = if (st.activeTabId == id) remaining.lastOrNull()?.id ?: -1L else st.activeTabId
            st.copy(tabs = remaining, activeTabId = nextActive)
        }
    }

    fun selectTab(id: Long) {
        _state.update { it.copy(activeTabId = id, sheet = Sheet.None) }
    }

    fun setSheet(sheet: Sheet) = _state.update { it.copy(sheet = sheet) }

    fun setAddress(text: String) = _state.update { it.copy(addressText = text) }

    fun onResize(width: Int, height: Int, scale: Float) {
        val id = _state.value.activeTabId
        if (nativeReady && id >= 0) MirageEngine.nativeResize(id, width, height, scale)
    }

    fun toggleTor() {
        _state.update { it.copy(torEnabled = !it.torEnabled) }
    }

    /** Called by the native layer with a JSON event payload. */
    fun onNativeEvent(json: String) {
        // The bridge emits {"type":"load_start"|"load_finish"|"title"|"tor"|"blocked", ...}
        val type = Regex("\"type\"\\s*:\\s*\"([^\"]+)\"").find(json)?.groupValues?.get(1) ?: return
        when (type) {
            "load_start" -> _state.update { it.copy(loading = true, progress = 0f) }
            "load_finish" -> _state.update { it.copy(loading = false, progress = 1f) }
            "title" -> {
                val title = Regex("\"title\"\\s*:\\s*\"([^\"]*)\"").find(json)?.groupValues?.get(1)
                val id = _state.value.activeTabId
                if (title != null) {
                    _state.update { st ->
                        st.copy(tabs = st.tabs.map { if (it.id == id) it.copy(title = title) else it })
                    }
                }
            }
            "tor" -> {
                val up = json.contains("\"bootstrapped\":true")
                val ip = Regex("\"exit_ip\"\\s*:\\s*\"([^\"]+)\"").find(json)?.groupValues?.get(1)
                _state.update { it.copy(torBootstrapped = up, exitIp = ip) }
            }
            "blocked" -> {
                val n = Regex("\"count\"\\s*:\\s*(\\d+)").find(json)?.groupValues?.get(1)?.toIntOrNull()
                if (n != null) _state.update { it.copy(blockedCount = n) }
            }
        }
    }

    private fun normalise(raw: String): String {
        val t = raw.trim()
        return when {
            t.isEmpty() -> "about:blank"
            t.startsWith("http://") || t.startsWith("https://") ||
                t.startsWith("about:") || t.startsWith("magnet:") -> t
            t.contains(' ') || !t.contains('.') -> "https://duckduckgo.com/?q=" + java.net.URLEncoder.encode(t, "UTF-8")
            else -> "https://$t"
        }
    }
}
