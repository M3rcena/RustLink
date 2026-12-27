package io.rustlink.android.service

import android.content.ComponentName
import android.content.Context
import android.media.MediaMetadata
import android.media.session.MediaController
import android.media.session.MediaSessionManager
import android.media.session.PlaybackState
import android.os.Handler
import android.os.Looper
import io.rustlink.android.protocol.MediaState

/**
 * Tracks system-wide Android media sessions (phone speaker, wired/BT earbuds,
 * or Bluetooth audio) via `MediaSessionManager` using the notification listener
 * component, streaming live metadata and executing remote playback controls.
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
        val position = pb?.position?.coerceAtLeast(0L) ?: 0L

        val appName = runCatching {
            val info = context.packageManager.getApplicationInfo(primary.packageName, 0)
            context.packageManager.getApplicationLabel(info).toString().trim()
        }.getOrDefault("")

        if (status != "playing" && status != "paused" && title.isEmpty()) {
            return MediaState(status = "idle")
        }

        return MediaState(
            status = status,
            title = title,
            artist = artist,
            album = album,
            appName = appName,
            positionMs = position,
            durationMs = duration,
            timestampMs = System.currentTimeMillis(),
        )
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
}
