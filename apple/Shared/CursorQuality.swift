/// Compares paired endpoint errors in host pixels for one prediction context.
struct CursorQuality {
    private(set) var prefersFixed = false
    private var challengerWins: UInt8 = 0

    init(prefersFixed: Bool = false) { self.prefersFixed = prefersFixed }

    mutating func observe(fixedError: Float, adaptiveError: Float) {
        guard fixedError.isFinite, fixedError >= 0,
              adaptiveError.isFinite, adaptiveError >= 0 else { return }

        // Each endpoint gets one vote regardless of the size of the miss.
        // Near ties age out old votes without favoring either predictor.
        let advantage = prefersFixed ? fixedError - adaptiveError : adaptiveError - fixedError
        challengerWins = (challengerWins << 1) & 0b11111
        if advantage > 0.125 { challengerWins |= 1 }

        // Require four wins in the last five endpoints in either direction.
        if challengerWins.nonzeroBitCount >= 4 {
            prefersFixed.toggle()
            challengerWins = 0
        }
    }
}
