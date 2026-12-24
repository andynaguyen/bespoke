import AVFoundation

/// Encodes a capture's video with its marks while it records, for `src/annotate/live_video.rs`. One
/// thread calls it.
private final class LiveVideo {
  private let writer: AVAssetWriter
  private let input: AVAssetWriterInput
  private let adaptor: AVAssetWriterInputPixelBufferAdaptor
  private let width: Int, height: Int
  private let fps: Int32
  private var last: (buffer: CVPixelBuffer, index: Int64)?

  init?(out: URL, width: Int, height: Int, fps: Int32) {
    guard let writer = try? AVAssetWriter(outputURL: out, fileType: .mp4) else { return nil }
    self.writer = writer
    self.width = width
    self.height = height
    self.fps = fps
    // Reordering would make the encoder hold more of the screen capture's few buffers.
    input = AVAssetWriterInput(
      mediaType: .video,
      outputSettings: MarkedVideo.settings(width: width, height: height, fps: Int(fps), reorderFrames: false))
    input.expectsMediaDataInRealTime = true
    adaptor = AVAssetWriterInputPixelBufferAdaptor(
      assetWriterInput: input,
      sourcePixelBufferAttributes: MarkedVideo.bufferAttributes(width: width, height: height))
    guard writer.canAdd(input) else { return nil }
    writer.add(input)
    guard writer.startWriting() else { return nil }
    writer.startSession(atSourceTime: .zero)
  }

  private func time(_ index: Int64) -> CMTime { CMTime(value: index, timescale: fps) }

  /// Whether the frame was written, or nil when the video can't go on. False means the encoder is busy.
  func append(_ frame: CVPixelBuffer, at index: Int64, patch: MarkedVideo.Patch?) -> Bool? {
    guard writer.status == .writing, CVPixelBufferGetWidth(frame) == width, CVPixelBufferGetHeight(frame) == height,
          CVPixelBufferGetPixelFormatType(frame) == kCVPixelFormatType_32BGRA
    else { return nil }
    guard input.isReadyForMoreMediaData else { return false }
    var shown = frame
    if let patch {
      guard let marked = MarkedVideo.draw(patch, on: frame, pool: adaptor.pixelBufferPool) else { return nil }
      shown = marked
    }
    guard adaptor.append(shown, withPresentationTime: time(index)) else { return nil }
    last = (shown, index)
    return true
  }

  func finish(at end: Int64) -> Bool {
    // The last frame is written again at the end, so the track is as long as the capture.
    if let last, end > last.index {
      let deadline = Date(timeIntervalSinceNow: 5)
      while !input.isReadyForMoreMediaData, writer.status == .writing, Date() < deadline { usleep(1000) }
      if input.isReadyForMoreMediaData { adaptor.append(last.buffer, withPresentationTime: time(end)) }
    }
    last = nil
    input.markAsFinished()
    writer.endSession(atSourceTime: time(end + 1))
    let done = DispatchSemaphore(value: 0)
    writer.finishWriting { done.signal() }
    done.wait()
    return writer.status == .completed
  }

  /// Deletes what was written.
  func cancel() { writer.cancelWriting() }
}

@_cdecl("bespoke_live_video_start")
public func liveVideoStart(_ out: UnsafePointer<CChar>, _ width: Int, _ height: Int, _ fps: Int32) -> UnsafeMutableRawPointer? {
  let url = URL(fileURLWithPath: String(cString: out))
  return LiveVideo(out: url, width: width, height: height, fps: fps).map { Unmanaged.passRetained($0).toOpaque() }
}

/// 1 when written, 0 when the encoder is busy, -1 when the video can't go on. `rgba` is null when no mark
/// shows.
@_cdecl("bespoke_live_video_append")
public func liveVideoAppend(
  _ video: UnsafeRawPointer, _ frame: UnsafeRawPointer, _ index: Int64, _ rgba: UnsafePointer<UInt8>?,
  _ x: Int, _ y: Int, _ width: Int, _ height: Int
) -> Int32 {
  autoreleasepool {
    var patch: MarkedVideo.Patch?
    if let rgba {
      patch = MarkedVideo.Patch(pixels: Data(bytes: rgba, count: width * height * 4), x: x, y: y, width: width, height: height)
      guard patch != nil else { return -1 }
    }
    let frame = Unmanaged<CVPixelBuffer>.fromOpaque(frame).takeUnretainedValue()
    let written = Unmanaged<LiveVideo>.fromOpaque(video).takeUnretainedValue().append(frame, at: index, patch: patch)
    return written.map { $0 ? 1 : 0 } ?? -1
  }
}

/// Finishes the video at frame `end` and frees it. Returns whether the file is whole.
@_cdecl("bespoke_live_video_finish")
public func liveVideoFinish(_ video: UnsafeRawPointer, _ end: Int64) -> Bool {
  autoreleasepool { Unmanaged<LiveVideo>.fromOpaque(video).takeRetainedValue().finish(at: end) }
}

/// Deletes the video and frees it.
@_cdecl("bespoke_live_video_cancel")
public func liveVideoCancel(_ video: UnsafeRawPointer) {
  autoreleasepool { Unmanaged<LiveVideo>.fromOpaque(video).takeRetainedValue().cancel() }
}
