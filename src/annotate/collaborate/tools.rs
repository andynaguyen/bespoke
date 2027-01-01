use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use base64::Engine as _;
use serde_json::{Value, json};

use super::find::{self, Query};
use super::hub::{Ending, Message, Phase};
use super::outline::{Highlight, Outline};
use super::permissions::Wanted;
use super::{HUB, agent_color, ax, control};
use crate::annotate::screens::Rect;

/// MCP clients give up on a call after about a minute.
pub(super) const CALL_LIMIT: Duration = Duration::from_secs(50);
const DEFAULT_WAIT: u64 = 45;
const MAX_WAIT: u64 = 45;
/// How long `wait_for_user` listens when the agent already has words it hasn't answered. Agents
/// queue it behind a `show` that waits, and a full wait there would hold back their answer. It
/// isn't zero, because people pause in the middle of a request.
const UNANSWERED_WAIT: Duration = Duration::from_secs(3);
const PICTURE_LIMIT: Duration = Duration::from_secs(1);
const STALE: Duration = Duration::from_secs(8);

pub fn list() -> Vec<Value> {
    let hints = json!({"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false});
    let tool = |name: &str, title: &str, description: &str, schema: Value| {
        json!({
            "name": name,
            "title": title,
            "description": description,
            "inputSchema": schema,
            "annotations": hints,
        })
    };
    vec![
        tool(
            "start_collaboration",
            "Start collaborating",
            "Collaborate with the user on their screen: show them something, like a feature you just built, while they talk back. Use it when they ask to collaborate, or to be walked through something, with Bespoke. They see your captions beside the interface and answer by talking and drawing. When you have something to show, open it first, so it's in front. When they only ask to start a session, open nothing: start on the screen they have, and ask what they want to look at. Waits for them to press Start.",
            json!({
                "type": "object",
                "properties": {
                    "title": {"type": "string", "description": "What you'll show, in a few words, like `Discount codes at checkout`."},
                    "agent": {"type": "string", "description": "Your name, like `Claude`, `Codex` or `Gemini`. The bar shows your logo for it."},
                    "app": {"type": "string", "description": "The app to point in, like `Google Chrome`. Defaults to the app in front at each `show`."}
                },
                "required": ["title"]
            }),
        ),
        tool(
            "show",
            "Show caption",
            "Put up one caption, replacing the last one, with a mark on the element it's about. Returns what the user has said or drawn since your last call. With `wait`, gives them that long to answer first.",
            json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string", "description": "One or two short sentences. They read this while looking at the interface, so keep it under 160 characters."},
                    "target": {
                        "type": "object",
                        "description": "The element to point at. `id` is the surest.",
                        "properties": {
                            "id": {"type": "string", "description": "Its DOM id, or its accessibility identifier in a native app."},
                            "text": {"type": "string", "description": "Its visible text or accessible name."},
                            "role": {"type": "string", "description": "Narrows `text`, like `button`, `link`, `text field` or `heading`."},
                            "rect": {
                                "type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4,
                                "description": "Where it is, as [x, y, width, height] in screen points from the top left of the main display. For when the element can't be found. In a page: x = screenX + rect.left, y = screenY + outerHeight - innerHeight + rect.top. Add the width of a browser sidebar to x."
                            },
                            "mark": {
                                "type": "string", "enum": Outline::NAMES,
                                "description": "How to mark it, in your color. `ring` (default) puts a box around it. `circle` draws around it by hand, for the one thing to look at, like a wrong total. `underline` draws a line under it, for words."
                            }
                        }
                    },
                    "step": {"type": "string", "description": "Where you are, like `2 of 5`."},
                    "wait": {"type": "number", "minimum": 0, "maximum": MAX_WAIT, "description": "Seconds to give them to read and answer. Returns as soon as they do. Allow about 1 second for every 3 words."}
                },
                "required": ["text"]
            }),
        ),
        tool(
            "wait_for_user",
            "Wait for user",
            "Wait for the user to say or draw something. Returns as soon as they finish a sentence, with a picture of each mark. Returns nothing when they stay quiet for the whole time. Then go on with the next caption, or wait again if you asked them something. When you haven't answered their last words with `show`, it listens for only 3 seconds.",
            json!({
                "type": "object",
                "properties": {
                    "seconds": {"type": "number", "minimum": 0, "maximum": MAX_WAIT, "description": format!("How long to wait (default {DEFAULT_WAIT}).")}
                }
            }),
        ),
        tool(
            "end_collaboration",
            "End collaboration",
            "Take the captions down and stop listening. Call it when you're done, so the user's microphone closes.",
            json!({"type": "object", "properties": {}}),
        ),
    ]
}

pub async fn call(name: &str, arguments: &Value, local: bool) -> Option<Result<Vec<Value>>> {
    Some(match name {
        "start_collaboration" => start(arguments, local).await,
        "show" => show(arguments).await,
        "wait_for_user" => wait_for_user(arguments).await,
        "end_collaboration" => end().await,
        _ => return None,
    })
}

async fn start(arguments: &Value, local: bool) -> Result<Vec<Value>> {
    let title = string(arguments, "title").ok_or_else(|| anyhow!("Pass a `title`."))?;
    let agent = string(arguments, "agent").unwrap_or_else(|| "Your agent".into());
    let session = super::invite(&title, &agent, string(arguments, "app"), local)
        .map_err(|why| anyhow!(why))?;
    match HUB.answer(session, Instant::now() + CALL_LIMIT).await {
        Phase::Live => Ok(vec![text(started())]),
        Phase::Invited => Ok(vec![text(
            "They haven't answered yet. The invitation is still up. Call start_collaboration \
             again with the same title to keep waiting."
                .into(),
        )]),
        Phase::Idle => Ok(vec![text(match HUB.lock().ending {
            Some(Ending::Declined) => "They pressed Not Now. Don't ask again unless they \
                                       bring it up."
                .into(),
            _ => "The invitation went away without an answer.".into(),
        })]),
    }
}

fn started() -> String {
    let mut out =
        "They pressed Start. They read your captions and can't hear you. Put up the first \
                   one with `show`."
            .to_owned();
    out.push_str(&format!(
        " Your cursor and marks are {}, and their ink is red.",
        agent_color()
    ));
    if !crate::ui::platform::microphone_granted() {
        out.push_str(
            " Bespoke has no Microphone permission yet, so their words may not reach you.",
        );
    }
    if HUB.snapshot().muted {
        out.push_str(
            " They start muted, so you can't hear them until they unmute. They can still draw.",
        );
    }
    if !crate::ui::platform::accessibility_granted() {
        out.push_str(
            " Bespoke has no Accessibility permission, so point with `rect`: ids and text \
             won't be found.",
        );
    }
    if !crate::annotate::capture::screen_capture_granted() {
        out.push_str(
            " Bespoke has no Screen Recording permission, so marks come without pictures.",
        );
    }
    out
}

async fn show(arguments: &Value) -> Result<Vec<Value>> {
    let caption =
        string(arguments, "text").ok_or_else(|| anyhow!("Pass the caption as `text`."))?;
    let step = string(arguments, "step");
    let target = arguments.get("target").unwrap_or(&Value::Null);
    let rect = rect(target)?;
    let highlight = Highlight {
        outline: outline(target)?,
        color: agent_color(),
    };
    let query = Query {
        id: string(target, "id").map(|id| id.trim_start_matches('#').to_owned()),
        text: string(target, "text"),
        role: string(target, "role"),
    };
    if query.is_empty() && query.role.is_some() {
        bail!("`role` narrows `text`. Pass `text` or `id` with it.");
    }
    if target.get("mark").is_some_and(|mark| !mark.is_null()) && query.is_empty() && rect.is_none()
    {
        bail!("`mark` needs an element. Pass its `id`, `text` or `rect` with it.");
    }
    let live = {
        let state = HUB.lock();
        (state.phase == Phase::Live).then(|| (state.session, state.app.clone()))
    };
    let Some((session, app)) = live else {
        return over().await;
    };
    let found = if query.is_empty() {
        None
    } else {
        let query = query.clone();
        Some(crate::runtime::spawn_blocking(move || look_up(app.as_deref(), &query)).await?)
    };
    let ring = match &found {
        Some(Ok(found)) => found.frame.or(rect),
        _ => rect,
    };
    let Some(number) = HUB.caption(session, &caption, step, highlight, ring) else {
        return over().await;
    };
    let report = match (found, rect) {
        (Some(Ok(found)), _) => {
            super::follow(session, number, found.followed, found.app, query);
            format!("Caption {number} is up, beside the {}.", found.name)
        }
        (Some(Err(why)), Some(_)) => {
            format!("Caption {number} is up, beside the rect you gave. {why}")
        }
        (Some(Err(why)), None) => {
            format!("Caption {number} is up without a mark. {why}")
        }
        (None, Some(_)) => format!("Caption {number} is up, beside the rect you gave."),
        (None, None) => format!("Caption {number} is up."),
    };
    let wait = seconds(arguments, "wait").unwrap_or(Duration::ZERO);
    // The agent may change the page as soon as this returns, so the picture comes first.
    // One that takes longer could show the page after that change, so it isn't kept.
    let pictured = async {
        let photo = crate::runtime::spawn_blocking(move || super::photograph(session));
        if let Ok(Ok(Some(photo))) = tokio::time::timeout(PICTURE_LIMIT, photo).await {
            crate::runtime::spawn_blocking(move || super::picture_caption(session, number, photo));
        }
    };
    let (answered, _) = tokio::join!(answer(session, wait), pictured);
    let mut content = vec![text(report)];
    content.extend(answered);
    Ok(content)
}

struct Target {
    app: Wanted,
    followed: ax::Followed,
    frame: Option<Rect>,
    name: String,
}

fn look_up(app: Option<&str>, query: &Query) -> Result<Target, String> {
    let app = ax::running_app(app)?;
    if control::is_blocked(&app) {
        return Err(control::blocked(&app.name));
    }
    let found = ax::find(&app, query)?;
    let followed = ax::Followed::new(found.node);
    Ok(Target {
        app,
        frame: followed.visible_frame().ok().flatten(),
        followed,
        name: find::role_and_id(&found.element),
    })
}

async fn wait_for_user(arguments: &Value) -> Result<Vec<Value>> {
    let Some(session) = HUB.live_session() else {
        return over().await;
    };
    let unanswered = HUB.release(session);
    let wait = patience(arguments, unanswered);
    let content = answer(session, wait).await;
    if !content.is_empty() {
        return Ok(content);
    }
    let mut quiet = format!("They stayed quiet for {} s.", wait.as_secs());
    if unanswered {
        quiet.push_str(
            " You haven't answered what they said before that. Answer with `show` now, or call \
             wait_for_user again if they asked you to wait.",
        );
    }
    if HUB.snapshot().muted {
        quiet.push_str(" They're muted, so you can't hear them until they unmute.");
    }
    Ok(vec![text(quiet)])
}

fn patience(arguments: &Value, unanswered: bool) -> Duration {
    let asked = seconds(arguments, "seconds").unwrap_or(Duration::from_secs(DEFAULT_WAIT));
    if unanswered {
        asked.min(UNANSWERED_WAIT)
    } else {
        asked
    }
}

async fn end() -> Result<Vec<Value>> {
    if HUB.lock().phase == Phase::Idle {
        return over().await;
    }
    super::end(Ending::Agent);
    let mut content = vec![text(
        "The Collaborate session is over and the microphone is closed.".into(),
    )];
    content.extend(last_words().await.iter().flat_map(report));
    Ok(content)
}

async fn last_words() -> Vec<Message> {
    let session = HUB.lock().session;
    let now = Instant::now();
    HUB.next_messages(session, now, now + CALL_LIMIT).await
}

async fn answer(session: u64, wait: Duration) -> Vec<Value> {
    let now = Instant::now();
    let late = if wait.is_zero() {
        now
    } else {
        now + CALL_LIMIT
    };
    let messages = HUB.next_messages(session, now + wait, late).await;
    let mut content: Vec<Value> = messages.iter().flat_map(report).collect();
    let state = HUB.lock();
    if !state.is_live(session) {
        content.push(text(ending(state.ending).into()));
    } else if state.speaking {
        content.push(text(
            "They're speaking now. Call wait_for_user to hear the rest.".into(),
        ));
    }
    content
}

pub(super) async fn over() -> Result<Vec<Value>> {
    let (phase, why) = {
        let state = HUB.lock();
        (state.phase, state.ending)
    };
    let Some(why) = why else {
        if phase == Phase::Invited {
            bail!("They haven't pressed Start yet. Call start_collaboration again to wait for it.");
        }
        bail!("No Collaborate session is running. Call start_collaboration first.");
    };
    let mut content: Vec<Value> = last_words().await.iter().flat_map(report).collect();
    content.push(text(ending(Some(why)).into()));
    Ok(content)
}

fn ending(ending: Option<Ending>) -> &'static str {
    match ending {
        Some(Ending::User) => {
            "They ended the Collaborate session. Stop showing captions, and do what they asked for in it."
        }
        Some(Ending::Declined) => "They pressed Not Now, so no Collaborate session is running.",
        Some(Ending::Agent) => "You ended the Collaborate session.",
        Some(Ending::Timeout) | None => {
            "The Collaborate session closed after going unused. Call start_collaboration to begin again."
        }
    }
}

pub(super) fn report(message: &Message) -> Vec<Value> {
    let Message {
        said,
        during,
        at,
        lost,
    } = message;
    let mut line = String::from("The user");
    if at.elapsed() >= STALE {
        line.push_str(&format!(", {} seconds ago", at.elapsed().as_secs()));
    }
    if let Some((number, caption)) = during {
        line.push_str(&format!(", on caption {number} (\"{caption}\")"));
    }
    if let Some(why) = lost {
        line.push_str(&format!(
            " said something Bespoke couldn't transcribe ({why}). Ask them to say it again."
        ));
        return vec![text(line)];
    }
    line.push_str(match said.text.as_str() {
        "" => " drew on the screen without a word.",
        _ => ": ",
    });
    if !said.text.is_empty() {
        line.push_str(&format!("\"{}\"", said.text));
    }
    for (i, mark) in said.marks.iter().enumerate() {
        line.push_str(&format!("\n[{}] They {}.", i + 1, mark.description));
    }
    let mut content = vec![text(line)];
    for (i, mark) in said.marks.iter().enumerate() {
        let Some(png) = &mark.png else { continue };
        content.push(text(format!("[{}], in red:", i + 1)));
        content.push(json!({
            "type": "image",
            "data": base64::engine::general_purpose::STANDARD.encode(png),
            "mimeType": "image/png",
        }));
    }
    content
}

pub(super) fn text(text: String) -> Value {
    json!({"type": "text", "text": text})
}

pub(super) fn string(arguments: &Value, key: &str) -> Option<String> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn seconds(arguments: &Value, key: &str) -> Option<Duration> {
    arguments
        .get(key)
        .and_then(Value::as_f64)
        .filter(|seconds| seconds.is_finite())
        .map(|seconds| Duration::from_secs_f64(seconds.clamp(0.0, MAX_WAIT as f64)))
}

fn rect(target: &Value) -> Result<Option<Rect>> {
    let Some(value) = target.get("rect").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let numbers: Vec<f64> = value
        .as_array()
        .map(|list| list.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default();
    match numbers[..] {
        [x, y, w, h] if w > 0.0 && h > 0.0 => Ok(Some([x, y, w, h])),
        _ => bail!("`rect` is [x, y, width, height] in screen points, with a size above 0."),
    }
}

fn outline(target: &Value) -> Result<Outline> {
    let Some(value) = target.get("mark").filter(|value| !value.is_null()) else {
        return Ok(Outline::default());
    };
    value
        .as_str()
        .and_then(Outline::named)
        .ok_or_else(|| anyhow!("`mark` is one of {}.", Outline::NAMES.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::super::compose::{Said, SeenMark};
    use super::*;

    fn message(text: &str, marks: &[(&str, Option<Vec<u8>>)]) -> Message {
        Message {
            said: Said {
                t0: 0,
                text: text.into(),
                text_with_session_numbers: String::new(),
                marks: marks
                    .iter()
                    .map(|(description, png)| SeenMark {
                        description: (*description).into(),
                        png: png.clone(),
                        ..SeenMark::default()
                    })
                    .collect(),
            },
            during: Some((2, "The discount field".into())),
            at: Instant::now(),
            lost: None,
        }
    }

    #[test]
    fn a_message_reads_as_words_then_marks_then_pictures() {
        let content = report(&message(
            "Collapse this, [1] move it here. [2]",
            &[
                ("circled the field", Some(vec![1, 2, 3])),
                ("drew an arrow", None),
            ],
        ));
        assert_eq!(
            content[0]["text"],
            "The user, on caption 2 (\"The discount field\"): \"Collapse this, [1] move it \
             here. [2]\"\n[1] They circled the field.\n[2] They drew an arrow."
        );
        assert_eq!(content[1]["text"], "[1], in red:");
        assert_eq!(content[2]["data"], "AQID");
        assert_eq!(content.len(), 3);
    }

    #[test]
    fn marks_can_come_without_words() {
        let content = report(&message("", &[("circled the field", None)]));
        assert_eq!(
            content[0]["text"],
            "The user, on caption 2 (\"The discount field\") drew on the screen without a \
             word.\n[1] They circled the field."
        );
    }

    #[test]
    fn words_without_a_transcript_are_reported() {
        let mut lost = message("", &[]);
        lost.lost = Some("no speech model".into());
        let content = report(&lost);
        let line = content[0]["text"].as_str().unwrap();
        assert!(line.contains("say it again"), "{line}");
        assert!(line.contains("no speech model"), "{line}");
    }

    #[test]
    fn a_rect_needs_four_numbers_and_a_size() {
        assert_eq!(rect(&json!({})).unwrap(), None);
        assert_eq!(
            rect(&json!({"rect": [1, 2.5, 3, 4]})).unwrap(),
            Some([1.0, 2.5, 3.0, 4.0])
        );
        assert!(rect(&json!({"rect": [1, 2, 3]})).is_err());
        assert!(rect(&json!({"rect": [1, 2, 0, 4]})).is_err());
    }

    #[test]
    fn a_target_has_a_ring_unless_it_asks_for_ink() {
        assert_eq!(outline(&Value::Null).unwrap(), Outline::Ring);
        assert_eq!(outline(&json!({"id": "total"})).unwrap(), Outline::Ring);
        assert_eq!(
            outline(&json!({"mark": "circle"})).unwrap(),
            Outline::Circle
        );
        for wrong in [json!("arrow"), json!(1)] {
            let error = outline(&json!({"mark": wrong})).unwrap_err().to_string();
            assert_eq!(error, "`mark` is one of ring, circle, underline.");
        }
    }

    #[test]
    fn a_wait_is_short_while_their_words_have_no_answer() {
        let default = Duration::from_secs(DEFAULT_WAIT);
        assert_eq!(patience(&json!({}), false), default);
        assert_eq!(patience(&json!({}), true), UNANSWERED_WAIT);
        assert_eq!(patience(&json!({"seconds": 30}), true), UNANSWERED_WAIT);
        assert_eq!(
            patience(&json!({"seconds": 1}), true),
            Duration::from_secs(1),
            "never longer than asked"
        );
    }

    #[test]
    fn waits_stay_under_a_client_timeout() {
        let wait = |value: Value| seconds(&json!({"wait": value}), "wait");
        assert_eq!(wait(json!(900)), Some(Duration::from_secs(MAX_WAIT)));
        assert_eq!(wait(json!(-1)), Some(Duration::ZERO));
        assert_eq!(wait(json!("5")), None);
    }
}
