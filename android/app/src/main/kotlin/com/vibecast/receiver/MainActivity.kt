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
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.isVisible

class MainActivity : AppCompatActivity() {
    private var logDialog: AlertDialog? = null
    private val requestLan =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            if (granted) startReceiver() else renderConnection()
        }

    private fun needsLanAccess(): Boolean =
        Build.VERSION.SDK_INT >= 37 &&
            checkSelfPermission(Manifest.permission.ACCESS_LOCAL_NETWORK) != PackageManager.PERMISSION_GRANTED

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)
        findViewById<View>(R.id.show_log).setOnClickListener { showLog() }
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
            startReceiver()
        }
    }

    private fun startReceiver() {
        if (Provisioning.certsPath(this) == null) {
            requireSetup(invalid = false)
        } else {
            CastReceiverService.start(this)
        }
    }

    private fun requireSetup(invalid: Boolean) {
        if (isFinishing) return
        startActivity(Intent(this, SetupActivity::class.java).putExtra(SetupActivity.INVALID_CERTS, invalid))
        finish()
    }

    override fun onStart() {
        super.onStart()
        ReceiverState.setListener { renderConnection() }
        renderConnection()
    }

    override fun onStop() {
        ReceiverState.setListener(null)
        logDialog?.dismiss()
        super.onStop()
    }

    private fun renderConnection() {
        val status = findViewById<TextView>(R.id.status)
        val connection = findViewById<TextView>(R.id.connection)
        val address = findViewById<TextView>(R.id.address)
        val state = ReceiverState.current
        val permissionNeeded = needsLanAccess()
        val running = !permissionNeeded && state.lifecycle == ReceiverLifecycle.RUNNING
        val setup = findViewById<TextView>(R.id.setup)
        setup.isVisible = permissionNeeded || running || state.lifecycle == ReceiverLifecycle.ERROR
        setup.setText(if (permissionNeeded) R.string.permission_action else R.string.certificate_setup)
        findViewById<View>(R.id.targets).isVisible = running && state.players.isNotEmpty()
        val showAddress = running && state.connectionHint.isNotEmpty()
        findViewById<View>(R.id.address_label).isVisible = showAddress
        address.isVisible = showAddress
        connection.isVisible = !running || state.players.isNotEmpty()
        if (permissionNeeded) {
            status.setText(R.string.network)
            connection.setText(R.string.setup_permission)
            address.text = ""
            return
        }
        address.text = state.connectionHint
        when (state.lifecycle) {
            ReceiverLifecycle.RUNNING -> {
                status.setText(R.string.ready)
                connection.text = state.players.joinToString("  ·  ")
            }
            ReceiverLifecycle.INVALID_CERTS -> requireSetup(invalid = true)
            ReceiverLifecycle.ERROR -> {
                status.setText(R.string.notification_error)
                connection.text = state.detail
            }
            else -> {
                status.setText(R.string.notification_starting)
                connection.text = ""
            }
        }
    }

    private fun showLog() {
        val scroll = layoutInflater.inflate(R.layout.receiver_log, null) as ScrollView
        val log = scroll.findViewById<TextView>(R.id.log)

        fun render() {
            val follow = !scroll.canScrollVertically(1)
            log.text = ReceiverLog.snapshot()
            if (follow) scroll.post { scroll.scrollTo(0, log.height) }
        }

        logDialog =
            AlertDialog
                .Builder(this)
                .setTitle(R.string.log_title)
                .setView(scroll)
                .setOnDismissListener {
                    ReceiverLog.setListener(null)
                    logDialog = null
                }.show()
        ReceiverLog.setListener { render() }
        render()
    }
}
