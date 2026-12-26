package io.rustlink.android.service

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.net.Uri
import android.provider.CallLog
import android.provider.ContactsContract
import android.provider.Telephony
import androidx.core.content.ContextCompat
import io.rustlink.android.protocol.CallLogEntry
import io.rustlink.android.protocol.SmsThread

/**
 * Reads recent Android call log entries and SMS conversation threads when the
 * user has granted runtime permissions, resolving contact display names locally.
 */
object PhoneDataReader {
    private const val MAX_ITEMS = 30

    fun readRecentCalls(context: Context): List<CallLogEntry> {
        if (!hasPermission(context, Manifest.permission.READ_CALL_LOG)) {
            return emptyList()
        }
        val canReadContacts = hasPermission(context, Manifest.permission.READ_CONTACTS)
        val contactCache = HashMap<String, String>()
        val results = ArrayList<CallLogEntry>(MAX_ITEMS)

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

                while (cursor.moveToNext() && results.size < MAX_ITEMS) {
                    val id = if (idxId >= 0) cursor.getString(idxId).orEmpty() else ""
                    val number = if (idxNum >= 0) cursor.getString(idxNum).orEmpty().trim() else ""
                    val cachedName = if (idxName >= 0) cursor.getString(idxName).orEmpty().trim() else ""
                    val name = when {
                        cachedName.isNotEmpty() -> cachedName
                        canReadContacts && number.isNotEmpty() ->
                            contactCache.getOrPut(number) { lookupContactName(context, number) }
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
        val contactCache = HashMap<String, String>()
        val seenThreads = LinkedHashMap<String, SmsThread>(MAX_ITEMS)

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

                while (cursor.moveToNext() && seenThreads.size < MAX_ITEMS) {
                    val threadId = if (idxThread >= 0) cursor.getString(idxThread).orEmpty() else ""
                    val address = if (idxAddr >= 0) cursor.getString(idxAddr).orEmpty().trim() else ""
                    val key = threadId.ifEmpty { address }
                    if (key.isEmpty() || seenThreads.containsKey(key)) continue

                    val body = if (idxBody >= 0) cursor.getString(idxBody).orEmpty().trim() else ""
                    val date = if (idxDate >= 0) cursor.getLong(idxDate).coerceAtLeast(0L) else 0L
                    val unread = if (idxRead >= 0) cursor.getInt(idxRead) == 0 else false
                    val type = if (idxType >= 0) cursor.getInt(idxType) else Telephony.Sms.MESSAGE_TYPE_INBOX
                    val incoming = type == Telephony.Sms.MESSAGE_TYPE_INBOX

                    val contactName = if (canReadContacts && address.isNotEmpty()) {
                        contactCache.getOrPut(address) { lookupContactName(context, address) }
                    } else {
                        ""
                    }

                    seenThreads[key] = SmsThread(
                        threadId = key,
                        address = address,
                        contactName = contactName.ifEmpty { address.ifEmpty { "Unknown" } },
                        snippet = body,
                        timestampMs = date,
                        unread = unread,
                        incoming = incoming,
                    )
                }
            }
        }
        return seenThreads.values.toList()
    }

    private fun lookupContactName(context: Context, phoneNumber: String): String = runCatching {
        val uri = Uri.withAppendedPath(
            ContactsContract.PhoneLookup.CONTENT_FILTER_URI,
            Uri.encode(phoneNumber),
        )
        context.contentResolver.query(
            uri,
            arrayOf(ContactsContract.PhoneLookup.DISPLAY_NAME),
            null,
            null,
            null,
        )?.use { cursor ->
            if (cursor.moveToFirst()) cursor.getString(0).orEmpty().trim() else ""
        }.orEmpty()
    }.getOrDefault("")

    private fun hasPermission(context: Context, permission: String): Boolean =
        ContextCompat.checkSelfPermission(context, permission) == PackageManager.PERMISSION_GRANTED
}
