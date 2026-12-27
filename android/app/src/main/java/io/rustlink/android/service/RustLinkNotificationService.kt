package io.rustlink.android.service

import android.app.KeyguardManager
import android.app.Notification
import android.app.RemoteInput
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.provider.Telephony
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import android.util.Log
import androidx.core.app.NotificationCompat
import io.rustlink.android.protocol.PhoneNotification
import java.util.concurrent.ConcurrentHashMap

/**
 * Mirrors live Android notifications (with real app names, launcher icons, and
 * lock-screen / App Lock privacy redaction) to RustLink Desktop and honors
 * remote dismiss/clear commands sent back from Linux.
 */
class RustLinkNotificationService : NotificationListenerService() {

    private val iconCache = ConcurrentHashMap<String, String>()
    // Tracks the last emitted signature per notification key so silent Android
    // re-posts (FLAG_ONLY_ALERT_ONCE, badge refreshes, progress ticks) never
    // spam duplicate desktop popups on Linux.
    private val lastPostedSignatures = ConcurrentHashMap<String, String>()

    override fun onCreate() {
        super.onCreate()
        instance = this
        RustLinkState.update { it.copy(notificationListenerBound = true) }
    }

    override fun onListenerConnected() {
        super.onListenerConnected()
        instance = this
        RustLinkState.update {
            it.copy(
                notificationAccessGranted = true,
                notificationListenerBound = true,
            )
        }
        RustLinkState.notificationCallbacks?.onListenerReady()
    }

    override fun onListenerDisconnected() {
        if (instance === this) {
            instance = null
            RustLinkState.update { it.copy(notificationListenerBound = false) }
        }
        super.onListenerDisconnected()
    }

    override fun onNotificationPosted(sbn: StatusBarNotification, rankingMap: RankingMap?) {
        instance = this
        val mapped = toPhoneNotification(sbn, rankingMap) ?: return
        val sig = "${mapped.title}\u0000${mapped.body}\u0000${mapped.isLocked}"
        val prev = lastPostedSignatures.put(mapped.id, sig)
        if (prev == sig) {
            return
        }
        if (lastPostedSignatures.size > MAX_POSTED_CACHE_ENTRIES) {
            lastPostedSignatures.clear()
            lastPostedSignatures[mapped.id] = sig
        }
        RustLinkState.notificationCallbacks?.onNotificationPosted(mapped)
    }

    override fun onNotificationPosted(sbn: StatusBarNotification) {
        onNotificationPosted(sbn, runCatching { currentRanking }.getOrNull())
    }

    override fun onNotificationRemoved(sbn: StatusBarNotification) {
        if (sbn.packageName == packageName) return
        lastPostedSignatures.remove(sbn.key)
        RustLinkState.notificationCallbacks?.onNotificationRemoved(sbn.key)
    }

    private fun toPhoneNotification(
        sbn: StatusBarNotification,
        rankingMap: RankingMap?,
    ): PhoneNotification? {
        if (sbn.packageName == packageName) return null
        val n = sbn.notification
        // Only suppress group summaries when individual child notifications in
        // the same group are actually present, so single-notification summaries
        // are never dropped.
        if ((n.flags and Notification.FLAG_GROUP_SUMMARY) != 0 && hasGroupChildren(sbn)) {
            return null
        }
        if ((n.flags and Notification.FLAG_ONGOING_EVENT) != 0 && !sbn.isClearable) return null
        if (n.category == Notification.CATEGORY_SERVICE && !sbn.isClearable) return null
        if ((n.flags and Notification.FLAG_LOCAL_ONLY) != 0) return null
        if (n.category == Notification.CATEGORY_TRANSPORT ||
            n.extras.containsKey(Notification.EXTRA_MEDIA_SESSION)
        ) {
            return null
        }

        val extras = n.extras
        val messagingLast = runCatching {
            NotificationCompat.MessagingStyle.extractMessagingStyleFromNotification(n)
                ?.messages
                ?.lastOrNull()
        }.getOrNull()

        val rawTitle = (extras.getCharSequence(Notification.EXTRA_CONVERSATION_TITLE)
            ?: extras.getCharSequence(Notification.EXTRA_TITLE)
            ?: messagingLast?.person?.name)
            ?.toString()?.trim().orEmpty()

        val inboxLastLine = extras.getCharSequenceArray(Notification.EXTRA_TEXT_LINES)
            ?.lastOrNull()
            ?.toString()
            ?.trim()
            .orEmpty()

        val rawText = (extras.getCharSequence(Notification.EXTRA_BIG_TEXT)
            ?: extras.getCharSequence(Notification.EXTRA_TEXT)
            ?: messagingLast?.text
            ?: inboxLastLine.takeIf { it.isNotEmpty() })
            ?.toString()?.trim().orEmpty()
        val subText = extras.getCharSequence(Notification.EXTRA_SUB_TEXT)?.toString()?.trim().orEmpty()
        val ticker = n.tickerText?.toString()?.trim().orEmpty()

        val appLabel = AppGraphics.resolveAppLabel(this, sbn.packageName, fallbackToSegment = true)

        // Check phone lock state + Android / MIUI notification privacy flags so
        // hidden or lock-screen-redacted notifications NEVER leak content to PC.
        val keyguard = getSystemService(KeyguardManager::class.java)
        val phoneLocked = keyguard?.isKeyguardLocked == true || keyguard?.isDeviceLocked == true
        val hidePrivateOnLockScreen = runCatching {
            Settings.Secure.getInt(contentResolver, "lock_screen_allow_private_notifications", 1) == 0
        }.getOrDefault(false)

        val ranking = Ranking()
        val hasRanking = rankingMap?.getRanking(sbn.key, ranking) == true
        val rankingVis = if (hasRanking) ranking.lockscreenVisibilityOverride else Notification.VISIBILITY_PUBLIC
        val channelVis = if (hasRanking) {
            ranking.channel?.lockscreenVisibility ?: Notification.VISIBILITY_PUBLIC
        } else {
            Notification.VISIBILITY_PUBLIC
        }

        val isSecret = n.visibility == Notification.VISIBILITY_SECRET ||
            rankingVis == Notification.VISIBILITY_SECRET ||
            channelVis == Notification.VISIBILITY_SECRET

        val isPrivate = n.visibility == Notification.VISIBILITY_PRIVATE ||
            rankingVis == Notification.VISIBILITY_PRIVATE ||
            channelVis == Notification.VISIBILITY_PRIVATE ||
            n.publicVersion != null

        val miuiHidden = runCatching {
            extras.getBoolean("miui.hide_content", false) ||
                extras.getBoolean("miui.hideContent", false) ||
                extras.getBoolean("miui.is_private", false)
        }.getOrDefault(false)

        val isEmptyContent = rawTitle.isEmpty() && rawText.isEmpty()
        val lowerText = rawText.lowercase()
        val isRedactedPlaceholder = REDACTED_MARKERS.any { lowerText.contains(it) }

        val isLocked = isSecret ||
            (phoneLocked && (hidePrivateOnLockScreen || isPrivate)) ||
            miuiHidden ||
            isEmptyContent ||
            isRedactedPlaceholder

        // Skip silent empty OS service notifications that have no user content.
        if (isEmptyContent && isSystemNoisePackage(sbn.packageName)) {
            return null
        }

        val finalTitle = if (isLocked) {
            appLabel
        } else {
            rawTitle.ifEmpty { appLabel }
        }
        val finalBody = if (isLocked) {
            "Content hidden"
        } else {
            when {
                rawText.isNotEmpty() -> rawText
                subText.isNotEmpty() -> subText
                ticker.isNotEmpty() && ticker != finalTitle -> ticker
                else -> ""
            }
        }

        val iconPng = resolveAppIconBase64(sbn)
        val canReply = !isLocked && findReplyAction(n) != null
        val canMarkRead = !isLocked && findMarkReadAction(n) != null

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
            canReply = canReply,
            canMarkRead = canMarkRead,
        )
    }

    private fun resolveAppIconBase64(sbn: StatusBarNotification): String? {
        val pkg = sbn.packageName
        iconCache[pkg]?.let { return it }

        val encoded = AppGraphics.encodeAppIconBase64(this, pkg, ICON_SIZE_PX, MAX_ICON_RAW_BYTES)
            ?: run {
                val fallbackDrawable = runCatching {
                    val pkgCtx = createPackageContext(pkg, 0)
                    sbn.notification.smallIcon?.loadDrawable(pkgCtx)
                }.getOrNull() ?: runCatching {
                    sbn.notification.smallIcon?.loadDrawable(this)
                }.getOrNull() ?: return null
                AppGraphics.encodeDrawableToPngBase64(fallbackDrawable, ICON_SIZE_PX, MAX_ICON_RAW_BYTES)
            } ?: return null

        if (iconCache.size < MAX_ICON_CACHE_ENTRIES) {
            iconCache[pkg] = encoded
        }
        return encoded
    }

    private fun hasGroupChildren(sbn: StatusBarNotification): Boolean = runCatching {
        activeNotifications.orEmpty().any { other ->
            other.key != sbn.key &&
                other.groupKey == sbn.groupKey &&
                (other.notification.flags and Notification.FLAG_GROUP_SUMMARY) == 0
        }
    }.getOrDefault(false)

    private fun isSystemNoisePackage(pkg: String): Boolean =
        pkg == "android" || pkg == "com.android.systemui" || pkg == "com.miui.securitycenter"

    companion object {
        private const val TAG = "RustLinkNotif"
        private const val ICON_SIZE_PX = 48
        private const val MAX_ICON_RAW_BYTES = 20 * 1024
        private const val MAX_ICON_CACHE_ENTRIES = 80
        private const val MAX_POSTED_CACHE_ENTRIES = 160

        private val mainHandler = Handler(Looper.getMainLooper())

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

        @Volatile
        private var lastRebindAttemptMs: Long = 0L

        fun isBound(): Boolean = instance != null

        fun isPermissionGranted(context: Context): Boolean {
            val flat = Settings.Secure.getString(
                context.contentResolver,
                "enabled_notification_listeners",
            ) ?: return false
            val component = ComponentName(context, RustLinkNotificationService::class.java).flattenToString()
            return flat.split(':').any { it.equals(component, ignoreCase = true) }
        }

        /**
         * Forces Android's NotificationManagerService to rebind the listener.
         *
         * `requestRebind` alone only wakes snoozed listeners; toggling the
         * component via PackageManager forces `system_server` to immediately
         * rebind after APK reinstalls or after enabling MIUI Background Autostart.
         */
        fun ensureBound(context: Context) {
            if (instance != null) return
            if (!isPermissionGranted(context)) return
            val now = System.currentTimeMillis()
            if (now - lastRebindAttemptMs < 5_000L) return
            lastRebindAttemptMs = now

            val component = ComponentName(context, RustLinkNotificationService::class.java)
            runCatching {
                val pm = context.packageManager
                pm.setComponentEnabledSetting(
                    component,
                    PackageManager.COMPONENT_ENABLED_STATE_DISABLED,
                    PackageManager.DONT_KILL_APP,
                )
                pm.setComponentEnabledSetting(
                    component,
                    PackageManager.COMPONENT_ENABLED_STATE_ENABLED,
                    PackageManager.DONT_KILL_APP,
                )
            }.onFailure { err -> Log.w(TAG, "component toggle rebind failed: ${err.message}") }
            runCatching { requestRebind(component) }
                .onFailure { err -> Log.w(TAG, "requestRebind failed: ${err.message}") }
        }

        fun snapshotActive(): List<PhoneNotification> {
            val svc = instance ?: return emptyList()
            return runCatching {
                val ranking = runCatching { svc.currentRanking }.getOrNull()
                svc.activeNotifications.mapNotNull { svc.toPhoneNotification(it, ranking) }
            }.getOrDefault(emptyList())
        }

        fun dismissRemote(key: String) {
            val svc = instance ?: run {
                Log.w(TAG, "dismissRemote skipped: NotificationListenerService not bound")
                return
            }
            mainHandler.post {
                runCatching {
                    val active = svc.activeNotifications.orEmpty()
                    val matched = active.firstOrNull { it.key == key }
                        ?: active.firstOrNull { it.key.startsWith(key) }
                    if (matched != null) {
                        svc.cancelNotification(matched.key)
                    } else {
                        svc.cancelNotification(key)
                    }
                }.onFailure { err ->
                    Log.w(TAG, "dismissRemote failed for key=$key: ${err.message}")
                }
            }
        }

        fun clearAllRemote() {
            val svc = instance ?: return
            mainHandler.post {
                runCatching {
                    svc.activeNotifications
                        .orEmpty()
                        .filter { it.isClearable && it.packageName != svc.packageName }
                        .forEach { svc.cancelNotification(it.key) }
                }.onFailure { err ->
                    Log.w(TAG, "clearAllRemote failed: ${err.message}")
                }
            }
        }

        fun replyRemote(key: String, text: String) {
            val svc = instance ?: run {
                Log.w(TAG, "replyRemote skipped: NotificationListenerService not bound")
                return
            }
            val replyText = text.trim()
            if (replyText.isEmpty()) return

            mainHandler.post {
                runCatching {
                    val active = svc.activeNotifications.orEmpty()
                    val matched = active.firstOrNull { it.key == key }
                        ?: active.firstOrNull { it.key.startsWith(key) }
                        ?: return@runCatching
                    val action = findReplyAction(matched.notification) ?: return@runCatching
                    val remoteInputs = action.remoteInputs ?: return@runCatching
                    val fillIn = Intent()
                    val bundle = Bundle()
                    for (ri in remoteInputs) {
                        bundle.putCharSequence(ri.resultKey, replyText)
                    }
                    RemoteInput.addResultsToIntent(remoteInputs, fillIn, bundle)
                    action.actionIntent.send(svc, 0, fillIn)
                }.onFailure { err ->
                    Log.w(TAG, "replyRemote failed for key=$key: ${err.message}")
                }
            }
        }

        fun markReadRemote(key: String) {
            val svc = instance ?: return
            mainHandler.post {
                runCatching {
                    val active = svc.activeNotifications.orEmpty()
                    val matched = active.firstOrNull { it.key == key }
                        ?: active.firstOrNull { it.key.startsWith(key) }
                        ?: return@runCatching
                    val action = findMarkReadAction(matched.notification)
                    if (action != null) {
                        action.actionIntent.send()
                    } else if (matched.isClearable) {
                        svc.cancelNotification(matched.key)
                    }
                }.onFailure { err ->
                    Log.w(TAG, "markReadRemote failed for key=$key: ${err.message}")
                }
            }
        }

        fun markSmsNotificationRead(address: String, contactName: String) {
            val svc = instance ?: return
            val matched = findActiveSmsNotification(svc, address, contactName) ?: return
            mainHandler.post {
                runCatching {
                    val action = findMarkReadAction(matched.notification)
                    if (action != null) {
                        action.actionIntent.send()
                    } else if (matched.isClearable) {
                        svc.cancelNotification(matched.key)
                    }
                }.onFailure { err ->
                    Log.w(TAG, "markSmsNotificationRead failed: ${err.message}")
                }
            }
        }

        /**
         * Attempts a headless native reply through the phone's Default SMS App
         * (e.g. Google Messages) if an active notification with `RemoteInput`
         * exists for this conversation. This keeps replies inside Google Messages'
         * own database (`bugle_db`) and supports RCS without waking the screen.
         */
        fun replySmsNotificationIfAvailable(
            address: String,
            contactName: String,
            text: String,
        ): Boolean {
            val svc = instance ?: return false
            val replyText = text.trim()
            if (replyText.isEmpty()) return false
            val matched = findActiveSmsNotification(svc, address, contactName) ?: return false
            val action = findReplyAction(matched.notification) ?: return false
            val remoteInputs = action.remoteInputs ?: return false

            return runCatching {
                val fillIn = Intent()
                val bundle = Bundle()
                for (ri in remoteInputs) {
                    bundle.putCharSequence(ri.resultKey, replyText)
                }
                RemoteInput.addResultsToIntent(remoteInputs, fillIn, bundle)
                action.actionIntent.send(svc, 0, fillIn)
                true
            }.onFailure { err ->
                Log.w(TAG, "replySmsNotificationIfAvailable failed: ${err.message}")
            }.getOrDefault(false)
        }

        private fun findActiveSmsNotification(
            svc: RustLinkNotificationService,
            address: String,
            contactName: String,
        ): StatusBarNotification? {
            val digits = address.filter { it.isDigit() }
            val tail = if (digits.length >= 7) digits.takeLast(7) else digits
            val nameLower = contactName.trim().lowercase()
            val defaultSmsPkg = runCatching { Telephony.Sms.getDefaultSmsPackage(svc) }.getOrNull()

            return runCatching {
                svc.activeNotifications.orEmpty().firstOrNull { sbn ->
                    val pkg = sbn.packageName
                    val isSmsApp = pkg == defaultSmsPkg ||
                        pkg.contains("messaging", ignoreCase = true) ||
                        pkg.contains("mms", ignoreCase = true) ||
                        pkg.contains("sms", ignoreCase = true)
                    if (!isSmsApp) return@firstOrNull false

                    val extras = sbn.notification.extras
                    val title = (extras.getCharSequence(Notification.EXTRA_CONVERSATION_TITLE)
                        ?: extras.getCharSequence(Notification.EXTRA_TITLE))
                        ?.toString().orEmpty()
                    val titleDigits = title.filter { it.isDigit() }
                    val matchesName = nameLower.isNotEmpty() && title.lowercase().contains(nameLower)
                    val matchesPhone = tail.isNotEmpty() && titleDigits.endsWith(tail)
                    matchesName || matchesPhone
                }
            }.getOrNull()
        }

        private fun findReplyAction(n: Notification): Notification.Action? =
            n.actions.orEmpty().firstOrNull { action ->
                action.actionIntent != null && !action.remoteInputs.isNullOrEmpty()
            }

        private fun findMarkReadAction(n: Notification): Notification.Action? =
            n.actions.orEmpty().firstOrNull { action ->
                if (action.actionIntent == null || !action.remoteInputs.isNullOrEmpty()) {
                    return@firstOrNull false
                }
                if (action.semanticAction == Notification.Action.SEMANTIC_ACTION_MARK_AS_READ) {
                    return@firstOrNull true
                }
                val title = action.title?.toString()?.trim()?.lowercase().orEmpty()
                title == "mark as read" ||
                    title == "mark read" ||
                    title == "read" ||
                    title.contains("αναγνωσμ")
            }
    }
}
