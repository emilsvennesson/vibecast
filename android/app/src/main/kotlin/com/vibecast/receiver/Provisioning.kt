package com.vibecast.receiver

import android.content.Context
import java.io.File
import java.net.Inet4Address
import java.net.NetworkInterface
import java.net.SocketException

object Provisioning {
    private const val CERTS_FILE = "certs.json"

    /** Absolute path to `certs.json` in the files dir, or null if not present. */
    fun certsPath(context: Context): String? {
        val file = File(context.filesDir, CERTS_FILE)
        return if (file.exists() && file.length() > 0) file.absolutePath else null
    }

    /**
     * This device's site-local IPv4 address, reported to senders as the eureka
     * `ip_address`. Returns `null` (letting the Rust core fall back to its
     * routed-interface heuristic) if none can be resolved.
     */
    fun localIpAddress(): String? =
        try {
            NetworkInterface
                .getNetworkInterfaces()
                .asSequence()
                .filter { it.isUp && !it.isLoopback }
                .flatMap { it.inetAddresses.asSequence() }
                .filterIsInstance<Inet4Address>()
                .firstOrNull { it.isSiteLocalAddress }
                ?.hostAddress
        } catch (_: SocketException) {
            null
        }
}
