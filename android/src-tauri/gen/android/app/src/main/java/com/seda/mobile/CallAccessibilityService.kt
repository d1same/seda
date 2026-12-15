package com.seda.mobile

import android.Manifest
import android.accessibilityservice.AccessibilityService
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.AudioManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.view.accessibility.AccessibilityEvent
import androidx.core.content.ContextCompat
import java.io.File
import java.lang.ref.WeakReference
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Minimal, privacy-preserving AccessibilityService (canRetrieveWindowContent=false).
 * On Android 10-15, holding an active AccessibilityService:
 * 1. Exempts AudioSource.VOICE_RECOGNITION from being muted by AudioPolicyService during active
 *    cellular and VoIP calls,
 * 2. Allows starting RecordingService cleanly from the background when a call connects, and
 * 3. Watches AudioManager.MODE_IN_COMMUNICATION (API 31+) to auto-record VoIP calls from
 *    WhatsApp, Telegram, Google Voice, Signal, Teams, Zoom, Meet, and Discord.
 */
class CallAccessibilityService : AccessibilityService() {
    companion object {
        val connected = AtomicBoolean(false)
        @Volatile var instance: WeakReference<CallAccessibilityService>? = null
        @Volatile var lastVoipLabel: String = "VoIP call"
        @Volatile var lastVoipPkgMs: Long = 0L

        private val VOIP_APPS = mapOf(
            "com.whatsapp" to "WhatsApp call",
            "com.whatsapp.w4b" to "WhatsApp Business call",
            "org.telegram.messenger" to "Telegram call",
            "org.telegram.messenger.web" to "Telegram call",
            "org.thunderdog.challegram" to "Telegram X call",
            "com.google.android.apps.googlevoice" to "Google Voice call",
            "org.thoughtcrime.securesms" to "Signal call",
            "com.microsoft.teams" to "Teams call",
            "us.zoom.videomeetings" to "Zoom call",
            "com.google.android.apps.tachyon" to "Google Meet call",
            "com.discord" to "Discord call"
        )

        fun startCallRecording(fallbackContext: Context, outPath: String, label: String = "Phone call"): Boolean {
            val ctx: Context = instance?.get() ?: fallbackContext
            val startIntent = Intent(ctx, RecordingService::class.java).apply {
                action = RecordingService.ACTION_START
                putExtra(RecordingService.EXTRA_OUT_PATH, outPath)
                putExtra(RecordingService.EXTRA_AUTO_CALL, true)
                putExtra(RecordingService.EXTRA_CALL_LABEL, label)
            }
            return try {
                ContextCompat.startForegroundService(ctx, startIntent)
                true
            } catch (e: Exception) {
                SedaLog.log(ctx, "startCallRecording failed: ${e.javaClass.simpleName}: ${e.message}")
                false
            }
        }
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private var activeAutoKind: String? = null // "cell" | "voip" | null
    private var pendingStopTask: Runnable? = null
    private var modeListener: Any? = null

    override fun onServiceConnected() {
        super.onServiceConnected()
        connected.set(true)
        instance = WeakReference(this)
        val prefs = getSharedPreferences("seda_prefs", Context.MODE_PRIVATE)
        if (!prefs.contains("auto_record_calls")) {
            prefs.edit().putBoolean("auto_record_calls", true).apply()
        }
        if (!prefs.contains("auto_record_voip")) {
            prefs.edit().putBoolean("auto_record_voip", true).apply()
        }
        val am = getSystemService(AudioManager::class.java)
        SedaLog.log(this, "CallAccessibilityService connected (audioMode=${am?.mode})")
        registerAudioModeWatcher()
        if (am != null && (am.mode == AudioManager.MODE_IN_CALL || am.mode == AudioManager.MODE_IN_COMMUNICATION)) {
            handleAudioMode(am.mode)
        }
    }

    private fun registerAudioModeWatcher() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
        unregisterAudioModeWatcher()
        val am = getSystemService(AudioManager::class.java) ?: return
        val listener = AudioManager.OnModeChangedListener { mode ->
            handleAudioMode(mode)
        }
        modeListener = listener
        try {
            // Dispatch onto mainExecutor so all audioMode transitions serialize cleanly with mainHandler.
            am.addOnModeChangedListener(mainExecutor, listener)
        } catch (e: Exception) {
            modeListener = null
            SedaLog.log(this, "addOnModeChangedListener failed: ${e.message}")
        }
    }

    private fun unregisterAudioModeWatcher() {
        pendingStopTask?.let { mainHandler.removeCallbacks(it) }
        pendingStopTask = null
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
        val am = getSystemService(AudioManager::class.java) ?: return
        val listener = modeListener as? AudioManager.OnModeChangedListener ?: return
        try {
            am.removeOnModeChangedListener(listener)
        } catch (_: Exception) {}
        modeListener = null
    }

    private fun handleAudioMode(mode: Int) {
        val prefs = getSharedPreferences("seda_prefs", Context.MODE_PRIVATE)
        val autoCell = prefs.getBoolean("auto_record_calls", true)
        val autoVoip = prefs.getBoolean("auto_record_voip", true)
        SedaLog.log(this, "audioMode -> $mode (autoCell=$autoCell, autoVoip=$autoVoip, active=$activeAutoKind, rec=${RecordingService.running.get()})")

        val recentVoip = lastVoipPkgMs > 0L && (System.currentTimeMillis() - lastVoipPkgMs) < 120_000L
        val isCell = mode == AudioManager.MODE_IN_CALL && autoCell
        val isVoip = mode == AudioManager.MODE_IN_COMMUNICATION && autoVoip && recentVoip
        if (isCell || isVoip) {
            pendingStopTask?.let { mainHandler.removeCallbacks(it) }
            pendingStopTask = null
            // Heal stale activeAutoKind if the prior recording already ended (via CallReceiver or manual Stop).
            if (!RecordingService.running.get()) {
                activeAutoKind = null
            }
            if (activeAutoKind != null || RecordingService.running.get()) return
            if (ContextCompat.checkSelfPermission(this, Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
                SedaLog.log(this, "audioMode call skipped: missing RECORD_AUDIO")
                return
            }
            activeAutoKind = if (isCell) "cell" else "voip"
            val label = if (isCell) {
                "Phone call"
            } else if (System.currentTimeMillis() - lastVoipPkgMs < 120_000L) {
                lastVoipLabel
            } else {
                "VoIP call"
            }
            val dir = File(cacheDir, "live")
            dir.mkdirs()
            val prefix = if (isCell) "call" else "voip"
            val out = File(dir, "$prefix-${System.currentTimeMillis()}.wav").absolutePath
            val started = startCallRecording(this, out, label)
            SedaLog.log(this, "CallAccessibilityService started $label ($prefix) -> $started")
            if (!started) {
                activeAutoKind = null
                CallReceiver.postTapToRecord(this)
            }
        } else if (
            mode == AudioManager.MODE_NORMAL &&
            (activeAutoKind != null || (RecordingService.running.get() && RecordingService.autoCall.get()))
        ) {
            // Debounce 2 seconds so brief Bluetooth/speaker audio-route flips don't split a call.
            // Works even when CallReceiver or a notification tap started the recording (activeAutoKind == null).
            pendingStopTask?.let { mainHandler.removeCallbacks(it) }
            val finishedKind = activeAutoKind ?: "cell"
            val task = Runnable {
                val am = getSystemService(AudioManager::class.java)
                if (am != null && (am.mode == AudioManager.MODE_IN_CALL || am.mode == AudioManager.MODE_IN_COMMUNICATION)) {
                    return@Runnable
                }
                activeAutoKind = null
                if (RecordingService.running.get() && RecordingService.autoCall.get()) {
                    SedaLog.log(this, "CallAccessibilityService: audioMode NORMAL -> stopping auto call recording")
                    RecordingService.requestStop()
                    Thread {
                        val deadline = System.currentTimeMillis() + 4500
                        while (!RecordingService.finalized.get() && System.currentTimeMillis() < deadline) {
                            Thread.sleep(80)
                        }
                        prefs.edit().putBoolean("pending_call_scan", true).apply()
                        val act = MainActivity.activeInstance?.get()
                        if (act != null && !act.isFinishing && !act.isDestroyed) {
                            act.notifyCallEnded()
                        } else {
                            notifyCallDone(if (finishedKind == "cell") "Phone call" else lastVoipLabel)
                        }
                    }.start()
                }
            }
            pendingStopTask = task
            mainHandler.postDelayed(task, 2000L)
        }
    }

    private fun notifyCallDone(titleLabel: String) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        val nm = getSystemService(NotificationManager::class.java) ?: return
        val chId = "seda_calls"
        if (nm.getNotificationChannel(chId) == null) {
            nm.createNotificationChannel(
                NotificationChannel(chId, "Phone Call Detection", NotificationManager.IMPORTANCE_HIGH)
            )
        }
        val openIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val pi = PendingIntent.getActivity(this, 4105, openIntent, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE)
        val notif = android.app.Notification.Builder(this, chId)
            .setContentTitle("$titleLabel finished")
            .setContentText("Tap to open Seda and view your call notes.")
            .setSmallIcon(R.mipmap.ic_launcher)
            .setAutoCancel(true)
            .setContentIntent(pi)
            .build()
        nm.notify(4105, notif)
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        // Only inspect the foreground package name against the known VoIP app allowlist to label
        // recordings cleanly (WhatsApp / Telegram / Google Voice). Never reads screen text.
        val pkg = event?.packageName?.toString() ?: return
        val label = VOIP_APPS[pkg] ?: return
        lastVoipLabel = label
        lastVoipPkgMs = System.currentTimeMillis()
    }

    override fun onInterrupt() {}

    override fun onUnbind(intent: Intent?): Boolean {
        SedaLog.log(this, "CallAccessibilityService unbound")
        unregisterAudioModeWatcher()
        connected.set(false)
        instance = null
        return super.onUnbind(intent)
    }

    override fun onDestroy() {
        SedaLog.log(this, "CallAccessibilityService destroyed")
        unregisterAudioModeWatcher()
        connected.set(false)
        instance = null
        super.onDestroy()
    }
}
