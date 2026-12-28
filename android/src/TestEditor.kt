// SPDX-License-Identifier: GPL-3.0-or-later
package org.niribridge.android

import android.content.Context
import android.graphics.Rect
import android.text.InputFilter
import android.text.InputType
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.ViewConfiguration
import android.view.inputmethod.EditorInfo
import android.widget.EditText
import kotlin.math.abs

/** Focused, zero-storage editor for the opt-in, LAN-only delivery check. */
internal class TestEditor(context: Context) : EditText(context) {
    private var startX = 0f
    private var startY = 0f
    private val slop = ViewConfiguration.get(context).scaledTouchSlop

    init {
        isFocusableInTouchMode = true
        isCursorVisible = false
        isSaveEnabled = false
        showSoftInputOnFocus = false
        isLongClickable = false
        importantForAutofill = IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
        importantForContentCapture = IMPORTANT_FOR_CONTENT_CAPTURE_NO_EXCLUDE_DESCENDANTS
        imeOptions = EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING or EditorInfo.IME_FLAG_NO_EXTRACT_UI
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        filters = arrayOf(InputFilter { _, _, _, _, _, _ -> "" })
        setHint(R.string.fixture_target)
        setHintTextColor(0xffc4e3fa.toInt())
    }

    fun bounds(): Rect? {
        if (!isFocused || !hasWindowFocus() || !isShown || !isAttachedToWindow) return null
        // The editor may be scrolled internally when the IME attaches. Its
        // visible text offset does not locate the view on the touchscreen.
        val origin = IntArray(2)
        getLocationOnScreen(origin)
        val visible = Rect(origin[0], origin[1], origin[0] + width, origin[1] + height)
        val clipped = Rect()
        if (!getGlobalVisibleRect(clipped)) return null
        rootView.getLocationOnScreen(origin)
        clipped.offset(origin[0], origin[1])
        if (!visible.intersect(clipped)) return null
        visible.inset(slop, slop)
        return visible.takeIf { it.width() >= 4 * slop && it.height() >= 4 * slop }
    }

    override fun onKeyDown(code: Int, event: KeyEvent): Boolean {
        if (code == KeyEvent.KEYCODE_BACK) return super.onKeyDown(code, event)
        if (State.fixture && code == KeyEvent.KEYCODE_A && event.repeatCount == 0) {
            State.test?.let {
                it.keys++
                if (event.isCtrlPressed) it.shortcuts++
            }
        }
        return true
    }

    override fun onKeyShortcut(code: Int, event: KeyEvent): Boolean = onKeyDown(code, event)

    override fun onTouchEvent(event: MotionEvent): Boolean {
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                requestFocus()
                parent.requestDisallowInterceptTouchEvent(true)
                startX = event.x
                startY = event.y
            }
            MotionEvent.ACTION_UP -> {
                parent.requestDisallowInterceptTouchEvent(false)
                if (State.fixture) {
                    if (abs(event.x - startX) > slop || abs(event.y - startY) > slop) {
                        State.test?.let { it.scrolls++ }
                    } else {
                        performClick()
                    }
                }
            }
            MotionEvent.ACTION_CANCEL -> parent.requestDisallowInterceptTouchEvent(false)
        }
        return true
    }

    override fun performClick(): Boolean {
        if (State.fixture) State.test?.let { it.clicks++ }
        super.performClick()
        return true
    }
}
