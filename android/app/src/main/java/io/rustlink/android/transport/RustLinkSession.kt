package io.rustlink.android.transport

import android.os.Build
import io.rustlink.android.crypto.DeviceIdentity
import io.rustlink.android.protocol.CallLogEntry
import io.rustlink.android.protocol.Capabilities
import io.rustlink.android.protocol.DeviceTelemetry
import io.rustlink.android.protocol.FrameCodec
import io.rustlink.android.protocol.MediaState
import io.rustlink.android.protocol.PhoneNotification
import io.rustlink.android.protocol.SimCardInfo
import io.rustlink.android.protocol.SmsContact
import io.rustlink.android.protocol.SmsMessage
import io.rustlink.android.protocol.SmsThread
import io.rustlink.android.protocol.WireDeviceInfo
import io.rustlink.android.protocol.WireEnvelope
import io.rustlink.android.protocol.WireJson
import io.rustlink.android.protocol.WirePayload
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.encodeToJsonElement
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import java.io.IOException
import java.util.concurrent.atomic.AtomicLong

/**
 * Manages the framed RustLink protocol session over an established
 * [BtTlsConnection]: `Hello` exchange, SAS pairing, heartbeats, exact
 * bidirectional telemetry, and live notification mirroring.
 */
class RustLinkSession(
    private val connection: BtTlsConnection,
    private val localIdentity: DeviceIdentity,
    private val localName: String = Build.MODEL.ifBlank { "Android Phone" },
) {
    private val nextSeq = AtomicLong(1)
    private val writeLock = Any()

    val peerFingerprintHex: String get() = connection.peerFingerprintHex
    val sasPairingCode: String get() = localIdentity.pairingCodeWith(connection.peerFingerprintBytes)

    fun localDeviceInfo(): WireDeviceInfo = WireDeviceInfo(
        id = localIdentity.deviceId,
        name = localName,
        deviceType = "phone",
        tcpPort = 0,
    )

    @Throws(IOException::class)
    fun sendHello(): WireDeviceInfo {
        sendPayload(
            "hello",
            buildJsonObject {
                put("device", WireJson.encodeToJsonElement(localDeviceInfo()))
            },
        )
        val reply = FrameCodec.readEnvelope(connection.input)
        if (reply.payload.type != "hello") {
            throw IOException("Expected hello packet, received ${reply.payload.type}")
        }
        val deviceEl = reply.payload.data["device"]
            ?: throw IOException("Hello packet missing device field")
        return WireJson.decodeFromJsonElement(deviceEl)
    }

    @Throws(IOException::class)
    fun sendPairRequest() {
        sendPayload(
            "pair_request",
            buildJsonObject {
                put("device", WireJson.encodeToJsonElement(localDeviceInfo()))
            },
        )
    }

    @Throws(IOException::class)
    fun sendTelemetryReport(telemetry: DeviceTelemetry) {
        sendFeature(
            capability = Capabilities.TELEMETRY,
            action = "report",
            body = WireJson.encodeToJsonElement(telemetry),
        )
    }

    @Throws(IOException::class)
    fun requestHostTelemetry() {
        sendFeature(
            capability = Capabilities.TELEMETRY,
            action = "request",
            body = JsonObject(emptyMap()),
        )
    }

    @Throws(IOException::class)
    fun sendNotificationPosted(notification: PhoneNotification) {
        sendFeature(
            capability = Capabilities.NOTIFICATIONS,
            action = "posted",
            body = WireJson.encodeToJsonElement(notification),
        )
    }

    @Throws(IOException::class)
    fun sendNotificationSync(notifications: List<PhoneNotification>) {
        sendFeature(
            capability = Capabilities.NOTIFICATIONS,
            action = "sync",
            body = buildJsonObject {
                put("notifications", WireJson.encodeToJsonElement(notifications))
            },
        )
    }

    @Throws(IOException::class)
    fun sendNotificationRemoved(id: String) {
        sendFeature(
            capability = Capabilities.NOTIFICATIONS,
            action = "removed",
            body = buildJsonObject { put("id", id) },
        )
    }

    @Throws(IOException::class)
    fun sendCallsSync(calls: List<CallLogEntry>) {
        sendFeature(
            capability = Capabilities.CALLS,
            action = "sync",
            body = buildJsonObject {
                put("calls", WireJson.encodeToJsonElement(calls))
            },
        )
    }

    @Throws(IOException::class)
    fun sendMessagesSync(threads: List<SmsThread>) {
        sendFeature(
            capability = Capabilities.SMS,
            action = "sync",
            body = buildJsonObject {
                put("threads", WireJson.encodeToJsonElement(threads))
            },
        )
    }

    @Throws(IOException::class)
    fun sendSmsThread(threadId: String, messages: List<SmsMessage>) {
        sendFeature(
            capability = Capabilities.SMS,
            action = "thread",
            body = buildJsonObject {
                put("thread_id", threadId)
                put("messages", WireJson.encodeToJsonElement(messages))
            },
        )
    }

    @Throws(IOException::class)
    fun sendSmsMeta(contacts: List<SmsContact>, sims: List<SimCardInfo>) {
        sendFeature(
            capability = Capabilities.SMS,
            action = "meta",
            body = buildJsonObject {
                put("contacts", WireJson.encodeToJsonElement(contacts))
                put("sims", WireJson.encodeToJsonElement(sims))
            },
        )
    }

    @Throws(IOException::class)
    fun sendSmsSent(ok: Boolean, threadId: String?, address: String, error: String?) {
        sendFeature(
            capability = Capabilities.SMS,
            action = "sent",
            body = buildJsonObject {
                put("ok", ok)
                if (!threadId.isNullOrBlank()) put("thread_id", threadId)
                put("address", address)
                if (!error.isNullOrBlank()) put("error", error)
            },
        )
    }

    @Throws(IOException::class)
    fun sendMediaReport(media: MediaState) {
        sendFeature(
            capability = Capabilities.MEDIA,
            action = "report",
            body = WireJson.encodeToJsonElement(media),
        )
    }

    @Throws(IOException::class)
    fun sendUnpair(reason: String) {
        sendPayload("unpair", buildJsonObject { put("reason", reason) })
    }

    @Throws(IOException::class)
    fun sendHeartbeat(seq: Long) {
        sendPayload("heartbeat", buildJsonObject { put("seq", seq) })
    }

    @Throws(IOException::class)
    fun sendPong(nonce: Long, message: String?) {
        sendPayload(
            "pong",
            buildJsonObject {
                put("nonce", nonce)
                if (message != null) put("message", message)
            },
        )
    }

    @Throws(IOException::class)
    fun readNextEnvelope(): WireEnvelope = FrameCodec.readEnvelope(connection.input)

    fun close() {
        runCatching {
            sendPayload("disconnect", buildJsonObject { put("reason", "closed by user") })
        }
        connection.close()
    }

    private fun sendFeature(
        capability: String,
        action: String,
        body: kotlinx.serialization.json.JsonElement,
    ) {
        sendPayload(
            "feature",
            buildJsonObject {
                put("capability", capability)
                put("action", action)
                put("body", body)
            },
        )
    }

    private fun sendPayload(type: String, data: JsonObject) {
        val env = WireEnvelope(
            id = nextSeq.getAndIncrement(),
            payload = WirePayload(type = type, data = data),
        )
        synchronized(writeLock) {
            FrameCodec.writeEnvelope(connection.output, env)
        }
    }

    companion object {
        fun extractString(obj: JsonObject, key: String): String? =
            runCatching { obj[key]?.jsonPrimitive?.content }.getOrNull()
    }
}
