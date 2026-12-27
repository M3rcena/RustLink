package io.rustlink.android.service

import android.bluetooth.BluetoothDevice
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import io.rustlink.android.protocol.SavedPcStore

/**
 * Automatically reconnects to the saved Linux PC when Android establishes a
 * Bluetooth ACL link with it again (e.g. after returning in range or waking
 * the laptop), avoiding any persistent "Waiting..." notification while away.
 */
class BtReconnectReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != BluetoothDevice.ACTION_ACL_CONNECTED) return
        val state = RustLinkState.uiState.value
        if (state.userDisconnected || state.status !is ConnectionStatus.Disconnected) return

        @Suppress("DEPRECATION")
        val dev = intent.getParcelableExtra<BluetoothDevice>(BluetoothDevice.EXTRA_DEVICE) ?: return
        val saved = SavedPcStore.load(context.applicationContext) ?: return
        if (!dev.address.equals(saved.btAddress, ignoreCase = true)) return

        runCatching {
            RustLinkService.reconnectSaved(context.applicationContext, saved)
        }
    }
}
