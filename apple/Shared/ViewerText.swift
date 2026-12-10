/// User-facing text that can outlive a change to the GPUI viewer's language.
struct ViewerText: Sendable {
    let english: String
    let german: String

    init(_ english: String, _ german: String) {
        self.english = english
        self.german = german
    }

    var localized: String {
        #if REMOTEMAN_GPUI
            return viewerText(english, german)
        #else
            return english
        #endif
    }
}
