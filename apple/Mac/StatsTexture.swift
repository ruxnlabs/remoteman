import Metal
import CoreGraphics
import Foundation

/// Double-buffers two cached `MTLTexture`s so twice-per-second statistics uploads reuse GPU
/// memory instead of allocating a fresh texture every tick. Reallocates only on size change
/// or when hidden. Metal retains any in-flight texture until its command buffer completes.
final class StatsTexture {
    private let lock = NSLock()
    private var pool: [MTLTexture?] = [nil, nil]
    private var inFlight: [Int] = [0, 0]
    private var poolWidth = 0
    private var poolHeight = 0
    private var activeSlot = 0
    private var texture: MTLTexture?
    private var textureSlot = 0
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

        let (slot, reusable): (Int, MTLTexture?) = lock.withLock {
            if poolWidth != w || poolHeight != h {
                pool = [nil, nil]
                inFlight = [0, 0]
                poolWidth = w
                poolHeight = h
                activeSlot = 0
                return (0, nil)
            }
            let nextSlot = texture == nil ? 0 : (1 - activeSlot)
            if inFlight[nextSlot] == 0 {
                return (nextSlot, pool[nextSlot])
            }
            // Rare: both slots are still in flight on the GPU — allocate a fresh texture for this
            // slot while Metal retains the previous one until completion.
            return (nextSlot, nil)
        }

        let targetTexture: MTLTexture
        if let reusable {
            targetTexture = reusable
        } else {
            let desc = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .rgba8Unorm, width: w, height: h,
                                                               mipmapped: false)
            desc.usage = .shaderRead
            guard let created = device.makeTexture(descriptor: desc) else { return false }
            targetTexture = created
        }

        withExtendedLifetime(data) {
            targetTexture.replace(region: MTLRegionMake2D(0, 0, w, h), mipmapLevel: 0,
                                  withBytes: bytes, bytesPerRow: image.bytesPerRow)
        }
        lock.withLock {
            if poolWidth == w && poolHeight == h {
                pool[slot] = targetTexture
                if reusable == nil { inFlight[slot] = 0 }
                activeSlot = slot
            }
            self.texture = targetTexture
            self.textureSlot = slot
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
            pool = [nil, nil]
            inFlight = [0, 0]
            poolWidth = 0
            poolHeight = 0
            activeSlot = 0
            revision += 1
        }
    }

    func encode(into target: MTLTexture, encoder: MTLRenderCommandEncoder, commandBuffer: MTLCommandBuffer,
                pipeline: () -> MTLRenderPipelineState?) {
        let state: (image: MTLTexture, slot: Int, point: CGPoint, version: Int, last: Int)? = lock.withLock {
            guard let image = texture else { return nil }
            let slot = textureSlot
            if pool[slot] === image { inFlight[slot] += 1 }
            return (image, slot, origin, revision, completed)
        }
        guard let state else { return }
        guard let pipelineState = pipeline() else {
            lock.withLock {
                if pool[state.slot] === state.image {
                    inFlight[state.slot] = max(0, inFlight[state.slot] - 1)
                }
            }
            return fail(state.version)
        }

        let width = Double(target.width), height = Double(target.height)
        let w = Double(state.image.width), h = Double(state.image.height)
        var rect = SIMD4<Float>(Float(w / width), Float(h / height),
                                Float((2 * state.point.x + w) / width - 1), Float(1 - (2 * state.point.y + h) / height))
        encoder.setRenderPipelineState(pipelineState)
        encoder.setVertexBytes(&rect, length: MemoryLayout<SIMD4<Float>>.size, index: 0)
        encoder.setFragmentTexture(state.image, index: 0)
        encoder.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)

        let trackRevision = state.version > state.last
        let usedImage = state.image
        let usedSlot = state.slot
        let version = state.version
        commandBuffer.addCompletedHandler { [weak self] buffer in
            guard let self else { return }
            self.lock.withLock {
                if self.pool[usedSlot] === usedImage {
                    self.inFlight[usedSlot] = max(0, self.inFlight[usedSlot] - 1)
                }
                if trackRevision, buffer.status == .completed {
                    self.completed = max(self.completed, version)
                }
            }
            if trackRevision, buffer.status != .completed {
                self.fail(version)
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
