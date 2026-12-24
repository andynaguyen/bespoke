import AVFoundation
import CoreGraphics
import Foundation

/// Writes a capture as one MP4: the recording with the marks Bespoke sends on stdin blended on, and the
/// narration as its sound.
///
/// It checks for a change `fps` times a second and encodes a frame only when the picture or the marks
/// changed. The hardware encoder takes most of an export's time, and players hold a frame until the next.
///
/// It prints the video's size first, then reads one record per output frame: x, y, width and height
/// as little-endian UInt32s, then that rectangle's premultiplied RGBA. A width of 0 means no marks,
/// and one of `UInt32.max` the same marks as the previous frame. It prints how many frames are encoded
/// at each new percent.
enum VideoExport {
  static func run(movie: URL, narration: URL?, out: URL, offsetMs: Int, frames: Int, fps: Int) async throws {
    let source = try await SourceFrames(movie: movie, offsetMs: offsetMs)
    let width = source.width, height = source.height
    let writer = try AVAssetWriter(outputURL: out, fileType: .mp4)
    writer.shouldOptimizeForNetworkUse = true

    let video = AVAssetWriterInput(mediaType: .video, outputSettings: [
      AVVideoCodecKey: AVVideoCodecType.h264,
      AVVideoWidthKey: width,
      AVVideoHeightKey: height,
      AVVideoCompressionPropertiesKey: [
        AVVideoAverageBitRateKey: max(2_000_000, width * height * fps / 12),
        AVVideoExpectedSourceFrameRateKey: fps,
        AVVideoMaxKeyFrameIntervalDurationKey: 2,
        AVVideoProfileLevelKey: AVVideoProfileLevelH264HighAutoLevel,
      ],
    ])
    video.expectsMediaDataInRealTime = false
    let adaptor = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: video, sourcePixelBufferAttributes: [
      kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA,
      kCVPixelBufferWidthKey as String: width,
      kCVPixelBufferHeightKey as String: height,
      kCVPixelBufferIOSurfacePropertiesKey as String: [:] as [String: Any],
    ])
    writer.add(video)
    let sound = try await Sound(narration: narration, writer: writer)
    guard writer.startWriting() else { throw writer.error ?? HelperError("Could not start the video") }
    writer.startSession(atSourceTime: .zero)
    let soundWritten = sound?.start()

    emit(["width": width, "height": height])

    var marks = Marks(videoWidth: width, videoHeight: height)
    for index in 0..<frames {
      try autoreleasepool {
        let moved = try source.advance(toMs: index * 1000 / fps)
        let remarked = try marks.readNext()
        // The last frame is always written, so the video track is as long as the capture.
        guard moved || remarked || index == 0 || index == frames - 1 else { return }
        let shown = try marks.drawn(on: source.current, pool: adaptor.pixelBufferPool)
        try waitUntilReady(video, writer)
        guard adaptor.append(shown, withPresentationTime: CMTime(value: CMTimeValue(index), timescale: CMTimeScale(fps))) else {
          throw writer.error ?? HelperError("Could not write a frame")
        }
      }
      if (index + 1) * 100 / frames > index * 100 / frames { emit(["encoded": index + 1]) }
    }
    video.markAsFinished()
    try await soundWritten?.value
    writer.endSession(atSourceTime: CMTime(value: CMTimeValue(frames), timescale: CMTimeScale(fps)))
    await writer.finishWriting()
    guard writer.status == .completed else { throw writer.error ?? HelperError("Could not finish the video") }
  }
}

private func waitUntilReady(_ input: AVAssetWriterInput, _ writer: AVAssetWriter) throws {
  let deadline = Date(timeIntervalSinceNow: 30)
  while !input.isReadyForMoreMediaData {
    guard writer.status == .writing else { throw writer.error ?? HelperError("The encoder stopped") }
    guard Date() < deadline else { throw HelperError("The encoder stopped responding") }
    usleep(1000)
  }
}

/// The recording's frames in order. It holds one until the next is due, because ScreenCaptureKit
/// writes a frame only when the screen changes.
private final class SourceFrames {
  let width: Int
  let height: Int
  private(set) var current: CVPixelBuffer
  private var next: (ms: Int, buffer: CVPixelBuffer)?
  private let reader: AVAssetReader
  private let output: AVAssetReaderTrackOutput
  private let offsetMs: Int

  init(movie: URL, offsetMs: Int) async throws {
    let asset = AVURLAsset(url: movie)
    guard let track = try await asset.loadTracks(withMediaType: .video).first else {
      throw HelperError("The recording has no video")
    }
    reader = try AVAssetReader(asset: asset)
    output = AVAssetReaderTrackOutput(track: track, outputSettings: [
      kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA,
    ])
    output.alwaysCopiesSampleData = false
    reader.add(output)
    guard reader.startReading() else { throw reader.error ?? HelperError("Could not read the recording") }
    self.offsetMs = offsetMs
    guard let first = Self.read(output, offsetMs) else {
      throw reader.error ?? HelperError("The recording has no frames")
    }
    current = first.buffer
    width = CVPixelBufferGetWidth(first.buffer)
    height = CVPixelBufferGetHeight(first.buffer)
    next = Self.read(output, offsetMs)
  }

  func advance(toMs ms: Int) throws -> Bool {
    var moved = false
    while let due = next, due.ms <= ms {
      current = due.buffer
      moved = true
      next = Self.read(output, offsetMs)
    }
    if next == nil, reader.status == .failed {
      throw reader.error ?? HelperError("Could not read the recording")
    }
    return moved
  }

  private static func read(_ output: AVAssetReaderTrackOutput, _ offsetMs: Int) -> (ms: Int, buffer: CVPixelBuffer)? {
    while let sample = output.copyNextSampleBuffer() {
      let time = CMSampleBufferGetPresentationTimeStamp(sample).seconds
      if let buffer = CMSampleBufferGetImageBuffer(sample), time.isFinite {
        return (Int((time * 1000).rounded()) + offsetMs, buffer)
      }
    }
    return nil
  }
}

private struct Marks {
  let videoWidth: Int
  let videoHeight: Int
  private var patch: (image: CGImage, rect: CGRect)?
  private let space = CGColorSpace(name: CGColorSpace.sRGB)!

  init(videoWidth: Int, videoHeight: Int) {
    self.videoWidth = videoWidth
    self.videoHeight = videoHeight
  }

  mutating func readNext() throws -> Bool {
    let header = try Self.read(16).withUnsafeBytes { raw in
      (0..<4).map { UInt32(littleEndian: raw.loadUnaligned(fromByteOffset: $0 * 4, as: UInt32.self)) }
    }
    if header[2] == UInt32.max { return false }
    guard header[2] > 0 else {
      patch = nil
      return true
    }
    let x = Int(header[0]), y = Int(header[1]), width = Int(header[2]), height = Int(header[3])
    guard height > 0, x + width <= videoWidth, y + height <= videoHeight else {
      throw HelperError("Marks outside the video")
    }
    let pixels = try Self.read(width * height * 4)
    guard let provider = CGDataProvider(data: pixels as CFData),
          let image = CGImage(width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: width * 4,
                              space: space, bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue),
                              provider: provider, decode: nil, shouldInterpolate: false, intent: .defaultIntent)
    else { throw HelperError("Could not read the marks") }
    // Core Graphics counts rows from the bottom.
    patch = (image, CGRect(x: x, y: videoHeight - y - height, width: width, height: height))
    return true
  }

  /// `frame` when there are no marks, else a copy with them on it. The decoder still owns `frame`.
  func drawn(on frame: CVPixelBuffer, pool: CVPixelBufferPool?) throws -> CVPixelBuffer {
    guard let patch else { return frame }
    var made: CVPixelBuffer?
    guard let pool, CVPixelBufferPoolCreatePixelBuffer(nil, pool, &made) == kCVReturnSuccess, let copy = made else {
      throw HelperError("Out of memory for the video")
    }
    CVPixelBufferLockBaseAddress(frame, .readOnly)
    CVPixelBufferLockBaseAddress(copy, [])
    defer {
      CVPixelBufferUnlockBaseAddress(copy, [])
      CVPixelBufferUnlockBaseAddress(frame, .readOnly)
    }
    let fromRow = CVPixelBufferGetBytesPerRow(frame), toRow = CVPixelBufferGetBytesPerRow(copy)
    guard let from = CVPixelBufferGetBaseAddress(frame), let to = CVPixelBufferGetBaseAddress(copy),
          let context = CGContext(data: to, width: videoWidth, height: videoHeight, bitsPerComponent: 8, bytesPerRow: toRow, space: space,
                                  bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
    else { throw HelperError("Could not draw on the video") }
    for row in 0..<videoHeight {
      memcpy(to + row * toRow, from + row * fromRow, min(fromRow, toRow))
    }
    context.draw(patch.image, in: patch.rect)
    CVBufferPropagateAttachments(frame, copy)
    return copy
  }

  private static func read(_ count: Int) throws -> Data {
    var data = Data(count: count)
    let got = data.withUnsafeMutableBytes { fread($0.baseAddress, 1, count, stdin) }
    guard got == count else { throw HelperError("Bespoke stopped sending marks") }
    return data
  }
}

/// The narration as the video's AAC track. It writes on its own queue: the writer holds one track
/// back until the other catches up.
private final class Sound {
  private let reader: AVAssetReader
  private let output: AVAssetReaderTrackOutput
  private let input: AVAssetWriterInput

  init?(narration: URL?, writer: AVAssetWriter) async throws {
    guard let narration else { return nil }
    let asset = AVURLAsset(url: narration)
    guard let track = try await asset.loadTracks(withMediaType: .audio).first,
          try await asset.load(.duration).seconds > 0
    else { return nil }
    reader = try AVAssetReader(asset: asset)
    output = AVAssetReaderTrackOutput(track: track, outputSettings: [AVFormatIDKey: kAudioFormatLinearPCM])
    reader.add(output)
    input = AVAssetWriterInput(mediaType: .audio, outputSettings: [
      AVFormatIDKey: kAudioFormatMPEG4AAC,
      AVSampleRateKey: 48_000,
      AVNumberOfChannelsKey: 1,
      AVEncoderBitRateKey: 96_000,
    ])
    input.expectsMediaDataInRealTime = false
    writer.add(input)
    guard reader.startReading() else { throw reader.error ?? HelperError("Could not read the narration") }
  }

  func start() -> Task<Void, Error> {
    Task {
      try await withCheckedThrowingContinuation { (done: CheckedContinuation<Void, Error>) in
        var ended = false
        input.requestMediaDataWhenReady(on: DispatchQueue(label: "narration")) { [self] in
          while !ended, input.isReadyForMoreMediaData {
            if let sample = output.copyNextSampleBuffer(), input.append(sample) { continue }
            ended = true
            input.markAsFinished()
            if reader.status == .completed {
              done.resume()
            } else {
              done.resume(throwing: reader.error ?? HelperError("Could not write the narration"))
            }
          }
        }
      }
    }
  }
}
