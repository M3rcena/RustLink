package io.rustlink.android.protocol

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException

const val PROTOCOL_VERSION = 1
const val MAX_FRAME_SIZE = 1024 * 1024

object Capabilities {
    const val PING = "rustlink.ping"
    const val TELEMETRY = "rustlink.telemetry"
    const val NOTIFICATIONS = "rustlink.notifications"
    const val CALLS = "rustlink.calls"
    const val SMS = "rustlink.sms"
    const val MEDIA = "rustlink.media"
}

val WireJson = Json {
    ignoreUnknownKeys = true
    encodeDefaults = true
    explicitNulls = false
}

@Serializable
data class WireEnvelope(
    val version: Int = PROTOCOL_VERSION,
    val id: Long,
    @SerialName("timestamp_ms") val timestampMs: Long = System.currentTimeMillis(),
    val payload: WirePayload,
)

@Serializable
data class WirePayload(
    val type: String,
    val data: JsonObject,
)

@Serializable
data class WireDeviceInfo(
    val id: String,
    val name: String,
    @SerialName("device_type") val deviceType: String = "phone",
    @SerialName("protocol_version") val protocolVersion: Int = PROTOCOL_VERSION,
    @SerialName("tcp_port") val tcpPort: Int = 0,
    val capabilities: List<String> = listOf(
        Capabilities.CALLS,
        Capabilities.MEDIA,
        Capabilities.NOTIFICATIONS,
        Capabilities.PING,
        Capabilities.SMS,
        Capabilities.TELEMETRY,
    ),
)

@Serializable
data class DeviceTelemetry(
    @SerialName("battery_percent") val batteryPercent: Int? = null,
    val charging: Boolean? = null,
    @SerialName("power_source") val powerSource: String? = null,
    @SerialName("os_name") val osName: String? = null,
    @SerialName("device_model") val deviceModel: String? = null,
    @SerialName("memory_used_mb") val memoryUsedMb: Long? = null,
    @SerialName("memory_total_mb") val memoryTotalMb: Long? = null,
    @SerialName("timestamp_ms") val timestampMs: Long = System.currentTimeMillis(),
)

@Serializable
data class PhoneNotification(
    val id: String,
    @SerialName("package_name") val packageName: String = "",
    @SerialName("app_name") val appName: String,
    val title: String,
    val body: String = "",
    @SerialName("timestamp_ms") val timestampMs: Long = System.currentTimeMillis(),
    val dismissable: Boolean = true,
    @SerialName("app_icon_png") val appIconPng: String? = null,
    @SerialName("is_locked") val isLocked: Boolean = false,
    @SerialName("can_reply") val canReply: Boolean = false,
    @SerialName("can_mark_read") val canMarkRead: Boolean = false,
)

@Serializable
data class CallLogEntry(
    val id: String,
    val name: String = "",
    val number: String = "",
    val direction: String = "unknown",
    @SerialName("duration_secs") val durationSecs: Long = 0,
    @SerialName("timestamp_ms") val timestampMs: Long = 0,
)

@Serializable
data class SmsThread(
    @SerialName("thread_id") val threadId: String,
    val address: String = "",
    @SerialName("contact_name") val contactName: String = "",
    val snippet: String = "",
    @SerialName("timestamp_ms") val timestampMs: Long = 0,
    val unread: Boolean = false,
    @SerialName("unread_count") val unreadCount: Int = 0,
    val incoming: Boolean = true,
    @SerialName("avatar_png") val avatarPng: String? = null,
)

@Serializable
data class SmsMessage(
    val id: String,
    @SerialName("thread_id") val threadId: String,
    val address: String = "",
    val body: String = "",
    @SerialName("timestamp_ms") val timestampMs: Long = 0,
    val incoming: Boolean = true,
    @SerialName("is_mms") val isMms: Boolean = false,
    val status: String = "received",
    @SerialName("image_b64") val imageB64: String? = null,
)

@Serializable
data class SimCardInfo(
    @SerialName("subscription_id") val subscriptionId: Int,
    @SerialName("slot_index") val slotIndex: Int = 0,
    @SerialName("display_name") val displayName: String = "",
    @SerialName("carrier_name") val carrierName: String = "",
    val number: String = "",
)

@Serializable
data class SmsContact(
    val name: String,
    val number: String,
)

@Serializable
data class MediaVolumeState(
    val level: Int = 0,
    val max: Int = 0,
    val muted: Boolean = false,
)

@Serializable
data class MediaSessionSummary(
    @SerialName("session_id") val sessionId: String,
    @SerialName("app_name") val appName: String = "",
    val status: String = "idle",
    val title: String = "",
    val artist: String = "",
    val active: Boolean = false,
)

@Serializable
data class MediaCustomAction(
    @SerialName("action_id") val actionId: String,
    val label: String = "",
    @SerialName("icon_png") val iconPng: String? = null,
)

@Serializable
data class MediaQueueItem(
    @SerialName("queue_id") val queueId: Long,
    val title: String = "",
    val artist: String = "",
)

@Serializable
data class MediaState(
    @SerialName("session_id") val sessionId: String = "",
    val status: String = "idle",
    val title: String = "",
    val artist: String = "",
    val album: String = "",
    @SerialName("app_name") val appName: String = "",
    @SerialName("track_id") val trackId: String = "",
    @SerialName("position_ms") val positionMs: Long = 0,
    @SerialName("duration_ms") val durationMs: Long = 0,
    @SerialName("playback_speed_x100") val playbackSpeedX100: Int = 100,
    @SerialName("can_seek") val canSeek: Boolean = false,
    @SerialName("can_skip_next") val canSkipNext: Boolean = false,
    @SerialName("can_skip_prev") val canSkipPrev: Boolean = false,
    @SerialName("output_device") val outputDevice: String = "",
    val volume: MediaVolumeState? = null,
    val sessions: List<MediaSessionSummary> = emptyList(),
    @SerialName("custom_actions") val customActions: List<MediaCustomAction> = emptyList(),
    val queue: List<MediaQueueItem> = emptyList(),
    @SerialName("timestamp_ms") val timestampMs: Long = System.currentTimeMillis(),
    @SerialName("artwork_png") val artworkPng: String? = null,
)

object FrameCodec {
    @Throws(IOException::class)
    fun writeEnvelope(out: DataOutputStream, envelope: WireEnvelope) {
        val bytes = WireJson.encodeToString(envelope).toByteArray(Charsets.UTF_8)
        if (bytes.isEmpty() || bytes.size > MAX_FRAME_SIZE) {
            throw IOException("Invalid frame size: ${bytes.size}")
        }
        out.writeInt(bytes.size)
        out.write(bytes)
        out.flush()
    }

    @Throws(IOException::class)
    fun readEnvelope(input: DataInputStream): WireEnvelope {
        val len = input.readInt()
        if (len <= 0 || len > MAX_FRAME_SIZE) {
            throw IOException("Invalid incoming frame length: $len")
        }
        val buf = ByteArray(len)
        input.readFully(buf)
        val envelope = WireJson.decodeFromString<WireEnvelope>(String(buf, Charsets.UTF_8))
        if (envelope.version != PROTOCOL_VERSION) {
            throw IOException("Unsupported protocol version: ${envelope.version}")
        }
        return envelope
    }
}
