package com.seda.mobile

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.telephony.TelephonyManager
import androidx.core.content.ContextCompat
import java.io.File

/**
 * Watches Android phone call state transitions (OFFHOOK -> IDLE) so Seda can:
 * 1. Auto-start recording when a phone call begins (if enabled in Settings), and
 * 2. Automatically finalize + scan device call-recording folders as soon as the call hangs up,
 *    triggering hands-free transcription & structured call notes.
 */
class CallReceiver : BroadcastReceiver() {
    companion object {
        private const val CALL_CHANNEL_ID = "seda_calls"
        private const val NOTIF_TAP_RECORD = 4102
        private const val NOTIF_CALL_DONE = 4103

        fun postTapToRecord(context: Context) {
            CallReceiver().postNotification(
                context,
                NOTIF_TAP_RECORD,
                "Phone call active — tap to record",
                "Tap here to record, or enable Seda Call Recorder in Accessibility for hands-free recording.",
                startRecOnOpen = true
            )
        }
    }

    override fun onReceive(context: Context, intent: Intent?) {
        if (intent?.action != TelephonyManager.ACTION_PHONE_STATE_CHANGED) return
        val state = intent.getStringExtra(TelephonyManager.EXTRA_STATE) ?: return
        val prefs = context.getSharedPreferences("seda_prefs", Context.MODE_PRIVATE)
        val prev = prefs.getString("last_call_state", TelephonyManager.EXTRA_STATE_IDLE)
        // If OFFHOOK arrives while no recording is running (e.g. previous call state stuck on
        // OFFHOOK across a crash or phone reboot), never ignore it.
        val staleOffhook = state == TelephonyManager.EXTRA_STATE_OFFHOOK && !RecordingService.running.get()
        if (state == prev && !staleOffhook) return
        prefs.edit().putString("last_call_state", state).apply()

        val autoRecord = prefs.getBoolean("auto_record_calls", true)
        val hasMic = ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        SedaLog.log(
            context,
            "CallReceiver: $prev -> $state (auto=$autoRecord, mic=$hasMic, a11y=${CallAccessibilityService.connected.get()}, rec=${RecordingService.running.get()})"
        )

        when (state) {
            TelephonyManager.EXTRA_STATE_OFFHOOK -> {
                if (!autoRecord) return
                if (!hasMic || RecordingService.running.get()) return
                val dir = File(context.cacheDir, "live")
                dir.mkdirs()
                val out = File(dir, "call-${System.currentTimeMillis()}.wav").absolutePath
                val started = CallAccessibilityService.startCallRecording(context, out, "Phone call")
                SedaLog.log(context, "CallReceiver: OFFHOOK startCallRecording -> $started ($out)")
                if (!started) {
                    postTapToRecord(context)
                }
            }
            TelephonyManager.EXTRA_STATE_RINGING -> {
                if (prev == TelephonyManager.EXTRA_STATE_OFFHOOK && RecordingService.running.get()) {
                    SedaLog.log(context, "CallReceiver: call waiting detected during active recording")
                }
            }
            TelephonyManager.EXTRA_STATE_IDLE -> {
                val wasAuto = RecordingService.running.get() && RecordingService.autoCall.get()
                if (prev != TelephonyManager.EXTRA_STATE_OFFHOOK && !wasAuto) return
                clearNotification(context, NOTIF_TAP_RECORD)
                if (wasAuto) {
                    RecordingService.requestStop()
                }
                val pendingResult = goAsync()
                Thread {
                    try {
                        // Wait for RecordingService to finish writing WAV header AND Honor's built-in
                        // call recorder to flush Sounds/CallRecord.
                        val deadline = System.currentTimeMillis() + 3500
                        while (!RecordingService.finalized.get() && System.currentTimeMillis() < deadline) {
                            Thread.sleep(100)
                        }
                        Thread.sleep(2200)

                        prefs.edit().putBoolean("pending_call_scan", true).apply()
                        val act = MainActivity.activeInstance?.get()
                        if (act != null && !act.isFinishing && !act.isDestroyed) {
                            act.notifyCallEnded()
                        } else {
                            postNotification(
                                context,
                                NOTIF_CALL_DONE,
                                "Call finished — ready for notes",
                                "Tap to open Seda and view your call notes.",
                                startRecOnOpen = false
                            )
                        }
                    } catch (_: Exception) {
                    } finally {
                        pendingResult.finish()
                    }
                }.start()
            }
        }
    }

    private fun ensureChannel(context: Context) {
        val nm = context.getSystemService(NotificationManager::class.java) ?: return
        if (nm.getNotificationChannel(CALL_CHANNEL_ID) == null) {
            val ch = NotificationChannel(CALL_CHANNEL_ID, "Phone Call Detection", NotificationManager.IMPORTANCE_HIGH).apply {
                description = "Alerts when a phone call starts or ends for Seda call notes"
            }
            nm.createNotificationChannel(ch)
        }
    }

    private fun postNotification(
        context: Context,
        id: Int,
        title: String,
        body: String,
        startRecOnOpen: Boolean
    ) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        ensureChannel(context)
        val pi = if (startRecOnOpen) {
            val recIntent = Intent(context, InternalActionReceiver::class.java).apply {
                action = InternalActionReceiver.ACTION_START_FROM_NOTIF
            }
            PendingIntent.getBroadcast(
                context,
                id,
                recIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            )
        } else {
            val openIntent = Intent(context, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            }
            PendingIntent.getActivity(
                context,
                id,
                openIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            )
        }
        val notif = android.app.Notification.Builder(context, CALL_CHANNEL_ID)
            .setContentTitle(title)
            .setContentText(body)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setAutoCancel(true)
            .setContentIntent(pi)
            .build()
        context.getSystemService(NotificationManager::class.java)?.notify(id, notif)
    }

    private fun clearNotification(context: Context, id: Int) {
        context.getSystemService(NotificationManager::class.java)?.cancel(id)
    }
}
