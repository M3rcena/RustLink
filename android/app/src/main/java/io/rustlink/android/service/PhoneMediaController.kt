package io.rustlink.android.service

import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioManager
import android.media.MediaMetadata
import android.media.session.MediaController
import android.media.session.MediaSession
import android.media.session.MediaSessionManager
import android.media.session.PlaybackState
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import androidx.core.content.ContextCompat
import androidx.core.content.res.ResourcesCompat
import io.rustlink.android.protocol.MediaCustomAction
import io.rustlink.android.protocol.MediaQueueItem
import io.rustlink.android.protocol.MediaSessionSummary
import io.rustlink.android.protocol.MediaState
import io.rustlink.android.protocol.MediaVolumeState
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.longOrNull
import kotlin.math.roundToInt

/**
 * Tracks system-wide Android media sessions (phone speaker, wired/BT earbuds,
 * or Bluetooth audio) via `MediaSessionManager` and `AudioManager`, streaming
 * live metadata, 192x192 track artwork, playback speed, multi-session state,
 * custom app actions, upcoming queue, phone media volume, active audio output
 * device, and full remote transport/volume controls.
 */
class PhoneMediaController(
    private val context: Context,
    private val onMediaChanged: (MediaState) -> Unit,
) {
    private val mainHandler = Handler(Looper.getMainLooper())
    private val listenerComponent = ComponentName(context, RustLinkNotificationService::class.java)
    private val audioManager: AudioManager? = context.getSystemService(AudioManager::class.java)
    private var sessionManager: MediaSessionManager? = null
    private val registeredControllers = mutableListOf<MediaController>()
    private var started = false
    private var audioObserversRegistered = false

    // User-selected session ID (null = auto-select playing/most relevant session).
    private var selectedSessionId: String? = null

    // Cache encoded artwork by track identity so play/pause updates don't re-compress
    // OR re-transmit the ~100 KiB PNG over Bluetooth RFCOMM on every state tick.
    private var lastArtKey: String? = null
    private var lastArtBase64: String? = null
    private var lastTransmittedArtKey: String? = null

    private val debouncedEmit = Runnable { emitCurrent(forceArtwork = false) }

    // Track last valid position per song so transient PlaybackState.PLAYBACK_POSITION_UNKNOWN
    // (-1) or STATE_BUFFERING glitches never snap Linux progress/lyrics back to 0:00.
    private var lastPosTrackKey: String? = null
    private var lastPosMs: Long = 0L
    private var lastPosAtElapsedMs: Long = 0L
    private var lastPosPlaying: Boolean = false
    private var lastPosSpeed: Float = 1f

    // Small cache of custom-action icons keyed by "pkg:resId".
    private val actionIconCache = LinkedHashMap<String, String?>()

    private val controllerCallback = object : MediaController.Callback() {
        override fun onPlaybackStateChanged(state: PlaybackState?) {
            scheduleEmit()
        }

        override fun onMetadataChanged(metadata: MediaMetadata?) {
            scheduleEmit()
        }

        override fun onQueueChanged(queue: MutableList<MediaSession.QueueItem>?) {
            scheduleEmit()
        }

        override fun onSessionDestroyed() {
            refreshSessions()
        }
    }

    private val sessionsChangedListener =
        MediaSessionManager.OnActiveSessionsChangedListener { controllers ->
            mainHandler.post { bindControllers(controllers.orEmpty()) }
        }

    private val audioDeviceCallback = object : AudioDeviceCallback() {
        override fun onAudioDevicesAdded(addedDevices: Array<out AudioDeviceInfo>?) {
            scheduleEmit()
        }

        override fun onAudioDevicesRemoved(removedDevices: Array<out AudioDeviceInfo>?) {
            scheduleEmit()
        }
    }

    private val volumeReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            val streamType = intent.getIntExtra(EXTRA_VOLUME_STREAM_TYPE, AudioManager.STREAM_MUSIC)
            if (streamType == AudioManager.STREAM_MUSIC) {
                scheduleEmit()
            }
        }
    }

    fun start() {
        mainHandler.post {
            registerAudioObservers()
            if (started) {
                refreshSessions()
                return@post
            }
            val mgr = context.getSystemService(MediaSessionManager::class.java) ?: return@post
            sessionManager = mgr
            runCatching {
                mgr.addOnActiveSessionsChangedListener(
                    sessionsChangedListener,
                    listenerComponent,
                    mainHandler,
                )
                started = true
                bindControllers(mgr.getActiveSessions(listenerComponent).orEmpty())
            }
        }
    }

    fun stop() {
        mainHandler.post {
            mainHandler.removeCallbacks(debouncedEmit)
            unregisterAudioObservers()
            if (started) {
                runCatching {
                    sessionManager?.removeOnActiveSessionsChangedListener(sessionsChangedListener)
                }
                started = false
            }
            unbindControllers()
        }
    }

    /** Forces the next emitted media state to include full artwork (e.g. on reconnect). */
    fun resetArtworkSync() {
        mainHandler.post {
            lastTransmittedArtKey = null
        }
    }

    fun snapshot(): MediaState {
        val mgr = context.getSystemService(MediaSessionManager::class.java)
        val controllers = runCatching {
            mgr?.getActiveSessions(listenerComponent).orEmpty()
        }.getOrDefault(registeredControllers.toList())
        return extractMediaState(controllers, forceArtwork = true)
    }

    fun handleControl(body: JsonObject) {
        mainHandler.post {
            val command = body["command"]?.jsonPrimitive?.content ?: return@post

            when (command) {
                "set_volume" -> {
                    val level = body["level"]?.jsonPrimitive?.intOrNull ?: return@post
                    val am = audioManager ?: return@post
                    val max = am.getStreamMaxVolume(AudioManager.STREAM_MUSIC)
                    runCatching {
                        am.setStreamVolume(AudioManager.STREAM_MUSIC, level.coerceIn(0, max), 0)
                    }
                    emitCurrent()
                    return@post
                }

                "toggle_mute" -> {
                    val am = audioManager ?: return@post
                    runCatching {
                        am.adjustStreamVolume(
                            AudioManager.STREAM_MUSIC,
                            AudioManager.ADJUST_TOGGLE_MUTE,
                            0,
                        )
                    }
                    emitCurrent()
                    return@post
                }

                "select_session" -> {
                    val requested = body["session_id"]?.jsonPrimitive?.content?.trim()
                    selectedSessionId = requested?.takeIf { it.isNotEmpty() }
                    emitCurrent()
                    return@post
                }
            }

            val mgr = sessionManager ?: context.getSystemService(MediaSessionManager::class.java)
            val controllers = runCatching {
                mgr?.getActiveSessions(listenerComponent).orEmpty()
            }.getOrDefault(registeredControllers.toList())

            val target = selectPrimaryController(controllers) ?: return@post
            val tc = target.transportControls
            runCatching {
                when (command) {
                    "play" -> tc.play()
                    "pause" -> tc.pause()
                    "next" -> tc.skipToNext()
                    "previous" -> tc.skipToPrevious()
                    "seek_to" -> {
                        val pos = body["position_ms"]?.jsonPrimitive?.longOrNull ?: return@post
                        tc.seekTo(pos.coerceAtLeast(0L))
                    }

                    "seek_by" -> {
                        val delta = body["delta_ms"]?.jsonPrimitive?.longOrNull ?: return@post
                        val duration = target.metadata
                            ?.getLong(MediaMetadata.METADATA_KEY_DURATION)
                            ?.coerceAtLeast(0L)
                            ?: 0L
                        val livePos = computeLivePosition(target.playbackState, duration)
                        val nextPos = (livePos + delta).let { raw ->
                            if (duration > 0L) raw.coerceIn(0L, duration) else raw.coerceAtLeast(0L)
                        }
                        tc.seekTo(nextPos)
                    }

                    "set_speed" -> {
                        val speedX100 = body["speed_x100"]?.jsonPrimitive?.intOrNull ?: return@post
                        val speed = (speedX100 / 100f).coerceIn(0.25f, 4.0f)
                        tc.setPlaybackSpeed(speed)
                    }

                    "custom_action" -> {
                        val actionId = body["action_id"]?.jsonPrimitive?.content ?: return@post
                        if (actionId.isNotBlank()) {
                            tc.sendCustomAction(actionId, null)
                        }
                    }

                    "skip_to_queue_item" -> {
                        val queueId = body["queue_id"]?.jsonPrimitive?.longOrNull ?: return@post
                        tc.skipToQueueItem(queueId)
                    }
                }
            }
        }
    }

    private fun registerAudioObservers() {
        if (audioObserversRegistered) return
        runCatching {
            audioManager?.registerAudioDeviceCallback(audioDeviceCallback, mainHandler)
            val filter = IntentFilter().apply {
                addAction(ACTION_VOLUME_CHANGED)
                addAction(ACTION_STREAM_MUTE_CHANGED)
            }
            ContextCompat.registerReceiver(
                context,
                volumeReceiver,
                filter,
                ContextCompat.RECEIVER_EXPORTED,
            )
            audioObserversRegistered = true
        }
    }

    private fun unregisterAudioObservers() {
        if (!audioObserversRegistered) return
        runCatching { audioManager?.unregisterAudioDeviceCallback(audioDeviceCallback) }
        runCatching { context.unregisterReceiver(volumeReceiver) }
        audioObserversRegistered = false
    }

    private fun refreshSessions() {
        val mgr = sessionManager ?: return
        runCatching {
            bindControllers(mgr.getActiveSessions(listenerComponent).orEmpty())
        }
    }

    private fun bindControllers(controllers: List<MediaController>) {
        unbindControllers()
        for (c in controllers) {
            runCatching {
                c.registerCallback(controllerCallback, mainHandler)
                registeredControllers.add(c)
            }
        }
        emitCurrent()
    }

    private fun unbindControllers() {
        for (c in registeredControllers) {
            runCatching { c.unregisterCallback(controllerCallback) }
        }
        registeredControllers.clear()
    }

    private fun scheduleEmit() {
        mainHandler.removeCallbacks(debouncedEmit)
        mainHandler.postDelayed(debouncedEmit, EMIT_DEBOUNCE_MS)
    }

    private fun emitCurrent(forceArtwork: Boolean = false) {
        mainHandler.removeCallbacks(debouncedEmit)
        onMediaChanged(extractMediaState(registeredControllers.toList(), forceArtwork = forceArtwork))
    }

    private fun sessionIdFor(controller: MediaController): String {
        val tag = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            controller.tag.orEmpty().trim()
        } else {
            ""
        }
        return if (tag.isNotEmpty() && tag != controller.packageName) {
            "${controller.packageName}:$tag"
        } else {
            controller.packageName
        }
    }

    private fun selectPrimaryController(controllers: List<MediaController>): MediaController? {
        if (controllers.isEmpty()) {
            selectedSessionId = null
            return null
        }
        val preferred = selectedSessionId
        if (preferred != null) {
            val match = controllers.firstOrNull { sessionIdFor(it) == preferred }
            if (match != null) return match
            selectedSessionId = null
        }
        return controllers.firstOrNull { isPlaying(it.playbackState) }
            ?: controllers.firstOrNull { isPaused(it.playbackState) && hasTrackTitle(it.metadata) }
            ?: controllers.firstOrNull { hasTrackTitle(it.metadata) }
            ?: controllers.firstOrNull()
    }

    private fun extractMediaState(
        controllers: List<MediaController>,
        forceArtwork: Boolean,
    ): MediaState {
        val volume = readVolumeState()
        val outputDevice = resolveOutputDeviceName()
        val primary = selectPrimaryController(controllers)
        val sessions = buildSessionSummaries(controllers, primary)

        if (primary == null) {
            lastTransmittedArtKey = null
            return MediaState(
                status = "idle",
                outputDevice = outputDevice,
                volume = volume,
                sessions = sessions,
                timestampMs = System.currentTimeMillis(),
            )
        }

        val pb = primary.playbackState
        val meta = primary.metadata
        val status = statusString(pb)

        val title = extractTitle(meta)
        val artist = extractArtist(meta)
        val album = meta?.getString(MediaMetadata.METADATA_KEY_ALBUM)?.trim().orEmpty()
        val duration = meta?.getLong(MediaMetadata.METADATA_KEY_DURATION)?.coerceAtLeast(0L) ?: 0L
        val trackKey = "${primary.packageName}|$title|$artist"
        val position = computeLivePosition(pb, duration, trackKey)
        val appName = AppGraphics.resolveAppLabel(context, primary.packageName)

        if (status != "playing" && status != "paused" && title.isEmpty()) {
            lastTransmittedArtKey = null
            return MediaState(
                status = "idle",
                outputDevice = outputDevice,
                volume = volume,
                sessions = sessions,
                timestampMs = System.currentTimeMillis(),
            )
        }

        val actionsMask = pb?.actions ?: 0L
        val rawSpeed = pb?.playbackSpeed ?: 1f
        val speedX100 = if (rawSpeed > 0f) {
            (rawSpeed * 100f).roundToInt().coerceIn(25, 400)
        } else {
            100
        }

        val customActions = extractCustomActions(primary.packageName, pb)
        val queue = extractQueue(primary)
        val trackId = extractSpotifyTrackId(primary, meta, title)
        val artworkPng = resolveArtworkBase64(
            pkg = primary.packageName,
            meta = meta,
            title = title,
            artist = artist,
            album = album,
            forceArtwork = forceArtwork,
        )

        return MediaState(
            sessionId = sessionIdFor(primary),
            status = status,
            title = title,
            artist = artist,
            album = album,
            appName = appName,
            trackId = trackId,
            positionMs = position,
            durationMs = duration,
            playbackSpeedX100 = speedX100,
            canSeek = (actionsMask and PlaybackState.ACTION_SEEK_TO) != 0L,
            canSkipNext = (actionsMask and PlaybackState.ACTION_SKIP_TO_NEXT) != 0L,
            canSkipPrev = (actionsMask and PlaybackState.ACTION_SKIP_TO_PREVIOUS) != 0L,
            outputDevice = outputDevice,
            volume = volume,
            sessions = sessions,
            customActions = customActions,
            queue = queue,
            timestampMs = System.currentTimeMillis(),
            artworkPng = artworkPng,
        )
    }

    private fun buildSessionSummaries(
        controllers: List<MediaController>,
        primary: MediaController?,
    ): List<MediaSessionSummary> {
        val primaryId = primary?.let { sessionIdFor(it) }
        return controllers.take(MAX_SESSIONS).map { controller ->
            val id = sessionIdFor(controller)
            MediaSessionSummary(
                sessionId = id,
                appName = AppGraphics.resolveAppLabel(context, controller.packageName, fallbackToSegment = true),
                status = statusString(controller.playbackState),
                title = extractTitle(controller.metadata),
                artist = extractArtist(controller.metadata),
                active = id == primaryId,
            )
        }
    }

    private fun extractCustomActions(pkg: String, pb: PlaybackState?): List<MediaCustomAction> {
        val raw = pb?.customActions ?: return emptyList()
        return raw.take(MAX_CUSTOM_ACTIONS).mapNotNull { action ->
            val id = action.action?.trim().orEmpty()
            if (id.isEmpty()) return@mapNotNull null
            val label = action.name?.toString()?.trim().orEmpty().ifEmpty { id }
            val iconPng = if (action.icon != 0) {
                resolveCustomActionIcon(pkg, action.icon)
            } else {
                null
            }
            MediaCustomAction(
                actionId = id,
                label = label,
                iconPng = iconPng,
            )
        }
    }

    private fun resolveCustomActionIcon(pkg: String, iconResId: Int): String? {
        val key = "$pkg:$iconResId"
        if (actionIconCache.containsKey(key)) {
            return actionIconCache[key]
        }
        val encoded = runCatching {
            val res = context.packageManager.getResourcesForApplication(pkg)
            val drawable = ResourcesCompat.getDrawable(res, iconResId, null) ?: return@runCatching null
            AppGraphics.encodeDrawableToPngBase64(drawable, ACTION_ICON_SIZE_PX, MAX_ACTION_ICON_RAW_BYTES)
        }.getOrNull()

        if (actionIconCache.size >= MAX_ACTION_ICON_CACHE) {
            val oldest = actionIconCache.keys.firstOrNull()
            if (oldest != null) actionIconCache.remove(oldest)
        }
        actionIconCache[key] = encoded
        return encoded
    }

    private fun extractQueue(controller: MediaController): List<MediaQueueItem> {
        val items = runCatching { controller.queue }.getOrNull() ?: return emptyList()
        return items.asSequence()
            .mapNotNull { item ->
                val title = item.description.title?.toString()?.trim().orEmpty()
                val artist = item.description.subtitle?.toString()?.trim().orEmpty()
                if (title.isEmpty() && artist.isEmpty()) {
                    null
                } else {
                    MediaQueueItem(
                        queueId = item.queueId,
                        title = title,
                        artist = artist,
                    )
                }
            }
            .take(MAX_QUEUE_ITEMS)
            .toList()
    }

    private fun readVolumeState(): MediaVolumeState? {
        val am = audioManager ?: return null
        return runCatching {
            val level = am.getStreamVolume(AudioManager.STREAM_MUSIC).coerceAtLeast(0)
            val max = am.getStreamMaxVolume(AudioManager.STREAM_MUSIC).coerceAtLeast(0)
            val muted = am.isStreamMute(AudioManager.STREAM_MUSIC) || level == 0
            MediaVolumeState(level = level, max = max, muted = muted)
        }.getOrNull()
    }

    private fun resolveOutputDeviceName(): String {
        val am = audioManager ?: return "Phone Speaker"
        val outputs = runCatching { am.getDevices(AudioManager.GET_DEVICES_OUTPUTS) }.getOrNull()
            ?: return "Phone Speaker"

        val btDevice = outputs.firstOrNull { dev ->
            dev.type == AudioDeviceInfo.TYPE_BLUETOOTH_A2DP ||
                (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
                    (dev.type == AudioDeviceInfo.TYPE_BLE_HEADSET ||
                        dev.type == AudioDeviceInfo.TYPE_BLE_SPEAKER))
        }
        if (btDevice != null) {
            val name = btDevice.productName?.toString()?.trim().orEmpty()
            return if (name.isNotEmpty()) "Bluetooth · $name" else "Bluetooth Audio"
        }

        val wiredOrUsb = outputs.firstOrNull { dev ->
            dev.type == AudioDeviceInfo.TYPE_WIRED_HEADSET ||
                dev.type == AudioDeviceInfo.TYPE_WIRED_HEADPHONES ||
                dev.type == AudioDeviceInfo.TYPE_USB_HEADSET ||
                dev.type == AudioDeviceInfo.TYPE_USB_DEVICE
        }
        if (wiredOrUsb != null) {
            return when (wiredOrUsb.type) {
                AudioDeviceInfo.TYPE_USB_HEADSET, AudioDeviceInfo.TYPE_USB_DEVICE -> {
                    val name = wiredOrUsb.productName?.toString()?.trim().orEmpty()
                    if (name.isNotEmpty()) "USB · $name" else "USB Audio"
                }
                else -> "Wired Headphones"
            }
        }

        if (outputs.any { it.type == AudioDeviceInfo.TYPE_HDMI }) {
            return "HDMI Audio"
        }
        return "Phone Speaker"
    }

    private fun computeLivePosition(
        pb: PlaybackState?,
        duration: Long,
        trackKey: String? = null,
    ): Long {
        val nowElapsed = SystemClock.elapsedRealtime()
        val raw = pb?.position ?: PlaybackState.PLAYBACK_POSITION_UNKNOWN
        val sameTrack = trackKey != null && trackKey == lastPosTrackKey

        // If Android reports PLAYBACK_POSITION_UNKNOWN (-1) or a transient 0 during
        // buffering on an already-playing track, extrapolate from our last valid anchor
        // instead of snapping progress and synced lyrics back to 0:00.
        val unknownOrGlitch = raw < 0L ||
            (sameTrack &&
                pb?.state == PlaybackState.STATE_BUFFERING &&
                raw == 0L &&
                lastPosMs > 3_000L)

        if (unknownOrGlitch && sameTrack) {
            val est = if (lastPosPlaying && lastPosAtElapsedMs > 0L) {
                val dt = (nowElapsed - lastPosAtElapsedMs).coerceAtLeast(0L)
                lastPosMs + (dt * lastPosSpeed).toLong()
            } else {
                lastPosMs
            }
            return if (duration > 0L) est.coerceIn(0L, duration) else est.coerceAtLeast(0L)
        }

        val rawPosition = raw.coerceAtLeast(0L)
        val extrapolated = if (pb != null && isPlaying(pb) && pb.lastPositionUpdateTime > 0L) {
            val deltaMs = (nowElapsed - pb.lastPositionUpdateTime).coerceAtLeast(0L)
            val speed = if (pb.playbackSpeed > 0f) pb.playbackSpeed else 1f
            rawPosition + (deltaMs * speed).toLong()
        } else {
            rawPosition
        }
        val clamped = if (duration > 0L) {
            extrapolated.coerceIn(0L, duration)
        } else {
            extrapolated.coerceAtLeast(0L)
        }

        if (trackKey != null && raw >= 0L) {
            lastPosTrackKey = trackKey
            lastPosMs = clamped
            lastPosAtElapsedMs = nowElapsed
            lastPosPlaying = isPlaying(pb)
            lastPosSpeed = if ((pb?.playbackSpeed ?: 0f) > 0f) pb!!.playbackSpeed else 1f
        }
        return clamped
    }

    private fun resolveArtworkBase64(
        pkg: String,
        meta: MediaMetadata?,
        title: String,
        artist: String,
        album: String,
        forceArtwork: Boolean,
    ): String? {
        val hasInlineArt = meta != null && (
            meta.getBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART) != null ||
                meta.getBitmap(MediaMetadata.METADATA_KEY_ART) != null ||
                meta.getBitmap(MediaMetadata.METADATA_KEY_DISPLAY_ICON) != null
            )
        val cacheKey = "$pkg|$title|$artist|$album|$hasInlineArt"
        if (!forceArtwork && cacheKey == lastTransmittedArtKey) {
            // Same track artwork was already transmitted; omit it so play/pause/seek/volume
            // packets stay ~400 bytes over Bluetooth RFCOMM instead of ~120 KiB.
            return null
        }

        val encoded = if (cacheKey == lastArtKey) {
            lastArtBase64
        } else {
            val trackBitmap = extractTrackBitmap(meta)
            val fresh = if (trackBitmap != null) {
                // Encode photographic track artwork as high-res JPEG (up to 512x512,
                // never upscaling) for crisp HD covers in ~25-45 KiB over Bluetooth.
                AppGraphics.encodeSquareBitmapToJpegBase64(
                    trackBitmap,
                    ARTWORK_MAX_PX,
                    ARTWORK_JPEG_QUALITY,
                    MAX_ARTWORK_RAW_BYTES,
                ) ?: AppGraphics.encodeSquareBitmapToJpegBase64(
                    trackBitmap,
                    FALLBACK_ARTWORK_MAX_PX,
                    ARTWORK_FALLBACK_JPEG_QUALITY,
                    MAX_ARTWORK_RAW_BYTES,
                )
            } else {
                // Fallback to the media app's transparent launcher icon (PNG).
                AppGraphics.encodeAppIconBase64(
                    context,
                    pkg,
                    APP_ICON_FALLBACK_PX,
                    MAX_ARTWORK_RAW_BYTES,
                )
            }
            lastArtKey = cacheKey
            lastArtBase64 = fresh
            fresh
        }

        lastTransmittedArtKey = cacheKey
        return encoded
    }

    private fun extractTrackBitmap(meta: MediaMetadata?): Bitmap? {
        if (meta == null) return null
        val direct = meta.getBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART)
            ?: meta.getBitmap(MediaMetadata.METADATA_KEY_ART)
            ?: meta.getBitmap(MediaMetadata.METADATA_KEY_DISPLAY_ICON)

        val uriStr = meta.getString(MediaMetadata.METADATA_KEY_ALBUM_ART_URI)
            ?: meta.getString(MediaMetadata.METADATA_KEY_ART_URI)
            ?: meta.getString(MediaMetadata.METADATA_KEY_DISPLAY_ICON_URI)

        val fromUri = uriStr?.let { str ->
            val uri = runCatching { Uri.parse(str) }.getOrNull()
            if (uri != null && (uri.scheme == "content" || uri.scheme == "file")) {
                runCatching {
                    context.contentResolver.openInputStream(uri)?.use { stream ->
                        BitmapFactory.decodeStream(stream)
                    }
                }.getOrNull()
            } else {
                null
            }
        }

        return when {
            direct != null && fromUri != null -> if (fromUri.width > direct.width) fromUri else direct
            else -> direct ?: fromUri
        }
    }

    private fun statusString(pb: PlaybackState?): String = when {
        isPlaying(pb) -> "playing"
        isPaused(pb) -> "paused"
        pb?.state == PlaybackState.STATE_STOPPED || pb?.state == PlaybackState.STATE_NONE -> "stopped"
        else -> "idle"
    }

    private fun extractTitle(meta: MediaMetadata?): String =
        (meta?.getString(MediaMetadata.METADATA_KEY_DISPLAY_TITLE)
            ?: meta?.getString(MediaMetadata.METADATA_KEY_TITLE))
            ?.trim().orEmpty()

    private fun extractArtist(meta: MediaMetadata?): String =
        (meta?.getString(MediaMetadata.METADATA_KEY_DISPLAY_SUBTITLE)
            ?: meta?.getString(MediaMetadata.METADATA_KEY_ARTIST)
            ?: meta?.getString(MediaMetadata.METADATA_KEY_ALBUM_ARTIST))
            ?.trim().orEmpty()

    private fun extractSpotifyTrackId(
        controller: MediaController,
        meta: MediaMetadata?,
        title: String,
    ): String {
        val isSpotify = controller.packageName.contains("spotify", ignoreCase = true)
        val candidates = ArrayList<String>(6)
        if (meta != null) {
            meta.getString(MediaMetadata.METADATA_KEY_MEDIA_ID)?.let { candidates.add(it) }
            meta.getString(MediaMetadata.METADATA_KEY_MEDIA_URI)?.let { candidates.add(it) }
            runCatching { meta.description?.mediaId }?.getOrNull()?.let { candidates.add(it) }
            runCatching { meta.description?.mediaUri?.toString() }?.getOrNull()?.let { candidates.add(it) }
        }
        // Spotify sometimes places the active track's mediaId on queue[0].
        if (isSpotify) {
            runCatching { controller.queue }.getOrNull()?.firstOrNull()?.let { q0 ->
                val qTitle = q0.description.title?.toString()?.trim().orEmpty()
                if (title.isEmpty() || qTitle.equals(title, ignoreCase = true)) {
                    q0.description.mediaId?.let { candidates.add(it) }
                    q0.description.mediaUri?.toString()?.let { candidates.add(it) }
                }
            }
        }

        for (raw in candidates) {
            val trimmed = raw.trim()
            if (trimmed.isEmpty()) continue
            SPOTIFY_URI_REGEX.find(trimmed)?.let { return it.groupValues[1] }
            if (isSpotify && BARE_SPOTIFY_ID_REGEX.matches(trimmed)) {
                return trimmed
            }
        }
        return ""
    }

    private fun isPlaying(pb: PlaybackState?): Boolean =
        pb?.state == PlaybackState.STATE_PLAYING || pb?.state == PlaybackState.STATE_BUFFERING

    private fun isPaused(pb: PlaybackState?): Boolean =
        pb?.state == PlaybackState.STATE_PAUSED

    private fun hasTrackTitle(meta: MediaMetadata?): Boolean = extractTitle(meta).isNotEmpty()

    companion object {
        private const val EMIT_DEBOUNCE_MS = 80L
        private const val ARTWORK_MAX_PX = 512
        private const val ARTWORK_JPEG_QUALITY = 88
        private const val FALLBACK_ARTWORK_MAX_PX = 320
        private const val ARTWORK_FALLBACK_JPEG_QUALITY = 82
        private const val APP_ICON_FALLBACK_PX = 128
        private const val MAX_ARTWORK_RAW_BYTES = 128 * 1024

        private const val ACTION_ICON_SIZE_PX = 32
        private const val MAX_ACTION_ICON_RAW_BYTES = 12 * 1024
        private const val MAX_ACTION_ICON_CACHE = 64

        private const val MAX_SESSIONS = 10
        private const val MAX_CUSTOM_ACTIONS = 8
        private const val MAX_QUEUE_ITEMS = 25

        private const val ACTION_VOLUME_CHANGED = "android.media.VOLUME_CHANGED_ACTION"
        private const val ACTION_STREAM_MUTE_CHANGED = "android.media.STREAM_MUTE_CHANGED_ACTION"
        private const val EXTRA_VOLUME_STREAM_TYPE = "android.media.EXTRA_VOLUME_STREAM_TYPE"
        private val SPOTIFY_URI_REGEX =
            Regex("(?:spotify:track:|open\\.spotify\\.com/track/)([A-Za-z0-9]{22})")
        private val BARE_SPOTIFY_ID_REGEX = Regex("^[A-Za-z0-9]{22}$")
    }
}
