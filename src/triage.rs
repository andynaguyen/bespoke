use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::app_handle::AppHandle;

/// `.github/triage/PLAYBOOK.md`, built in so an old release still ships a playbook. The playbook
/// tells the agent to prefer the copy on `main` when the two differ.
pub const PLAYBOOK: &str = include_str!("../.github/triage/PLAYBOOK.md");

const REPO: &str = "https://github.com/andynaguyen/bespoke";
const PROMPT_FILE: &str = "PROMPT.md";
const CONTEXT_FILE: &str = "context.md";
const SETTINGS_FILE: &str = "settings.json";
const REDACTED: &str = "[REDACTED]";

/// Where a triage session goes once its folder is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handoff {
    /// Claude Code in the Claude desktop app (`claude://code/new`).
    Claude,
    /// Claude Code in a terminal window (`claude-cli://open`).
    ClaudeCode,
    /// The Codex app (`codex://threads/new`).
    Codex,
    /// The launch prompt on the clipboard, for any agent.
    Copy,
}

impl Handoff {
    pub const ALL: [Handoff; 4] = [
        Handoff::Claude,
        Handoff::ClaudeCode,
        Handoff::Codex,
        Handoff::Copy,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Handoff::Claude => "claude",
            Handoff::ClaudeCode => "claude-code",
            Handoff::Codex => "codex",
            Handoff::Copy => "copy",
        }
    }

    fn scheme(self) -> Option<&'static str> {
        match self {
            Handoff::Claude => Some("claude"),
            Handoff::ClaudeCode => Some("claude-cli"),
            Handoff::Codex => Some("codex"),
            Handoff::Copy => None,
        }
    }

    /// Whether an app on this Mac opens this handoff's links. Claude Code registers
    /// `claude-cli://` the first time someone sends a prompt in an interactive `claude`.
    pub fn available(self) -> bool {
        self.scheme().is_none_or(has_url_handler)
    }

    /// The deep link that opens the agent in `dir` with `prompt` in its composer. Every agent
    /// waits for the user to press send.
    pub fn url(self, prompt: &str, dir: &Path) -> Option<String> {
        let prompt = encode(prompt);
        let dir = encode(&dir.to_string_lossy());
        match self {
            Handoff::Claude => Some(format!("claude://code/new?q={prompt}&folder={dir}")),
            Handoff::ClaudeCode => Some(format!("claude-cli://open?cwd={dir}&q={prompt}")),
            Handoff::Codex => Some(format!("codex://threads/new?prompt={prompt}&path={dir}")),
            Handoff::Copy => None,
        }
    }
}

fn has_url_handler(scheme: &str) -> bool {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};

    let Some(url) = NSURL::URLWithString(&NSString::from_str(&format!("{scheme}://"))) else {
        return false;
    };
    NSWorkspace::sharedWorkspace()
        .URLForApplicationToOpenURL(&url)
        .is_some()
}

/// What wrote the session. Only the running app can read its own permissions and settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    App,
    Cli,
}

pub struct Session {
    pub dir: PathBuf,
    pub prompt: PathBuf,
    pub context: PathBuf,
}

/// The text a handoff puts in the agent's composer. The playbook has the agent ask what went wrong
/// unless the user adds it to this message. With `capture`, the Annotate capture the user recorded
/// of the problem, the agent reads that first.
pub fn launch_prompt(prompt_file: &Path, capture: Option<&Path>) -> String {
    let mut prompt = format!(
        "Read the file \"{}\" and follow it: it is your Bespoke triage playbook.",
        prompt_file.display()
    );
    if let Some(capture) = capture {
        let _ = write!(
            prompt,
            " I recorded the problem in the Annotate capture \"{}\".",
            capture.display()
        );
    }
    prompt
}

/// Writes a session folder from the running app, then hands it off with `capture`, the Annotate
/// capture of the problem, if there is one. Shows a toast with the outcome.
pub fn start(handoff: Handoff, capture: Option<PathBuf>, cx: &mut gpui::App) {
    let app = AppHandle::global().clone();
    cx.spawn(async move |cx| {
        let written = crate::runtime::spawn_blocking(move || write_session(&app, Origin::App))
            .await
            .map_err(|e| e.to_string())
            .and_then(|written| written);
        let _ = cx.update(|cx| {
            match written.and_then(|session| hand_off(handoff, &session, capture.as_deref())) {
                Ok(()) => {
                    let key = if handoff == Handoff::Copy {
                        "triage.copied"
                    } else {
                        "triage.opened"
                    };
                    crate::ui::toast::info(crate::i18n::t(key), cx);
                }
                Err(e) => {
                    log::error!("Triage failed: {e}");
                    crate::ui::toast::error_with(crate::i18n::t("triage.failed"), e, cx);
                }
            }
        });
    })
    .detach();
}

fn hand_off(handoff: Handoff, session: &Session, capture: Option<&Path>) -> Result<(), String> {
    let prompt = launch_prompt(&session.prompt, capture);
    match handoff.url(&prompt, &session.dir) {
        Some(url) => open::that_detached(&url).map_err(|e| format!("Failed to open {url}: {e}")),
        None => AppHandle::global().clipboard().write_text(prompt),
    }
}

/// `bespoke --triage`: writes a session without the running app and prints how to start it.
/// It still works when the app won't launch.
pub fn run_cli(app: &AppHandle) -> i32 {
    let session = match write_session(app, Origin::Cli) {
        Ok(session) => session,
        Err(e) => {
            eprintln!("error: could not write the triage session: {e}");
            return 1;
        }
    };
    let prompt = launch_prompt(&session.prompt, None);
    let mut out = format!(
        "Wrote the triage playbook and this Mac's facts to:\n  {}\n  {}\n\n\
         Paste this into a coding agent on this Mac:\n  {prompt}\n",
        session.prompt.display(),
        session.context.display(),
    );
    let links: Vec<_> = [Handoff::Claude, Handoff::ClaudeCode, Handoff::Codex]
        .into_iter()
        .filter(|handoff| handoff.available())
        .filter_map(|handoff| Some((handoff, handoff.url(&prompt, &session.dir)?)))
        .collect();
    if !links.is_empty() {
        out.push_str("\nOr open one of these links with `open \"<link>\"`:\n");
        for (handoff, url) in links {
            let _ = writeln!(out, "  {}: {url}", handoff.id());
        }
    }
    print!("{out}");
    0
}

pub fn write_session(app: &AppHandle, origin: Origin) -> Result<Session, String> {
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let now = chrono::Local::now();
    let dir = data_dir
        .join("triage")
        .join(now.format("%Y-%m-%dT%H-%M-%S").to_string());
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;

    let settings_copy = write_settings_copy(&data_dir, &dir)
        .inspect_err(|e| log::warn!("Triage wrote no settings copy: {e}"))
        .ok();
    let facts = Facts::collect(
        app,
        origin,
        &data_dir,
        &dir,
        settings_copy.as_deref(),
        now.to_rfc3339(),
    );
    let context = dir.join(CONTEXT_FILE);
    std::fs::write(&context, build_context(&facts))
        .map_err(|e| format!("Failed to write {}: {e}", context.display()))?;
    let prompt = dir.join(PROMPT_FILE);
    std::fs::write(&prompt, build_prompt(&context, origin))
        .map_err(|e| format!("Failed to write {}: {e}", prompt.display()))?;
    log::info!("Wrote a triage session to {}", dir.display());
    Ok(Session {
        dir,
        prompt,
        context,
    })
}

fn write_settings_copy(data_dir: &Path, session_dir: &Path) -> Result<PathBuf, String> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt;

    let source = data_dir.join(crate::settings::SETTINGS_STORE_PATH);
    let bytes =
        std::fs::read(&source).map_err(|e| format!("Failed to read {}: {e}", source.display()))?;
    let store: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| {
        format!(
            "{} is not valid JSON: {e}",
            crate::settings::SETTINGS_STORE_PATH
        )
    })?;
    let redacted = serde_json::to_vec_pretty(&redact_settings(store))
        .map_err(|e| format!("Failed to serialize the settings copy: {e}"))?;

    let copy = session_dir.join(SETTINGS_FILE);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&copy)
        .map_err(|e| format!("Failed to create {}: {e}", copy.display()))?;
    file.write_all(&redacted)
        .map_err(|e| format!("Failed to write {}: {e}", copy.display()))?;
    Ok(copy)
}

fn redact_settings(mut store: serde_json::Value) -> serde_json::Value {
    fn redact_keys(keys: Option<&mut serde_json::Value>) {
        let Some(serde_json::Value::Object(keys)) = keys else {
            return;
        };
        for value in keys.values_mut() {
            if value.as_str().is_some_and(|key| !key.is_empty()) {
                *value = serde_json::Value::String(REDACTED.to_string());
            }
        }
    }

    redact_keys(
        store
            .get_mut("settings")
            .and_then(|settings| settings.get_mut("post_process_api_keys")),
    );
    redact_keys(store.get_mut("post_process_api_keys"));
    store
}

fn build_prompt(context: &Path, origin: Origin) -> String {
    let from = match origin {
        Origin::App => "from Bespoke's Triage an Issue",
        Origin::Cli => "with `bespoke --triage`",
    };
    format!(
        "A Bespoke user is having a problem and started this session {from}.\n\n\
         Machine facts (version, build, permissions, settings, paths) are in the triage \
         context file:\n\n    {}\n\n\
         Follow the playbook below. The message that sent you here may already describe what \
         went wrong. If it does not, start by asking.\n\n---\n\n{PLAYBOOK}",
        context.display()
    )
}

/// Everything `context.md` reports. `app` is `None` when the command line wrote the session.
struct Facts {
    generated_at: String,
    origin: Origin,
    pid: u32,
    version: &'static str,
    build: &'static str,
    executable: Option<PathBuf>,
    os: String,
    chip: Option<String>,
    app: Option<AppFacts>,
    paths: Vec<(&'static str, PathBuf)>,
}

/// Facts only the running app can read about itself.
struct AppFacts {
    permissions: Vec<String>,
    settings: Vec<String>,
}

impl Facts {
    fn collect(
        app: &AppHandle,
        origin: Origin,
        data_dir: &Path,
        session_dir: &Path,
        settings_copy: Option<&Path>,
        generated_at: String,
    ) -> Self {
        let executable = std::env::current_exe().ok();
        Self {
            generated_at,
            origin,
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION"),
            build: build_kind(executable.as_deref()),
            executable,
            os: os_version(),
            chip: chip(),
            app: (origin == Origin::App).then(|| AppFacts {
                permissions: permissions(),
                settings: settings(app),
            }),
            paths: paths(app, data_dir, session_dir, settings_copy),
        }
    }
}

fn build_kind(executable: Option<&Path>) -> &'static str {
    if cfg!(debug_assertions) {
        return "debug build (`cargo run` from a checkout)";
    }
    let sparkle = executable
        .and_then(Path::parent)
        .map(|macos| macos.join("../Frameworks/Sparkle.framework"))
        .is_some_and(|framework| framework.exists());
    if sparkle {
        "Sparkle release (from a GitHub release, updates itself)"
    } else {
        "local build (`scripts/install-local.sh`, no self-update)"
    }
}

fn os_version() -> String {
    let version = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersionString();
    format!("macOS {version}")
}

fn chip() -> Option<String> {
    let output = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "machdep.cpu.brand_string"])
        .output()
        .ok()?;
    let chip = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!chip.is_empty()).then_some(chip)
}

/// How long one permission check may take. Some checks ask macOS's privacy service, which
/// can stall, and a stuck check must not hold up the rest of the context.
const CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Runs `check` on its own thread and gives up after `CHECK_TIMEOUT`. A check that never
/// returns leaves its thread behind, which is cheaper than a triage that never starts.
fn bounded<T: Send + 'static>(check: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("triage-check".into())
        .spawn(move || {
            let _ = tx.send(check());
        })
        .ok()?;
    rx.recv_timeout(CHECK_TIMEOUT).ok()
}

const NO_ANSWER: &str = "no answer within 3 seconds";

fn permissions() -> Vec<String> {
    use crate::annotate::permissions::{Permission, Status as PermissionStatus};
    use crate::ui::platform;

    let yes_no = |on: Option<bool>| match on {
        Some(true) => "granted",
        Some(false) => "not granted",
        None => NO_ANSWER,
    };
    let mut lines = vec![
        format!(
            "Accessibility (this process): {}",
            yes_no(bounded(platform::accessibility_granted))
        ),
        format!(
            "Microphone (this process): {}",
            match bounded(platform::microphone_authorization) {
                Some(0) => "not determined",
                Some(1) => "restricted",
                Some(2) => "denied",
                Some(3) => "granted",
                Some(_) => "unknown",
                None => NO_ANSWER,
            }
        ),
        format!(
            "Screen Recording (this process): {}",
            yes_no(bounded(crate::annotate::capture::screen_capture_granted))
        ),
    ];
    match bounded(crate::annotate::permissions::read_grants) {
        Some(Some(grants)) => {
            let status = |permission| match grants.status(permission) {
                PermissionStatus::Granted => "granted",
                PermissionStatus::Denied => "denied",
                PermissionStatus::NotDetermined => "not determined",
            };
            lines.push(format!(
                "Scrawl helper (a fresh process): Screen Recording {}, Microphone {}, Accessibility {}",
                status(Permission::ScreenRecording),
                status(Permission::Microphone),
                status(Permission::Accessibility),
            ));
            lines.push(format!(
                "Screen Recording needs a relaunch to apply: {}",
                if grants.screen_needs_relaunch {
                    "yes"
                } else {
                    "no"
                }
            ));
        }
        Some(None) => lines
            .push("Scrawl helper (a fresh process): could not run, see annotate.log".to_string()),
        None => lines.push(format!("Scrawl helper (a fresh process): {NO_ANSWER}")),
    }
    lines.push(format!(
        "Secure Input on now: {}",
        match bounded(crate::secure_input::is_enabled) {
            Some(true) => "yes (global shortcuts may not fire)",
            Some(false) => "no",
            None => NO_ANSWER,
        }
    ));
    lines
}

/// The settings behind most reports. Never the post-processing API keys.
fn settings(app: &AppHandle) -> Vec<String> {
    use crate::settings::AppAccess;
    use std::sync::Arc;

    let s = crate::settings::get_settings(app);
    let app_rules = crate::annotate::collaborate::control::effective_rules(&s);
    let apps_with = |access| {
        app_rules
            .iter()
            .filter(|rule| rule.access == access)
            .count()
    };
    let downloaded = app
        .try_state::<Arc<crate::managers::model::ModelManager>>()
        .and_then(|models| {
            models
                .get_available_models()
                .into_iter()
                .find(|model| model.id == s.selected_model)
                .map(|model| model.is_downloaded)
        });
    let model = match downloaded {
        _ if s.selected_model.is_empty() => "none selected".to_string(),
        Some(true) => format!("{} (downloaded)", s.selected_model),
        Some(false) => format!("{} (not downloaded)", s.selected_model),
        None => format!("{} (not in the catalog)", s.selected_model),
    };
    let mut bindings: Vec<_> = s
        .bindings
        .values()
        .map(|b| {
            let keys: Vec<_> = b.keys().map(|key| format!("`{key}`")).collect();
            let keys = if keys.is_empty() {
                "none".to_string()
            } else {
                keys.join(" or ")
            };
            format!("{} = {keys}", b.id)
        })
        .collect();
    bindings.sort();
    vec![
        format!("Selected model: {model}"),
        format!("Language: {}", s.selected_language),
        format!("Shortcuts: {}", bindings.join(", ")),
        format!("Shortcut activation: {:?}", s.shortcut_activation),
        format!(
            "Annotate shortcut activation: {:?}",
            s.annotate_shortcut_activation
        ),
        format!("Keyboard implementation: {:?}", s.keyboard_implementation),
        format!(
            "Microphones: {}{}",
            if s.microphone_priority.is_empty() {
                "system default".to_string()
            } else {
                format!(
                    "{}, then system default",
                    s.microphone_priority.join(", then ")
                )
            },
            if s.always_on_microphone {
                ", always on"
            } else {
                ""
            }
        ),
        format!("Paste method: {:?}", s.paste_method),
        format!("Overlay: {:?}", s.overlay_style),
        format!(
            "Post-processing: {}",
            if s.post_process_enabled {
                format!("on, provider {}", s.post_process_provider_id)
            } else {
                "off".to_string()
            }
        ),
        format!("Agent Access (MCP): {:?}", s.annotate_mcp_reach),
        format!(
            "Control Apps: {}, {:?}, apps always allowed: {}, never: {}, ask first: {}",
            if s.annotate_control_apps { "on" } else { "off" },
            crate::annotate::cua::status(),
            apps_with(AppAccess::Always),
            apps_with(AppAccess::Never),
            apps_with(AppAccess::Ask)
        ),
        format!(
            "Collaborate: pause {:?}, starts muted: {}, shows the agent's cursor: {}, agent \
             color {}, caption size {:?}, saves sessions: {}, keeps them: {:?}",
            s.collaborate_pause,
            s.collaborate_start_muted,
            s.collaborate_show_cursor,
            s.collaborate_agent_color,
            s.collaborate_caption_size,
            s.collaborate_save_sessions,
            s.collaborate_keep_sessions
        ),
        format!(
            "Annotate prepares videos while recording: {}",
            if s.annotate_prepare_videos {
                "on"
            } else {
                "off"
            }
        ),
        format!(
            "Debug mode: {}, log level {:?}",
            if s.debug_mode { "on" } else { "off" },
            s.log_level
        ),
        format!(
            "Onboarding completed: {}",
            if s.onboarding_completed { "yes" } else { "no" }
        ),
    ]
}

fn settings_path(data_dir: &Path, settings_copy: Option<&Path>) -> (&'static str, PathBuf) {
    match settings_copy {
        Some(copy) => (
            "Settings (a copy made for this session, with the API keys removed)",
            copy.to_path_buf(),
        ),
        None => (
            "Settings (no copy could be made: ask the user before opening this file, it holds API keys)",
            data_dir.join(crate::settings::SETTINGS_STORE_PATH),
        ),
    }
}

fn paths(
    app: &AppHandle,
    data_dir: &Path,
    session_dir: &Path,
    settings_copy: Option<&Path>,
) -> Vec<(&'static str, PathBuf)> {
    let mut paths = vec![
        ("App data", data_dir.to_path_buf()),
        settings_path(data_dir, settings_copy),
        (
            "History database (SQLite, open in Bespoke; read with `sqlite3 -readonly`, write only with the user's explicit permission)",
            data_dir.join("history.db"),
        ),
        ("Recordings", data_dir.join("recordings")),
        ("Models", data_dir.join("models")),
    ];
    let annotate = data_dir.join("annotate");
    paths.extend([
        (
            "Annotate captures (`.scrawl` folders)",
            annotate.join("captures"),
        ),
        ("Annotate config", annotate.join("config.json")),
        (
            "Agent Access token (NEVER read this)",
            annotate.join("mcp-token"),
        ),
    ]);
    if let Ok(logs) = app.path().app_log_dir() {
        paths.extend([
            (
                "Main log (starts over past 500 KB)",
                logs.join("bespoke.log"),
            ),
            ("Annotate log", logs.join("annotate.log")),
            ("Logs", logs),
        ]);
    }
    if let Some(home) = dirs::home_dir() {
        paths.push(("Crash reports", home.join("Library/Logs/DiagnosticReports")));
    }
    paths.extend([
        ("This triage session", session_dir.to_path_buf()),
        (
            "Source cache (clone the repo here)",
            data_dir.join("triage").join("source"),
        ),
    ]);
    paths
}

fn build_context(facts: &Facts) -> String {
    let mut out = String::from("# Bespoke triage context\n\n");
    let (writer, started) = match facts.origin {
        Origin::App => (
            "the Bespoke app",
            format!("the running Bespoke app (pid {})", facts.pid),
        ),
        Origin::Cli => (
            "`bespoke --triage`",
            format!(
                "the command line (`bespoke --triage`, pid {}). This process is not the running app, so it did not record permissions or settings",
                facts.pid
            ),
        ),
    };
    let _ = writeln!(out, "Generated by {writer} at {}.\n", facts.generated_at);
    let _ = writeln!(out, "- Started from: {started}");
    let _ = writeln!(
        out,
        "- Bespoke version: {} (release tag v{})",
        facts.version, facts.version
    );
    let _ = writeln!(out, "- Build: {}", facts.build);
    if let Some(executable) = &facts.executable {
        let _ = writeln!(out, "- Executable: {}", executable.display());
    }
    let _ = writeln!(out, "- OS: {} ({})", facts.os, std::env::consts::ARCH);
    if let Some(chip) = &facts.chip {
        let _ = writeln!(out, "- Chip: {chip}");
    }
    let _ = writeln!(out, "- Repo: {REPO}");

    if let Some(app) = &facts.app {
        if !app.permissions.is_empty() {
            out.push_str(
                "\n## Permissions\n\n\
                 As the running app sees them. macOS gives a running app its Screen Recording \
                 answer at its first check, so a grant made later reaches the app only after it \
                 relaunches. The Scrawl helper starts fresh each time, so it sees the current \
                 grant.\n\n",
            );
            for line in &app.permissions {
                let _ = writeln!(out, "- {line}");
            }
        }
        out.push_str("\n## Settings\n\n");
        for line in &app.settings {
            let _ = writeln!(out, "- {line}");
        }
    }

    out.push_str("\n## Paths\n\n");
    for (label, path) in &facts.paths {
        let _ = writeln!(out, "- {label}: {}", path.display());
    }
    out
}

/// Percent-encodes `text` for a URL query value, like JavaScript's `encodeURIComponent`.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(origin: Origin) -> Facts {
        Facts {
            generated_at: "2026-11-01T09:00:00-08:00".into(),
            origin,
            pid: 42,
            version: "1.0.2",
            build: "Sparkle release",
            executable: None,
            os: "macOS Version 26.1".into(),
            chip: None,
            app: (origin == Origin::App).then(|| AppFacts {
                permissions: vec!["Screen Recording (this process): not granted".into()],
                settings: vec!["Selected model: parakeet (downloaded)".into()],
            }),
            paths: vec![(
                "Agent Access token (NEVER read this)",
                PathBuf::from("/data/annotate/mcp-token"),
            )],
        }
    }

    #[test]
    fn api_keys_are_replaced_and_everything_else_is_kept() {
        let store = serde_json::json!({
            "settings": {
                "post_process_api_keys": {
                    "openai": "sk-test-not-a-real-key",
                    "anthropic": "sk-test-also-fake",
                    "groq": ""
                },
                "selected_model": "parakeet",
                "custom_words": ["Bespoke", "GPUI"]
            }
        });

        let redacted = redact_settings(store.clone());

        let keys = &redacted["settings"]["post_process_api_keys"];
        assert_eq!(keys["openai"], REDACTED);
        assert_eq!(keys["anthropic"], REDACTED);
        assert_eq!(keys["groq"], "");
        assert_eq!(
            redacted["settings"]["selected_model"],
            store["settings"]["selected_model"]
        );
        assert_eq!(
            redacted["settings"]["custom_words"],
            store["settings"]["custom_words"]
        );
        let text = serde_json::to_string(&redacted).unwrap();
        assert!(!text.contains("sk-test-not-a-real-key"));
        assert!(!text.contains("sk-test-also-fake"));
    }

    #[test]
    fn the_context_names_the_copy_and_not_the_original() {
        let data_dir = Path::new("/data");
        let copy = data_dir
            .join("triage/2026-11-01T09-00-00")
            .join(SETTINGS_FILE);

        let (_, path) = settings_path(data_dir, Some(&copy));
        assert!(path.ends_with("settings.json"));
        assert!(!path.ends_with("settings_store.json"));

        let (label, path) = settings_path(data_dir, None);
        assert!(path.ends_with("settings_store.json"));
        assert!(label.contains("ask the user"));
    }

    #[test]
    fn encodes_like_encode_uri_component() {
        assert_eq!(encode("a b/c?d=e&f"), "a%20b%2Fc%3Fd%3De%26f");
        assert_eq!(encode("\"x\": é"), "%22x%22%3A%20%C3%A9");
        assert_eq!(encode("A-z_0.9!~*'()"), "A-z_0.9!~*'()");
    }

    #[test]
    fn each_agent_link_carries_the_prompt_and_the_session_folder() {
        let dir = Path::new("/data/triage/now");
        let prompt = "Read it";
        assert_eq!(
            Handoff::Claude.url(prompt, dir).as_deref(),
            Some("claude://code/new?q=Read%20it&folder=%2Fdata%2Ftriage%2Fnow")
        );
        assert_eq!(
            Handoff::ClaudeCode.url(prompt, dir).as_deref(),
            Some("claude-cli://open?cwd=%2Fdata%2Ftriage%2Fnow&q=Read%20it")
        );
        assert_eq!(
            Handoff::Codex.url(prompt, dir).as_deref(),
            Some("codex://threads/new?prompt=Read%20it&path=%2Fdata%2Ftriage%2Fnow")
        );
        assert_eq!(Handoff::Copy.url(prompt, dir), None);
    }

    #[test]
    fn the_launch_prompt_fits_claude_codes_link_limit() {
        let prompt = launch_prompt(
            Path::new(
                "/Users/someone/Library/Application Support/com.andynguyen.bespoke/triage/2026-11-01T09-00-00/PROMPT.md",
            ),
            Some(Path::new(
                "/Users/someone/Library/Application Support/com.andynguyen.bespoke/annotate/captures/bespoke-1793946653505-df91-2.scrawl",
            )),
        );
        assert!(prompt.len() < 5_000);
    }

    #[test]
    fn the_app_context_records_permissions_and_settings() {
        let context = build_context(&facts(Origin::App));
        assert!(context.contains("the running Bespoke app (pid 42)"));
        assert!(context.contains("## Permissions"));
        assert!(context.contains("- Screen Recording (this process): not granted"));
        assert!(context.contains("## Settings"));
        assert!(context.contains("(release tag v1.0.2)"));
        assert!(context.contains("Agent Access token (NEVER read this): /data/annotate/mcp-token"));
    }

    #[test]
    fn the_command_line_context_says_it_has_no_permissions() {
        let context = build_context(&facts(Origin::Cli));
        assert!(context.contains("did not record permissions or settings"));
        assert!(!context.contains("## Permissions"));
        assert!(!context.contains("## Settings"));
    }

    #[test]
    fn the_prompt_points_at_the_context_and_carries_the_playbook() {
        let prompt = build_prompt(Path::new("/data/triage/now/context.md"), Origin::App);
        assert!(prompt.contains("    /data/triage/now/context.md"));
        assert!(prompt.ends_with(PLAYBOOK));
    }
}
