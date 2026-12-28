// SPDX-License-Identifier: GPL-3.0-or-later
package org.niribridge.android

import android.content.Context
import android.graphics.PixelFormat
import android.provider.Settings
import android.view.*

internal class EdgeReturn(private val context: Context, screen: Display, private val session: Session) {
    private val windowContext = context.createDisplayContext(screen)
        .createWindowContext(WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY, null)
    private val manager = windowContext.getSystemService(WindowManager::class.java)!!
    private var showing: View? = null
    private var edge: String? = null

    fun update(request: String?): Boolean {
        val side = request?.takeIf { Settings.canDrawOverlays(context) &&
            context.getSharedPreferences("ui", Context.MODE_PRIVATE).getBoolean("edge", false) }
        if (edge == side) return showing != null
        showing?.let { try { manager.removeViewImmediate(it) } catch (_: IllegalArgumentException) { } }
        showing = null
        edge = side
        if (side == null) return false
        val vertical = side == "left" || side == "right"
        val full = WindowManager.LayoutParams.MATCH_PARENT
        val thin = (windowContext.resources.displayMetrics.density * 3).toInt().coerceAtLeast(2)
        val params = WindowManager.LayoutParams(if (vertical) thin else full, if (vertical) full else thin,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL,
            PixelFormat.TRANSLUCENT)
        params.gravity = when (side) {
            "left" -> Gravity.LEFT
            "right" -> Gravity.RIGHT
            "bottom" -> Gravity.BOTTOM
            else -> Gravity.TOP
        }
        val bar = View(windowContext).apply {
            setBackgroundColor(0x9968dcc3.toInt())
            setOnHoverListener { _, e ->
                if (e.isFromSource(InputDevice.SOURCE_MOUSE) && e.buttonState == 0 &&
                    e.actionMasked == MotionEvent.ACTION_HOVER_ENTER) session.requestReturn(side)
                false
            }
        }
        return runCatching { manager.addView(bar, params); showing = bar }.isSuccess
    }
}
