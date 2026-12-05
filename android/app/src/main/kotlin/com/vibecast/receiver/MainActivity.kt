package com.vibecast.receiver

import android.os.Bundle
import android.view.View
import android.widget.ScrollView
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity

/**
 * Receiver dashboard: where players connect, and the [ReceiverLog] tail. No
 * controls — the receiver is always-on: opening the app ensures it is
 * running, "off" is force-stopping the app or uninstalling it.
 */
class MainActivity : AppCompatActivity() {
    private lateinit var connectionView: TextView
    private lateinit var logScroll: ScrollView
    private lateinit var logView: TextView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)
        connectionView = findViewById(R.id.connection)
        logScroll = findViewById(R.id.log_scroll)
        logView = findViewById(R.id.log)

        // Always-on: ensure the receiver service is running.
        CastReceiverService.start(this)
    }

    override fun onStart() {
        super.onStart()
        ReceiverState.setListener { renderConnection() }
        ReceiverLog.setListener { renderLog() }
        renderConnection()
        renderLog()
    }

    override fun onStop() {
        ReceiverState.setListener(null)
        ReceiverLog.setListener(null)
        super.onStop()
    }

    private fun renderConnection() {
        connectionView.text =
            ReceiverState.current.connectionHint
                .takeIf { it.isNotEmpty() }
                ?.let { getString(R.string.connection_format, it) }
                .orEmpty()
    }

    private fun renderLog() {
        // Follow the tail unless the reader scrolled up to inspect a line.
        val follow = !logScroll.canScrollVertically(1)
        logView.text = ReceiverLog.snapshot()
        if (follow) {
            logScroll.post { logScroll.fullScroll(View.FOCUS_DOWN) }
        }
    }
}
