package io.rustlink.android.service

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.bluetooth.BluetoothDevice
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
import android.os.PowerManager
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
import java.util.concurrent.atomic.AtomicLong
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.intOrNull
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
    private val sessionGen = AtomicLong(0)

    @Volatile
    private var activeSession: RustLinkSession? = null

    @Volatile
    private var activeTargetAddress: String? = null

    @Volatile
    private var pairingCompletedInSession: Boolean = false

    @Volatile
    private var activeSmsThreadId: String? = null

    private var mediaController: PhoneMediaController? = null
    private var sessionWakeLock: PowerManager.WakeLock? = null
    private var lastNotificationText: String? = null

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
                    activeSmsThreadId?.let { tid ->
                        session.sendSmsThread(tid, PhoneDataReader.readThreadMessages(applicationContext, tid))
                    }
                }
            }
        }
    }

    // If the user unpairs the PC in Android Bluetooth settings while linked,
    // notify Linux (if connected) and unlink cleanly back to the linking screen.
    private val btBondReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action != BluetoothDevice.ACTION_BOND_STATE_CHANGED) return
            val bondState = intent.getIntExtra(BluetoothDevice.EXTRA_BOND_STATE, BluetoothDevice.ERROR)
            if (bondState != BluetoothDevice.BOND_NONE) return

            @Suppress("DEPRECATION")
            val dev = intent.getParcelableExtra<BluetoothDevice>(BluetoothDevice.EXTRA_DEVICE) ?: return
            val saved = RustLinkState.uiState.value.savedPc ?: SavedPcStore.load(applicationContext) ?: return
            if (!dev.address.equals(saved.btAddress, ignoreCase = true)) return

            unpairAndStop("Bluetooth pairing removed on phone")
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
        registerReceiver(btBondReceiver, IntentFilter(BluetoothDevice.ACTION_BOND_STATE_CHANGED))
        runCatching {
            contentResolver.registerContentObserver(CallLog.Calls.CONTENT_URI, true, callLogObserver)
        }
        runCatching {
            contentResolver.registerContentObserver(Telephony.Sms.CONTENT_URI, true, smsObserver)
        }
        runCatching {
            contentResolver.registerContentObserver(Telephony.MmsSms.CONTENT_URI, true, smsObserver)
        }

        val mc = PhoneMediaController(applicationContext) { mediaState ->
            val session = activeSession ?: return@PhoneMediaController
            scope.launch {
                runCatching { session.sendMediaReport(mediaState) }
            }
        }
        mediaController = mc
        RustLinkNotificationService.ensureBound(applicationContext)
        mc.start()

        RustLinkState.notificationCallbacks = object : RustLinkState.NotificationBridge {
            override fun onNotificationPosted(notification: PhoneNotification) {
                val session = activeSession ?: return
                scope.launch { runCatching { session.sendNotificationPosted(notification) } }
            }

            override fun onNotificationRemoved(id: String) {
                val session = activeSession ?: return
                scope.launch { runCatching { session.sendNotificationRemoved(id) } }
            }

            override fun onListenerReady() {
                mediaController?.start()
                val session = activeSession ?: return
                scope.launch {
                    runCatching {
                        val activeNotifs = RustLinkNotificationService.snapshotActive()
                        if (activeNotifs.isNotEmpty()) {
                            session.sendNotificationSync(activeNotifs)
                        }
                        mediaController?.snapshot()?.let { session.sendMediaReport(it) }
                    }
                }
            }
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // When Android/MIUI restarts a START_STICKY service in background after
        // process reclamation, intent is null: resume the saved PC link automatically.
        if (intent == null) {
            val saved = SavedPcStore.load(applicationContext)
            if (saved != null && !RustLinkState.uiState.value.userDisconnected) {
                startForegroundCompat("Reconnecting to ${saved.hostName}...")
                connectToPc(pc = saved, requestPair = false)
            }
            return START_STICKY
        }

        when (intent.action) {
            ACTION_CONNECT -> {
                val bt = intent.getStringExtra(EXTRA_BT_ADDRESS) ?: return START_NOT_STICKY
                val name = intent.getStringExtra(EXTRA_HOST_NAME) ?: "Linux PC"
                val uuid = intent.getStringExtra(EXTRA_SERVICE_UUID) ?: return START_NOT_STICKY
                val id = intent.getStringExtra(EXTRA_HOST_ID).orEmpty()
                val fp = intent.getStringExtra(EXTRA_FINGERPRINT).orEmpty()
                val requestPair = intent.getBooleanExtra(EXTRA_REQUEST_PAIR, false)

                // Never tear down an already-connecting or active session to the same PC
                // when an OS broadcast (ACTION_ACL_CONNECTED) or onResume fires redundantly.
                if (!requestPair &&
                    sessionJob?.isActive == true &&
                    activeTargetAddress.equals(bt, ignoreCase = true)
                ) {
                    return START_STICKY
                }

                val wasBonded = if (requestPair) {
                    true
                } else {
                    SavedPcStore.load(applicationContext)?.wasBonded ?: true
                }
                startForegroundCompat("Connecting to $name...")
                connectToPc(
                    pc = SavedPc(bt, name, uuid, id, fp, wasBonded),
                    requestPair = requestPair,
                )
            }

            ACTION_DISCONNECT -> {
                disconnectAndStop()
            }

            ACTION_UNPAIR -> {
                unpairAndStop("Unpaired by user on phone")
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
                            session.sendSmsMeta(
                                PhoneDataReader.readContacts(applicationContext),
                                PhoneDataReader.readSimCards(applicationContext),
                            )
                            mediaController?.snapshot()?.let { session.sendMediaReport(it) }
                        }
                    }
                }
            }
        }
        return START_STICKY
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        // Leave an active foreground session untouched when swiped from Recents,
        // without re-spawning reconnect notifications when the PC is offline.
        super.onTaskRemoved(rootIntent)
    }

    override fun onDestroy() {
        releaseSessionWakeLock()
        RustLinkState.notificationCallbacks = null
        mediaController?.stop()
        mediaController = null
        runCatching { unregisterReceiver(batteryReceiver) }
        runCatching { unregisterReceiver(screenLockReceiver) }
        runCatching { unregisterReceiver(btBondReceiver) }
        runCatching { contentResolver.unregisterContentObserver(callLogObserver) }
        runCatching { contentResolver.unregisterContentObserver(smsObserver) }
        activeSession?.close()
        activeSession = null
        scope.cancel()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun connectToPc(pc: SavedPc, requestPair: Boolean) {
        val myGen = sessionGen.incrementAndGet()
        activeTargetAddress = pc.btAddress
        sessionJob?.cancel()
        activeSession?.close()
        activeSession = null
        pairingCompletedInSession = !requestPair

        sessionJob = scope.launch {
            var currentPc = pc
            var shouldPair = requestPair
            var retryAttempt = 0

            try {
                while (isActive) {
                    if (RustLinkState.uiState.value.userDisconnected) {
                        break
                    }

                    RustLinkState.update {
                        it.copy(
                            savedPc = if (shouldPair) it.savedPc else currentPc,
                            status = ConnectionStatus.Connecting(currentPc.hostName),
                        )
                    }

                    val btManager = getSystemService(BluetoothManager::class.java)
                    val adapter = btManager?.adapter
                    if (adapter == null || !adapter.isEnabled) {
                        RustLinkState.update {
                            it.copy(
                                status = if (shouldPair) {
                                    ConnectionStatus.Error("Enable Bluetooth on your phone first")
                                } else {
                                    ConnectionStatus.Disconnected
                                },
                                hostTelemetry = null,
                            )
                        }
                        break
                    }

                    // If this saved PC was bonded in OS Bluetooth and the user unpaired it
                    // from Android Bluetooth settings, auto-unlink instead of failing connect.
                    if (!shouldPair && currentPc.wasBonded && !RustLinkState.isBtAddressBonded(adapter, currentPc.btAddress)) {
                        RustLinkState.clearLinkedPc(applicationContext)
                        break
                    }

                    var rejectedDuringPair = false
                    var localSession: RustLinkSession? = null
                    try {
                        val identity = DeviceIdentityStore.loadOrCreate(applicationContext)
                        val conn = BtTlsClient.connect(
                            adapter = adapter,
                            btAddress = currentPc.btAddress,
                            serviceUuid = currentPc.serviceUuid,
                            identity = identity,
                            expectedFingerprintHex = currentPc.pinnedFingerprintHex.takeIf { it.length == 64 },
                        )
                        val session = RustLinkSession(conn, identity)
                        localSession = session
                        activeSession = session
                        acquireSessionWakeLock()

                        val remoteInfo = session.sendHello()
                        val updatedPc = currentPc.copy(
                            hostName = remoteInfo.name.ifBlank { currentPc.hostName },
                            hostDeviceId = remoteInfo.id.ifBlank { currentPc.hostDeviceId },
                            pinnedFingerprintHex = session.peerFingerprintHex,
                            wasBonded = RustLinkState.isBtAddressBonded(adapter, currentPc.btAddress),
                        )
                        currentPc = updatedPc
                        retryAttempt = 0

                        if (shouldPair) {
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
                                if (pairingCompletedInSession) {
                                    shouldPair = false
                                }
                            }
                        } finally {
                            heartbeatJob.cancel()
                        }
                    } catch (err: Exception) {
                        if (shouldPair) {
                            rejectedDuringPair = true
                            RustLinkState.update {
                                it.copy(status = ConnectionStatus.Error(err.message ?: "Bluetooth link closed"))
                            }
                        }
                    } finally {
                        localSession?.close()
                        if (activeSession === localSession) {
                            releaseSessionWakeLock()
                            activeSession = null
                        }
                    }

                    // Stop immediately if pairing failed/rejected, user disconnected, or device was unpaired.
                    val stateNow = RustLinkState.uiState.value
                    if (rejectedDuringPair ||
                        shouldPair ||
                        stateNow.userDisconnected ||
                        SavedPcStore.load(applicationContext) == null
                    ) {
                        break
                    }

                    // PC app closed or out of range: try a brief reconnect window (~37s)
                    // so quick PC app restarts reconnect automatically, then stop cleanly
                    // and clear the notification instead of staying stuck "Waiting..." all day.
                    if (retryAttempt >= MAX_RECONNECT_ATTEMPTS) {
                        RustLinkState.update {
                            it.copy(
                                status = ConnectionStatus.Disconnected,
                                hostTelemetry = null,
                            )
                        }
                        break
                    }
                    val waitMs = RECONNECT_BACKOFF_MS[retryAttempt++]
                    RustLinkState.update {
                        it.copy(
                            status = ConnectionStatus.Connecting(currentPc.hostName),
                            hostTelemetry = null,
                        )
                    }
                    updateForegroundNotification("Reconnecting to ${currentPc.hostName}...")
                    delay(waitMs)
                }
            } finally {
                // Only tear down the foreground service if no newer connectToPc()
                // superseded this coroutine.
                if (sessionGen.get() == myGen) {
                    lastNotificationText = null
                    activeTargetAddress = null
                    activeSession?.close()
                    activeSession = null
                    stopForeground(STOP_FOREGROUND_REMOVE)
                    stopSelf()
                }
            }
        }
    }

    private fun markSessionActive(session: RustLinkSession, pc: SavedPc) {
        pairingCompletedInSession = true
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
            RustLinkNotificationService.ensureBound(applicationContext)
        }

        // Run heavier ContentResolver syncs asynchronously so the RFCOMM reader
        // loop starts immediately without blocking on SMS/contacts decoding.
        scope.launch {
            if (activeSession !== session) return@launch
            runCatching {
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
                val contacts = PhoneDataReader.readContacts(applicationContext)
                val sims = PhoneDataReader.readSimCards(applicationContext)
                if (contacts.isNotEmpty() || sims.isNotEmpty()) {
                    session.sendSmsMeta(contacts, sims)
                }
                mediaController?.resetArtworkSync()
                mediaController?.start()
                mediaController?.snapshot()?.let { session.sendMediaReport(it) }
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

                "reply" -> {
                    val obj = runCatching { body.jsonObject }.getOrNull() ?: return
                    val id = obj["id"]?.jsonPrimitive?.content.orEmpty()
                    val text = obj["text"]?.jsonPrimitive?.content.orEmpty()
                    if (id.isNotBlank() && text.isNotBlank()) {
                        RustLinkNotificationService.replyRemote(id, text)
                    }
                }

                "mark_read" -> {
                    val id = runCatching {
                        body.jsonObject["id"]?.jsonPrimitive?.content
                    }.getOrNull()
                    if (!id.isNullOrBlank()) {
                        RustLinkNotificationService.markReadRemote(id)
                    }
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
                    scope.launch {
                        runCatching {
                            session.sendMessagesSync(PhoneDataReader.readSmsThreads(applicationContext))
                            session.sendSmsMeta(
                                PhoneDataReader.readContacts(applicationContext),
                                PhoneDataReader.readSimCards(applicationContext),
                            )
                        }
                    }
                }

                "thread_request" -> {
                    val threadId = runCatching {
                        body.jsonObject["thread_id"]?.jsonPrimitive?.content
                    }.getOrNull()?.trim().orEmpty()
                    if (threadId.isNotEmpty()) {
                        activeSmsThreadId = threadId
                        scope.launch {
                            runCatching {
                                val msgs = PhoneDataReader.readThreadMessages(applicationContext, threadId)
                                session.sendSmsThread(threadId, msgs)
                            }
                        }
                    }
                }

                "send" -> {
                    val obj = runCatching { body.jsonObject }.getOrNull() ?: return
                    val address = obj["address"]?.jsonPrimitive?.content.orEmpty().trim()
                    val text = obj["body"]?.jsonPrimitive?.content.orEmpty()
                    val threadId = obj["thread_id"]?.jsonPrimitive?.content?.takeIf { it.isNotBlank() }
                    val subId = obj["subscription_id"]?.jsonPrimitive?.intOrNull
                    if (address.isNotEmpty() && text.isNotBlank()) {
                        scope.launch {
                            val result = PhoneDataReader.sendSms(
                                context = applicationContext,
                                address = address,
                                body = text,
                                threadId = threadId,
                                subscriptionId = subId,
                            )
                            runCatching {
                                session.sendSmsSent(
                                    ok = result.isSuccess,
                                    threadId = threadId,
                                    address = address,
                                    error = result.exceptionOrNull()?.message,
                                )
                            }
                            runCatching {
                                session.sendMessagesSync(PhoneDataReader.readSmsThreads(applicationContext))
                                val targetThread = threadId ?: activeSmsThreadId
                                if (!targetThread.isNullOrBlank()) {
                                    session.sendSmsThread(
                                        targetThread,
                                        PhoneDataReader.readThreadMessages(applicationContext, targetThread),
                                    )
                                }
                            }
                        }
                    }
                }

                "mark_read" -> {
                    val threadId = runCatching {
                        body.jsonObject["thread_id"]?.jsonPrimitive?.content
                    }.getOrNull()?.trim().orEmpty()
                    if (threadId.isNotEmpty()) {
                        scope.launch {
                            val (addr, contactName) = PhoneDataReader.resolveThreadAddress(
                                applicationContext,
                                threadId,
                            )
                            RustLinkNotificationService.markSmsNotificationRead(addr, contactName)
                        }
                    }
                }
            }

            Capabilities.MEDIA -> when (action) {
                "request" -> {
                    mediaController?.start()
                    runCatching {
                        mediaController?.snapshot()?.let { session.sendMediaReport(it) }
                    }
                }

                "control" -> {
                    runCatching { body.jsonObject }.getOrNull()?.let { obj ->
                        mediaController?.handleControl(obj)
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

    private fun unpairAndStop(reason: String) {
        val currentSession = activeSession
        sessionJob?.cancel()
        activeSession = null
        RustLinkState.clearLinkedPc(applicationContext)
        scope.launch {
            runCatching { currentSession?.sendUnpair(reason) }
            runCatching { currentSession?.close() }
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
        }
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

    private fun acquireSessionWakeLock() {
        runCatching {
            val wl = sessionWakeLock ?: getSystemService(PowerManager::class.java)
                ?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "RustLink::BtSession")
                ?.also {
                    it.setReferenceCounted(false)
                    sessionWakeLock = it
                }
            if (wl != null && !wl.isHeld) {
                // Keep CPU awake for live Bluetooth RFCOMM & MediaSession callbacks
                // while screen is locked or app is backgrounded (released on disconnect).
                wl.acquire(12 * 60 * 60 * 1000L)
            }
        }
    }

    private fun releaseSessionWakeLock() {
        runCatching {
            val wl = sessionWakeLock
            if (wl != null && wl.isHeld) {
                wl.release()
            }
        }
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
        lastNotificationText = text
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
        // Avoid re-posting identical notification text so dismissing it stays dismissed.
        if (text == lastNotificationText) return
        lastNotificationText = text
        val mgr = getSystemService(NotificationManager::class.java) ?: return
        mgr.notify(NOTIFICATION_ID, buildNotification(text))
    }

    companion object {
        private const val CHANNEL_ID = "rustlink_connection"
        private const val NOTIFICATION_ID = 17160
        private val RECONNECT_BACKOFF_MS = longArrayOf(2_500L, 4_000L, 6_000L, 10_000L, 15_000L)
        private val MAX_RECONNECT_ATTEMPTS = RECONNECT_BACKOFF_MS.size

        const val ACTION_CONNECT = "io.rustlink.android.action.CONNECT"
        const val ACTION_DISCONNECT = "io.rustlink.android.action.DISCONNECT"
        const val ACTION_UNPAIR = "io.rustlink.android.action.UNPAIR"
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

        fun unpair(context: Context) {
            val intent = Intent(context, RustLinkService::class.java).apply {
                action = ACTION_UNPAIR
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
