package io.rustlink.android

import android.Manifest
import android.annotation.SuppressLint
import android.bluetooth.BluetoothManager
import android.content.ComponentName
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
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
        RustLinkState.update { it.copy(userDisconnected = false) }
        refreshLocalState(triggerAutoConnect = true)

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
                            RustLinkState.update { it.copy(userDisconnected = false) }
                            RustLinkService.connectFromQr(this, qr)
                        },
                        onCancel = { scanningQr = false },
                    )
                    else -> HomeScreen(
                        state = uiState,
                        onScanQr = { scanningQr = true },
                        onLinkBluetoothDevice = { dev ->
                            RustLinkState.update { it.copy(userDisconnected = false) }
                            RustLinkService.connectDirectBluetooth(this, dev.address, dev.name)
                        },
                        onRefreshBondedDevices = { refreshLocalState(triggerAutoConnect = false) },
                        onReconnect = {
                            uiState.savedPc?.let { pc ->
                                RustLinkState.update { it.copy(userDisconnected = false) }
                                RustLinkService.reconnectSaved(this, pc)
                            }
                        },
                        onDisconnect = {
                            RustLinkState.update { it.copy(userDisconnected = true) }
                            RustLinkService.disconnect(this)
                        },
                        onSwitchPc = {
                            RustLinkService.unpair(this)
                            RustLinkState.clearLinkedPc(this)
                            refreshLocalState(triggerAutoConnect = false)
                        },
                        onRefreshHost = { RustLinkService.refreshHost(this) },
                        onOpenNotificationSettings = {
                            startActivity(Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS))
                        },
                        onOpenAutostartSettings = {
                            openAutostartOrAppDetails()
                        },
                        onRequestIgnoreBatteryOptimizations = {
                            requestIgnoreBatteryOptimizations()
                        },
                    )
                }
            }
        }
    }

    override fun onResume() {
        super.onResume()
        refreshLocalState(triggerAutoConnect = true)
    }

    private fun refreshLocalState(triggerAutoConnect: Boolean = true) {
        val saved = SavedPcStore.load(this)
        val notifGranted = RustLinkNotificationService.isPermissionGranted(this)
        if (notifGranted) {
            RustLinkNotificationService.ensureBound(this)
        }
        val bonded = loadBondedBluetoothDevices()
        val pm = getSystemService(PowerManager::class.java)
        val ignoringBatteryOpt = pm?.isIgnoringBatteryOptimizations(packageName) ?: true
        RustLinkState.update {
            it.copy(
                savedPc = it.savedPc ?: saved,
                bondedDevices = bonded,
                notificationAccessGranted = notifGranted,
                notificationListenerBound = RustLinkNotificationService.isBound(),
                batteryOptimizationIgnored = ignoringBatteryOpt,
            )
        }

        if (triggerAutoConnect) {
            maybeAutoConnectSavedPc()
        }
    }

    @SuppressLint("MissingPermission")
    private fun maybeAutoConnectSavedPc() {
        val current = RustLinkState.uiState.value
        val pc = current.savedPc ?: return
        if (current.userDisconnected) return
        if (current.status !is ConnectionStatus.Disconnected) return

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            val granted = ContextCompat.checkSelfPermission(
                this,
                Manifest.permission.BLUETOOTH_CONNECT,
            ) == PackageManager.PERMISSION_GRANTED
            if (!granted) return
        }

        val adapter = getSystemService(BluetoothManager::class.java)?.adapter ?: return
        if (!adapter.isEnabled) return

        // If the PC was unpaired from Android Bluetooth settings, unlink cleanly
        // so the user lands back on the Linking screen instead of a failed connect.
        if (pc.wasBonded && !RustLinkState.isBtAddressBonded(adapter, pc.btAddress)) {
            RustLinkState.clearLinkedPc(this)
            return
        }

        RustLinkState.update { it.copy(status = ConnectionStatus.Connecting(pc.hostName)) }
        RustLinkService.reconnectSaved(this, pc)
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

    @SuppressLint("BatteryLife")
    private fun requestIgnoreBatteryOptimizations() {
        val intent = Intent(
            Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
            Uri.parse("package:$packageName"),
        )
        val opened = runCatching { startActivity(intent); true }.getOrDefault(false)
        if (!opened) {
            val fallback = Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
            runCatching { startActivity(fallback) }
        }
    }

    private fun openAutostartOrAppDetails() {
        val miuiAutostart = Intent().apply {
            component = ComponentName(
                "com.miui.securitycenter",
                "com.miui.permcenter.autostart.AutoStartManagementActivity",
            )
        }
        val opened = runCatching { startActivity(miuiAutostart); true }.getOrDefault(false)
        if (!opened) {
            val details = Intent(
                Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                Uri.fromParts("package", packageName, null),
            )
            runCatching { startActivity(details) }
        }
    }

    private fun requestInitialPermissions() {
        val perms = buildList {
            add(Manifest.permission.CAMERA)
            add(Manifest.permission.READ_CALL_LOG)
            add(Manifest.permission.READ_SMS)
            add(Manifest.permission.SEND_SMS)
            add(Manifest.permission.READ_CONTACTS)
            add(Manifest.permission.READ_PHONE_STATE)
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
