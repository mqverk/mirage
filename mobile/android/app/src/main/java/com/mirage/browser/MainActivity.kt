package com.mirage.browser

import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.viewModels
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.mirage.browser.ui.DownloadsSheet
import com.mirage.browser.ui.Glass
import com.mirage.browser.ui.GlassPill
import com.mirage.browser.ui.MirageTheme
import com.mirage.browser.ui.ShieldSheet
import com.mirage.browser.ui.TabGrid
import com.mirage.browser.ui.TorSheet

class MainActivity : ComponentActivity() {

    private val vm: BrowserViewModel by viewModels()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        handleIntent(intent)
        setContent {
            MirageTheme {
                MirageApp(vm)
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleIntent(intent)
    }

    private fun handleIntent(intent: Intent?) {
        val data = intent?.data?.toString() ?: return
        if (data.startsWith("http") || data.startsWith("magnet:")) {
            vm.openUrl(data)
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun MirageApp(vm: BrowserViewModel) {
    val state by vm.state.collectAsState()
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)

    Box(Modifier.fillMaxSize().background(Glass.Obsidian)) {

        // Page surface. The Servo-rendered frame is presented by the native
        // layer into this surface; until the engine reports a frame we show
        // the honest engine state rather than a fake page.
        Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
            if (!state.engineAvailable) {
                Text(
                    state.engineError ?: "Engine unavailable",
                    color = Glass.ContainerWork,
                    fontSize = 13.sp,
                    modifier = Modifier.padding(32.dp),
                )
            }
        }

        Column(Modifier.fillMaxSize(), verticalArrangement = androidx.compose.foundation.layout.Arrangement.Bottom) {
            GlassPill(
                address = state.addressText,
                loading = state.loading,
                progress = state.progress,
                torOn = state.torEnabled,
                blockedCount = state.blockedCount,
                containerColor = Glass.containerColor(
                    state.tabs.firstOrNull { it.id == state.activeTabId }?.containerId ?: 1L
                ),
                onAddressChange = vm::setAddress,
                onSubmit = { vm.openUrl(state.addressText) },
                onSwipeTab = { dir ->
                    val tabs = state.tabs
                    if (tabs.isNotEmpty()) {
                        val idx = tabs.indexOfFirst { it.id == state.activeTabId }
                        val next = (idx + dir).coerceIn(0, tabs.size - 1)
                        vm.selectTab(tabs[next].id)
                    }
                },
                onSwipeUp = { vm.setSheet(Sheet.Tabs) },
                onShieldTap = { vm.setSheet(Sheet.Shield) },
            )
        }

        if (state.sheet != Sheet.None) {
            ModalBottomSheet(
                onDismissRequest = { vm.setSheet(Sheet.None) },
                sheetState = sheetState,
                containerColor = Glass.Midnight,
                contentColor = Glass.TextPrimary,
            ) {
                when (state.sheet) {
                    Sheet.Tabs -> TabGrid(
                        tabs = state.tabs,
                        activeTabId = state.activeTabId,
                        onSelect = vm::selectTab,
                        onClose = vm::closeTab,
                        onNewTab = { vm.newTab() },
                    )
                    Sheet.Tor -> TorSheet(
                        state = state,
                        onToggle = vm::toggleTor,
                        onRotate = { vm.toggleTor() },
                    )
                    Sheet.Shield -> ShieldSheet(state)
                    Sheet.Downloads -> DownloadsSheet()
                    Sheet.None -> Unit
                }
            }
        }
    }
}
