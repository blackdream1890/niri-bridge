// SPDX-License-Identifier: GPL-3.0-or-later
package org.niribridge.android

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.AccessibilityServiceInfo
import android.accessibilityservice.GestureDescription
import android.app.KeyguardManager
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.PixelFormat
import android.graphics.Rect
import android.hardware.display.DisplayManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.view.Display
import android.view.Gravity
import android.view.InputDevice
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.KeyEvent.*
import android.view.View
import android.view.ViewConfiguration
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import java.util.concurrent.atomic.AtomicInteger
import kotlin.math.abs
import kotlin.math.roundToInt

// At a corner use the dominant motion axis, then the original entry on ties.
// Never treat dragging, releasing a drag, or parallel travel as a crossing.
private fun crossedEdge(
    exits: Set<String>, entry: String, x: Float, y: Float, width: Float, height: Float,
    dx: Int, dy: Int
): String? {
    val horizontal = when {
        x == 0f && dx < 0 && "left" in exits -> "left"
        x == width && dx > 0 && "right" in exits -> "right"
        else -> null
    }
    val vertical = when {
        y == 0f && dy < 0 && "top" in exits -> "top"
        y == height && dy > 0 && "bottom" in exits -> "bottom"
        else -> null
    }
    return when {
        horizontal == null -> vertical
        vertical == null -> horizontal
        abs(dx) == abs(dy) && entry == vertical -> vertical
        abs(dx) >= abs(dy) -> horizontal
        else -> vertical
    }
}

/**
 * A receiver for authenticated LAN input. Enabling this service does not start
 * sharing. There is no window retrieval, keyboard monitoring or network listener.
 * Only the in-process bridge can grant a session after the user starts sharing.
 */
class LanInput : AccessibilityService() {
    private class Grant(val owner: LanInput, val session: Session, val edge: String,
                        val onEdge: (String, Int?) -> Unit) {
        val pending = AtomicInteger()
        val entered = SystemClock.elapsedRealtime()
        val test = State.test
        val fixture = State.fixture
        var setupStep = R.string.test_display
    }

    companion object {
        private val main = Handler(Looper.getMainLooper())
        @Volatile private var service: LanInput? = null
        @Volatile private var grant: Grant? = null

        fun available() = service != null

        @Synchronized fun begin(edge: String, onEdge: (String, Int?) -> Unit) {
            val receiver = service ?: return
            val session = State.session ?: return
            val old = grant
            if (old?.session === session && old.edge == edge && old.owner === receiver) return
            end()
            if (edge !in listOf("left", "top", "right", "bottom")) return
            val g = Grant(receiver, session, edge, onEdge)
            grant = g
            main.postAtTime({
                if (g === grant) {
                    if (!receiver.permitted(g)) revoke(g, "stop", R.string.test_inactive)
                    else if (runCatching { receiver.start(g) }.isFailure) revoke(g, "stop", g.setupStep)
                }
            }, g, SystemClock.uptimeMillis())
        }

        fun pause() {
            val g = grant ?: return
            main.postAtTime({ if (grant === g) g.owner.resetInput() }, g, SystemClock.uptimeMillis())
        }

        fun report(id: Int, data: ByteArray, ack: Long?) {
            val g = grant ?: return
            if ((id != 1 || data.size != 8) && (id != 2 || data.size != 5)) {
                revoke(g, "stop")
                return
            }
            val now = SystemClock.elapsedRealtime()
            if (g.pending.incrementAndGet() > 128) {
                revoke(g, "stop")
                return
            }
            val report = data.copyOf()
            main.postAtTime({
                g.pending.decrementAndGet()
                if (g === grant) {
                    if (SystemClock.elapsedRealtime() - now > 200L || !g.session.fresh(ack)) {
                        g.owner.resetInput()
                        return@postAtTime
                    }
                    val current = g.owner.permitted(g)
                    if (!current || runCatching {
                            if (id == 1) g.owner.keyboard(g, report) else g.owner.mouse(g, report)
                        }.isFailure) revoke(g, "stop", if (current) R.string.test_report else R.string.test_inactive)
                }
            }, g, SystemClock.uptimeMillis())
        }

        @Synchronized fun end() {
            val old = grant ?: return
            grant = null // Immediately invalidate posted work, even from a network thread.
            State.keyboard?.tick(false)
            main.removeCallbacksAndMessages(old)
            main.post { old.owner.clear(old) }
        }

        @Synchronized private fun revoke(g: Grant, reason: String, issue: Int = R.string.test_report, along: Int? = null) {
            if (grant !== g) return
            if (reason == "stop" && g.test?.issue == 0) g.test.issue = issue
            end()
            g.onEdge(reason, along)
        }
    }

    private val screen by lazy { getSystemService(DisplayManager::class.java)!!.getDisplay(Display.DEFAULT_DISPLAY)!! }
    private val power by lazy { getSystemService(PowerManager::class.java)!! }
    private val guard by lazy { getSystemService(KeyguardManager::class.java)!! }
    private val windows by lazy { getSystemService(WindowManager::class.java)!! }
    private var showing: Grant? = null
    private var pointer: Cursor? = null
    private var width = 0f
    private var height = 0f
    private var entryRotation = 0
    private var entryDensity = 0
    private var entryOrientation = 0
    private var x = 0f
    private var y = 0f
    private var buttons = 0
    private var heldKeys = emptySet<Int>()
    private var modifiers = 0
    private var drag: Path? = null
    private var downAt = 0L
    private var dragPoints = 0
    private var lastWheel = 0L
    private var wheelX = 0
    private var wheelY = 0
    private var wheelPending = false

    override fun onServiceConnected() {
        super.onServiceConnected()
        service = this
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) = Unit

    override fun onInterrupt() {
        grant?.takeIf { it.owner === this }?.let { revoke(it, "stop", R.string.test_interrupted) }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        // Attaching the accessibility editor can change the keyboard portion
        // of Configuration. Only actual geometry changes invalidate the cursor.
        val g = showing ?: return
        val same = runCatching {
            val bounds = windows.maximumWindowMetrics.bounds
            newConfig.densityDpi == entryDensity && newConfig.orientation == entryOrientation &&
                screen.rotation == entryRotation &&
                bounds.width() - 1f == width && bounds.height() - 1f == height
        }.getOrDefault(false)
        if (!same) revoke(g, "stop", R.string.test_display)
    }

    private fun detach() {
        if (service === this) service = null
        onInterrupt()
        showing?.let { clear(it) }
    }

    override fun onUnbind(intent: Intent?): Boolean {
        detach()
        return super.onUnbind(intent)
    }

    override fun onDestroy() {
        detach()
        super.onDestroy()
    }

    private fun permitted(g: Grant): Boolean = runCatching {
        val s = g.session.snapshot()
        g === grant && service === this && State.session === g.session &&
            State.current.running && State.current.lan &&
            g.test === State.test && g.fixture == State.fixture &&
            (!g.fixture || (g.test != null && State.testBounds != null)) &&
            s.connected && s.active && s.edge == g.edge && s.exit == null &&
            screen.state == Display.STATE_ON && power.isInteractive &&
            !guard.isDeviceLocked && !guard.isKeyguardLocked
    }.getOrDefault(false)

    private fun editor(enable: Boolean) {
        if (Build.VERSION.SDK_INT < 33) return
        val info = serviceInfo ?: return
        val ime = AccessibilityServiceInfo.FLAG_INPUT_METHOD_EDITOR
        info.flags = if (enable) info.flags or ime else info.flags and ime.inv()
        serviceInfo = info
    }

    private fun start(g: Grant) {
        showing?.let { clear(it) }
        showing = g
        val bounds = windows.maximumWindowMetrics.bounds
        width = bounds.width() - 1f
        height = bounds.height() - 1f
        check(width > 0 && height > 0)
        entryRotation = screen.rotation
        entryDensity = resources.configuration.densityDpi
        entryOrientation = resources.configuration.orientation
        val at = g.session.snapshot().projection?.let { it.entry / 1_000_000f } ?: .5f
        x = width * when (g.edge) { "left" -> .1f; "right" -> .9f; else -> at }
        y = height * when (g.edge) { "top" -> .1f; "bottom" -> .9f; else -> at }
        if (g.fixture) {
            g.setupStep = R.string.test_outside
            val area = fixtureBounds()
            x = area.exactCenterX()
            y = area.exactCenterY()
        }
        g.setupStep = R.string.test_cursor
        fun attach(fullScreen: Boolean) {
            val view = Cursor(this, bounds, fullScreen)
            windows.addView(view, view.placement(x, y))
            pointer = view
        }
        try {
            attach(true)
        } catch (_: RuntimeException) {
            // Some manufacturers restrict layout behind the system bars.
            // A compositor-inset pointer is preferable to accepting hidden input.
            attach(false)
        }
        g.setupStep = R.string.test_editor
        if (g.fixture || State.keyboard?.available != true) editor(true)
        checkState(g)
    }

    private fun fixtureBounds(): Rect {
        val r = Rect(0, 0, width.toInt(), height.toInt())
        check(r.intersect(checkNotNull(State.testBounds)))
        r.inset(4, 4)
        check(r.width() >= 12 && r.height() >= 12)
        return r
    }

    private fun checkState(g: Grant) {
        if (grant !== g) return
        if (!permitted(g)) return revoke(g, "stop", R.string.test_inactive)
        main.postAtTime({ checkState(g) }, g, SystemClock.uptimeMillis() + 80L)
    }

    private fun clear(g: Grant) {
        if (showing !== g) return
        showing = null
        try { pointer?.let { windows.removeViewImmediate(it) } } catch (_: IllegalArgumentException) { }
        pointer = null
        try { editor(false) } catch (_: IllegalStateException) { }
        resetInput()
    }

    private fun resetInput() {
        State.keyboard?.tick(false)
        heldKeys = emptySet()
        modifiers = 0
        buttons = 0
        drag = null
        wheelX = 0
        wheelY = 0
        wheelPending = false
        lastWheel = 0
    }

    private fun mouse(g: Grant, report: ByteArray) {
        val current = report[0].toInt() and 31
        val pressed = current and buttons.inv()
        val released = buttons and current.inv()
        buttons = current
        val dx = report[1].toInt()
        val dy = report[2].toInt()
        val scroll = report[3].toInt()
        val pan = report[4].toInt()
        val moved = dx != 0 || dy != 0
        if (moved) {
            val gain = resources.displayMetrics.density.coerceIn(1f, 4f) * .72f
            x = (x + dx * gain).coerceIn(0f, width)
            y = (y + dy * gain).coerceIn(0f, height)
            if (g.fixture) {
                val r = fixtureBounds()
                x = x.coerceIn(r.left.toFloat(), r.right - 1f)
                y = y.coerceIn(r.top.toFloat(), r.bottom - 1f)
            }
            pointer?.let { windows.updateViewLayout(it, it.placement(x, y)) }
            if (!g.fixture && current == 0 && released == 0 &&
                SystemClock.elapsedRealtime() - g.entered >= 450L) {
                val side = crossedEdge(g.session.snapshot().exits, g.edge, x, y, width, height, dx, dy)
                if (side != null) {
                    val fraction = if (side == "left" || side == "right") y / height else x / width
                    val at = (fraction * 1_000_000).toInt().coerceIn(0, 1_000_000)
                    if (g.session.snapshot().projection?.open(side, at) != false) return revoke(g, side, along = at)
                }
            }
        }
        // In the app's focused test panel, count packets without touching buttons.
        g.test?.let {
            it.position = "${x.toInt()}, ${y.toInt()}"
            if (moved) it.moves++
            if (g.fixture) {
                // Only the designated test editor may receive actual gestures.
                // The editor, not the packet decoder, counts their effects.
                val r = fixtureBounds()
                if (!r.contains(x.toInt(), y.toInt())) return revoke(g, "stop")
                if (released == 1 && current == 0) stroke(Path().apply { moveTo(x, y) }, 30L)
                if (scroll != 0 && current == 0) {
                    val step = minOf(r.height() * .3f, 42f * resources.displayMetrics.density)
                    val stop = (y + if (scroll > 0) step else -step).coerceIn(r.top.toFloat(), r.bottom - 1f)
                    stroke(Path().apply { moveTo(x, y); lineTo(x, stop) }, 90L)
                }
            } else {
                if (scroll != 0 || pan != 0) it.scrolls++
                if (pressed != 0) it.clicks++
            }
            drag = null
            return
        }
        if (pressed and 1 != 0) {
            drag = Path().apply { moveTo(x, y) }
            dragPoints = 0
            downAt = SystemClock.uptimeMillis()
        }
        if (moved && dragPoints < 512) drag?.let { it.lineTo(x, y); dragPoints++ }
        if (released and 1 != 0) {
            // Commit one bounded, self-terminating stroke on release. No held
            // touch can be left behind if the transport disappears mid-drag.
            val path = drag
            drag = null
            if (path != null) {
                path.lineTo(x, y)
                val held = SystemClock.uptimeMillis() - downAt
                val duration = when {
                    dragPoints > 0 -> held.coerceIn(50L, 640L)
                    held >= ViewConfiguration.getLongPressTimeout() -> ViewConfiguration.getLongPressTimeout() + 80L
                    else -> 30L
                }
                stroke(path, duration)
            }
        }
        if (current and 1 != 0) return
        when {
            pressed and 10 != 0 -> performGlobalAction(GLOBAL_ACTION_BACK)
            pressed and 4 != 0 -> performGlobalAction(GLOBAL_ACTION_HOME)
            pressed and 16 != 0 -> performGlobalAction(GLOBAL_ACTION_RECENTS)
        }
        if (scroll != 0 || pan != 0) {
            wheelX = (wheelX - pan).coerceIn(-5, 5)
            wheelY = (wheelY + scroll).coerceIn(-5, 5)
            if (!wheelPending) {
                wheelPending = true
                val queued = SystemClock.elapsedRealtime()
                main.postAtTime({
                    if (SystemClock.elapsedRealtime() - queued <= 200L) scroll(g)
                    else if (grant === g) resetInput()
                }, g, maxOf(lastWheel + 110L, SystemClock.uptimeMillis()))
            }
        }
    }

    private fun scroll(g: Grant) {
        if (grant !== g) return
        wheelPending = false
        val step = 40f * resources.displayMetrics.density
        val dx = wheelX * step
        val dy = wheelY * step
        wheelX = 0
        wheelY = 0
        if (buttons != 0 || State.test != null || (dx == 0f && dy == 0f) || !permitted(g)) return
        // Keep both endpoints within the screen even next to its boundaries.
        val distanceX = dx.coerceIn(-width * .7f, width * .7f)
        val distanceY = dy.coerceIn(-height * .7f, height * .7f)
        val startX = x.coerceIn(maxOf(0f,-distanceX), minOf(width,width-distanceX))
        val startY = y.coerceIn(maxOf(0f,-distanceY), minOf(height,height-distanceY))
        lastWheel = SystemClock.uptimeMillis()
        stroke(Path().apply {
            moveTo(startX, startY)
            lineTo(startX + distanceX, startY + distanceY)
        }, 90L)
    }

    private fun stroke(path: Path, duration: Long) {
        val g = showing ?: return
        if (!permitted(g)) return
        val gesture = GestureDescription.Builder()
            .addStroke(GestureDescription.StrokeDescription(path, 0, duration)).build()
        if (!dispatchGesture(gesture, null, null)) revoke(g, "stop", R.string.test_gesture)
    }

    private fun keyboard(g: Grant, report: ByteArray) {
        val mods = report[0].toInt() and 255
        // Count modifier presses like the hardware test panel (the safe probe
        // uses Shift alone). Neither repeats nor key-up reports are presses.
        if (!g.fixture) g.test?.let { it.keys += (mods and modifiers.inv()).countOneBits() }
        modifiers = mods
        val down = report.drop(2).map { it.toInt() and 255 }.filter { it >= 4 }.toSet()
        val fresh = down - heldKeys
        heldKeys = down
        val ctrl = mods and 0x11 != 0
        val shift = mods and 0x22 != 0
        val alt = mods and 0x44 != 0
        val meta = mods and 0x88 != 0
        // Keep system navigation handled by this service. A normal key goes
        // through Android's hardware input path so the selected phone IME
        // sees modifier transitions, composition and candidate selection.
        if (g.test == null && State.keyboard?.available == true) {
            if (!permitted(g)) return
            val navigation = meta || (alt && 43 in down)
            if (navigation) State.keyboard?.tick(false)
            else {
                if (State.keyboard?.report(report) != true) revoke(g, "stop")
                return
            }
        }
        var flags = 0
        if (ctrl) flags = flags or META_CTRL_ON
        if (shift) flags = flags or META_SHIFT_ON
        if (alt) flags = flags or META_ALT_ON
        if (meta) flags = flags or META_META_ON
        for (usage in fresh) {
            val code = androidKey(usage) ?: continue
            if (g.fixture && (usage != 4 || mods and 0x11.inv() != 0 || down.size != 1)) continue
            val test = g.test
            if (test != null && !g.fixture) {
                test.keys++
                if (flags != 0) test.shortcuts++
                continue
            }
            if (!permitted(g)) return
            when {
                meta && (code == KEYCODE_ENTER || code == KEYCODE_H) -> performGlobalAction(GLOBAL_ACTION_HOME)
                meta && code == KEYCODE_DPAD_LEFT -> performGlobalAction(GLOBAL_ACTION_BACK)
                (meta || alt) && code == KEYCODE_TAB -> performGlobalAction(GLOBAL_ACTION_RECENTS)
                meta && code == KEYCODE_N -> performGlobalAction(GLOBAL_ACTION_NOTIFICATIONS)
                meta -> Unit
                Build.VERSION.SDK_INT >= 33 -> {
                    val input = inputMethod?.currentInputConnection
                    if (input == null) {
                        if (g.fixture) g.test?.issue = R.string.test_editor
                        continue
                    }
                    val edit = if (ctrl && !alt && !g.fixture) when (code) {
                        KEYCODE_A -> android.R.id.selectAll
                        KEYCODE_X -> android.R.id.cut
                        KEYCODE_C -> android.R.id.copy
                        KEYCODE_V -> if (shift) android.R.id.pasteAsPlainText else android.R.id.paste
                        KEYCODE_Z -> if (shift) android.R.id.redo else android.R.id.undo
                        KEYCODE_Y -> android.R.id.redo
                        else -> null
                    } else null
                    if (edit != null) {
                        input.performContextMenuAction(edit)
                        continue
                    }
                    // Deliver paired events only to the currently focused editor.
                    // No text, selection or clipboard data is read by the service.
                    val t = SystemClock.uptimeMillis()
                    val key = KeyEvent(t, t, ACTION_DOWN, code, 0, flags, KeyCharacterMap.VIRTUAL_KEYBOARD,
                        0, FLAG_SOFT_KEYBOARD, InputDevice.SOURCE_KEYBOARD)
                    input.sendKeyEvent(key)
                    input.sendKeyEvent(KeyEvent.changeAction(key, ACTION_UP))
                }
            }
        }
    }

    private fun androidKey(usage: Int): Int? = when (usage) {
        in 4..29 -> KEYCODE_A + usage - 4
        in 30..38 -> KEYCODE_1 + usage - 30
        39 -> KEYCODE_0
        40 -> KEYCODE_ENTER
        41 -> KEYCODE_ESCAPE
        42 -> KEYCODE_DEL
        43 -> KEYCODE_TAB
        44 -> KEYCODE_SPACE
        45 -> KEYCODE_MINUS
        46 -> KEYCODE_EQUALS
        47 -> KEYCODE_LEFT_BRACKET
        48 -> KEYCODE_RIGHT_BRACKET
        49 -> KEYCODE_BACKSLASH
        51 -> KEYCODE_SEMICOLON
        52 -> KEYCODE_APOSTROPHE
        53 -> KEYCODE_GRAVE
        54 -> KEYCODE_COMMA
        55 -> KEYCODE_PERIOD
        56 -> KEYCODE_SLASH
        in 58..69 -> KEYCODE_F1 + usage - 58
        73 -> KEYCODE_INSERT
        74 -> KEYCODE_MOVE_HOME
        75 -> KEYCODE_PAGE_UP
        76 -> KEYCODE_FORWARD_DEL
        77 -> KEYCODE_MOVE_END
        78 -> KEYCODE_PAGE_DOWN
        79 -> KEYCODE_DPAD_RIGHT
        80 -> KEYCODE_DPAD_LEFT
        81 -> KEYCODE_DPAD_DOWN
        82 -> KEYCODE_DPAD_UP
        84 -> KEYCODE_NUMPAD_DIVIDE
        85 -> KEYCODE_NUMPAD_MULTIPLY
        86 -> KEYCODE_NUMPAD_SUBTRACT
        87 -> KEYCODE_NUMPAD_ADD
        88 -> KEYCODE_NUMPAD_ENTER
        in 89..97 -> KEYCODE_1 + usage - 89
        98 -> KEYCODE_0
        99 -> KEYCODE_PERIOD
        else -> null
    }

    private class Cursor(context: Context, private val bounds: Rect, fullScreen: Boolean) : View(context) {
        private val scale = resources.displayMetrics.density
        private val inset = (4 * scale).roundToInt()
        private var tipX = inset
        private var tipY = inset
        private val params = WindowManager.LayoutParams(
            (23 * scale).roundToInt(), (29 * scale).roundToInt(),
            WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE,
            PixelFormat.TRANSLUCENT
        ).apply {
            gravity = Gravity.TOP or Gravity.LEFT
            if (fullScreen) {
                flags = flags or WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS or
                    WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN
                layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
                setFitInsetsTypes(0)
            }
        }
        private val rim = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = 0xfff9fbff.toInt()
            style = Paint.Style.FILL_AND_STROKE
            strokeJoin = Paint.Join.ROUND
            strokeWidth = 1.9f * scale
            setShadowLayer(1.3f * scale, 0f, .85f * scale, 0x68051220)
        }
        private val ink = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = 0xff222831.toInt()
        }
        private val arrow = Path().apply {
            moveTo(0f, 0f)
            lineTo(1.15f, 16.8f)
            quadTo(1.2f, 17.65f, 1.85f, 17.05f)
            lineTo(5.55f, 13.5f)
            lineTo(8.6f, 20.15f)
            quadTo(8.84f, 20.7f, 9.4f, 20.44f)
            lineTo(11.63f, 19.4f)
            quadTo(12.16f, 19.16f, 11.91f, 18.62f)
            lineTo(8.84f, 12.02f)
            lineTo(13.99f, 11.68f)
            quadTo(14.83f, 11.62f, 14.2f, 11.1f)
            close()
            transform(android.graphics.Matrix().apply { setScale(scale, scale) })
        }

        fun placement(x: Float, y: Float): WindowManager.LayoutParams {
            // Only the overlay window is clamped. The arrow keeps its normal
            // direction and the tail clips at the screen, as on a desktop.
            val px = x.roundToInt()
            val py = y.roundToInt()
            val w = bounds.width()
            val h = bounds.height()
            params.x = cursorOrigin(px, w, params.width, inset)
            params.y = cursorOrigin(py, h, params.height, inset)
            val newTipX = px - params.x
            val newTipY = py - params.y
            if (newTipX != tipX || newTipY != tipY) {
                tipX = newTipX
                tipY = newTipY
                invalidate()
            }
            return params
        }

        override fun onDraw(canvas: Canvas) {
            canvas.translate(tipX.toFloat(), tipY.toFloat())
            canvas.drawPath(arrow, rim)
            canvas.drawPath(arrow, ink)
            // Leave a small, high-contrast hotspot when only the tip is visible.
            val room = minOf(width - tipX, height - tipY)
            val radius = (2.25f * scale - room * .45f).coerceAtLeast(0f)
            if (radius > 0) {
                canvas.drawCircle(0f, 0f, radius, rim)
                canvas.drawCircle(0f, 0f, radius, ink)
            }
        }
    }
}
