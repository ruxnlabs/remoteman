package com.ruxn.remoteman

import android.view.MotionEvent
import kotlin.math.hypot

/** Output events emitted by [TrackpadState] toward the remote host. */
sealed interface TrackpadAction {
    data class PointerTo(val x: Float, val y: Float) : TrackpadAction
    data class Button(val button: Int, val down: Boolean) : TrackpadAction
    data class Scroll(val dx: Float, val dy: Float) : TrackpadAction
    data object HapticClick : TrackpadAction
}

/**
 * Pure, unit-testable trackpad gesture state machine matching the iOS viewer's trackpad mode
 * (`apple/Shared/ViewerView.swift`):
 * - 1 finger dragged anywhere moves the virtual pointer relative to its last position.
 * - Quick 1-finger tap clicks the left button at the pointer's position.
 * - Quick tap followed immediately (< 300 ms) by a finger down holds the left button to drag.
 * - Quick 2-finger tap clicks the right button.
 * - 2 fingers dragged scroll smoothly.
 */
class TrackpadState(
    private val tapMaxMs: Long = 300L,
    private val doubleTapDragMs: Long = 300L,
    private val tapMaxTravelPx: Float = 24f,
    private val pointerSpeed: Float = 1.25f,
    private val scrollScale: Float = 1.0f,
) {
    private val fingers = LinkedHashMap<Int, Pair<Float, Float>>()
    private var beganMs = 0L
    private var travel = 0f
    private var mostFingers = 0
    private var lastTapMs = -10_000L
    private var dragging = false

    /** Current normalized cursor position (0..1 across the remote picture). */
    var x = 0.5f
        private set
    var y = 0.5f
        private set

    fun reset(): List<TrackpadAction> {
        val out = mutableListOf<TrackpadAction>()
        if (dragging) {
            dragging = false
            out += TrackpadAction.Button(0, false)
        }
        fingers.clear()
        mostFingers = 0
        travel = 0f
        return out
    }

    fun down(id: Int, px: Float, py: Float, nowMs: Long): List<TrackpadAction> {
        val out = mutableListOf<TrackpadAction>()
        if (fingers.isEmpty()) {
            beganMs = nowMs
            travel = 0f
            mostFingers = 0
            if (nowMs - lastTapMs <= doubleTapDragMs) {
                dragging = true
                out += TrackpadAction.Button(0, true)
            }
        }
        fingers[id] = px to py
        mostFingers = maxOf(mostFingers, fingers.size)
        return out
    }

    fun move(positions: List<Triple<Int, Float, Float>>, viewWidth: Float, viewHeight: Float): List<TrackpadAction> {
        if (viewWidth <= 0f || viewHeight <= 0f) return emptyList()
        var dx = 0f
        var dy = 0f
        var n = 0
        for ((id, px, py) in positions) {
            val prev = fingers[id] ?: continue
            dx += px - prev.first
            dy += py - prev.second
            fingers[id] = px to py
            n++
        }
        if (n == 0) return emptyList()
        dx /= n
        dy /= n
        travel += hypot(dx, dy)
        return if (fingers.size >= 2) {
            listOf(TrackpadAction.Scroll(-dx * scrollScale, -dy * scrollScale))
        } else {
            x = (x + (dx * pointerSpeed) / viewWidth).coerceIn(0f, 1f)
            y = (y + (dy * pointerSpeed) / viewHeight).coerceIn(0f, 1f)
            listOf(TrackpadAction.PointerTo(x, y))
        }
    }

    fun up(id: Int, nowMs: Long, canceled: Boolean = false): List<TrackpadAction> {
        val out = mutableListOf<TrackpadAction>()
        fingers.remove(id)
        if (fingers.isNotEmpty()) return out
        if (dragging) {
            dragging = false
            out += TrackpadAction.Button(0, false)
            return out
        }
        if (!canceled && nowMs - beganMs <= tapMaxMs && travel <= tapMaxTravelPx) {
            out += TrackpadAction.PointerTo(x, y)
            when (mostFingers) {
                1 -> {
                    out += TrackpadAction.Button(0, true)
                    out += TrackpadAction.Button(0, false)
                    out += TrackpadAction.HapticClick
                    lastTapMs = nowMs
                }
                2 -> {
                    out += TrackpadAction.Button(1, true)
                    out += TrackpadAction.Button(1, false)
                    out += TrackpadAction.HapticClick
                }
            }
        }
        return out
    }
}

/** Bridges Android [MotionEvent] touches to [TrackpadState]. */
class TrackpadController(density: Float) {
    val state = TrackpadState(
        tapMaxTravelPx = 10f * density,
        pointerSpeed = 1.3f,
        scrollScale = 1.2f / density.coerceAtLeast(1f),
    )

    fun onTouch(e: MotionEvent, viewWidth: Float, viewHeight: Float): List<TrackpadAction> {
        val now = e.eventTime
        return when (e.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                val i = e.actionIndex
                state.down(e.getPointerId(i), e.getX(i), e.getY(i), now)
            }
            MotionEvent.ACTION_MOVE -> {
                val list = ArrayList<Triple<Int, Float, Float>>(e.pointerCount)
                for (i in 0 until e.pointerCount) {
                    list += Triple(e.getPointerId(i), e.getX(i), e.getY(i))
                }
                state.move(list, viewWidth, viewHeight)
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP -> {
                val i = e.actionIndex
                state.up(e.getPointerId(i), now, canceled = false)
            }
            MotionEvent.ACTION_CANCEL -> state.reset()
            else -> emptyList()
        }
    }
}
