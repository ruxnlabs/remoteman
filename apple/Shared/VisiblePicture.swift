// What of a decoded picture is picture, and where it sits in a view.
//
// An AV1 stream says only its coded size (a sequence header has no crop), and an encoder that
// works in whole blocks codes more than it was given. AMD's through VA-API does, and says nothing
// of it: the frames' render size isn't set. What is added is not picture, and where it is zero it
// is green. The size the host and the viewer agreed on is the picture's.
// (For Xcode, the view's geometry is CoreGraphics' own; the tests also run where there is none.)
#if canImport(CoreGraphics)
import CoreGraphics
#endif
import Foundation

struct VisiblePicture: Equatable {
    let width: Int
    let height: Int

    /// A picture that fills its buffer.
    init(width: Int, height: Int) {
        self.width = width
        self.height = height
    }

    /// The agreed size, where the decoded one is exactly what a known encoder makes of it, across
    /// and down. Any other size is another picture's, and is whole, however near it is.
    ///
    /// One doubt stays, and only the host could settle it: a picture that really is of the size
    /// an encoder pads the agreed one to (2240x1152 where 2212x1152 was agreed) can't be told
    /// from the padded one, and is cut.
    init(decodedWidth: Int, decodedHeight: Int, agreedWidth: Int, agreedHeight: Int) {
        let padded = [Self.codedByVCN4(agreedWidth, agreedHeight), Self.codedByVCN5(agreedWidth, agreedHeight)]
            .contains(SIMD2(decodedWidth, decodedHeight))
        self.init(width: padded ? agreedWidth : decodedWidth, height: padded ? agreedHeight : decodedHeight)
    }

    // What Mesa 26.3.3 has AMD's encoders code (`radeon_vcn_enc_av1_get_session_param`), with the
    // alignments and the smallest and largest sizes it lets them be given in `ac_video.c`.

    /// VCN 4 (Radeon 700M and RX 7000): a width 64 divides and a height 16 divides, but where 8
    /// divides the height and 16 doesn't, two rows more and no others, so 1080 becomes 1082.
    private static func codedByVCN4(_ width: Int, _ height: Int) -> SIMD2<Int>? {
        guard (128...8192).contains(width), (128...4352).contains(height) else { return nil }
        return SIMD2(up(width, to: 64), height % 16 == 8 ? height + 2 : up(height, to: 16))
    }

    /// VCN 5.0 (RX 9000): a width 8 divides and an even height. From 5.3 on nothing is added.
    private static func codedByVCN5(_ width: Int, _ height: Int) -> SIMD2<Int>? {
        guard (320...8192).contains(width), (128...4352).contains(height) else { return nil }
        return SIMD2(up(width, to: 8), up(height, to: 2))
    }

    private static func up(_ n: Int, to block: Int) -> Int { (n + block - 1) / block * block }

    /// Where the shader samples, normalised as the sampler reads it: the part of the planes that is
    /// picture, and the last place to sample in each plane, the centre of its last texel that is
    /// picture, so that filtering takes nothing from beyond the edge. In 4:2:0 the chroma's last
    /// centre is further in than the luma's. Laid out as `Picture` in the shaders.
    struct Sampling: Equatable {
        var visible: SIMD2<Float>
        var lumaLast: SIMD2<Float>
        var chromaLast: SIMD2<Float>
    }

    /// `luma` and `chroma`: the planes' sizes in texels.
    func sampling(luma: SIMD2<Int>, chroma: SIMD2<Int>) -> Sampling {
        func last(_ visible: Int, _ luma: Int, _ plane: Int) -> Float {
            let texels = plane < luma ? (visible + 1) / 2 : visible
            return (Float(texels) - 0.5) / Float(plane)
        }
        return Sampling(
            visible: SIMD2(Float(width) / Float(luma.x), Float(height) / Float(luma.y)),
            lumaLast: SIMD2(last(width, luma.x, luma.x), last(height, luma.y, luma.y)),
            chromaLast: SIMD2(last(width, luma.x, chroma.x), last(height, luma.y, chroma.y)))
    }
}

/// A picture's size in pixels and where it sits in a view, taken together: a click is a place in
/// `rect`, and a pixel of a picture of `size`.
struct PicturePlace: Equatable {
    let size: CGSize
    let rect: CGRect

    /// The picture in a view of `bounds`: as large as fits, centred; magnified by `zoom` with its
    /// top left at `origin` (fractions of the view). Nil without a picture or a view.
    init?(size: CGSize, in bounds: CGSize, zoom: CGFloat = 1, origin: CGPoint = .zero) {
        guard size.width > 0, size.height > 0, bounds.width > 0, bounds.height > 0 else { return nil }
        let s = min(bounds.width / size.width, bounds.height / size.height)
        let z = max(1, zoom)
        let w = size.width * s * z, h = size.height * s * z
        // A picture larger than the view covers it edge to edge; a smaller one is centred.
        func place(_ origin: CGFloat, _ size: CGFloat, _ room: CGFloat) -> CGFloat {
            size <= room ? (room - size) / 2 : min(0, max(room - size, origin))
        }
        self.size = size
        rect = CGRect(
            x: place(z > 1 ? origin.x * bounds.width : 0, w, bounds.width),
            y: place(z > 1 ? origin.y * bounds.height : 0, h, bounds.height), width: w, height: h)
    }

    /// The picture's pixels to a unit of the view.
    var pixelsPerUnit: CGFloat { size.width / rect.width }
}

/// A pointer drawn over the picture. One under a hand (a mouse's, a trackpad's) is at a place of
/// the view and stays there; any other is on a spot of the picture, and goes where that goes when
/// the picture has another size, or is magnified.
struct PicturePointer {
    /// Where it is in the view.
    private(set) var at: CGPoint?
    /// The spot of the picture it is on, as fractions.
    private var spot: CGPoint?

    /// Under a hand at `p`, or gone.
    mutating func hold(at p: CGPoint?) {
        at = p
        spot = nil
    }

    /// On a spot the computer named.
    mutating func put(on spot: CGPoint, of picture: CGRect) {
        self.spot = spot
        follow(picture)
    }

    /// Moved to `p` with nothing of a hand there (a finger that moves it from elsewhere).
    mutating func push(to p: CGPoint, over picture: CGRect) {
        at = p
        spot = picture.width > 0 && picture.height > 0
            ? CGPoint(x: (p.x - picture.minX) / picture.width, y: (p.y - picture.minY) / picture.height) : nil
    }

    /// The picture is in this place now.
    mutating func follow(_ picture: CGRect) {
        guard let spot else { return }
        at = CGPoint(x: picture.minX + spot.x * picture.width, y: picture.minY + spot.y * picture.height)
    }
}

/// The size of the picture on screen, kept apart from the pictures on their way to it: a newer one
/// of another size may wait while the one before is still being drawn and shown.
struct ShownSize {
    private var shown: CGSize?
    /// Counts the clearings, so that a drawing begun before one isn't taken for a picture after it.
    private(set) var round = 0

    /// The size to go by: of what is shown, or where nothing has been yet, of the `first` picture
    /// that will be (the one being drawn, before one that waits).
    func size(first: CGSize?) -> CGSize? { shown ?? first }

    /// A drawing begun in `round` has been handed over to be shown.
    mutating func drawn(_ size: CGSize?, round: Int) {
        if round == self.round { shown = size }
    }

    mutating func clear() {
        shown = nil
        round += 1
    }
}
