package io.rustlink.android.service

import android.content.ContentValues
import android.content.Context
import android.database.sqlite.SQLiteDatabase
import android.database.sqlite.SQLiteOpenHelper
import io.rustlink.android.protocol.SmsMessage
import java.security.MessageDigest
import kotlin.math.abs

/**
 * Lightweight persistent SQLite outbox storing SMS messages sent from RustLink
 * Desktop. Keeps PC conversations consistent even on OEMs (such as MIUI/HyperOS
 * with Google Messages) where non-default `SmsManager` sends are not immediately
 * mirrored into `content://sms/sent`, and automatically deduplicates & prunes
 * entries once the system provider indexes the same message.
 */
object SmsOutboxStore {
    private const val DB_NAME = "rustlink_sms_outbox.db"
    private const val DB_VERSION = 1
    private const val TABLE = "sent_outbox"
    private const val DEDUP_WINDOW_MS = 120_000L
    private const val RETENTION_MS = 30L * 24L * 60L * 60L * 1000L

    data class OutboxEntry(
        val id: String,
        val threadId: String,
        val address: String,
        val normalizedTail: String,
        val body: String,
        val bodyHash: String,
        val timestampMs: Long,
        val status: String,
    )

    @Volatile
    private var helper: DbHelper? = null

    private fun db(context: Context): DbHelper =
        helper ?: synchronized(this) {
            helper ?: DbHelper(context.applicationContext).also { helper = it }
        }

    fun normalizeTail(address: String): String {
        val digits = address.filter { it.isDigit() }
        return if (digits.length >= 7) digits.takeLast(7) else digits.ifEmpty { address.trim().lowercase() }
    }

    fun hashBody(body: String): String {
        val normalized = body.trim().replace("\r\n", "\n")
        val digest = MessageDigest.getInstance("SHA-256").digest(normalized.toByteArray(Charsets.UTF_8))
        return digest.take(12).joinToString("") { "%02x".format(it) }
    }

    fun recordOutgoing(
        context: Context,
        id: String,
        threadId: String,
        address: String,
        body: String,
        timestampMs: Long,
        status: String = "sending",
    ): OutboxEntry {
        val tail = normalizeTail(address)
        val hash = hashBody(body)
        val cleanThread = threadId.trim().ifEmpty { "outbox-$tail" }
        val entry = OutboxEntry(
            id = id,
            threadId = cleanThread,
            address = address.trim(),
            normalizedTail = tail,
            body = body.trim(),
            bodyHash = hash,
            timestampMs = timestampMs,
            status = status,
        )
        runCatching {
            val values = ContentValues().apply {
                put("id", entry.id)
                put("thread_id", entry.threadId)
                put("address", entry.address)
                put("normalized_tail", entry.normalizedTail)
                put("body", entry.body)
                put("body_hash", entry.bodyHash)
                put("timestamp_ms", entry.timestampMs)
                put("status", entry.status)
            }
            db(context).writableDatabase.insertWithOnConflict(
                TABLE,
                null,
                values,
                SQLiteDatabase.CONFLICT_REPLACE,
            )
            // Keep outbox bounded to 30 days.
            val cutoff = System.currentTimeMillis() - RETENTION_MS
            db(context).writableDatabase.delete(TABLE, "timestamp_ms < ?", arrayOf(cutoff.toString()))
        }
        return entry
    }

    fun updateStatus(context: Context, id: String, status: String) {
        runCatching {
            val values = ContentValues().apply { put("status", status) }
            db(context).writableDatabase.update(TABLE, values, "id = ?", arrayOf(id))
        }
    }

    fun deleteByIds(context: Context, ids: Collection<String>) {
        if (ids.isEmpty()) return
        runCatching {
            val writable = db(context).writableDatabase
            for (id in ids) {
                writable.delete(TABLE, "id = ?", arrayOf(id))
            }
        }
    }

    fun queryForThread(context: Context, threadId: String, address: String): List<OutboxEntry> {
        val cleanTid = threadId.trim()
        val tail = if (address.isNotBlank()) normalizeTail(address) else ""
        val out = ArrayList<OutboxEntry>()
        runCatching {
            val (selection, args) = if (tail.isNotEmpty()) {
                "thread_id = ? OR normalized_tail = ?" to arrayOf(cleanTid, tail)
            } else {
                "thread_id = ?" to arrayOf(cleanTid)
            }
            db(context).readableDatabase.query(
                TABLE,
                arrayOf("id", "thread_id", "address", "normalized_tail", "body", "body_hash", "timestamp_ms", "status"),
                selection,
                args,
                null,
                null,
                "timestamp_ms ASC",
            ).use { cursor ->
                while (cursor.moveToNext()) {
                    out.add(
                        OutboxEntry(
                            id = cursor.getString(0),
                            threadId = cursor.getString(1),
                            address = cursor.getString(2),
                            normalizedTail = cursor.getString(3),
                            body = cursor.getString(4),
                            bodyHash = cursor.getString(5),
                            timestampMs = cursor.getLong(6),
                            status = cursor.getString(7),
                        ),
                    )
                }
            }
        }
        return out
    }

    fun latestAll(context: Context): List<OutboxEntry> {
        val out = ArrayList<OutboxEntry>()
        runCatching {
            db(context).readableDatabase.query(
                TABLE,
                arrayOf("id", "thread_id", "address", "normalized_tail", "body", "body_hash", "timestamp_ms", "status"),
                null,
                null,
                null,
                null,
                "timestamp_ms DESC",
                "100",
            ).use { cursor ->
                while (cursor.moveToNext()) {
                    out.add(
                        OutboxEntry(
                            id = cursor.getString(0),
                            threadId = cursor.getString(1),
                            address = cursor.getString(2),
                            normalizedTail = cursor.getString(3),
                            body = cursor.getString(4),
                            bodyHash = cursor.getString(5),
                            timestampMs = cursor.getLong(6),
                            status = cursor.getString(7),
                        ),
                    )
                }
            }
        }
        return out
    }

    /**
     * Merges cached outbox rows into `systemMessages`, skipping and pruning any
     * outbox entry whose `(normalizedTail, bodyHash, timestamp ± 120 s)` already
     * appeared in Android's `content://sms/sent` provider.
     */
    fun mergeIntoMessages(
        context: Context,
        threadId: String,
        threadAddress: String,
        systemMessages: MutableList<SmsMessage>,
    ) {
        val cached = queryForThread(context, threadId, threadAddress)
        if (cached.isEmpty()) return

        val outgoingSystem = systemMessages.filter { !it.incoming }
        val toPrune = ArrayList<String>()

        for (entry in cached) {
            val alreadyIndexed = outgoingSystem.any { sys ->
                abs(sys.timestampMs - entry.timestampMs) <= DEDUP_WINDOW_MS &&
                    hashBody(sys.body) == entry.bodyHash
            }
            if (alreadyIndexed) {
                toPrune.add(entry.id)
            } else {
                systemMessages.add(
                    SmsMessage(
                        id = entry.id,
                        threadId = threadId,
                        address = entry.address,
                        body = entry.body,
                        timestampMs = entry.timestampMs,
                        incoming = false,
                        isMms = false,
                        status = entry.status,
                    ),
                )
            }
        }
        deleteByIds(context, toPrune)
    }

    private class DbHelper(context: Context) : SQLiteOpenHelper(context, DB_NAME, null, DB_VERSION) {
        override fun onCreate(db: SQLiteDatabase) {
            db.execSQL(
                """
                CREATE TABLE $TABLE (
                    id TEXT PRIMARY KEY,
                    thread_id TEXT NOT NULL,
                    address TEXT NOT NULL,
                    normalized_tail TEXT NOT NULL,
                    body TEXT NOT NULL,
                    body_hash TEXT NOT NULL,
                    timestamp_ms INTEGER NOT NULL,
                    status TEXT NOT NULL
                )
                """.trimIndent(),
            )
            db.execSQL("CREATE INDEX idx_outbox_thread ON $TABLE(thread_id, timestamp_ms)")
            db.execSQL("CREATE INDEX idx_outbox_tail ON $TABLE(normalized_tail, timestamp_ms)")
        }

        override fun onUpgrade(db: SQLiteDatabase, oldVersion: Int, newVersion: Int) {
            db.execSQL("DROP TABLE IF EXISTS $TABLE")
            onCreate(db)
        }
    }
}
