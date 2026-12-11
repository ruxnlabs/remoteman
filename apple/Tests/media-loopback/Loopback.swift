// Run with tools/test-macos-media-loopback.sh. Only the capture devices and the virtual drivers are replaced.
import AVFoundation
import RemotemanCore

func hostLog(_ line: String) { print(line) }

func check(_ ok: Bool, _ info: String) {
    if !ok {
        FileHandle.standardError.write(Data(("FAIL " + info + "\n").utf8))
        exit(1)
    }
    print("PASS " + info)
}

private func wait(_ predicate: () -> Bool) -> Bool {
    let end = ProcessInfo.processInfo.systemUptime + 5
    while !predicate() && ProcessInfo.processInfo.systemUptime < end {
        RunLoop.main.run(until: Date().addingTimeInterval(0.01))
    }
    return predicate()
}

private func checkAudio(_ got: Received, sent: (packets: Int, bytes: Int)) {
    check((96...100).contains(sent.packets) && got.micNumbers == (0..<sent.packets).map(UInt32.init)
        && got.starts == [0] && got.micBytes == sent.bytes,
        "Opus packets=\(got.micNumbers.count), bytes=\(got.micBytes), contiguous from 0, one start")
    check(got.lengths.count == sent.packets && (1...480).contains(got.lengths.first ?? 0)
        && got.lengths.dropFirst().allSatisfy { $0 == 480 } && got.pcm.count >= 46080
        && got.concealed == 0,
        "decoded \(got.pcm.count) PCM samples, 480 per packet after codec priming, no concealment")
    let stable = got.pcm.dropFirst(4800)
    let crossings = zip(stable, stable.dropFirst()).filter { $0 <= 0 && $1 > 0 }.count
    let hz = Double(crossings) * 48000 / Double(stable.count)
    let rms = sqrt(stable.reduce(0.0) { $0 + Double($1 * $1) } / Double(stable.count))
    check((657...663).contains(hz) && (0.10...0.15).contains(rms), String(format: "decoded sine %.2f Hz, %.4f rms", hz, rms))
}

@main
struct Loopback {
    static func main() throws {
        alarm(30) // Bound a stalled codec or transport as well as the asynchronous waits below.
        let temp = URL(fileURLWithPath: CommandLine.arguments[1])
        let hostDir = temp.appendingPathComponent("host"), clientDir = temp.appendingPathComponent("client")
        for dir in [hostDir, clientDir] { try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: false) }
        ViewerSession.stateOverride = clientDir.path
        Sharing.isolatedDirectory = clientDir
        SoundPlayer.silent = true

        let receiver = Receiver()
        defer { receiver.stop() }
        var err = [CChar](repeating: 0, count: 512)
        guard let host = rm_host_start("127.0.0.1:0", hostDir.path, "AV fixture", "test", "video,mic,camera", 1, receiver.callbacks(), &err, err.count)
        else { throw BitstreamError(String(cString: err)) }
        defer { rm_host_stop(host) }
        rm_host_info(host, &err, err.count)
        let address = String(String(cString: err).split(separator: "\t")[0])
        var micSource: MicSender?, cameraSource: CameraSender?
        let viewer = ViewerSession(microphoneCapture: .init(allowed: { $0(true) }, start: { sender in
            micSource = sender
            return sender.startEncoding(format: toneFormat)
        }), cameraCapture: .init(allowed: { $0(true) }, start: { sender in
            cameraSource = sender
            sender.startEncoding()
            return nil
        }))
        viewer.connect(host: address, pair: true, name: "Synthetic AV", display: .init(width: 640, height: 360, scale: 1, refresh: 30))
        defer { viewer.disconnect() }
        check(wait { viewer.has("camera") && viewer.has("mic") }, "local QUIC session at \(address), viewer state \(viewer.state)")
        check(!viewer.micOn && !viewer.cameraOn && micSource == nil && cameraSource == nil, "both capture devices start off")
        viewer.setMic(true)
        viewer.setCamera(true)
        guard let mic = micSource, let camera = cameraSource else { throw BitstreamError("Capture did not start") }
        check(wait {
            let messages = receiver.snapshot().messages
            return messages.contains { $0["t"] as? String == "camera" && $0["on"] as? Bool == true && $0["codec"] as? String == "h264"
                && $0["width"] as? Int == 1280 && $0["height"] as? Int == 720 && $0["fps"] as? Int == 30 }
                && messages.contains { $0["t"] as? String == "mic" && $0["on"] as? Bool == true && $0["codec"] as? String == "opus"
                    && $0["rate"] as? Int == 48000 && $0["channels"] as? Int == 1 && $0["frame_us"] as? Int == 10000 }
        }, "host received both format announcements")

        for i in 0..<100 {
            mic.submit(tone(i))
            if i < 96 && i % 6 == 0 {
                let frame = i / 6
                if frame == 8 {
                    check(rm_host_send_message(host, "{\"t\":\"camera_keyframe\"}") == 1
                        && wait { CameraSender.queue.sync { camera.asked == 1 } }, "host keyframe request reached the camera")
                }
                CameraSender.queue.sync { camera.encode(picture(frame)) }
            }
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        }
        CameraSender.queue.sync { camera.completeFrames() }
        let sent = mic.totals
        let complete = wait {
            let got = receiver.snapshot()
            return got.micNumbers.count == sent.packets && got.cameraNumbers.count == 16
        }
        let got = receiver.snapshot()
        check(complete, "host received \(got.micNumbers.count)/\(sent.packets) microphone packets and \(got.cameraNumbers.count)/16 pictures")
        checkAudio(got, sent: sent)
        check(got.cameraNumbers == Array(0..<16) && got.keys.contains(0) && got.keys.contains(8) && !got.keys.contains(7)
            && got.cameraBytes == CameraSender.queue.sync { camera.totals.bytes } && got.largestFrame > 3000,
            "H.264 keys=\(got.keys), largest reassembled frame=\(got.largestFrame) bytes")
        check(got.frameIDs == Array(0..<16) && got.undecodable == 0,
              "decoded 1280x720 split field and frame IDs \(got.frameIDs)")

        viewer.setMic(false)
        check(wait { receiver.snapshot().announcedOff("mic", after: got.messages.count) }, "host received mic off")
        mic.submit(tone(100))
        CameraSender.queue.sync {
            camera.encode(picture(6))
            camera.completeFrames()
        }
        check(wait { receiver.snapshot().frameIDs == got.frameIDs + [6] } && !viewer.micOn && viewer.cameraOn,
              "camera still delivered picture 6 after mic off")

        viewer.setCamera(false)
        check(wait { receiver.snapshot().announcedOff("camera", after: got.messages.count) }, "host received camera off")
        CameraSender.queue.sync { camera.encode(picture(2)) }
        RunLoop.main.run(until: Date().addingTimeInterval(0.25))
        let after = receiver.snapshot()
        check(!viewer.cameraOn && mic.totals == sent && CameraSender.queue.sync { camera.totals.frames == 17 }
            && after.micNumbers == got.micNumbers && after.cameraNumbers == Array(0...16), "late capture buffers after off produced no media")
    }
}
