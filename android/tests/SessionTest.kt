// SPDX-License-Identifier: GPL-3.0-or-later
package org.niribridge.android

import java.io.ByteArrayInputStream

fun main() {
    for ((extent, window) in listOf(1272 to 68, 2800 to 86, 60 to 86)) {
        var previous = 0
        for (pixel in 0 until extent) {
            val origin = cursorOrigin(pixel, extent, window, 12)
            check(origin in previous..previous + 1)
            check(pixel - origin in 0 until window)
            previous = origin
        }
        check(extent - 1 - previous == minOf(window, extent) - 1)
    }
    var now = 1L
    val state = Session { now }
    check(!state.snapshot().connected)
    check(runCatching { state.receive(true, "corner") }.isFailure)
    check(runCatching { state.receive(true, "top") }.isFailure)
    state.receive(false, "top")
    for (edge in listOf("left", "right", "top", "bottom")) {
        state.receive(true, edge)
        check(state.snapshot().active)
        state.requestReturn(edge)
        check(state.snapshot().exit == null)
        now += 449
        state.receive(true, edge)
        state.requestReturn(edge)
        check(state.snapshot().exit == null)
        now += 1
        state.requestReturn(if (edge == "right") "left" else "right")
        check(state.snapshot().exit == null)
        state.requestReturn(edge)
        state.receive(true, edge)
        check(state.snapshot().exit == edge)
        state.receive(false, edge)
        check(state.snapshot().exit == null)
        state.requestReturn("stop")
        check(state.snapshot().exit == null)
        state.receive(true, edge)
        state.requestReturn("stop")
        check(state.snapshot().exit == "stop")
        state.receive(false, edge)
    }
    for ((entry, exit) in listOf("top" to "left", "left" to "top")) {
        check(runCatching { state.receive(true, entry, setOf(exit)) }.isFailure)
        check(runCatching { state.receive(true, entry, setOf(entry, "other")) }.isFailure)
        val atEntry = mutableSetOf(entry, exit)
        state.receive(true, entry, atEntry)
        atEntry.add("right")
        state.receive(true, entry, setOf(entry, "right"))
        check(state.snapshot().edge == entry && state.snapshot().exits == setOf(entry, exit))
        now += 451
        state.requestReturn("right")
        check(state.snapshot().exit == null)
        state.requestReturn(exit)
        state.requestReturn(entry)
        check(state.snapshot().exit == exit)
        state.receive(false, entry)
        state.receive(true, entry)
        now += 451
        state.requestReturn(exit)
        check(state.snapshot().exit == null)
        state.receive(false, entry)
    }
    now += 999
    check(state.snapshot().connected)
    now += 1
    check(runCatching { state.snapshot() }.isFailure)
    check(runCatching { state.receive(false, "top") }.isFailure)

    val mapped = Session { now }
    mapped.receive(false, "top")
    val map = Projection(400_000, listOf(Span("left", 0, 450_000), Span("left", 550_000, 1_000_000)))
    mapped.receive(true, "left", setOf("left"), map)
    now += 500
    mapped.requestReturn("left", 500_000)
    check(mapped.snapshot().exit == null)
    mapped.requestReturn("left", 820_000)
    check(mapped.snapshot().along == 820_000)
    mapped.receive(false, "left")
    check(mapped.snapshot().along == null && mapped.snapshot().projection == null)
    check(!map.open("left", 450_000) && map.open("left", 1_000_000))
    check(runCatching { Projection(1, listOf(Span("left", 0, 300), Span("left", 299, 400))) }.isFailure)

    val lan = Session { now }
    lan.receive(false, "top")
    lan.sent(1)
    check(lan.fresh(1L) && !lan.fresh(null))
    lan.receive(true, "top")
    now += 1400
    check(lan.snapshot().active && !lan.fresh(1L))
    lan.sent(2)
    check(lan.fresh(2L) && !lan.fresh(3L))
    now += 3200
    check(runCatching { lan.snapshot() }.isFailure)

    fun frames(msg: String, maxRead: Int): List<String> {
        val stream = object : ByteArrayInputStream(msg.toByteArray()) {
            override fun read(b: ByteArray, off: Int, len: Int) = super.read(b, off, minOf(len, maxRead))
        }
        val lines = mutableListOf<String>()
        readFrames(stream) { lines.add(it) }
        return lines
    }
    val full = "a".repeat(1023)
    for (size in listOf(1, 2, 17, 1024, 16384)) {
        check(frames("一个\n$full\npartial", size) == listOf("一个", full))
        check(runCatching { frames("$full!\n", size) }.isFailure)
        check(runCatching { frames("\n", size) }.isFailure)
    }
    check(runCatching {
        readFrames(ByteArrayInputStream(byteArrayOf(-1, 10))) { }
    }.isFailure)
    println("Session, edge debounce, release, timeout, frame bounds and USB chunking verified.")
}
