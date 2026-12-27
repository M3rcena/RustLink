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
import androidx.compose.foundation.layout.systemBarsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Bluetooth
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import io.rustlink.android.protocol.DeviceTelemetry
import io.rustlink.android.service.AppUiState
import io.rustlink.android.service.BondedBtDevice
import io.rustlink.android.service.ConnectionStatus

@Composable
fun HomeScreen(
    state: AppUiState,
    onScanQr: () -> Unit,
    onLinkBluetoothDevice: (BondedBtDevice) -> Unit,
    onRefreshBondedDevices: () -> Unit,
    onReconnect: () -> Unit,
    onDisconnect: () -> Unit,
    onSwitchPc: () -> Unit,
    onRefreshHost: () -> Unit,
    onOpenNotificationSettings: () -> Unit,
    onOpenAutostartSettings: () -> Unit,
    onRequestIgnoreBatteryOptimizations: () -> Unit,
) {
    if (state.savedPc == null) {
        LinkingScreen(
            state = state,
            onScanQr = onScanQr,
            onLinkBluetoothDevice = onLinkBluetoothDevice,
            onRefreshBondedDevices = onRefreshBondedDevices,
        )
    } else {
        LinkedDashboardScreen(
            state = state,
            onReconnect = onReconnect,
            onDisconnect = onDisconnect,
            onSwitchPc = onSwitchPc,
            onRefreshHost = onRefreshHost,
            onOpenNotificationSettings = onOpenNotificationSettings,
            onOpenAutostartSettings = onOpenAutostartSettings,
            onRequestIgnoreBatteryOptimizations = onRequestIgnoreBatteryOptimizations,
        )
    }
}

/**
 * Full-height linking screen: centered logo & title lowered slightly toward center,
 * QR Code card, and a Bluetooth Devices card stretching cleanly down right above
 * Android's bottom navigation bar with internal scrolling for >3 devices.
 */
@Composable
private fun LinkingScreen(
    state: AppUiState,
    onScanQr: () -> Unit,
    onLinkBluetoothDevice: (BondedBtDevice) -> Unit,
    onRefreshBondedDevices: () -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(RustLinkColors.BgApp)
            .systemBarsPadding()
            .padding(start = 20.dp, end = 20.dp, top = 48.dp, bottom = 16.dp),
        verticalArrangement = Arrangement.spacedBy(18.dp),
    ) {
        // Centered Brand Logo + Name + Title positioned comfortably toward center
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(bottom = 8.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            BrandLogoMark(size = 62.dp)

            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    text = "RUST ",
                    color = RustLinkColors.TextPrimary,
                    fontSize = 20.sp,
                    fontWeight = FontWeight.Black,
                    letterSpacing = 1.8.sp,
                )
                Text(
                    text = "LINK",
                    color = RustLinkColors.Accent,
                    fontSize = 20.sp,
                    fontWeight = FontWeight.Black,
                    letterSpacing = 1.8.sp,
                )
            }

            Spacer(modifier = Modifier.height(2.dp))

            Text(
                text = "Link your PC",
                color = RustLinkColors.TextPrimary,
                fontSize = 26.sp,
                fontWeight = FontWeight.ExtraBold,
            )
        }

        // Pairing status / errors
        PairingBannerIfNeeded(state.status)

        // OPTION 1: SCAN QR CODE
        SurfaceCard {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                Box(
                    modifier = Modifier
                        .size(46.dp)
                        .clip(RoundedCornerShape(13.dp))
                        .background(RustLinkColors.Accent.copy(alpha = 0.16f)),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        imageVector = Icons.Rounded.QrCodeScanner,
                        contentDescription = "Scan QR Code",
                        tint = RustLinkColors.Accent,
                        modifier = Modifier.size(24.dp),
                    )
                }

                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "Scan QR Code",
                        color = RustLinkColors.TextPrimary,
                        fontSize = 17.sp,
                        fontWeight = FontWeight.Bold,
                    )
                    Text(
                        text = "Point at RustLink on your PC",
                        color = RustLinkColors.TextSecondary,
                        fontSize = 12.5.sp,
                    )
                }
            }

            Spacer(modifier = Modifier.height(16.dp))

            Button(
                onClick = onScanQr,
                modifier = Modifier
                    .fillMaxWidth()
                    .height(48.dp),
                shape = RoundedCornerShape(12.dp),
                colors = ButtonDefaults.buttonColors(
                    containerColor = RustLinkColors.Accent,
                    contentColor = Color.White,
                ),
            ) {
                Text("Scan QR Code", fontWeight = FontWeight.Bold, fontSize = 14.5.sp)
            }
        }

        // OPTION 2: BLUETOOTH DEVICES (fills down to right above phone nav bar, scrolls internally)
        SurfaceCard(modifier = Modifier.weight(1f)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    Box(
                        modifier = Modifier
                            .size(46.dp)
                            .clip(RoundedCornerShape(13.dp))
                            .background(RustLinkColors.Accent.copy(alpha = 0.16f)),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Bluetooth,
                            contentDescription = "Bluetooth Devices",
                            tint = RustLinkColors.Accent,
                            modifier = Modifier.size(24.dp),
                        )
                    }

                    Column {
                        Text(
                            text = "Bluetooth Devices",
                            color = RustLinkColors.TextPrimary,
                            fontSize = 17.sp,
                            fontWeight = FontWeight.Bold,
                        )
                        Text(
                            text = "Pick a paired Linux PC",
                            color = RustLinkColors.TextSecondary,
                            fontSize = 12.5.sp,
                        )
                    }
                }

                IconButton(onClick = onRefreshBondedDevices) {
                    Icon(
                        imageVector = Icons.Rounded.Refresh,
                        contentDescription = "Refresh Bluetooth devices",
                        tint = RustLinkColors.TextSecondary,
                    )
                }
            }

            Spacer(modifier = Modifier.height(14.dp))

            if (state.bondedDevices.isEmpty()) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        text = "No paired Bluetooth devices found.\nPair your PC in Bluetooth settings or scan the QR code above.",
                        color = RustLinkColors.TextMuted,
                        fontSize = 12.5.sp,
                    )
                }
            } else {
                LazyColumn(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    items(state.bondedDevices, key = { it.address }) { device ->
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(14.dp))
                                .background(RustLinkColors.BgCardSecondary)
                                .border(1.dp, RustLinkColors.BorderSubtle, RoundedCornerShape(14.dp))
                                .padding(horizontal = 14.dp, vertical = 12.dp),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    text = device.name,
                                    color = RustLinkColors.TextPrimary,
                                    fontSize = 14.5.sp,
                                    fontWeight = FontWeight.Bold,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                Text(
                                    text = device.address,
                                    color = RustLinkColors.TextMuted,
                                    fontSize = 11.5.sp,
                                )
                            }

                            Button(
                                onClick = { onLinkBluetoothDevice(device) },
                                shape = RoundedCornerShape(10.dp),
                                colors = ButtonDefaults.buttonColors(
                                    containerColor = RustLinkColors.Accent,
                                    contentColor = Color.White,
                                ),
                            ) {
                                Text("Link", fontWeight = FontWeight.Bold, fontSize = 13.sp)
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun LinkedDashboardScreen(
    state: AppUiState,
    onReconnect: () -> Unit,
    onDisconnect: () -> Unit,
    onSwitchPc: () -> Unit,
    onRefreshHost: () -> Unit,
    onOpenNotificationSettings: () -> Unit,
    onOpenAutostartSettings: () -> Unit,
    onRequestIgnoreBatteryOptimizations: () -> Unit,
) {
    val pc = state.savedPc ?: return
    val status = state.status
    val isConnected = status is ConnectionStatus.Connected
    val host = state.hostTelemetry

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(RustLinkColors.BgApp)
            .systemBarsPadding()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 20.dp, vertical = 20.dp),
        verticalArrangement = Arrangement.spacedBy(18.dp),
    ) {
        // Centered compact brand header
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(vertical = 4.dp),
            horizontalArrangement = Arrangement.Center,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            BrandLogoMark(size = 34.dp)
            Spacer(modifier = Modifier.size(10.dp))
            Text(
                text = "RUST ",
                color = RustLinkColors.TextPrimary,
                fontSize = 18.sp,
                fontWeight = FontWeight.Black,
                letterSpacing = 1.6.sp,
            )
            Text(
                text = "LINK",
                color = RustLinkColors.Accent,
                fontSize = 18.sp,
                fontWeight = FontWeight.Black,
                letterSpacing = 1.6.sp,
            )
        }

        PairingBannerIfNeeded(status)

        SurfaceCard {
            Column {
                Text(
                    text = host?.deviceModel?.takeIf { it.isNotBlank() } ?: pc.hostName,
                    color = RustLinkColors.TextPrimary,
                    fontSize = 20.sp,
                    fontWeight = FontWeight.ExtraBold,
                )
                Spacer(modifier = Modifier.height(2.dp))
                Text(
                    text = when (status) {
                        is ConnectionStatus.Connected -> host?.osName ?: "Connected"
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

            Spacer(modifier = Modifier.height(14.dp))

            Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                if (isConnected) {
                    OutlinedButton(
                        onClick = onDisconnect,
                        shape = RoundedCornerShape(12.dp),
                        modifier = Modifier.weight(1f),
                    ) {
                        Text("Disconnect", color = RustLinkColors.TextPrimary, fontSize = 13.sp)
                    }
                } else {
                    Button(
                        onClick = onReconnect,
                        shape = RoundedCornerShape(12.dp),
                        modifier = Modifier.weight(1f),
                        colors = ButtonDefaults.buttonColors(
                            containerColor = RustLinkColors.Accent,
                            contentColor = Color.White,
                        ),
                    ) {
                        Text("Connect", fontWeight = FontWeight.Bold, fontSize = 13.sp)
                    }
                }

                OutlinedButton(
                    onClick = onSwitchPc,
                    shape = RoundedCornerShape(12.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    Text("Switch PC", color = RustLinkColors.TextPrimary, fontSize = 13.sp)
                }
            }

            if (host != null) {
                Spacer(modifier = Modifier.height(20.dp))
                LaptopTelemetryBlock(host, onRefreshHost)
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

            Spacer(modifier = Modifier.height(14.dp))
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
                        text = when {
                            state.notificationAccessGranted && state.notificationListenerBound ->
                                "Active — mirroring to Linux"
                            state.notificationAccessGranted ->
                                "Enable Background Autostart so Android binds listener"
                            else ->
                                "Grant access to mirror notifications"
                        },
                        color = if (state.notificationAccessGranted && state.notificationListenerBound) {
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
                        colors = ButtonDefaults.buttonColors(
                            containerColor = RustLinkColors.Accent,
                            contentColor = Color.White,
                        ),
                    ) {
                        Text("Enable", fontSize = 12.5.sp, fontWeight = FontWeight.Bold)
                    }
                } else if (!state.notificationListenerBound) {
                    Button(
                        onClick = onOpenAutostartSettings,
                        shape = RoundedCornerShape(10.dp),
                        colors = ButtonDefaults.buttonColors(
                            containerColor = RustLinkColors.Accent,
                            contentColor = Color.White,
                        ),
                    ) {
                        Text("Autostart", fontSize = 12.5.sp, fontWeight = FontWeight.Bold)
                    }
                }
            }

            Spacer(modifier = Modifier.height(14.dp))
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "Background Sync",
                        color = RustLinkColors.TextPrimary,
                        fontSize = 14.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Text(
                        text = if (state.batteryOptimizationIgnored) {
                            "Unrestricted — stays live when locked or minimized"
                        } else {
                            "Disable battery saver so media & alerts stay live in background"
                        },
                        color = if (state.batteryOptimizationIgnored) {
                            RustLinkColors.Success
                        } else {
                            RustLinkColors.Warning
                        },
                        fontSize = 12.sp,
                    )
                }
                if (!state.batteryOptimizationIgnored) {
                    Button(
                        onClick = onRequestIgnoreBatteryOptimizations,
                        shape = RoundedCornerShape(10.dp),
                        colors = ButtonDefaults.buttonColors(
                            containerColor = RustLinkColors.Accent,
                            contentColor = Color.White,
                        ),
                    ) {
                        Text("Allow", fontSize = 12.5.sp, fontWeight = FontWeight.Bold)
                    }
                }
            }
        }
    }
}

@Composable
private fun PairingBannerIfNeeded(status: ConnectionStatus) {
    if (status is ConnectionStatus.Connecting) {
        SurfaceCard {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                CircularProgressIndicator(
                    modifier = Modifier.size(22.dp),
                    color = RustLinkColors.Accent,
                    trackColor = RustLinkColors.BorderSubtle,
                    strokeWidth = 2.5.dp,
                )
                Text(
                    text = "Connecting to ${status.hostName}...",
                    color = RustLinkColors.TextPrimary,
                    fontSize = 14.sp,
                    fontWeight = FontWeight.SemiBold,
                )
            }
        }
    }

    if (status is ConnectionStatus.AwaitingPairing) {
        SurfaceCard {
            Text(
                text = "Confirm on ${status.hostName}",
                color = RustLinkColors.TextPrimary,
                fontSize = 17.sp,
                fontWeight = FontWeight.Bold,
            )
            Spacer(modifier = Modifier.height(6.dp))
            Text(
                text = "Match this 6-digit code on your PC and click Accept:",
                color = RustLinkColors.TextSecondary,
                fontSize = 13.sp,
            )
            Spacer(modifier = Modifier.height(12.dp))
            Text(
                text = status.sasCode,
                color = RustLinkColors.Accent,
                fontSize = 32.sp,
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
                Text("Refresh", color = RustLinkColors.TextPrimary, fontSize = 12.sp)
            }
        }
    }
}

@Composable
private fun SurfaceCard(
    modifier: Modifier = Modifier,
    borderColor: Color = RustLinkColors.BorderSubtle,
    content: @Composable androidx.compose.foundation.layout.ColumnScope.() -> Unit,
) {
    Column(
        modifier = modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(20.dp))
            .background(RustLinkColors.BgCard)
            .border(1.dp, borderColor, RoundedCornerShape(20.dp))
            .padding(20.dp),
        content = content,
    )
}
