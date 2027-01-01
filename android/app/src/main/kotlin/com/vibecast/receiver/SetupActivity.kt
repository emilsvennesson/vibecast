package com.vibecast.receiver

import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Color
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.WindowManager
import android.widget.Button
import android.widget.ImageView
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import androidx.core.graphics.scale
import androidx.core.view.isVisible
import uniffi.vibecast_ffi.CertificateSetup
import uniffi.vibecast_ffi.SetupInfo
import kotlin.concurrent.thread

/** A pairing session belongs to this visible screen, never to the always-on service. */
class SetupActivity : AppCompatActivity() {
    private val handler = Handler(Looper.getMainLooper())
    private var session: CertificateSetup? = null
    private var leaving = false
    private var displayedCode = ""
    private lateinit var retry: Button
    private lateinit var qr: ImageView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE or WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        setContentView(R.layout.activity_setup)
        findViewById<TextView>(R.id.invalid_certs).isVisible = intent.getBooleanExtra(INVALID_CERTS, false)
        retry = findViewById(R.id.retry)
        qr = findViewById(R.id.qr)
        startSetup()
    }

    private fun startSetup() {
        retry.isVisible = false
        findViewById<TextView>(R.id.help).setText(R.string.setup_help)
        thread {
            val setup =
                try {
                    Provisioning.localIpAddress()?.let { CertificateSetup(it, filesDir.absolutePath) }
                } catch (_: Exception) {
                    null
                }
            runOnUiThread {
                when {
                    leaving || isFinishing -> setup?.close()
                    setup == null -> showRetry(R.string.setup_error)
                    else -> {
                        session = setup
                        checkSession()
                    }
                }
            }
        }
    }

    private fun showSetup(info: SetupInfo) {
        displayedCode = info.code
        findViewById<TextView>(R.id.address).text = info.url
        findViewById<TextView>(R.id.code).text = info.code.chunked(4).joinToString(" ")
        findViewById<TextView>(R.id.code_label).isVisible = true
        qr.setImageBitmap(qrBitmap(info))
        qr.isVisible = true
    }

    private fun checkSession() {
        val setup = session ?: return
        if (setup.finished()) {
            if (stopSetup()) {
                startActivity(Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP))
                finish()
            } else {
                showRetry(R.string.setup_closed)
            }
            return
        }
        val code = setup.code()
        if (code.isNotEmpty() && code != displayedCode) showSetup(setup.info())
        handler.postDelayed({ checkSession() }, 500L)
    }

    private fun showRetry(message: Int) {
        displayedCode = ""
        findViewById<TextView>(R.id.address).text = ""
        findViewById<TextView>(R.id.code).text = ""
        findViewById<TextView>(R.id.code_label).isVisible = false
        findViewById<TextView>(R.id.help).setText(message)
        qr.isVisible = false
        retry.isVisible = true
        retry.setOnClickListener { startSetup() }
        retry.requestFocus()
    }

    private fun stopSetup(): Boolean {
        val setup = session ?: return false
        session = null
        val installed = setup.cancel()
        thread { setup.close() }
        if (installed) {
            CastReceiverService.reloadCertificates(this)
            Toast.makeText(this, R.string.setup_done, Toast.LENGTH_SHORT).show()
        }
        return installed
    }

    override fun onPause() {
        leaving = true
        handler.removeCallbacksAndMessages(null)
        stopSetup()
        finish()
        super.onPause()
    }

    private fun qrBitmap(info: SetupInfo): Bitmap {
        val size = info.width.toInt()
        val pixels = IntArray(size * size) { if (info.modules[it].toInt() == 1) Color.BLACK else Color.WHITE }
        val bitmap = Bitmap.createBitmap(pixels, size, size, Bitmap.Config.ARGB_8888)
        return bitmap.scale(size * 10, size * 10, filter = false)
    }

    companion object {
        const val INVALID_CERTS = "invalid_certs"
    }
}
