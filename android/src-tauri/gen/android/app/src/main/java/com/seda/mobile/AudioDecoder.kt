package com.seda.mobile

import android.content.Context
import android.media.AudioFormat
import android.media.MediaCodec
import android.media.MediaExtractor
import android.media.MediaFormat
import android.net.Uri
import android.os.Build
import java.io.BufferedOutputStream
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.RandomAccessFile
import java.nio.ByteOrder
import kotlin.math.roundToInt

/**
 * Decodes Android-supported local audio files (.m4a, .amr, .3gp, .mp3, .ogg, .opus, .aac, .wav)
 * into a 16 kHz mono 16-bit PCM WAV file for Whisper using Android's MediaCodec.
 * Hardened against SSRF (fd-only MediaExtractor), unbounded disk/OOM exhaustion, and invalid rates.
 */
object AudioDecoder {
    private const val TARGET_RATE = 16_000
    private const val MAX_OUTPUT_SAMPLES = 16_000L * 60L * 180L // 3 hours max (~345 MB WAV cap)
    private const val MAX_INPUT_BYTES = 250L * 1024L * 1024L // 250 MiB compressed/source cap
    private const val MAX_SKIP_BYTES = 16L * 1024L * 1024L // 16 MiB cap on skipped WAV metadata chunks

    /** Blocks internal FileProvider URIs including Android multi-user `0@authority` / case variants. */
    fun isBlockedSelfUri(context: Context, uri: Uri): Boolean {
        val selfAuth = "${context.packageName}.fileprovider"
        if (uri.userInfo != null || uri.authority?.contains('@') == true) return true
        if (uri.host.equals(selfAuth, ignoreCase = true)) return true
        if (uri.authority.equals(selfAuth, ignoreCase = true)) return true
        return false
    }

    private fun tryFastCopy16kMonoWav(context: Context, uriOrPath: String, outFile: File): Boolean {
        var stream: java.io.InputStream? = null
        try {
            stream = if (uriOrPath.startsWith("content://")) {
                val uri = Uri.parse(uriOrPath)
                if (isBlockedSelfUri(context, uri)) {
                    throw SecurityException("Refusing to decode internal FileProvider URI")
                }
                val afd = context.contentResolver.openAssetFileDescriptor(uri, "r") ?: return false
                if (afd.declaredLength > MAX_INPUT_BYTES) {
                    try { afd.close() } catch (_: Exception) {}
                    throw IllegalArgumentException("Audio file exceeds maximum supported size (250 MB)")
                }
                afd.createInputStream()
            } else {
                if (uriOrPath.contains("://")) throw SecurityException("Unsupported audio URI scheme")
                val f = File(uriOrPath).canonicalFile
                if (!f.isFile || !f.canRead()) return false
                if (f.length() > MAX_INPUT_BYTES) {
                    throw IllegalArgumentException("Audio file exceeds maximum supported size (250 MB)")
                }
                FileInputStream(f)
            } ?: return false

            val bis = java.io.BufferedInputStream(stream, 65536)
            val head = ByteArray(12)
            if (readFully(bis, head, 12) < 12) return false
            if (String(head, 0, 4) != "RIFF" || String(head, 8, 4) != "WAVE") return false

            var fmtOk = false
            var dataSize = -1L
            val chunkHdr = ByteArray(8)
            var scanned = 0
            var totalSkipped = 0L
            while (scanned < 16) {
                if (readFully(bis, chunkHdr, 8) < 8) return false
                scanned++
                val id = String(chunkHdr, 0, 4)
                val sz = leInt(chunkHdr, 4).toLong() and 0xFFFFFFFFL
                if (id == "fmt ") {
                    if (sz < 16 || sz > 1024) return false
                    val fmt = ByteArray(sz.toInt())
                    if (readFully(bis, fmt, fmt.size) < fmt.size) return false
                    val audioFormat = leShort(fmt, 0)
                    val ch = leShort(fmt, 2)
                    val sr = leInt(fmt, 4)
                    val bps = leShort(fmt, 14)
                    fmtOk = (audioFormat == 1 && ch == 1 && sr == TARGET_RATE && bps == 16)
                    if (!fmtOk) return false
                } else if (id == "data") {
                    dataSize = sz
                    break
                } else {
                    val skip = sz + (sz and 1L)
                    if (skip > MAX_SKIP_BYTES || totalSkipped + skip > MAX_SKIP_BYTES) {
                        return false
                    }
                    totalSkipped += skip
                    var left = skip
                    while (left > 0) {
                        val n = bis.skip(left)
                        if (n <= 0) return false
                        left -= n
                    }
                }
            }
            if (!fmtOk || dataSize <= 0L) return false
            val maxBytes = MAX_OUTPUT_SAMPLES * 2L
            if (dataSize > maxBytes) {
                throw IllegalArgumentException("Audio recording exceeds maximum supported length (3 hours)")
            }

            outFile.parentFile?.mkdirs()
            val fos = BufferedOutputStream(FileOutputStream(outFile), 65536)
            var written = 0L
            try {
                fos.write(ByteArray(44))
                val buf = ByteArray(65536)
                while (written < dataSize) {
                    val want = minOf(buf.size.toLong(), dataSize - written).toInt()
                    val r = bis.read(buf, 0, want)
                    if (r <= 0) break
                    fos.write(buf, 0, r)
                    written += r
                }
            } catch (e: Exception) {
                try { fos.close() } catch (_: Exception) {}
                outFile.delete()
                throw e
            } finally {
                try { fos.flush(); fos.close() } catch (_: Exception) {}
            }
            if (written <= 0L) {
                outFile.delete()
                return false
            }
            writeWavHeader(outFile, written, TARGET_RATE, 1, 16)
            return true
        } catch (e: SecurityException) {
            throw e
        } catch (e: IllegalArgumentException) {
            throw e
        } catch (_: Exception) {
            return false
        } finally {
            try { stream?.close() } catch (_: Exception) {}
        }
    }

    private fun readFully(input: java.io.InputStream, buf: ByteArray, len: Int): Int {
        var off = 0
        while (off < len) {
            val r = input.read(buf, off, len - off)
            if (r <= 0) break
            off += r
        }
        return off
    }

    private fun leShort(b: ByteArray, off: Int): Int =
        (b[off].toInt() and 0xFF) or ((b[off + 1].toInt() and 0xFF) shl 8)

    private fun leInt(b: ByteArray, off: Int): Int =
        (b[off].toInt() and 0xFF) or
            ((b[off + 1].toInt() and 0xFF) shl 8) or
            ((b[off + 2].toInt() and 0xFF) shl 16) or
            ((b[off + 3].toInt() and 0xFF) shl 24)

    fun decodeToWav(context: Context, uriOrPath: String, outFile: File): File {
        if (tryFastCopy16kMonoWav(context, uriOrPath, outFile)) {
            return outFile
        }
        val extractor = MediaExtractor()
        var afd: android.content.res.AssetFileDescriptor? = null
        var fis: FileInputStream? = null
        try {
            if (uriOrPath.startsWith("content://")) {
                val uri = Uri.parse(uriOrPath)
                if (isBlockedSelfUri(context, uri)) {
                    throw SecurityException("Refusing to decode internal FileProvider URI")
                }
                afd = context.contentResolver.openAssetFileDescriptor(uri, "r")
                    ?: throw IllegalArgumentException("Could not open audio URI")
                if (afd.declaredLength > MAX_INPUT_BYTES) {
                    throw IllegalArgumentException("Audio file exceeds maximum supported size (250 MB)")
                }
                if (afd.declaredLength < 0) {
                    extractor.setDataSource(afd.fileDescriptor)
                } else {
                    extractor.setDataSource(afd.fileDescriptor, afd.startOffset, afd.declaredLength)
                }
            } else {
                // Only allow real local filesystem paths (never http://, https://, rtsp://, or file:// URLs).
                if (uriOrPath.contains("://")) {
                    throw SecurityException("Unsupported audio URI scheme")
                }
                val file = File(uriOrPath).canonicalFile
                if (!file.isFile || !file.canRead()) {
                    throw IllegalArgumentException("Audio file not readable")
                }
                if (file.length() > MAX_INPUT_BYTES) {
                    throw IllegalArgumentException("Audio file exceeds maximum supported size (250 MB)")
                }
                fis = FileInputStream(file)
                extractor.setDataSource(fis.fd)
            }

            var audioTrack = -1
            var format: MediaFormat? = null
            for (i in 0 until extractor.trackCount) {
                val f = extractor.getTrackFormat(i)
                val mime = f.getString(MediaFormat.KEY_MIME) ?: ""
                if (mime.startsWith("audio/")) {
                    audioTrack = i
                    format = f
                    break
                }
            }
            if (audioTrack < 0 || format == null) {
                throw IllegalArgumentException("No audio track found in file")
            }

            extractor.selectTrack(audioTrack)
            val mime = format.getString(MediaFormat.KEY_MIME)!!
            var sampleRate = if (format.containsKey(MediaFormat.KEY_SAMPLE_RATE)) format.getInteger(MediaFormat.KEY_SAMPLE_RATE) else TARGET_RATE
            var channels = if (format.containsKey(MediaFormat.KEY_CHANNEL_COUNT)) format.getInteger(MediaFormat.KEY_CHANNEL_COUNT) else 1
            var pcmEncoding = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N && format.containsKey(MediaFormat.KEY_PCM_ENCODING)) {
                format.getInteger(MediaFormat.KEY_PCM_ENCODING)
            } else {
                AudioFormat.ENCODING_PCM_16BIT
            }
            if (sampleRate !in 4_000..192_000) throw IllegalArgumentException("Invalid sample rate: $sampleRate")
            if (channels !in 1..8) throw IllegalArgumentException("Invalid channel count: $channels")

            var codec: MediaCodec? = null
            var fos: BufferedOutputStream? = null
            var totalSamples = 0L
            var phase = 0.0
            var inputDone = false
            var outputDone = false
            var idleAfterEos = 0
            val info = MediaCodec.BufferInfo()
            var shortScratch = ShortArray(4096)
            var floatScratch = FloatArray(4096)
            var monoScratch = FloatArray(4096)
            var byteScratch = ByteArray(8192)

            try {
                codec = MediaCodec.createDecoderByType(mime)
                codec.configure(format, null, null, 0)
                codec.start()

                outFile.parentFile?.mkdirs()
                fos = BufferedOutputStream(FileOutputStream(outFile), 65536)
                fos.write(ByteArray(44))

                while (!outputDone) {
                    var progressed = false
                    // Feed all ready input buffers without stalling between frames.
                    while (!inputDone) {
                        val inIdx = codec.dequeueInputBuffer(0)
                        if (inIdx < 0) break
                        val buf = codec.getInputBuffer(inIdx) ?: continue
                        progressed = true
                        val read = extractor.readSampleData(buf, 0)
                        if (read < 0) {
                            codec.queueInputBuffer(inIdx, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
                            inputDone = true
                        } else {
                            codec.queueInputBuffer(inIdx, 0, read, extractor.sampleTime.coerceAtLeast(0L), 0)
                            extractor.advance()
                        }
                    }

                    // Drain all ready output buffers in one tight pass; wait briefly only if idle.
                    var outTimeout = if (progressed) 0L else 2_000L
                    while (!outputDone) {
                        val outIdx = codec.dequeueOutputBuffer(info, outTimeout)
                        outTimeout = 0L
                        when {
                            outIdx == MediaCodec.INFO_TRY_AGAIN_LATER -> {
                                if (inputDone && ++idleAfterEos > 500) {
                                    outputDone = true
                                }
                                break
                            }
                            outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> {
                                idleAfterEos = 0
                                val outFmt = codec.outputFormat
                                if (outFmt.containsKey(MediaFormat.KEY_SAMPLE_RATE)) {
                                    val sr = outFmt.getInteger(MediaFormat.KEY_SAMPLE_RATE)
                                    if (sr !in 4_000..192_000) throw IllegalArgumentException("Invalid decoded sample rate: $sr")
                                    sampleRate = sr
                                }
                                if (outFmt.containsKey(MediaFormat.KEY_CHANNEL_COUNT)) {
                                    val ch = outFmt.getInteger(MediaFormat.KEY_CHANNEL_COUNT)
                                    if (ch !in 1..8) throw IllegalArgumentException("Invalid decoded channels: $ch")
                                    channels = ch
                                }
                                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N && outFmt.containsKey(MediaFormat.KEY_PCM_ENCODING)) {
                                    pcmEncoding = outFmt.getInteger(MediaFormat.KEY_PCM_ENCODING)
                                }
                            }
                            outIdx >= 0 -> {
                                idleAfterEos = 0
                                val outBuf = codec.getOutputBuffer(outIdx)
                                if (outBuf != null && info.size > 0) {
                                    outBuf.position(info.offset)
                                    outBuf.limit(info.offset + info.size)
                                    val ch = channels.coerceIn(1, 8)
                                    val isFloatPcm = pcmEncoding == AudioFormat.ENCODING_PCM_FLOAT
                                    val sampleCount = if (isFloatPcm) info.size / 4 else info.size / 2
                                    val frameCount = sampleCount / ch
                                    if (frameCount > 0) {
                                        if (isFloatPcm) {
                                            if (floatScratch.size < sampleCount) floatScratch = FloatArray(sampleCount)
                                            outBuf.order(ByteOrder.LITTLE_ENDIAN).asFloatBuffer().get(floatScratch, 0, sampleCount)
                                            if (monoScratch.size < frameCount) monoScratch = FloatArray(frameCount)
                                            if (ch == 1) {
                                                for (i in 0 until frameCount) {
                                                    val v = floatScratch[i]
                                                    monoScratch[i] = if (v.isFinite()) (v * 32767f).coerceIn(-32768f, 32767f) else 0f
                                                }
                                            } else {
                                                val invCh = 32767f / ch
                                                for (i in 0 until frameCount) {
                                                    var sum = 0f
                                                    val base = i * ch
                                                    for (c in 0 until ch) {
                                                        val v = floatScratch[base + c]
                                                        if (v.isFinite()) sum += v
                                                    }
                                                    monoScratch[i] = (sum * invCh).coerceIn(-32768f, 32767f)
                                                }
                                            }
                                            if (sampleRate == TARGET_RATE) {
                                                val needBytes = frameCount * 2
                                                if (byteScratch.size < needBytes) byteScratch = ByteArray(needBytes)
                                                for (i in 0 until frameCount) {
                                                    val s = monoScratch[i].roundToInt().coerceIn(-32768, 32767)
                                                    byteScratch[i * 2] = (s and 0xFF).toByte()
                                                    byteScratch[i * 2 + 1] = ((s shr 8) and 0xFF).toByte()
                                                }
                                                fos.write(byteScratch, 0, needBytes)
                                                totalSamples += frameCount
                                            } else {
                                                val step = sampleRate.toDouble() / TARGET_RATE.toDouble()
                                                val maxOutBytes = ((frameCount / step).toInt() + 4) * 2
                                                if (byteScratch.size < maxOutBytes) byteScratch = ByteArray(maxOutBytes)
                                                var outPos = 0
                                                while (phase < frameCount) {
                                                    val idx = phase.toInt().coerceIn(0, frameCount - 1)
                                                    val next = (idx + 1).coerceAtMost(frameCount - 1)
                                                    val frac = (phase - idx).toFloat()
                                                    val v = monoScratch[idx] * (1f - frac) + monoScratch[next] * frac
                                                    val s = v.roundToInt().coerceIn(-32768, 32767)
                                                    if (outPos + 1 < byteScratch.size) {
                                                        byteScratch[outPos++] = (s and 0xFF).toByte()
                                                        byteScratch[outPos++] = ((s shr 8) and 0xFF).toByte()
                                                        totalSamples++
                                                    }
                                                    phase += step
                                                }
                                                phase -= frameCount
                                                if (outPos > 0) fos.write(byteScratch, 0, outPos)
                                            }
                                        } else {
                                            if (shortScratch.size < sampleCount) shortScratch = ShortArray(sampleCount)
                                            outBuf.order(ByteOrder.LITTLE_ENDIAN).asShortBuffer().get(shortScratch, 0, sampleCount)
                                            if (sampleRate == TARGET_RATE && ch == 1) {
                                                val needBytes = frameCount * 2
                                                if (byteScratch.size < needBytes) byteScratch = ByteArray(needBytes)
                                                for (i in 0 until frameCount) {
                                                    val s = shortScratch[i].toInt()
                                                    byteScratch[i * 2] = (s and 0xFF).toByte()
                                                    byteScratch[i * 2 + 1] = ((s shr 8) and 0xFF).toByte()
                                                }
                                                fos.write(byteScratch, 0, needBytes)
                                                totalSamples += frameCount
                                            } else {
                                                if (monoScratch.size < frameCount) monoScratch = FloatArray(frameCount)
                                                if (ch == 1) {
                                                    for (i in 0 until frameCount) monoScratch[i] = shortScratch[i].toFloat()
                                                } else {
                                                    val invCh = 1f / ch
                                                    for (i in 0 until frameCount) {
                                                        var sum = 0f
                                                        val base = i * ch
                                                        for (c in 0 until ch) sum += shortScratch[base + c].toFloat()
                                                        monoScratch[i] = sum * invCh
                                                    }
                                                }

                                                if (sampleRate == TARGET_RATE) {
                                                    val needBytes = frameCount * 2
                                                    if (byteScratch.size < needBytes) byteScratch = ByteArray(needBytes)
                                                    for (i in 0 until frameCount) {
                                                        val s = monoScratch[i].roundToInt().coerceIn(-32768, 32767)
                                                        byteScratch[i * 2] = (s and 0xFF).toByte()
                                                        byteScratch[i * 2 + 1] = ((s shr 8) and 0xFF).toByte()
                                                    }
                                                    fos.write(byteScratch, 0, needBytes)
                                                    totalSamples += frameCount
                                                } else {
                                                    val step = sampleRate.toDouble() / TARGET_RATE.toDouble()
                                                    val maxOutBytes = ((frameCount / step).toInt() + 4) * 2
                                                    if (byteScratch.size < maxOutBytes) byteScratch = ByteArray(maxOutBytes)
                                                    var outPos = 0
                                                    while (phase < frameCount) {
                                                        val idx = phase.toInt().coerceIn(0, frameCount - 1)
                                                        val next = (idx + 1).coerceAtMost(frameCount - 1)
                                                        val frac = (phase - idx).toFloat()
                                                        val v = monoScratch[idx] * (1f - frac) + monoScratch[next] * frac
                                                        val s = v.roundToInt().coerceIn(-32768, 32767)
                                                        if (outPos + 1 < byteScratch.size) {
                                                            byteScratch[outPos++] = (s and 0xFF).toByte()
                                                            byteScratch[outPos++] = ((s shr 8) and 0xFF).toByte()
                                                            totalSamples++
                                                        }
                                                        phase += step
                                                    }
                                                    phase -= frameCount
                                                    if (outPos > 0) fos.write(byteScratch, 0, outPos)
                                                }
                                            }
                                        }
                                        if (totalSamples > MAX_OUTPUT_SAMPLES) {
                                            throw IllegalArgumentException("Audio recording exceeds maximum supported length (4 hours)")
                                        }
                                    }
                                }
                                codec.releaseOutputBuffer(outIdx, false)
                                if ((info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) {
                                    outputDone = true
                                }
                            }
                        }
                    }
                }
            } catch (e: Exception) {
                try { fos?.close() } catch (_: Exception) {}
                fos = null
                outFile.delete()
                throw e
            } finally {
                try { codec?.stop() } catch (_: Exception) {}
                try { codec?.release() } catch (_: Exception) {}
                try { fos?.flush() } catch (_: Exception) {}
                try { fos?.close() } catch (_: Exception) {}
            }

            writeWavHeader(outFile, totalSamples * 2L, TARGET_RATE, 1, 16)
            return outFile
        } finally {
            extractor.release()
            try { afd?.close() } catch (_: Exception) {}
            try { fis?.close() } catch (_: Exception) {}
        }
    }

    fun writeWavHeader(file: File, dataBytes: Long, sampleRate: Int, channels: Int, bitsPerSample: Int) {
        val byteRate = sampleRate * channels * bitsPerSample / 8
        val blockAlign = channels * bitsPerSample / 8
        val chunkSize = 36L + dataBytes
        val header = ByteArray(44)
        fun putStr(off: Int, s: String) { for (i in s.indices) header[off + i] = s[i].code.toByte() }
        fun putInt(off: Int, v: Int) {
            header[off] = (v and 0xFF).toByte()
            header[off + 1] = ((v shr 8) and 0xFF).toByte()
            header[off + 2] = ((v shr 16) and 0xFF).toByte()
            header[off + 3] = ((v shr 24) and 0xFF).toByte()
        }
        fun putShort(off: Int, v: Int) {
            header[off] = (v and 0xFF).toByte()
            header[off + 1] = ((v shr 8) and 0xFF).toByte()
        }
        putStr(0, "RIFF")
        putInt(4, chunkSize.toInt())
        putStr(8, "WAVE")
        putStr(12, "fmt ")
        putInt(16, 16)
        putShort(20, 1) // PCM
        putShort(22, channels)
        putInt(24, sampleRate)
        putInt(28, byteRate)
        putShort(32, blockAlign)
        putShort(34, bitsPerSample)
        putStr(36, "data")
        putInt(40, dataBytes.toInt())

        RandomAccessFile(file, "rw").use { raf ->
            raf.seek(0)
            raf.write(header)
        }
    }
}
