package io.rustlink.android.service

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.BitmapFactory
import android.net.Uri
import android.os.Build
import android.provider.CallLog
import android.provider.ContactsContract
import android.provider.Telephony
import android.telephony.SmsManager
import android.telephony.SubscriptionManager
import androidx.core.content.ContextCompat
import io.rustlink.android.protocol.CallLogEntry
import io.rustlink.android.protocol.SimCardInfo
import io.rustlink.android.protocol.SmsContact
import io.rustlink.android.protocol.SmsMessage
import io.rustlink.android.protocol.SmsThread
import java.io.BufferedReader
import java.io.InputStreamReader
import java.util.concurrent.ConcurrentHashMap

/**
 * Reads recent Android call log entries, SMS/MMS conversation threads, full
 * thread histories (including MMS photos), contacts, and dual-SIM slots, and
 * sends outgoing multipart SMS messages when runtime permissions are granted.
 */
object PhoneDataReader {
    private const val MAX_CALLS = 30
    private const val MAX_SMS_THREADS = 50
    private const val MAX_THREAD_MESSAGES = 80
    private const val MAX_THREAD_MMS = 20
    private const val MAX_CONTACTS = 200
    private const val AVATAR_SIZE_PX = 48
    private const val AVATAR_MAX_BYTES = 16 * 1024
    private const val MMS_IMAGE_MAX_DIM_PX = 512
    private const val MMS_IMAGE_MAX_BYTES = 155 * 1024

    private data class ContactLookup(
        val name: String,
        val avatarPng: String?,
    )

    private val avatarCache = ConcurrentHashMap<String, String>()

    fun readRecentCalls(context: Context): List<CallLogEntry> {
        if (!hasPermission(context, Manifest.permission.READ_CALL_LOG)) {
            return emptyList()
        }
        val canReadContacts = hasPermission(context, Manifest.permission.READ_CONTACTS)
        val contactCache = HashMap<String, ContactLookup>()
        val results = ArrayList<CallLogEntry>(MAX_CALLS)

        val projection = arrayOf(
            CallLog.Calls._ID,
            CallLog.Calls.CACHED_NAME,
            CallLog.Calls.NUMBER,
            CallLog.Calls.TYPE,
            CallLog.Calls.DURATION,
            CallLog.Calls.DATE,
        )

        runCatching {
            context.contentResolver.query(
                CallLog.Calls.CONTENT_URI,
                projection,
                null,
                null,
                "${CallLog.Calls.DATE} DESC",
            )?.use { cursor ->
                val idxId = cursor.getColumnIndex(CallLog.Calls._ID)
                val idxName = cursor.getColumnIndex(CallLog.Calls.CACHED_NAME)
                val idxNum = cursor.getColumnIndex(CallLog.Calls.NUMBER)
                val idxType = cursor.getColumnIndex(CallLog.Calls.TYPE)
                val idxDur = cursor.getColumnIndex(CallLog.Calls.DURATION)
                val idxDate = cursor.getColumnIndex(CallLog.Calls.DATE)

                while (cursor.moveToNext() && results.size < MAX_CALLS) {
                    val id = if (idxId >= 0) cursor.getString(idxId).orEmpty() else ""
                    val number = if (idxNum >= 0) cursor.getString(idxNum).orEmpty().trim() else ""
                    val cachedName = if (idxName >= 0) cursor.getString(idxName).orEmpty().trim() else ""
                    val name = when {
                        cachedName.isNotEmpty() -> cachedName
                        canReadContacts && number.isNotEmpty() ->
                            contactCache.getOrPut(number) {
                                lookupContact(context, number, includeAvatar = false)
                            }.name
                        else -> ""
                    }
                    val typeInt = if (idxType >= 0) cursor.getInt(idxType) else 0
                    val direction = when (typeInt) {
                        CallLog.Calls.INCOMING_TYPE -> "incoming"
                        CallLog.Calls.OUTGOING_TYPE -> "outgoing"
                        CallLog.Calls.MISSED_TYPE -> "missed"
                        CallLog.Calls.REJECTED_TYPE -> "rejected"
                        CallLog.Calls.VOICEMAIL_TYPE -> "voicemail"
                        else -> "unknown"
                    }
                    val duration = if (idxDur >= 0) cursor.getLong(idxDur).coerceAtLeast(0L) else 0L
                    val date = if (idxDate >= 0) cursor.getLong(idxDate).coerceAtLeast(0L) else 0L

                    results.add(
                        CallLogEntry(
                            id = id.ifEmpty { "$number-$date" },
                            name = name.ifEmpty { number.ifEmpty { "Unknown" } },
                            number = number,
                            direction = direction,
                            durationSecs = duration,
                            timestampMs = date,
                        ),
                    )
                }
            }
        }
        return results
    }

    fun readSmsThreads(context: Context): List<SmsThread> {
        if (!hasPermission(context, Manifest.permission.READ_SMS)) {
            return emptyList()
        }
        val canReadContacts = hasPermission(context, Manifest.permission.READ_CONTACTS)
        val contactCache = HashMap<String, ContactLookup>()
        val unreadCounts = countUnreadByThread(context)
        val seenThreads = LinkedHashMap<String, SmsThread>(MAX_SMS_THREADS)

        val projection = arrayOf(
            Telephony.Sms.THREAD_ID,
            Telephony.Sms.ADDRESS,
            Telephony.Sms.BODY,
            Telephony.Sms.DATE,
            Telephony.Sms.READ,
            Telephony.Sms.TYPE,
        )

        runCatching {
            context.contentResolver.query(
                Telephony.Sms.CONTENT_URI,
                projection,
                null,
                null,
                "${Telephony.Sms.DATE} DESC",
            )?.use { cursor ->
                val idxThread = cursor.getColumnIndex(Telephony.Sms.THREAD_ID)
                val idxAddr = cursor.getColumnIndex(Telephony.Sms.ADDRESS)
                val idxBody = cursor.getColumnIndex(Telephony.Sms.BODY)
                val idxDate = cursor.getColumnIndex(Telephony.Sms.DATE)
                val idxRead = cursor.getColumnIndex(Telephony.Sms.READ)
                val idxType = cursor.getColumnIndex(Telephony.Sms.TYPE)

                while (cursor.moveToNext() && seenThreads.size < MAX_SMS_THREADS) {
                    val threadId = if (idxThread >= 0) cursor.getString(idxThread).orEmpty() else ""
                    val address = if (idxAddr >= 0) cursor.getString(idxAddr).orEmpty().trim() else ""
                    val key = threadId.ifEmpty { address }
                    if (key.isEmpty() || seenThreads.containsKey(key)) continue

                    val body = if (idxBody >= 0) cursor.getString(idxBody).orEmpty().trim() else ""
                    val date = if (idxDate >= 0) cursor.getLong(idxDate).coerceAtLeast(0L) else 0L
                    val unreadFlag = if (idxRead >= 0) cursor.getInt(idxRead) == 0 else false
                    val type = if (idxType >= 0) cursor.getInt(idxType) else Telephony.Sms.MESSAGE_TYPE_INBOX
                    val incoming = type == Telephony.Sms.MESSAGE_TYPE_INBOX
                    val unreadCount = unreadCounts[key] ?: if (unreadFlag && incoming) 1 else 0

                    val contact = if (canReadContacts && address.isNotEmpty()) {
                        contactCache.getOrPut(address) {
                            lookupContact(context, address, includeAvatar = true)
                        }
                    } else {
                        ContactLookup("", null)
                    }

                    seenThreads[key] = SmsThread(
                        threadId = key,
                        address = address,
                        contactName = contact.name.ifEmpty { address.ifEmpty { "Unknown" } },
                        snippet = body,
                        timestampMs = date,
                        unread = unreadCount > 0 || (unreadFlag && incoming),
                        unreadCount = unreadCount,
                        incoming = incoming,
                        avatarPng = contact.avatarPng,
                    )
                }
            }
        }

        // Overlay newer MMS messages onto existing thread previews when a photo
        // or MMS text arrived more recently than the last SMS in that thread.
        mergeRecentMmsIntoThreads(context, seenThreads)

        return seenThreads.values
            .sortedByDescending { it.timestampMs }
            .take(MAX_SMS_THREADS)
    }

    fun readThreadMessages(context: Context, threadId: String): List<SmsMessage> {
        if (!hasPermission(context, Manifest.permission.READ_SMS)) {
            return emptyList()
        }
        val cleanThread = threadId.trim()
        if (cleanThread.isEmpty()) return emptyList()

        val combined = ArrayList<SmsMessage>(MAX_THREAD_MESSAGES)
        readSmsMessagesForThread(context, cleanThread, combined)
        readMmsMessagesForThread(context, cleanThread, combined)

        combined.sortBy { it.timestampMs }
        return if (combined.size > MAX_THREAD_MESSAGES) {
            combined.subList(combined.size - MAX_THREAD_MESSAGES, combined.size).toList()
        } else {
            combined
        }
    }

    fun resolveThreadAddress(context: Context, threadId: String): Pair<String, String> {
        if (!hasPermission(context, Manifest.permission.READ_SMS)) {
            return "" to ""
        }
        var address = ""
        runCatching {
            context.contentResolver.query(
                Telephony.Sms.CONTENT_URI,
                arrayOf(Telephony.Sms.ADDRESS),
                "${Telephony.Sms.THREAD_ID} = ?",
                arrayOf(threadId),
                "${Telephony.Sms.DATE} DESC",
            )?.use { cursor ->
                if (cursor.moveToFirst()) {
                    address = cursor.getString(0).orEmpty().trim()
                }
            }
        }
        val name = if (address.isNotEmpty() && hasPermission(context, Manifest.permission.READ_CONTACTS)) {
            lookupContact(context, address, includeAvatar = false).name
        } else {
            ""
        }
        return address to name
    }

    fun readContacts(context: Context): List<SmsContact> {
        if (!hasPermission(context, Manifest.permission.READ_CONTACTS)) {
            return emptyList()
        }
        val seenNumbers = HashSet<String>(MAX_CONTACTS)
        val out = ArrayList<SmsContact>(MAX_CONTACTS)
        runCatching {
            context.contentResolver.query(
                ContactsContract.CommonDataKinds.Phone.CONTENT_URI,
                arrayOf(
                    ContactsContract.CommonDataKinds.Phone.DISPLAY_NAME,
                    ContactsContract.CommonDataKinds.Phone.NUMBER,
                ),
                null,
                null,
                "${ContactsContract.CommonDataKinds.Phone.DISPLAY_NAME} ASC",
            )?.use { cursor ->
                val idxName = cursor.getColumnIndex(ContactsContract.CommonDataKinds.Phone.DISPLAY_NAME)
                val idxNum = cursor.getColumnIndex(ContactsContract.CommonDataKinds.Phone.NUMBER)
                while (cursor.moveToNext() && out.size < MAX_CONTACTS) {
                    val name = if (idxName >= 0) cursor.getString(idxName).orEmpty().trim() else ""
                    val rawNumber = if (idxNum >= 0) cursor.getString(idxNum).orEmpty().trim() else ""
                    if (rawNumber.isEmpty()) continue
                    val normalized = rawNumber.filter { it.isDigit() || it == '+' }
                    if (normalized.length < 3 || !seenNumbers.add(normalized)) continue
                    out.add(SmsContact(name = name.ifEmpty { rawNumber }, number = rawNumber))
                }
            }
        }
        return out
    }

    @SuppressLint("MissingPermission")
    fun readSimCards(context: Context): List<SimCardInfo> {
        if (!hasPermission(context, Manifest.permission.READ_PHONE_STATE)) {
            return emptyList()
        }
        val mgr = context.getSystemService(SubscriptionManager::class.java) ?: return emptyList()
        return runCatching {
            mgr.activeSubscriptionInfoList.orEmpty().map { info ->
                val number = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    runCatching { mgr.getPhoneNumber(info.subscriptionId) }.getOrDefault("")
                } else {
                    @Suppress("DEPRECATION")
                    info.number.orEmpty()
                }
                SimCardInfo(
                    subscriptionId = info.subscriptionId,
                    slotIndex = info.simSlotIndex.coerceAtLeast(0),
                    displayName = info.displayName?.toString()?.trim().orEmpty(),
                    carrierName = info.carrierName?.toString()?.trim().orEmpty(),
                    number = number.trim(),
                )
            }.sortedBy { it.slotIndex }
        }.getOrDefault(emptyList())
    }

    fun sendSms(
        context: Context,
        address: String,
        body: String,
        subscriptionId: Int?,
    ): Result<Unit> {
        if (!hasPermission(context, Manifest.permission.SEND_SMS)) {
            return Result.failure(SecurityException("SEND_SMS permission not granted on phone"))
        }
        val recipient = address.trim()
        val message = body.trim()
        if (recipient.isEmpty() || message.isEmpty()) {
            return Result.failure(IllegalArgumentException("Recipient and message body are required"))
        }

        return runCatching {
            val smsManager = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                val base = context.getSystemService(SmsManager::class.java)
                    ?: error("SmsManager unavailable")
                if (subscriptionId != null && subscriptionId >= 0) {
                    base.createForSubscriptionId(subscriptionId)
                } else {
                    base
                }
            } else {
                @Suppress("DEPRECATION")
                if (subscriptionId != null && subscriptionId >= 0) {
                    SmsManager.getSmsManagerForSubscriptionId(subscriptionId)
                } else {
                    SmsManager.getDefault()
                }
            }

            val parts = smsManager.divideMessage(message)
            if (parts.size > 1) {
                smsManager.sendMultipartTextMessage(recipient, null, parts, null, null)
            } else {
                smsManager.sendTextMessage(recipient, null, message, null, null)
            }
        }
    }

    private fun countUnreadByThread(context: Context): Map<String, Int> {
        val counts = HashMap<String, Int>()
        runCatching {
            context.contentResolver.query(
                Telephony.Sms.CONTENT_URI,
                arrayOf(Telephony.Sms.THREAD_ID),
                "${Telephony.Sms.READ} = 0 AND ${Telephony.Sms.TYPE} = ${Telephony.Sms.MESSAGE_TYPE_INBOX}",
                null,
                null,
            )?.use { cursor ->
                while (cursor.moveToNext()) {
                    val tid = cursor.getString(0).orEmpty()
                    if (tid.isNotEmpty()) {
                        counts[tid] = (counts[tid] ?: 0) + 1
                    }
                }
            }
        }
        return counts
    }

    private fun mergeRecentMmsIntoThreads(
        context: Context,
        threads: LinkedHashMap<String, SmsThread>,
    ) {
        if (threads.isEmpty()) return
        runCatching {
            context.contentResolver.query(
                Uri.parse("content://mms"),
                arrayOf("_id", "thread_id", "date", "msg_box", "read"),
                null,
                null,
                "date DESC",
            )?.use { cursor ->
                var inspected = 0
                while (cursor.moveToNext() && inspected < 40) {
                    inspected++
                    val mmsId = cursor.getString(0).orEmpty()
                    val tid = cursor.getString(1).orEmpty()
                    val existing = threads[tid] ?: continue
                    val tsMs = cursor.getLong(2).coerceAtLeast(0L) * 1000L
                    if (tsMs <= existing.timestampMs) continue

                    val msgBox = cursor.getInt(3)
                    val incoming = msgBox == 1
                    val unread = cursor.getInt(4) == 0 && incoming
                    val (text, hasImage) = readMmsParts(context, mmsId, decodeImage = false)
                    val snippet = when {
                        text.isNotEmpty() && hasImage -> "📷 $text"
                        hasImage -> "📷 Photo"
                        text.isNotEmpty() -> text
                        else -> "MMS message"
                    }
                    threads[tid] = existing.copy(
                        snippet = snippet,
                        timestampMs = tsMs,
                        incoming = incoming,
                        unread = existing.unread || unread,
                        unreadCount = if (unread) existing.unreadCount + 1 else existing.unreadCount,
                    )
                }
            }
        }
    }

    private fun readSmsMessagesForThread(
        context: Context,
        threadId: String,
        out: MutableList<SmsMessage>,
    ) {
        val projection = arrayOf(
            Telephony.Sms._ID,
            Telephony.Sms.ADDRESS,
            Telephony.Sms.BODY,
            Telephony.Sms.DATE,
            Telephony.Sms.TYPE,
        )
        runCatching {
            context.contentResolver.query(
                Telephony.Sms.CONTENT_URI,
                projection,
                "${Telephony.Sms.THREAD_ID} = ?",
                arrayOf(threadId),
                "${Telephony.Sms.DATE} DESC",
            )?.use { cursor ->
                val idxId = cursor.getColumnIndex(Telephony.Sms._ID)
                val idxAddr = cursor.getColumnIndex(Telephony.Sms.ADDRESS)
                val idxBody = cursor.getColumnIndex(Telephony.Sms.BODY)
                val idxDate = cursor.getColumnIndex(Telephony.Sms.DATE)
                val idxType = cursor.getColumnIndex(Telephony.Sms.TYPE)

                var count = 0
                while (cursor.moveToNext() && count < MAX_THREAD_MESSAGES) {
                    val id = if (idxId >= 0) cursor.getString(idxId).orEmpty() else ""
                    val addr = if (idxAddr >= 0) cursor.getString(idxAddr).orEmpty().trim() else ""
                    val body = if (idxBody >= 0) cursor.getString(idxBody).orEmpty() else ""
                    val date = if (idxDate >= 0) cursor.getLong(idxDate).coerceAtLeast(0L) else 0L
                    val type = if (idxType >= 0) cursor.getInt(idxType) else Telephony.Sms.MESSAGE_TYPE_INBOX
                    val incoming = type == Telephony.Sms.MESSAGE_TYPE_INBOX
                    val status = when (type) {
                        Telephony.Sms.MESSAGE_TYPE_INBOX -> "received"
                        Telephony.Sms.MESSAGE_TYPE_FAILED -> "failed"
                        Telephony.Sms.MESSAGE_TYPE_OUTBOX, Telephony.Sms.MESSAGE_TYPE_QUEUED -> "sending"
                        else -> "sent"
                    }
                    out.add(
                        SmsMessage(
                            id = "sms-${id.ifEmpty { "$date-$count" }}",
                            threadId = threadId,
                            address = addr,
                            body = body,
                            timestampMs = date,
                            incoming = incoming,
                            isMms = false,
                            status = status,
                        ),
                    )
                    count++
                }
            }
        }
    }

    private fun readMmsMessagesForThread(
        context: Context,
        threadId: String,
        out: MutableList<SmsMessage>,
    ) {
        runCatching {
            context.contentResolver.query(
                Uri.parse("content://mms"),
                arrayOf("_id", "date", "msg_box"),
                "thread_id = ?",
                arrayOf(threadId),
                "date DESC",
            )?.use { cursor ->
                var count = 0
                while (cursor.moveToNext() && count < MAX_THREAD_MMS) {
                    val mmsId = cursor.getString(0).orEmpty()
                    if (mmsId.isEmpty()) continue
                    val tsMs = cursor.getLong(1).coerceAtLeast(0L) * 1000L
                    val msgBox = cursor.getInt(2)
                    val incoming = msgBox == 1
                    val (body, _, imageB64) = readMmsPartsFull(context, mmsId)
                    if (body.isEmpty() && imageB64 == null) continue
                    out.add(
                        SmsMessage(
                            id = "mms-$mmsId",
                            threadId = threadId,
                            address = "",
                            body = body,
                            timestampMs = tsMs,
                            incoming = incoming,
                            isMms = true,
                            status = if (incoming) "received" else "sent",
                            imageB64 = imageB64,
                        ),
                    )
                    count++
                }
            }
        }
    }

    private fun readMmsParts(
        context: Context,
        mmsId: String,
        decodeImage: Boolean,
    ): Pair<String, Boolean> {
        val (text, hasImage, _) = readMmsPartsFull(context, mmsId, decodeImage = decodeImage)
        return text to hasImage
    }

    private fun readMmsPartsFull(
        context: Context,
        mmsId: String,
        decodeImage: Boolean = true,
    ): Triple<String, Boolean, String?> {
        val textParts = ArrayList<String>(2)
        var hasImage = false
        var imageB64: String? = null

        runCatching {
            context.contentResolver.query(
                Uri.parse("content://mms/part"),
                arrayOf("_id", "ct", "_data", "text"),
                "mid = ?",
                arrayOf(mmsId),
                null,
            )?.use { cursor ->
                while (cursor.moveToNext()) {
                    val partId = cursor.getString(0).orEmpty()
                    val ct = cursor.getString(1).orEmpty().lowercase()
                    val dataPath = cursor.getString(2)
                    val inlineText = cursor.getString(3)

                    when {
                        ct == "text/plain" -> {
                            val text = if (!inlineText.isNullOrEmpty()) {
                                inlineText.trim()
                            } else if (!dataPath.isNullOrEmpty()) {
                                readPartTextStream(context, partId)
                            } else {
                                ""
                            }
                            if (text.isNotEmpty()) textParts.add(text)
                        }

                        ct.startsWith("image/") -> {
                            hasImage = true
                            if (decodeImage && imageB64 == null && partId.isNotEmpty()) {
                                imageB64 = decodeMmsImagePart(context, partId)
                            }
                        }
                    }
                }
            }
        }
        return Triple(textParts.joinToString("\n"), hasImage, imageB64)
    }

    private fun readPartTextStream(context: Context, partId: String): String = runCatching {
        context.contentResolver.openInputStream(Uri.parse("content://mms/part/$partId"))?.use { stream ->
            BufferedReader(InputStreamReader(stream, Charsets.UTF_8)).readText().trim()
        }.orEmpty()
    }.getOrDefault("")

    private fun decodeMmsImagePart(context: Context, partId: String): String? = runCatching {
        val uri = Uri.parse("content://mms/part/$partId")
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        context.contentResolver.openInputStream(uri)?.use { stream ->
            BitmapFactory.decodeStream(stream, null, bounds)
        }
        val longest = maxOf(bounds.outWidth, bounds.outHeight)
        var sampleSize = 1
        while (longest / sampleSize > MMS_IMAGE_MAX_DIM_PX * 2) {
            sampleSize *= 2
        }
        val decodeOpts = BitmapFactory.Options().apply { inSampleSize = sampleSize }
        val bmp = context.contentResolver.openInputStream(uri)?.use { stream ->
            BitmapFactory.decodeStream(stream, null, decodeOpts)
        } ?: return null
        val encoded = AppGraphics.encodeBitmapToJpegBase64(
            bmp,
            MMS_IMAGE_MAX_DIM_PX,
            78,
            MMS_IMAGE_MAX_BYTES,
        )
        bmp.recycle()
        encoded
    }.getOrNull()

    private fun lookupContact(
        context: Context,
        phoneNumber: String,
        includeAvatar: Boolean,
    ): ContactLookup = runCatching {
        val uri = Uri.withAppendedPath(
            ContactsContract.PhoneLookup.CONTENT_FILTER_URI,
            Uri.encode(phoneNumber),
        )
        val projection = if (includeAvatar) {
            arrayOf(
                ContactsContract.PhoneLookup.DISPLAY_NAME,
                ContactsContract.PhoneLookup.PHOTO_THUMBNAIL_URI,
            )
        } else {
            arrayOf(ContactsContract.PhoneLookup.DISPLAY_NAME)
        }
        context.contentResolver.query(uri, projection, null, null, null)?.use { cursor ->
            if (!cursor.moveToFirst()) return ContactLookup("", null)
            val name = cursor.getString(0).orEmpty().trim()
            val avatar = if (includeAvatar && cursor.columnCount > 1) {
                val photoUri = cursor.getString(1)
                if (!photoUri.isNullOrBlank()) {
                    avatarCache[photoUri] ?: decodeContactAvatar(context, photoUri)?.also {
                        if (avatarCache.size < 120) avatarCache[photoUri] = it
                    }
                } else {
                    null
                }
            } else {
                null
            }
            ContactLookup(name, avatar)
        } ?: ContactLookup("", null)
    }.getOrDefault(ContactLookup("", null))

    private fun decodeContactAvatar(context: Context, photoUri: String): String? = runCatching {
        val bmp = context.contentResolver.openInputStream(Uri.parse(photoUri))?.use { stream ->
            BitmapFactory.decodeStream(stream)
        } ?: return null
        val encoded = AppGraphics.encodeSquareBitmapToJpegBase64(
            bmp,
            AVATAR_SIZE_PX,
            82,
            AVATAR_MAX_BYTES,
        )
        bmp.recycle()
        encoded
    }.getOrNull()

    private fun hasPermission(context: Context, permission: String): Boolean =
        ContextCompat.checkSelfPermission(context, permission) == PackageManager.PERMISSION_GRANTED
}
