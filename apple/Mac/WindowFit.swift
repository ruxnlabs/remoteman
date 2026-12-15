import CoreGraphics

/// While the local window follows the picture, ignore resize notifications
/// for that exact size. A user resize resumes normal display requests.
struct WindowFit {
    let picture: CGSize
    let video: CGSize

    static func shouldPreserve(width: Int, height: Int, windowWidth: Int, windowHeight: Int) -> Bool {
        windowWidth < width || windowHeight < height
    }

    static func frame(window: CGRect, picture: CGSize, video: CGSize, visible: CGRect, minimum: CGSize) -> CGRect? {
        guard picture.width > 0, picture.height > 0, video.width > 0, video.height > 0 else { return nil }
        let dx = window.width - picture.width, dy = window.height - picture.height
        let aspect = video.width / video.height
        let preferred = max(picture.width, minimum.width - dx, (minimum.height - dy) * aspect)
        let width = min(preferred, visible.width - dx, (visible.height - dy) * aspect)
        guard width > 0 else { return nil }
        let w = min(visible.width, max(minimum.width, width.rounded() + dx))
        let h = min(visible.height, max(minimum.height, (width / aspect).rounded() + dy))
        return CGRect(x: max(visible.minX, min(window.minX, visible.maxX - w)),
                      y: max(visible.minY, min(window.maxY, visible.maxY) - h),
                      width: w, height: h)
    }
}
