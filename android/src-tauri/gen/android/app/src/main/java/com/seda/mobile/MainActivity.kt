package com.seda.mobile

import android.Manifest
import android.app.ActivityManager
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Environment
import android.os.PowerManager
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import android.provider.Settings
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.documentfile.provider.DocumentFile
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.lang.ref.WeakReference
import java.security.KeyStore
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.atomic.AtomicLong
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

class MainActivity : TauriActivity() {
    companion object {
        @Volatile var activeInstance: WeakReference<MainActivity>? = null
    }

    @Volatile private var webViewRef: WebView? = null
    private val io = Executors.newFixedThreadPool(2)
    // Isolated single-thread executor for untrusted content:// share decodes so a blocking
    // third-party ContentProvider can never starve stopRecordingAsync or scanCallRecordingsAsync.
    private val shareIo = Executors.newSingleThreadExecutor()
    private val decodeSeq = AtomicLong(0L)
    private val prefs by lazy { getSharedPreferences("seda_prefs", Context.MODE_PRIVATE) }

    private fun runIo(block: () -> Unit): Boolean {
        if (io.isShutdown) return false
        return try {
            io.execute(block)
            true
        } catch (_: RejectedExecutionException) {
            false
        }
    }

    private fun runShareIo(block: () -> Unit): Boolean {
        if (shareIo.isShutdown) return false
        return try {
            shareIo.execute(block)
            true
        } catch (_: RejectedExecutionException) {
            false
        }
    }

    @Volatile private var pendingShareJson: String? = null
    @Volatile private var pendingOAuthJson: String? = null
    @Volatile private var pendingInstallReady: Boolean = false
    @Volatile private var lastPermPromptMs: Long = 0L
    private val keyLock = Any()

    private val installPermLauncher = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
        val ready = pendingInstallReady || prefs.getBoolean("pending_install_ready", false)
        pendingInstallReady = false
        prefs.edit().remove("pending_install_ready").remove("pending_install_apk").apply()
        if (ready && packageManager.canRequestPackageInstalls()) {
            launchApkInstaller()
        }
    }

    private fun signingCertDigests(info: android.content.pm.PackageInfo): Set<String> {
        val md = MessageDigest.getInstance("SHA-256")
        val signers = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            info.signingInfo?.let { si ->
                if (si.hasMultipleSigners()) si.apkContentsSigners else si.signingCertificateHistory
            }
        } else {
            @Suppress("DEPRECATION")
            info.signatures
        } ?: return emptySet()
        return signers.map { sig ->
            md.reset()
            md.digest(sig.toByteArray()).joinToString("") { "%02x".format(it) }
        }.toSet()
    }

    private fun launchApkInstaller(): String {
        val updatesDir = File(filesDir, "updates").canonicalFile
        val file = File(updatesDir, "seda-update.apk").canonicalFile
        if (file.parentFile != updatesDir || !file.isFile) {
            return "ERR:Downloaded APK file was not found."
        }
        return try {
            val flags = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                PackageManager.GET_SIGNING_CERTIFICATES
            } else {
                @Suppress("DEPRECATION")
                PackageManager.GET_SIGNATURES
            }
            val archive = packageManager.getPackageArchiveInfo(file.absolutePath, flags)
                ?: run {
                    file.delete()
                    return "ERR:Downloaded file is not a valid Android package."
                }
            if (archive.packageName != packageName) {
                file.delete()
                return "ERR:Update package ID mismatch — aborted for safety."
            }
            val installed = packageManager.getPackageInfo(packageName, flags)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P && archive.longVersionCode <= installed.longVersionCode) {
                file.delete()
                return "ERR:Refusing to install an older or same version over this build."
            }
            val archiveCerts = signingCertDigests(archive)
            val installedCerts = signingCertDigests(installed)
            if (archiveCerts.isEmpty() || archiveCerts != installedCerts) {
                file.delete()
                return "ERR:Update signature mismatch — aborted for safety."
            }

            val uri = FileProvider.getUriForFile(this, "${packageName}.fileprovider", file)
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, "application/vnd.android.package-archive")
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            runOnUiThread {
                try {
                    startActivity(intent)
                } catch (_: Exception) {}
            }
            "OK"
        } catch (e: Exception) {
            "ERR:${e.message ?: "Failed to launch installer"}"
        }
    }

    private val permLauncher = registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { results ->
        val elapsed = System.currentTimeMillis() - lastPermPromptMs
        val anyStillDenied = results.values.any { !it }
        emitJs("seda-permissions", permissionsJson())
        // If Android auto-dismissed the prompt (<350 ms) because the user previously chose
        // "Don't ask again" / permanently denied, route directly to App Info -> Permissions so
        // tapping Grant never silently does nothing on any OEM device.
        if (anyStillDenied && elapsed < 350) {
            openAppSettingsSafe()
        }
    }

    private val pickAudioLauncher = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri == null) return@registerForActivityResult
        handleIncomingAudioUri(uri)
    }

    private val pickFolderLauncher = registerForActivityResult(ActivityResultContracts.OpenDocumentTree()) { uri ->
        if (uri == null) return@registerForActivityResult
        try {
            contentResolver.takePersistableUriPermission(
                uri,
                Intent.FLAG_GRANT_READ_URI_PERMISSION
            )
            prefs.edit().putString("call_folder_uri", uri.toString()).apply()
            emitJs("seda-folder-picked", JSONObject().put("label", folderLabel()).toString())
        } catch (_: Exception) {}
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        activeInstance = WeakReference(this)
        if (!extractOAuthIntent(intent)) {
            extractShareIntent(intent)
        }
        // Sweep orphaned temporary WAV files (>24h old) and already-installed update APKs.
        runIo { cleanupStaleCacheWavs() }
    }

    override fun onDestroy() {
        webViewRef = null
        if (activeInstance?.get() === this) {
            activeInstance = null
        }
        io.shutdownNow()
        shareIo.shutdownNow()
        super.onDestroy()
    }

    private fun cleanupStaleCacheWavs() {
        try {
            val cutoff = System.currentTimeMillis() - 24L * 60L * 60L * 1000L
            cacheDir.listFiles()?.forEach { f ->
                if (f.isFile && f.name.startsWith("decoded-") && f.name.endsWith(".wav") && f.lastModified() < cutoff) {
                    f.delete()
                }
            }
            val liveDir = File(cacheDir, "live")
            if (liveDir.isDirectory && !RecordingService.running.get()) {
                val keep = RecordingService.pendingAutoRecPaths(this)
                liveDir.listFiles()?.forEach { f ->
                    if (f.isFile && f.name.endsWith(".wav") && f.lastModified() < cutoff && f.absolutePath !in keep) {
                        f.delete()
                    }
                }
            }
            // Reclaim 40-60 MB after an in-app APK update has already been installed.
            val apk = File(File(filesDir, "updates"), "seda-update.apk")
            if (apk.isFile && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                val archive = packageManager.getPackageArchiveInfo(apk.absolutePath, 0)
                val installed = packageManager.getPackageInfo(packageName, 0)
                if (archive != null && archive.longVersionCode <= installed.longVersionCode) {
                    apk.delete()
                }
            }
        } catch (_: Exception) {}
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        if (extractOAuthIntent(intent)) {
            val oauth = pendingOAuthJson
            pendingOAuthJson = null
            oauth?.let { emitJs("seda-oauth-callback", it) }
        } else if (extractShareIntent(intent)) {
            val share = pendingShareJson
            pendingShareJson = null
            share?.let { emitJs("seda-shared-audio", it) }
        }
    }

    override fun onResume() {
        super.onResume()
        activeInstance = WeakReference(this)
        val pendingReady = pendingInstallReady || prefs.getBoolean("pending_install_ready", false)
        if (pendingReady &&
            (Build.VERSION.SDK_INT < Build.VERSION_CODES.O || packageManager.canRequestPackageInstalls())
        ) {
            pendingInstallReady = false
            prefs.edit().remove("pending_install_ready").remove("pending_install_apk").apply()
            launchApkInstaller()
        }
        val hasQueuedWavs = try {
            org.json.JSONArray(prefs.getString("pending_auto_wavs", "[]") ?: "[]").length() > 0
        } catch (_: Exception) {
            false
        }
        if (prefs.getBoolean("pending_call_scan", false) || hasQueuedWavs || !prefs.getString("pending_auto_wav", null).isNullOrBlank()) {
            prefs.edit().putBoolean("pending_call_scan", false).apply()
            emitJs("seda-call-ended", "{}")
        }
        emitJs("seda-a11y-changed", JSONObject().put("enabled", isCallHelperEnabled()).toString())
        emitJs("seda-permissions", permissionsJson())
    }

    private fun missingRuntimePermissions(): List<String> {
        val needed = mutableListOf(
            Manifest.permission.RECORD_AUDIO,
            Manifest.permission.READ_PHONE_STATE
        )
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            needed.add(Manifest.permission.POST_NOTIFICATIONS)
            needed.add(Manifest.permission.READ_MEDIA_AUDIO)
        } else {
            needed.add(Manifest.permission.READ_EXTERNAL_STORAGE)
        }
        return needed.filter {
            ContextCompat.checkSelfPermission(this, it) != PackageManager.PERMISSION_GRANTED
        }
    }

    private fun isBatteryUnrestricted(): Boolean {
        val pm = getSystemService(PowerManager::class.java) ?: return true
        return pm.isIgnoringBatteryOptimizations(packageName)
    }

    private fun canInstallUpdates(): Boolean {
        return Build.VERSION.SDK_INT < Build.VERSION_CODES.O || packageManager.canRequestPackageInstalls()
    }

    private fun permissionsJson(): String {
        val hasMic = ContextCompat.checkSelfPermission(this, Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        val hasPhone = ContextCompat.checkSelfPermission(this, Manifest.permission.READ_PHONE_STATE) == PackageManager.PERMISSION_GRANTED
        val hasAudio = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            ContextCompat.checkSelfPermission(this, Manifest.permission.READ_MEDIA_AUDIO) == PackageManager.PERMISSION_GRANTED
        } else {
            ContextCompat.checkSelfPermission(this, Manifest.permission.READ_EXTERNAL_STORAGE) == PackageManager.PERMISSION_GRANTED
        }
        val hasNotif = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
        } else {
            true
        }
        return JSONObject()
            .put("mic", hasMic)
            .put("phone", hasPhone)
            .put("audio", hasAudio)
            .put("notif", hasNotif)
            .put("battery", isBatteryUnrestricted())
            .put("accessibility", isCallHelperEnabled())
            .put("installUpdates", canInstallUpdates())
            .toString()
    }

    private fun openAppSettingsSafe() {
        runOnUiThread {
            try {
                val intent = Intent(
                    Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                    Uri.parse("package:$packageName")
                ).apply { addFlags(Intent.FLAG_ACTIVITY_NEW_TASK) }
                startActivity(intent)
            } catch (_: Exception) {
                try {
                    startActivity(Intent(Settings.ACTION_SETTINGS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                } catch (_: Exception) {}
            }
        }
    }

    private fun openBatterySettingsSafe() {
        runOnUiThread {
            val attempts = listOf(
                Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:$packageName")),
                Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS),
                Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:$packageName"))
            )
            for (intent in attempts) {
                try {
                    intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                    startActivity(intent)
                    return@runOnUiThread
                } catch (_: Exception) {}
            }
        }
    }

    private fun openAccessibilitySettingsSafe() {
        runOnUiThread {
            val attempts = listOf(
                Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS),
                Intent(Settings.ACTION_SETTINGS)
            )
            for (intent in attempts) {
                try {
                    intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                    startActivity(intent)
                    return@runOnUiThread
                } catch (_: Exception) {}
            }
        }
    }

    private fun openUnknownSourcesSafe() {
        runOnUiThread {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                try {
                    val intent = Intent(
                        Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                        Uri.parse("package:$packageName")
                    ).apply { addFlags(Intent.FLAG_ACTIVITY_NEW_TASK) }
                    startActivity(intent)
                    return@runOnUiThread
                } catch (_: Exception) {}
            }
            openAppSettingsSafe()
        }
    }

    private fun isCallHelperEnabled(): Boolean {
        // Check live binding state (connected.get()) rather than only Settings.Secure: after an
        // APK update, Android/OEM ROMs often unbind AccessibilityServices while leaving the setting
        // string behind, so showing green when unbound hides why call recording stopped working.
        return CallAccessibilityService.connected.get()
    }

    fun notifyCallEnded() {
        prefs.edit().putBoolean("pending_call_scan", false).apply()
        emitJs("seda-call-ended", "{}")
    }

    override fun onWebViewCreate(webView: WebView) {
        super.onWebViewCreate(webView)
        webViewRef = webView
        webView.addJavascriptInterface(SedaBridge(), "SedaAndroid")
    }

    private fun extractOAuthIntent(intent: Intent?): Boolean {
        if (intent == null || intent.action != Intent.ACTION_VIEW) return false
        val uri = intent.data ?: return false
        if (!"seda".equals(uri.scheme, ignoreCase = true) || !"auth".equals(uri.host, ignoreCase = true)) {
            return false
        }
        val path = uri.path ?: ""
        if (!path.startsWith("/onedrive")) return false
        val json = JSONObject()
            .put("code", uri.getQueryParameter("code") ?: "")
            .put("state", uri.getQueryParameter("state") ?: "")
            .put("error", uri.getQueryParameter("error") ?: "")
            .put("errorDescription", uri.getQueryParameter("error_description") ?: "")
            .toString()
        pendingOAuthJson = json
        return true
    }

    /** Retrieve (or generate once) a 32-byte key wrapped by hardware-backed AndroidKeyStore AES-256-GCM. */
    private fun getOrCreateSyncWrapKey(): String = synchronized(keyLock) {
        val alias = "seda_sync_wrap_v1"
        val b64Flags = Base64.URL_SAFE or Base64.NO_WRAP or Base64.NO_PADDING
        return@synchronized try {
            val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
            val masterKey: SecretKey = (ks.getKey(alias, null) as? SecretKey) ?: run {
                val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
                gen.init(
                    KeyGenParameterSpec.Builder(
                        alias,
                        KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
                    )
                        .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                        .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                        .setKeySize(256)
                        .build()
                )
                gen.generateKey()
            }
            val savedIv = prefs.getString("sync_wrap_iv", null)
            val savedCt = prefs.getString("sync_wrap_ct", null)
            if (!savedIv.isNullOrBlank() && !savedCt.isNullOrBlank()) {
                val iv = Base64.decode(savedIv, Base64.NO_WRAP)
                val ct = Base64.decode(savedCt, Base64.NO_WRAP)
                val cipher = Cipher.getInstance("AES/GCM/NoPadding")
                cipher.init(Cipher.DECRYPT_MODE, masterKey, GCMParameterSpec(128, iv))
                val raw = cipher.doFinal(ct)
                if (raw.size == 32) {
                    return@synchronized Base64.encodeToString(raw, b64Flags)
                }
            }
            val raw = ByteArray(32).also { SecureRandom().nextBytes(it) }
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.ENCRYPT_MODE, masterKey)
            val ct = cipher.doFinal(raw)
            prefs.edit()
                .putString("sync_wrap_iv", Base64.encodeToString(cipher.iv, Base64.NO_WRAP))
                .putString("sync_wrap_ct", Base64.encodeToString(ct, Base64.NO_WRAP))
                .apply()
            Base64.encodeToString(raw, b64Flags)
        } catch (_: Exception) {
            ""
        }
    }

    private fun extractShareIntent(intent: Intent?): Boolean {
        if (intent == null) return false
        val uri: Uri? = when (intent.action) {
            Intent.ACTION_SEND -> {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
                } else {
                    @Suppress("DEPRECATION")
                    intent.getParcelableExtra(Intent.EXTRA_STREAM)
                }
            }
            Intent.ACTION_VIEW -> intent.data
            else -> null
        }
        if (uri == null) return false
        // Only accept content:// URIs from external providers (reject http/file/self FileProvider + userId@authority).
        if (!"content".equals(uri.scheme, ignoreCase = true) || AudioDecoder.isBlockedSelfUri(this, uri)) {
            return false
        }
        val name = safeUriDisplayName(uri)
        val json = JSONObject()
            .put("uri", uri.toString())
            .put("name", name)
            .put("key", "share:${name}:${uri.lastPathSegment ?: uri.hashCode()}")
            .toString()
        pendingShareJson = json
        return true
    }

    private fun handleIncomingAudioUri(uri: Uri) {
        if (!"content".equals(uri.scheme, ignoreCase = true) || AudioDecoder.isBlockedSelfUri(this, uri)) {
            return
        }
        val fallbackName = safeUriDisplayName(uri)
        runShareIo {
            val name = queryDisplayName(uri).ifBlank { fallbackName }
            val json = JSONObject()
                .put("uri", uri.toString())
                .put("name", name)
                .put("key", "pick:${name}:${uri.lastPathSegment ?: uri.hashCode()}")
                .toString()
            emitJs("seda-shared-audio", json)
        }
    }

    private fun safeUriDisplayName(uri: Uri): String {
        val raw = uri.lastPathSegment?.substringAfterLast('/')?.trim().orEmpty()
        val cleaned = raw.filter { !it.isISOControl() }.take(120)
        return if (cleaned.isNotBlank()) cleaned else "Call recording"
    }

    private fun queryDisplayName(uri: Uri): String {
        try {
            contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                if (c.moveToFirst()) {
                    val name = c.getString(0)?.filter { !it.isISOControl() }?.trim()?.take(120)
                    if (!name.isNullOrBlank()) return name
                }
            }
        } catch (_: Exception) {}
        return safeUriDisplayName(uri)
    }

    private fun emitJs(event: String, detailJson: String) {
        val script = "window.dispatchEvent(new CustomEvent(${JSONObject.quote(event)}, { detail: JSON.parse(${JSONObject.quote(detailJson)}) }));"
        runOnUiThread {
            if (isFinishing || isDestroyed) return@runOnUiThread
            webViewRef?.evaluateJavascript(script, null)
        }
    }

    private fun resolveJs(reqId: String, ok: Boolean, payload: String) {
        val script = "window.__sedaBridgeResolve && window.__sedaBridgeResolve(${JSONObject.quote(reqId)}, $ok, ${JSONObject.quote(payload)});"
        runOnUiThread {
            if (isFinishing || isDestroyed) return@runOnUiThread
            webViewRef?.evaluateJavascript(script, null)
        }
    }

    private fun folderLabel(): String {
        val saved = prefs.getString("call_folder_uri", null)
        if (!saved.isNullOrBlank()) {
            val doc = DocumentFile.fromTreeUri(this, Uri.parse(saved))
            return doc?.name ?: "Selected folder"
        }
        return "Sounds/CallRecord (auto)"
    }

    private fun ramGb(): Double {
        val am = getSystemService(ActivityManager::class.java) ?: return 8.0
        val info = ActivityManager.MemoryInfo()
        am.getMemoryInfo(info)
        return info.totalMem.toDouble() / (1024.0 * 1024.0 * 1024.0)
    }

    private fun isAudioFileName(name: String): Boolean {
        val low = name.lowercase()
        return low.endsWith(".m4a") || low.endsWith(".amr") || low.endsWith(".3gp") ||
            low.endsWith(".mp3") || low.endsWith(".wav") || low.endsWith(".ogg") ||
            low.endsWith(".opus") || low.endsWith(".aac") || low.endsWith(".flac")
    }

    inner class SedaBridge {
        @JavascriptInterface
        fun getEnvJson(): String {
            return JSONObject()
                .put("dataDir", filesDir.absolutePath)
                .put("cacheDir", cacheDir.absolutePath)
                .put("nativeLibDir", applicationInfo.nativeLibraryDir)
                .put("ramGb", ramGb())
                .put("device", "${Build.MANUFACTURER} ${Build.MODEL}")
                .put("hasMicPerm", ContextCompat.checkSelfPermission(this@MainActivity, Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED)
                .put("hasPhonePerm", ContextCompat.checkSelfPermission(this@MainActivity, Manifest.permission.READ_PHONE_STATE) == PackageManager.PERMISSION_GRANTED)
                .put("autoRecordCalls", prefs.getBoolean("auto_record_calls", true))
                .put("autoRecordVoip", prefs.getBoolean("auto_record_voip", true))
                .put("callFolder", folderLabel())
                .put("syncWrapKey", getOrCreateSyncWrapKey())
                .toString()
        }

        @JavascriptInterface
        fun getPermissionsJson(): String = permissionsJson()

        @JavascriptInterface
        fun requestPermissions() {
            val missing = missingRuntimePermissions()
            if (missing.isEmpty()) {
                return
            }
            lastPermPromptMs = System.currentTimeMillis()
            runOnUiThread {
                try { permLauncher.launch(missing.toTypedArray()) } catch (_: Exception) {}
            }
        }

        @JavascriptInterface
        fun grantNextMissing(): String {
            val missing = missingRuntimePermissions()
            if (missing.isNotEmpty()) {
                lastPermPromptMs = System.currentTimeMillis()
                runOnUiThread {
                    try { permLauncher.launch(missing.toTypedArray()) } catch (_: Exception) {}
                }
                return "runtime"
            }
            if (!isBatteryUnrestricted()) {
                openBatterySettingsSafe()
                return "battery"
            }
            if (!isCallHelperEnabled()) {
                openAccessibilitySettingsSafe()
                return "accessibility"
            }
            if (!canInstallUpdates()) {
                openUnknownSourcesSafe()
                return "installUpdates"
            }
            openAppSettingsSafe()
            return "all_done"
        }

        @JavascriptInterface
        fun requestBatteryUnrestricted() {
            openBatterySettingsSafe()
        }

        @JavascriptInterface
        fun openUnknownSourcesSettings() {
            openUnknownSourcesSafe()
        }

        @JavascriptInterface
        fun startRecording(): String {
            if (ContextCompat.checkSelfPermission(this@MainActivity, Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
                requestPermissions()
                return "ERR:Microphone permission is required. Please allow it and tap Record again."
            }
            val dir = File(cacheDir, "live")
            dir.mkdirs()
            val out = File(dir, "rec-${System.currentTimeMillis()}.wav").absolutePath
            val intent = Intent(this@MainActivity, RecordingService::class.java).apply {
                action = RecordingService.ACTION_START
                putExtra(RecordingService.EXTRA_OUT_PATH, out)
            }
            return try {
                ContextCompat.startForegroundService(this@MainActivity, intent)
                out
            } catch (e: Exception) {
                "ERR:Couldn't start recording: ${e.message ?: e.javaClass.simpleName}"
            }
        }

        @JavascriptInterface
        fun stopRecordingAsync(reqId: String) {
            if (!runIo {
                RecordingService.requestStop()
                val deadline = System.currentTimeMillis() + 5000
                while ((RecordingService.running.get() || !RecordingService.finalized.get()) && System.currentTimeMillis() < deadline) {
                    Thread.sleep(40)
                }
                val path = RecordingService.lastFinishedPath
                if (path.isNotBlank() && File(path).exists() && File(path).length() > 44) {
                    resolveJs(reqId, true, path)
                } else {
                    val err = RecordingService.lastError.ifBlank { "Recording file was empty or not saved" }
                    resolveJs(reqId, false, err)
                }
            }) {
                resolveJs(reqId, false, "Recorder shutting down")
            }
        }

        @JavascriptInterface
        fun isRecording(): Boolean = RecordingService.running.get()

        @JavascriptInterface
        fun getRecordingStateJson(): String {
            val active = RecordingService.running.get()
            val secs = if (active) (System.currentTimeMillis() - RecordingService.startedMs.get()).coerceAtLeast(0) / 1000.0 else 0.0
            val level = java.lang.Float.intBitsToFloat(RecordingService.levelBits.get()).toDouble()
            val peak = java.lang.Float.intBitsToFloat(RecordingService.peakBits.get()).toDouble()
            val silenced = active && RecordingService.silenced.get()
            return JSONObject()
                .put("running", active)
                .put("secs", secs)
                .put("level", level)
                .put("peak", peak)
                .put("silenced", silenced)
                .toString()
        }

        @JavascriptInterface
        fun setAutoRecordCalls(enabled: Boolean) {
            prefs.edit().putBoolean("auto_record_calls", enabled).apply()
            if (enabled) {
                val hasMic = ContextCompat.checkSelfPermission(this@MainActivity, Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
                val hasPhone = ContextCompat.checkSelfPermission(this@MainActivity, Manifest.permission.READ_PHONE_STATE) == PackageManager.PERMISSION_GRANTED
                if (!hasMic || !hasPhone) {
                    requestPermissions()
                }
            }
        }

        @JavascriptInterface
        fun getAutoRecordCalls(): Boolean = prefs.getBoolean("auto_record_calls", true)

        @JavascriptInterface
        fun setAutoRecordVoip(enabled: Boolean) {
            prefs.edit().putBoolean("auto_record_voip", enabled).apply()
            if (enabled) {
                val hasMic = ContextCompat.checkSelfPermission(this@MainActivity, Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
                if (!hasMic) {
                    requestPermissions()
                }
            }
        }

        @JavascriptInterface
        fun getAutoRecordVoip(): Boolean = prefs.getBoolean("auto_record_voip", true)

        @JavascriptInterface
        fun startProcessing(text: String) {
            ProcessingService.start(this@MainActivity, text)
        }

        @JavascriptInterface
        fun updateProcessing(text: String) {
            ProcessingService.update(this@MainActivity, text)
        }

        @JavascriptInterface
        fun stopProcessing() {
            ProcessingService.stop(this@MainActivity)
        }

        @JavascriptInterface
        fun isAccessibilityEnabled(): Boolean = isCallHelperEnabled()

        @JavascriptInterface
        fun openAccessibilitySettings() {
            openAccessibilitySettingsSafe()
        }

        @JavascriptInterface
        fun openAppInfoSettings() {
            openAppSettingsSafe()
        }

        @JavascriptInterface
        fun consumePendingAutoRec(): String = RecordingService.popPendingAutoRec(this@MainActivity)

        @JavascriptInterface
        fun pickAudioFile() {
            runOnUiThread {
                try { pickAudioLauncher.launch(arrayOf("audio/*")) } catch (_: Exception) {}
            }
        }

        @JavascriptInterface
        fun pickCallFolder() {
            runOnUiThread {
                try {
                    val initial = Uri.parse("content://com.android.externalstorage.documents/document/primary%3ASounds%2FCallRecord")
                    pickFolderLauncher.launch(initial)
                } catch (_: Exception) {}
            }
        }

        @JavascriptInterface
        fun getCallFolderLabel(): String = folderLabel()

        @JavascriptInterface
        fun scanCallRecordingsAsync(reqId: String) {
            if (!runIo {
                try {
                    val items = mutableListOf<JSONObject>()
                    val seen = HashSet<String>()

                    val maxInputBytes = 250L * 1024L * 1024L

                    // 1. User-selected SAF folder (works on Android 15 even for restricted directories).
                    val savedUri = prefs.getString("call_folder_uri", null)
                    if (!savedUri.isNullOrBlank()) {
                        val tree = DocumentFile.fromTreeUri(this@MainActivity, Uri.parse(savedUri))
                        tree?.listFiles()?.forEach { f ->
                            val name = f.name ?: return@forEach
                            val len = f.length()
                            if (f.isFile && isAudioFileName(name) && len in 1025L..maxInputBytes) {
                                val key = "call:${name}:${len}:${f.lastModified()}"
                                if (seen.add(key)) {
                                    items.add(
                                        JSONObject()
                                            .put("key", key)
                                            .put("name", name)
                                            .put("uri", f.uri.toString())
                                            .put("size", len)
                                            .put("modifiedMs", f.lastModified())
                                    )
                                }
                            }
                        }
                    }

                    // 2. Dedicated Honor / Samsung / Pixel / Xiaomi / OnePlus / Cube ACR call-recording
                    // subfolders (broad generic Sounds/ and Recordings/ roots are omitted to reduce
                    // untrusted shared-storage ingestion).
                    val root = Environment.getExternalStorageDirectory()
                    val dirs = listOf(
                        File(root, "Sounds/CallRecord"),
                        File(root, "Recordings/Call"),
                        File(root, "Recordings/Call Recordings"),
                        File(root, "Call"),
                        File(root, "Music/Recordings/Call Recordings"),
                        File(root, "MIUI/sound_recorder/call_rec"),
                        File(root, "CubeCallRecorder/All")
                    )
                    for (d in dirs) {
                        if (!d.exists() || !d.isDirectory) continue
                        val canonDir = try { d.canonicalFile } catch (_: Exception) { continue }
                        d.listFiles()?.forEach { f ->
                            val len = f.length()
                            if (!f.isFile || !isAudioFileName(f.name) || len !in 1025L..maxInputBytes) {
                                return@forEach
                            }
                            val canonFile = try { f.canonicalFile } catch (_: Exception) { return@forEach }
                            if (canonFile.parentFile != canonDir) return@forEach
                            val key = "call:${f.name}:${len}:${f.lastModified()}"
                            if (seen.add(key)) {
                                items.add(
                                    JSONObject()
                                        .put("key", key)
                                        .put("name", f.name)
                                        .put("uri", canonFile.absolutePath)
                                        .put("size", len)
                                        .put("modifiedMs", f.lastModified())
                                )
                            }
                        }
                    }

                    items.sortByDescending { it.optLong("modifiedMs", 0L) }
                    val arr = JSONArray()
                    items.take(40).forEach { arr.put(it) }
                    resolveJs(reqId, true, arr.toString())
                } catch (e: Exception) {
                    resolveJs(reqId, false, e.message ?: "Scan failed")
                }
            }) {
                resolveJs(reqId, false, "Scanner unavailable")
            }
        }

        @JavascriptInterface
        fun decodeAudioAsync(reqId: String, uriOrPath: String) {
            val runner: (() -> Unit) -> Boolean = if (uriOrPath.startsWith("content://")) ::runShareIo else ::runIo
            if (!runner {
                try {
                    val out = File(cacheDir, "decoded-${System.currentTimeMillis()}-${decodeSeq.incrementAndGet()}.wav")
                    AudioDecoder.decodeToWav(this@MainActivity, uriOrPath, out)
                    resolveJs(reqId, true, out.absolutePath)
                } catch (e: Exception) {
                    resolveJs(reqId, false, e.message ?: "Could not decode audio file")
                }
            }) {
                resolveJs(reqId, false, "Audio decoder unavailable")
            }
        }

        @JavascriptInterface
        fun consumePendingShare(): String {
            val v = pendingShareJson
            pendingShareJson = null
            return v ?: ""
        }

        @JavascriptInterface
        fun consumePendingOAuthCallback(): String {
            val v = pendingOAuthJson
            pendingOAuthJson = null
            return v ?: ""
        }

        @JavascriptInterface
        fun openExternalUrl(url: String): Boolean {
            if (!url.startsWith("https://")) return false
            runOnUiThread {
                try {
                    val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url)).apply {
                        addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                    }
                    startActivity(intent)
                } catch (_: Exception) {}
            }
            return true
        }

        @JavascriptInterface
        fun copyText(text: String) {
            runOnUiThread {
                val cm = getSystemService(ClipboardManager::class.java)
                cm?.setPrimaryClip(ClipData.newPlainText("Seda", text))
            }
        }

        @JavascriptInterface
        fun shareText(title: String, text: String) {
            runOnUiThread {
                try {
                    val send = Intent(Intent.ACTION_SEND).apply {
                        type = "text/plain"
                        putExtra(Intent.EXTRA_SUBJECT, title)
                        putExtra(Intent.EXTRA_TEXT, text)
                    }
                    startActivity(Intent.createChooser(send, "Share notes"))
                } catch (_: Exception) {}
            }
        }

        @JavascriptInterface
        fun installApk(): String {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && !packageManager.canRequestPackageInstalls()) {
                pendingInstallReady = true
                prefs.edit().putBoolean("pending_install_ready", true).apply()
                runOnUiThread {
                    try {
                        val intent = Intent(
                            Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                            Uri.parse("package:$packageName")
                        )
                        installPermLauncher.launch(intent)
                    } catch (_: Exception) {
                        openUnknownSourcesSafe()
                    }
                }
                return "PERMISSION"
            }
            return launchApkInstaller()
        }
    }
}
