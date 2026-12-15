import AppKit

@MainActor
final class StatsAccessibility {
    private class Item: NSAccessibilityElement {
        weak var owner: StatsAccessibility?
        var rect = CGRect.zero

        // A window move can change screen coordinates without changing the card layout.
        override func accessibilityFrame() -> NSRect {
            MainActor.assumeIsolated {
                guard let view = owner?.view, let window = view.window else { return .zero }
                return window.convertToScreen(view.convert(rect, to: nil))
            }
        }
    }

    private final class Button: Item {
        let target: StatsTarget

        init(_ target: StatsTarget) {
            self.target = target
            super.init()
            setAccessibilityRole(.button)
            setAccessibilityElement(true)
            setAccessibilityEnabled(true)
        }

        override func accessibilityPerformPress() -> Bool {
            MainActor.assumeIsolated {
                guard let owner, owner.view?.window != nil else { return false }
                owner.press(target)
                return true
            }
        }
    }

    private weak var view: NSView?
    private let press: (StatsTarget) -> Void
    private let text = Item()
    private let buttons = [Button(.close), Button(.details), Button(.reset)]
    private var visible: [Item] = []
    private weak var focusedButton: Button?

    init(view: NSView, press: @escaping (StatsTarget) -> Void) {
        self.view = view
        self.press = press
        text.setAccessibilityRole(.staticText)
        text.setAccessibilityElement(true)
    }

    func update(labels: [StatsTarget: String], frames: [StatsTarget: CGRect], summary: String,
                card: CGRect, focused: StatsTarget?) {
        guard let view, view.window != nil, !card.isEmpty else { return hide() }
        let valueChanged = text.accessibilityValue() as? String != summary
        var layoutChanged = text.rect != card
        text.rect = card
        if valueChanged { text.setAccessibilityValue(summary) }

        var children: [Item] = []
        var focus: Button?
        for button in buttons {
            let target = button.target
            guard let frame = frames[target], !frame.isEmpty, let label = labels[target], !label.isEmpty else { continue }
            if button.rect != frame || button.accessibilityLabel() != label {
                button.rect = frame
                button.setAccessibilityLabel(label)
                layoutChanged = true
            }
            if target == focused { focus = button }
            children.append(button)
        }
        // Keep the full-card text behind the controls for accessibility hit testing.
        children.append(text)
        if children != visible {
            setChildren(children, in: view)
        } else if layoutChanged {
            NSAccessibility.post(element: view, notification: .layoutChanged)
        } else if valueChanged {
            NSAccessibility.post(element: text, notification: .valueChanged)
        }
        if focusedButton !== focus {
            focusedButton?.setAccessibilityFocused(false)
            focusedButton = focus
            focus?.setAccessibilityFocused(true)
            NSAccessibility.post(element: focus ?? view, notification: .focusedUIElementChanged)
        }
    }

    func hide() {
        focusedButton?.setAccessibilityFocused(false)
        focusedButton = nil
        if let view, !visible.isEmpty { setChildren([], in: view) }
    }

    private func setChildren(_ children: [Item], in view: NSView) {
        let others = (view.accessibilityChildren() ?? []).filter { child in
            !visible.contains { $0 === child as AnyObject }
        }
        for item in visible where !children.contains(item) {
            item.owner = nil
            item.setAccessibilityParent(nil)
        }
        for item in children where item.owner == nil {
            item.owner = self
            item.setAccessibilityParent(view)
        }
        visible = children
        let all = others + children
        view.setAccessibilityChildren(all.isEmpty ? nil : all)
        NSAccessibility.post(element: view, notification: .layoutChanged)
    }
}
