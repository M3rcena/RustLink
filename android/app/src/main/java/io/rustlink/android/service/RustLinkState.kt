package io.rustlink.android.service

import io.rustlink.android.protocol.DeviceTelemetry
import io.rustlink.android.protocol.PhoneNotification
import io.rustlink.android.protocol.SavedPc
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

data class BondedBtDevice(
    val name: String,
    val address: String,
)

sealed class ConnectionStatus {
    data object Disconnected : ConnectionStatus()
    data class Connecting(val hostName: String) : ConnectionStatus()
    data class AwaitingPairing(val hostName: String, val sasCode: String) : ConnectionStatus()
    data class Connected(val hostName: String) : ConnectionStatus()
    data class Error(val message: String) : ConnectionStatus()
}

data class AppUiState(
    val savedPc: SavedPc? = null,
    val bondedDevices: List<BondedBtDevice> = emptyList(),
    val status: ConnectionStatus = ConnectionStatus.Disconnected,
    val userDisconnected: Boolean = false,
    val hostTelemetry: DeviceTelemetry? = null,
    val phoneTelemetry: DeviceTelemetry = DeviceTelemetry(),
    val notificationAccessGranted: Boolean = false,
    val notificationListenerBound: Boolean = false,
)

/**
 * Process-wide reactive state shared between foreground service, notification
 * listener, and Jetpack Compose screens.
 */
object RustLinkState {
    private val _uiState = MutableStateFlow(AppUiState())
    val uiState: StateFlow<AppUiState> = _uiState.asStateFlow()

    @Volatile
    var notificationCallbacks: NotificationBridge? = null

    fun update(transform: (AppUiState) -> AppUiState) {
        _uiState.value = transform(_uiState.value)
    }

    interface NotificationBridge {
        fun onNotificationPosted(notification: PhoneNotification)
        fun onNotificationRemoved(id: String)
        fun onListenerReady()
        fun collectActiveNotifications(): List<PhoneNotification>
    }
}
