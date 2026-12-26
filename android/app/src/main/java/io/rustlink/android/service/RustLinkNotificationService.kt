package io.rustlink.android.service

import android.app.Notification
import android.content.ComponentName
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.drawable.BitmapDrawable
import android.graphics.drawable.Drawable
import android.provider.Settings
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import android.util.Base64
import io.rustlink.android.protocol.PhoneNotification
import java.io.ByteArrayOutputStream
import java.util.concurrent.ConcurrentHashMap

/**
 * Mirrors live Android notifications (including app icons and password-locked /
 * hidden-content notifications) to RustLink Desktop and honors remote
 * dismiss/clear commands sent back from Linux.
 */
class RustLinkNotificationService : NotificationListenerService() {

    private val iconCache = ConcurrentHashMap<String, String>()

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
        if (n.category == Notification.CATEGORY_SERVICE && !sbn.isClearable) return null

        val extras = n.extras
        val rawTitle = extras.getCharSequence(Notification.EXTRA_TITLE)?.toString()?.trim().orEmpty()
        val rawText = (extras.getCharSequence(Notification.EXTRA_BIG_TEXT)
            ?: extras.getCharSequence(Notification.EXTRA_TEXT))
            ?.toString()?.trim().orEmpty()
        val subText = extras.getCharSequence(Notification.EXTRA_SUB_TEXT)?.toString()?.trim().orEmpty()
        val ticker = n.tickerText?.toString()?.trim().orEmpty()

        val appLabel = runCatching {
            val appInfo = packageManager.getApplicationInfo(sbn.packageName, 0)
            packageManager.getApplicationLabel(appInfo).toString()
        }.getOrElse { sbn.packageName }

        // Detect password-locked / MIUI App Lock / sensitive hidden notifications.
        // Instead of dropping notifications whose extras are redacted or empty,
        // mirror them with the app icon and a "Content hidden" indicator.
        val isEmptyContent = rawTitle.isEmpty() && rawText.isEmpty()
        val isSecretVisibility = n.visibility == Notification.VISIBILITY_SECRET
        val lowerText = rawText.lowercase()
        val isRedactedPlaceholder = REDACTED_MARKERS.any { lowerText.contains(it) }
        val isMiuiHiddenMessage = n.visibility == Notification.VISIBILITY_PRIVATE &&
            (rawText.isEmpty() || lowerText == "you have a new message" || lowerText == "new notification")

        val isLocked = isEmptyContent || isSecretVisibility || isRedactedPlaceholder || isMiuiHiddenMessage

        // Skip silent empty system notifications (e.g. Android System / System UI placeholders)
        // when they carry no text and aren't user-app notifications.
        if (isEmptyContent && isSystemNoisePackage(sbn.packageName)) {
            return null
        }

        val finalTitle = when {
            isLocked -> rawTitle.ifEmpty { appLabel }
            rawTitle.isNotEmpty() -> rawTitle
            else -> appLabel
        }
        val finalBody = when {
            isLocked -> rawText.ifEmpty { "Content hidden" }
            rawText.isNotEmpty() -> rawText
            subText.isNotEmpty() -> subText
            ticker.isNotEmpty() && ticker != finalTitle -> ticker
            else -> ""
        }

        val iconPng = resolveAppIconBase64(sbn)

        return PhoneNotification(
            id = sbn.key,
            packageName = sbn.packageName,
            appName = appLabel,
            title = finalTitle,
            body = finalBody,
            timestampMs = sbn.postTime,
            dismissable = sbn.isClearable,
            appIconPng = iconPng,
            isLocked = isLocked,
        )
    }

    private fun resolveAppIconBase64(sbn: StatusBarNotification): String? {
        val pkg = sbn.packageName
        iconCache[pkg]?.let { return it }

        val drawable = runCatching {
            packageManager.getApplicationIcon(pkg)
        }.getOrNull() ?: runCatching {
            sbn.notification.smallIcon?.loadDrawable(this)
        }.getOrNull() ?: return null

        val encoded = encodeDrawableToPngBase64(drawable) ?: return null
        if (iconCache.size < MAX_ICON_CACHE_ENTRIES) {
            iconCache[pkg] = encoded
        }
        return encoded
    }

    private fun encodeDrawableToPngBase64(drawable: Drawable): String? = runCatching {
        val bitmap = if (drawable is BitmapDrawable && drawable.bitmap != null) {
            Bitmap.createScaledBitmap(drawable.bitmap, ICON_SIZE_PX, ICON_SIZE_PX, true)
        } else {
            val out = Bitmap.createBitmap(ICON_SIZE_PX, ICON_SIZE_PX, Bitmap.Config.ARGB_8888)
            val canvas = Canvas(out)
            drawable.setBounds(0, 0, ICON_SIZE_PX, ICON_SIZE_PX)
            drawable.draw(canvas)
            out
        }
        val baos = ByteArrayOutputStream(2048)
        bitmap.compress(Bitmap.CompressFormat.PNG, 100, baos)
        val rawBytes = baos.toByteArray()
        if (rawBytes.size > MAX_ICON_RAW_BYTES) return null
        Base64.encodeToString(rawBytes, Base64.NO_WRAP)
    }.getOrNull()

    private fun isSystemNoisePackage(pkg: String): Boolean =
        pkg == "android" || pkg == "com.android.systemui" || pkg == "com.miui.securitycenter"

    companion object {
        private const val ICON_SIZE_PX = 48
        private const val MAX_ICON_RAW_BYTES = 20 * 1024
        private const val MAX_ICON_CACHE_ENTRIES = 80

        private val REDACTED_MARKERS = listOf(
            "content hidden",
            "contents hidden",
            "content is hidden",
            "sensitive notification content hidden",
            "sensitive content hidden",
            "hidden content",
            "unlock to view",
        )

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
