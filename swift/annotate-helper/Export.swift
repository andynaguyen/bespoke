import AVFoundation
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

    let video = AVAssetWriterInput(
      mediaType: .video, outputSettings: MarkedVideo.settings(width: width, height: height, fps: fps, reorderFrames: true))
    video.expectsMediaDataInRealTime = false
    let adaptor = AVAssetWriterInputPixelBufferAdaptor(
      assetWriterInput: video, sourcePixelBufferAttributes: MarkedVideo.bufferAttributes(width: width, height: height))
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

/// Writes a capture's `marked.mp4`, which has the marks on it already, with the narration as its sound.
/// It copies the video's compressed frames, so only the sound is encoded.
enum VideoCopy {
  static func run(marked: URL, narration: URL?, out: URL, lengthMs: Int) async throws {
    let asset = AVURLAsset(url: marked)
    guard let track = try await asset.loadTracks(withMediaType: .video).first,
          let format = try await track.load(.formatDescriptions).first
    else { throw HelperError("The marked video has no picture") }
    let reader = try AVAssetReader(asset: asset)
    let output = AVAssetReaderTrackOutput(track: track, outputSettings: nil)
    output.alwaysCopiesSampleData = false
    reader.add(output)
    let writer = try AVAssetWriter(outputURL: out, fileType: .mp4)
    writer.shouldOptimizeForNetworkUse = true
    let video = AVAssetWriterInput(mediaType: .video, outputSettings: nil, sourceFormatHint: format)
    video.expectsMediaDataInRealTime = false
    writer.add(video)
    let sound = try await Sound(narration: narration, writer: writer)
    guard reader.startReading() else { throw reader.error ?? HelperError("Could not read the marked video") }
    guard writer.startWriting() else { throw writer.error ?? HelperError("Could not start the video") }
    writer.startSession(atSourceTime: .zero)
    let soundWritten = sound?.start()
    var frames = 0
    func copy(_ sample: CMSampleBuffer) throws {
      try waitUntilReady(video, writer)
      guard video.append(sample) else { throw writer.error ?? HelperError("Could not copy a frame") }
      frames += 1
    }
    let end = CMTime(value: CMTimeValue(lengthMs), timescale: 1000)
    var last: CMSampleBuffer?
    while let sample = output.copyNextSampleBuffer() {
      guard CMSampleBufferGetNumSamples(sample) > 0 else { continue }
      if let last { try copy(last) }
      last = sample
    }
    if let last { try copy(held(last, until: end)) }
    guard reader.status == .completed, frames > 0 else { throw reader.error ?? HelperError("The marked video is cut short") }
    video.markAsFinished()
    try await soundWritten?.value
    writer.endSession(atSourceTime: end)
    await writer.finishWriting()
    guard writer.status == .completed else { throw writer.error ?? HelperError("Could not finish the video") }
    emit(["frames": frames])
  }

  /// `sample`, lasting until `end`. The writer doesn't stretch a copied frame as it does an encoded one.
  private static func held(_ sample: CMSampleBuffer, until end: CMTime) throws -> CMSampleBuffer {
    var timing = CMSampleTimingInfo()
    guard CMSampleBufferGetNumSamples(sample) == 1,
          CMSampleBufferGetSampleTimingInfo(sample, at: 0, timingInfoOut: &timing) == noErr
    else { throw HelperError("Could not read the last frame's time") }
    guard end > timing.presentationTimeStamp else { return sample }
    timing.duration = end - timing.presentationTimeStamp
    var longer: CMSampleBuffer?
    guard CMSampleBufferCreateCopyWithNewTiming(
      allocator: nil, sampleBuffer: sample, sampleTimingEntryCount: 1, sampleTimingArray: &timing, sampleBufferOut: &longer) == noErr,
      let longer
    else { throw HelperError("Could not hold the last frame") }
    return longer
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
  private var patch: MarkedVideo.Patch?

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
    guard let read = MarkedVideo.Patch(pixels: pixels, x: x, y: y, width: width, height: height) else {
      throw HelperError("Could not read the marks")
    }
    patch = read
    return true
  }

  /// `frame` when there are no marks, else a copy with them on it.
  func drawn(on frame: CVPixelBuffer, pool: CVPixelBufferPool?) throws -> CVPixelBuffer {
    guard let patch else { return frame }
    guard let marked = MarkedVideo.draw(patch, on: frame, pool: pool) else { throw HelperError("Could not draw on the video") }
    return marked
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
