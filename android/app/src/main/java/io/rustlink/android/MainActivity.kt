package io.rustlink.android

import android.Manifest
import android.content.Intent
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
import io.rustlink.android.protocol.SavedPcStore
import io.rustlink.android.service.RustLinkNotificationService
import io.rustlink.android.service.RustLinkService
import io.rustlink.android.service.RustLinkState
import io.rustlink.android.ui.HomeScreen
import io.rustlink.android.ui.QrScannerScreen
import io.rustlink.android.ui.RustLinkTheme

class MainActivity : ComponentActivity() {

    private val permissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions(),
    ) { _ ->
        // Permissions granted or declined; user can retry when scanning/connecting.
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        requestInitialPermissions()
        refreshSavedAndPermissions()

        setContent {
            RustLinkTheme {
                val uiState by RustLinkState.uiState.collectAsState()
                var scanningQr by remember { mutableStateOf(false) }

                if (scanningQr) {
                    QrScannerScreen(
                        onQrScanned = { qr ->
                            scanningQr = false
                            RustLinkService.connectFromQr(this, qr)
                        },
                        onCancel = { scanningQr = false },
                    )
                } else {
                    HomeScreen(
                        state = uiState,
                        onScanQr = { scanningQr = true },
                        onReconnect = {
                            uiState.savedPc?.let { pc ->
                                RustLinkService.reconnectSaved(this, pc)
                            }
                        },
                        onDisconnect = { RustLinkService.disconnect(this) },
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
        refreshSavedAndPermissions()
    }

    private fun refreshSavedAndPermissions() {
        val saved = SavedPcStore.load(this)
        val notifGranted = RustLinkNotificationService.isPermissionGranted(this)
        RustLinkState.update {
            it.copy(
                savedPc = it.savedPc ?: saved,
                notificationAccessGranted = notifGranted,
            )
        }
    }

    private fun requestInitialPermissions() {
        val perms = buildList {
            add(Manifest.permission.CAMERA)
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
