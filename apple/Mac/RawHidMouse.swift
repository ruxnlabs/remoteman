// Direct IOHIDManager raw mouse capture on a dedicated user-interactive CFRunLoop thread.
// Reads integer relative counts (GD_X / GD_Y) directly from the HID driver, bypassing
// WindowServer and GameController coalescing. Requires macOS Input Monitoring
// (`kTCCServiceListenEvent`); checked non-promptingly so we never pop a surprise modal mid-game.
#if os(macOS)
import Foundation
import IOKit.hid

final class RawHidMouse {
    /// Batches per-axis callbacks from a single USB HID report (matching timestamp) into one
    /// atomic (dx, dy) emit so diagonal polls are never split into staircase packets.
    /// USB HID +X is right and +Y is down, matching host screen coordinates (do not negate Y).
    struct DeltaBatcher {
        private(set) var dx: Int = 0
        private(set) var dy: Int = 0
        private var batchTimestamp: UInt64 = 0

        mutating func add(usage: UInt32, value: Int, timestamp: UInt64, emit: (Int, Int) -> Void) {
            guard value != 0 else { return }
            guard usage == UInt32(kHIDUsage_GD_X) || usage == UInt32(kHIDUsage_GD_Y) else { return }
            if (dx != 0 || dy != 0) && batchTimestamp != 0 && timestamp != batchTimestamp {
                let x = dx
                let y = dy
                dx = 0
                dy = 0
                emit(x, y)
            }
            batchTimestamp = timestamp
            if usage == UInt32(kHIDUsage_GD_X) {
                dx &+= value
            } else {
                dy &+= value
            }
        }

        mutating func flush(emit: (Int, Int) -> Void) {
            guard dx != 0 || dy != 0 else {
                batchTimestamp = 0
                return
            }
            let x = dx
            let y = dy
            dx = 0
            dy = 0
            batchTimestamp = 0
            emit(x, y)
        }

        mutating func reset() {
            dx = 0
            dy = 0
            batchTimestamp = 0
        }
    }

    static func shouldAcceptDevice(isBuiltIn: Bool, isTouchPad: Bool) -> Bool {
        !isBuiltIn && !isTouchPad
    }

    static var hasListenPermission: Bool {
        IOHIDCheckAccess(kIOHIDRequestTypeListenEvent) == kIOHIDAccessTypeGranted
    }

    @discardableResult
    static func requestListenPermission() -> Bool {
        IOHIDRequestAccess(kIOHIDRequestTypeListenEvent)
    }

    private static func shouldAcceptDevice(_ device: IOHIDDevice) -> Bool {
        let isBuiltIn = (IOHIDDeviceGetProperty(device, kIOHIDBuiltInKey as CFString) as? Bool) ?? false
        let isTouchPad = IOHIDDeviceConformsTo(device, UInt32(kHIDPage_Digitizer), UInt32(kHIDUsage_Dig_TouchPad))
        return shouldAcceptDevice(isBuiltIn: isBuiltIn, isTouchPad: isTouchPad)
    }

    private let lock = NSLock()
    private var started = false
    private var generation: UInt64 = 0
    private var runLoop: CFRunLoop?
    private var thread: Thread?
    private var exitSem: DispatchSemaphore?
    private var matchedCount = 0
    private var onDelta: ((Int, Int) -> Void)?

    // Touched only on the CFRunLoop thread.
    private var acceptedDevices: Set<UnsafeRawPointer> = []
    private var batcher = DeltaBatcher()

    var hasMatchedMouse: Bool {
        lock.withLock { started && matchedCount > 0 }
    }

    var isRunning: Bool {
        lock.withLock { started && runLoop != nil }
    }

    deinit {
        stop()
    }

    @discardableResult
    func start(onDelta: @escaping (Int, Int) -> Void) -> Bool {
        guard Self.hasListenPermission else { return false }
        stop()

        let ready = DispatchSemaphore(value: 0)
        let done = DispatchSemaphore(value: 0)
        let myGen: UInt64 = lock.withLock {
            generation &+= 1
            started = true
            matchedCount = 0
            exitSem = done
            self.onDelta = onDelta
            return generation
        }

        var opened = false
        let openedLock = NSLock()
        let worker = Thread { [weak self] in
            guard let self else {
                ready.signal()
                done.signal()
                return
            }
            self.run(generation: myGen, ready: ready, done: done) { ok in
                openedLock.withLock { opened = ok }
            }
        }
        worker.qualityOfService = .userInteractive
        worker.name = "remoteman.raw-hid-mouse"
        lock.withLock { thread = worker }
        worker.start()

        _ = ready.wait(timeout: .now() + .milliseconds(50))
        return openedLock.withLock { opened }
    }

    func stop() {
        let (rl, worker, done): (CFRunLoop?, Thread?, DispatchSemaphore?) = lock.withLock {
            let wasRunning = started || runLoop != nil || thread != nil
            guard wasRunning else { return (nil, nil, nil) }
            started = false
            generation &+= 1
            matchedCount = 0
            onDelta = nil
            let currentRL = runLoop
            let currentThread = thread
            let currentDone = exitSem
            runLoop = nil
            thread = nil
            exitSem = nil
            return (currentRL, currentThread, currentDone)
        }
        if let rl {
            CFRunLoopStop(rl)
            CFRunLoopWakeUp(rl)
        }
        if let done, let worker, Thread.current !== worker {
            _ = done.wait(timeout: .now() + .milliseconds(250))
        }
    }

    private func dispatchDelta(_ dx: Int, _ dy: Int) {
        let callback = lock.withLock { started ? onDelta : nil }
        callback?(dx, dy)
    }

    private func deviceMatched(_ device: IOHIDDevice, generation myGen: UInt64) {
        guard Self.shouldAcceptDevice(device) else { return }
        let ptr = UnsafeRawPointer(Unmanaged.passUnretained(device).toOpaque())
        acceptedDevices.insert(ptr)
        let count = acceptedDevices.count
        lock.withLock {
            if self.generation == myGen && self.started {
                self.matchedCount = count
            }
        }
    }

    private func deviceRemoved(_ device: IOHIDDevice, generation myGen: UInt64) {
        let ptr = UnsafeRawPointer(Unmanaged.passUnretained(device).toOpaque())
        guard acceptedDevices.remove(ptr) != nil else { return }
        let count = acceptedDevices.count
        lock.withLock {
            if self.generation == myGen && self.started {
                self.matchedCount = count
            }
        }
    }

    private func run(generation myGen: UInt64, ready: DispatchSemaphore, done: DispatchSemaphore, setOpened: (Bool) -> Void) {
        var signaledReady = false
        defer {
            batcher.reset()
            acceptedDevices.removeAll(keepingCapacity: false)
            lock.withLock {
                if self.generation == myGen {
                    self.runLoop = nil
                    self.thread = nil
                    self.matchedCount = 0
                    self.exitSem = nil
                }
            }
            if !signaledReady { ready.signal() }
            done.signal()
        }

        let mgr = IOHIDManagerCreate(kCFAllocatorDefault, IOOptionBits(kIOHIDOptionsTypeNone))
        let deviceMatch: [String: Any] = [
            kIOHIDDeviceUsagePageKey: kHIDPage_GenericDesktop,
            kIOHIDDeviceUsageKey: kHIDUsage_GD_Mouse,
        ]
        IOHIDManagerSetDeviceMatching(mgr, deviceMatch as CFDictionary)

        let valueMatch: [[String: Any]] = [
            [
                kIOHIDElementUsagePageKey: kHIDPage_GenericDesktop,
                kIOHIDElementUsageKey: kHIDUsage_GD_X,
            ],
            [
                kIOHIDElementUsagePageKey: kHIDPage_GenericDesktop,
                kIOHIDElementUsageKey: kHIDUsage_GD_Y,
            ],
        ]
        IOHIDManagerSetInputValueMatchingMultiple(mgr, valueMatch as CFArray)

        let context = Unmanaged.passUnretained(self).toOpaque()
        IOHIDManagerRegisterDeviceMatchingCallback(mgr, { ctx, _, _, device in
            guard let ctx else { return }
            let me = Unmanaged<RawHidMouse>.fromOpaque(ctx).takeUnretainedValue()
            let gen = me.lock.withLock { me.generation }
            me.deviceMatched(device, generation: gen)
        }, context)

        IOHIDManagerRegisterDeviceRemovalCallback(mgr, { ctx, _, _, device in
            guard let ctx else { return }
            let me = Unmanaged<RawHidMouse>.fromOpaque(ctx).takeUnretainedValue()
            let gen = me.lock.withLock { me.generation }
            me.deviceRemoved(device, generation: gen)
        }, context)

        IOHIDManagerRegisterInputValueCallback(mgr, { ctx, _, sender, value in
            guard let ctx, let sender else { return }
            let me = Unmanaged<RawHidMouse>.fromOpaque(ctx).takeUnretainedValue()
            guard me.acceptedDevices.contains(UnsafeRawPointer(sender)) else { return }
            let elem = IOHIDValueGetElement(value)
            guard IOHIDElementIsRelative(elem) else { return }
            let delta = IOHIDValueGetIntegerValue(value)
            guard delta != 0 else { return }
            let usage = IOHIDElementGetUsage(elem)
            let timestamp = IOHIDValueGetTimeStamp(value)
            me.batcher.add(usage: usage, value: delta, timestamp: timestamp) { dx, dy in
                me.dispatchDelta(dx, dy)
            }
        }, context)

        guard let rl = CFRunLoopGetCurrent() else {
            IOHIDManagerRegisterDeviceMatchingCallback(mgr, nil, nil)
            IOHIDManagerRegisterDeviceRemovalCallback(mgr, nil, nil)
            IOHIDManagerRegisterInputValueCallback(mgr, nil, nil)
            lock.withLock {
                if self.generation == myGen {
                    self.started = false
                    self.matchedCount = 0
                }
            }
            setOpened(false)
            return
        }
        IOHIDManagerScheduleWithRunLoop(mgr, rl, CFRunLoopMode.defaultMode.rawValue)

        let ret = IOHIDManagerOpen(mgr, IOOptionBits(kIOHIDOptionsTypeNone))
        guard ret == kIOReturnSuccess else {
            IOHIDManagerRegisterDeviceMatchingCallback(mgr, nil, nil)
            IOHIDManagerRegisterDeviceRemovalCallback(mgr, nil, nil)
            IOHIDManagerRegisterInputValueCallback(mgr, nil, nil)
            IOHIDManagerUnscheduleFromRunLoop(mgr, rl, CFRunLoopMode.defaultMode.rawValue)
            lock.withLock {
                if self.generation == myGen {
                    self.started = false
                    self.matchedCount = 0
                }
            }
            setOpened(false)
            return
        }

        if let devs = IOHIDManagerCopyDevices(mgr) as? Set<IOHIDDevice> {
            for dev in devs {
                deviceMatched(dev, generation: myGen)
            }
        }

        let observer = CFRunLoopObserverCreateWithHandler(
            kCFAllocatorDefault,
            CFRunLoopActivity.beforeWaiting.rawValue,
            true,
            0
        ) { [weak self] _, _ in
            guard let self else { return }
            self.batcher.flush { dx, dy in
                self.dispatchDelta(dx, dy)
            }
        }
        if let observer {
            CFRunLoopAddObserver(rl, observer, .defaultMode)
        }

        let shouldRun: Bool = lock.withLock {
            guard self.started && self.generation == myGen else { return false }
            self.runLoop = rl
            return true
        }
        setOpened(shouldRun)
        signaledReady = true
        ready.signal()

        if shouldRun {
            CFRunLoopRun()
        }

        batcher.flush { dx, dy in
            self.dispatchDelta(dx, dy)
        }
        if let observer {
            CFRunLoopRemoveObserver(rl, observer, .defaultMode)
            CFRunLoopObserverInvalidate(observer)
        }
        IOHIDManagerRegisterDeviceMatchingCallback(mgr, nil, nil)
        IOHIDManagerRegisterDeviceRemovalCallback(mgr, nil, nil)
        IOHIDManagerRegisterInputValueCallback(mgr, nil, nil)
        IOHIDManagerUnscheduleFromRunLoop(mgr, rl, CFRunLoopMode.defaultMode.rawValue)
        IOHIDManagerClose(mgr, IOOptionBits(kIOHIDOptionsTypeNone))
    }
}
#endif
