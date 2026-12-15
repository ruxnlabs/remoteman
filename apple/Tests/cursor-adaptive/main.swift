// swiftc apple/Shared/{CursorGain,CursorQuality,CursorPrediction}.swift apple/Tests/cursor-adaptive/main.swift -o /tmp/cursor-adaptive
import Foundation

private struct Errors {
    var samples = 0, clicks = 0
    var judgedClicks = 0, fixedSamples = 0, fixedClicks = 0
    var total = 0.0, clickTotal = 0.0
    #if CURSOR_ANALYSIS
    var clickValues = [Double]()
    #endif
    var mean: Double { total / Double(samples) }
    var clickMean: Double { clickTotal / Double(clicks) }
}

private func report(_ name: String, old: Errors, adaptive: Errors, automatic: Errors) {
    let means = [old.mean, adaptive.mean, automatic.mean,
                 old.clickMean, adaptive.clickMean, automatic.clickMean]
    let scores = means.map { String(format: "%.4f", $0) }.joined(separator: ",")
    print("\(name),\(old.samples),\(old.clicks),\(scores),\(automatic.judgedClicks),\(automatic.fixedSamples),\(automatic.fixedClicks)")
}

private func replay(adaptive: Bool, qualityControl: Bool, speeds: [Float], identity: Bool) -> Errors {
    let side = 8192
    let legMS = 24, delayMS = 12, batch = 4
    let x = SIMD2<Float>(1, 0), y = SIMD2<Float>(0, 1)
    let directions = [x, x, -x, -x, y, y, -y, -y]
    let warmupMS = directions.count * legMS
    var host = [SIMD2<Float>(repeating: Float(side / 2))]
    var cursor = CursorPrediction(adaptive: adaptive, qualityControl: qualityControl)
    cursor.confirm(x: 0.5, y: 0.5, visible: true, motion: 0, width: side, height: side, now: 0)
    var errors = Errors()

    // Warm up for one complete path, then measure three more without resetting.
    for ms in 1...(4 * warmupMS) {
        let now = UInt64(ms) * 1_000_000
        let leg = (ms - 1) / legMS
        let speed = speeds[leg % speeds.count]
        let delta = directions[leg % directions.count] * speed
        let gain: Float = identity ? 1 : (speed == 2 ? 0.5 : 2)
        let target = host[ms - 1] + delta * gain
        host.append(target)
        cursor.move(dx: delta.x, dy: delta.y, motion: UInt64(ms), now: now)

        // Sample before releasing any feedback due this tick. A click at each
        // leg endpoint reads the same displayed position without adding motion.
        guard let point = cursor.position(now: now) else { fatalError("no prediction at \(ms) ms") }
        let offset = SIMD2(point.x, point.y) * Float(side) - target
        let error = hypot(Double(offset.x), Double(offset.y))
        if identity {
            precondition(error == 0, "1:1 drift at \(ms) ms, adaptive=\(adaptive), qualityControl=\(qualityControl)")
        }
        if ms > warmupMS {
            errors.samples += 1
            if cursor.usingFixed { errors.fixedSamples += 1 }
            errors.total += error
            if ms % legMS == 0 {
                if cursor.usingFixed { errors.fixedClicks += 1 }
                cursor.markClick()
                errors.clicks += 1
                errors.clickTotal += error
            }
        }

        let ack = ms - delayMS
        if ack > 0 && ack % batch == 0 {
            let p = host[ack] / Float(side)
            cursor.confirm(x: p.x, y: p.y, visible: true, motion: UInt64(ack),
                           width: side, height: side, now: now)
        }
    }
    errors.judgedClicks = cursor.evaluatedClicks
    return errors
}

private func compare(_ name: String, speeds: [Float], identity: Bool = false) {
    let old = replay(adaptive: false, qualityControl: false, speeds: speeds, identity: identity)
    let adaptive = replay(adaptive: true, qualityControl: false, speeds: speeds, identity: identity)
    let automatic = replay(adaptive: true, qualityControl: true, speeds: speeds, identity: identity)
    report(name, old: old, adaptive: adaptive, automatic: automatic)
    if !identity {
        for (mode, result) in [("adaptive", adaptive), ("automatic", automatic)] {
            precondition(result.mean < old.mean * 0.5, "\(name) \(mode) mean error did not halve")
            precondition(result.clickMean < old.clickMean * 0.5, "\(name) \(mode) click error did not halve")
        }
    }
}

#if !CURSOR_ANALYSIS
print("scenario,samples,clicks,old_mean_px,adaptive_mean_px,automatic_mean_px,old_click_mean_px,adaptive_click_mean_px,automatic_click_mean_px,matched_clicks,fixed_samples,fixed_clicks")
private let mixed: [Float] = [2, 10, 2, 10, 10, 2, 10, 2]
compare("identity", speeds: mixed, identity: true)
compare("slow", speeds: [2])
compare("fast", speeds: [10])
compare("mixed", speeds: mixed)
#endif

// Count the cold start too. This synthetic curve has no knowledge of the
// estimator's bands. Round to integer pixels and vary the sampling interval,
// acknowledgement cadence and delay. Reverse direction every 48 movements.
private enum Response: String, CaseIterable {
    case variable_identity, variable, nonlinear
    #if CURSOR_ANALYSIS
    case step6, constant, size, step4, step8, switchCurve
    #endif

    func gain(speed: Double, amount: Double, index: Int) -> Double {
        switch self {
        #if CURSOR_ANALYSIS
        case .step6: return amount > 6 ? 2 : 1
        case .step4: return amount > 4 ? 2 : 1
        case .step8: return amount > 8 ? 2 : 1
        case .constant: return 1.5
        case .size: return 0.6 + 1.4 * amount / (amount + 9)
        case .switchCurve:
            if index > 48 * 16 { return amount > 6 ? 2 : 1 }
            return 0.7 + 1.15 * speed * speed / (speed * speed + 18)
        #endif
        case .variable_identity: return 1
        case .variable: return 0.55 + speed * 0.14
        case .nonlinear: return 0.7 + 1.15 * speed * speed / (speed * speed + 18)
        }
    }
}

private func variable(lead: Int = 0, validation: Bool = false, adaptive: Bool, qualityControl: Bool, response: Response, phase: Int = 0,
                      separateClicks: Bool = false, stable: Bool = false) -> Errors {
    let side = 4096
    var cursor = CursorPrediction(adaptive: adaptive, qualityControl: qualityControl, stable: stable)
    var time: UInt64 = 0
    var host = 2048.0
    var feedback: [(id: UInt64, x: Float, due: UInt64)] = []
    // Clicks are at least 48 ms apart. Only one 16 ms report can be in flight.
    var click: (id: UInt64, motion: UInt64, x: Float, due: UInt64)?
    var errors = Errors()

    func releaseFeedback(at now: UInt64, motionTick: Bool = true) {
        // Only the newest report for earlier movements reaches the UI.
        if motionTick, let latest = feedback.lastIndex(where: { $0.due <= now }) {
            let report = feedback[latest]
            cursor.confirm(x: report.x / Float(side), y: 0.5, visible: true, motion: report.id,
                           width: side, height: side, now: now)
            feedback.removeFirst(latest + 1)
        }
        // Reliable click reports follow all motion feedback due at this time.
        guard let report = click, report.due == now else { return }
        precondition(cursor.evaluatedClicks == errors.clicks - 1, "premature click \(report.id)")
        cursor.confirmClick(id: report.id, motion: report.motion, x: report.x, y: 0.5, now: report.due)
        precondition(cursor.evaluatedClicks == errors.clicks, "unmatched click \(report.id) at motion \(report.motion)")
        click = nil
    }

    cursor.confirm(x: 0.5, y: 0.5, visible: true, motion: 0, width: side, height: side, now: 0)
    for i in 1...1536 {
        let dt: UInt64 = [1_000_000, 1_090_000, 1_030_000, 1_180_000, 1_040_000][i % 5]
        // Deliver between ticks without advancing to the next movement.
        if let click, click.due < time + dt { releaseFeedback(at: click.due, motionTick: false) }
        time += dt
        let step = (i - 1) % 48
        let dx: Double
        if validation {
            let peak: Double = [5,9,7,10,6][((i-1)/96 + phase) % 5]
            let s = sin((Double(step) + 0.5) * .pi / 48)
            dx = (1 + peak * s * s).rounded() * (((i-1)/48).isMultiple(of: 2) ? 1 : -1)
        } else {
            dx = (5 + 4 * sin(Double(step) * .pi / 24)).rounded() * (((i - 1) / 48).isMultiple(of: 2) ? 1 : -1)
        }
        let speed = abs(dx) * 1_000_000 / Double(dt)
        let gain = response.gain(speed: speed, amount: abs(dx), index: i)
        host += dx * gain
        precondition(host > 0 && host < Double(side - 1))
        let target = Float(host.rounded())
        // Every press and release consumes two additional stream positions.
        let motion = UInt64(i + errors.clicks * 2)
        cursor.move(dx: Float(dx), dy: 0, motion: motion, now: time)
        let sample = (i + phase) % 7
        if sample == 0 || sample == 3 {
            feedback.append((motion, target, time + UInt64(8 + i % 9) * 1_000_000))
        }
        releaseFeedback(at: time)
        let p = cursor.position(now: time)!
        let error = abs(Double(p.x * Float(side) - target))
        if cursor.usingFixed { errors.fixedSamples += 1 }
        errors.samples += 1
        errors.total += error
        let shift = validation ? [0,5,11,8,2,14,4,9,13,3,7,1][((i-1)/48 + phase) % 12] : lead
        if step == 47 - shift {
            if cursor.usingFixed { errors.fixedClicks += 1 }
            // The displayed point is fixed. Feedback for this motion is still pending.
            if separateClicks {
                precondition(click == nil)
                let id = motion + 1
                cursor.markClick(id: id)
                click = (id, motion, target / Float(side), time + 16_000_000)
            } else {
                cursor.markClick()
            }
            errors.clicks += 1
            errors.clickTotal += error
            #if CURSOR_ANALYSIS
            errors.clickValues.append(error)
            #endif
        }
    }
    if let click { releaseFeedback(at: click.due, motionTick: false) }
    errors.judgedClicks = cursor.evaluatedClicks
    return errors
}

#if CURSOR_ANALYSIS

print("curve,lead_steps,phase,mean_path_px,mean_click_px,max_click_px,over_2px,judged")
for response in Response.allCases.prefix(6) {
    for lead in 0...8 {
        for phase in 0...6 {
            let r = variable(lead: lead, adaptive: true, qualityControl: true, response: response, phase: phase, separateClicks: true, stable: true)
            precondition(r.clicks == 32 && r.judgedClicks == r.clicks && r.clickValues.count == r.clicks)
            let top = r.clickValues.max()!
            let over = r.clickValues.filter { $0 > 2 }.count
            print("\(response.rawValue),\(lead),\(phase),\(r.mean),\(r.clickMean),\(top),\(over),\(r.judgedClicks)")
        }
    }
}

print("VALIDATION")
print("curve,phase,click,error_px")
for response in Response.allCases {
    for phase in 0...6 {
        let r = variable(validation: true, adaptive: true, qualityControl: true, response: response, phase: phase, separateClicks: true, stable: true)
        precondition(r.clicks == 32 && r.judgedClicks == r.clicks && r.clickValues.count == r.clicks)
        for (i,e) in r.clickValues.enumerated() {
            print("\(response.rawValue),\(phase),\(i+1),\(e)")
        }
    }
}
#else
// Optional short paired timing. The clock includes synthetic trajectory and
// feedback generation, not rendering, input capture or network transport.
if CommandLine.arguments.contains("--cost") {
    FileHandle.standardError.write(Data("stable,events,ns_per_simulated_step,checksum\n".utf8))
    for stable in [false, true, true, false] {
        let start = DispatchTime.now().uptimeNanoseconds
        var checksum = 0.0, count = 0
        for phase in 0..<7 {
            let result = variable(adaptive: true, qualityControl: true, response: .nonlinear, phase: phase,
                                  separateClicks: true, stable: stable)
            checksum += result.total
            count += result.samples
        }
        let elapsed = DispatchTime.now().uptimeNanoseconds - start
        FileHandle.standardError.write(Data("\(stable),\(count),\(Double(elapsed) / Double(count)),\(checksum)\n".utf8))
    }
}

private var wave6: [(name: String, response: Response, phase: Int, old: Errors, adaptive: Errors)] = []
for response in Response.allCases {
    let old = variable(adaptive: false, qualityControl: false, response: response)
    let adaptive = variable(adaptive: true, qualityControl: false, response: response)
    let automatic = variable(adaptive: true, qualityControl: true, response: response)
    report(response.rawValue, old: old, adaptive: adaptive, automatic: automatic)
    wave6.append((response.rawValue, response, 0, old, adaptive))
    if response == .variable_identity {
        precondition(old.total == 0 && adaptive.total == 0 && automatic.total == 0)
    } else if response == .variable {
        precondition(adaptive.mean < old.mean && adaptive.clickMean < old.clickMean)
        precondition(automatic.mean < old.mean && automatic.clickMean < old.clickMean)
    } else {
        // Independent curve. Preserve a visible warning for the measured
        // subpixel regression at reversals even when the path error shrinks.
        precondition(adaptive.mean < old.mean)
        precondition(automatic.mean < old.mean)
        precondition(automatic.clickMean < adaptive.clickMean && automatic.clickMean <= old.clickMean)
        precondition(automatic.judgedClicks > 0 && automatic.judgedClicks < automatic.clicks)
        if adaptive.clickMean >= old.clickMean || automatic.clickMean >= old.clickMean {
            let warning = "Wave 4 regression reference, nonlinear mean click error (px) 1:1=\(old.clickMean), " +
                "adaptive=\(adaptive.clickMean), automatic=\(automatic.clickMean)\n"
            FileHandle.standardError.write(Data(warning.utf8))
        }
    }
}

// Keep the same input and clicks while shifting the host sample cadence by
// each of the other six phases. Include cold start in every independent run.
for phase in 1...6 {
    let old = variable(adaptive: false, qualityControl: false, response: .nonlinear, phase: phase)
    let adaptive = variable(adaptive: true, qualityControl: false, response: .nonlinear, phase: phase)
    let automatic = variable(adaptive: true, qualityControl: true, response: .nonlinear, phase: phase)
    report("nonlinear_phase_\(phase)", old: old, adaptive: adaptive, automatic: automatic)
    wave6.append(("nonlinear_phase_\(phase)", .nonlinear, phase, old, adaptive))
    precondition(automatic.samples == old.samples && automatic.clicks == old.clicks)
    precondition(automatic.mean < old.mean)
}

// Reuse the Wave 5 baselines. Only the automatic predictor receives the
// separate click reports, including clicks skipped by motion feedback.
for run in wave6 {
    let automatic = variable(adaptive: true, qualityControl: true, response: run.response,
                             phase: run.phase, separateClicks: true)
    report("wave6_\(run.name)", old: run.old, adaptive: run.adaptive, automatic: automatic)
    precondition(automatic.samples == run.old.samples && automatic.clicks == run.old.clicks)
    precondition(automatic.judgedClicks == automatic.clicks, "\(run.name) missed click reports")
    if run.response == .variable_identity { precondition(automatic.total == 0) }
    // Click decisions should not turn a short correction into a large
    // movement penalty when the next sweep crosses the same speed band.
    precondition(automatic.mean <= run.adaptive.mean + 0.1)
}

for run in wave6 {
    let stable = variable(adaptive: true, qualityControl: true, response: run.response,
                          phase: run.phase, separateClicks: true, stable: true)
    report("wave7_\(run.name)", old: run.old, adaptive: run.adaptive, automatic: stable)
    precondition(stable.samples == run.old.samples && stable.judgedClicks == run.old.clicks)
    if run.response == .variable_identity { precondition(stable.total == 0) }
    precondition(stable.mean <= run.adaptive.mean + 0.1)
    if stable.clickMean > run.old.clickMean {
        FileHandle.standardError.write(Data("Stable \(run.name) click error exceeds 1:1, see CSV\n".utf8))
    }
}
#endif
