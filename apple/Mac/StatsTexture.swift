import Metal
import CoreGraphics
import Foundation

/// The main thread replaces whole textures. The present queue only takes a
/// snapshot. Metal retains the old texture while its command buffer is in flight.
final class StatsTexture {
    private let lock = NSLock()
    private var texture: MTLTexture?
    private var origin = CGPoint.zero
    private var revision = 0
    private var completed = 0
    private var onFailure: (@MainActor () -> Void)?

    var revisions: (uploaded: Int, completed: Int) {
        lock.withLock { (revision, completed) }
    }

    func upload(_ image: CGImage, at origin: CGPoint, device: MTLDevice,
                onFailure: @escaping @MainActor () -> Void) -> Bool {
        let w = image.width, h = image.height
        guard (1...16384).contains(w), (1...16384).contains(h),
              image.bitsPerComponent == 8, image.bitsPerPixel == 32, image.bytesPerRow >= w * 4,
              image.alphaInfo == .premultipliedLast,
              image.bitmapInfo.intersection(.byteOrderMask) == .byteOrder32Big,
              let data = image.dataProvider?.data, let bytes = CFDataGetBytePtr(data),
              CFDataGetLength(data) / h >= image.bytesPerRow else { return false }
        let desc = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .rgba8Unorm, width: w, height: h,
                                                           mipmapped: false)
        desc.usage = .shaderRead
        guard let texture = device.makeTexture(descriptor: desc) else { return false }
        withExtendedLifetime(data) {
            texture.replace(region: MTLRegionMake2D(0, 0, w, h), mipmapLevel: 0,
                            withBytes: bytes, bytesPerRow: image.bytesPerRow)
        }
        lock.withLock {
            self.texture = texture
            self.onFailure = onFailure
            self.origin = origin
            revision += 1
        }
        return true
    }

    func move(to point: CGPoint) {
        lock.withLock {
            origin = point
            revision += 1
        }
    }

    func hide() {
        lock.withLock {
            texture = nil
            onFailure = nil
            revision += 1
        }
    }

    func encode(into target: MTLTexture, encoder: MTLRenderCommandEncoder, commandBuffer: MTLCommandBuffer,
                pipeline: () -> MTLRenderPipelineState?) {
        let (image, point, version, last) = lock.withLock { (texture, origin, revision, completed) }
        guard let image else { return }
        guard let state = pipeline() else { return fail(version) }

        let width = Double(target.width), height = Double(target.height)
        let w = Double(image.width), h = Double(image.height)
        var rect = SIMD4<Float>(Float(w / width), Float(h / height),
                                Float((2 * point.x + w) / width - 1), Float(1 - (2 * point.y + h) / height))
        encoder.setRenderPipelineState(state)
        encoder.setVertexBytes(&rect, length: MemoryLayout<SIMD4<Float>>.size, index: 0)
        encoder.setFragmentTexture(image, index: 0)
        encoder.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)

        if version > last {
            commandBuffer.addCompletedHandler { [weak self] buffer in
                guard let self else { return }
                guard buffer.status == .completed else { return self.fail(version) }
                self.lock.withLock { self.completed = max(self.completed, version) }
            }
        }
    }

    private func fail(_ version: Int) {
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            let callback = self.lock.withLock { version == self.revision ? self.onFailure : nil }
            callback?()
        }
    }
}
