// SPDX-License-Identifier: GPL-3.0-or-later
package org.niribridge.android

import android.app.*
import android.content.*
import android.graphics.Point
import android.graphics.Rect
import android.hardware.display.DisplayManager
import android.hardware.usb.UsbAccessory
import android.hardware.usb.UsbManager
import android.net.LocalServerSocket
import android.util.Base64
import android.os.*
import android.view.Display
import java.io.*
import java.net.Inet4Address
import javax.net.ssl.SSLSocket
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread
import org.json.JSONObject

internal fun UsbManager.bridgeAccessory(): UsbAccessory? = accessoryList?.singleOrNull {
    it.manufacturer == "NiriBridge" && it.model == "NiriBridge" && it.version == "1"
}

internal data class Connection(val status: Int, val running: Boolean = false, val adb: Boolean = false,
                               val overlay: Boolean = false, val lan: Boolean = false,
                               val pending: String? = null, val keyboard: Boolean = false)

internal object State {
    // UI listener and connection updates run only on the main thread.
    var listener: ((Connection) -> Unit)? = null
    @Volatile var current = Connection(R.string.idle)
        set(value) {
            if (field == value) return
            field = value
            listener?.invoke(value)
        }

    @Volatile var test: TestStats? = null
    @Volatile var testBounds: Rect? = null
    val fixture get() = test != null && testBounds != null
    @Volatile var session: Session? = null
    @Volatile var keyboard: LocalKeyboard? = null
}

class BridgeService : Service() {
    companion object {
        const val START_LAN = "lan"
        const val START_USB = "usb"
        const val START_ADB = "adb"
        const val STOP = "stop"
        private const val CHANNEL = "sharing"
    }

    private val main = Handler(Looper.getMainLooper())
    @Volatile private var session = Session(SystemClock::elapsedRealtime)
    private val stopped = AtomicBoolean(false)
    private val lockScreen by lazy { getSystemService(KeyguardManager::class.java)!! }
    private val power by lazy { getSystemService(PowerManager::class.java)!! }
    private val screen by lazy { getSystemService(DisplayManager::class.java)!!.getDisplay(Display.DEFAULT_DISPLAY)!! }
    private val edge by lazy { EdgeReturn(this, screen, session) }
    private val notifications by lazy { getSystemService(NotificationManager::class.java)!! }
    @Volatile private var listener: Closeable? = null
    @Volatile private var channel: Closeable? = null
    @Volatile private var overlayShown = false
    @Volatile private var challenge: String? = null
    @Volatile private var lastWrite = 0L
    private var adb = false
    private var lan = false
    private var allowReconnect = false
    @Volatile private var pending: String? = null
    @Volatile private var address: Inet4Address? = null
    @Volatile private var peer: String? = null
    private var checkNetworkAt = 0L
    private var started = false
    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == Intent.ACTION_SCREEN_OFF) finishSharing(R.string.locked)
            if (!lan && !adb && intent.action == UsbManager.ACTION_USB_ACCESSORY_DETACHED) finishSharing(R.string.detached)
        }
    }

    override fun onBind(intent: Intent) = null

    private fun notification(text: Int): Notification {
        val flags = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        val stop = PendingIntent.getService(this, 1, Intent(this, BridgeService::class.java).setAction(STOP), flags)
        val open = PendingIntent.getActivity(this, 2, Intent(this, MainActivity::class.java), flags)
        return Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.notify).setContentTitle(getString(R.string.app_name))
            .setContentText(getString(text)).setContentIntent(open).setOngoing(true).setOnlyAlertOnce(true)
            .addAction(Notification.Action.Builder(null, getString(R.string.stop), stop).build()).build()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, id: Int): Int {
        val action = intent?.action
        if (action != START_USB && action != START_ADB && action != START_LAN) {
            finishSharing(R.string.idle)
            return START_NOT_STICKY
        }
        if (started || stopped.get()) return START_NOT_STICKY
        adb = action == START_ADB
        lan = action == START_LAN
        allowReconnect = lan && getSharedPreferences("ui", MODE_PRIVATE).getBoolean("reconnect", false)
        notifications.createNotificationChannel(NotificationChannel(CHANNEL,
            getString(R.string.channel), NotificationManager.IMPORTANCE_LOW))
        startForeground(1, notification(R.string.waiting))
        val filter = IntentFilter(Intent.ACTION_SCREEN_OFF).apply { addAction(UsbManager.ACTION_USB_ACCESSORY_DETACHED) }
        if (Build.VERSION.SDK_INT >= 33) registerReceiver(receiver, filter, RECEIVER_NOT_EXPORTED)
        else registerReceiver(receiver, filter)
        started = true
        State.current = Connection(R.string.waiting, true, adb, lan = lan)
        State.session = session
        if (lan) State.keyboard = runCatching { LocalKeyboard(this) }.getOrNull()
        thread(name = "phone-link", isDaemon = true) {
            try {
                when {
                    lan -> listenWifi()
                    adb -> listenLocal()
                    else -> openAccessory()
                }
            } catch (_: Exception) {
                finishSharing(R.string.failed)
            }
        }
        main.post(checkLink)
        return START_NOT_STICKY
    }

    private val checkLink = object : Runnable {
        override fun run() {
            if (stopped.get()) return
            if (!ready()) return finishSharing(R.string.locked)
            val current = session
            val sent = lastWrite
            if (sent != 0L && SystemClock.elapsedRealtime() - sent > (if (challenge == null) 5000L else current.timeout())) {
                disconnect(current)
            }
            if (lan && SystemClock.elapsedRealtime() >= checkNetworkAt) {
                checkNetworkAt = SystemClock.elapsedRealtime() + 500L
                if (address != null && address != wifiAddress()) return finishSharing(R.string.wifi_missing)
                if (peer != null && !allowed()) return finishSharing(R.string.detached)
            }
            val snap = runCatching { current.snapshot() }.getOrElse {
                disconnect(current)
                if (!stopped.get()) main.postDelayed(this, 100L)
                return
            }
            if (stopped.get()) return
            val status = when {
                pending != null -> R.string.pair
                lan && !LanInput.available() -> R.string.waiting_access
                !snap.connected -> R.string.waiting
                snap.active -> R.string.active
                else -> R.string.connected
            }
            if (State.current.status != status) notifications.notify(1, notification(status))
            overlayShown = if (lan) snap.active else edge.update(if (snap.active && snap.exit == null) snap.edge else null)
            if (lan) State.keyboard?.tick(snap.active && snap.exit == null)
            State.current = Connection(status, true, adb, overlayShown, lan, pending, State.keyboard?.available == true)
            main.postDelayed(this, 100L)
        }
    }

    private fun allowed(): Boolean {
        val pin = peer ?: return false
        return !stopped.get() && pins().getBoolean(pin, false) && LanInput.available() && ready()
    }

    private fun listenWifi() {
        val wifi = wifiAddress() ?: return finishSharing(R.string.wifi_missing)
        address = wifi
        tlsServer(Identity(true).key, wifi).use { server ->
            listener = server
            while (!stopped.get()) {
                val client = server.accept() as SSLSocket
                client.use {
                    channel = it
                    val pin = try {
                        it.authenticate(wifi)
                    } catch (_: Exception) {
                        return@use
                    }
                    if (stopped.get() || !ready()) return finishSharing(R.string.locked)
                    val trusted = pins().getBoolean(pin, false)
                    if (!trusted || !LanInput.available()) {
                        if (!trusted && (pending == null || pending?.let { p -> pins().getBoolean(p, false) } == true)) {
                            pending = pin
                        }
                        if (pending == pin && trusted) pending = null
                        val reason = if (trusted) "accessibility" else "pending"
                        try {
                            it.outputStream.write(("{\"v\":1,\"pairing\":\"" + reason + "\"}\n").toByteArray())
                            it.outputStream.flush()
                        } catch (_: IOException) { }
                        return@use
                    }
                    pending = null
                    peer = pin
                    it.soTimeout = 4750
                    val current = session
                    try {
                        communicate(it.inputStream, it.outputStream)
                    } catch (_: Exception) {
                        disconnect(current)
                    }
                }
            }
        }
    }

    // adbd, running as shell, bridges the approved USB debugging session to this socket.
    private fun listenLocal() {
        LocalServerSocket(packageName).use { server ->
            listener = server
            while (!stopped.get()) {
                val client = server.accept()
                client.use {
                    if (it.peerCredentials.uid != 2000) return@use
                    channel = it
                    communicate(it.inputStream, it.outputStream)
                    return
                }
            }
        }
    }

    private fun openAccessory() {
        val usb = getSystemService(UsbManager::class.java)!!
        val accessory = usb.bridgeAccessory() ?: return finishSharing(R.string.unavailable)
        if (!usb.hasPermission(accessory)) return finishSharing(R.string.denied)
        if (Build.VERSION.SDK_INT >= 36) {
            usb.openAccessoryInputStream(accessory).use { input ->
                usb.openAccessoryOutputStream(accessory).use { output ->
                    channel = Closeable { try { output.close() } finally { input.close() } }
                    communicate(input, output)
                }
            }
        } else {
            val fd = usb.openAccessory(accessory) ?: return finishSharing(R.string.failed)
            fd.use {
                channel = it
                communicate(FileInputStream(it.fileDescriptor), FileOutputStream(it.fileDescriptor))
            }
        }
    }

    private fun ready() = power.isInteractive && screen.state == Display.STATE_ON &&
        !lockScreen.isDeviceLocked && !lockScreen.isKeyguardLocked

    @Suppress("DEPRECATION")
    private fun communicate(input: InputStream, output: OutputStream) {
        if (stopped.get()) return
        val current = session
        val start = SystemClock.elapsedRealtime()
        lastWrite = start
        thread(name = "phone-state", isDaemon = true) {
            try {
                val size = Point()
                val identity = Identity(lan)
                var seq = 0L
                while (!stopped.get() && session === current) {
                    val nonce = challenge
                    if (nonce == null) {
                        if (SystemClock.elapsedRealtime() - start > 5000L) break
                        Thread.sleep(10)
                        continue
                    }
                    val s = current.snapshot()
                    if (!s.connected && SystemClock.elapsedRealtime() - start > 5000L) break
                    if (!ready()) return@thread finishSharing(R.string.locked)
                    screen.getRealSize(size)
                    if (lan && !allowed()) break
                    val test = State.test
                    val fixture = State.fixture && lan
                    val msg = JSONObject().put("v", 1).put("ready", true)
                        .put("width", size.x).put("height", size.y).put("rotation", screen.rotation * 90)
                        .put("active", s.active).put("exit", s.exit ?: JSONObject.NULL)
                        .put("overlay", overlayShown).put("test", test != null)
                    if (lan) msg.put("multi", true).put("timed", true).put("projection", true)
                    s.along?.let { msg.put("along", it) }
                    if (fixture) msg.put("fixture", true)
                    test?.appendCounts(msg)
                    identity.sign(msg, nonce, ++seq)
                    if (stopped.get() || session !== current || !ready()) break
                    if (test !== State.test || fixture != (State.fixture && lan)) continue
                    if (lan) current.sent(seq)
                    output.write((msg.toString() + "\n").toByteArray())
                    output.flush()
                    if (current === session) lastWrite = SystemClock.elapsedRealtime()
                    Thread.sleep(80)
                }
            } catch (_: Exception) { /* A closed link always revokes this session. */ }
            disconnect(current)
        }
        try {
            readFrames(input) { line ->
                require(!stopped.get() && session === current)
                val msg = JSONObject(line)
                require(msg.get("v") == 1)
                val ack = if (lan && msg.has("ack")) msg.getLong("ack") else null
                val extra = if (ack != null) 1 else 0
                if (lan && !current.fresh(ack)) {
                    LanInput.pause()
                    return@readFrames
                }
                if (lan && msg.has("report")) {
                    val state = current.snapshot()
                    require(msg.length() == 3 + extra && challenge != null && allowed())
                    if (!state.active || state.exit != null) return@readFrames
                    val id = msg.get("id") as Int
                    val report = Base64.decode(msg.getString("report"), Base64.NO_WRAP)
                    require((id == 1 && report.size == 8) || (id == 2 && report.size == 5))
                    LanInput.report(id, report, ack)
                    return@readFrames
                }
                val multiple = msg.has("edges")
                val projected = msg.has("map")
                require(msg.length() == extra + (if (multiple) 5 else 4) + (if (projected) 1 else 0))
                val nonce = msg.get("nonce") as String
                require(nonce.length == 44 && Base64.encodeToString(
                    Base64.decode(nonce, Base64.NO_WRAP), Base64.NO_WRAP) == nonce)
                require(challenge == null || challenge == nonce)
                val old = current.snapshot()
                val active = msg.get("active") as Boolean
                val side = msg.get("edge") as String
                val allowedExits = if (multiple) {
                    require(lan && active)
                    val edges = msg.getJSONArray("edges")
                    require(edges.length() in 1..4)
                    (0 until edges.length()).map { edges.get(it) as String }.toSet()
                        .also { require(it.size == edges.length()) }
                } else setOf(side)
                val map = if (projected) {
                    require(lan && active)
                    val layout = msg.getJSONObject("map")
                    val spans = layout.getJSONArray("spans")
                    require(spans.length() in 1..16)
                    Projection(layout.getInt("at"), (0 until spans.length()).map { i ->
                        val span = spans.getJSONArray(i)
                        Span(span.getString(0), span.getInt(1), span.getInt(2))
                    })
                } else null
                synchronized(this) {
                    require(!stopped.get() && session === current)
                    current.receive(active, side, allowedExits, map)
                    if (lan) {
                        require(allowed())
                        if (old.active && !active) LanInput.end()
                        if (active && !old.active) {
                            LanInput.begin(side, current::requestReturn)
                        }
                    }
                    challenge = nonce
                }
            }
        } finally {
            disconnect(current)
        }
    }

    // A closing reader/writer from the previous transport must never close the next one.
    @Synchronized
    private fun disconnect(current: Session) {
        if (current !== session || stopped.get()) return
        if (!allowReconnect || !ready() || !LanInput.available()) return finishSharing(R.string.detached)
        val old = channel
        peer = null
        channel = null
        challenge = null
        overlayShown = false
        lastWrite = 0L
        LanInput.end()
        session = Session(SystemClock::elapsedRealtime)
        State.session = session
        thread(name = "close-peer", isDaemon = true) {
            try { old?.close() } catch (_: IOException) { }
        }
    }

    @Synchronized
    private fun finishSharing(status: Int) {
        if (!stopped.compareAndSet(false, true)) return
        if (lan) {
            LanInput.end()
            State.keyboard?.close()
            State.keyboard = null
        }
        main.post {
            if (State.session === session) {
                State.session = null
                val reason = when {
                    lan && status == R.string.detached -> R.string.lan_detached
                    else -> status
                }
                State.current = Connection(reason)
            }
            stopSelf()
        }
        thread(name = "close-link", isDaemon = true) {
            try { listener?.close() } catch (_: IOException) { }
            try { channel?.close() } catch (_: IOException) { }
        }
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        if (!lan) finishSharing(R.string.idle)
        super.onTaskRemoved(rootIntent)
    }

    override fun onDestroy() {
        finishSharing(R.string.idle)
        if (started) {
            main.removeCallbacks(checkLink)
            unregisterReceiver(receiver)
            if (!lan) edge.update(null)
        }
        super.onDestroy()
    }
}
