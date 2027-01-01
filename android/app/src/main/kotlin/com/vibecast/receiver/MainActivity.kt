package com.vibecast.receiver

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.view.View
import android.widget.ScrollView
import android.widget.TextView
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity

class MainActivity : AppCompatActivity() {
    private lateinit var connectionView: TextView
    private lateinit var logScroll: ScrollView
    private lateinit var logView: TextView

    private val requestLan =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            if (granted) CastReceiverService.start(this)
            renderConnection()
        }

    private fun needsLanAccess(): Boolean =
        Build.VERSION.SDK_INT >= 37 &&
            checkSelfPermission(Manifest.permission.ACCESS_LOCAL_NETWORK) != PackageManager.PERMISSION_GRANTED

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)
        connectionView = findViewById(R.id.connection)
        logScroll = findViewById(R.id.log_scroll)
        logView = findViewById(R.id.log)

        findViewById<View>(R.id.setup).setOnClickListener {
            if (Build.VERSION.SDK_INT >= 37 && needsLanAccess()) {
                requestLan.launch(Manifest.permission.ACCESS_LOCAL_NETWORK)
            } else {
                startActivity(Intent(this, SetupActivity::class.java))
            }
        }

        if (Build.VERSION.SDK_INT >= 37 && needsLanAccess()) {
            if (savedInstanceState == null) requestLan.launch(Manifest.permission.ACCESS_LOCAL_NETWORK)
        } else {
            CastReceiverService.start(this)
        }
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
        if (needsLanAccess()) {
            connectionView.setText(R.string.setup_permission)
            return
        }
        connectionView.text =
            ReceiverState.current.connectionHint
                .takeIf { it.isNotEmpty() }
                ?.let { getString(R.string.connection_format, it) }
                ?: getString(
                    if (Provisioning.certsPath(this) == null) R.string.setup_needed else R.string.notification_starting,
                )
    }

    private fun renderLog() {
        // Follow the tail unless the reader scrolled up to inspect a line.
        val follow = !logScroll.canScrollVertically(1)
        logView.text = ReceiverLog.snapshot()
        if (follow) {
            logScroll.post { logScroll.scrollTo(0, logView.height) }
        }
    }
}
