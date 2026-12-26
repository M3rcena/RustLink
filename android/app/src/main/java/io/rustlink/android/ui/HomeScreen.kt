package io.rustlink.android.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.rustlink.android.protocol.DeviceTelemetry
import io.rustlink.android.service.AppUiState
import io.rustlink.android.service.ConnectionStatus

@Composable
fun HomeScreen(
    state: AppUiState,
    onScanQr: () -> Unit,
    onReconnect: () -> Unit,
    onDisconnect: () -> Unit,
    onRefreshHost: () -> Unit,
    onOpenNotificationSettings: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(RustLinkColors.BgApp)
            .verticalScroll(rememberScrollState())
            .padding(20.dp),
        verticalArrangement = Arrangement.spacedBy(18.dp),
    ) {
        // Brand Header
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    text = "RUST ",
                    color = RustLinkColors.TextPrimary,
                    fontSize = 20.sp,
                    fontWeight = FontWeight.Black,
                    letterSpacing = 1.5.sp,
                )
                Text(
                    text = "LINK",
                    color = RustLinkColors.AccentCyan,
                    fontSize = 20.sp,
                    fontWeight = FontWeight.Black,
                    letterSpacing = 1.5.sp,
                )
            }

            OutlinedButton(
                onClick = onScanQr,
                shape = RoundedCornerShape(12.dp),
            ) {
                Text("Scan QR", color = RustLinkColors.TextPrimary, fontSize = 13.sp)
            }
        }

        // Pairing Verification Card (shown while waiting for 1-click accept on Linux)
        val status = state.status
        if (status is ConnectionStatus.AwaitingPairing) {
            SurfaceCard(accentTop = true) {
                Text(
                    text = "Confirm Pairing on ${status.hostName}",
                    color = RustLinkColors.TextPrimary,
                    fontSize = 17.sp,
                    fontWeight = FontWeight.Bold,
                )
                Spacer(modifier = Modifier.height(6.dp))
                Text(
                    text = "Verify this 6-digit code matches your Linux PC and click Accept:",
                    color = RustLinkColors.TextSecondary,
                    fontSize = 13.sp,
                )
                Spacer(modifier = Modifier.height(14.dp))
                Text(
                    text = status.sasCode,
                    color = RustLinkColors.AccentCyan,
                    fontSize = 34.sp,
                    fontWeight = FontWeight.Black,
                    letterSpacing = 3.sp,
                )
            }
        }

        if (status is ConnectionStatus.Error) {
            SurfaceCard(borderColor = RustLinkColors.Danger.copy(alpha = 0.55f)) {
                Text(
                    text = status.message,
                    color = RustLinkColors.Danger,
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
        }

        // First-Start Empty Card when no PC is linked yet
        if (state.savedPc == null) {
            SurfaceCard(accentTop = true) {
                Text(
                    text = "Link your Linux PC",
                    color = RustLinkColors.TextPrimary,
                    fontSize = 22.sp,
                    fontWeight = FontWeight.ExtraBold,
                )
                Spacer(modifier = Modifier.height(8.dp))
                Text(
                    text = "Scan the QR code in RustLink Desktop to connect directly over Bluetooth with mutual TLS 1.3.",
                    color = RustLinkColors.TextSecondary,
                    fontSize = 13.5.sp,
                )
                Spacer(modifier = Modifier.height(18.dp))
                Button(
                    onClick = onScanQr,
                    modifier = Modifier.fillMaxWidth().height(48.dp),
                    shape = RoundedCornerShape(14.dp),
                    colors = ButtonDefaults.buttonColors(containerColor = RustLinkColors.Accent),
                ) {
                    Text("Scan QR Code", fontWeight = FontWeight.Bold, fontSize = 15.sp)
                }
            }
        } else {
            // Linked Linux PC Dashboard Card
            val pc = state.savedPc
            val isConnected = status is ConnectionStatus.Connected
            val host = state.hostTelemetry

            SurfaceCard(accentTop = true) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = host?.deviceModel?.takeIf { it.isNotBlank() } ?: pc.hostName,
                            color = RustLinkColors.TextPrimary,
                            fontSize = 20.sp,
                            fontWeight = FontWeight.ExtraBold,
                        )
                        Spacer(modifier = Modifier.height(2.dp))
                        Text(
                            text = when (status) {
                                is ConnectionStatus.Connected -> host?.osName ?: "Connected via Bluetooth"
                                is ConnectionStatus.Connecting -> "Connecting..."
                                is ConnectionStatus.AwaitingPairing -> "Waiting for approval..."
                                is ConnectionStatus.Disconnected -> "Disconnected"
                                is ConnectionStatus.Error -> "Disconnected"
                            },
                            color = if (isConnected) RustLinkColors.Success else RustLinkColors.Warning,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }

                    if (isConnected) {
                        OutlinedButton(onClick = onDisconnect, shape = RoundedCornerShape(12.dp)) {
                            Text("Disconnect", color = RustLinkColors.TextPrimary, fontSize = 12.sp)
                        }
                    } else {
                        Button(
                            onClick = onReconnect,
                            shape = RoundedCornerShape(12.dp),
                            colors = ButtonDefaults.buttonColors(containerColor = RustLinkColors.Accent),
                        ) {
                            Text("Connect", fontWeight = FontWeight.Bold, fontSize = 12.sp)
                        }
                    }
                }

                if (host != null) {
                    Spacer(modifier = Modifier.height(20.dp))
                    LaptopTelemetryBlock(host, onRefreshHost)
                }
            }
        }

        // Phone Telemetry & Notification Sync Card
        SurfaceCard {
            Text(
                text = "Shared from this Phone",
                color = RustLinkColors.TextPrimary,
                fontSize = 16.sp,
                fontWeight = FontWeight.Bold,
            )
            Spacer(modifier = Modifier.height(10.dp))

            val pct = state.phoneTelemetry.batteryPercent
            val charging = state.phoneTelemetry.charging == true
            Text(
                text = if (pct != null) {
                    "Exact Battery: $pct%" + if (charging) " (Charging)" else ""
                } else {
                    "Exact Battery: reading..."
                },
                color = RustLinkColors.TextSecondary,
                fontSize = 13.5.sp,
            )

            Spacer(modifier = Modifier.height(12.dp))
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "Notification Sync",
                        color = RustLinkColors.TextPrimary,
                        fontSize = 14.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Text(
                        text = if (state.notificationAccessGranted) {
                            "Active — live alerts mirror to Linux"
                        } else {
                            "Grant access to mirror notifications"
                        },
                        color = if (state.notificationAccessGranted) {
                            RustLinkColors.Success
                        } else {
                            RustLinkColors.Warning
                        },
                        fontSize = 12.sp,
                    )
                }
                if (!state.notificationAccessGranted) {
                    Button(
                        onClick = onOpenNotificationSettings,
                        shape = RoundedCornerShape(10.dp),
                        colors = ButtonDefaults.buttonColors(containerColor = RustLinkColors.Accent),
                    ) {
                        Text("Enable", fontSize = 12.sp, fontWeight = FontWeight.Bold)
                    }
                }
            }
        }
    }
}

@Composable
private fun LaptopTelemetryBlock(host: DeviceTelemetry, onRefresh: () -> Unit) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(20.dp),
    ) {
        val pct = host.batteryPercent ?: 0
        val ringColor = when {
            host.batteryPercent == null -> RustLinkColors.TextMuted
            pct <= 20 -> RustLinkColors.Danger
            pct <= 40 -> RustLinkColors.Warning
            else -> RustLinkColors.Success
        }

        // Circular Battery Ring matching Linux HomeView
        Box(
            modifier = Modifier.size(104.dp),
            contentAlignment = Alignment.Center,
        ) {
            Canvas(modifier = Modifier.size(96.dp)) {
                val stroke = Stroke(width = 9.dp.toPx(), cap = StrokeCap.Round)
                drawArc(
                    color = Color(0x18FFFFFF),
                    startAngle = -90f,
                    sweepAngle = 360f,
                    useCenter = false,
                    style = stroke,
                    topLeft = Offset.Zero,
                    size = Size(size.width, size.height),
                )
                if (host.batteryPercent != null && pct > 0) {
                    drawArc(
                        color = ringColor,
                        startAngle = -90f,
                        sweepAngle = (pct / 100f).coerceIn(0.02f, 1f) * 360f,
                        useCenter = false,
                        style = stroke,
                        topLeft = Offset.Zero,
                        size = Size(size.width, size.height),
                    )
                }
            }
            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                Text(
                    text = host.batteryPercent?.let { "$it%" } ?: "--",
                    color = RustLinkColors.TextPrimary,
                    fontSize = 22.sp,
                    fontWeight = FontWeight.Black,
                )
                Text(
                    text = if (host.charging == true) "Charging" else "Laptop",
                    color = ringColor,
                    fontSize = 10.sp,
                    fontWeight = FontWeight.Bold,
                )
            }
        }

        Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            if (host.memoryUsedMb != null && host.memoryTotalMb != null) {
                val usedGb = host.memoryUsedMb / 1024.0
                val totalGb = host.memoryTotalMb / 1024.0
                Text(
                    text = String.format("RAM: %.1f / %.1f GB", usedGb, totalGb),
                    color = RustLinkColors.TextPrimary,
                    fontSize = 13.5.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
            host.osName?.let {
                Text(
                    text = it,
                    color = RustLinkColors.TextSecondary,
                    fontSize = 12.sp,
                )
            }
            Spacer(modifier = Modifier.height(4.dp))
            OutlinedButton(
                onClick = onRefresh,
                shape = RoundedCornerShape(10.dp),
            ) {
                Text("Refresh Stats", color = RustLinkColors.TextPrimary, fontSize = 12.sp)
            }
        }
    }
}

@Composable
private fun SurfaceCard(
    accentTop: Boolean = false,
    borderColor: Color = RustLinkColors.BorderSubtle,
    content: @Composable () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(20.dp))
            .background(RustLinkColors.BgCard)
            .border(1.dp, borderColor, RoundedCornerShape(20.dp)),
    ) {
        if (accentTop) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(2.dp)
                    .background(
                        Brush.horizontalGradient(
                            listOf(RustLinkColors.AccentCyan, RustLinkColors.Accent),
                        ),
                    ),
            )
        }
        Column(modifier = Modifier.padding(20.dp)) {
            content()
        }
    }
}
