package io.rustlink.android.service

import android.app.Notification
import android.content.ComponentName
import android.content.Context
import android.provider.Settings
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import io.rustlink.android.protocol.PhoneNotification

/**
 * Mirrors live Android notifications to RustLink Desktop and honors remote
 * dismiss/clear commands sent back from Linux.
 */
class RustLinkNotificationService : NotificationListenerService() {

    override fun onListenerConnected() {
        super.onListenerConnected()
        instance = this
        RustLinkState.update { it.copy(notificationAccessGranted = true) }
    }

    override fun onListenerDisconnected() {
        if (instance === this) {
            instance = null
        }
        super.onListenerDisconnected()
    }

    override fun onNotificationPosted(sbn: StatusBarNotification) {
        val mapped = toPhoneNotification(sbn) ?: return
        RustLinkState.notificationCallbacks?.onNotificationPosted(mapped)
    }

    override fun onNotificationRemoved(sbn: StatusBarNotification) {
        if (sbn.packageName == packageName) return
        RustLinkState.notificationCallbacks?.onNotificationRemoved(sbn.key)
    }

    private fun toPhoneNotification(sbn: StatusBarNotification): PhoneNotification? {
        if (sbn.packageName == packageName) return null
        val n = sbn.notification
        if ((n.flags and Notification.FLAG_GROUP_SUMMARY) != 0) return null
        if ((n.flags and Notification.FLAG_ONGOING_EVENT) != 0 && !sbn.isClearable) return null

        val extras = n.extras
        val title = extras.getCharSequence(Notification.EXTRA_TITLE)?.toString()?.trim().orEmpty()
        val text = (extras.getCharSequence(Notification.EXTRA_BIG_TEXT)
            ?: extras.getCharSequence(Notification.EXTRA_TEXT))
            ?.toString()?.trim().orEmpty()

        if (title.isEmpty() && text.isEmpty()) return null

        val appLabel = runCatching {
            val appInfo = packageManager.getApplicationInfo(sbn.packageName, 0)
            packageManager.getApplicationLabel(appInfo).toString()
        }.getOrElse { sbn.packageName }

        return PhoneNotification(
            id = sbn.key,
            packageName = sbn.packageName,
            appName = appLabel,
            title = title.ifEmpty { appLabel },
            body = text,
            timestampMs = sbn.postTime,
            dismissable = sbn.isClearable,
        )
    }

    companion object {
        @Volatile
        private var instance: RustLinkNotificationService? = null

        fun isPermissionGranted(context: Context): Boolean {
            val flat = Settings.Secure.getString(
                context.contentResolver,
                "enabled_notification_listeners",
            ) ?: return false
            val component = ComponentName(context, RustLinkNotificationService::class.java).flattenToString()
            return flat.split(':').any { it.equals(component, ignoreCase = true) }
        }

        fun snapshotActive(): List<PhoneNotification> {
            val svc = instance ?: return emptyList()
            return runCatching {
                svc.activeNotifications.mapNotNull { svc.toPhoneNotification(it) }
            }.getOrDefault(emptyList())
        }

        fun dismissRemote(key: String) {
            val svc = instance ?: return
            runCatching { svc.cancelNotification(key) }
        }

        fun clearAllRemote() {
            val svc = instance ?: return
            runCatching {
                svc.activeNotifications
                    .filter { it.isClearable && it.packageName != svc.packageName }
                    .forEach { svc.cancelNotification(it.key) }
            }
        }
    }
}
