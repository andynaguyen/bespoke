<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/bespoke-logo-clay-dark.png">
    <img src="assets/bespoke-logo-clay-light.png" alt="Bespoke" width="240">
  </picture>
</p>

Bespoke is a speech-to-text dictation app for macOS. It records while you hold or tap a shortcut, transcribes on your Mac with a local model, and pastes the text into the app in front. Audio never leaves your Mac. It is written in Rust with [GPUI](https://www.gpui.rs/), Zed's UI framework.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/history-dark.png">
  <img src="docs/screenshots/history-light.png" alt="The History tab: past transcriptions, with the selected one's transcript, recording and actions in the inspector">
</picture>

## Demo

https://github.com/user-attachments/assets/a4b411af-51da-4ade-a893-a0ed57915ded

## Install

Bespoke runs on macOS with Apple Silicon. Annotate needs macOS 26.

1. Download `Bespoke-<version>.zip` from the [latest release](https://github.com/andynaguyen/bespoke/releases/latest).
2. Open the zip and drag Bespoke to Applications.
3. Open Bespoke. macOS says it can't check the app for malicious software, because the app isn't notarized.
4. Open System Settings > Privacy & Security, scroll down, and click Open Anyway.

You only do this once. Bespoke checks for updates and installs them itself.

On first launch Bespoke asks for two permissions:

- **Microphone**, to record you.
- **Accessibility**, for the global shortcut and to paste into the app in front.

A guided tour asks for them, downloads a transcription model from Hugging Face, and has you try a dictation. Transcription runs offline after the download. The tour then asks for Screen Recording, for Annotate, and has you try a capture.

### Build from source

You need Rust, cmake (`brew install cmake`) and Xcode 26 or its Command Line Tools.

```bash
git clone https://github.com/andynaguyen/bespoke.git
cd bespoke
scripts/create-signing-identity.sh   # once per Mac
scripts/install-local.sh
```

`install-local.sh` builds a release, signs it with a self-signed identity in your login keychain, and installs it to `/Applications/Bespoke.app`. A stable signing identity keeps the Microphone and Accessibility grants when you reinstall. A local build doesn't update itself. Pull and run the script again to update.

## Use it

Hold `⌥Space` and talk, then let go. Bespoke transcribes what you said and pastes it into the app in front. Tap `⌥Space` instead to start recording, and tap it again to stop. Change the shortcut, or make it hold-only or tap-only, in Settings.

The Dictate page has two tabs:

- **Style.** How much capitalization and punctuation each app gets. Apps without a rule get Formal.
- **History.** Each transcription, with its recording.

The Dictionary page holds words and replacements. Words are names and terms Bespoke gets wrong. A replacement writes your text whenever you say a phrase, like your email address for "my email".

Post-processing is off by default. Turn it on to send each transcript, never the audio, to an OpenAI-compatible API with a prompt of your choice.

### Annotate

Annotate is [Scrawl](https://github.com/kitlangton/scrawl) inside Bespoke. It records a bug report for a coding agent: your screen, what you say, and what you draw on it.

- Tap `⌥⇧S` to record the screen under the pointer while you talk. Hold `⇧` and move the pointer to draw. Tap `⌥⇧S` again to finish.
- Hold `⌥⇧S` to pick an area, a window or the screen instead.
- `⌥⇧V` pastes the capture's contact sheet and `summary.md` into the app in front.
- **Export Video**, on an open capture, saves one MP4 with your voice as its sound and your marks drawn on the picture. It needs the capture's recording, which Bespoke deletes after 7 days by default. Exporting takes about a second, because Bespoke encodes the video while you record. A 1440p capture uses up to about 70 MB more per minute for this, and less when the screen is still. To save the space and the encoding work, turn off **Prepare Videos While Recording** in Settings > Annotate > History. Exports then take longer.

The Annotate page lists your captures. Settings > Annotate holds both shortcuts and how long Bespoke keeps captures, and Settings > Sound the microphone. The MCP page turns on Agent Access, an MCP server that lets Claude Code and Codex read your captures, and shows the setup to copy.

### Collaborate

In a Collaborate session, a coding agent shows you what it built with captions on your screen, and you answer by talking and drawing. The Collaborate page sets it up in three steps: turn on Agent Access, add Bespoke to Claude Code or Codex, and ask the agent to show you something. Press Start on the agent's invitation to begin.

- The page shows a running session as it happens, with Mute and End.
- In Settings > Collaborate > Session, **Start Shortcut** accepts an invitation (⌥⇧C), **Mute Shortcut** mutes you (⌥⇧M), and **End Shortcut** ends the session once you set one. Each works only while it applies, so other apps get those keys the rest of the time.
- The same page sets how long a pause sends your sentence (0.75, 1.5 or 3 seconds), whether you start muted, the caption size, and whether the agent's cursor shows.
- Bespoke saves every session unless you turn off **Save Sessions** in Settings > Collaborate > History: each caption, a picture of the window it was about, and what you said and drew. **Copy for Agent** copies your answers as text, with the paths of the pictures you drew on.
- Pictures go to the Trash after 7 days and text after 30, by default. They follow **Keep Recordings** in Settings > Annotate > History until you pick a time for **Keep Sessions** in Settings > Collaborate > History. Pictures need the Screen Recording permission.
- **Control Apps**, in Settings > Collaborate > Access, lets an agent see, click and type in your apps during a session. **App Rules** below it sets which apps it may use: ask first, always or never.

### Command line

A second `bespoke` launch sends its flags to the running app, so you can bind these to other tools:

```bash
/Applications/Bespoke.app/Contents/MacOS/bespoke --toggle-transcription
/Applications/Bespoke.app/Contents/MacOS/bespoke --cancel
```

`--transcribe-file <WAV>` transcribes a 16 kHz mono WAV and exits. `--triage` prints a prompt that starts triage in any coding agent, for when the app won't open. `--help` lists every flag.

### Triage an issue

Triage an Issue, behind the bug button at the foot of the sidebar and in the menu bar menu, starts a coding agent on your Mac to investigate a problem. Bespoke writes its version, permissions, key settings and the paths to its logs into a new folder, then opens Claude (the Claude app), Claude Code (a terminal window) or Codex with a prompt pointing there. Copy Prompt puts that prompt on the clipboard for any other agent. Send the prompt, and the agent asks what went wrong. The agent follows [`.github/triage/PLAYBOOK.md`](.github/triage/PLAYBOOK.md): it reads the logs, checks the source for your version and the open issues, and can draft a GitHub issue. It asks before it changes anything or posts.

## Data

Settings, history, recordings and Annotate captures live in `~/Library/Application Support/com.andynguyen.bespoke`, and logs in `~/Library/Logs/com.andynguyen.bespoke`. Delete those folders to reset Bespoke. Downloaded models go to the Hugging Face cache, `~/.cache/huggingface/hub`, which other tools that use Hugging Face models share.

## Known limitations

- **Screen readers.** GPUI exposes no accessibility tree, so screen readers get no labels. Keyboard use works: Tab moves through controls and stays inside open dialogs, Enter and Space activate, arrow keys move sliders and heatmap days, and Escape closes menus.
- **Overlay window lifetime.** The overlay window opens on each show and closes 300ms after hiding. Its pop-in fades without a scale effect, because GPUI cannot scale an element.
- **Right-to-left languages.** Rows, margins and the toggle knob mirror. Text inputs keep left-aligned text, the slider and the recording seek bar stay left to right, and long wrapped Arabic or Hebrew lines can clip at the left edge (GPUI's bidi line wrapping).
- **Signing.** Releases are signed with a self-signed identity and aren't notarized, so macOS asks you to approve the first launch.

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) to set up a build, find your way around the code, and send a pull request.

## License

MIT. Bespoke started as a fork of [Handy](https://github.com/cjpais/Handy) by CJ Pais; see [LICENSE](LICENSE).
