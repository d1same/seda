package com.seda.mobile

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import androidx.core.content.ContextCompat

/**
 * Foreground service + PARTIAL_WAKE_LOCK held while Whisper transcribes a recording or Gemma writes
 * structured notes, preventing OEM power savers / Android Doze from throttling CPU threads when the
 * screen locks or Seda moves to the background.
 */
class ProcessingService : Service() {
    companion object {
        const val ACTION_START = "com.seda.mobile.PROC_START"
        const val ACTION_UPDATE = "com.seda.mobile.PROC_UPDATE"
        const val ACTION_STOP = "com.seda.mobile.PROC_STOP"
        const val EXTRA_TEXT = "text"
        private const val CHANNEL_ID = "seda_processing"
        private const val NOTIF_ID = 4104

        fun start(context: Context, text: String) {
            val intent = Intent(context, ProcessingService::class.java).apply {
                action = ACTION_START
                putExtra(EXTRA_TEXT, text)
            }
            try {
                ContextCompat.startForegroundService(context, intent)
            } catch (_: Exception) {}
        }

        fun update(context: Context, text: String) {
            val intent = Intent(context, ProcessingService::class.java).apply {
                action = ACTION_UPDATE
                putExtra(EXTRA_TEXT, text)
            }
            try {
                context.startService(intent)
            } catch (_: Exception) {}
        }

        fun stop(context: Context) {
            try {
                context.stopService(Intent(context, ProcessingService::class.java))
            } catch (_: Exception) {}
        }
    }

    @Volatile private var foregrounded = false
    private var wakeLock: PowerManager.WakeLock? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_START -> {
                val text = intent.getStringExtra(EXTRA_TEXT) ?: "Transcribing call locally…"
                val notif = buildNotification(text)
                try {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                        startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
                    } else {
                        startForeground(NOTIF_ID, notif)
                    }
                    foregrounded = true
                    acquireLock()
                } catch (e: Exception) {
                    SedaLog.log(this, "ProcessingService startForeground failed: ${e.javaClass.simpleName}: ${e.message}")
                    foregrounded = false
                    releaseLock()
                    stopSelf(startId)
                }
            }
            ACTION_UPDATE -> {
                if (!foregrounded) return START_NOT_STICKY
                val text = intent.getStringExtra(EXTRA_TEXT) ?: return START_NOT_STICKY
                getSystemService(NotificationManager::class.java)?.notify(NOTIF_ID, buildNotification(text))
            }
            ACTION_STOP -> {
                foregrounded = false
                releaseLock()
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
            }
        }
        return START_NOT_STICKY
    }

    /** Required on Android 15 (targetSdk 35) for FOREGROUND_SERVICE_TYPE_DATA_SYNC to prevent crash on quota timeout. */
    override fun onTimeout(startId: Int, fgsType: Int) {
        SedaLog.log(this, "ProcessingService onTimeout(startId=$startId, fgsType=$fgsType) -> stopping gracefully")
        foregrounded = false
        releaseLock()
        try { stopForeground(STOP_FOREGROUND_REMOVE) } catch (_: Exception) {}
        stopSelf(startId)
    }

    private fun acquireLock() {
        if (wakeLock?.isHeld == true) return
        val pm = getSystemService(PowerManager::class.java) ?: return
        wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "seda:transcribe").apply {
            setReferenceCounted(false)
            acquire(30 * 60 * 1000L) // 30 min hard safety cap
        }
    }

    private fun releaseLock() {
        try {
            if (wakeLock?.isHeld == true) wakeLock?.release()
        } catch (_: Exception) {}
        wakeLock = null
    }

    private fun ensureChannel() {
        val nm = getSystemService(NotificationManager::class.java) ?: return
        if (nm.getNotificationChannel(CHANNEL_ID) == null) {
            val ch = NotificationChannel(CHANNEL_ID, "Local Transcription & Notes", NotificationManager.IMPORTANCE_LOW).apply {
                description = "Keeps local speech-to-text running at full speed while screen is off"
                setShowBadge(false)
            }
            nm.createNotificationChannel(ch)
        }
    }

    private fun buildNotification(text: String): Notification {
        ensureChannel()
        val openIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val pi = PendingIntent.getActivity(this, NOTIF_ID, openIntent, PendingIntent.FLAG_IMMUTABLE)
        return Notification.Builder(this, CHANNEL_ID)
            .setContentTitle("Seda AI")
            .setContentText(text)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setOngoing(true)
            .setContentIntent(pi)
            .build()
    }

    override fun onDestroy() {
        releaseLock()
        super.onDestroy()
    }
}
