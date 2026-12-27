package io.rustlink.android.service

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.drawable.Drawable
import android.util.Base64
import java.io.ByteArrayOutputStream

/**
 * Shared app-metadata and PNG icon/artwork encoding helpers used by both
 * [RustLinkNotificationService] and [PhoneMediaController].
 */
object AppGraphics {

    fun resolveAppLabel(context: Context, pkg: String, fallbackToSegment: Boolean = false): String {
        val label = runCatching {
            val info = context.packageManager.getApplicationInfo(pkg, 0)
            context.packageManager.getApplicationLabel(info).toString().trim()
        }.getOrNull()
        if (!label.isNullOrEmpty()) return label
        if (!fallbackToSegment) return ""
        val seg = pkg.substringAfterLast('.').ifBlank { pkg }
        return seg.replaceFirstChar { it.uppercaseChar() }
    }

    fun encodeAppIconBase64(
        context: Context,
        pkg: String,
        sizePx: Int,
        maxRawBytes: Int,
    ): String? {
        val drawable = runCatching {
            context.packageManager.getApplicationIcon(pkg)
        }.getOrNull() ?: return null
        return encodeDrawableToPngBase64(drawable, sizePx, maxRawBytes)
    }

    fun encodeDrawableToPngBase64(
        drawable: Drawable,
        sizePx: Int,
        maxRawBytes: Int,
    ): String? = runCatching {
        val bmp = Bitmap.createBitmap(sizePx, sizePx, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(bmp)
        drawable.setBounds(0, 0, sizePx, sizePx)
        drawable.draw(canvas)
        val encoded = bitmapToPngBase64(bmp, maxRawBytes)
        bmp.recycle()
        encoded
    }.getOrNull()

    fun encodeSquareBitmapToPngBase64(
        source: Bitmap,
        sizePx: Int,
        maxRawBytes: Int,
    ): String? = runCatching {
        val side = minOf(source.width, source.height).coerceAtLeast(1)
        val xOff = (source.width - side) / 2
        val yOff = (source.height - side) / 2
        val cropped = Bitmap.createBitmap(source, xOff, yOff, side, side)
        val scaled = Bitmap.createScaledBitmap(cropped, sizePx, sizePx, true)
        if (cropped !== source && cropped !== scaled) {
            cropped.recycle()
        }
        val encoded = bitmapToPngBase64(scaled, maxRawBytes)
        if (scaled !== source) {
            scaled.recycle()
        }
        encoded
    }.getOrNull()

    fun encodeSquareBitmapToJpegBase64(
        source: Bitmap,
        maxSizePx: Int,
        quality: Int,
        maxRawBytes: Int,
    ): String? = runCatching {
        val side = minOf(source.width, source.height).coerceAtLeast(1)
        val xOff = (source.width - side) / 2
        val yOff = (source.height - side) / 2
        val cropped = Bitmap.createBitmap(source, xOff, yOff, side, side)
        val target = minOf(side, maxSizePx).coerceAtLeast(1)
        val scaled = if (side != target) {
            Bitmap.createScaledBitmap(cropped, target, target, true)
        } else {
            cropped
        }
        if (cropped !== source && cropped !== scaled) {
            cropped.recycle()
        }
        val baos = ByteArrayOutputStream(8192)
        scaled.compress(Bitmap.CompressFormat.JPEG, quality.coerceIn(50, 95), baos)
        if (scaled !== source) {
            scaled.recycle()
        }
        val bytes = baos.toByteArray()
        if (bytes.size > maxRawBytes) return@runCatching null
        Base64.encodeToString(bytes, Base64.NO_WRAP)
    }.getOrNull()

    private fun bitmapToPngBase64(bmp: Bitmap, maxRawBytes: Int): String? {
        val baos = ByteArrayOutputStream(4096)
        bmp.compress(Bitmap.CompressFormat.PNG, 100, baos)
        val bytes = baos.toByteArray()
        if (bytes.size > maxRawBytes) return null
        return Base64.encodeToString(bytes, Base64.NO_WRAP)
    }
}
