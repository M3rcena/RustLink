package io.rustlink.android

import android.Manifest
import android.annotation.SuppressLint
import android.bluetooth.BluetoothManager
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.core.content.ContextCompat
import io.rustlink.android.protocol.SavedPcStore
import io.rustlink.android.service.BondedBtDevice
import io.rustlink.android.service.ConnectionStatus
import io.rustlink.android.service.RustLinkNotificationService
import io.rustlink.android.service.RustLinkService
import io.rustlink.android.service.RustLinkState
import io.rustlink.android.ui.HomeScreen
import io.rustlink.android.ui.QrScannerScreen
import io.rustlink.android.ui.RustLinkTheme
import io.rustlink.android.ui.SplashScreen

class MainActivity : ComponentActivity() {

    private val permissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions(),
    ) { _ ->
        refreshLocalState()
        RustLinkService.refreshHost(this)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        requestInitialPermissions()
        refreshLocalState()

        setContent {
            RustLinkTheme {
                val uiState by RustLinkState.uiState.collectAsState()
                var showSplash by remember { mutableStateOf(true) }
                var scanningQr by remember { mutableStateOf(false) }

                when {
                    showSplash -> SplashScreen(onFinished = { showSplash = false })
                    scanningQr -> QrScannerScreen(
                        onQrScanned = { qr ->
                            scanningQr = false
                            RustLinkService.connectFromQr(this, qr)
                        },
                        onCancel = { scanningQr = false },
                    )
                    else -> HomeScreen(
                        state = uiState,
                        onScanQr = { scanningQr = true },
                        onLinkBluetoothDevice = { dev ->
                            RustLinkService.connectDirectBluetooth(this, dev.address, dev.name)
                        },
                        onRefreshBondedDevices = { refreshLocalState() },
                        onReconnect = {
                            uiState.savedPc?.let { pc ->
                                RustLinkService.reconnectSaved(this, pc)
                            }
                        },
                        onDisconnect = { RustLinkService.disconnect(this) },
                        onSwitchPc = {
                            RustLinkService.disconnect(this)
                            SavedPcStore.clear(this)
                            RustLinkState.update {
                                it.copy(
                                    savedPc = null,
                                    status = ConnectionStatus.Disconnected,
                                    hostTelemetry = null,
                                )
                            }
                            refreshLocalState()
                        },
                        onRefreshHost = { RustLinkService.refreshHost(this) },
                        onOpenNotificationSettings = {
                            startActivity(Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS))
                        },
                    )
                }
            }
        }
    }

    override fun onResume() {
        super.onResume()
        refreshLocalState()
    }

    private fun refreshLocalState() {
        val saved = SavedPcStore.load(this)
        val notifGranted = RustLinkNotificationService.isPermissionGranted(this)
        val bonded = loadBondedBluetoothDevices()
        RustLinkState.update {
            it.copy(
                savedPc = it.savedPc ?: saved,
                bondedDevices = bonded,
                notificationAccessGranted = notifGranted,
            )
        }
    }

    @SuppressLint("MissingPermission")
    private fun loadBondedBluetoothDevices(): List<BondedBtDevice> {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            val granted = ContextCompat.checkSelfPermission(
                this,
                Manifest.permission.BLUETOOTH_CONNECT,
            ) == PackageManager.PERMISSION_GRANTED
            if (!granted) return emptyList()
        }
        val adapter = getSystemService(BluetoothManager::class.java)?.adapter ?: return emptyList()
        return runCatching {
            adapter.bondedDevices
                .orEmpty()
                .map { dev ->
                    BondedBtDevice(
                        name = dev.name?.takeIf { it.isNotBlank() } ?: dev.address,
                        address = dev.address,
                    )
                }
                .sortedBy { it.name.lowercase() }
        }.getOrDefault(emptyList())
    }

    private fun requestInitialPermissions() {
        val perms = buildList {
            add(Manifest.permission.CAMERA)
            add(Manifest.permission.READ_CALL_LOG)
            add(Manifest.permission.READ_SMS)
            add(Manifest.permission.READ_CONTACTS)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                add(Manifest.permission.BLUETOOTH_CONNECT)
                add(Manifest.permission.BLUETOOTH_SCAN)
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                add(Manifest.permission.POST_NOTIFICATIONS)
            }
        }
        permissionLauncher.launch(perms.toTypedArray())
    }
}
