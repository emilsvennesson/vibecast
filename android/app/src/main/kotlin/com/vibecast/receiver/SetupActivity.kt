package com.vibecast.receiver

import android.graphics.Bitmap
import android.graphics.Color
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.WindowManager
import android.widget.ImageView
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import androidx.core.graphics.scale
import uniffi.vibecast_ffi.CertificateSetup
import uniffi.vibecast_ffi.SetupInfo
import kotlin.concurrent.thread

/** A pairing session belongs to this visible screen, never to the always-on service. */
class SetupActivity : AppCompatActivity() {
    private val handler = Handler(Looper.getMainLooper())
    private var session: CertificateSetup? = null
    private var leaving = false
    private var setupExpired = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE or WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        setContentView(R.layout.activity_setup)
        findViewById<TextView>(R.id.cancel).setOnClickListener { finish() }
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
                    setup == null -> exit(R.string.setup_error)
                    else -> showSetup(setup)
                }
            }
        }
    }

    private fun showSetup(setup: CertificateSetup) {
        session = setup
        val info = setup.info()
        findViewById<TextView>(R.id.address).text = info.url
        findViewById<TextView>(R.id.code).text = getString(R.string.setup_code, info.code)
        findViewById<TextView>(R.id.fingerprint).text = info.fingerprint.chunked(32).joinToString("\n")
        findViewById<ImageView>(R.id.qr).setImageBitmap(qrBitmap(info))
        checkSession()
    }

    private fun checkSession() {
        val setup = session ?: return
        if (setup.finished()) {
            setupExpired = true
            finish()
        } else {
            handler.postDelayed({ checkSession() }, 500L)
        }
    }

    override fun onPause() {
        leaving = true
        handler.removeCallbacksAndMessages(null)
        session?.let { setup ->
            val installed = setup.cancel()
            thread { setup.close() }
            if (installed) {
                CastReceiverService.reloadCertificates(this)
                Toast.makeText(this, R.string.setup_done, Toast.LENGTH_SHORT).show()
            } else if (setupExpired) {
                Toast.makeText(this, R.string.setup_closed, Toast.LENGTH_LONG).show()
            }
        }
        session = null
        finish()
        super.onPause()
    }

    private fun exit(message: Int) {
        Toast.makeText(this, message, Toast.LENGTH_LONG).show()
        finish()
    }

    private fun qrBitmap(info: SetupInfo): Bitmap {
        val size = info.width.toInt()
        val pixels = IntArray(size * size) { if (info.modules[it].toInt() == 1) Color.BLACK else Color.WHITE }
        val bitmap = Bitmap.createBitmap(pixels, size, size, Bitmap.Config.ARGB_8888)
        return bitmap.scale(size * 10, size * 10, filter = false)
    }
}
