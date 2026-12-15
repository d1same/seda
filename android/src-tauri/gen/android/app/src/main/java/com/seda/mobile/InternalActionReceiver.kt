package com.seda.mobile

import android.Manifest
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import androidx.core.content.ContextCompat
import java.io.File

/**
 * Non-exported receiver triggered ONLY by Seda's own notification PendingIntent to start recording
 * when Android 15 blocked direct background start. Prevents third-party apps from triggering
 * microphone recording via exported MainActivity (A-HIGH-3).
 */
class InternalActionReceiver : BroadcastReceiver() {
    companion object {
        const val ACTION_START_FROM_NOTIF = "com.seda.mobile.INTERNAL_START_REC"
        const val ACTION_SPLIT_CALL = "com.seda.mobile.INTERNAL_SPLIT_CALL"
    }

    override fun onReceive(context: Context, intent: Intent?) {
        when (intent?.action) {
            ACTION_START_FROM_NOTIF -> {
                if (!RecordingService.running.get() &&
                    ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
                ) {
                    val dir = File(context.cacheDir, "live")
                    dir.mkdirs()
                    val out = File(dir, "call-${System.currentTimeMillis()}.wav").absolutePath
                    CallAccessibilityService.startCallRecording(context, out, "Phone call")
                }
                val open = Intent(context, MainActivity::class.java).apply {
                    flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
                }
                context.startActivity(open)
            }
            ACTION_SPLIT_CALL -> {
                if (!RecordingService.running.get()) return
                if (ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) return
                val pending = goAsync()
                Thread {
                    try {
                        SedaLog.log(context, "New call split tapped: finalizing current call recording")
                        RecordingService.requestStop()
                        val deadline = System.currentTimeMillis() + 3500L
                        while (!RecordingService.finalized.get() && System.currentTimeMillis() < deadline) {
                            Thread.sleep(60)
                        }
                        val dir = File(context.cacheDir, "live")
                        dir.mkdirs()
                        val out = File(dir, "call-${System.currentTimeMillis()}.wav").absolutePath
                        val started = CallAccessibilityService.startCallRecording(context, out, "Phone call")
                        SedaLog.log(context, "New call split started fresh recording -> $started ($out)")
                    } catch (e: Exception) {
                        SedaLog.log(context, "New call split failed: ${e.message}")
                    } finally {
                        pending.finish()
                    }
                }.start()
            }
        }
    }
}
