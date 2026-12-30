// SPDX-License-Identifier: GPL-3.0-or-later
package org.niribridge.android

import java.io.InputStream

internal fun cursorOrigin(hotspot: Int, extent: Int, window: Int, inset: Int) =
    (hotspot - inset).coerceIn(0, (extent - window).coerceAtLeast(0))

// Fixed-point units agree with the desktop. A shared endpoint belongs
// to the next span. Only the outermost endpoint includes the last pixel.
data class Span(val side: String, val start: Int, val end: Int) {
    init { require(start in 0 until end && end <= 1_000_000) }
    fun contains(point: Int) = point in start until end || (point == end && end == 1_000_000)
}

data class Projection(val entry: Int, val spans: List<Span>) {
    init {
        require(entry in 0..1_000_000 && spans.size in 1..16)
        spans.forEachIndexed { i, a ->
            require(spans.take(i).none { b -> b.side == a.side && b.start < a.end && b.end > a.start })
        }
    }
    fun open(side: String, point: Int) = spans.any { it.side == side && it.contains(point) }
}

/** Phone-side state only. A session has no remote command to grant or restart access. */
class Session(private val now: () -> Long) {
    private val valid = setOf("top", "bottom", "left", "right")
    private var seenAt: Long? = null
    private var enteredAt = 0L
    private var exit: String? = null
    private var active = false
    private var edge = "top"
    private var projection: Projection? = null
    private var along: Int? = null
    private var exits = setOf(edge)
    private val beats = LinkedHashMap<Long, Long>()
    private var timed = false

    // Round-trip the phone's own sequence number. No wall clock agreement
    // is needed, and delayed input cannot be replayed into a new window.
    @Synchronized fun sent(seq: Long) {
        beats[seq] = now()
        if (beats.size > 8) beats.remove(beats.keys.first())
    }

    @Synchronized fun fresh(ack: Long?): Boolean {
        if (ack == null) return !timed
        val sent = beats[ack] ?: return false
        timed = true
        return now() - sent in 0L..200L
    }

    @Synchronized fun timeout() = if (timed) 4500L else 1000L

    data class Snapshot(
        val connected: Boolean,
        val active: Boolean,
        val edge: String,
        val exit: String?,
        val exits: Set<String>, val projection: Projection?, val along: Int?
    )

    @Synchronized
    fun receive(on: Boolean, side: String, allowed: Set<String> = setOf(side), map: Projection? = null) {
        require(side in allowed && valid.containsAll(allowed))
        val t = now()
        require(!on || seenAt != null) // A new transport must start idle, including on reconnect.
        require(seenAt?.let { t - it < timeout() } != false)
        // Snapshot geometry at entry. Do not silently add a destination while
        // the user controls the phone, even if the desktop layout changes.
        if (on && !active) {
            require(map == null || (map.open(side, map.entry) && map.spans.map { it.side }.toSet() == allowed))
            projection = map?.copy(spans = map.spans.toList())
            enteredAt = t
            edge = side
            exits = allowed.toSet()
        } else if (!on) {
            exit = null
            along = null
            projection = null
            edge = side
            exits = setOf(side)
        }
        active = on
        seenAt = t
    }

    @Synchronized
    fun snapshot(): Snapshot {
        val age = seenAt?.let { now() - it }
        check(age == null || age < timeout())
        return Snapshot(age != null, active, edge, exit, exits, projection, along)
    }

    @Synchronized
    fun requestReturn(side: String) = requestReturn(side, null)

    @Synchronized
    fun requestReturn(side: String, point: Int?) {
        if (side != "stop" && projection?.open(side, point ?: -1) == false) return
        if (active && (side == "stop" || (exit == null && side in exits && now() - enteredAt >= 450L))) {
            along = if (projection != null && side != "stop") point else null
            exit = side
        }
    }
}

// Android can discard the tail of a USB accessory transfer after a short read.
// Split only after receiving the entire USB payload. TCP-style chunking is also allowed.
fun readFrames(input: InputStream, onLine: (String) -> Unit) {
    val chunk = ByteArray(16 * 1024)
    val line = ByteArray(1024)
    var used = 0
    while (true) {
        val n = input.read(chunk)
        if (n < 0) return
        for (i in 0 until n) {
            val b = chunk[i]
            if (b.toInt() == 10) {
                require(used > 0)
                onLine(line.decodeToString(0, used, throwOnInvalidSequence = true))
                used = 0
            } else {
                require(used < line.size - 1)
                line[used++] = b
            }
        }
    }
}
