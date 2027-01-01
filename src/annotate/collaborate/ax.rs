//! Every call here is a round trip to the other app, so none of it runs on the main thread.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFGetTypeID, CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::string::{CFString, CFStringRef};
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};

use super::find::{self, Budget, Element, Query, Search, TEXT_AREA, Tree, WEB_AREA, moved};
use super::permissions::Wanted;
use crate::annotate::capture::frontmost_external_pid;
use crate::annotate::screens::Rect;

type AxError = i32;
const OK: AxError = 0;
const AX_VALUE_POINT: u32 = 1;
const AX_VALUE_SIZE: u32 = 2;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    fn AXUIElementCreateSystemWide() -> CFTypeRef;
    fn AXUIElementGetTypeID() -> usize;
    fn AXUIElementGetPid(element: CFTypeRef, pid: *mut i32) -> AxError;
    fn AXUIElementSetMessagingTimeout(element: CFTypeRef, seconds: f32) -> AxError;
    fn AXUIElementCopyAttributeValue(
        element: CFTypeRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AxError;
    fn AXUIElementCopyMultipleAttributeValues(
        element: CFTypeRef,
        attributes: CFArrayRef,
        options: u32,
        values: *mut CFArrayRef,
    ) -> AxError;
    fn AXUIElementSetAttributeValue(
        element: CFTypeRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> AxError;
    fn AXUIElementPerformAction(element: CFTypeRef, action: CFStringRef) -> AxError;
    fn AXUIElementCopyElementAtPosition(
        element: CFTypeRef,
        x: f32,
        y: f32,
        found: *mut CFTypeRef,
    ) -> AxError;
    fn AXValueGetTypeID() -> usize;
    fn AXValueGetValue(value: CFTypeRef, kind: u32, out: *mut c_void) -> bool;
}

const MESSAGE_TIMEOUT_SECS: f32 = 0.5;
const SEARCH_NODES: usize = 6_000;
const SEARCH_TIME: Duration = Duration::from_millis(1_500);
/// Chromium builds a page's tree after it's first asked for, so a page that shows nothing yet
/// gets asked again.
const RETRY_AFTER: Duration = Duration::from_millis(150);
const MAX_ANCESTORS: usize = 60;
const NAMING_NODES: usize = 2_000;
const NAMING_TIME: Duration = Duration::from_millis(400);
const MANUAL_ACCESSIBILITY: &str = "AXManualAccessibility";

static EXPOSED: LazyLock<Mutex<Exposed>> = LazyLock::new(Mutex::default);

/// Who needs the trees of the apps it prepares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Holder {
    Collaborate,
    Capture(u64),
}

/// The apps with `AXManualAccessibility` turned on by Bespoke. A session can start before the
/// last one has let go, so an app's flag goes off when nobody holds it any more.
#[derive(Default)]
struct Exposed {
    apps: HashMap<i32, HashSet<Holder>>,
    quitting: bool,
}

impl Exposed {
    /// `turn_on` says whether it turned the flag on, and not whether the flag is on.
    fn hold(&mut self, pid: i32, holder: Holder, turn_on: impl FnOnce() -> bool) {
        if self.quitting {
            return;
        }
        if let Some(holders) = self.apps.get_mut(&pid) {
            holders.insert(holder);
        } else if turn_on() {
            self.apps.insert(pid, HashSet::from([holder]));
        }
    }

    fn let_go(&mut self, holder: Holder, turn_off: impl Fn(i32)) {
        self.apps.retain(|&pid, holders| {
            holders.remove(&holder);
            if holders.is_empty() {
                turn_off(pid);
            }
            !holders.is_empty()
        });
    }

    fn quit(&mut self, turn_off: impl Fn(i32)) {
        self.quitting = true;
        self.apps.drain().for_each(|(pid, _)| turn_off(pid));
    }
}

fn exposed() -> MutexGuard<'static, Exposed> {
    EXPOSED.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone)]
pub struct Node(CFType);

// SAFETY: an AXUIElement is an immutable token (a pid and a remote id). The AX functions that
// take it send a message to the other app and can run on any thread.
unsafe impl Send for Node {}
// SAFETY: as above.
unsafe impl Sync for Node {}

impl Node {
    fn owned(raw: CFTypeRef) -> Option<Self> {
        // SAFETY: a non-null result of a create-rule function, released when it's dropped.
        (!raw.is_null()).then(|| Self(unsafe { CFType::wrap_under_create_rule(raw) }))
    }

    fn app(pid: i32) -> Option<Self> {
        // SAFETY: takes any pid and returns a new reference.
        let node = Self::owned(unsafe { AXUIElementCreateApplication(pid) })?;
        node.limit_waiting();
        Some(node)
    }

    fn limit_waiting(&self) {
        // SAFETY: a live element.
        unsafe { AXUIElementSetMessagingTimeout(self.raw(), MESSAGE_TIMEOUT_SECS) };
    }

    fn raw(&self) -> CFTypeRef {
        self.0.as_CFTypeRef()
    }

    fn attribute(&self, name: &str) -> Option<CFType> {
        let name = CFString::new(name);
        let mut value: CFTypeRef = std::ptr::null();
        // SAFETY: a live element and string, and a place for the result.
        let error = unsafe {
            AXUIElementCopyAttributeValue(self.raw(), name.as_concrete_TypeRef(), &mut value)
        };
        if error != OK || value.is_null() {
            return None;
        }
        // SAFETY: a copy-rule result.
        Some(unsafe { CFType::wrap_under_create_rule(value) })
    }

    fn attributes(&self, names: &CFArray<CFString>) -> Option<Vec<CFType>> {
        let mut values: CFArrayRef = std::ptr::null();
        // SAFETY: a live element and array, and a place for the result.
        let error = unsafe {
            AXUIElementCopyMultipleAttributeValues(
                self.raw(),
                names.as_concrete_TypeRef(),
                0,
                &mut values,
            )
        };
        if error != OK || values.is_null() {
            return None;
        }
        // SAFETY: a copy-rule array of CF objects.
        let values: CFArray<CFType> = unsafe { CFArray::wrap_under_create_rule(values) };
        Some(values.iter().map(|value| value.clone()).collect())
    }

    fn element_attribute(&self, name: &str) -> Option<Node> {
        as_node(&self.attribute(name)?)
    }

    fn frame(&self) -> Option<Rect> {
        frame_of(&self.attribute("AXPosition")?, &self.attribute("AXSize")?)
    }

    fn pid(&self) -> Option<i32> {
        let mut pid = 0;
        // SAFETY: a live element and a place for the result.
        (unsafe { AXUIElementGetPid(self.raw(), &mut pid) } == OK).then_some(pid)
    }

    fn scroll_to_visible(&self) {
        let action = CFString::new("AXScrollToVisible");
        // SAFETY: a live element and string.
        unsafe { AXUIElementPerformAction(self.raw(), action.as_concrete_TypeRef()) };
    }
}

/// A web page in an app's window, whether the app is a browser or built on one. Some of them
/// report every position in a page as if the page filled the window, which is off by the width
/// of a sidebar. Native elements know where they are and have no page around them.
struct Page {
    area: Node,
    view: Node,
}

impl Page {
    fn around(node: &Node) -> (Option<Self>, Option<Node>) {
        let mut pages = Vec::new();
        let mut at = Some(node.clone());
        for _ in 0..MAX_ANCESTORS {
            let Some(area) = at else { break };
            at = area.element_attribute("AXParent");
            if role(&area).as_deref() == Some(WEB_AREA)
                && let Some(view) = at.clone()
            {
                pages.push(Self { area, view });
            }
        }
        let outermost = pages.pop();
        (outermost, pages.into_iter().next().map(|page| page.view))
    }

    fn shift(&self) -> [f64; 2] {
        match (self.area.frame(), self.view.frame()) {
            (Some(area), Some(view)) => shift(area, view),
            _ => [0.0; 2],
        }
    }
}

/// How far a page's reported frame is from the view it shows in. A page the size of its view
/// has nowhere to scroll, so the two belong in the same place. A page of another size, as in
/// Safari, moves as it scrolls, and its position is right.
fn shift(page: Rect, view: Rect) -> [f64; 2] {
    let same_size = (page[2] - view[2]).abs() <= 2.0 && (page[3] - view[3]).abs() <= 2.0;
    let by = [view[0] - page[0], view[1] - page[1]];
    if same_size && by.iter().any(|by| by.abs() > 1.0) {
        by
    } else {
        [0.0; 2]
    }
}

pub struct Followed {
    node: Node,
    window: Option<Node>,
    page: Option<Page>,
    embed: Option<Node>,
}

impl Followed {
    pub fn new(node: Node) -> Self {
        let (page, embed) = Page::around(&node);
        Self {
            window: node.element_attribute("AXWindow"),
            node,
            page,
            embed,
        }
    }

    /// The part of the element that shows. `Err` when the element is gone, as when the page
    /// drew it anew, and `Ok(None)` when it's scrolled out of view.
    pub fn visible_frame(&self) -> Result<Option<Rect>, Gone> {
        let shift = self.page.as_ref().map_or([0.0; 2], Page::shift);
        let mut shown = moved(self.node.frame().ok_or(Gone)?, shift);
        let embed = self.embed.as_ref().and_then(Node::frame);
        let view = self.page.as_ref().and_then(|page| page.view.frame());
        let window = self.window.as_ref().and_then(Node::frame);
        let around = [embed.map(|frame| moved(frame, shift)), view, window];
        for frame in around.into_iter().flatten() {
            match intersect(shown, frame) {
                Some(rect) => shown = rect,
                None => return Ok(None),
            }
        }
        Ok(Some(shown))
    }
}

pub struct Gone;

fn role(node: &Node) -> Option<String> {
    node.attribute("AXRole").as_ref().and_then(as_text)
}

fn as_text(value: &CFType) -> Option<String> {
    let text = value.downcast::<CFString>()?.to_string();
    (!text.trim().is_empty()).then_some(text)
}

fn as_node(value: &CFType) -> Option<Node> {
    // SAFETY: compares type ids of live objects.
    let is_element = unsafe { CFGetTypeID(value.as_CFTypeRef()) == AXUIElementGetTypeID() };
    is_element.then(|| Node(value.clone()))
}

fn as_pair(value: &CFType, kind: u32) -> Option<[f64; 2]> {
    let mut pair = [0.0_f64; 2];
    // SAFETY: the type id is checked first, and CGPoint and CGSize are each two CGFloats.
    // `AXValueGetValue` returns false for a value of another kind, like an error.
    let read = unsafe {
        CFGetTypeID(value.as_CFTypeRef()) == AXValueGetTypeID()
            && AXValueGetValue(value.as_CFTypeRef(), kind, pair.as_mut_ptr().cast())
    };
    read.then_some(pair)
}

fn frame_of(position: &CFType, size: &CFType) -> Option<Rect> {
    let [x, y] = as_pair(position, AX_VALUE_POINT)?;
    let [w, h] = as_pair(size, AX_VALUE_SIZE)?;
    Some([x, y, w, h])
}

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = (a[0] + a[2]).min(b[0] + b[2]);
    let y1 = (a[1] + a[3]).min(b[1] + b[3]);
    (x1 - x0 >= 4.0 && y1 - y0 >= 4.0).then_some([x0, y0, x1 - x0, y1 - y0])
}

struct App {
    names: CFArray<CFString>,
}

impl App {
    const NAMES: [&'static str; 10] = [
        "AXRole",
        "AXPosition",
        "AXSize",
        "AXDOMIdentifier",
        "AXIdentifier",
        "AXTitle",
        "AXDescription",
        "AXValue",
        "AXPlaceholderValue",
        "AXChildren",
    ];

    fn new() -> Self {
        let names: Vec<CFString> = Self::NAMES.iter().map(|name| CFString::new(name)).collect();
        Self {
            names: CFArray::from_CFTypes(&names),
        }
    }

    fn element(&self, node: &Node) -> Option<Element> {
        self.read(node).map(|(element, _)| element)
    }
}

impl Tree for App {
    type Node = Node;

    fn read(&self, node: &Node) -> Option<(Element, Vec<Node>)> {
        let values = node.attributes(&self.names)?;
        if values.len() != Self::NAMES.len() {
            return None;
        }
        let text = |i: usize| as_text(&values[i]);
        let element = Element {
            role: text(0).unwrap_or_default(),
            frame: frame_of(&values[1], &values[2]),
            id: text(3).or_else(|| text(4)),
            texts: (5..=8).filter_map(text).collect(),
            value: text(7),
        };
        let children = nodes(&values[9]);
        Some((element, children))
    }
}

pub struct Found {
    pub node: Node,
    pub element: Element,
}

/// Finds an element in `app`'s front window and scrolls it into view. Looks again while the page
/// may still be loading. The error says what to try instead.
pub fn find(app: &Wanted, query: &Query) -> Result<Found, String> {
    let until = Instant::now() + SEARCH_TIME;
    loop {
        let search = search(app, query, until)?;
        if let Some((node, element)) = search.best {
            node.limit_waiting();
            node.scroll_to_visible();
            return Ok(Found { node, element });
        }
        if search.cut_short || Instant::now() + RETRY_AFTER >= until {
            let why = if search.cut_short {
                " before the search ran out of time"
            } else if search.saw_page {
                ""
            } else {
                ". Its window showed no web page content"
            };
            return Err(format!(
                "Found nothing with {} in {}{why}. Check that the right page is in front, or \
                 pass `rect`.",
                query.describe(),
                app.name
            ));
        }
        std::thread::sleep(RETRY_AFTER);
    }
}

/// As `find`, with one look and no scrolling, for an element that was there before.
pub fn find_again(app: &Wanted, query: &Query) -> Option<Found> {
    let (node, element) = search(app, query, Instant::now() + SEARCH_TIME)
        .ok()?
        .best?;
    node.limit_waiting();
    Some(Found { node, element })
}

fn search(app: &Wanted, query: &Query, until: Instant) -> Result<Search<Node>, String> {
    if !crate::ui::platform::accessibility_granted() {
        return Err(
            "Bespoke doesn't have the Accessibility permission, so it can't look up \
             elements. Pass `rect` instead."
                .into(),
        );
    }
    let name = &app.name;
    let root = Node::app(app.pid).ok_or_else(|| format!("{name} has no accessibility tree"))?;
    prepare(app.pid, Holder::Collaborate);
    let window =
        front_window(&root).ok_or_else(|| format!("{name} has no window open on this screen"))?;
    let budget = Budget {
        nodes: SEARCH_NODES,
        until,
    };
    Ok(find::find(&App::new(), window, query, budget))
}

/// An app can name itself instead of a window, as while the screen is locked, and a search of
/// that would go in circles.
fn front_window(app: &Node) -> Option<Node> {
    let named = ["AXFocusedWindow", "AXMainWindow"]
        .into_iter()
        .filter_map(|name| app.element_attribute(name));
    let listed = app
        .attribute("AXWindows")
        .map_or_else(Vec::new, |all| nodes(&all));
    let windows: Vec<(Node, WindowKind)> = named
        .chain(listed)
        .filter_map(|node| {
            let role = role(&node)?;
            let [_, _, w, h] = node.frame().unwrap_or_default();
            let kind = WindowKind {
                is_window: role == "AXWindow",
                size: [w, h],
            };
            (role != "AXApplication").then_some((node, kind))
        })
        .collect();
    let kinds: Vec<WindowKind> = windows.iter().map(|(_, kind)| *kind).collect();
    main_window(&kinds).map(|i| windows[i].0.clone())
}

#[derive(Clone, Copy)]
struct WindowKind {
    /// Finder also lists the desktop, which isn't one.
    is_window: bool,
    size: [f64; 2],
}

fn main_window(windows: &[WindowKind]) -> Option<usize> {
    const SMALLEST: f64 = 100.0;
    let area = |i: &usize| windows[*i].size[0] * windows[*i].size[1];
    let first = windows.first()?;
    if first.is_window && first.size.iter().all(|side| *side >= SMALLEST) {
        return Some(0);
    }
    (0..windows.len())
        .filter(|i| windows[*i].is_window)
        .max_by(|a, b| area(a).total_cmp(&area(b)))
        .or(Some(0))
}

fn nodes(array: &CFType) -> Vec<Node> {
    let Some(array) = array.downcast::<CFArray>() else {
        return Vec::new();
    };
    // SAFETY: `downcast` checked that it's an array, and AX arrays hold CF objects.
    let array: CFArray<CFType> =
        unsafe { CFArray::wrap_under_get_rule(array.as_concrete_TypeRef()) };
    array.iter().filter_map(|node| as_node(&node)).collect()
}

pub fn app_with(pid: i32) -> Option<Wanted> {
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
    Some(Wanted {
        pid,
        name: app.localizedName().map(|name| name.to_string())?,
        id: app.bundleIdentifier().map(|id| id.to_string()),
    })
}

/// The running app named `wanted`, or the one in front. An app with a Dock icon comes before
/// its helpers, which can share its name.
pub fn running_app(wanted: Option<&str>) -> Result<Wanted, String> {
    let front = match wanted {
        Some(_) => None,
        None => Some(frontmost_external_pid().ok_or("No app is in front")?),
    };
    let named = |name: &str, whole: bool| {
        wanted.is_some_and(|wanted| {
            let (name, wanted) = (name.to_lowercase(), wanted.to_lowercase());
            name == wanted || (!whole && name.contains(&wanted))
        })
    };
    NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .filter_map(|app| {
            let pid = app.processIdentifier();
            let name = app.localizedName().map(|name| name.to_string());
            let helper = app.activationPolicy() != NSApplicationActivationPolicy::Regular;
            let rank = match (front, &name) {
                (Some(front), _) if pid == front => (false, false),
                (None, Some(name)) if named(name, false) => (helper, !named(name, true)),
                _ => return None,
            };
            let app = Wanted {
                pid,
                name: name.unwrap_or_else(|| "the app in front".into()),
                id: app.bundleIdentifier().map(|id| id.to_string()),
            };
            Some((rank, app))
        })
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, app)| app)
        .ok_or_else(|| match wanted {
            Some(wanted) => format!("No running app is named {wanted}"),
            None => "No app is in front".into(),
        })
}

/// Turns on `AXManualAccessibility` when it's off, which Electron apps need before they build a
/// tree. `AXEnhancedUserInterface` would also work but changes how the app's windows move, so it
/// stays alone.
fn expose(pid: i32, app: &Node, holder: Holder) {
    exposed().hold(pid, holder, || {
        let on = app
            .attribute(MANUAL_ACCESSIBILITY)
            .and_then(|value| value.downcast::<CFBoolean>())
            .is_some_and(bool::from);
        !on && set_manual_accessibility(app, true)
    });
}

fn set_manual_accessibility(app: &Node, on: bool) -> bool {
    let name = CFString::new(MANUAL_ACCESSIBILITY);
    let value = CFBoolean::from(on);
    // SAFETY: a live element, string and boolean.
    let error = unsafe {
        AXUIElementSetAttributeValue(app.raw(), name.as_concrete_TypeRef(), value.as_CFTypeRef())
    };
    error == OK
}

fn hide(pid: i32) {
    if let Some(app) = Node::app(pid) {
        set_manual_accessibility(&app, false);
    }
}

/// Turns `AXManualAccessibility` back off in the apps only `holder` prepared.
pub fn let_go(holder: Holder) {
    exposed().let_go(holder, hide);
}

/// Turns it back off everywhere, for good.
pub fn quit() {
    exposed().quit(hide);
}

fn node_at([x, y]: [f64; 2]) -> Option<Node> {
    // SAFETY: returns a new reference.
    let system = Node::owned(unsafe { AXUIElementCreateSystemWide() })?;
    system.limit_waiting();
    let mut found: CFTypeRef = std::ptr::null();
    // SAFETY: a live element and a place for the result.
    let error =
        unsafe { AXUIElementCopyElementAtPosition(system.raw(), x as f32, y as f32, &mut found) };
    if error != OK {
        return None;
    }
    let node = Node::owned(found)?;
    let ours = node.pid() == Some(std::process::id() as i32);
    (!ours).then_some(node)
}

/// The element showing at `point`, with how far to move the positions around it. Some apps
/// answer with the whole page, and one that reports positions in the wrong place also looks up
/// points there. Both get their page searched. `may_read` gets the pid of the app that answered.
fn shown_at(
    tree: &App,
    point: [f64; 2],
    may_read: impl Fn(i32) -> bool,
) -> Option<(Node, [f64; 2])> {
    let node = node_at(point)?;
    if !node.pid().is_some_and(may_read) {
        return None;
    }
    let (Some(page), _) = Page::around(&node) else {
        return Some((text_area_around(node), [0.0; 2]));
    };
    let shift = page.shift();
    if shift == [0.0; 2] && role(&node).as_deref() != Some(WEB_AREA) {
        return Some((text_area_around(node), shift));
    }
    let budget = Budget {
        nodes: NAMING_NODES,
        until: Instant::now() + NAMING_TIME,
    };
    let reported = [point[0] - shift[0], point[1] - shift[1]];
    let node = find::deepest(tree, page.area, reported, budget);
    Some((text_area_around(node), shift))
}

/// The text area `node` is in, or `node`. A rich text editor lists its paragraphs as elements,
/// whose text is as private as the text area's value.
fn text_area_around(node: Node) -> Node {
    let mut at = Some(node.clone());
    for _ in 0..MAX_ANCESTORS {
        let Some(around) = at else { break };
        match role(&around).as_deref() {
            Some(TEXT_AREA) => return around,
            Some(WEB_AREA) => break,
            _ => at = around.element_attribute("AXParent"),
        }
    }
    node
}

/// Gets an app to build its tree, which Chrome and Electron apps do only once something asks.
/// `holder` has to let go of it.
pub fn prepare(pid: i32, holder: Holder) {
    if let Some(app) = Node::app(pid) {
        // Chrome starts building its tree when an app reads this.
        let _ = role(&app);
        expose(pid, &app, holder);
    }
}

/// Names the element at `point`, or a nearby parent when it has neither an id nor text.
pub fn describe_at(point: [f64; 2], may_read: impl Fn(i32) -> bool) -> Option<String> {
    describe_around(point, may_read, |_| true)
}

/// As `describe_at`, but prefers a button, link or other control with text around the element,
/// because a click on a link's words is a click on the link.
pub fn describe_control_at(point: [f64; 2], may_read: impl Fn(i32) -> bool) -> Option<String> {
    describe_around(point, may_read, |element| {
        find::is_control(element) && element.label().is_some()
    })
}

/// Names the innermost element at `point` that is `wanted`, or else the innermost with a name.
fn describe_around(
    point: [f64; 2],
    may_read: impl Fn(i32) -> bool,
    wanted: impl Fn(&Element) -> bool,
) -> Option<String> {
    if !crate::ui::platform::accessibility_granted() {
        return None;
    }
    let tree = App::new();
    let (mut node, _) = shown_at(&tree, point, may_read)?;
    let mut innermost = None;
    for _ in 0..4 {
        let Some(element) = tree
            .element(&node)
            .filter(|element| element.role != WEB_AREA)
        else {
            break;
        };
        if element.is_named() {
            if wanted(&element) {
                return Some(find::describe(&element));
            }
            innermost.get_or_insert(element);
        }
        let Some(parent) = node.element_attribute("AXParent") else {
            break;
        };
        node = parent;
    }
    innermost.as_ref().map(find::describe)
}

/// Names what a circle goes around: the largest element that fits in `region`, starting from
/// the one at its center.
pub fn describe_in(region: Rect, may_read: impl Fn(i32) -> bool) -> Option<String> {
    if !crate::ui::platform::accessibility_granted() {
        return None;
    }
    let tree = App::new();
    let (mut node, shift) = shown_at(&tree, center(region), may_read)?;
    let mut best = None;
    for _ in 0..8 {
        let Some(element) = tree.element(&node) else {
            break;
        };
        let fits = element
            .frame
            .is_some_and(|frame| fits(moved(frame, shift), region));
        if element.role == WEB_AREA || (best.is_some() && !fits) {
            break;
        }
        if element.is_named() {
            best = Some(find::describe(&element));
        }
        let Some(parent) = node.element_attribute("AXParent") else {
            break;
        };
        node = parent;
    }
    best
}

fn center([x, y, w, h]: Rect) -> [f64; 2] {
    [x + w / 2.0, y + h / 2.0]
}

fn fits([x, y, w, h]: Rect, region: Rect) -> bool {
    let slack = [region[2] * 0.15, region[3] * 0.15];
    x >= region[0] - slack[0]
        && y >= region[1] - slack[1]
        && x + w <= region[0] + region[2] + slack[0]
        && y + h <= region[1] + region[3] + slack[1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_cut_to_what_shows() {
        let page = [0.0, 100.0, 800.0, 600.0];
        assert_eq!(
            intersect([10.0, 80.0, 100.0, 40.0], page),
            Some([10.0, 100.0, 100.0, 20.0])
        );
        assert_eq!(intersect([10.0, 40.0, 100.0, 40.0], page), None);
    }

    #[test]
    fn a_page_reported_beside_its_view_moves_onto_it() {
        // Ardia, with its sidebar open. The page reports x 0.
        let view = [328.5, 37.0, 1395.5, 1076.0];
        assert_eq!(shift([0.0, 41.0, 1395.0, 1076.0], view), [328.5, -4.0]);
        assert_eq!(shift([328.0, 37.0, 1395.0, 1076.0], view), [0.0; 2]);
        // Safari: a page taller than its view moves as it scrolls.
        let view = [0.0, 100.0, 1000.0, 800.0];
        assert_eq!(shift([0.0, -300.0, 1000.0, 3000.0], view), [0.0; 2]);
    }

    #[test]
    fn a_floating_panel_is_not_the_main_window() {
        let kind = |is_window: bool, w: f64, h: f64| WindowKind {
            is_window,
            size: [w, h],
        };
        let panel = kind(true, 64.0, 64.0);
        let editor = kind(true, 1400.0, 900.0);
        let desktop = kind(false, 1728.0, 1117.0);
        assert_eq!(main_window(&[kind(true, 400.0, 300.0), editor]), Some(0));
        assert_eq!(main_window(&[panel, editor]), Some(1));
        assert_eq!(main_window(&[desktop, kind(true, 800.0, 500.0)]), Some(1));
        assert_eq!(main_window(&[panel]), Some(0));
        assert_eq!(main_window(&[desktop]), Some(0));
        assert_eq!(main_window(&[]), None);
    }

    #[test]
    fn a_loose_circle_still_holds_its_element() {
        let circle = [100.0, 100.0, 200.0, 100.0];
        assert!(fits([90.0, 105.0, 190.0, 80.0], circle));
        assert!(!fits([0.0, 105.0, 400.0, 80.0], circle));
    }

    #[test]
    fn an_app_stays_exposed_until_its_last_holder_lets_go() {
        let off = std::cell::RefCell::new(Vec::new());
        let turn_off = |pid| off.borrow_mut().push(pid);
        let (first, second) = (Holder::Capture(1), Holder::Capture(2));
        let mut exposed = Exposed::default();
        exposed.hold(7, first, || true);
        exposed.hold(8, first, || true);
        exposed.hold(9, first, || false);
        exposed.hold(7, second, || panic!("it's on already"));

        exposed.let_go(first, turn_off);
        assert_eq!(off.take(), [8], "9 was on before, and 7 is still in use");
        exposed.let_go(second, turn_off);
        assert_eq!(off.take(), [7]);

        exposed.hold(7, second, || true);
        exposed.quit(turn_off);
        assert_eq!(off.take(), [7]);
        exposed.hold(7, second, || panic!("nothing would turn it off again"));
    }
}
