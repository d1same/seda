package com.seda.mobile

import android.content.Context
import java.io.File
import java.io.FileWriter
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

object SedaLog {
    private val lock = Any()

    fun log(context: Context, message: String) {
        synchronized(lock) {
            try {
                val ts = SimpleDateFormat("yyyy-MM-dd HH:mm:ss.SSS", Locale.US).format(Date())
                val f = File(context.filesDir, "seda.log")
                FileWriter(f, true).use { it.write("$ts [android] $message\n") }
            } catch (_: Exception) {}
        }
    }
}
