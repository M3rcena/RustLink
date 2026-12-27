package io.rustlink.android.service

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.bluetooth.BluetoothManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.database.ContentObserver
import android.os.BatteryManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.provider.CallLog
import android.provider.Telephony
import androidx.core.app.NotificationCompat
import io.rustlink.android.MainActivity
import io.rustlink.android.R
import io.rustlink.android.crypto.DeviceIdentityStore
import io.rustlink.android.protocol.Capabilities
import io.rustlink.android.protocol.DeviceTelemetry
import io.rustlink.android.protocol.PairingQrPayload
import io.rustlink.android.protocol.PhoneNotification
import io.rustlink.android.protocol.SavedPc
import io.rustlink.android.protocol.SavedPcStore
import io.rustlink.android.protocol.WireJson
import io.rustlink.android.transport.BtTlsClient
import io.rustlink.android.transport.RustLinkSession
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.longOrNull

/**
 * Foreground service maintaining the encrypted Bluetooth RFCOMM + TLS 1.3 link
 * to `rustlinkd`, pushing exact 1% battery telemetry and live notifications.
 */
class RustLinkService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var sessionJob: Job? = null

    @Volatile
    private var activeSession: RustLinkSession? = null

    private val batteryReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            val telemetry = readPhoneTelemetry(intent)
            RustLinkState.update { it.copy(phoneTelemetry = telemetry) }
            val session = activeSession ?: return
            scope.launch {
                runCatching { session.sendTelemetryReport(telemetry) }
            }
        }
    }

    // Re-sync notifications when phone locks/unlocks so lock-screen privacy
    // redaction updates immediately on the connected Linux PC.
    private val screenLockReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            val session = activeSession ?: return
            scope.launch {
                delay(250)
                runCatching {
                    session.sendNotificationSync(RustLinkNotificationService.snapshotActive())
                }
            }
        }
    }

    private val callLogObserver = object : ContentObserver(Handler(Looper.getMainLooper())) {
        override fun onChange(selfChange: Boolean) {
            val session = activeSession ?: return
            scope.launch {
                runCatching {
                    session.sendCallsSync(PhoneDataReader.readRecentCalls(applicationContext))
                }
            }
        }
    }

    private val smsObserver = object : ContentObserver(Handler(Looper.getMainLooper())) {
        override fun onChange(selfChange: Boolean) {
            val session = activeSession ?: return
            scope.launch {
                runCatching {
                    session.sendMessagesSync(PhoneDataReader.readSmsThreads(applicationContext))
                }
            }
        }
    }

    override fun onCreate() {
        super.onCreate()
        createNotificationChannel()
        registerReceiver(batteryReceiver, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        registerReceiver(
            screenLockReceiver,
            IntentFilter().apply {
                addAction(Intent.ACTION_USER_PRESENT)
                addAction(Intent.ACTION_SCREEN_OFF)
            },
        )
        runCatching {
            contentResolver.registerContentObserver(CallLog.Calls.CONTENT_URI, true, callLogObserver)
        }
        runCatching {
            contentResolver.registerContentObserver(Telephony.Sms.CONTENT_URI, true, smsObserver)
        }

        RustLinkState.notificationCallbacks = object : RustLinkState.NotificationBridge {
            override fun onNotificationPosted(notification: PhoneNotification) {
                val session = activeSession ?: return
                scope.launch { runCatching { session.sendNotificationPosted(notification) } }
            }

            override fun onNotificationRemoved(id: String) {
                val session = activeSession ?: return
                scope.launch { runCatching { session.sendNotificationRemoved(id) } }
            }

            override fun collectActiveNotifications(): List<PhoneNotification> =
                RustLinkNotificationService.snapshotActive()
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_CONNECT -> {
                val bt = intent.getStringExtra(EXTRA_BT_ADDRESS) ?: return START_NOT_STICKY
                val name = intent.getStringExtra(EXTRA_HOST_NAME) ?: "Linux PC"
                val uuid = intent.getStringExtra(EXTRA_SERVICE_UUID) ?: return START_NOT_STICKY
                val id = intent.getStringExtra(EXTRA_HOST_ID).orEmpty()
                val fp = intent.getStringExtra(EXTRA_FINGERPRINT).orEmpty()
                val requestPair = intent.getBooleanExtra(EXTRA_REQUEST_PAIR, false)

                startForegroundCompat("Connecting to $name...")
                connectToPc(
                    pc = SavedPc(bt, name, uuid, id, fp),
                    requestPair = requestPair,
                )
            }

            ACTION_DISCONNECT -> {
                disconnectAndStop()
            }

            ACTION_REFRESH_HOST -> {
                val session = activeSession
                if (session != null) {
                    scope.launch {
                        runCatching {
                            session.requestHostTelemetry()
                            session.sendTelemetryReport(currentPhoneTelemetry())
                            session.sendNotificationSync(RustLinkNotificationService.snapshotActive())
                            session.sendCallsSync(PhoneDataReader.readRecentCalls(applicationContext))
                            session.sendMessagesSync(PhoneDataReader.readSmsThreads(applicationContext))
                        }
                    }
                }
            }
        }
        return START_STICKY
    }

    override fun onDestroy() {
        RustLinkState.notificationCallbacks = null
        runCatching { unregisterReceiver(batteryReceiver) }
        runCatching { unregisterReceiver(screenLockReceiver) }
        runCatching { contentResolver.unregisterContentObserver(callLogObserver) }
        runCatching { contentResolver.unregisterContentObserver(smsObserver) }
        activeSession?.close()
        activeSession = null
        scope.cancel()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun connectToPc(pc: SavedPc, requestPair: Boolean) {
        sessionJob?.cancel()
        activeSession?.close()
        activeSession = null

        sessionJob = scope.launch {
            RustLinkState.update {
                it.copy(
                    savedPc = if (requestPair) it.savedPc else pc,
                    status = ConnectionStatus.Connecting(pc.hostName),
                )
            }

            val btManager = getSystemService(BluetoothManager::class.java)
            val adapter = btManager?.adapter
            if (adapter == null || !adapter.isEnabled) {
                RustLinkState.update {
                    it.copy(status = ConnectionStatus.Error("Enable Bluetooth on your phone first"))
                }
                stopSelf()
                return@launch
            }

            try {
                val identity = DeviceIdentityStore.loadOrCreate(applicationContext)
                val conn = BtTlsClient.connect(
                    adapter = adapter,
                    btAddress = pc.btAddress,
                    serviceUuid = pc.serviceUuid,
                    identity = identity,
                    expectedFingerprintHex = pc.pinnedFingerprintHex.takeIf { it.length == 64 },
                )
                val session = RustLinkSession(conn, identity)
                activeSession = session

                val remoteInfo = session.sendHello()
                val updatedPc = pc.copy(
                    hostName = remoteInfo.name.ifBlank { pc.hostName },
                    hostDeviceId = remoteInfo.id.ifBlank { pc.hostDeviceId },
                    pinnedFingerprintHex = session.peerFingerprintHex,
                )

                if (requestPair) {
                    session.sendPairRequest()
                    RustLinkState.update {
                        it.copy(
                            status = ConnectionStatus.AwaitingPairing(
                                hostName = updatedPc.hostName,
                                sasCode = session.sasPairingCode,
                            ),
                        )
                    }
                    updateForegroundNotification("Approve code ${session.sasPairingCode} on ${updatedPc.hostName}")
                } else {
                    markSessionActive(session, updatedPc)
                }

                val heartbeatJob = launch {
                    var seq = 1L
                    while (isActive) {
                        delay(20_000)
                        runCatching { session.sendHeartbeat(seq++) }.onFailure { break }
                    }
                }

                try {
                    while (isActive) {
                        val env = session.readNextEnvelope()
                        handleEnvelope(session, updatedPc, env.payload.type, env.payload.data)
                    }
                } finally {
                    heartbeatJob.cancel()
                }
            } catch (err: Exception) {
                RustLinkState.update {
                    it.copy(status = ConnectionStatus.Error(err.message ?: "Bluetooth link closed"))
                }
            } finally {
                activeSession?.close()
                activeSession = null
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
            }
        }
    }

    private fun markSessionActive(session: RustLinkSession, pc: SavedPc) {
        SavedPcStore.save(applicationContext, pc)
        RustLinkState.update {
            it.copy(
                savedPc = pc,
                status = ConnectionStatus.Connected(pc.hostName),
            )
        }
        updateForegroundNotification("Linked to ${pc.hostName}")

        val phoneTelemetry = currentPhoneTelemetry()
        RustLinkState.update { it.copy(phoneTelemetry = phoneTelemetry) }
        runCatching {
            session.sendTelemetryReport(phoneTelemetry)
            session.requestHostTelemetry()
            val activeNotifs = RustLinkNotificationService.snapshotActive()
            if (activeNotifs.isNotEmpty()) {
                session.sendNotificationSync(activeNotifs)
            }
            val recentCalls = PhoneDataReader.readRecentCalls(applicationContext)
            if (recentCalls.isNotEmpty()) {
                session.sendCallsSync(recentCalls)
            }
            val smsThreads = PhoneDataReader.readSmsThreads(applicationContext)
            if (smsThreads.isNotEmpty()) {
                session.sendMessagesSync(smsThreads)
            }
        }
    }

    private fun handleEnvelope(
        session: RustLinkSession,
        pc: SavedPc,
        type: String,
        data: kotlinx.serialization.json.JsonObject,
    ) {
        when (type) {
            "pair_response" -> {
                val accepted = data["accepted"]?.jsonPrimitive?.booleanOrNull == true
                if (accepted) {
                    markSessionActive(session, pc)
                } else {
                    val reason = RustLinkSession.extractString(data, "reason") ?: "Pairing rejected"
                    RustLinkState.update { it.copy(status = ConnectionStatus.Error(reason)) }
                    session.close()
                }
            }

            "ping" -> {
                val nonce = data["nonce"]?.jsonPrimitive?.longOrNull ?: 0L
                val msg = RustLinkSession.extractString(data, "message")
                runCatching { session.sendPong(nonce, msg) }
            }

            "feature" -> {
                val cap = RustLinkSession.extractString(data, "capability") ?: return
                val action = RustLinkSession.extractString(data, "action") ?: return
                val body = data["body"] ?: return
                handleFeature(session, pc, cap, action, body)
            }

            "disconnect", "unpair" -> {
                if (type == "unpair") {
                    SavedPcStore.clear(applicationContext)
                }
                RustLinkState.update {
                    it.copy(
                        savedPc = if (type == "unpair") null else it.savedPc,
                        status = ConnectionStatus.Disconnected,
                        hostTelemetry = null,
                    )
                }
                session.close()
            }
        }
    }

    private fun handleFeature(
        session: RustLinkSession,
        pc: SavedPc,
        capability: String,
        action: String,
        body: kotlinx.serialization.json.JsonElement,
    ) {
        when (capability) {
            Capabilities.TELEMETRY -> when (action) {
                "report" -> {
                    val parsed = runCatching {
                        WireJson.decodeFromJsonElement<DeviceTelemetry>(body)
                    }.getOrNull() ?: return
                    RustLinkState.update {
                        it.copy(
                            status = ConnectionStatus.Connected(pc.hostName),
                            hostTelemetry = parsed,
                        )
                    }
                }

                "request" -> {
                    runCatching { session.sendTelemetryReport(currentPhoneTelemetry()) }
                }
            }

            Capabilities.NOTIFICATIONS -> when (action) {
                "dismiss" -> {
                    val id = runCatching {
                        body.jsonObject["id"]?.jsonPrimitive?.content
                    }.getOrNull()
                    if (!id.isNullOrBlank()) {
                        RustLinkNotificationService.dismissRemote(id)
                    }
                }

                "clear" -> {
                    RustLinkNotificationService.clearAllRemote()
                }
            }

            Capabilities.CALLS -> when (action) {
                "request" -> {
                    runCatching {
                        session.sendCallsSync(PhoneDataReader.readRecentCalls(applicationContext))
                    }
                }
            }

            Capabilities.SMS -> when (action) {
                "request" -> {
                    runCatching {
                        session.sendMessagesSync(PhoneDataReader.readSmsThreads(applicationContext))
                    }
                }
            }
        }
    }

    private fun currentPhoneTelemetry(): DeviceTelemetry {
        val sticky = registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        return readPhoneTelemetry(sticky)
    }

    private fun readPhoneTelemetry(intent: Intent?): DeviceTelemetry {
        // Prefer BatteryManager's live kernel fuel-gauge readout over the sticky
        // ACTION_BATTERY_CHANGED intent, which can be stale right after app wake.
        val bm = getSystemService(BatteryManager::class.java)
        val liveCapacity = bm?.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)
            ?.takeIf { it in 0..100 }

        val level = intent?.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) ?: -1
        val scale = intent?.getIntExtra(BatteryManager.EXTRA_SCALE, 100) ?: 100
        val stickyPct = if (level >= 0 && scale > 0) ((level * 100) / scale).coerceIn(0, 100) else null
        val pct = liveCapacity ?: stickyPct

        val status = intent?.getIntExtra(BatteryManager.EXTRA_STATUS, -1) ?: -1
        val stickyCharging = status == BatteryManager.BATTERY_STATUS_CHARGING ||
            status == BatteryManager.BATTERY_STATUS_FULL
        val charging = (bm?.isCharging == true) || stickyCharging

        val plugged = intent?.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0) ?: 0
        val powerSource = when (plugged) {
            BatteryManager.BATTERY_PLUGGED_AC -> "ac"
            BatteryManager.BATTERY_PLUGGED_USB -> "usb"
            BatteryManager.BATTERY_PLUGGED_WIRELESS -> "wireless"
            else -> if (charging) "usb" else "battery"
        }

        return DeviceTelemetry(
            batteryPercent = pct,
            charging = charging,
            powerSource = powerSource,
            osName = "Android ${Build.VERSION.RELEASE}",
            deviceModel = Build.MODEL,
            timestampMs = System.currentTimeMillis(),
        )
    }

    private fun disconnectAndStop() {
        sessionJob?.cancel()
        activeSession?.close()
        activeSession = null
        RustLinkState.update {
            it.copy(
                status = ConnectionStatus.Disconnected,
                hostTelemetry = null,
            )
        }
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    private fun createNotificationChannel() {
        val mgr = getSystemService(NotificationManager::class.java) ?: return
        val channel = NotificationChannel(
            CHANNEL_ID,
            "RustLink Connection",
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = "Keeps RustLink connected to your Linux PC over Bluetooth"
        }
        mgr.createNotificationChannel(channel)
    }

    private fun buildNotification(text: String): Notification {
        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_launcher_foreground)
            .setContentTitle("RustLink")
            .setContentText(text)
            .setOngoing(true)
            .setContentIntent(openIntent)
            .build()
    }

    private fun startForegroundCompat(text: String) {
        val notification = buildNotification(text)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(
                NOTIFICATION_ID,
                notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
            )
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
    }

    private fun updateForegroundNotification(text: String) {
        val mgr = getSystemService(NotificationManager::class.java) ?: return
        mgr.notify(NOTIFICATION_ID, buildNotification(text))
    }

    companion object {
        private const val CHANNEL_ID = "rustlink_connection"
        private const val NOTIFICATION_ID = 17160

        const val ACTION_CONNECT = "io.rustlink.android.action.CONNECT"
        const val ACTION_DISCONNECT = "io.rustlink.android.action.DISCONNECT"
        const val ACTION_REFRESH_HOST = "io.rustlink.android.action.REFRESH_HOST"

        private const val EXTRA_BT_ADDRESS = "bt_address"
        private const val EXTRA_HOST_NAME = "host_name"
        private const val EXTRA_SERVICE_UUID = "service_uuid"
        private const val EXTRA_HOST_ID = "host_id"
        private const val EXTRA_FINGERPRINT = "fingerprint"
        private const val EXTRA_REQUEST_PAIR = "request_pair"

        fun connectFromQr(context: Context, qr: PairingQrPayload) {
            val intent = Intent(context, RustLinkService::class.java).apply {
                action = ACTION_CONNECT
                putExtra(EXTRA_BT_ADDRESS, qr.btAddress)
                putExtra(EXTRA_HOST_NAME, qr.hostName)
                putExtra(EXTRA_SERVICE_UUID, qr.serviceUuid)
                putExtra(EXTRA_HOST_ID, qr.hostDeviceId)
                putExtra(EXTRA_FINGERPRINT, qr.expectedFingerprintHex)
                putExtra(EXTRA_REQUEST_PAIR, true)
            }
            context.startForegroundService(intent)
        }

        fun connectDirectBluetooth(context: Context, btAddress: String, hostName: String) {
            val intent = Intent(context, RustLinkService::class.java).apply {
                action = ACTION_CONNECT
                putExtra(EXTRA_BT_ADDRESS, btAddress)
                putExtra(EXTRA_HOST_NAME, hostName)
                putExtra(EXTRA_SERVICE_UUID, io.rustlink.android.protocol.RUSTLINK_BT_SERVICE_UUID)
                putExtra(EXTRA_HOST_ID, "")
                putExtra(EXTRA_FINGERPRINT, "")
                putExtra(EXTRA_REQUEST_PAIR, true)
            }
            context.startForegroundService(intent)
        }

        fun reconnectSaved(context: Context, pc: SavedPc) {
            val intent = Intent(context, RustLinkService::class.java).apply {
                action = ACTION_CONNECT
                putExtra(EXTRA_BT_ADDRESS, pc.btAddress)
                putExtra(EXTRA_HOST_NAME, pc.hostName)
                putExtra(EXTRA_SERVICE_UUID, pc.serviceUuid)
                putExtra(EXTRA_HOST_ID, pc.hostDeviceId)
                putExtra(EXTRA_FINGERPRINT, pc.pinnedFingerprintHex)
                putExtra(EXTRA_REQUEST_PAIR, false)
            }
            context.startForegroundService(intent)
        }

        fun disconnect(context: Context) {
            val intent = Intent(context, RustLinkService::class.java).apply {
                action = ACTION_DISCONNECT
            }
            context.startService(intent)
        }

        fun refreshHost(context: Context) {
            val intent = Intent(context, RustLinkService::class.java).apply {
                action = ACTION_REFRESH_HOST
            }
            context.startService(intent)
        }
    }
}
