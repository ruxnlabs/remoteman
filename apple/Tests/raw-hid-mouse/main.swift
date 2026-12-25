// Verifies RawHidMouse.DeltaBatcher (atomic diagonal batching, USB HID Y-down sign preservation,
// report boundary flushes, ignored usages/zeroes, reset), device filtering, and CursorAlpha
// transparent cursor detection.
import Foundation
import IOKit.hid

// MARK: 1. DeltaBatcher

do {
    var batcher = RawHidMouse.DeltaBatcher()
    var emitted: [(Int, Int)] = []
    let emit: (Int, Int) -> Void = { emitted.append(($0, $1)) }

    // Diagonal poll (GD_X = 7, GD_Y = -3, same timestamp) -> single atomic emit on flush().
    batcher.add(usage: UInt32(kHIDUsage_GD_X), value: 7, timestamp: 100, emit: emit)
    batcher.add(usage: UInt32(kHIDUsage_GD_Y), value: -3, timestamp: 100, emit: emit)
    precondition(emitted.isEmpty, "diagonal axes with same timestamp must stay batched until report boundary")
    batcher.flush(emit: emit)
    precondition(emitted.count == 1 && emitted[0] == (7, -3), "expected single (7, -3), got \(emitted)")

    // Two distinct reports -> 2 emits in order, preserving +Y = down (do NOT negate).
    emitted.removeAll()
    batcher.add(usage: UInt32(kHIDUsage_GD_X), value: 4, timestamp: 200, emit: emit)
    batcher.add(usage: UInt32(kHIDUsage_GD_Y), value: 9, timestamp: 200, emit: emit)
    batcher.add(usage: UInt32(kHIDUsage_GD_Y), value: -5, timestamp: 300, emit: emit)
    precondition(emitted.count == 1 && emitted[0] == (4, 9), "expected (4, 9) flushed on new timestamp, got \(emitted)")
    batcher.flush(emit: emit)
    precondition(emitted.count == 2 && emitted[1] == (0, -5), "expected (0, -5) on flush, got \(emitted)")

    // Zero values and unrelated usages (e.g., GD_Z / Wheel) are ignored.
    emitted.removeAll()
    batcher.add(usage: UInt32(kHIDUsage_GD_X), value: 0, timestamp: 400, emit: emit)
    batcher.add(usage: UInt32(kHIDUsage_GD_Z), value: 12, timestamp: 400, emit: emit)
    batcher.add(usage: UInt32(kHIDUsage_GD_Wheel), value: -1, timestamp: 400, emit: emit)
    batcher.flush(emit: emit)
    precondition(emitted.isEmpty, "zeroes and non-X/Y usages must be ignored: \(emitted)")

    // Same-axis accumulation within one timestamp works cleanly.
    batcher.add(usage: UInt32(kHIDUsage_GD_X), value: 3, timestamp: 500, emit: emit)
    batcher.add(usage: UInt32(kHIDUsage_GD_X), value: 2, timestamp: 500, emit: emit)
    batcher.flush(emit: emit)
    precondition(emitted.count == 1 && emitted[0] == (5, 0), "expected (5, 0), got \(emitted)")

    // reset() discards uncommitted deltas cleanly.
    emitted.removeAll()
    batcher.add(usage: UInt32(kHIDUsage_GD_X), value: 10, timestamp: 600, emit: emit)
    batcher.add(usage: UInt32(kHIDUsage_GD_Y), value: 10, timestamp: 600, emit: emit)
    batcher.reset()
    batcher.flush(emit: emit)
    precondition(emitted.isEmpty && batcher.dx == 0 && batcher.dy == 0, "reset must drop pending deltas")

    print("PASS RawHidMouse.DeltaBatcher")
}

// MARK: 2. Device filtering

do {
    precondition(RawHidMouse.shouldAcceptDevice(isBuiltIn: false, isTouchPad: false))
    precondition(!RawHidMouse.shouldAcceptDevice(isBuiltIn: false, isTouchPad: true))
    precondition(!RawHidMouse.shouldAcceptDevice(isBuiltIn: true, isTouchPad: false))
    precondition(!RawHidMouse.shouldAcceptDevice(isBuiltIn: true, isTouchPad: true))
    print("PASS RawHidMouse device filtering")
}

// MARK: 3. CursorAlpha transparent cursor detection

do {
    let transparent = [UInt8](repeating: 0, count: 16 * 16 * 4)
    let hasBlank = transparent.withUnsafeBufferPointer {
        CursorAlpha.hasVisiblePixel($0.baseAddress!, count: $0.count)
    }
    precondition(!hasBlank, "all-zero alpha cursor must be treated as invisible")

    var rgbOnly = [UInt8](repeating: 255, count: 4 * 4)
    for px in 0..<4 { rgbOnly[px * 4 + 3] = 0 }
    let hasRgbOnly = rgbOnly.withUnsafeBufferPointer {
        CursorAlpha.hasVisiblePixel($0.baseAddress!, count: $0.count)
    }
    precondition(!hasRgbOnly, "zero-alpha cursor with non-zero RGB must be treated as invisible")

    var onePixel = [UInt8](repeating: 0, count: 8 * 8 * 4)
    onePixel[onePixel.count - 1] = 1
    let hasVisible = onePixel.withUnsafeBufferPointer {
        CursorAlpha.hasVisiblePixel($0.baseAddress!, count: $0.count)
    }
    precondition(hasVisible, "cursor with a single alpha=1 pixel must be treated as visible")

    print("PASS CursorAlpha transparent cursor detection")
}
