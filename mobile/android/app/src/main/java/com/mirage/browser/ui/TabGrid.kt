package com.mirage.browser.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.mirage.browser.Tab

/** Glass grid of open tabs, colour-coded by identity container. */
@Composable
fun TabGrid(
    tabs: List<Tab>,
    activeTabId: Long,
    onSelect: (Long) -> Unit,
    onClose: (Long) -> Unit,
    onNewTab: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Column(modifier = modifier.fillMaxWidth().padding(16.dp)) {
        Row(
            Modifier.fillMaxWidth().padding(bottom = 12.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("Tabs", color = Glass.TextPrimary, fontSize = 18.sp)
            Box(
                Modifier
                    .clip(RoundedCornerShape(14.dp))
                    .background(Glass.ContainerDefault.copy(alpha = 0.18f))
                    .border(1.dp, Glass.Rim, RoundedCornerShape(14.dp))
                    .clickable { onNewTab() }
                    .padding(horizontal = 14.dp, vertical = 6.dp)
            ) {
                Text("+ New", color = Glass.ContainerDefault, fontSize = 13.sp)
            }
        }

        LazyVerticalGrid(
            columns = GridCells.Fixed(2),
            horizontalArrangement = Arrangement.spacedBy(10.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            items(tabs, key = { it.id }) { tab ->
                val accent = Glass.containerColor(tab.containerId)
                val selected = tab.id == activeTabId
                Column(
                    Modifier
                        .fillMaxWidth()
                        .aspectRatio(0.78f)
                        .clip(RoundedCornerShape(18.dp))
                        .background(Glass.Surface.copy(alpha = if (selected) 0.95f else 0.7f))
                        .border(
                            width = if (selected) 1.5.dp else 1.dp,
                            color = if (selected) accent else Glass.Rim,
                            shape = RoundedCornerShape(18.dp),
                        )
                        .clickable { onSelect(tab.id) }
                        .padding(12.dp),
                ) {
                    Row(
                        Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Box(
                            Modifier.size(9.dp).clip(CircleShape).background(accent)
                        )
                        Text(
                            "×",
                            color = Glass.TextSecondary,
                            fontSize = 16.sp,
                            modifier = Modifier.clickable { onClose(tab.id) },
                        )
                    }
                    Text(
                        tab.title.ifBlank { tab.url },
                        color = Glass.TextPrimary,
                        fontSize = 13.sp,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.padding(top = 8.dp),
                    )
                    Text(
                        tab.url,
                        color = Glass.TextSecondary,
                        fontSize = 10.sp,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.padding(top = 4.dp),
                    )
                    if (tab.ephemeral) {
                        Text(
                            "BURN",
                            color = Glass.ContainerStealth,
                            fontSize = 9.sp,
                            modifier = Modifier.padding(top = 6.dp),
                        )
                    }
                }
            }
        }
    }
}

/** Small helper so callers can tint a surface with a container colour. */
fun containerTint(containerId: Long, alpha: Float = 0.14f): Color =
    Glass.containerColor(containerId).copy(alpha = alpha)
