//! Lets the agent of a Collaborate session use the apps it shows, with Control Apps on
//! (`annotate/cua.rs`). The driver runs only while the session does, and these limits hold
//! for every call:
//!
//! - The user allows each app on the bar first, unless Allowed Apps on the MCP page has a rule for
//!   it (`rules`). The invitation lists the apps they always allow, so pressing Start agrees to
//!   those. One they never allow is refused without a question. Bespoke itself is always refused,
//!   or an agent could press Allow.
//! - Input waits for the user. Something they said or drew goes to the agent before it acts, and
//!   it can't act again until it answers. It can't act in an app they're clicking or typing in.
//!   `objection` checks all of this once more right before anything is sent.
//! - Input goes only to a window that still shows what the agent last read there.
//! - Only the arguments listed here reach the driver, so an agent can't pick another window or
//!   use the driver's other tools.

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use objc2_app_kit::NSWorkspace;
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use super::hub::{Interruption, Objection, Permit, Phase};
use super::permissions::{Decision, Wanted};
use super::tools::{over, report, string, text};
use super::{HUB, ax};
use crate::annotate::cua::{self, driver::Answer, driver::Driver};
use crate::app_handle::{APP_IDENTIFIER, AppHandle};
use crate::settings::{self, AppAccess, AppRule, AppSettings, get_settings};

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
}

fn running() -> &'static Mutex<Option<Running>> {
    static RUNNING: OnceLock<Mutex<Option<Running>>> = OnceLock::new();
    RUNNING.get_or_init(Mutex::default)
}

/// Stops the driver, once a call in progress returns. The end of the session cuts one short.
pub async fn stop() {
    running().lock().await.take();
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
        description: "Look at an app's front window during a Collaborate session: its elements, numbered, and a picture. The user allows each app first. Call it before you click or type, and again after, to see what changed.",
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
        description: "Click in an app during a Collaborate session, without moving the user's pointer. Pass `element`, or `x` and `y`. If the user spoke first, it returns what they said and doesn't click.",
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
        description: "Type into an app during a Collaborate session, at `element` or in the field that has focus. If the user spoke first, it returns what they said and doesn't type.",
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
        description: "Replace what a field holds, or choose an option of a menu by its title, in an app during a Collaborate session.",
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
        description: "Press a key or a shortcut in an app during a Collaborate session.",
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
        description: "Scroll in an app during a Collaborate session, at `element` or at `x` and `y`.",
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
    let live = {
        let state = HUB.lock();
        (state.phase == Phase::Live).then_some(state.session)
    };
    let Some(session) = live else {
        return over().await;
    };
    let wanted = crate::runtime::spawn_blocking(move || ax::running_app(Some(&app)))
        .await?
        .map_err(|why| anyhow!(why))?;
    let app = &wanted.name;
    ensure!(!is_bespoke(&wanted), "Bespoke can't be controlled.");
    ensure!(!is_blocked(&wanted), blocked(app));
    match HUB.permit(session, &wanted, Instant::now() + LONGEST).await {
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
        Permit::Over => return over().await,
    }

    let turn = Turn {
        tool,
        session,
        wanted: &wanted,
    };
    let mut running = tokio::select! {
        biased;
        () = HUB.done(session) => return over().await,
        running = running().lock() => running,
    };
    let outcome = tokio::select! {
        biased;
        () = HUB.done(session) => None,
        outcome = turn.take(&mut running, (&binary, &state), passed) => Some(outcome),
    };
    // A driver that failed or was cut off mid-answer can't be asked again.
    if !matches!(outcome, Some(Ok(_))) {
        *running = None;
    }
    drop(running);
    let Some(answer) = outcome else {
        return over().await;
    };
    let answer = answer?;
    if answer.failed {
        let words: Vec<&str> = answer
            .content
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect();
        bail!("{}", words.join("\n"));
    }
    Ok(answer.content)
}

/// Whether an app is Bespoke, this copy or another.
fn is_bespoke(app: &Wanted) -> bool {
    app.pid == std::process::id() as i32 || app.id.as_deref() == Some(APP_IDENTIFIER)
}

/// Whether the user never lets agents use the app.
pub fn is_blocked(wanted: &Wanted) -> bool {
    AppHandle::try_global().is_some_and(|app| never(&rules(&get_settings(app)), wanted))
}

fn never(rules: &[AppRule], wanted: &Wanted) -> bool {
    rules
        .iter()
        .any(|rule| rule.access == AppAccess::Never && Some(&rule.id) == wanted.id.as_ref())
}

pub fn blocked(app: &str) -> String {
    format!(
        "They never let agents use {app}. Don't ask them to change that. Ask them to do this step, \
         or go on without it."
    )
}

/// The starts of bundle IDs the bar asks about every time: System Settings, password managers,
/// and terminals and script editors, which can run anything. macOS doesn't say which apps are
/// those, so one that isn't here can be always allowed.
const ASK_EVERY_TIME: [&str; 36] = [
    "com.apple.systempreferences",
    "com.apple.passwords",
    "com.apple.keychainaccess",
    "com.1password.",
    "com.agilebits.",
    "com.bitwarden.",
    "com.dashlane.",
    "com.lastpass.",
    "org.keepass",
    "com.hicknhacksoftware.macpass",
    "com.markmcguill.strongbox",
    "com.keepersecurity.",
    "com.callpod.",
    "com.nordsec.nordpass",
    "com.sibersystems.",
    "in.sinew.enpass",
    "pw.buttercup.",
    "me.proton.pass",
    "com.apple.terminal",
    "com.apple.scripteditor",
    "com.apple.automator",
    "com.apple.shortcuts",
    "com.googlecode.iterm2",
    "com.mitchellh.ghostty",
    "net.kovidgoyal.kitty",
    "org.alacritty",
    "io.alacritty",
    "com.github.wez.wezterm",
    "dev.warp.",
    "co.zeit.hyper",
    "org.tabby",
    "com.raphaelamorim.rio",
    "dev.commandline.waveterm",
    "com.termius",
    "com.emtec.zoc",
    "org.electerm.",
];

/// Whether the user can always allow the app `id`.
pub fn can_save(id: &str) -> bool {
    let id = id.to_lowercase();
    id != APP_IDENTIFIER && !ASK_EVERY_TIME.iter().any(|start| id.starts_with(start))
}

/// The saved apps an agent on this Mac may use without asking, while Control Apps works.
pub fn always_allowed() -> Vec<AppRule> {
    let Some(app) = AppHandle::try_global().filter(|_| cua::ready().is_some()) else {
        return Vec::new();
    };
    let mut saved = rules(&get_settings(app));
    saved.retain(|rule| rule.access == AppAccess::Always);
    saved
}

/// The rules that count. Bespoke never has one, and an app that can't be always allowed asks,
/// whatever the settings file says.
pub fn rules(settings: &AppSettings) -> Vec<AppRule> {
    let mut rules = settings.annotate_app_rules.clone();
    rules.retain(|rule| rule.id != APP_IDENTIFIER);
    for rule in &mut rules {
        if rule.access == AppAccess::Always && !can_save(&rule.id) {
            rule.access = AppAccess::Ask;
        }
    }
    rules
}

/// Puts `rule` in `rules`, in place of the one its app had, by name.
pub fn put(rules: &mut Vec<AppRule>, rule: AppRule) {
    rules.retain(|other| other.id != rule.id);
    rules.push(rule);
    rules.sort_by_key(|rule| rule.name.to_lowercase());
}

/// Saves `rule`. A live session follows it, except that an app the user now always allows
/// skips the question only from the next one, whose invitation lists it.
pub fn set_rule(app: &AppHandle, rule: AppRule) {
    let (id, access) = (rule.id.clone(), rule.access);
    settings::update(app, |settings| put(&mut settings.annotate_app_rules, rule));
    match access {
        AppAccess::Ask => HUB.revoke(&id),
        AppAccess::Always => {}
        AppAccess::Never => HUB.block(&id),
    }
}

/// Takes the user's answer about the app `pid`, and saves the app when they always allow it.
pub fn decide(pid: i32, decision: Decision) {
    let (Some(saved), Some(app)) = (HUB.decide(pid, decision), AppHandle::try_global()) else {
        return;
    };
    set_rule(app, saved);
    if let Err(error) = app.emit("settings-changed", json!({"setting": "annotate_app_rules"})) {
        log::warn!("Couldn't announce an allowed app: {error}");
    }
}

/// Drops the app's rule, so the bar asks about it again, in a live session too.
pub fn remove(app: &AppHandle, id: &str) {
    settings::update(app, |settings| {
        settings.annotate_app_rules.retain(|rule| rule.id != id);
    });
    HUB.revoke(id);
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

/// One call of a tool, for an app the user allows.
struct Turn<'a> {
    tool: &'a Tool,
    session: u64,
    wanted: &'a Wanted,
}

impl Turn<'_> {
    fn acts(&self) -> bool {
        self.tool.name != READ
    }

    /// Waits for the user, then runs the tool. `Err` when the driver failed.
    async fn take(
        &self,
        running: &mut Option<Running>,
        (binary, state): (&Path, &Path),
        arguments: Map<String, Value>,
    ) -> Result<Answer> {
        if self.acts()
            && let Some(said) = self.heard_first().await
        {
            return Ok(said);
        }
        if running.as_ref().is_none_or(|it| it.session != self.session) {
            *running = None;
        }
        let running = match running {
            Some(running) => running,
            None => running.insert(Running {
                session: self.session,
                driver: Driver::start(binary, state).await?,
                windows: HashMap::new(),
            }),
        };
        if self.acts() {
            quiet(self.wanted.pid).await;
        }
        self.send(running, arguments).await
    }

    /// What the user said or drew that the agent hasn't heard. Lets them finish a sentence.
    async fn heard_first(&self) -> Option<Answer> {
        let late = Instant::now() + LONGEST;
        let why = match HUB.interruption(self.session, late).await {
            Interruption::None => return None,
            Interruption::Busy | Interruption::Unanswered => {
                return Some(self.refuse(Objection::Unanswered));
            }
            Interruption::Said(messages) => messages,
        };
        let mut content = vec![text(format!(
            "{} did nothing, because they said something first. Answer with `show` before you go \
             on.",
            self.tool.name
        ))];
        content.extend(why.iter().flat_map(report));
        Some(Answer {
            content,
            ..Answer::default()
        })
    }

    /// Why nothing may be sent this moment, if anything stands in the way.
    fn objection(&self) -> Option<Answer> {
        let app = &self.wanted.name;
        if cua::ready().is_none() {
            return Some(refuse("They turned Control Apps off.".into()));
        }
        if is_blocked(self.wanted) {
            return Some(refuse(blocked(app)));
        }
        if let Some(objection) = HUB.objection(self.session, self.wanted, self.acts()) {
            return Some(self.refuse(objection));
        }
        (self.acts() && !hands_off(self.wanted.pid)).then(|| {
            refuse(format!(
                "They're using {app} right now, so nothing was sent. Wait for them, then call \
                 read_app again, because it may have changed."
            ))
        })
    }

    fn refuse(&self, objection: Objection) -> Answer {
        let (tool, app) = (self.tool.name, &self.wanted.name);
        refuse(match objection {
            Objection::Over => format!("{tool} did nothing, because the session is over."),
            Objection::NotAllowed => format!(
                "{tool} did nothing, because they took back your permission to use {app}. Call it \
                 again to ask."
            ),
            Objection::Unanswered => format!(
                "{tool} did nothing. They said or drew something, and you haven't answered. Call \
                 `wait_for_user` to hear them, or answer with `show`, before you go on."
            ),
        })
    }

    async fn send(
        &self,
        running: &mut Running,
        mut arguments: Map<String, Value>,
    ) -> Result<Answer> {
        let Wanted { pid, name: app, .. } = self.wanted;
        let shown = running.front_window(*pid, app).await?;
        let Some(shown) = shown else {
            return Ok(refuse(format!("{app} has no window open on this screen.")));
        };
        // A read that fails leaves nothing to act on.
        let read = if self.acts() {
            running.windows.get(pid).cloned()
        } else {
            running.windows.remove(pid);
            Some(shown.clone())
        };
        match read {
            Some(read) if read == shown => {}
            Some(_) => {
                return Ok(refuse(format!(
                    "{app} shows something else now, so nothing was sent. Call read_app again."
                )));
            }
            None => {
                return Ok(refuse(format!(
                    "Call read_app on {app} first, to see what's there."
                )));
            }
        }
        if let Some(objection) = self.objection() {
            return Ok(objection);
        }
        HUB.using(self.session, app);
        let retry = front_retry(self.tool, &arguments);
        arguments.insert("pid".into(), (*pid).into());
        arguments.insert("window_id".into(), shown.id.into());
        arguments.insert("session".into(), "collaborate".into());
        let mut answer = running
            .driver
            .call(self.tool.driver, Value::Object(arguments.clone()))
            .await?;
        if retry && answer.refusal() == Some("background_unavailable") && front_pid() == Some(*pid)
        {
            if let Some(objection) = self.objection() {
                return Ok(objection);
            }
            arguments.insert("delivery_mode".into(), "foreground".into());
            answer = running
                .driver
                .call(self.tool.driver, Value::Object(arguments))
                .await?;
        }
        if !self.acts() && !answer.failed {
            running.windows.insert(*pid, shown);
        }
        Ok(answer)
    }
}

/// Whether to send input the usual way when the driver can't send it in the background, for an
/// app that's in front already. Browsers and Electron apps drop background scrolling and keys.
/// A click would go to whatever is on top at that point, which can be Bespoke's bar, and a
/// shortcut to macOS or another app that listens for it.
fn front_retry(tool: &Tool, arguments: &Map<String, Value>) -> bool {
    match tool.name {
        "scroll" | "type_text" => true,
        "press_key" => arguments["key"]
            .as_str()
            .is_some_and(|key| key.chars().count() == 1 || !key.contains('+')),
        _ => false,
    }
}

impl Running {
    async fn front_window(&mut self, pid: i32, app: &str) -> Result<Option<Window>> {
        let listed = self
            .driver
            .call("list_windows", json!({"pid": pid, "on_screen_only": true}))
            .await
            .with_context(|| format!("Couldn't list {app}'s windows"))?;
        Ok(front_window(&listed.structured["windows"]))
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

/// Waits a while for the user's hands to be off the app `pid`.
async fn quiet(pid: i32) {
    let until = Instant::now() + WAIT_FOR_QUIET;
    while !hands_off(pid) && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Whether the user isn't clicking or typing in the app `pid`. One that isn't in front has
/// nobody typing in it. Input the driver sent can count too, which only makes the next wait.
fn hands_off(pid: i32) -> bool {
    front_pid() != Some(pid) || last_input() >= QUIET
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
    fn only_harmless_input_is_sent_again_in_front() {
        let retry = |name: &str, arguments: Value| {
            let tool = tool(name);
            front_retry(tool, &pass(tool, &arguments).unwrap())
        };
        assert!(retry("scroll", json!({"direction": "down"})));
        assert!(retry("type_text", json!({"text": "hi"})));
        assert!(retry("press_key", json!({"key": "return"})));
        assert!(retry("press_key", json!({"key": "+"})));
        assert!(!retry("press_key", json!({"key": "cmd+space"})));
        assert!(!retry("click", json!({"x": 1, "y": 2})));
    }

    #[tokio::test]
    async fn another_machine_cannot_use_apps() {
        let answer = call("click", &json!({"app": "Finder"}), false).await;
        let error = answer.unwrap().unwrap_err().to_string();
        assert!(error.contains("on the Mac"), "{error}");
        assert!(call("show", &json!({}), true).await.is_none());
    }

    #[test]
    fn some_apps_ask_every_time() {
        for id in [
            APP_IDENTIFIER,
            "com.apple.systempreferences",
            "com.apple.Passwords",
            "com.1password.1password",
            "com.apple.Terminal",
            "com.mitchellh.ghostty",
            "org.tabby",
            "com.hicknhacksoftware.MacPass",
            "org.keepassxc.keepassxc",
            "in.sinew.Enpass-Desktop",
        ] {
            assert!(!can_save(id), "{id}");
        }
        assert!(can_save("com.apple.Safari"));
        assert!(can_save("com.tinyspeck.slackmacgap"));
    }

    fn rule(id: &str, name: &str, access: AppAccess) -> AppRule {
        AppRule {
            id: id.into(),
            name: name.into(),
            access,
        }
    }

    #[test]
    fn an_app_has_one_rule() {
        let mut rules = vec![rule("com.apple.Safari", "Safari", AppAccess::Always)];
        put(&mut rules, rule("com.apple.Notes", "Notes", AppAccess::Ask));
        put(
            &mut rules,
            rule("com.apple.Safari", "Safari", AppAccess::Never),
        );
        let expected = [
            rule("com.apple.Notes", "Notes", AppAccess::Ask),
            rule("com.apple.Safari", "Safari", AppAccess::Never),
        ];
        assert_eq!(rules, expected);
    }

    #[test]
    fn the_settings_file_cannot_open_a_sensitive_app() {
        let mut settings = settings::get_default_settings();
        settings.annotate_app_rules = vec![
            rule(APP_IDENTIFIER, "Bespoke", AppAccess::Always),
            rule("com.apple.Terminal", "Terminal", AppAccess::Always),
            rule("com.1password.1password", "1Password", AppAccess::Never),
        ];
        let expected = [
            rule("com.apple.Terminal", "Terminal", AppAccess::Ask),
            rule("com.1password.1password", "1Password", AppAccess::Never),
        ];
        assert_eq!(rules(&settings), expected);
    }

    #[test]
    fn only_a_never_rule_blocks_an_app() {
        let rules = [
            rule("com.apple.MobileSMS", "Messages", AppAccess::Never),
            rule("com.apple.Safari", "Safari", AppAccess::Always),
            rule("com.apple.Notes", "Notes", AppAccess::Ask),
        ];
        let blocked = |id: Option<&str>| {
            let wanted = Wanted {
                pid: 1,
                name: "App".into(),
                id: id.map(Into::into),
            };
            never(&rules, &wanted)
        };
        assert!(blocked(Some("com.apple.MobileSMS")));
        assert!(!blocked(Some("com.apple.Safari")));
        assert!(!blocked(Some("com.apple.Notes")));
        assert!(!blocked(Some("com.apple.mail")));
        assert!(!blocked(None));
    }

    #[test]
    fn bespoke_stays_blocked() {
        let app = |pid, id: Option<&str>| Wanted {
            pid,
            name: "Bespoke".into(),
            id: id.map(Into::into),
        };
        assert!(is_bespoke(&app(1, Some(APP_IDENTIFIER))));
        assert!(is_bespoke(&app(std::process::id() as i32, None)));
        assert!(!is_bespoke(&app(1, Some("com.apple.Safari"))));
    }
}
