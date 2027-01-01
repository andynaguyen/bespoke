mod places;

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use objc2_app_kit::NSWorkspace;
use objc2_core_graphics::{CGEventSource, CGEventSourceStateID, CGEventType};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use self::places::{Places, rect};
use super::hub::{CURSOR_GLIDE, Interruption, Objection, Permit, ScreenPoint, Use};
use super::permissions::{Decision, Wanted};
use super::tools::{CALL_LIMIT, over, report, string, text};
use super::{HUB, ax};
use crate::annotate::cua::{self, driver::Answer, driver::Driver};
use crate::annotate::screens::Rect;
use crate::app_handle::{APP_IDENTIFIER, AppHandle};
use crate::settings::{self, AppAccess, AppRule, AppSettings, get_settings};

const HANDS_OFF_FOR: Duration = Duration::from_millis(1_500);
const WAIT_FOR_HANDS_OFF: Duration = Duration::from_secs(8);
const SMALLEST_WINDOW: f64 = 100.0;

struct Running {
    session: u64,
    driver: Driver,
    seen: HashMap<i32, Seen>,
}

struct Seen {
    window: Window,
    places: Option<Places>,
}

static RUNNING: Mutex<Option<Running>> = Mutex::const_new(None);

pub async fn stop() {
    RUNNING.lock().await.take();
}

#[derive(Clone, Debug, PartialEq)]
struct Window {
    id: i64,
    /// A browser names its tab here, so this changes when the user goes to another one.
    title: String,
    frame: Rect,
}

impl Window {
    fn shows_the_same(&self, other: &Self) -> bool {
        self.id == other.id && self.title == other.title
    }

    fn was_resized_since(&self, earlier: &Self) -> bool {
        self.frame[2..] != earlier.frame[2..]
    }
}

struct Tool {
    name: &'static str,
    title: &'static str,
    driver: &'static str,
    in_front: InFront,
    description: &'static str,
    arguments: fn() -> Vec<Argument>,
}

/// Whether to send input to an app in front the usual way, when the driver can't send it in the
/// background. Browsers and Electron apps drop background scrolling and keys. A click sent that
/// way lands on the topmost window, which can be Bespoke's own bar, and a shortcut can reach macOS.
#[derive(Clone, Copy, PartialEq)]
enum InFront {
    Never,
    Always,
    PlainKeys,
}

impl InFront {
    fn allows(self, arguments: &Map<String, Value>) -> bool {
        match self {
            Self::Never => false,
            Self::Always => true,
            Self::PlainKeys => arguments["key"]
                .as_str()
                .is_some_and(|key| key.chars().count() == 1 || !key.contains('+')),
        }
    }
}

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
        in_front: InFront::Never,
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
        in_front: InFront::Never,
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
        in_front: InFront::Always,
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
        in_front: InFront::Never,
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
        in_front: InFront::PlainKeys,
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
        in_front: InFront::Always,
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
            "Control Apps is off. The user can turn it on in Bespoke, in Settings > Collaborate > \
             Access. Until then, ask them to click."
        );
    };
    let app = string(arguments, "app").ok_or_else(|| anyhow!("Pass the `app`."))?;
    let passed = driver_arguments(tool, arguments)?;
    let Some(session) = HUB.live_session() else {
        return over().await;
    };
    let wanted = crate::runtime::spawn_blocking(move || ax::running_app(Some(&app)))
        .await?
        .map_err(|why| anyhow!(why))?;
    let app = &wanted.name;
    ensure!(!is_bespoke(&wanted), "Bespoke can't be controlled.");
    ensure!(!is_blocked(&wanted), blocked(app));
    match HUB
        .permit(session, &wanted, Instant::now() + CALL_LIMIT)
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
        running = RUNNING.lock() => running,
    };
    let outcome = tokio::select! {
        biased;
        () = HUB.done(session) => None,
        outcome = turn.take(&mut running, (&binary, &state), passed) => Some(outcome),
    };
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

fn is_bespoke(app: &Wanted) -> bool {
    app.pid == std::process::id() as i32 || app.id.as_deref() == Some(APP_IDENTIFIER)
}

pub fn is_blocked(wanted: &Wanted) -> bool {
    AppHandle::try_global().is_some_and(|app| never(&effective_rules(&get_settings(app)), wanted))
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

pub fn can_always_allow(id: &str) -> bool {
    let id = id.to_lowercase();
    id != APP_IDENTIFIER && !ASK_EVERY_TIME.iter().any(|start| id.starts_with(start))
}

pub fn always_allowed() -> Vec<AppRule> {
    let Some(app) = AppHandle::try_global().filter(|_| cua::ready().is_some()) else {
        return Vec::new();
    };
    let mut saved = effective_rules(&get_settings(app));
    saved.retain(|rule| rule.access == AppAccess::Always);
    saved
}

pub fn effective_rules(settings: &AppSettings) -> Vec<AppRule> {
    let mut rules = settings.annotate_app_rules.clone();
    rules.retain(|rule| rule.id != APP_IDENTIFIER);
    for rule in &mut rules {
        if rule.access == AppAccess::Always && !can_always_allow(&rule.id) {
            rule.access = AppAccess::Ask;
        }
    }
    rules
}

pub fn put(rules: &mut Vec<AppRule>, rule: AppRule) {
    rules.retain(|other| other.id != rule.id);
    rules.push(rule);
    rules.sort_by_key(|rule| rule.name.to_lowercase());
}

pub fn set_rule(app: &AppHandle, rule: AppRule) {
    let (id, access) = (rule.id.clone(), rule.access);
    settings::update(app, |settings| put(&mut settings.annotate_app_rules, rule));
    match access {
        AppAccess::Ask => HUB.revoke(&id),
        AppAccess::Always => {}
        AppAccess::Never => HUB.block(&id),
    }
}

pub fn decide(pid: i32, decision: Decision) {
    let (Some(saved), Some(app)) = (HUB.decide(pid, decision), AppHandle::try_global()) else {
        return;
    };
    set_rule(app, saved);
    if let Err(error) = app.emit("settings-changed", json!({"setting": "annotate_app_rules"})) {
        log::warn!("Couldn't announce an allowed app: {error}");
    }
}

pub fn remove(app: &AppHandle, id: &str) {
    settings::update(app, |settings| {
        settings.annotate_app_rules.retain(|rule| rule.id != id);
    });
    HUB.revoke(id);
}

fn driver_arguments(tool: &Tool, arguments: &Value) -> Result<Map<String, Value>> {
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

type OrRefusal<T> = std::result::Result<T, Answer>;

struct Turn<'a> {
    tool: &'a Tool,
    session: u64,
    wanted: &'a Wanted,
}

impl Turn<'_> {
    fn how(&self) -> Use {
        if self.tool.name == READ {
            Use::Read
        } else {
            Use::Act
        }
    }

    fn acts(&self) -> bool {
        self.how() == Use::Act
    }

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
        if running
            .as_ref()
            .is_none_or(|it| it.session != self.session || it.driver.is_broken())
        {
            *running = None;
        }
        let running = match running {
            Some(running) => running,
            None => running.insert(Running {
                session: self.session,
                driver: Driver::start(binary, state).await?,
                seen: HashMap::new(),
            }),
        };
        if self.acts() {
            wait_for_hands_off(self.wanted.pid).await;
        }
        self.send(running, arguments).await
    }

    async fn heard_first(&self) -> Option<Answer> {
        let late = Instant::now() + CALL_LIMIT;
        let why = match HUB.interruption(self.session, late).await {
            Interruption::None => return None,
            Interruption::Busy | Interruption::Unanswered => {
                return Some(self.refuse(Objection::UserFirst));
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

    fn objection(&self) -> Option<Answer> {
        let app = &self.wanted.name;
        if cua::ready().is_none() {
            return Some(refuse("They turned Control Apps off.".into()));
        }
        if is_blocked(self.wanted) {
            return Some(refuse(blocked(app)));
        }
        if let Some(objection) = HUB.objection(self.session, self.wanted, self.how()) {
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
            Objection::UserFirst => format!(
                "{tool} did nothing. They said or drew something, and you haven't answered. Call \
                 `wait_for_user` if you haven't heard it, then answer with `show` before you go on."
            ),
        })
    }

    async fn usable_window(&self, running: &mut Running) -> Result<OrRefusal<Window>> {
        let Wanted { pid, name: app, .. } = self.wanted;
        let Some(shown) = running.front_window(*pid, app).await? else {
            return Ok(Err(refuse(format!(
                "{app} has no window open on this screen."
            ))));
        };
        if self.acts() {
            match running.seen.get(pid) {
                Some(seen) if seen.window.shows_the_same(&shown) => {}
                Some(_) => return Ok(Err(self.changed())),
                None => {
                    return Ok(Err(refuse(format!(
                        "Call read_app on {app} first, to see what's there."
                    ))));
                }
            }
        }
        Ok(match self.objection() {
            Some(objection) => Err(objection),
            None => Ok(shown),
        })
    }

    fn changed(&self) -> Answer {
        refuse(format!(
            "{} shows something else now, so nothing was sent. Call read_app again.",
            self.wanted.name
        ))
    }

    async fn glide_then_recheck(
        &self,
        running: &mut Running,
        place: ScreenPoint,
        before: &Window,
    ) -> Result<OrRefusal<()>> {
        HUB.point(self.session, place);
        tokio::time::sleep(CURSOR_GLIDE).await;
        Ok(self.usable_window(running).await?.and_then(|now| {
            if now.frame == before.frame {
                Ok(())
            } else {
                Err(self.changed())
            }
        }))
    }

    async fn send(
        &self,
        running: &mut Running,
        mut arguments: Map<String, Value>,
    ) -> Result<Answer> {
        let Wanted { pid, name: app, .. } = self.wanted;
        if !self.acts() {
            running.seen.remove(pid);
        }
        let shown = match self.usable_window(running).await? {
            Ok(shown) => shown,
            Err(refusal) => return Ok(refusal),
        };
        let place = running
            .seen
            .get(pid)
            .and_then(|seen| seen.screen_point(&shown, &arguments))
            .filter(|_| shows_cursor());
        if let Some(place) = place
            && let Err(refusal) = self.glide_then_recheck(running, place, &shown).await?
        {
            return Ok(refusal);
        }
        HUB.using(self.session, app);
        let retry = self.tool.in_front.allows(&arguments);
        arguments.insert("pid".into(), (*pid).into());
        arguments.insert("window_id".into(), shown.id.into());
        arguments.insert("session".into(), "collaborate".into());
        if !self.acts() {
            arguments.insert("tree_format".into(), "both".into());
        }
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
            let seen = Seen {
                window: shown,
                places: Places::read(&answer.structured),
            };
            running.seen.insert(*pid, seen);
        }
        if self.tool.name == "click" && place.is_some() && !answer.failed {
            HUB.clicked(self.session);
        }
        Ok(answer)
    }
}

pub fn shows_cursor() -> bool {
    AppHandle::try_global().is_none_or(|app| get_settings(app).collaborate_show_cursor)
}

impl Seen {
    fn screen_point(&self, now: &Window, arguments: &Map<String, Value>) -> Option<ScreenPoint> {
        if now.was_resized_since(&self.window) {
            return None;
        }
        let [x, y] = self.places.as_ref()?.find_in_window(arguments)?;
        let [left, top, ..] = now.frame;
        Some([left + x, top + y])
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

fn front_window(windows: &Value) -> Option<Window> {
    windows
        .as_array()?
        .iter()
        .filter(|window| window["layer"] == 0)
        .filter_map(|window| Some((window, rect(&window["bounds"])?)))
        .filter(|(_, [_, _, w, h])| *w >= SMALLEST_WINDOW && *h >= SMALLEST_WINDOW)
        .max_by_key(|(window, _)| window["z_index"].as_i64())
        .and_then(|(window, frame)| {
            Some(Window {
                id: window["window_id"].as_i64()?,
                title: window["title"].as_str().unwrap_or_default().to_owned(),
                frame,
            })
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

async fn wait_for_hands_off(pid: i32) {
    let until = Instant::now() + WAIT_FOR_HANDS_OFF;
    while !hands_off(pid) && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn hands_off(pid: i32) -> bool {
    front_pid() != Some(pid) || since_click_key_or_scroll() >= HANDS_OFF_FOR
}

fn since_click_key_or_scroll() -> Duration {
    [
        CGEventType::LeftMouseDown,
        CGEventType::RightMouseDown,
        CGEventType::KeyDown,
        CGEventType::ScrollWheel,
    ]
    .into_iter()
    .map(|event| {
        CGEventSource::seconds_since_last_event_type(CGEventSourceStateID::HIDSystemState, event)
    })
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
        let passed = driver_arguments(
            tool("click"),
            &json!({"app": "Safari", "element": "s1:2", "pid": 1, "window_id": 9,
                "scope": "desktop", "delivery_mode": "foreground"}),
        )
        .unwrap();
        assert_eq!(Value::Object(passed), json!({"element_token": "s1:2"}));
    }

    #[test]
    fn a_click_needs_a_place() {
        let click = |arguments| driver_arguments(tool("click"), &arguments).is_ok();
        assert!(!click(json!({"app": "Safari"})));
        assert!(!click(json!({"x": 4})));
        assert!(click(json!({"x": 4, "y": 5})));
        assert!(driver_arguments(tool("type_text"), &json!({"element": "s1:2"})).is_err());
    }

    #[test]
    fn the_front_window_is_a_real_one() {
        let window = |id: i64, layer: i64, side: f64, z: i64| {
            json!({"window_id": id, "layer": layer, "z_index": z,
                "bounds": {"x": 30.0, "y": 40.0, "width": side, "height": side}})
        };
        let windows = json!([
            window(1, 0, 900.0, 2),
            window(2, 0, 700.0, 5),
            window(3, 0, 64.0, 8),
            window(4, 101, 300.0, 9),
        ]);
        let front = front_window(&windows).map(|window| (window.id, window.frame));
        assert_eq!(front, Some((2, [30.0, 40.0, 700.0, 700.0])));
        assert_eq!(front_window(&json!([])), None);
    }

    #[test]
    fn a_place_follows_its_window_until_a_resize() {
        let window = |frame| Window {
            id: 1,
            title: "Cart".into(),
            frame,
        };
        let seen = Seen {
            window: window([100.0, 50.0, 400.0, 300.0]),
            places: Places::read(&json!({
                "window_bounds": {"x": 100.0, "y": 50.0, "width": 400.0, "height": 300.0},
                "screenshot_width": 800,
                "screenshot_height": 600,
            })),
        };
        let arguments = json!({"x": 200, "y": 100});
        let place = |frame| seen.screen_point(&window(frame), arguments.as_object().unwrap());
        assert_eq!(place([100.0, 50.0, 400.0, 300.0]), Some([200.0, 100.0]));
        assert_eq!(place([500.0, 50.0, 400.0, 300.0]), Some([600.0, 100.0]));
        assert_eq!(place([100.0, 50.0, 500.0, 300.0]), None);
    }

    #[test]
    fn only_harmless_input_is_sent_again_in_front() {
        let retry = |name: &str, arguments: Value| {
            let tool = tool(name);
            tool.in_front
                .allows(&driver_arguments(tool, &arguments).unwrap())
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
            assert!(!can_always_allow(id), "{id}");
        }
        assert!(can_always_allow("com.apple.Safari"));
        assert!(can_always_allow("com.tinyspeck.slackmacgap"));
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
        assert_eq!(effective_rules(&settings), expected);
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
