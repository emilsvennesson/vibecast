package com.vibecast.receiver

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import uniffi.vibecast_ffi.LogLevel
import uniffi.vibecast_ffi.LogSink
import uniffi.vibecast_ffi.PlayerStartedInfo
import uniffi.vibecast_ffi.ReceiverHandle
import uniffi.vibecast_ffi.ReceiverObserver
import uniffi.vibecast_ffi.ServerConfig
import uniffi.vibecast_ffi.TxtEntry
import java.net.Inet4Address
import java.net.NetworkInterface
import java.net.SocketException
import java.util.concurrent.Executors

/**
 * `connectedDevice` foreground service hosting the vibecast server.
 *
 * Always-on by design: the service is started at boot, after app updates
 * ([BootReceiver]), and whenever the app is opened, and it restarts itself
 * with backoff if startup fails (e.g. certificates are not provisioned yet).
 * "Off" is force-stopping the app or uninstalling it.
 *
 * It owns the blocking [ReceiverHandle] lifecycle (driven off the main thread),
 * a [WifiManager.WifiLock] to keep the radio awake while serving, and — as the
 * [ReceiverObserver] — one `NsdManager` service registration **per player**
 * that registers over the bridge (re-registered on certificate rotation, torn
 * down when the player disconnects). The Rust core advertises nothing itself
 * (`advertise_mdns = false`); discovery is entirely this layer's job. As the
 * [LogSink] it also mirrors the Rust log stream into [ReceiverLog] for the
 * dashboard.
 */
class CastReceiverService :
    Service(),
    ReceiverObserver,
    LogSink {
    private val worker = Executors.newSingleThreadExecutor()

    // NsdManager dispatches its RegistrationListener via a Handler, so all NSD
    // operations must run on a Looper thread. The observer callbacks that drive
    // them arrive on Rust/Tokio worker threads, so marshal onto the main looper.
    private val mainHandler = Handler(Looper.getMainLooper())
    private lateinit var nsdManager: NsdManager

    // Written on the worker thread (startReceiver) and read on the main thread
    // (onDestroy); @Volatile gives the cross-thread visibility that would
    // otherwise be missing, so onDestroy never misses a started handle.
    @Volatile
    private var handle: ReceiverHandle? = null

    @Volatile
    private var wifiLock: WifiManager.WifiLock? = null

    // Set (on main) once the service is being destroyed; read anywhere so the
    // worker and late main-handler posts stop touching a torn-down service —
    // no new handle, no notification updates, no NSD re-registrations.
    @Volatile
    private var destroyed = false

    // Where players connect, shown on the dashboard; set once the bridge serves.
    @Volatile
    private var connectionHint: String = ""

    // Player names for the notification; refreshed on the main looper, read anywhere.
    @Volatile
    private var playerNames: List<String> = emptyList()

    // Start-retry backoff. Touched only on the worker thread (startReceiver).
    private var retryCount = 0
    private var pendingRetry: Runnable? = null

    // Per-player NSD registrations, keyed by player id. Touched only on the main
    // looper (registerPlayer / unregisterPlayer are always posted there).
    private val registrations = HashMap<String, PlayerRegistration>()

    private data class PlayerAdvertisement(
        val name: String,
        val instanceName: String,
        val castPort: Int,
    )

    private class PlayerRegistration(
        val listener: NsdManager.RegistrationListener,
        val advertisement: PlayerAdvertisement,
    )

    override fun onCreate() {
        super.onCreate()
        nsdManager = getSystemService(Context.NSD_SERVICE) as NsdManager
        createNotificationChannel()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(
        intent: Intent?,
        flags: Int,
        startId: Int,
    ): Int {
        // Reflect the current state (a re-open of the app must not reset the
        // live notification to "starting"); a fresh process defaults to that.
        startForegroundNotification(notificationText(ReceiverState.current))
        acquireWifiLock()
        worker.execute { startReceiver() }
        return START_STICKY
    }

    private fun startReceiver() {
        if (handle != null || destroyed) {
            cancelRetry()
            return
        }
        val certs = Provisioning.certsPath(this)
        if (certs == null) {
            scheduleRetry(
                CERT_RETRY_MS,
                ReceiverLifecycle.ERROR,
                "certs.json not provisioned; push it via adb (see README)",
            )
            return
        }
        val settings = Settings(this)
        val lanIp = localIpAddress()
        val config =
            ServerConfig(
                dataDir = filesDir.absolutePath,
                certsPath = certs,
                model = settings.model,
                bindHost = "0.0.0.0",
                playerPort = settings.playerPort,
                // Report this device's LAN address (bindHost is the wildcard, so
                // the Rust routing heuristic can't be trusted on a multi-interface
                // phone); null falls back to that heuristic.
                localIp = lanIp,
            )
        ReceiverState.update(
            ReceiverStatus(ReceiverLifecycle.STARTING, players = playerNames),
        )
        ReceiverLog.append("starting receiver (player bridge port ${settings.playerPort})")
        val newHandle = ReceiverHandle()
        handle = newHandle
        newHandle.setLogSink(this)
        try {
            newHandle.start(config, this)
            // start() is blocking; returning without error means the bridge is
            // listening. No Cast device exists until a player registers.
            retryCount = 0
            cancelRetry()
            val host = lanIp ?: "this tv"
            connectionHint = "$host:${settings.playerPort}"
            mainHandler.post { refreshRunningState() }
        } catch (error: Exception) {
            // Clear the handle so the `handle != null` guard above doesn't wedge
            // a later retry; the failed handle never started, so nothing to stop.
            handle = null
            newHandle.setLogSink(null)
            newHandle.close()
            val reason = error.message ?: error.toString()
            Log.e(TAG, "receiver start failed", error)
            val delay = nextBackoff()
            scheduleRetry(delay, ReceiverLifecycle.ERROR, "start failed ($reason)")
        }
    }

    // --- ReceiverObserver: invoked from Rust/Tokio worker threads ---

    override fun onPlayerStarted(started: PlayerStartedInfo) {
        mainHandler.post {
            registerPlayer(
                started.playerId,
                PlayerAdvertisement(
                    started.name,
                    started.instanceName,
                    started.castPort.toInt(),
                ),
                started.txt,
            )
            refreshRunningState()
        }
        Log.i(
            TAG,
            "player started: ${started.name} id=${started.playerId} cast=${started.castPort}",
        )
    }

    override fun onPlayerStopped(playerId: String) {
        mainHandler.post {
            unregisterPlayer(playerId)
            refreshRunningState()
        }
        Log.i(TAG, "player stopped: $playerId")
    }

    /** Reflect the running server + current player count in the state. */
    private fun refreshRunningState() {
        if (destroyed) return
        playerNames = registrations.values.map { it.advertisement.name }
        updateStatus(ReceiverLifecycle.RUNNING)
    }

    override fun onError(message: String) {
        ReceiverLog.append("receiver error: $message")
        updateStatus(ReceiverLifecycle.ERROR, message)
        Log.e(TAG, "receiver error: $message")
    }

    // --- LogSink: invoked from the Rust fan-out dispatcher thread ---

    override fun onLog(
        level: LogLevel,
        message: String,
    ) {
        // The formatted line already carries its level; keep it verbatim.
        ReceiverLog.append(message)
    }

    // --- Status plumbing ---

    private fun updateStatus(
        lifecycle: ReceiverLifecycle,
        detail: String = "",
    ) {
        val status = ReceiverStatus(lifecycle, detail, playerNames, connectionHint)
        ReceiverState.update(status)
        if (!destroyed) {
            startForegroundNotification(notificationText(status))
        }
    }

    private fun notificationText(status: ReceiverStatus): String =
        when (status.lifecycle) {
            ReceiverLifecycle.RUNNING ->
                if (status.players.isEmpty()) {
                    getString(R.string.notification_running)
                } else {
                    resources.getQuantityString(
                        R.plurals.notification_running_players,
                        status.players.size,
                        status.players.size,
                    )
                }
            // STOPPED is transient here: a fresh service is starting next.
            ReceiverLifecycle.STARTING, ReceiverLifecycle.STOPPED ->
                getString(R.string.notification_starting)
            ReceiverLifecycle.ERROR -> getString(R.string.notification_error)
        }

    // --- Start-retry backoff (worker thread only) ---

    private fun scheduleRetry(
        delayMs: Long,
        lifecycle: ReceiverLifecycle,
        detail: String,
    ) {
        updateStatus(lifecycle, detail)
        ReceiverLog.append("$detail; retrying in ${delayMs / 1000}s")
        cancelRetry()
        val retry =
            Runnable {
                if (!destroyed) {
                    worker.execute { startReceiver() }
                }
            }
        pendingRetry = retry
        mainHandler.postDelayed(retry, delayMs)
    }

    private fun cancelRetry() {
        pendingRetry?.let { mainHandler.removeCallbacks(it) }
        pendingRetry = null
    }

    private fun nextBackoff(): Long {
        val delay = RETRY_BASE_MS shl retryCount.coerceAtMost(4)
        retryCount += 1
        return delay.coerceAtMost(RETRY_MAX_MS)
    }

    // --- NsdManager registration (one service per player) ---

    private fun registerPlayer(
        playerId: String,
        advertisement: PlayerAdvertisement,
        txt: List<TxtEntry>,
    ) {
        // Re-registration (cert rotation): drop the previous registration first.
        unregisterPlayer(playerId)
        val info =
            NsdServiceInfo().apply {
                serviceName = advertisement.instanceName
                serviceType = SERVICE_TYPE
                setPort(advertisement.castPort)
                txt.forEach { entry -> setAttribute(entry.key, entry.value) }
            }
        val listener =
            object : NsdManager.RegistrationListener {
                override fun onServiceRegistered(info: NsdServiceInfo) {
                    // NsdManager may append " (2)" on a name clash; log the final name.
                    ReceiverLog.append("NSD registered as ${info.serviceName}")
                    Log.i(TAG, "NSD registered as ${info.serviceName}")
                }

                override fun onRegistrationFailed(
                    info: NsdServiceInfo,
                    errorCode: Int,
                ) {
                    Log.e(TAG, "NSD registration failed: $errorCode")
                    // Nothing is advertised for this player; stop counting it.
                    registrations.remove(playerId)
                    ReceiverLog.append("NSD registration failed ($errorCode)")
                    updateStatus(
                        ReceiverLifecycle.ERROR,
                        "NSD registration failed ($errorCode)",
                    )
                }

                override fun onServiceUnregistered(info: NsdServiceInfo) {
                    Log.i(TAG, "NSD unregistered")
                }

                override fun onUnregistrationFailed(
                    info: NsdServiceInfo,
                    errorCode: Int,
                ) {
                    Log.e(TAG, "NSD unregistration failed: $errorCode")
                }
            }
        registrations[playerId] = PlayerRegistration(listener, advertisement)
        nsdManager.registerService(info, NsdManager.PROTOCOL_DNS_SD, listener)
    }

    private fun unregisterPlayer(playerId: String) {
        registrations.remove(playerId)?.let { registration ->
            try {
                nsdManager.unregisterService(registration.listener)
            } catch (error: IllegalArgumentException) {
                Log.w(TAG, "NSD listener was not registered", error)
            }
        }
    }

    // --- Networking ---

    /**
     * This device's site-local IPv4 address, reported to senders as the eureka
     * `ip_address`. Returns `null` (letting the Rust core fall back to its
     * routed-interface heuristic) if none can be resolved.
     */
    private fun localIpAddress(): String? =
        try {
            NetworkInterface
                .getNetworkInterfaces()
                .asSequence()
                .filter { it.isUp && !it.isLoopback }
                .flatMap { it.inetAddresses.asSequence() }
                .filterIsInstance<Inet4Address>()
                .firstOrNull { it.isSiteLocalAddress }
                ?.hostAddress
        } catch (error: SocketException) {
            Log.w(TAG, "failed to resolve local IP; using core heuristic", error)
            null
        }

    // --- Wi-Fi lock ---

    @Suppress("DEPRECATION") // WIFI_MODE_FULL_HIGH_PERF is the documented choice for LAN servers.
    private fun acquireWifiLock() {
        if (wifiLock != null) return
        val wifi = applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
        wifiLock =
            wifi.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "vibecast:receiver").apply {
                setReferenceCounted(false)
                acquire()
            }
    }

    // --- Notification ---

    private fun createNotificationChannel() {
        val channel =
            NotificationChannel(
                CHANNEL_ID,
                getString(R.string.channel_name),
                NotificationManager.IMPORTANCE_LOW,
            )
        (getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager)
            .createNotificationChannel(channel)
    }

    private fun startForegroundNotification(text: String) {
        ServiceCompat.startForeground(
            this,
            NOTIFICATION_ID,
            buildNotification(text),
            foregroundServiceType(),
        )
    }

    private fun buildNotification(text: String) =
        NotificationCompat
            .Builder(this, CHANNEL_ID)
            .setContentTitle(getString(R.string.app_name))
            .setContentText(text)
            .setSmallIcon(R.drawable.ic_launcher)
            .setContentIntent(contentIntent())
            .setOngoing(true)
            .build()

    private fun contentIntent(): PendingIntent {
        val flags = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        return PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), flags)
    }

    private fun foregroundServiceType(): Int =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE
        } else {
            0
        }

    override fun onDestroy() {
        // Stop the worker and any late main-handler posts from touching a
        // torn-down service (new handles, notification updates, retries).
        destroyed = true
        mainHandler.removeCallbacksAndMessages(null)
        registrations.keys.toList().forEach { unregisterPlayer(it) }
        ReceiverState.update(
            ReceiverStatus(ReceiverLifecycle.STOPPED, players = emptyList()),
        )
        val stopping = handle
        handle = null
        val lock = wifiLock
        wifiLock = null
        worker.execute {
            try {
                stopping?.stop()
            } catch (error: Exception) {
                Log.e(TAG, "receiver stop failed", error)
            }
            stopping?.setLogSink(null)
            stopping?.close()
            // Release the Wi-Fi lock only after shutdown completes, so the radio
            // stays up for the receiver's cooperative teardown (clean TCP close,
            // app on_stop / DRM-release traffic). The stop task is the last word
            // on the worker: a final removal in case a racing status update
            // re-issued the notification after the main-thread teardown below.
            lock?.let { if (it.isHeld) it.release() }
            ServiceCompat.stopForeground(
                this@CastReceiverService,
                ServiceCompat.STOP_FOREGROUND_REMOVE,
            )
        }
        worker.shutdown()
        ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        super.onDestroy()
    }

    companion object {
        private const val TAG = "vibecast"
        private const val CHANNEL_ID = "vibecast_receiver"
        private const val NOTIFICATION_ID = 1
        private const val SERVICE_TYPE = "_googlecast._tcp"

        // Waiting for certificates pushed via adb: poll slowly.
        private const val CERT_RETRY_MS = 30_000L

        // Other start failures (e.g. port in use): 5s, 10s, 20s, 40s, then 60s.
        private const val RETRY_BASE_MS = 5_000L
        private const val RETRY_MAX_MS = 60_000L

        fun start(context: Context) {
            context.startForegroundService(Intent(context, CastReceiverService::class.java))
        }
    }
}
