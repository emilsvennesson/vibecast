package com.vibecast.receiver

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/**
 * Starts the receiver service when the device boots and after the app is
 * updated, keeping vibecast always-on without manual launching.
 *
 * `BOOT_COMPLETED` is an exempt background start for the service's
 * `connectedDevice` foreground type (it is not on the Android 14/15
 * boot-restricted type list), so no foreground state is needed here.
 */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(
        context: Context,
        intent: Intent,
    ) {
        when (intent.action) {
            Intent.ACTION_BOOT_COMPLETED,
            Intent.ACTION_MY_PACKAGE_REPLACED,
            -> CastReceiverService.start(context)
        }
    }
}
