// The tests of apple/Shared/VisiblePicture.swift, as a program (the Xcode project has no test target):
//
//     swiftc apple/Shared/VisiblePicture.swift apple/Tests/visible-picture/main.swift -o /tmp/visible-picture && /tmp/visible-picture
import Foundation

var failures = 0
func check(_ ok: Bool, _ what: String, line: Int = #line) {
    if !ok {
        failures += 1
        print("FAIL line \(line): \(what)")
    }
}

func visible(_ decoded: (Int, Int), _ agreed: (Int, Int)) -> [Int] {
    let v = VisiblePicture(decodedWidth: decoded.0, decodedHeight: decoded.1, agreedWidth: agreed.0, agreedHeight: agreed.1)
    return [v.width, v.height]
}

// Measured from VCN 4 (FFmpeg's av1_vaapi, Mesa 26.3.3): the picture is what was agreed.
for width in [2210, 2212, 2214, 2216, 2220, 2224] {
    check(visible((2240, 1152), (width, 1152)) == [width, 1152], "\(width) padded to 2240")
}
check(visible((2368, 1152), (2328, 1152)) == [2328, 1152], "2328 padded to 2368")
check(visible((2240, 1152), (2212, 1146)) == [2212, 1146], "1146 padded to 1152")
check(visible((1920, 1082), (1920, 1080)) == [1920, 1080], "1080 padded to 1082")
// As Mesa's source has it: 16 divides the height, or two rows where 8 does.
check(visible((1408, 1056), (1370, 1044)) == [1370, 1044], "both axes padded")
check(visible((1600, 902), (1600, 900)) == [1600, 902], "900 isn't a multiple of 8: 912, not 902")
check(visible((1600, 912), (1600, 900)) == [1600, 900], "900 padded to 912")
// VCN 5.0: a width 8 divides.
check(visible((2216, 1152), (2212, 1152)) == [2212, 1152], "2212 padded to 2216")
check(visible((1376, 1044), (1370, 1044)) == [1370, 1044], "1370 padded to 1376")
// Nothing added.
check(visible((1920, 1080), (1920, 1080)) == [1920, 1080], "no padding")
// Near, but no encoder's: another picture, never cut.
for width in [2214, 2218, 2224, 2232, 2238, 2242, 2272, 2304] {
    check(visible((width, 1152), (2212, 1152)) == [width, 1152], "\(width) isn't 2212 padded")
}
for height in [1084, 1086, 1088, 1090, 1096, 1120] {
    check(visible((1920, height), (1920, 1080)) == [1920, height], "\(height) isn't 1080 padded")
}
check(visible((2240, 1154), (2212, 1152)) == [2240, 1154], "padded across, two rows more where there are none")
check(visible((2212, 1168), (2212, 1152)) == [2212, 1168], "a block of rows more")
check(visible((1376, 1056), (1370, 1044)) == [1376, 1056], "VCN 5's width with VCN 4's height")
// Sizes Mesa doesn't give these encoders: nothing to have padded them.
check(visible((2176, 5120), (2160, 5120)) == [2176, 5120], "taller than 4352")
check(visible((2176, 4352), (2160, 4350)) == [2160, 4350], "the tallest")
check(visible((8256, 1152), (8200, 1152)) == [8256, 1152], "wider than 8192")
check(visible((128, 112), (100, 100)) == [128, 112], "smaller than 128")
check(visible((304, 200), (298, 200)) == [304, 200], "narrower than VCN 5 takes")
check(visible((2560, 1440), (1920, 1080)) == [2560, 1440], "larger")
check(visible((1920, 1080), (2560, 1440)) == [1920, 1080], "smaller")
check(visible((2240, 1080), (2212, 1152)) == [2240, 1080], "padded across, but shorter")
// A size nobody said.
check(visible((1280, 720), (0, 0)) == [1280, 720], "nothing agreed")
check(visible((0, 0), (0, 0)) == [0, 0], "nothing at all")

// Where a picture sits, and the size it goes with.
let view = CGSize(width: 2000, height: 1000)
let fitted = PicturePlace(size: CGSize(width: 1370, height: 1044), in: view)!
check(abs(fitted.rect.minX - 343.87) < 0.01 && fitted.rect.minY == 0 && fitted.rect.height == 1000, "fitted and centred")
check(abs(fitted.pixelsPerUnit - 1.044) < 1e-9, "the picture's pixels to a unit of the view")
let magnified = PicturePlace(size: CGSize(width: 2000, height: 1000), in: view, zoom: 2, origin: CGPoint(x: -0.25, y: -3))!
check(magnified.rect == CGRect(x: -500, y: -1000, width: 4000, height: 2000), "magnified, and kept over the view")
check(PicturePlace(size: .zero, in: view) == nil && PicturePlace(size: view, in: .zero) == nil, "no picture or no view")

// The pointer on the picture: from 1370x1044 to 1920x1080 in the same view.
let narrow = fitted.rect, wide16 = PicturePlace(size: CGSize(width: 1920, height: 1080), in: view)!.rect
func near(_ p: CGPoint?, _ x: CGFloat, _ y: CGFloat) -> Bool { p.map { abs($0.x - x) < 0.01 && abs($0.y - y) < 0.01 } ?? false }
var pointer = PicturePointer()
pointer.follow(narrow)
check(pointer.at == nil, "no pointer")
pointer.put(on: CGPoint(x: 0, y: 0.5), of: narrow)
check(near(pointer.at, 343.87, 500), "where the computer said")
pointer.follow(wide16)
check(near(pointer.at, 111.11, 500), "still on that spot of the picture when it is another size")
pointer.push(to: CGPoint(x: wide16.midX, y: 250), over: wide16)
pointer.follow(narrow)
check(near(pointer.at, 1000, 250), "moved by a finger elsewhere: on its spot too")
pointer.push(to: CGPoint(x: narrow.minX, y: 250), over: narrow)
pointer.follow(wide16)
check(near(pointer.at, 111.11, 250), "and at the edge")
pointer.hold(at: CGPoint(x: 400, y: 300))
pointer.follow(narrow)
check(near(pointer.at, 400, 300), "under a hand it stays where the hand is")
pointer.hold(at: nil)
pointer.follow(wide16)
check(pointer.at == nil, "gone, and not back")

// A picture of another size that waits changes nothing until it has been drawn.
let a = CGSize(width: 1370, height: 1044), b = CGSize(width: 1920, height: 1080)
var shown = ShownSize()
check(shown.size(first: nil) == nil && shown.size(first: a) == a, "the first picture, on its way")
shown.drawn(a, round: shown.round)
check(shown.size(first: b) == a, "a newer one waits")
shown.drawn(b, round: shown.round)
check(shown.size(first: b) == b, "and has been drawn")
let begun = shown.round
shown.clear()
shown.drawn(b, round: begun)
check(shown.size(first: nil) == nil, "a drawing begun before the clearing is no picture after it")

/// How much of a texel past the picture a bilinear sample at `at` (normalised) takes in a plane
/// `plane` texels wide whose picture is `picture` texels wide.
func beyond(_ at: Float, _ plane: Int, _ picture: Int) -> Double {
    max(0, Double(at) * Double(plane) - (Double(picture) - 0.5))
}

for (size, buffer) in [((2212, 1152), (2240, 1152)), ((1370, 1044), (1408, 1056)), ((1920, 1080), (1920, 1082)), ((1920, 1080), (1920, 1080))] {
    for half in [true, false] {
        let v = VisiblePicture(width: size.0, height: size.1)
        let luma = SIMD2(buffer.0, buffer.1)
        let chroma = half ? SIMD2(buffer.0 / 2, buffer.1 / 2) : luma
        let s = v.sampling(luma: luma, chroma: chroma)
        let name = "\(size) in \(buffer), \(half ? "4:2:0" : "4:4:4")"
        for axis in 0...1 {
            let picture = axis == 0 ? size.0 : size.1
            // Drawn smaller, at its own size and larger: no sample takes anything from beyond the edge.
            for out in [picture / 2, picture * 3 / 4, picture, picture * 3 / 2, picture * 2] {
                for i in [0, out / 2, out - 2, out - 1] {
                    let at = (Float(i) + 0.5) / Float(out) * s.visible[axis]
                    check(beyond(min(at, s.lumaLast[axis]), luma[axis], picture) < 1e-3, "luma of \(name), \(i) of \(out)")
                    check(beyond(min(at, s.chromaLast[axis]), chroma[axis], half ? picture / 2 : picture) < 1e-3, "chroma of \(name), \(i) of \(out)")
                    // At its own size every luma texel is read at its centre, the last one too.
                    if out == picture {
                        check(abs(Double(min(at, s.lumaLast[axis])) * Double(luma[axis]) - (Double(i) + 0.5)) < 2e-3, "texel \(i) of \(name)")
                    }
                }
            }
        }
    }
}
// The luma's limit would take a quarter of the chroma texel past the edge.
let wide = VisiblePicture(width: 2212, height: 1152).sampling(luma: SIMD2(2240, 1152), chroma: SIMD2(1120, 576))
check(abs(beyond(wide.lumaLast.x, 1120, 1106) - 0.25) < 1e-3, "the chroma needs a limit of its own")
// Three float2 in the shader.
check(MemoryLayout<VisiblePicture.Sampling>.size == 24, "the shader's layout")

print(failures == 0 ? "PASS: what of a decoded picture is picture, where it sits and where it is sampled" : "\(failures) failed")
exit(failures == 0 ? 0 : 1)
