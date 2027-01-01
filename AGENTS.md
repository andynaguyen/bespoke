# AGENTS.md

This file provides guidance to AI coding assistants working with code in this repository.

Bespoke is a speech-to-text dictation app for macOS, written in Rust with [GPUI](https://www.gpui.rs/). Read [CONTRIBUTING.md](CONTRIBUTING.md) for dev snapshots and GPUI layout notes before changing UI code.

## Development commands

```bash
cargo run                    # debug build
cargo run -- --start-hidden  # pass CLI flags after --
cargo test
cargo clippy
cargo fmt
scripts/install-local.sh     # release build, signed Bespoke.app in /Applications
scripts/install-release.sh   # replace it with the latest GitHub release (or pass a tag)
npm run build-release        # the zip you share, with Sparkle, in dist/<version>/ (scripts/release.sh)
```

If cmake fails on an old policy version, prefix the command with `CMAKE_POLICY_VERSION_MINIMUM=3.5`.

The Silero VAD model (`resources/models/silero_vad_v4.onnx`) is checked in, so a fresh clone needs no model download to build. Transcription models download at runtime from the Models page.

## Architecture

### Backend (`src/`)

- `main.rs`, `startup.rs` - CLI parsing, logging, manager setup
- `app_handle.rs` - App state, events, data paths, and the JSON settings store (`settings_store.json`)
- `managers/` - Core logic:
  - `audio.rs` - Recording and device management
  - `model.rs`, `model/` - Model catalog, downloads, and the Hugging Face cache
  - `transcription.rs` - Speech-to-text pipeline
  - `history.rs` - Transcription history (SQLite)
- `audio_toolkit/` - Low-level audio:
  - `audio/` - Device enumeration, recording, resampling
  - `vad/` - Voice activity detection (Silero, Earshot)
- `commands/` - Functions the UI calls into the backend (audio, history, models, log level and folders)
- `actions.rs`, `transcription_coordinator.rs` - Start, stop, and cancel a dictation
- `annotate.rs`, `annotate/` - Annotate (macOS only): screen, voice and ink capture, started from Scrawl (`docs/annotate-upstream.md` maps each file to upstream, for porting later upstream commits). `annotate.rs` starts it, forwards its record and paste bindings, and hands the key tap its cancel binding (`annotate_cancel`, never a global shortcut). `annotate/hold.rs` turns record presses into actions for the Shortcut Behavior setting (`annotate_shortcut_activation`): Toggle keeps hold for the target switcher, and Hold and Auto record on press and decide on release. `annotate/coordinator.rs` runs a recording: the picker, the capsule's state and finishing a capture. `annotate/capture.rs` and `capture/macos.rs` record the screen (ScreenCaptureKit), the key tap and mouse monitor; `audio.rs` the microphone, with dictation's `audio_toolkit::AudioRecorder`; `sketch.rs` and `laser_overlay.rs` the ink and laser. `bundle.rs` builds a capture from `keyframes.rs`, `autocrop.rs` and `render.rs` (the contact sheet), and `model.rs` is its format. `handoff.rs` copies and pastes captures and reads `config.json`, and `retention.rs` deletes old ones. The rest of Bespoke calls these modules directly, and they call back into `annotate.rs` when a capture finishes or is cancelled and to open Settings. `annotate/capsule.rs` draws the capsule with `ui::capsule` through `capsule_link.rs`, and `ui/pages/captures.rs` lists captures. `helper.rs` runs the Swift helper in `swift/annotate-helper/` (Apple Speech, frames from the recording, video export, the permission panel), which `build.rs` builds
- `annotate/elements.rs` - Names the element under each click and mark, as in `clicked button "Save" (#save)`, through Collaborate's `ax.rs`. A capture's `annotate-elements` thread looks each one up as it happens, because the screen has changed by the stop: a click when the button goes down, ink when ⇧ is let go. `Reader::prepare_if_readable` checks the app that answered before it reads any text: it skips apps set to Never allow, windows the recording leaves out, and lookups that waited over a second behind a slow app. Names never include what a text area holds. It turns on `AXManualAccessibility` for the apps it reads, so Electron apps have a tree. Each capture and Collaborate hold an app through `ax::Holder`, and the flag goes off when the last one lets go or Bespoke quits. `bundle.rs` puts the names on the clicks and marks before it picks keyframes. `Keyframe::action` has the name without coordinates, for lines that also quote the narration. Without the Accessibility permission, captures have coordinates only
- `annotate/export.rs` - Export Video on the Captures page: one MP4 of the recording with the ink, pins, laser and clicks drawn on it and the narration as its sound. Bespoke draws the marks with `render.rs` and pipes them to the helper's `export-video` (`Export.swift`), which blends them and checks for a change 30 times a second. It encodes a frame only when the screen or the marks changed, because the hardware encoder takes most of an export's time (about 130 fps for 1440p H.264 on an M4 Pro). Ink stays solid until ⇧ was let go (`Stroke::shift_released_at`), then fades as it did live (`sketch::ink_opacity`). `ui/stores/exports.rs` holds running exports, because the sidebar rebuilds the Captures page
- `annotate/live_video.rs` - Prepare Videos While Recording, on by default (`annotate_prepare_videos`, on the History page of Settings). While a capture records, it takes the newest frame of the screen recording's stream 30 times a second, draws the live marks on it with `export.rs`'s `Painter`, and encodes the changed frames to `marked.mp4` in the capture. It encodes in the app's own process, through `swift/live_video.swift`, because the frames can't leave it cheaply. Export Video then copies that file and encodes only the sound (`copy-video` in `Export.swift`). It renders the video as usual when the file is missing or broken. Undoing a mark drops the file, because it already shows the mark. `swift/annotate-helper/MarkedVideo.swift` holds the encoder settings and the blending both paths share
- `annotate/transcribe.rs` - Transcribes each capture with the model picked on the Models page, in runs of at most 28 seconds, then corrects the words with the dictionary: its words, then its replacements, as dictation does. Apple Speech runs when no model is picked or the picked one fails. Whisper reports segment times only, so its words get times spread evenly over their segment
- `annotate/transcribe/early.rs` - Transcribes those pieces while the capture records, so only the last one or two are left after the stop. It starts a piece about 30 seconds in, once no later sound can move the cut. The results count only when each is of exactly the samples in `audio.wav` and the speech settings didn't change. Otherwise the whole recording is transcribed after the stop. `TranscriptionManager::transcribe_early` loads the model for each piece, gives way to a dictation, and refuses a model that needed over 2 seconds for two pieces in a row (`EARLY_PIECE_LIMIT`) or that hasn't run since launch with the current settings, since a dictation has to wait for a running piece. A setting that changes what a model writes belongs in `EngineSettings`
- `apple_speech.rs` - Apple Speech as a model (macOS 26). It runs `SpeechTranscriber` through Scrawl's helper, takes the dictionary as contextual strings, and has no live text. macOS downloads the speech model, and Annotate's start asks it to
- `annotate/mcp.rs` - Agent Access: an MCP server on `127.0.0.1:47790` that serves captures to coding agents. Claude Code and Codex on a remote machine reach it through an SSH `RemoteForward`, or through this Mac's Tailscale address when Agent Access is set to Tailnet. The tools are in `annotate/mcp/tools.rs`, and the guide sent to agents is `annotate/mcp/instructions.md`. Its Off, This Mac and Tailnet control and the setup to copy are on the MCP page, `ui/pages/mcp.rs`, and in the Collaborate page's setup, and the control is in Settings > Collaborate > Access too. All of them draw it with `ui/pages/agent_access.rs`
- `annotate/collaborate.rs` - Collaborate, a prototype: a coding agent shows someone a feature with captions on their screen, and they answer by talking and drawing. The agent drives it with the MCP tools in `collaborate/tools.rs` (`start_collaboration`, `show`, `wait_for_user`, `end_collaboration`), and nothing listens until the user presses Start on the bar. `show` and `wait_for_user` stop after 3 quiet seconds when another call has already delivered words the agent hasn't answered, because agents send the two together. Only a new caption lets `click` and the other input tools through again. `hub.rs` holds the state, and its `revision` wakes the view and the agent's waiting calls. A session has a number, and calls and threads pass it, so one from an earlier session does nothing. `ears.rs` keeps the microphone open, ends a sentence at a pause of 750 ms, 1.5 s or 3 s (`collaborate_pause`) and transcribes it with `transcribe::sentence`. It transcribes at a 220 ms lull too, and reuses that when no word follows, so with the default a sentence reaches the agent about 750 ms after its last word. `marks.rs` turns ink into marks with the element under them and a picture. `shortcuts.rs` holds the Start, Mute and End shortcuts and registers each one only while it does something, so other apps get those keys the rest of the time: Start while an invitation waits, Mute and End during a session. They are the only bindings that can be unset (`settings::may_be_unset`). `compose.rs` puts `[1]` after the word each mark was drawn at. `find.rs` searches an app's accessibility tree through the bindings in `ax.rs`, which also follow the element as it scrolls. `view.rs` draws the bar, with Claude's, OpenAI's or Gemini's logo when the agent's name matches (`Logo::of`), and `view/stage.rs` the caption and ring in a window that lets clicks through. `outline.rs` decides how a caption marks its element, from the target's `mark`: a ring, or a circle or underline in ink of the agent's color (`collaborate_agent_color`, with a hex field and the macOS color wheel in `ui/pages/agent_color.rs`). The stage draws that ink on with the agent's cursor at the tip, unless `collaborate_show_cursor` is off. Screenshots leave Bespoke's windows out, so `Pointed::draw` draws the ink again on saved pictures and on the pictures of the user's marks, while the Collaborate page draws a ring over the picture in the color saved with it. After End, `Hub` still takes the sentence someone was in and the ink they were drawing, for up to 8 seconds, even when the next invitation came first (`State::previous`). Sessions use Annotate's ink, so `allow_recording` keeps Annotate from recording during one. `collaborate/dev.rs` plays a scripted user in debug builds (see CONTRIBUTING.md)
- `annotate/collaborate/sessions.rs` - Saves each Collaborate session to `annotate/sessions/<ms>.session`: `session.json`, pictures for each caption and `thumbnail.png`. `Hub` sends a session's captions, replies and end to its recorder thread through a `Log`, so nothing on the hub waits for the disk. `collaborate::quit` waits up to 2 seconds for that thread when Bespoke quits. `sessions/picture.rs` cuts a screenshot to the window the caption is about: `show` takes one before it answers the agent, and `watch_ink` takes one with the ink on it for each batch of marks. A caption's own picture shows only the session's app, and there is none when a never app covers its window. A new picture replaces a caption's last one only when it has all of its marks. `PictureTaker` starts another when the screen under the earlier marks changed, so ink never shows on a page it wasn't drawn on. Pictures are at most 1,600 pixels on the long side. Marks count up across the whole session there, while the agent sees them from 1 in each sentence. Each picture gets a new file name, because GPUI caches images by path. `sessions::newest` is the session being written, for the live view. `collaborate_save_sessions` off skips all of this. `retention.rs` deletes sessions by `collaborate_keep_sessions`. By default that follows Keep Recordings: pictures go when it deletes a capture's video, and the rest when it deletes the rest of a capture
- `annotate/cua.rs` - Control Apps, off by default (`annotate_control_apps`, in Settings > Collaborate > Access): it downloads a pinned Cua Driver, checks its checksum and Cua's signature, and lets the agent of a Collaborate session read, click and type in apps. `cua/driver.rs` runs it as a child over stdin and stdout, so it uses Bespoke's Accessibility and Screen Recording permissions, with its telemetry off (`DO_NOT_TRACK`, `CUA_DRIVER_RS_TELEMETRY_ENABLED`, `CUA_TELEMETRY_ENABLED`). `collaborate/control.rs` holds the tools and the limits: only during a live Collaborate session, only for agents on this Mac or connected through an SSH `RemoteForward`, only in apps the user allows on the bar, and never while they talk or use that app. `Turn::objection` checks all of them right before each input, so a new limit goes there. Before a click, or input at an element, `Hub::point` moves the agent's cursor there and `Turn::send` waits for it (`CURSOR_GLIDE`), then checks the limits again. With `collaborate_show_cursor` off it skips the cursor and the wait. `view/cursor.rs` draws the cursor, because Cua Driver can't draw its own when it runs as Bespoke's child. `permissions.rs` holds the session's answers. `annotate_app_rules` gives an app a rule: ask first, always or never. The user sets rules under App Rules in Settings > Collaborate > Access, and Always Allow on the bar sets one too. The invitation lists the apps they always allow. The agent gets a no for a never app, with no question on the bar, and `show` won't look for elements in it. Read the rules through `control::effective_rules`, which drops Bespoke and turns always into ask for the apps in `ASK_EVERY_TIME`, like password managers and terminals. To change the version, update the archive checksum and CDHash for both kinds of Mac, and run `BESPOKE_TEST_CUA=<cua-driver> cargo test cua:: -- --ignored`, which checks that the driver calls nobody
- `shortcut/` - Global shortcuts. `keys.rs` and `keys/` are the event-tap listener and hotkey matcher, from the `handy-keys` crate (`docs/handy-keys-upstream.md`). `handy_keys.rs` runs Bespoke's shortcuts on them, and `hotkey_impl.rs` on `global-hotkey`
- `settings.rs` - Settings schema, defaults, and migrations
- `system_output.rs` - Turns the system volume down while Dictate or Annotate records, to the level on the Sound page, and back up when the last recording ends. `system_output/device.rs` reads and sets it through CoreAudio, with the properties AppleScript's `set volume` uses. CoreAudio applies changes asynchronously, so a read waits until 100 ms after the last change. Its tests set the volume on a fake, never on the Mac
- `clipboard.rs`, `input.rs`, `paste_tx/` - Pasting text into the front app
- `overlay.rs` - Recording overlay entry points
- `tray.rs` - Menu bar icon and menu
- `single_instance.rs` - A second launch forwards its arguments to the running instance over a local socket, then exits
- `signal_handle.rs` - `send_transcription_input()`, shared by Unix signal handlers and CLI flags
- `updater.rs` - Self-updates through Sparkle (macOS). Only builds from `scripts/release.sh` embed `Sparkle.framework`, so `cargo run` and `install-local.sh` builds hide the update UI. A found update shows as a card in the sidebar, a row in Settings > General and an item in the tray menu. `release.sh --publish` posts each release, with its `appcast.xml`, to this repo's GitHub releases, which `SUFeedURL` in `Info.plist` reads. The repo must stay public, or installed copies can't reach the feed. Pushing a `v<version>` tag runs `.github/workflows/release.yml`, which does the same on a macOS runner with the signing identity and Sparkle key from repo secrets
- `headless.rs` - `--transcribe-file`, `--list-devices`, and `--list-models` without a window
- `triage.rs` - Triage an Issue, behind the bug button at the foot of the sidebar and in the tray menu. Its dialog, `ui/pages/triage.rs`, walks through recording the problem with Annotate (optional), picking an agent, and starting. Record closes the dialog so the whole screen is free, and the finished capture opens it again. A capture finished in the 10 minutes before the dialog opened, or while it is open, goes to the agent in the launch prompt. It writes `context.md` (version, build, permissions as the running app sees them, key settings, paths), `PROMPT.md` (the playbook) and `settings.json` (a copy of the settings with the API keys removed) to `triage/<time>` in the app data folder. Then it opens Claude, Claude Code or Codex through its deep link, or copies the prompt. `.github/triage/PLAYBOOK.md` is the playbook the agent follows, built into the binary with `include_str!`. Issues it files use `.github/ISSUE_TEMPLATE/via-triage.yml`. When the playbook changes what the agent should find, change `context.md` to match
- `try_it.rs` - Try it, on the Dictionary page. A dictation that starts while that page shows in the active main window skips paste, history and stats, and goes to the page as a `Take`: the text plus each `Fix` the dictionary made (`audio_toolkit::text`). The page lights up the entries that fired and lets you pick a misheard word to add as a word or replacement
- `utils.rs` - Platform helpers

### UI (`src/ui/`)

- `shell/` - Main window: sidebar, toolbar, banners, inspector. The window sits on AppKit's window material tinted to the content surface, and the sidebar floats on it as a glass panel inset 8pt. A page's inspector (`Page::inspector`, built with `shell::inspector`) is a glass panel flush with the window's trailing edge at full height, with the inspected item's actions in its top row
- `pages/` - Sidebar pages. Each implements `pages::Page`, which puts its tabs and actions in the toolbar and picks a layout (`Padded` or `Fill`). `rows.rs` holds the single-setting rows
- `pages/app_board.rs` - The board that sorts apps into columns by drag or click, with the Add apps shelf. A type that implements `Column` is a board: `WritingStyle` in `style_board.rs` (Dictate's Style tab)
- `pages/app_rules.rs` - App Rules in Settings > Collaborate > Access: each app with its Ask first, Always allow or Never allow menu, and Add App's search. Apps that `control::can_always_allow` refuses, like terminals, get no Always allow
- `pages/collaborate.rs` - The Collaborate page: the saved sessions as cards, one open session (`collaborate/session.rs`), the running session as it happens, and setup while Agent Access is off (`collaborate/setup.rs`). It reads the running session through `annotate::collaborate::live` and wakes on `collaborate::changes`. `library.rs` draws the cards it shares with the Captures page
- `pages/settings.rs` - Settings, a dialog over the main window rather than a page. Its sidebar lists `SettingsSection`s: General, Appearance and Sound, then Dictate's, Annotate's and Collaborate's pages, then System. The gear at the foot of the sidebar, `Cmd+,`, the tray and `ui::show_settings` open it. `DictationSettings` (`dictation_settings.rs`), `AnnotateSettings` (`annotate.rs`) and `CollaborateSettings` (`collaborate_settings.rs`) hold each feature's settings and return one page of groups at a time
- `components/` - Shared controls (buttons, toggles, sliders, dropdowns, dialogs)
- `onboarding/` - First-run screens. `coach.rs` is Keycap Coach, a new user's guided tour: microphone and Accessibility, a dictation practice (the takes come through Try it, so nothing pastes), Screen Recording with a relaunch, then an Annotate practice. `tour.rs` makes its decisions as pure functions, `coach.rs` carries them out, `coach/view.rs` draws each step, `coach/guide.rs` plays the circle demo over the wrong total while the Annotate practice records, and `settings.onboarding_tour` saves its place so a quit or the relaunch resumes it. The tour downloads `ModelStore::starter_model` from its first screen. `models.rs`, the picker, opens if that fails or the user asks. `permissions.rs` is for a returning user who lost a permission
- `stores/` - Shared UI state as GPUI entities
- `overlay.rs` - Recording overlay window and view
- `capsule.rs` - The capsule dictation and Annotate share: its glass surface, live dot, mic meter, spinner, chips and colors. `Fold` shows a capsule's buttons for the first 3.5 seconds of a recording and while the pointer is on it, then folds them away; Esc and the shortcuts work either way. After a paste, Dictate's capsule shows a check for 0.6 seconds, or "Couldn't paste" for 25 seconds or until dismissed. Annotate's done capsule stays 8 seconds, longer while the pointer is on it
- `clay.rs` - Clay for small solid objects (the live dot, the done check, keycaps, the toggle knob): `.clay(color, size, radius, dark)` layers gradients, rims, a specular spot and shadows over a solid fill, and `keycap()` builds a shortcut hint from it. `.muted_clay(...)` drops the spot and softens the rest, for the segmented thumb and the shortcut chips that sit among text. Glass stays on cards and panels
- `ink.rs` - Paints a line that looks like Annotate's ink in GPUI, for the agent's marks and the tour's circle demo. The user's own live ink is Metal, in `annotate/laser_overlay.rs`
- `glass.rs` - Liquid Glass behind GPUI elements: `glass(id, style, radius)` keeps an `NSGlassEffectView` under an element's bounds, below GPUI's Metal view. Anything GPUI paints over that area covers the glass, so leave it unpainted
- `popup.rs` - Dropdown menus, toasts, tooltips and dialogs on Liquid Glass. Each gets a borderless child window of the main window, because glass can't show through GPUI's drawing in the same window. The main window paints an `anchor` for each menu, toast or tooltip every frame, and a frame without one hides it. These popups never take keyboard focus, so their click handlers reach the main window through `in_host`. A dialog is a key window over the whole main window (`DialogWindow`). `PopupWindow::UnrecordedOverlay` makes a popup a drawing over the page that Annotate's recordings leave out, as for the tour's circle demo. Recordings leave out Bespoke's windows above the normal level that exist when they start, so anchor it before then
- `hover_card.rs` - A hover card on Liquid Glass, like a heatmap day's. Glass can't float over GPUI's drawing in the same window, so the card is one shared transparent window that `show` moves over the anchor
- `theme.rs` - Palette for light and dark mode, and the corner radii (`radius`)

Backend code emits events with `AppHandle::emit`. The UI receives them on the GPUI main thread through `ui::event_bus`, and views subscribe with `cx.subscribe(&event_bus(cx), ...)`. Async backend work runs on the tokio runtime in `runtime.rs`, and GPUI tasks await it with `runtime::run`.

### Pipeline

Annotate has its own pipeline in `src/annotate/`: the shortcut starts a screen, voice and ink recording, and finishing it transcribes what is left of the narration with dictation's model and dictionary (`annotate/transcribe.rs`), writes a `.scrawl` bundle (keyframes, a contact sheet and `summary.md`) and copies it to the clipboard.

Dictation: shortcut press, then audio recording with VAD, then transcription (`transcribe-cpp` for GGML/GGUF models, `transcribe-rs` for ONNX models, Scrawl's helper for Apple Speech), then optional post-processing, then paste into the front app.

## Internationalization

All user-facing strings use translations. Add the key to `locales/en/translation.json`, then read it with `crate::i18n::t("key.path")` (or `t_with` for `{{placeholders}}`). `build.rs` embeds every file under `locales/`.

## Code style

- Run `cargo fmt` and `cargo clippy` before committing
- Handle errors explicitly (avoid `unwrap` in production code)
- Use descriptive names and add doc comments for public APIs

## CLI parameters

Flags are defined in `cli.rs`. They are runtime overrides and never change persisted settings.

| Flag | Description |
| --- | --- |
| `--toggle-transcription` | Toggle recording on a running instance |
| `--toggle-post-process` | Toggle recording with post-processing on a running instance |
| `--cancel` | Cancel the current operation on a running instance |
| `--start-hidden` | Launch without showing the main window |
| `--no-tray` | Launch without the menu bar icon |
| `--debug` | Enable debug mode with verbose logging |
| `-f`, `--transcribe-file <WAV>` | Transcribe a 16 kHz mono WAV and exit |
| `--model <ID>` | Model for `--transcribe-file` (default: the selected model) |
| `--device-index <N>` | Compute device for `--transcribe-file` (see `--list-devices`) |
| `--list-devices` | List transcribe-cpp compute devices and exit |
| `--list-models` | List model ids and exit |
| `--repeat <N>` | Repeat `--transcribe-file` N times |
| `--json` | Print `--transcribe-file` and `--list-models` results as JSON |
| `--triage` | Write a triage session and print the prompt and agent links, then exit. `context.md` then has no permission or setting lines, because a terminal's process doesn't hold Bespoke's grants, and `settings.json` is still written |

The remote-control flags work through `single_instance.rs`: the second instance sends its arguments to the running one and exits.

## Debug mode

`Cmd+Shift+D` toggles debug mode.

## Platform notes

Bespoke supports macOS only, and a build for another OS fails at compile time.

## Data location

Settings, history and recordings live in `~/Library/Application Support/com.andynguyen.bespoke`. Catalog models download to the Hugging Face cache, `~/.cache/huggingface/hub`, and `models/` in the data folder holds custom models, older downloads and downloads from the mirror. Annotate keeps its captures, Collaborate's `sessions/`, `config.json` and the Agent Access token (`mcp-token`) in its `annotate/` folder and logs to `annotate.log`. Logs go to `~/Library/Logs/com.andynguyen.bespoke`. On first launch, Bespoke moves data from the old `com.pais.handy` folders. When `settings_store.json` can't be read in full, the first write keeps a copy as `settings_store.damaged-<n>.json`, which still holds the API keys.

## Commits

Use conventional commit prefixes (`feat:`, `fix:`, `docs:`, `refactor:`, `chore:`). Focus the message on why, not what.
