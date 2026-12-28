// SPDX-License-Identifier: GPL-3.0-or-later
package org.niribridge.android

import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.database.Cursor
import android.hardware.input.InputManager
import android.net.Uri
import android.os.Binder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.os.SystemClock
import android.system.Os
import android.system.OsConstants
import java.io.DataInputStream
import java.io.File
import java.io.FileNotFoundException
import java.io.IOException
import java.nio.ByteBuffer

private const val SOURCE = "content://org.niribridge.android.keyboard/v1"
private const val IDLE = 0
private const val INPUT = 1
private const val KEEP = 2
private val neutral = ByteArray(8)

// Android's content command carries a read-only descriptor over Binder.
// No URI grants, stored rows, incoming commands or network listener.
class KeyboardPipe : ContentProvider() {
    override fun onCreate() = true
    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        if (Binder.getCallingUid() != 2000 || mode != "r" || uri.toString() != SOURCE)
            throw FileNotFoundException()
        return State.keyboard?.open() ?: throw FileNotFoundException()
    }
    override fun getType(uri: Uri): String? = null
    override fun query(uri: Uri, projection: Array<out String>?, selection: String?,
                       selectionArgs: Array<out String>?, sortOrder: String?): Cursor? = null
    override fun insert(uri: Uri, values: ContentValues?): Uri? = null
    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?) = 0
    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?) = 0
}

internal class LocalKeyboard(context: Context) : AutoCloseable {
    private val devices = context.getSystemService(InputManager::class.java)!!
    private var closed = false
    @Volatile private var link: ParcelFileDescriptor.AutoCloseOutputStream? = null
    val available: Boolean get() = link != null && devices.inputDeviceIds.any { id ->
        val device = devices.getInputDevice(id)
        device?.name == "NiriBridge Keyboard" && device.vendorId == 4617 && device.productId == 16641
    }

    @Synchronized fun open(): ParcelFileDescriptor {
        if (closed || link != null) throw FileNotFoundException()
        val (read, write) = ParcelFileDescriptor.createPipe()
        try {
            val fd = write.fileDescriptor
            val flags = Os.fcntlInt(fd, OsConstants.F_GETFL, 0)
            Os.fcntlInt(fd, OsConstants.F_SETFL, flags or OsConstants.O_NONBLOCK)
            link = ParcelFileDescriptor.AutoCloseOutputStream(write)
            return read
        } catch (error: Exception) {
            read.close()
            write.close()
            throw FileNotFoundException()
        }
    }

    @Synchronized private fun send(action: Int, data: ByteArray): Boolean {
        val stream = link ?: return false
        return try {
            stream.write(ByteBuffer.allocate(17).put(action.toByte()).putLong(SystemClock.elapsedRealtime())
                .put(data).array())
            true
        } catch (_: IOException) {
            disconnect()
            false
        }
    }

    fun report(data: ByteArray) = data.size == 8 && send(INPUT, data)
    fun tick(active: Boolean) = send(if (active) KEEP else IDLE, neutral)
    private fun disconnect() {
        try { link?.close() } catch (_: IOException) { }
        link = null
    }
    @Synchronized override fun close() {
        closed = true
        disconnect()
    }
}

/** Optional app_process entry point, started manually over USB once per boot.
 * No TCP socket, input reader, command protocol, file writes or boot service. */
object PhoneKeyboard {
    private val descriptor = intArrayOf(5,1,9,6,161,1,5,7,25,224,41,231,21,0,37,1,117,1,149,8,129,2,
        117,8,149,1,129,1,25,0,41,164,38,164,0,149,6,129,0,192)

    @JvmStatic fun main(args: Array<String>) {
        require(Process.myUid() == 2000)
        val uid = args.single().toInt()
        require(uid >= 10000)
        val apk = File(checkNotNull(System.getenv("CLASSPATH")))
        while (apk.isFile) {
            // Only attempt to obtain the app pipe when its process is running.
            val owner = ProcessBuilder("/system/bin/pidof", "org.niribridge.android").start()
            val pid = owner.inputStream.bufferedReader().use { it.readText() }.trim().toIntOrNull()
            owner.waitFor()
            if (pid != null && File("/proc/$pid").let { runCatching { Os.stat(it.path).st_uid }.getOrNull() } == uid) {
                val pipe = ProcessBuilder("/system/bin/content", "read", "--user", "0", "--uri", SOURCE).start()
                try {
                    val input = DataInputStream(pipe.inputStream)
                    if (input.read() in listOf(IDLE, KEEP)) {
                        input.readLong()
                        input.readFully(ByteArray(8))
                        if (apk.isFile) serve(input, pipe, apk)
                    }
                } catch (_: IOException) {
                    // The app closed the pipe or sharing is off.
                } finally {
                    pipe.destroy()
                    pipe.waitFor()
                }
            }
            Thread.sleep(1500)
        }
    }

    private fun serve(input: DataInputStream, pipe: java.lang.Process, apk: File) {
        val child = ProcessBuilder("/system/bin/hid", "-").start()
        try {
            val stream = child.outputStream.bufferedWriter()
            fun emit(data: ByteArray) {
                val report = data.joinToString(",") { (it.toInt() and 255).toString() }
                stream.write("""{"id":1,"command":"report","report":[$report]}""")
                stream.newLine()
                stream.flush()
            }
            val desc = descriptor.joinToString(",")
            stream.write("""{"id":1,"command":"register","name":"NiriBridge Keyboard","bus":"usb","vid":4617,"pid":16641,"descriptor":[$desc]}""")
            stream.newLine()
            stream.flush()
            Thread.sleep(450)
            emit(neutral)
            var last = SystemClock.elapsedRealtime()
            var held = false
            while (child.isAlive && pipe.isAlive) {
                if (input.available() < 17) {
                    val age = SystemClock.elapsedRealtime() - last
                    if (age > 200L && held) { emit(neutral); held = false }
                    if (age > 4500L) break
                    Thread.sleep(5)
                    continue
                }
                val action = input.readUnsignedByte()
                val whenSent = input.readLong()
                val report = ByteArray(8)
                input.readFully(report)
                // Discard stale startup ticks. Never replay a delayed key.
                if (SystemClock.elapsedRealtime() - whenSent !in 0L..200L) {
                    if (held) { emit(neutral); held = false }
                    continue
                }
                last = SystemClock.elapsedRealtime()
                if (!apk.isFile) break
                when (action) {
                    KEEP -> Unit
                    IDLE -> if (held) { emit(neutral); held = false }
                    INPUT -> {
                        if (report[1].toInt() != 0 || (2..7).any {
                                val usage = report[it].toInt() and 255
                                usage != 0 && (usage !in 4..164 || usage == 102)
                            }) break
                        emit(report)
                        held = !report.contentEquals(neutral)
                    }
                    else -> break
                }
            }
        } finally {
            try { child.outputStream.close() } catch (_: IOException) { }
            if (!child.waitFor(250, java.util.concurrent.TimeUnit.MILLISECONDS)) child.destroy()
        }
    }
}
