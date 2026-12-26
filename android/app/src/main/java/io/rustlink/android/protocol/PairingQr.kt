package io.rustlink.android.protocol

import android.net.Uri

const val RUSTLINK_BT_SERVICE_UUID = "e84a3b10-7c4d-4f2a-9a1e-526c696e6b01"

/**
 * Parsed payload from the RustLink Desktop QR code:
 * `rustlink://pair?bt=<MAC>&name=<HOST>&uuid=<UUID>&id=<DEVICE_ID>&fp=<SHA256_HEX>`
 */
data class PairingQrPayload(
    val btAddress: String,
    val hostName: String,
    val serviceUuid: String,
    val hostDeviceId: String,
    val expectedFingerprintHex: String,
) {
    companion object {
        private val MAC_REGEX = Regex("^[0-9A-Fa-f]{2}(:[0-9A-Fa-f]{2}){5}$")

        fun parse(raw: String): PairingQrPayload? {
            val uri = runCatching { Uri.parse(raw.trim()) }.getOrNull() ?: return null
            if (!uri.scheme.equals("rustlink", ignoreCase = true) || uri.host != "pair") {
                return null
            }
            val bt = uri.getQueryParameter("bt")?.trim()?.uppercase() ?: return null
            if (!MAC_REGEX.matches(bt)) return null

            val name = uri.getQueryParameter("name")?.trim().orEmpty().ifEmpty { "Linux PC" }
            val uuid = uri.getQueryParameter("uuid")?.trim().orEmpty().ifEmpty { RUSTLINK_BT_SERVICE_UUID }
            val id = uri.getQueryParameter("id")?.trim().orEmpty()
            val fp = uri.getQueryParameter("fp")?.trim()?.lowercase().orEmpty()

            return PairingQrPayload(
                btAddress = bt,
                hostName = name,
                serviceUuid = uuid,
                hostDeviceId = id,
                expectedFingerprintHex = fp,
            )
        }
    }
}
