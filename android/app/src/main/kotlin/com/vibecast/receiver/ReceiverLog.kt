package com.vibecast.receiver

import android.os.Handler
import android.os.Looper
import java.time.LocalTime
import java.time.format.DateTimeFormatter

/**
 * Bounded in-memory tail of the receiver log, shared between the service and
 * the dashboard.
 *
 * Fed by the Rust log mirror ([LogSink] callbacks from
 * [CastReceiverService]) and by Kotlin-side service events; safe to call from
 * any thread. Listener wake-ups are coalesced on the main thread so log
 * bursts don't thrash the UI.
 */
object ReceiverLog {
    private const val MAX_LINES = 500
    private const val RENDER_DEBOUNCE_MS = 250L

    private val mainHandler = Handler(Looper.getMainLooper())
    private val timeFormat = DateTimeFormatter.ofPattern("HH:mm:ss")
    private val lock = Any()
    private val lines = ArrayDeque<String>()

    @Volatile
    private var renderPending = false

    private var listener: (() -> Unit)? = null

    fun setListener(callback: (() -> Unit)?) {
        listener = callback
    }

    /** Append one line (already level-prefixed for mirrored Rust lines). */
    fun append(line: String) {
        val stamped = "${LocalTime.now().format(timeFormat)} $line"
        synchronized(lock) {
            while (lines.size >= MAX_LINES) lines.removeFirst()
            lines.addLast(stamped)
        }
        if (!renderPending) {
            renderPending = true
            mainHandler.postDelayed(
                {
                    renderPending = false
                    listener?.invoke()
                },
                RENDER_DEBOUNCE_MS,
            )
        }
    }

    /** The buffered lines as one text block (oldest first). */
    fun snapshot(): String =
        synchronized(lock) {
            lines.joinToString(separator = "\n")
        }
}
