// SPDX-License-Identifier: GPL-3.0-or-later
package org.niribridge.android

import android.app.*
import android.content.*
import android.content.pm.PackageManager
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.hardware.usb.UsbManager
import android.net.Uri
import android.os.*
import android.provider.Settings
import android.view.*
import android.widget.*
import org.json.JSONObject

internal class TestStats {
    @Volatile var keys = 0
    @Volatile var clicks = 0
    @Volatile var moves = 0
    @Volatile var scrolls = 0
    @Volatile var shortcuts = 0
    var position = "–"
    // Only pretranslated categories on the foreground test page. Never send
    // exception strings or device details to logs or the connected computer.
    @Volatile var issue = 0

    fun appendCounts(msg: JSONObject) {
        msg.put("keys", keys).put("clicks", clicks).put("moves", moves)
            .put("scrolls", scrolls).put("shortcuts", shortcuts)
    }
}

private const val WHITE = 0xffedf5ff.toInt()
private const val MUTED = 0xffb2c3da.toInt()
private const val MINT = 0xff79e2c8.toInt()

class MainActivity : Activity() {
    private val preferences by lazy { getSharedPreferences("ui", MODE_PRIVATE) }
    private val usb by lazy { getSystemService(UsbManager::class.java)!! }
    private val permission by lazy { "$packageName.ACCESSORY" }
    private lateinit var screen: LinearLayout
    private lateinit var status: TextView
    private lateinit var start: Button
    private lateinit var release: Button
    private lateinit var overlay: Switch
    private lateinit var reconnect: Switch
    private lateinit var reconnectHint: TextView
    private var editor: TestEditor? = null
    private lateinit var consent: TextView
    private lateinit var lanChoice: RadioButton
    private lateinit var network: TextView
    private lateinit var access: Button
    private lateinit var typing: Button
    private lateinit var trusted: LinearLayout
    private lateinit var edgeHint: TextView
    private var identity: String? = null
    private var pairing: AlertDialog? = null
    private var offered: String? = null
    private val refreshTest = object : Runnable {
        override fun run() {
            if (testing && resumed) {
                updateTest()
                refresh()
                screen.postDelayed(this, 200)
            }
        }
    }
    private lateinit var usbChoice: RadioButton
    private lateinit var adbChoice: RadioButton
    private lateinit var statsText: TextView
    private var testing = false
    private var resumed = false
    private var pendingMode: String? = null
    private var stats = TestStats()
    private var wantsOverlay = false
    private var permissionPending = false
    private val result = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action != permission || !permissionPending) return
            permissionPending = false
            if (usb.bridgeAccessory()?.let(usb::hasPermission) == true) startSession(BridgeService.START_USB)
            else State.current = Connection(R.string.denied)
        }
    }

    private fun dp(size: Int) = (size * resources.displayMetrics.density).toInt()
    private fun shape(color: Int) = GradientDrawable().apply {
        setColor(color)
        cornerRadius = dp(14).toFloat()
    }

    private fun <T : View> add(view: T, top: Int): T {
        screen.addView(view, LinearLayout.LayoutParams(-1, -2).apply { topMargin = dp(top) })
        return view
    }
    private fun text(id: Int, size: Int, color: Int, top: Int) = add(TextView(this).apply {
        setText(id)
        textSize = size.toFloat()
        setTextColor(color)
        if (size >= 18) setTypeface(typeface, Typeface.BOLD)
    }, top)

    private fun button(id: Int, primary: Boolean = false, action: () -> Unit) =
        add(Button(this).apply {
            setText(id)
            isAllCaps = false
            textSize = 16f
            setTextColor(WHITE)
            background = shape(if (primary) 0xff265eb9.toInt() else 0xff253c56.toInt())
            minHeight = dp(52)
            setOnClickListener { action() }
        }, 14)

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        if (Build.VERSION.SDK_INT >= 33) registerReceiver(result, IntentFilter(permission), RECEIVER_NOT_EXPORTED)
        else registerReceiver(result, IntentFilter(permission))
        val scroll = ScrollView(this).apply {
            isFillViewport = true
            setOnApplyWindowInsetsListener { _, insets ->
                val sides = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
                setPadding(sides.left, sides.top, sides.right, sides.bottom)
                insets
            }
        }
        screen = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(24), dp(20), dp(24), dp(28))
        }
        scroll.addView(screen)
        setContentView(scroll)
        if (saved?.getBoolean("testing") == true) showTest() else showMain()
        kotlin.concurrent.thread(name = "identity", isDaemon = true) {
            val pin = runCatching { Identity(true).fingerprint }.getOrNull()
            runOnUiThread {
                identity = pin
                if (!isDestroyed && !testing) showMode()
            }
        }
    }

    private fun showMain() {
        testing = false
        screen.removeCallbacks(refreshTest)
        updateTest()
        editor = null
        (screen.parent as? ScrollView)?.scrollTo(0, 0)
        screen.removeAllViews()
        text(R.string.app_name, 24, WHITE, 0).apply {
            setCompoundDrawablesRelative(getDrawable(R.drawable.icon)?.apply {
                setBounds(0, 0, dp(44), dp(44))
            }, null, null, null)
            compoundDrawablePadding = dp(14)
            gravity = Gravity.CENTER_VERTICAL
        }
        status = text(R.string.idle, 26, MINT, 28)
        status.accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        consent = text(R.string.consent, 15, MUTED, 10)
        start = button(R.string.start, true) {
            if (State.current.running) stopService(Intent(this, BridgeService::class.java))
            else {
                pendingMode = when {
                    lanChoice.isChecked -> BridgeService.START_LAN
                    adbChoice.isChecked -> BridgeService.START_ADB
                    else -> BridgeService.START_USB
                }
                val requests = mutableListOf<String>()
                if (Build.VERSION.SDK_INT >= 33) requests.add(android.Manifest.permission.POST_NOTIFICATIONS)
                if (lanChoice.isChecked && Build.VERSION.SDK_INT >= 37) requests.add(android.Manifest.permission.ACCESS_LOCAL_NETWORK)
                val missing = requests.filter { checkSelfPermission(it) != PackageManager.PERMISSION_GRANTED }
                if (missing.isEmpty()) connect() else requestPermissions(missing.toTypedArray(), 1)
            }
        }
        release = button(R.string.release) { State.session?.requestReturn("stop") }
        network = text(R.string.address, 15, WHITE, 16).apply {
            setTextIsSelectable(true)
            setPadding(dp(16), dp(14), dp(16), dp(14))
            setLineSpacing(dp(3).toFloat(), 1f)
            background = shape(0xff192b42.toInt())
        }
        access = button(R.string.accessibility) {
            startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
        }
        text(R.string.mode, 18, WHITE, 22)
        val group = add(RadioGroup(this), 8)
        fun choice(id: Int) = RadioButton(this).apply {
            setId(View.generateViewId())
            setText(id)
            setTextColor(WHITE)
            minHeight = dp(48)
            group.addView(this)
        }
        lanChoice = choice(R.string.lan)
        usbChoice = choice(R.string.usb)
        adbChoice = choice(R.string.adb)
        val selected = when {
            !State.current.running -> preferences.getString("mode", BridgeService.START_LAN)
            State.current.lan -> BridgeService.START_LAN
            State.current.adb -> BridgeService.START_ADB
            else -> BridgeService.START_USB
        }
        group.check(when (selected) {
            BridgeService.START_USB -> usbChoice.id
            BridgeService.START_ADB -> adbChoice.id
            else -> lanChoice.id
        })
        overlay = add(Switch(this).apply {
            setText(R.string.edge)
            setTextColor(WHITE)
            minHeight = dp(50)
            switchPadding = dp(10)
            setOnClickListener {
                if (isChecked && !Settings.canDrawOverlays(this@MainActivity)) {
                    isChecked = false
                    wantsOverlay = true
                    runCatching { startActivity(Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION, Uri.parse("package:$packageName"))) }
                        .onFailure { Toast.makeText(context, R.string.overlay_error, Toast.LENGTH_LONG).show() }
                } else preferences.edit().putBoolean("edge", isChecked).apply()
            }
        }, 10)
        updateEdgeSwitch()
        edgeHint = text(R.string.edge_hint, 14, MUTED, 0)
        reconnect = add(Switch(this).apply {
            setText(R.string.reconnect)
            setTextColor(WHITE)
            minHeight = dp(48)
            switchPadding = dp(10)
            isChecked = preferences.getBoolean("reconnect", false)
            setOnClickListener { preferences.edit().putBoolean("reconnect", isChecked).apply() }
        }, 6)
        reconnectHint = text(R.string.reconnect_note, 14, MUTED, 0)
        button(R.string.test) { showTest() }
        typing = button(R.string.type_test) { typingTest() }
        trusted = add(LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }, 12)
        group.setOnCheckedChangeListener { _, _ -> showMode() }
        showMode()
        render(State.current)
    }

    private fun showMode() {
        val lan = lanChoice.isChecked
        consent.setText(if (lan) R.string.local_consent else R.string.consent)
        network.visibility = if (lan) View.VISIBLE else View.GONE
        access.visibility = network.visibility
        trusted.visibility = network.visibility
        reconnect.visibility = network.visibility
        reconnectHint.visibility = network.visibility
        overlay.visibility = if (lan) View.GONE else View.VISIBLE
        edgeHint.visibility = overlay.visibility
        if (!lan) return
        val address = wifiAddress()?.hostAddress?.let { "$it:$PORT" } ?: getString(R.string.wifi_missing)
        network.text = getString(R.string.address) + "  " + address + "\n" + getString(R.string.identity) +
            "\n" + (identity?.take(32)?.chunked(16)?.joinToString("\n") ?: "…")
        access.setText(if (LanInput.available()) R.string.accessibility_ready else R.string.accessibility)
        trusted.removeAllViews()
        val approved = pins().all.keys.sorted()
        if (approved.isNotEmpty()) trusted.addView(TextView(this).apply {
            textSize = 17f
            setTextColor(WHITE)
            setText(R.string.computers)
        })
        for (pin in approved) {
            trusted.addView(Button(this).apply {
                text = getString(R.string.forget) + "  " + pin.take(16)
                isAllCaps = false
                minHeight = dp(48)
                setOnClickListener {
                    AlertDialog.Builder(this@MainActivity).setTitle(R.string.revoke).setMessage(pin.take(32))
                        .setPositiveButton(R.string.forget) { _, _ ->
                            pins().edit().remove(pin).apply()
                            stopService(Intent(context, BridgeService::class.java))
                            showMode()
                        }.setNegativeButton(R.string.cancel, null).show()
                }
            })
        }
    }

    private fun offer(pin: String?) {
        if (pin == offered) return
        pairing?.dismiss()
        offered = pin
        if (pin == null || pins().getBoolean(pin, false)) return
        pairing = AlertDialog.Builder(this).setTitle(R.string.pair)
            .setMessage(getString(R.string.verify) + "\n\n" + pin.take(32).chunked(16).joinToString("\n"))
            .setCancelable(false)
            .setNegativeButton(R.string.decline) { _, _ -> stopService(Intent(this, BridgeService::class.java)) }
            .setPositiveButton(R.string.approve) { _, _ ->
                if (State.current.pending == pin && State.current.running && State.current.lan &&
                    !getSystemService(KeyguardManager::class.java)!!.isKeyguardLocked) {
                    pins().edit().putBoolean(pin, true).apply()
                    if (!testing) showMode()
                }
            }.show()
        pairing?.getButton(AlertDialog.BUTTON_POSITIVE)?.filterTouchesWhenObscured = true
    }

    private fun updateEdgeSwitch() {
        if (testing) return
        val allowed = Settings.canDrawOverlays(this)
        if (wantsOverlay && allowed) preferences.edit().putBoolean("edge", true).apply()
        wantsOverlay = false
        overlay.isChecked = allowed && preferences.getBoolean("edge", false)
    }

    private fun render(c: Connection) {
        if (resumed) offer(c.pending)
        if (testing) {
            if (c.status == R.string.active) {
                editor?.let { field ->
                    field.postDelayed({
                        if (field.isFocused && State.fixture && State.current.status == R.string.active)
                            getSystemService(android.view.inputmethod.InputMethodManager::class.java)?.restartInput(field)
                    }, 90)
                }
            }
            return
        }
        reconnect.isEnabled = !c.running
        typing.visibility = if (c.keyboard && c.lan) View.VISIBLE else View.GONE
        status.setText(c.status)
        start.setText(if (c.running) R.string.stop else R.string.start)
        release.visibility = if (c.status == R.string.active) View.VISIBLE else View.GONE
        lanChoice.isEnabled = !c.running
        usbChoice.isEnabled = !c.running
        adbChoice.isEnabled = !c.running
    }

    private fun typingTest() {
        val field = EditText(this).apply {
            isSaveEnabled = false
            setSingleLine()
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
            importantForContentCapture = View.IMPORTANT_FOR_CONTENT_CAPTURE_NO_EXCLUDE_DESCENDANTS
            imeOptions = android.view.inputmethod.EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
            showSoftInputOnFocus = false
        }
        val dialog = AlertDialog.Builder(this).setTitle(R.string.type_test).setView(field)
            .setNeutralButton(R.string.try_keys, null)
            .setPositiveButton(R.string.done, null)
            .setOnDismissListener { field.text.clear() }
            .show()
        field.requestFocus()
        dialog.getButton(AlertDialog.BUTTON_NEUTRAL).apply {
            filterTouchesWhenObscured = true
            setOnClickListener {
                if (!resumed || !field.isFocused || !field.hasWindowFocus() || !State.current.running ||
                    !State.current.keyboard || getSystemService(KeyguardManager::class.java)!!.isKeyguardLocked) return@setOnClickListener
                val keyboard = State.keyboard ?: return@setOnClickListener
                // Fixed test strokes, restricted to the focused local scratch field.
                for (key in listOf(26, 44)) {
                    if (!field.hasWindowFocus() || !field.isFocused) break
                    keyboard.report(byteArrayOf(0, 0, key.toByte(), 0, 0, 0, 0, 0))
                    keyboard.report(ByteArray(8))
                }
            }
        }
    }

    override fun onRequestPermissionsResult(code: Int, permissions: Array<out String>, grants: IntArray) {
        super.onRequestPermissionsResult(code, permissions, grants)
        if (code == 1) connect()
    }

    private fun connect() {
        val mode = pendingMode ?: return
        pendingMode = null
        if (mode == BridgeService.START_LAN && Build.VERSION.SDK_INT >= 37 &&
            checkSelfPermission(android.Manifest.permission.ACCESS_LOCAL_NETWORK) != PackageManager.PERMISSION_GRANTED) {
            State.current = Connection(R.string.local_denied)
            return
        }
        if (mode == BridgeService.START_USB) {
            val accessory = usb.bridgeAccessory() ?: run {
                State.current = Connection(R.string.unavailable)
                return
            }
            if (!usb.hasPermission(accessory)) {
                permissionPending = true
                val action = Intent(permission).setPackage(packageName)
                usb.requestPermission(accessory, PendingIntent.getBroadcast(this, 0, action, PendingIntent.FLAG_IMMUTABLE))
                return
            }
        }
        startSession(mode)
    }

    private fun startSession(mode: String) {
        preferences.edit().putString("mode", mode).apply()
        runCatching { startForegroundService(Intent(this, BridgeService::class.java).setAction(mode)) }
            .onFailure { State.current = Connection(R.string.failed) }
    }

    private fun showTest(verifyDelivery: Boolean = false) {
        State.session?.requestReturn("stop")
        screen.removeCallbacks(refreshTest)
        State.testBounds = null
        testing = true
        editor = null
        stats = TestStats()
        (screen.parent as? ScrollView)?.scrollTo(0, 0)
        screen.removeAllViews()
        text(if (verifyDelivery) R.string.fixture_on else R.string.testing, 25, MINT, 4)
        text(if (verifyDelivery) R.string.fixture_hint else R.string.test_hint, 15, MUTED, 8)
        if (verifyDelivery) {
            editor = add(TestEditor(this).apply {
                background = shape(0xff19534e.toInt())
                gravity = Gravity.CENTER
                minHeight = dp(156)
                textSize = 16f
                setOnFocusChangeListener { _, _ -> updateTest() }
            }, 16)
            editor?.apply {
                addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ -> post { updateTest() } }
                post { requestFocus(); updateTest() }
            }
        }
        statsText = text(R.string.position, 18, WHITE, 24).apply {
            setPadding(dp(24), dp(18), dp(24), dp(18))
            background = shape(0xff192b42.toInt())
            setLineSpacing(dp(10).toFloat(), 1f)
        }
        if (verifyDelivery) {
            button(R.string.end_fixture, true) { showTest() }
        } else {
            if (State.current.lan && Build.VERSION.SDK_INT >= 33) {
                button(R.string.fixture) { showTest(true) }
            }
            button(R.string.done, true) { showMain() }
            button(R.string.reset) { stats = TestStats(); updateTest(); refresh() }
        }
        button(R.string.release) { State.session?.requestReturn("stop") }
        updateTest()
        refresh()
        if (resumed) refreshTest.run()
    }

    private fun updateTest() {
        val focused = testing && resumed && hasWindowFocus()
        val bounds = if (focused) editor?.bounds() else null
        if ((State.test != null && !focused) || (State.fixture && bounds == null)) {
            if (testing && State.current.running && State.session?.let {
                    runCatching { it.snapshot().active }.getOrDefault(false)
                } == true) {
                if (stats.issue == 0) stats.issue =
                    if (!focused || editor?.isFocused != true) R.string.test_focus else R.string.test_area
            }
            State.session?.requestReturn("stop")
        }
        State.testBounds = bounds
        State.test = if (focused) stats else null
    }

    private fun refresh() {
        with(stats) {
            statsText.text = listOf(R.string.position to position, R.string.motion to moves,
                R.string.click to clicks, R.string.scroll to scrolls, R.string.keys to keys,
                R.string.shortcuts to shortcuts).joinToString("\n") { getString(it.first) + "   " + it.second } +
                if (issue == 0) "" else "\n" + getString(issue)
        }
    }

    private fun pointer(e: MotionEvent) {
        if (State.test == null || State.fixture || !e.isFromSource(InputDevice.SOURCE_MOUSE)) return
        val x = e.rawX.toInt()
        val y = e.rawY.toInt()
        stats.position = "$x, $y"
        when (e.actionMasked) {
            MotionEvent.ACTION_MOVE, MotionEvent.ACTION_HOVER_MOVE -> stats.moves++
            MotionEvent.ACTION_DOWN -> stats.clicks++
            MotionEvent.ACTION_SCROLL -> stats.scrolls++
        }
        if (e.actionMasked == MotionEvent.ACTION_HOVER_MOVE) {
            val v = window.decorView
            val s = State.session
            if (x <= 2) s?.requestReturn("left")
            if (y <= 2) s?.requestReturn("top")
            if (x >= v.width - 3) s?.requestReturn("right")
            if (y >= v.height - 3) s?.requestReturn("bottom")
        }
        refresh()
    }

    override fun dispatchGenericMotionEvent(e: MotionEvent): Boolean {
        pointer(e)
        return super.dispatchGenericMotionEvent(e)
    }

    override fun dispatchTouchEvent(e: MotionEvent): Boolean {
        pointer(e)
        return super.dispatchTouchEvent(e)
    }

    override fun dispatchKeyEvent(e: KeyEvent): Boolean {
        if (State.test != null && !State.fixture && e.action == KeyEvent.ACTION_DOWN && e.repeatCount == 0) {
            stats.keys++
            if (!KeyEvent.isModifierKey(e.keyCode) && (e.isCtrlPressed || e.isAltPressed || e.isMetaPressed || e.isShiftPressed)) {
                stats.shortcuts++
            }
            refresh()
        }
        return super.dispatchKeyEvent(e)
    }

    override fun onWindowFocusChanged(focused: Boolean) {
        super.onWindowFocusChanged(focused)
        updateTest()
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        updateTest()
        State.listener = ::render
        if (testing) refreshTest.run() else showMode()
        render(State.current)
        updateEdgeSwitch()
    }

    override fun onPause() {
        resumed = false
        screen.removeCallbacks(refreshTest)
        updateTest()
        State.listener = null
        super.onPause()
    }

    override fun onSaveInstanceState(out: Bundle) {
        out.putBoolean("testing", testing)
        super.onSaveInstanceState(out)
    }

    override fun onDestroy() {
        pairing?.dismiss()
        unregisterReceiver(result)
        super.onDestroy()
    }
}
