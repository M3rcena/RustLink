package io.rustlink.android.service

import android.content.ComponentName
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.media.MediaMetadata
import android.media.session.MediaController
import android.media.session.MediaSessionManager
import android.media.session.PlaybackState
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Base64
import io.rustlink.android.protocol.MediaState
import java.io.ByteArrayOutputStream

/**
 * Tracks system-wide Android media sessions (phone speaker, wired/BT earbuds,
 * or Bluetooth audio) via `MediaSessionManager` using the notification listener
 * component, streaming live metadata, track artwork, and remote playback controls.
 */
class PhoneMediaController(
    private val context: Context,
    private val onMediaChanged: (MediaState) -> Unit,
) {
    private val mainHandler = Handler(Looper.getMainLooper())
    private val listenerComponent = ComponentName(context, RustLinkNotificationService::class.java)
    private var sessionManager: MediaSessionManager? = null
    private val registeredControllers = mutableListOf<MediaController>()
    private var started = false

    // Cache encoded artwork by track identity so play/pause updates don't re-compress PNGs.
    private var lastArtKey: String? = null
    private var lastArtBase64: String? = null

    private val controllerCallback = object : MediaController.Callback() {
        override fun onPlaybackStateChanged(state: PlaybackState?) {
            emitCurrent()
        }

        override fun onMetadataChanged(metadata: MediaMetadata?) {
            emitCurrent()
        }

        override fun onSessionDestroyed() {
            refreshSessions()
        }
    }

    private val sessionsChangedListener =
        MediaSessionManager.OnActiveSessionsChangedListener { controllers ->
            mainHandler.post { bindControllers(controllers.orEmpty()) }
        }

    fun start() {
        mainHandler.post {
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
            if (started) {
                runCatching {
                    sessionManager?.removeOnActiveSessionsChangedListener(sessionsChangedListener)
                }
                started = false
            }
            unbindControllers()
        }
    }

    fun snapshot(): MediaState {
        val mgr = context.getSystemService(MediaSessionManager::class.java)
        val controllers = runCatching {
            mgr?.getActiveSessions(listenerComponent).orEmpty()
        }.getOrDefault(registeredControllers.toList())
        return extractMediaState(controllers)
    }

    fun handleControl(command: String) {
        mainHandler.post {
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
                }
            }
        }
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

    private fun emitCurrent() {
        onMediaChanged(extractMediaState(registeredControllers.toList()))
    }

    private fun selectPrimaryController(controllers: List<MediaController>): MediaController? {
        if (controllers.isEmpty()) return null
        return controllers.firstOrNull { isPlaying(it.playbackState) }
            ?: controllers.firstOrNull { isPaused(it.playbackState) && hasTrackTitle(it.metadata) }
            ?: controllers.firstOrNull { hasTrackTitle(it.metadata) }
            ?: controllers.firstOrNull()
    }

    private fun extractMediaState(controllers: List<MediaController>): MediaState {
        val primary = selectPrimaryController(controllers) ?: return MediaState(status = "idle")
        val pb = primary.playbackState
        val meta = primary.metadata

        val status = when {
            isPlaying(pb) -> "playing"
            isPaused(pb) -> "paused"
            pb?.state == PlaybackState.STATE_STOPPED || pb?.state == PlaybackState.STATE_NONE -> "stopped"
            else -> "idle"
        }

        val title = (meta?.getString(MediaMetadata.METADATA_KEY_DISPLAY_TITLE)
            ?: meta?.getString(MediaMetadata.METADATA_KEY_TITLE))
            ?.trim().orEmpty()
        val artist = (meta?.getString(MediaMetadata.METADATA_KEY_DISPLAY_SUBTITLE)
            ?: meta?.getString(MediaMetadata.METADATA_KEY_ARTIST)
            ?: meta?.getString(MediaMetadata.METADATA_KEY_ALBUM_ARTIST))
            ?.trim().orEmpty()
        val album = meta?.getString(MediaMetadata.METADATA_KEY_ALBUM)?.trim().orEmpty()
        val duration = meta?.getLong(MediaMetadata.METADATA_KEY_DURATION)?.coerceAtLeast(0L) ?: 0L
        val rawPosition = pb?.position?.coerceAtLeast(0L) ?: 0L
        val extrapolatedPosition = if (pb != null && isPlaying(pb) && pb.lastPositionUpdateTime > 0L) {
            val deltaMs = (SystemClock.elapsedRealtime() - pb.lastPositionUpdateTime).coerceAtLeast(0L)
            val speed = if (pb.playbackSpeed > 0f) pb.playbackSpeed else 1f
            rawPosition + (deltaMs * speed).toLong()
        } else {
            rawPosition
        }
        val position = if (duration > 0L) {
            extrapolatedPosition.coerceIn(0L, duration)
        } else {
            extrapolatedPosition.coerceAtLeast(0L)
        }

        val appName = runCatching {
            val info = context.packageManager.getApplicationInfo(primary.packageName, 0)
            context.packageManager.getApplicationLabel(info).toString().trim()
        }.getOrDefault("")

        if (status != "playing" && status != "paused" && title.isEmpty()) {
            return MediaState(status = "idle")
        }

        val artworkPng = resolveArtworkBase64(primary.packageName, meta, title, artist, album)

        return MediaState(
            status = status,
            title = title,
            artist = artist,
            album = album,
            appName = appName,
            positionMs = position,
            durationMs = duration,
            timestampMs = System.currentTimeMillis(),
            artworkPng = artworkPng,
        )
    }

    private fun resolveArtworkBase64(
        pkg: String,
        meta: MediaMetadata?,
        title: String,
        artist: String,
        album: String,
    ): String? {
        val hasInlineArt = meta != null && (
            meta.getBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART) != null ||
                meta.getBitmap(MediaMetadata.METADATA_KEY_ART) != null ||
                meta.getBitmap(MediaMetadata.METADATA_KEY_DISPLAY_ICON) != null
            )
        val cacheKey = "$pkg|$title|$artist|$album|$hasInlineArt"
        if (cacheKey == lastArtKey) {
            return lastArtBase64
        }

        val trackBitmap = extractTrackBitmap(meta)
        val encoded = if (trackBitmap != null) {
            encodeSquarePngBase64(trackBitmap, ARTWORK_SIZE_PX)
        } else {
            // Fallback to the media app's launcher icon if the player didn't publish album art.
            encodeAppIconFallback(pkg)
        }

        lastArtKey = cacheKey
        lastArtBase64 = encoded
        return encoded
    }

    private fun extractTrackBitmap(meta: MediaMetadata?): Bitmap? {
        if (meta == null) return null
        val direct = meta.getBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART)
            ?: meta.getBitmap(MediaMetadata.METADATA_KEY_ART)
            ?: meta.getBitmap(MediaMetadata.METADATA_KEY_DISPLAY_ICON)
        if (direct != null) return direct

        val uriStr = meta.getString(MediaMetadata.METADATA_KEY_ALBUM_ART_URI)
            ?: meta.getString(MediaMetadata.METADATA_KEY_ART_URI)
            ?: meta.getString(MediaMetadata.METADATA_KEY_DISPLAY_ICON_URI)
            ?: return null

        val uri = runCatching { Uri.parse(uriStr) }.getOrNull() ?: return null
        // Only decode local content:// or file:// URIs to avoid blocking on network I/O.
        if (uri.scheme != "content" && uri.scheme != "file") return null

        return runCatching {
            context.contentResolver.openInputStream(uri)?.use { stream ->
                BitmapFactory.decodeStream(stream)
            }
        }.getOrNull()
    }

    private fun encodeAppIconFallback(pkg: String): String? = runCatching {
        val drawable = context.packageManager.getApplicationIcon(pkg)
        val bmp = Bitmap.createBitmap(ARTWORK_SIZE_PX, ARTWORK_SIZE_PX, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(bmp)
        drawable.setBounds(0, 0, ARTWORK_SIZE_PX, ARTWORK_SIZE_PX)
        drawable.draw(canvas)
        val encoded = bitmapToPngBase64(bmp)
        bmp.recycle()
        encoded
    }.getOrNull()

    private fun encodeSquarePngBase64(source: Bitmap, targetPx: Int): String? = runCatching {
        val side = minOf(source.width, source.height).coerceAtLeast(1)
        val xOff = (source.width - side) / 2
        val yOff = (source.height - side) / 2
        val cropped = Bitmap.createBitmap(source, xOff, yOff, side, side)
        val scaled = Bitmap.createScaledBitmap(cropped, targetPx, targetPx, true)
        if (cropped !== source && cropped !== scaled) {
            cropped.recycle()
        }
        val encoded = bitmapToPngBase64(scaled)
        if (scaled !== source) {
            scaled.recycle()
        }
        encoded
    }.getOrNull()

    private fun bitmapToPngBase64(bmp: Bitmap): String? {
        val baos = ByteArrayOutputStream(8192)
        bmp.compress(Bitmap.CompressFormat.PNG, 100, baos)
        val bytes = baos.toByteArray()
        if (bytes.size > MAX_ARTWORK_RAW_BYTES) return null
        return Base64.encodeToString(bytes, Base64.NO_WRAP)
    }

    private fun isPlaying(pb: PlaybackState?): Boolean =
        pb?.state == PlaybackState.STATE_PLAYING || pb?.state == PlaybackState.STATE_BUFFERING

    private fun isPaused(pb: PlaybackState?): Boolean =
        pb?.state == PlaybackState.STATE_PAUSED

    private fun hasTrackTitle(meta: MediaMetadata?): Boolean {
        val t = meta?.getString(MediaMetadata.METADATA_KEY_DISPLAY_TITLE)
            ?: meta?.getString(MediaMetadata.METADATA_KEY_TITLE)
        return !t.isNullOrBlank()
    }

    companion object {
        private const val ARTWORK_SIZE_PX = 96
        private const val MAX_ARTWORK_RAW_BYTES = 64 * 1024
    }
}
