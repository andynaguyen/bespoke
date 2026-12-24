import AVFoundation
import CoreGraphics

/// What a video with marks on it is made of. The helper's export and the app's live video
/// (`swift/live_video.swift`) both compile this file, so their videos look the same.
enum MarkedVideo {
  static func settings(width: Int, height: Int, fps: Int, reorderFrames: Bool) -> [String: Any] {
    [
      AVVideoCodecKey: AVVideoCodecType.h264,
      AVVideoWidthKey: width,
      AVVideoHeightKey: height,
      AVVideoCompressionPropertiesKey: [
        AVVideoAverageBitRateKey: max(2_000_000, width * height * fps / 12),
        AVVideoExpectedSourceFrameRateKey: fps,
        AVVideoMaxKeyFrameIntervalDurationKey: 2,
        AVVideoAllowFrameReorderingKey: reorderFrames,
        AVVideoProfileLevelKey: AVVideoProfileLevelH264HighAutoLevel,
      ] as [String: Any],
    ]
  }

  static func bufferAttributes(width: Int, height: Int) -> [String: Any] {
    [
      kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA,
      kCVPixelBufferWidthKey as String: width,
      kCVPixelBufferHeightKey as String: height,
      kCVPixelBufferIOSurfacePropertiesKey as String: [:] as [String: Any],
    ]
  }

  private static let space = CGColorSpace(name: CGColorSpace.sRGB)!

  /// A rectangle of marks, as premultiplied RGBA.
  struct Patch {
    fileprivate let image: CGImage
    fileprivate let x: Int, y: Int

    init?(pixels: Data, x: Int, y: Int, width: Int, height: Int) {
      guard let provider = CGDataProvider(data: pixels as CFData),
            let image = CGImage(width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: width * 4,
                                space: MarkedVideo.space, bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue),
                                provider: provider, decode: nil, shouldInterpolate: false, intent: .defaultIntent)
      else { return nil }
      self.image = image
      self.x = x
      self.y = y
    }
  }

  /// A copy of `frame`, which is BGRA and may belong to a decoder or the screen capture, with `patch`
  /// on it.
  static func draw(_ patch: Patch, on frame: CVPixelBuffer, pool: CVPixelBufferPool?) -> CVPixelBuffer? {
    let width = CVPixelBufferGetWidth(frame), height = CVPixelBufferGetHeight(frame)
    var made: CVPixelBuffer?
    guard let pool, CVPixelBufferPoolCreatePixelBuffer(nil, pool, &made) == kCVReturnSuccess, let copy = made else { return nil }
    CVPixelBufferLockBaseAddress(frame, .readOnly)
    CVPixelBufferLockBaseAddress(copy, [])
    defer {
      CVPixelBufferUnlockBaseAddress(copy, [])
      CVPixelBufferUnlockBaseAddress(frame, .readOnly)
    }
    let fromRow = CVPixelBufferGetBytesPerRow(frame), toRow = CVPixelBufferGetBytesPerRow(copy)
    guard let from = CVPixelBufferGetBaseAddress(frame), let to = CVPixelBufferGetBaseAddress(copy),
          let context = CGContext(data: to, width: width, height: height, bitsPerComponent: 8, bytesPerRow: toRow, space: space,
                                  bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
    else { return nil }
    for row in 0..<height {
      memcpy(to + row * toRow, from + row * fromRow, min(fromRow, toRow))
    }
    // Core Graphics counts rows from the bottom.
    context.draw(patch.image, in: CGRect(x: patch.x, y: height - patch.y - patch.image.height,
                                         width: patch.image.width, height: patch.image.height))
    CVBufferPropagateAttachments(frame, copy)
    return copy
  }
}
