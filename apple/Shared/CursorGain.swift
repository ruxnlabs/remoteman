/// Display-only Windows pixels per local count. Each speed band learns independently.
struct CursorGain {
    private struct Band {
        var scale: Float = 1
        var center: Float = 0
        private var candidateSpeed: Float = 0
        private var candidate: Float = 1
        private var weight: Float = 0
        private var matches = 0
        private var unconfirmed = 0

        mutating func observe(gain: Float, counts: Float, speed: Float) {
            // A pixel of rounding matters more on a short stroke. Weight longer
            // strokes more, but never let a single long stroke dominate forever.
            let tolerance = max(0.10 * candidate, 1.25 / counts)
            if abs(gain - candidate) > tolerance {
                matches = 0
                weight = 0
            }
            let contribution = min(counts, 32)
            weight += contribution
            candidate += (gain - candidate) * (contribution / weight)
            candidateSpeed += (speed - candidateSpeed) * (contribution / weight)
            matches = min(matches + 1, 4)

            if matches == 4 {
                scale = min(2.5, max(0.5, candidate))
                center = candidateSpeed
                weight *= 0.75
                unconfirmed = 0
            } else {
                // Hold through an isolated outlier and the next warm-up. If
                // no consistent replacement emerges, discard the stale gain.
                unconfirmed = min(unconfirmed + 1, 6)
                if unconfirmed == 6 {
                    scale = 1
                    center = 0
                }
            }
        }
    }

    static let bandCount = 8
    private var bands = Array(repeating: Band(), count: bandCount)

    init() {}

    var calibrated: Bool { bands.contains { $0.center > 0 } }

    static func band(_ speed: Float) -> Int {
        if speed < 3 {
            if speed < 0.75 { return speed < 0.375 ? 0 : 1 }
            return speed < 1.5 ? 2 : 3
        }
        if speed < 12 { return speed < 6 ? 4 : 5 }
        return speed < 24 ? 6 : 7
    }

    mutating func observe(dx: Float, dy: Float, actualX: Float, actualY: Float, speed: Float) {
        guard speed.isFinite, speed > 0 else { return }
        let counts = (dx * dx + dy * dy).squareRoot()
        guard counts.isFinite, counts >= 4 else { return }

        // Project onto the local direction. Sideways motion must not inflate
        // the gain, even on a diagonal. Allow for quantized host endpoints.
        let along = (dx * actualX + dy * actualY) / counts
        let across = abs(dx * actualY - dy * actualX) / counts
        guard along.isFinite, along >= 0.5 * counts - 1, along <= 2.5 * counts + 1,
              across <= max(1.5, 0.12 * along), across <= 0.3 * along else { return }
        bands[Self.band(speed)].observe(gain: along / counts, counts: counts, speed: speed)
    }

    func scale(speed: Float) -> Float {
        guard speed.isFinite, speed > 0 else { return 1 }
        // Blend between reliable measurements on either side. An abrupt
        // change at a band boundary otherwise looks like a speed jump.
        let index = Self.band(speed)
        var lower: Band?
        for band in bands where band.center > 0 {
            if band.center == speed { return band.scale }
            if band.center > speed {
                if let lower, band.center <= 8 * lower.center {
                    let fraction = (speed - lower.center) / (band.center - lower.center)
                    return lower.scale + fraction * (band.scale - lower.scale)
                }
                break
            }
            lower = band
        }
        return bands[index].scale
    }
}
