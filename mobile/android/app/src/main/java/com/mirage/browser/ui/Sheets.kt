package com.mirage.browser.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.mirage.browser.BrowserState

/** Tor / VPN status sheet. */
@Composable
fun TorSheet(state: BrowserState, onToggle: () -> Unit, onRotate: () -> Unit) {
    Column(Modifier.fillMaxWidth().padding(20.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
        Text("Network", color = Glass.TextPrimary, fontSize = 18.sp)
        StatusRow("Tor", if (state.torEnabled) (if (state.torBootstrapped) "bootstrapped" else "bootstrapping") else "off",
            if (state.torEnabled) Glass.ContainerDev else Glass.TextSecondary)
        StatusRow("Exit IP", state.exitIp ?: "—", Glass.TextPrimary)
        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            GlassButton(if (state.torEnabled) "Disable Tor" else "Enable Tor", onToggle)
            GlassButton("New circuit", onRotate)
        }
    }
}

/** Privacy shield sheet. */
@Composable
fun ShieldSheet(state: BrowserState) {
    Column(Modifier.fillMaxWidth().padding(20.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
        Text("Privacy shield", color = Glass.TextPrimary, fontSize = 18.sp)
        StatusRow("Trackers blocked", state.blockedCount.toString(), Glass.ContainerDev)
        StatusRow("WebRTC", "blocked", Glass.ContainerDev)
        StatusRow("HTTPS-only", "on", Glass.ContainerDev)
        StatusRow("Fingerprint", "per-container noise", Glass.TextPrimary)
    }
}

/** Downloads sheet. */
@Composable
fun DownloadsSheet() {
    Column(Modifier.fillMaxWidth().padding(20.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
        Text("Downloads", color = Glass.TextPrimary, fontSize = 18.sp)
        Text("No active downloads.", color = Glass.TextSecondary, fontSize = 13.sp)
    }
}

@Composable
fun StatusRow(label: String, value: String, valueColor: androidx.compose.ui.graphics.Color) {
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
        Text(label, color = Glass.TextSecondary, fontSize = 13.sp)
        Text(value, color = valueColor, fontSize = 13.sp)
    }
}

@Composable
fun GlassButton(label: String, onClick: () -> Unit) {
    androidx.compose.foundation.layout.Box(
        Modifier
            .clip(RoundedCornerShape(16.dp))
            .background(Glass.InnerGlow)
            .clickable { onClick() }
            .padding(horizontal = 16.dp, vertical = 9.dp)
    ) {
        Text(label, color = Glass.TextPrimary, fontSize = 13.sp)
    }
}
