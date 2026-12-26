package io.dexd.dex_mobile

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.PowerManager
import android.system.Os
import android.util.Log

/**
 * Keeps the app running while a swap has something to do, so that it goes on with the screen off. The swap engine itself
 * runs in the Rust core, in this same process; this service only stops Android from ending it, and ends itself when there
 * is nothing left to do. A swap that only waits for its refund time does not count: other dexds hold the refund.
 *
 * Nothing depends on this for safety. The phone locks first, so it can be switched off or killed at any moment.
 */
class SwapService : Service() {
    companion object {
        private const val TAG = "dexd"
        private const val CHANNEL = "swaps"
        private const val NOTE = 1
        private const val NOTE_ENDED = 2
        private const val LOOK_EVERY_MS = 15_000L
        /** Long enough for a slow swap; renewed while one is running. */
        private const val AWAKE_MS = 10 * 60_000L
        private const val PREFS = "swap_service"

        fun start(context: Context, network: String, testNet: String) {
            context.getSharedPreferences(PREFS, MODE_PRIVATE).edit().putString("network", network).putString("test_net", testNet).apply()
            try {
                val intent = Intent(context, SwapService::class.java)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) context.startForegroundService(intent) else context.startService(intent)
            } catch (e: IllegalStateException) {
                // the app went to the background at this very moment: it is started again when the app is next opened
                Log.w(TAG, "the swap service could not be started", e)
            }
        }
    }

    private external fun inProgress(): Int
    private external fun resume()
    /** Our own offers: how many are up, or as a negative number how many are hidden because the wallet is locked. */
    private external fun offers(): Int

    private lateinit var worker: HandlerThread
    private lateinit var handler: Handler
    private var awake: PowerManager.WakeLock? = null
    private var looking = false
    private var said = ""
    private var hadSwap = false

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        System.loadLibrary("dex_mobile")
        worker = HandlerThread("swap-service").also { it.start() }
        handler = Handler(worker.looper)
        val notes = getSystemService(NotificationManager::class.java)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            notes.createNotificationChannel(NotificationChannel(CHANNEL, "Swaps and offers", NotificationManager.IMPORTANCE_LOW))
        }
        val note = note("dexd is running", "Keeping your swap or offer going.", true)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            startForeground(NOTE, note, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        } else {
            startForeground(NOTE, note)
        }
        awake = getSystemService(PowerManager::class.java).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "dexd:swap").apply { setReferenceCounted(false) }
    }

    /** With no intent, Android has restarted the service after ending the app: the core has to be started here. */
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (!looking) {
            looking = true
            handler.post {
                if (intent == null) takeUpAgain()
                look()
            }
        }
        return START_STICKY
    }

    private fun takeUpAgain() {
        val prefs = getSharedPreferences(PREFS, MODE_PRIVATE)
        Os.setenv("DEXD_DIR", filesDir.absolutePath, true)
        Os.setenv("DEXD_NETWORK", prefs.getString("network", "").orEmpty(), true)
        Os.setenv("DEXD_TEST_NET", prefs.getString("test_net", "").orEmpty(), true)
        resume()
    }

    private fun look() {
        val swaps = inProgress()
        val offers = offers()
        if (swaps > 0 || offers > 0) {
            awake?.acquire(AWAKE_MS)
            say(swaps, offers)
            handler.postDelayed(::look, LOOK_EVERY_MS)
            return
        }
        val notes = getSystemService(NotificationManager::class.java)
        if (offers < 0) {
            notes.notify(NOTE_ENDED, note("Your offers are hidden", "Open dexd and unlock your wallet to put them back up.", false))
        } else if (hadSwap) {
            notes.notify(NOTE_ENDED, note("Your swap needs nothing more now", "Open dexd to see how it went.", false))
        }
        awake?.release()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            stopForeground(STOP_FOREGROUND_REMOVE)
        } else {
            @Suppress("DEPRECATION")
            stopForeground(true)
        }
        stopSelf()
    }

    /** Says what the phone is being kept awake for, when that changes. */
    private fun say(swaps: Int, offers: Int) {
        if (swaps > 0) hadSwap = true
        val up = if (offers == 1) "Your offer is up" else "Your $offers offers are up"
        val (title, text) = if (swaps > 0) {
            "Swap in progress" to "You can turn the screen off. Keep the phone on so that it can finish."
        } else {
            up to "Keep the phone on and online so that people can take ${if (offers == 1) "it" else "them"}."
        }
        if (title == said) return
        said = title
        getSystemService(NotificationManager::class.java).notify(NOTE, note(title, text, true))
    }

    private fun note(title: String, text: String, ongoing: Boolean): Notification {
        val open = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        @Suppress("DEPRECATION")
        val b = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) Notification.Builder(this, CHANNEL) else Notification.Builder(this)
        return b.setSmallIcon(R.drawable.ic_swap).setContentTitle(title).setContentText(text).setContentIntent(open).setOngoing(ongoing).setAutoCancel(!ongoing).build()
    }

    override fun onDestroy() {
        awake?.let { if (it.isHeld) it.release() }
        worker.quitSafely()
        super.onDestroy()
    }
}
