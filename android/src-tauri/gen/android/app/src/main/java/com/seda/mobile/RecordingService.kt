package com.seda.mobile

import android.Manifest
import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.MediaRecorder
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.telephony.TelephonyManager
import androidx.core.content.ContextCompat
import java.io.BufferedOutputStream
import java.io.File
import java.io.FileOutputStream
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.abs
import kotlin.math.sqrt

/**
 * Foreground microphone recording service so Seda keeps recording reliably even when the screen
 * locks, the phone folds/unfolds, or the user switches apps. Writes 16 kHz mono 16-bit PCM WAV.
 */
class RecordingService : Service() {
    companion object {
        const val ACTION_START = "com.seda.mobile.START_REC"
        const val ACTION_STOP = "com.seda.mobile.STOP_REC"
        const val EXTRA_OUT_PATH = "out_path"
        const val EXTRA_AUTO_CALL = "auto_call"
        const val EXTRA_CALL_LABEL = "call_label"
        private const val CHANNEL_ID = "seda_recording"
        private const val NOTIF_ID = 4101
        private const val SAMPLE_RATE = 16_000

        val running = AtomicBoolean(false)
        val finalized = AtomicBoolean(true)
        val silenced = AtomicBoolean(false)
        val autoCall = AtomicBoolean(false)
        val levelBits = AtomicInteger(0)
        val peakBits = AtomicInteger(0)
        val startedMs = AtomicLong(0L)
        private val sessionGen = AtomicLong(0L)
        @Volatile var currentFilePath: String = ""
        @Volatile var lastFinishedPath: String = ""
        @Volatile var lastError: String = ""
        @Volatile private var activeRecorder: AudioRecord? = null

        fun requestStop() {
            running.set(false)
            // Unblock AudioRecord.read() immediately on OEM audio HALs so finalization finishes in < 100 ms.
            try { activeRecorder?.stop() } catch (_: Exception) {}
        }

        private val queueLock = Any()

        /** Append a finished auto-recorded call WAV to the FIFO queue so back-to-back or split calls never overwrite each other. */
        fun enqueuePendingAutoRec(context: Context, path: String, label: String, peak: Float, ts: Long) {
            synchronized(queueLock) {
                val prefs = context.getSharedPreferences("seda_prefs", Context.MODE_PRIVATE)
                val arr = try {
                    org.json.JSONArray(prefs.getString("pending_auto_wavs", "[]") ?: "[]")
                } catch (_: Exception) {
                    org.json.JSONArray()
                }
                val item = org.json.JSONObject()
                    .put("path", path)
                    .put("label", label)
                    .put("peak", peak.toDouble())
                    .put("ts", ts)
                arr.put(item)
                // Keep at most the 10 most recent pending recordings.
                val trimmed = org.json.JSONArray()
                val start = (arr.length() - 10).coerceAtLeast(0)
                for (i in start until arr.length()) {
                    trimmed.put(arr.get(i))
                }
                prefs.edit()
                    .putString("pending_auto_wavs", trimmed.toString())
                    .remove("pending_auto_wav")
                    .apply()
            }
        }

        /** Pop the oldest queued auto-recorded WAV under `queueLock` so UI drain never races enqueue. */
        fun popPendingAutoRec(context: Context): String {
            synchronized(queueLock) {
                val prefs = context.getSharedPreferences("seda_prefs", Context.MODE_PRIVATE)
                val rawQueue = prefs.getString("pending_auto_wavs", null)
                if (!rawQueue.isNullOrBlank()) {
                    try {
                        val arr = org.json.JSONArray(rawQueue)
                        var popped: org.json.JSONObject? = null
                        val rest = org.json.JSONArray()
                        for (i in 0 until arr.length()) {
                            val obj = arr.optJSONObject(i) ?: continue
                            val p = obj.optString("path", "")
                            if (p.isNotBlank() && File(p).let { it.exists() && it.length() > 44 }) {
                                if (popped == null) popped = obj else rest.put(obj)
                            }
                        }
                        prefs.edit().putString("pending_auto_wavs", rest.toString()).apply()
                        if (popped != null) return popped.toString()
                    } catch (_: Exception) {
                        prefs.edit().remove("pending_auto_wavs").apply()
                    }
                }
                // Legacy single-slot fallback for upgrades.
                val path = prefs.getString("pending_auto_wav", null) ?: return ""
                val peak = prefs.getFloat("pending_auto_peak", 0f)
                val ts = prefs.getLong("pending_auto_ts", 0L)
                val label = prefs.getString("pending_auto_label", null) ?: ""
                prefs.edit()
                    .remove("pending_auto_wav")
                    .remove("pending_auto_peak")
                    .remove("pending_auto_ts")
                    .remove("pending_auto_label")
                    .apply()
                val f = File(path)
                if (!f.exists() || f.length() <= 44) return ""
                return org.json.JSONObject()
                    .put("path", path)
                    .put("peak", peak.toDouble())
                    .put("ts", ts)
                    .put("label", label)
                    .toString()
            }
        }

        /** Return all currently queued auto-rec WAV file paths so stale-cache cleanup never deletes unimported calls. */
        fun pendingAutoRecPaths(context: Context): Set<String> {
            synchronized(queueLock) {
                val out = HashSet<String>()
                val prefs = context.getSharedPreferences("seda_prefs", Context.MODE_PRIVATE)
                val rawQueue = prefs.getString("pending_auto_wavs", null)
                if (!rawQueue.isNullOrBlank()) {
                    try {
                        val arr = org.json.JSONArray(rawQueue)
                        for (i in 0 until arr.length()) {
                            val p = arr.optJSONObject(i)?.optString("path", "") ?: ""
                            if (p.isNotBlank()) out.add(p)
                        }
                    } catch (_: Exception) {}
                }
                val legacy = prefs.getString("pending_auto_wav", null)
                if (!legacy.isNullOrBlank()) out.add(legacy)
                return out
            }
        }
    }

    private var worker: Thread? = null
    private val wakeLockLock = Any()
    private var wakeLock: PowerManager.WakeLock? = null

    private fun acquireWakeLock() {
        synchronized(wakeLockLock) {
            if (wakeLock?.isHeld == true) return
            val pm = getSystemService(PowerManager::class.java) ?: return
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "seda:record").apply {
                setReferenceCounted(false)
                acquire(3 * 60 * 60 * 1000L) // 3-hour hard safety cap
            }
        }
    }

    private fun releaseWakeLock() {
        synchronized(wakeLockLock) {
            try {
                if (wakeLock?.isHeld == true) wakeLock?.release()
            } catch (_: Exception) {}
            wakeLock = null
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_START -> {
                val path = intent.getStringExtra(EXTRA_OUT_PATH) ?: return START_NOT_STICKY
                val isAuto = intent.getBooleanExtra(EXTRA_AUTO_CALL, false)
                val label = intent.getStringExtra(EXTRA_CALL_LABEL) ?: "Phone call"
                startRec(path, isAuto, label, startId)
            }
            ACTION_STOP -> requestStop()
        }
        return START_NOT_STICKY
    }

    private fun ensureChannel() {
        val nm = getSystemService(NotificationManager::class.java) ?: return
        if (nm.getNotificationChannel(CHANNEL_ID) == null) {
            val ch = NotificationChannel(CHANNEL_ID, "Call & Meeting Recording", NotificationManager.IMPORTANCE_LOW).apply {
                description = "Active while Seda is recording audio for notes"
                setShowBadge(false)
            }
            nm.createNotificationChannel(ch)
        }
    }

    private fun buildNotification(isAuto: Boolean, label: String): Notification {
        ensureChannel()
        val openIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val pi = PendingIntent.getActivity(this, 0, openIntent, PendingIntent.FLAG_IMMUTABLE)
        val builder = Notification.Builder(this, CHANNEL_ID)
            .setContentTitle(if (isAuto) "Seda is recording $label" else "Seda is recording")
            .setContentText(if (isAuto) "Tap \"New call\" if you switch to a second call" else "Tap to open live notes")
            .setSmallIcon(R.mipmap.ic_launcher)
            .setOngoing(true)
            .setContentIntent(pi)
        if (isAuto) {
            val splitIntent = Intent(this, InternalActionReceiver::class.java).apply {
                action = InternalActionReceiver.ACTION_SPLIT_CALL
            }
            val splitPi = PendingIntent.getBroadcast(
                this,
                4106,
                splitIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            )
            builder.addAction(
                Notification.Action.Builder(null, "New call", splitPi).build()
            )
        }
        return builder.build()
    }

    private fun candidateSources(isAuto: Boolean): IntArray {
        val am = getSystemService(AudioManager::class.java)
        val inCall = isAuto || (am != null && (am.mode == AudioManager.MODE_IN_CALL || am.mode == AudioManager.MODE_IN_COMMUNICATION))
        // On Android 10-15, VOICE_RECOGNITION is exempted from call silencing when Accessibility is
        // active and often stays cleanest during calls; keep VOICE_COMMUNICATION and MIC as fallbacks.
        return if (inCall) {
            intArrayOf(
                MediaRecorder.AudioSource.VOICE_RECOGNITION,
                MediaRecorder.AudioSource.VOICE_COMMUNICATION,
                MediaRecorder.AudioSource.MIC
            )
        } else {
            intArrayOf(
                MediaRecorder.AudioSource.MIC,
                MediaRecorder.AudioSource.VOICE_RECOGNITION,
                MediaRecorder.AudioSource.VOICE_COMMUNICATION
            )
        }
    }

    private fun sourceName(src: Int): String = when (src) {
        MediaRecorder.AudioSource.VOICE_RECOGNITION -> "VOICE_RECOGNITION"
        MediaRecorder.AudioSource.VOICE_COMMUNICATION -> "VOICE_COMMUNICATION"
        MediaRecorder.AudioSource.MIC -> "MIC"
        else -> src.toString()
    }

    @SuppressLint("MissingPermission")
    private fun openAudioRecord(sources: IntArray, startIdx: Int, bufSize: Int): Pair<AudioRecord, Int>? {
        for (offset in sources.indices) {
            val idx = (startIdx + offset) % sources.size
            val src = sources[idx]
            try {
                val rec = AudioRecord(
                    src,
                    SAMPLE_RATE,
                    AudioFormat.CHANNEL_IN_MONO,
                    AudioFormat.ENCODING_PCM_16BIT,
                    bufSize
                )
                if (rec.state == AudioRecord.STATE_INITIALIZED) {
                    return Pair(rec, idx)
                }
                rec.release()
            } catch (_: Exception) {}
        }
        return null
    }

    @SuppressLint("MissingPermission")
    private fun startRec(path: String, isAuto: Boolean, label: String = "Phone call", startId: Int) {
        if (running.getAndSet(true)) return
        val mySession = sessionGen.incrementAndGet()
        finalized.set(false)
        silenced.set(false)
        autoCall.set(isAuto)
        peakBits.set(0)
        levelBits.set(0)
        lastError = ""
        currentFilePath = path
        lastFinishedPath = ""
        startedMs.set(System.currentTimeMillis())

        val notif = buildNotification(isAuto, label)
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE)
            } else {
                startForeground(NOTIF_ID, notif)
            }
        } catch (e: Exception) {
            // Android 14/15 throws SecurityException if a background microphone FGS is blocked
            // (e.g. AccessibilityService not bound yet). Reset state cleanly so future calls work,
            // log the exact reason, and show the 1-tap fallback notification.
            lastError = "Background recording blocked: ${e.message}"
            SedaLog.log(this, "RecordingService startForeground failed: ${e.javaClass.simpleName}: ${e.message}")
            running.set(false)
            autoCall.set(false)
            finalized.set(true)
            if (isAuto) {
                CallReceiver.postTapToRecord(this)
            }
            if (sessionGen.get() == mySession) {
                stopSelf(startId)
            }
            return
        }
        acquireWakeLock()
        SedaLog.log(this, "RecordingService started (auto=$isAuto, label=$label, a11y=${CallAccessibilityService.connected.get()})")

        val outFile = File(path)
        outFile.parentFile?.mkdirs()

        worker = Thread {
            val minBuf = AudioRecord.getMinBufferSize(
                SAMPLE_RATE,
                AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT
            ).coerceAtLeast(SAMPLE_RATE / 2)
            val recBufSize = minBuf * 2
            val sources = candidateSources(isAuto)
            val opened = openAudioRecord(sources, 0, recBufSize)
            if (opened == null) {
                lastError = "Could not initialize Android microphone"
                SedaLog.log(this, "RecordingService failed: AudioRecord init returned null")
                running.set(false)
                autoCall.set(false)
                releaseWakeLock()
                finalized.set(true)
                if (sessionGen.get() == mySession) {
                    stopForeground(STOP_FOREGROUND_REMOVE)
                    stopSelf(startId)
                }
                return@Thread
            }

            var recorder = opened.first
            activeRecorder = recorder
            var sourceIdx = opened.second
            var recoveryAttempts = 0
            SedaLog.log(this, "RecordingService source=${sourceName(sources[sourceIdx])}")

            var totalBytes = 0L
            var maxPeak = 0f
            var zeroChunks = 0
            var readErrors = 0
            var lastWatchdogCheckMs = System.currentTimeMillis()
            var callIdleSinceMs = 0L
            var stoppedByWatchdog = false
            var fos: BufferedOutputStream? = null
            try {
                fos = BufferedOutputStream(FileOutputStream(outFile), 32768)
                fos.write(ByteArray(44))
                val buf = ByteArray(3200) // 100 ms chunks at 16 kHz mono 16-bit
                val maxRecordingBytes = SAMPLE_RATE.toLong() * 2L * 60L * 180L // 3-hour safety cap
                recorder.startRecording()
                while (running.get()) {
                    val n = recorder.read(buf, 0, buf.size)
                    if (n > 0) {
                        readErrors = 0
                        fos.write(buf, 0, n)
                        totalBytes += n
                        if (totalBytes >= maxRecordingBytes) {
                            SedaLog.log(this, "RecordingService reached 3-hour safety cap -> auto-stopping")
                            stoppedByWatchdog = true
                            running.set(false)
                            break
                        }
                        var sumSq = 0.0
                        var chunkPeak = 0f
                        val count = n / 2
                        for (i in 0 until count) {
                            val lo = buf[i * 2].toInt() and 0xFF
                            val hi = buf[i * 2 + 1].toInt()
                            val sample = ((hi shl 8) or lo).toShort().toFloat() / 32768f
                            val a = abs(sample)
                            if (a > chunkPeak) chunkPeak = a
                            sumSq += sample * sample
                        }
                        if (chunkPeak > maxPeak) {
                            maxPeak = chunkPeak
                            peakBits.set(java.lang.Float.floatToRawIntBits(maxPeak))
                        }
                        if (chunkPeak < 0.0001f) {
                            zeroChunks++
                        } else {
                            zeroChunks = 0
                        }
                        var isSilenced = false
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                            try {
                                isSilenced = recorder.activeRecordingConfiguration?.isClientSilenced == true
                            } catch (_: Exception) {}
                        }
                        if (!isSilenced && zeroChunks >= 25) {
                            // 2.5 seconds of literal all-zero PCM usually means Android OS muted the mic
                            isSilenced = true
                        }
                        silenced.set(isSilenced)

                        // Auto-recover if Android muted the active AudioSource during a call (e.g. Bluetooth/route flip).
                        if (isSilenced && zeroChunks >= 25 && recoveryAttempts < sources.size - 1) {
                            recoveryAttempts++
                            val nextIdx = (sourceIdx + 1) % sources.size
                            SedaLog.log(this, "RecordingService silenced on ${sourceName(sources[sourceIdx])}; trying ${sourceName(sources[nextIdx])}")
                            try { recorder.stop() } catch (_: Exception) {}
                            try { recorder.release() } catch (_: Exception) {}
                            val retry = openAudioRecord(sources, nextIdx, recBufSize)
                            if (retry != null) {
                                recorder = retry.first
                                activeRecorder = recorder
                                sourceIdx = retry.second
                                zeroChunks = 0
                                recorder.startRecording()
                                SedaLog.log(this, "RecordingService switched to ${sourceName(sources[sourceIdx])}")
                                continue
                            } else {
                                break
                            }
                        }

                        val rms = sqrt(sumSq / count.coerceAtLeast(1)).toFloat()
                        val level = sqrt((rms * 4f).coerceIn(0f, 1f))
                        levelBits.set(java.lang.Float.floatToRawIntBits(level))
                    } else if (n == 0) {
                        try { Thread.sleep(20) } catch (_: InterruptedException) { break }
                    } else {
                        readErrors++
                        if (!running.get() || readErrors >= 5) {
                            if (running.get()) lastError = "Microphone read error ($n)"
                            break
                        }
                        try { Thread.sleep(40) } catch (_: InterruptedException) { break }
                    }

                    // Built-in auto-stop watchdog: if CallReceiver or AudioManager.OnModeChangedListener
                    // missed hang-up (common on OEM battery savers / VoLTE / Bluetooth disconnect),
                    // check real telephony + AudioManager mode every 1 s after a 5 s settle window and
                    // stop cleanly once both stay IDLE/NORMAL for 4 consecutive seconds.
                    if (isAuto && running.get()) {
                        val now = System.currentTimeMillis()
                        if (now - startedMs.get() >= 5_000L && now - lastWatchdogCheckMs >= 1_000L) {
                            lastWatchdogCheckMs = now
                            if (isAnyCallActive()) {
                                callIdleSinceMs = 0L
                            } else {
                                if (callIdleSinceMs == 0L) {
                                    callIdleSinceMs = now
                                } else if (now - callIdleSinceMs >= 4_000L) {
                                    SedaLog.log(this, "RecordingService watchdog: call ended (IDLE/NORMAL for 4s) -> auto-stopping")
                                    stoppedByWatchdog = true
                                    running.set(false)
                                    break
                                }
                            }
                        }
                    }
                }
                activeRecorder = null
                try { recorder.stop() } catch (_: Exception) {}
                fos.flush()
                fos.close()
                fos = null
                if (totalBytes > 0) {
                    AudioDecoder.writeWavHeader(outFile, totalBytes, SAMPLE_RATE, 1, 16)
                    lastFinishedPath = outFile.absolutePath
                } else {
                    lastError = "No audio frames were captured by Android"
                }
            } catch (e: Exception) {
                lastError = e.message ?: "Recording failed"
                running.set(false)
            } finally {
                try { fos?.flush() } catch (_: Exception) {}
                try { fos?.close() } catch (_: Exception) {}
                activeRecorder = null
                running.set(false)
                levelBits.set(0)
                try { recorder.stop() } catch (_: Exception) {}
                try { recorder.release() } catch (_: Exception) {}

                // Enqueue the finished call and clear state BEFORE signalling `finalized = true`
                // so CallReceiver / InternalActionReceiver / MainActivity always see the queued WAV.
                if (isAuto && lastFinishedPath.isNotBlank()) {
                    enqueuePendingAutoRec(this, lastFinishedPath, label, maxPeak, System.currentTimeMillis())
                }
                SedaLog.log(
                    this,
                    "RecordingService finished (auto=$isAuto, watchdog=$stoppedByWatchdog, bytes=$totalBytes, peak=%.4f, silenced=${silenced.get()}, err=$lastError)".format(maxPeak)
                )
                autoCall.set(false)
                releaseWakeLock()
                finalized.set(true)

                if (stoppedByWatchdog) {
                    val prefs = getSharedPreferences("seda_prefs", Context.MODE_PRIVATE)
                    prefs.edit()
                        .putString("last_call_state", TelephonyManager.EXTRA_STATE_IDLE)
                        .putBoolean("pending_call_scan", true)
                        .apply()
                    val act = MainActivity.activeInstance?.get()
                    if (act != null && !act.isFinishing && !act.isDestroyed) {
                        act.notifyCallEnded()
                    } else {
                        notifyAutoStopped(label)
                    }
                }
                // Only tear down the foreground service if a newer recording session (e.g. "New call" split)
                // hasn't already started on this Service instance.
                if (sessionGen.get() == mySession) {
                    stopForeground(STOP_FOREGROUND_REMOVE)
                    stopSelf(startId)
                }
            }
        }.apply {
            name = "seda-recorder"
            start()
        }
    }

    @Suppress("DEPRECATION")
    private fun isAnyCallActive(): Boolean {
        val am = getSystemService(AudioManager::class.java)
        if (am != null) {
            val m = am.mode
            if (m == AudioManager.MODE_IN_CALL || m == AudioManager.MODE_IN_COMMUNICATION || m == AudioManager.MODE_RINGTONE) {
                return true
            }
        }
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.READ_PHONE_STATE) == PackageManager.PERMISSION_GRANTED) {
            val tm = getSystemService(TelephonyManager::class.java)
            if (tm != null && tm.callState != TelephonyManager.CALL_STATE_IDLE) {
                return true
            }
        }
        return false
    }

    private fun notifyAutoStopped(titleLabel: String) {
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
        val pi = PendingIntent.getActivity(this, 4107, openIntent, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE)
        val notif = Notification.Builder(this, chId)
            .setContentTitle("$titleLabel finished")
            .setContentText("Tap to open Seda and view your call notes.")
            .setSmallIcon(R.mipmap.ic_launcher)
            .setAutoCancel(true)
            .setContentIntent(pi)
            .build()
        nm.notify(4107, notif)
    }

    override fun onDestroy() {
        requestStop()
        try { worker?.join(500) } catch (_: Exception) {}
        worker = null
        releaseWakeLock()
        super.onDestroy()
    }
}
