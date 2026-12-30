use std::path::{Path, PathBuf};

fn main() {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    build_apple_intelligence_bridge();

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        build_annotate_helper();
        build_live_video();
        link_swift_runtime();
    }

    embed_locales();
    embed_release_notes();
    embed_assets();
}

/// Builds Annotate's Swift helper (`swift/annotate-helper/`), which transcribes with Apple
/// Speech, reads frames from the recording and shows the permission panel, into
/// `target/<profile>/scrawl-helper`. `scripts/bundle-app.sh` copies it into the app. The file
/// keeps its name and bundle id so the macOS permissions it was granted carry over.
fn build_annotate_helper() {
    use std::process::Command;

    let helper_dir = manifest_dir().join("swift/annotate-helper");
    println!("cargo:rerun-if-changed={}", helper_dir.display());
    let mut sources: Vec<PathBuf> = std::fs::read_dir(&helper_dir)
        .expect("swift/annotate-helper is missing")
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "swift"))
        .collect();
    sources.sort();
    let plist = helper_dir.join("Info.plist");
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    // OUT_DIR is `<profile>/build/bespoke-<hash>/out` through Cargo 1.99 and
    // `<profile>/build/bespoke/<hash>/out` from 1.100, so find `build` by name.
    let profile_dir = out_dir
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == "build"))
        .and_then(Path::parent)
        .expect("Unexpected OUT_DIR layout");
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => "x86_64",
        _ => "arm64",
    };
    let built = out_dir.join("scrawl-helper");
    let status = Command::new("xcrun")
        .args(["swiftc", "-O", "-swift-version", "5", "-target"])
        .arg(format!("{arch}-apple-macos26.0"))
        .args(&sources)
        .arg("-o")
        .arg(&built)
        .args([
            "-Xlinker",
            "-sectcreate",
            "-Xlinker",
            "__TEXT",
            "-Xlinker",
            "__info_plist",
            "-Xlinker",
        ])
        .arg(&plist)
        .status()
        .expect("xcrun swiftc is required to build Annotate's helper");
    assert!(
        status.success(),
        "Annotate's helper failed to compile (needs the macOS 26 SDK)"
    );
    let dest = profile_dir.join("scrawl-helper");
    let _ = std::fs::remove_file(&dest);
    std::fs::copy(&built, dest).expect("Could not place Annotate's helper");
}

/// Builds `swift/live_video.swift`, which encodes a capture's video while it records, into the app
/// itself. It shares `MarkedVideo.swift` with the helper.
fn build_live_video() {
    use std::process::Command;

    let sources = [
        manifest_dir().join("swift/live_video.swift"),
        manifest_dir().join("swift/annotate-helper/MarkedVideo.swift"),
    ];
    for source in &sources {
        println!("cargo:rerun-if-changed={}", source.display());
    }
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => "x86_64",
        _ => "arm64",
    };
    let status = Command::new("xcrun")
        .args(["swiftc", "-O", "-swift-version", "5", "-parse-as-library"])
        .args(["-emit-library", "-static", "-module-name", "LiveVideo"])
        .arg("-target")
        .arg(format!("{arch}-apple-macosx11.0"))
        .args(&sources)
        .arg("-o")
        .arg(out_dir.join("liblive_video.a"))
        .status()
        .expect("xcrun swiftc is required to build Annotate's live video");
    assert!(status.success(), "Annotate's live video failed to compile");
    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=live_video");
    println!("cargo:rustc-link-lib=framework=AVFoundation");
}

/// screencapturekit's Swift bridge needs the Swift runtime, which macOS ships in
/// `/usr/lib/swift`.
fn link_swift_runtime() {
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
}

fn embed_assets() {
    let assets_dir = manifest_dir().join("assets");
    println!("cargo:rerun-if-changed={}", assets_dir.display());

    let mut out = String::from("pub static ASSETS: &[(&str, &[u8])] = &[\n");
    out.push_str(&embedded_files(&assets_dir, ""));
    out.push_str("];\n");
    write_out("assets.rs", &out);
}

fn embed_locales() {
    let locales_dir = manifest_dir().join("locales");
    println!("cargo:rerun-if-changed={}", locales_dir.display());

    let mut entries: Vec<(String, PathBuf)> = std::fs::read_dir(&locales_dir)
        .expect("read locales dir")
        .flatten()
        .filter(|entry| entry.path().join("translation.json").is_file())
        .map(|entry| {
            let code = entry.file_name().to_string_lossy().to_string();
            (code, entry.path().join("translation.json"))
        })
        .collect();
    entries.sort();

    let mut out = String::from("pub static LOCALES: &[(&str, &str)] = &[\n");
    for (code, path) in &entries {
        out.push_str(&format!(
            "    ({:?}, include_str!({:?})),\n",
            code,
            path.canonicalize().expect("canonical locale path")
        ));
    }
    out.push_str("];\n");
    write_out("locales.rs", &out);
}

fn embed_release_notes() {
    let notes_dir = manifest_dir().join("release-notes");
    let images_dir = notes_dir.join("images");
    // This covers `images/` too. A line for it would rebuild every time while it doesn't exist.
    println!("cargo:rerun-if-changed={}", notes_dir.display());

    let mut notes: Vec<(String, PathBuf)> = std::fs::read_dir(&notes_dir)
        .map(|dir| {
            dir.flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
                .filter_map(|path| {
                    let version = path.file_stem()?.to_string_lossy().to_string();
                    version
                        .split('.')
                        .all(|part| part.parse::<u32>().is_ok())
                        .then_some((version, path))
                })
                .collect()
        })
        .unwrap_or_default();
    notes.sort();

    let mut out = String::from("pub static RELEASE_NOTES: &[(&str, &str)] = &[\n");
    for (version, path) in &notes {
        out.push_str(&format!(
            "    ({:?}, include_str!({:?})),\n",
            version,
            path.canonicalize().expect("canonical note path")
        ));
    }
    out.push_str("];\n\npub static RELEASE_NOTE_IMAGES: &[(&str, &[u8])] = &[\n");
    out.push_str(&embedded_files(&images_dir, "/release-notes/images/"));
    out.push_str("];\n");
    write_out("release_notes.rs", &out);
}

/// A `(name, include_bytes!(path))` line for each file under `root`, named `prefix` plus its path
/// in `root`.
fn embedded_files(root: &Path, prefix: &str) -> String {
    let mut files = Vec::new();
    collect_files(root, &mut files);
    files.sort();
    files
        .iter()
        .map(|path| {
            let rel = path.strip_prefix(root).expect("file under its root");
            format!(
                "    ({:?}, include_bytes!({:?})),\n",
                format!("{prefix}{}", rel.display()),
                path.canonicalize().expect("canonical file path")
            )
        })
        .collect()
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn manifest_dir() -> PathBuf {
    PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"))
}

fn write_out(name: &str, contents: &str) {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    std::fs::write(out_dir.join(name), contents).expect("write generated file");
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn build_apple_intelligence_bridge() {
    use std::env;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const REAL_SWIFT_FILE: &str = "swift/apple_intelligence.swift";
    const STUB_SWIFT_FILE: &str = "swift/apple_intelligence_stub.swift";
    const BRIDGE_HEADER: &str = "swift/apple_intelligence_bridge.h";

    println!("cargo:rerun-if-changed={REAL_SWIFT_FILE}");
    println!("cargo:rerun-if-changed={STUB_SWIFT_FILE}");
    println!("cargo:rerun-if-changed={BRIDGE_HEADER}");
    println!("cargo:rerun-if-env-changed=BESPOKE_FORCE_AI_STUB");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let object_path = out_dir.join("apple_intelligence.o");
    let static_lib_path = out_dir.join("libapple_intelligence.a");

    let sdk_path = xcrun(&["--sdk", "macosx", "--show-sdk-path"]);
    let force_stub = env::var("BESPOKE_FORCE_AI_STUB").as_deref() == Ok("1");

    let command_line_tools_only = is_command_line_tools_only();
    if command_line_tools_only && !force_stub {
        println!(
            "cargo:warning=Command Line Tools-only toolchain detected; Apple Intelligence \
             (FoundationModels) needs full Xcode. Falling back to stubs. Install Xcode and run \
             `sudo xcode-select -s /Applications/Xcode.app`, or set BESPOKE_FORCE_AI_STUB=1 to \
             silence this message."
        );
    }

    let has_foundation_models = !force_stub && !command_line_tools_only;

    let source_file = if has_foundation_models {
        println!("cargo:warning=Building with Apple Intelligence support.");
        REAL_SWIFT_FILE
    } else {
        println!("cargo:warning=Building Apple Intelligence with stubs.");
        STUB_SWIFT_FILE
    };

    let swiftc_path = xcrun(&["--find", "swiftc"]);

    let toolchain_swift_lib = Path::new(&swiftc_path)
        .parent()
        .and_then(|p| p.parent())
        .map(|root| root.join("lib/swift/macosx"))
        .expect("Unable to determine Swift toolchain lib directory");
    let sdk_swift_lib = Path::new(&sdk_path).join("usr/lib/swift");

    let status = Command::new(&swiftc_path)
        .args([
            // Without it swiftc emits a `_main` for a single file, which can win the link against
            // Rust's `main`.
            "-parse-as-library",
            "-target",
            "arm64-apple-macosx11.0",
            "-sdk",
            &sdk_path,
            "-O",
            "-import-objc-header",
            BRIDGE_HEADER,
            "-c",
            source_file,
            "-o",
            object_path
                .to_str()
                .expect("Failed to convert object path to string"),
        ])
        .status()
        .expect("Failed to invoke swiftc for Apple Intelligence bridge");

    if !status.success() {
        panic!("swiftc failed to compile {source_file}");
    }

    let status = Command::new("libtool")
        .args([
            "-static",
            "-o",
            static_lib_path
                .to_str()
                .expect("Failed to convert static lib path to string"),
            object_path
                .to_str()
                .expect("Failed to convert object path to string"),
        ])
        .status()
        .expect("Failed to create static library for Apple Intelligence bridge");

    if !status.success() {
        panic!("libtool failed for Apple Intelligence bridge");
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=apple_intelligence");
    println!(
        "cargo:rustc-link-search=native={}",
        toolchain_swift_lib.display()
    );
    println!("cargo:rustc-link-search=native={}", sdk_swift_lib.display());
    println!("cargo:rustc-link-lib=framework=Foundation");

    if has_foundation_models {
        println!("cargo:rustc-link-arg=-weak_framework");
        println!("cargo:rustc-link-arg=FoundationModels");
    }
}

/// Runs `xcrun` and returns the path it prints.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn xcrun(args: &[&str]) -> String {
    let output = std::process::Command::new("xcrun")
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("Failed to run xcrun {args:?}: {e}"));
    String::from_utf8(output.stdout)
        .expect("xcrun printed a path that is not UTF-8")
        .trim()
        .to_string()
}

/// Whether the active developer directory is the standalone Command Line Tools. Their SDK has
/// FoundationModels, but their `swiftc` lacks the FoundationModelsMacros plugin that
/// `apple_intelligence.swift` needs. Returns false on an error.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn is_command_line_tools_only() -> bool {
    use std::process::Command;

    Command::new("xcode-select")
        .arg("-p")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|path| path.trim().ends_with("CommandLineTools"))
        .unwrap_or(false)
}
