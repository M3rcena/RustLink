package io.rustlink.android.protocol

import android.content.Context

data class SavedPc(
    val btAddress: String,
    val hostName: String,
    val serviceUuid: String,
    val hostDeviceId: String,
    val pinnedFingerprintHex: String,
    val wasBonded: Boolean = true,
)

/**
 * Stores the linked Linux PC's Bluetooth MAC and pinned SHA-256 certificate
 * fingerprint in app-private SharedPreferences.
 */
object SavedPcStore {
    private const val PREFS = "rustlink_linked_pc"
    private const val KEY_BT = "bt_address"
    private const val KEY_NAME = "host_name"
    private const val KEY_UUID = "service_uuid"
    private const val KEY_ID = "host_device_id"
    private const val KEY_FP = "pinned_fingerprint_hex"
    private const val KEY_BONDED = "was_bonded"

    fun load(context: Context): SavedPc? {
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        val bt = prefs.getString(KEY_BT, null) ?: return null
        return SavedPc(
            btAddress = bt,
            hostName = prefs.getString(KEY_NAME, "Linux PC") ?: "Linux PC",
            serviceUuid = prefs.getString(KEY_UUID, RUSTLINK_BT_SERVICE_UUID) ?: RUSTLINK_BT_SERVICE_UUID,
            hostDeviceId = prefs.getString(KEY_ID, "") ?: "",
            pinnedFingerprintHex = prefs.getString(KEY_FP, "") ?: "",
            wasBonded = prefs.getBoolean(KEY_BONDED, true),
        )
    }

    fun save(context: Context, pc: SavedPc) {
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit()
            .putString(KEY_BT, pc.btAddress)
            .putString(KEY_NAME, pc.hostName)
            .putString(KEY_UUID, pc.serviceUuid)
            .putString(KEY_ID, pc.hostDeviceId)
            .putString(KEY_FP, pc.pinnedFingerprintHex)
            .putBoolean(KEY_BONDED, pc.wasBonded)
            .apply()
    }

    fun clear(context: Context) {
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().clear().apply()
    }
}
