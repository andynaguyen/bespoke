//! Lets the agent of a walkthrough use the apps it shows, with Control Apps on
//! (`annotate/cua.rs`). The driver runs only while the walkthrough does, and these limits hold
//! for every call:
//!
//! - The user allows each app on the bar first. Bespoke itself is never one, or an agent could
//!   press Allow.
//! - Input waits for the user. Something they said or drew goes to the agent before it acts, and
//!   it can't act again until it answers. It can't act in an app they're clicking or typing in.
//! - Input goes only to a window that still shows what the agent last read there.
//! - Only the arguments listed here reach the driver, so an agent can't pick another window or
//!   use the driver's other tools.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail, ensure};
use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use super::tools::{over, report, string, text};
use super::{HUB, Interruption, Permit, Phase, ax};
use crate::annotate::cua::{self, driver::Answer, driver::Driver};

/// MCP clients give up on a call after about a minute.
const LONGEST: Duration = Duration::from_secs(50);
/// How long the user's hands must be off an app before the agent uses it.
const QUIET: Duration = Duration::from_millis(1_500);
const WAIT_FOR_QUIET: Duration = Duration::from_secs(8);
const SMALLEST_WINDOW: f64 = 100.0;

struct Running {
    session: u64,
    driver: Driver,
    /// The window last read in each app, by pid. Input goes to that one.
    windows: HashMap<i32, Window>,
    /// When the driver last sent input, which macOS can count as the user's.
    acted: Option<Instant>,
}

fn running() -> &'static Mutex<Option<Running>> {
    static RUNNING: OnceLock<Mutex<Option<Running>>> = OnceLock::new();
    RUNNING.get_or_init(Mutex::default)
}

/// Stops the driver. A call in progress returns when the walkthrough ends, so this can wait for
/// it.
pub fn stop() {
    crate::runtime::spawn(async {
        running().lock().await.take();
    });
}

#[derive(Clone, Debug, PartialEq)]
struct Window {
    id: i64,
    /// A browser names its tab here, so this changes when the user goes to another one.
    title: String,
}

struct Tool {
    name: &'static str,
    title: &'static str,
    /// The driver's name for it.
    driver: &'static str,
    description: &'static str,
    arguments: fn() -> Vec<Argument>,
}

/// An argument's name, the driver's name for it, its schema, and whether it's required.
type Argument = (&'static str, &'static str, Value, bool);

const READ: &str = "read_app";

fn element() -> Value {
    json!({"type": "string", "description": "An element from the newest read_app of this app: its snapshot_id, a colon and the number in brackets, like `s00000001:12`."})
}

fn point(axis: &str) -> Value {
    json!({"type": "number", "description": format!("{axis} in pixels of read_app's picture. For what has no element.")})
}

const TOOLS: [Tool; 6] = [
    Tool {
        name: READ,
        title: "Read app",
        driver: "get_window_state",
        description: "Look at an app's front window during a walkthrough: its elements, numbered, and a picture. The user allows each app first. Call it before you click or type, and again after, to see what changed.",
        arguments: || {
            vec![(
                "query",
                "query",
                json!({"type": "string", "description": "Return only the elements with this text. `a|b` finds either."}),
                false,
            )]
        },
    },
    Tool {
        name: "click",
        title: "Click",
        driver: "click",
        description: "Click in an app during a walkthrough, without moving the user's pointer. Pass `element`, or `x` and `y`. If the user spoke first, it returns what they said and doesn't click.",
        arguments: || {
            vec![
                ("element", "element_token", element(), false),
                ("x", "x", point("Across"), false),
                ("y", "y", point("Down"), false),
                (
                    "button",
                    "button",
                    json!({"type": "string", "enum": ["left", "right"]}),
                    false,
                ),
                (
                    "count",
                    "count",
                    json!({"type": "integer", "minimum": 1, "maximum": 3, "description": "2 for a double click."}),
                    false,
                ),
            ]
        },
    },
    Tool {
        name: "type_text",
        title: "Type text",
        driver: "type_text",
        description: "Type into an app during a walkthrough, at `element` or in the field that has focus. If the user spoke first, it returns what they said and doesn't type.",
        arguments: || {
            vec![
                ("text", "text", json!({"type": "string"}), true),
                ("element", "element_token", element(), false),
            ]
        },
    },
    Tool {
        name: "set_value",
        title: "Set value",
        driver: "set_value",
        description: "Replace what a field holds, or choose an option of a menu by its title, in an app during a walkthrough.",
        arguments: || {
            vec![
                ("element", "element_token", element(), true),
                ("value", "value", json!({"type": "string"}), true),
            ]
        },
    },
    Tool {
        name: "press_key",
        title: "Press key",
        driver: "press_key",
        description: "Press a key or a shortcut in an app during a walkthrough.",
        arguments: || {
            vec![
                (
                    "key",
                    "key",
                    json!({"type": "string", "description": "Like `return`, `escape`, `down` or `cmd+f`."}),
                    true,
                ),
                ("element", "element_token", element(), false),
            ]
        },
    },
    Tool {
        name: "scroll",
        title: "Scroll",
        driver: "scroll",
        description: "Scroll in an app during a walkthrough, at `element` or at `x` and `y`.",
        arguments: || {
            vec![
                (
                    "direction",
                    "direction",
                    json!({"type": "string", "enum": ["up", "down", "left", "right"]}),
                    true,
                ),
                ("element", "element_token", element(), false),
                ("x", "x", point("Across"), false),
                ("y", "y", point("Down"), false),
                (
                    "amount",
                    "amount",
                    json!({"type": "integer", "minimum": 1, "maximum": 20, "description": "Notches of the wheel (default 3)."}),
                    false,
                ),
            ]
        },
    },
];

/// The tools an agent on this Mac gets, while Control Apps is on and downloaded.
pub fn list() -> Vec<Value> {
    if cua::ready().is_none() {
        return Vec::new();
    }
    TOOLS.iter().map(describe).collect()
}

fn describe(tool: &Tool) -> Value {
    let mut properties = Map::new();
    let mut required = vec!["app"];
    properties.insert(
        "app".into(),
        json!({"type": "string", "description": "The app's name, like `Safari`. It has to be running."}),
    );
    for (name, _, schema, needed) in (tool.arguments)() {
        properties.insert(name.into(), schema);
        if needed {
            required.push(name);
        }
    }
    json!({
        "name": tool.name,
        "title": tool.title,
        "description": tool.description,
        "inputSchema": {"type": "object", "properties": properties, "required": required},
        "annotations": {
            "readOnlyHint": tool.name == READ,
            "destructiveHint": tool.name != READ,
            "openWorldHint": true,
        },
    })
}

/// Runs one of these tools, or returns `None` when `name` isn't one. `local` is whether the
/// agent connected from this Mac.
pub async fn call(name: &str, arguments: &Value, local: bool) -> Option<Result<Vec<Value>>> {
    let tool = TOOLS.iter().find(|tool| tool.name == name)?;
    Some(if local {
        run(tool, arguments).await
    } else {
        Err(anyhow!(
            "Only an agent on the Mac that runs Bespoke can use its apps."
        ))
    })
}

async fn run(tool: &Tool, arguments: &Value) -> Result<Vec<Value>> {
    let Some((binary, state)) = cua::ready() else {
        bail!(
            "Control Apps is off. The user can turn it on, on Bespoke's MCP page. Until then, ask \
             them to click."
        );
    };
    let app = string(arguments, "app").ok_or_else(|| anyhow!("Pass the `app`."))?;
    let passed = pass(tool, arguments)?;
    let session = {
        let state = HUB.lock();
        if state.phase != Phase::Live {
            drop(state);
            return over();
        }
        state.session
    };
    let (pid, app) = crate::runtime::spawn_blocking(move || ax::running_app(Some(&app)))
        .await?
        .map_err(|why| anyhow!(why))?;
    ensure!(!is_bespoke(pid), "Bespoke can't be controlled.");
    match HUB
        .permit(session, pid, &app, Instant::now() + LONGEST)
        .await
    {
        Permit::Allowed => {}
        Permit::Refused => bail!(
            "They don't want you to use {app}. Don't ask again unless they bring it up. Ask them \
             to do this step, or go on without it."
        ),
        Permit::Waiting => {
            return Ok(vec![text(format!(
                "They haven't answered whether you may use {app}. The question is still on the \
                 bar. Call {} again to keep waiting.",
                tool.name
            ))]);
        }
        Permit::Over => return over(),
    }

    let mut running = tokio::select! {
        running = running().lock() => running,
        () = HUB.done(session) => return over(),
    };
    let acting = tool.name != READ;
    if acting && let Some(said) = heard_first(tool).await {
        return Ok(said);
    }
    if running.as_ref().is_none_or(|it| it.session != session) {
        *running = Some(Running {
            session,
            driver: Driver::start(&binary, &state).await?,
            windows: HashMap::new(),
            acted: None,
        });
    }
    let Some(it) = running.as_mut() else {
        return over();
    };
    if acting && !quiet(pid, it.acted).await {
        bail!(
            "They're using {app} right now, so nothing was sent. Wait for them, then call \
             read_app again, because it may have changed."
        );
    }
    let outcome = tokio::select! {
        outcome = it.send(tool, pid, &app, passed) => Some(outcome),
        () = HUB.done(session) => None,
    };
    let answer = match outcome {
        Some(Ok(answer)) => answer,
        // A driver that failed or was cut off mid-answer can't be asked again.
        Some(Err(error)) => {
            *running = None;
            return Err(error);
        }
        None => {
            *running = None;
            drop(running);
            return over();
        }
    };
    drop(running);
    let words: Vec<&str> = answer
        .content
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect();
    if answer.failed {
        bail!("{}", words.join("\n"));
    }
    Ok(answer.content)
}

/// Whether `pid` is Bespoke, this copy or another.
fn is_bespoke(pid: i32) -> bool {
    pid == std::process::id() as i32
        || NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
            .and_then(|app| app.bundleIdentifier())
            .is_some_and(|id| id.to_string() == crate::app_handle::APP_IDENTIFIER)
}

/// The driver's arguments, from the ones the agent passed. Leaves out what isn't listed.
fn pass(tool: &Tool, arguments: &Value) -> Result<Map<String, Value>> {
    let mut passed = Map::new();
    for (name, driver, _, needed) in (tool.arguments)() {
        match arguments.get(name).filter(|value| !value.is_null()) {
            Some(value) => {
                passed.insert(driver.into(), value.clone());
            }
            None => ensure!(!needed, "Pass `{name}`."),
        }
    }
    let at_point = passed.contains_key("x") && passed.contains_key("y");
    ensure!(
        tool.name != "click" || at_point || passed.contains_key("element_token"),
        "Pass an `element`, or `x` and `y`."
    );
    Ok(passed)
}

/// What the user said or drew that the agent hasn't heard. Lets them finish a sentence.
async fn heard_first(tool: &Tool) -> Option<Vec<Value>> {
    let now = Instant::now();
    let messages = match HUB.interruption(now + LONGEST).await {
        Interruption::None => return None,
        Interruption::Said(messages) => messages,
        Interruption::Unanswered => {
            return Some(vec![text(format!(
                "{} did nothing. They said something, and you haven't answered. Answer with \
                 `show`, or call `wait_for_user`, before you go on.",
                tool.name
            ))]);
        }
    };
    let mut content = vec![text(format!(
        "{} did nothing, because they said something first. Answer with \
         `show` before you go on.",
        tool.name
    ))];
    content.extend(messages.iter().flat_map(report));
    Some(content)
}

impl Running {
    async fn send(
        &mut self,
        tool: &Tool,
        pid: i32,
        app: &str,
        mut arguments: Map<String, Value>,
    ) -> Result<Answer> {
        let window = if tool.name == READ {
            let window = self.front_window(pid, app).await?;
            self.windows.insert(pid, window.clone());
            window
        } else {
            let shown = self.front_window(pid, app).await?;
            match self.windows.get(&pid) {
                Some(window) if *window == shown => shown,
                Some(_) => {
                    return Ok(refuse(format!(
                        "{app} shows something else now, so nothing was sent. Call read_app \
                         again."
                    )));
                }
                None => {
                    return Ok(refuse(format!(
                        "Call read_app on {app} first, to see what's there."
                    )));
                }
            }
        };
        arguments.insert("pid".into(), pid.into());
        arguments.insert("window_id".into(), window.id.into());
        arguments.insert("session".into(), "walkthrough".into());
        let mut answer = self
            .driver
            .call(tool.driver, Value::Object(arguments.clone()))
            .await?;
        // Browsers drop background scrolling. In an app that's in front already, input the usual
        // way takes no focus from anyone.
        if answer.refusal() == Some("background_unavailable")
            && tool.driver != "set_value"
            && front_pid() == Some(pid)
        {
            arguments.insert("delivery_mode".into(), "foreground".into());
            answer = self
                .driver
                .call(tool.driver, Value::Object(arguments))
                .await?;
        }
        if tool.name != READ {
            self.acted = Some(Instant::now());
        }
        Ok(answer)
    }

    async fn front_window(&mut self, pid: i32, app: &str) -> Result<Window> {
        let listed = self
            .driver
            .call("list_windows", json!({"pid": pid, "on_screen_only": true}))
            .await?;
        front_window(&listed.structured["windows"])
            .ok_or_else(|| anyhow!("{app} has no window open on this screen"))
    }
}

/// The window in front that isn't a menu, a tooltip or a small panel.
fn front_window(windows: &Value) -> Option<Window> {
    let window = windows
        .as_array()?
        .iter()
        .filter(|window| {
            let size = |side: &str| window["bounds"][side].as_f64().unwrap_or_default();
            window["layer"] == 0
                && size("width") >= SMALLEST_WINDOW
                && size("height") >= SMALLEST_WINDOW
        })
        .max_by_key(|window| window["z_index"].as_i64())?;
    Some(Window {
        id: window["window_id"].as_i64()?,
        title: window["title"].as_str().unwrap_or_default().to_owned(),
    })
}

fn refuse(why: String) -> Answer {
    Answer {
        content: vec![text(why)],
        failed: true,
        ..Answer::default()
    }
}

fn front_pid() -> Option<i32> {
    NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .map(|app| app.processIdentifier())
}

/// Waits until the user's hands are off the app `pid`. `false` when they keep using it. An app
/// that isn't in front has nobody typing in it.
async fn quiet(pid: i32, acted: Option<Instant>) -> bool {
    let until = Instant::now() + WAIT_FOR_QUIET;
    loop {
        let since_ours = acted.map(|at| at.elapsed());
        if front_pid() != Some(pid) || hands_off(last_input(), since_ours) {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Whether the last input was long enough ago, or was the driver's own.
fn hands_off(since_input: Duration, since_ours: Option<Duration>) -> bool {
    const SLACK: Duration = Duration::from_millis(50);
    since_input >= QUIET || since_ours.is_some_and(|ours| since_input + SLACK >= ours)
}

/// How long ago someone last clicked, typed or scrolled. Moving the pointer and holding ⇧ don't
/// count, because that's how they draw.
fn last_input() -> Duration {
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(state: i32, event: u32) -> f64;
    }
    const HARDWARE: i32 = 1;
    const LEFT_DOWN: u32 = 1;
    const RIGHT_DOWN: u32 = 3;
    const KEY_DOWN: u32 = 10;
    const SCROLL: u32 = 22;
    [LEFT_DOWN, RIGHT_DOWN, KEY_DOWN, SCROLL]
        .into_iter()
        // SAFETY: takes two plain numbers and returns one.
        .map(|event| unsafe { CGEventSourceSecondsSinceLastEventType(HARDWARE, event) })
        .filter_map(|seconds| Duration::try_from_secs_f64(seconds).ok())
        .min()
        .unwrap_or(Duration::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str) -> &'static Tool {
        TOOLS.iter().find(|tool| tool.name == name).unwrap()
    }

    #[test]
    fn only_listed_arguments_reach_the_driver() {
        let passed = pass(
            tool("click"),
            &json!({"app": "Safari", "element": "s1:2", "pid": 1, "window_id": 9,
                "scope": "desktop", "delivery_mode": "foreground"}),
        )
        .unwrap();
        assert_eq!(Value::Object(passed), json!({"element_token": "s1:2"}));
    }

    #[test]
    fn a_click_needs_a_place() {
        let click = |arguments| pass(tool("click"), &arguments).is_ok();
        assert!(!click(json!({"app": "Safari"})));
        assert!(!click(json!({"x": 4})));
        assert!(click(json!({"x": 4, "y": 5})));
        assert!(pass(tool("type_text"), &json!({"element": "s1:2"})).is_err());
    }

    #[test]
    fn the_front_window_is_a_real_one() {
        let window = |id: i64, layer: i64, side: f64, z: i64| {
            json!({"window_id": id, "layer": layer, "z_index": z,
                "bounds": {"width": side, "height": side}})
        };
        let windows = json!([
            window(1, 0, 900.0, 2),
            window(2, 0, 700.0, 5),
            window(3, 0, 64.0, 8),
            window(4, 101, 300.0, 9),
        ]);
        assert_eq!(front_window(&windows).map(|window| window.id), Some(2));
        assert_eq!(front_window(&json!([])), None);
    }

    #[test]
    fn the_agent_waits_for_hands_but_not_for_itself() {
        let ms = Duration::from_millis;
        assert!(!hands_off(ms(200), None));
        assert!(hands_off(ms(1_600), None));
        // The driver's own click, then a key the user pressed after it.
        assert!(hands_off(ms(300), Some(ms(310))));
        assert!(!hands_off(ms(100), Some(ms(900))));
    }

    #[tokio::test]
    async fn another_machine_cannot_use_apps() {
        let answer = call("click", &json!({"app": "Finder"}), false).await;
        let error = answer.unwrap().unwrap_err().to_string();
        assert!(error.contains("on the Mac"), "{error}");
        assert!(call("show", &json!({}), true).await.is_none());
    }
}
