import AVFoundation
import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

func emit(_ object: Any) {
  guard let data = try? JSONSerialization.data(withJSONObject: object, options: [.sortedKeys, .withoutEscapingSlashes]) else { return }
  FileHandle.standardOutput.write(data + Data("\n".utf8))
}

func fail(_ message: String) -> Never {
  FileHandle.standardError.write(Data("scrawl-helper: \(message)\n".utf8))
  exit(1)
}

struct HelperError: LocalizedError {
  let errorDescription: String?
  init(_ message: String) { errorDescription = message }
}

func option(_ name: String, in arguments: [String]) -> String? {
  guard let index = arguments.firstIndex(of: name), index + 1 < arguments.count else { return nil }
  return arguments[index + 1]
}

func runAsync(_ body: @escaping () async throws -> Void) -> Never {
  Task {
    do {
      try await body()
      exit(0)
    } catch {
      fail(error.localizedDescription)
    }
  }
  dispatchMain()
}

enum Permissions {
  static func statuses() -> [String: String] {
    func av(_ type: AVMediaType) -> String {
      switch AVCaptureDevice.authorizationStatus(for: type) {
      case .authorized: return "granted"
      case .denied, .restricted: return "denied"
      default: return "not-determined"
      }
    }
    return [
      "screen-recording": CGPreflightScreenCaptureAccess() ? "granted" : "not-determined",
      "microphone": av(.audio),
      "accessibility": AXIsProcessTrusted() ? "granted" : "not-determined",
    ]
  }
}

let arguments = Array(CommandLine.arguments.dropFirst())
switch arguments.first {
case "transcribe":
  guard arguments.count >= 2 else { fail("transcribe needs a file [--contextual-strings JSON]") }
  let contextualStrings = option("--contextual-strings", in: arguments)
    .flatMap { try? JSONDecoder().decode([String].self, from: Data($0.utf8)) } ?? []
  runAsync { emit(try await Transcriber.transcribe(URL(filePath: arguments[1]), contextualStrings: contextualStrings)) }
case "speech-model":
  let install = arguments.contains("--install")
  runAsync { await SpeechModel.run(install: install) }
case "frames":
  guard arguments.count >= 2, let dir = option("--out-dir", in: arguments) else {
    fail("frames needs MOVIE --out-dir DIR --at MS,MS…")
  }
  let at = option("--at", in: arguments)?.split(separator: ",").compactMap { Int($0) } ?? []
  runAsync {
    emit(try await Media.frames(movie: URL(filePath: arguments[1]), outDir: URL(filePath: dir), atMs: at))
  }
case "export-video":
  guard arguments.count >= 2, let out = option("--out", in: arguments),
        let frames = option("--frames", in: arguments).flatMap(Int.init), frames > 0,
        let fps = option("--fps", in: arguments).flatMap(Int.init), fps > 0
  else { fail("export-video needs MOVIE --out FILE --frames N --fps N [--narration WAV] [--offset-ms MS]") }
  let narration = option("--narration", in: arguments).map { URL(filePath: $0) }
  let offsetMs = option("--offset-ms", in: arguments).flatMap(Int.init) ?? 0
  runAsync {
    try await VideoExport.run(
      movie: URL(filePath: arguments[1]), narration: narration, out: URL(filePath: out), offsetMs: offsetMs, frames: frames, fps: fps)
  }
case "copy-video":
  guard arguments.count >= 2, let out = option("--out", in: arguments),
        let lengthMs = option("--length-ms", in: arguments).flatMap(Int.init), lengthMs > 0
  else { fail("copy-video needs MARKED_MOVIE --out FILE --length-ms MS [--narration WAV]") }
  let narration = option("--narration", in: arguments).map { URL(filePath: $0) }
  runAsync {
    try await VideoCopy.run(marked: URL(filePath: arguments[1]), narration: narration, out: URL(filePath: out), lengthMs: lengthMs)
  }
case "permission-panel":
  PermissionPanel.run(arguments: arguments)
case "permissions":
  emit(Permissions.statuses())
default:
  fail("usage: scrawl-helper transcribe|speech-model|frames|export-video|copy-video|permissions|permission-panel …")
}
