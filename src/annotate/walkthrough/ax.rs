//! Reads other apps' windows through macOS Accessibility: finds the element an agent named,
//! follows it as the page scrolls, and names the element under a mark. Every call here is a
//! round trip to the other app, so none of it runs on the main thread.

use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFGetTypeID, CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::string::{CFString, CFStringRef};
use objc2_app_kit::NSWorkspace;

use super::find::{self, Budget, Element, Query, Search, Tree, WEB_AREA};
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
const MANUAL_ACCESSIBILITY: &str = "AXManualAccessibility";

/// The apps whose `AXManualAccessibility` was off until `expose` turned it on.
static EXPOSED: Mutex<Option<HashSet<i32>>> = Mutex::new(None);

#[derive(Clone)]
pub struct Node(CFType);

// SAFETY: an AXUIElement is an immutable token (a pid and a remote id). The AX functions that
// take it send a message to the other app and can run on any thread.
unsafe impl Send for Node {}
// SAFETY: as above.
unsafe impl Sync for Node {}

impl Node {
    /// Takes over a reference a `Create` or `Copy` function returned.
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

    /// Asks the app to scroll the element into view. Apps that can't ignore it.
    fn scroll_to_visible(&self) {
        let action = CFString::new("AXScrollToVisible");
        // SAFETY: a live element and string.
        unsafe { AXUIElementPerformAction(self.raw(), action.as_concrete_TypeRef()) };
    }
}

/// An element to follow, with the window and the page viewport that cut it off.
pub struct Followed {
    node: Node,
    around: Vec<Node>,
}

impl Followed {
    pub fn new(node: Node) -> Self {
        let mut around: Vec<Node> = node.element_attribute("AXWindow").into_iter().collect();
        let mut above = Some(node.clone());
        for _ in 0..60 {
            let Some(at) = above else { break };
            above = at.element_attribute("AXParent");
            // A page's own frame is as tall as its content. The scroll area around it is what
            // shows.
            if role(&at).as_deref() == Some(WEB_AREA) {
                around.extend(above);
                break;
            }
        }
        Self { node, around }
    }

    /// The part of the element that shows. `Err` when the element is gone, as when the page
    /// drew it anew, and `Ok(None)` when it's scrolled out of view.
    pub fn visible_frame(&self) -> Result<Option<Rect>, Gone> {
        let mut shown = self.node.frame().ok_or(Gone)?;
        for frame in self.around.iter().filter_map(Node::frame) {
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

/// One app's accessibility tree.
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
        };
        let children = nodes(&values[9]);
        Some((element, children))
    }
}

pub struct Found {
    pub node: Node,
    pub element: Element,
}

/// Finds an element in the front window of the app named `app`, or of the app in front, and
/// scrolls it into view with `scroll`. The error says what to try instead.
pub fn find(app: Option<&str>, query: &Query, scroll: bool) -> Result<Found, String> {
    if !crate::ui::platform::accessibility_granted() {
        return Err(
            "Bespoke doesn't have the Accessibility permission, so it can't look up \
             elements. Pass `rect` instead."
                .into(),
        );
    }
    let (pid, name) = running_app(app)?;
    let root = Node::app(pid).ok_or_else(|| format!("{name} has no accessibility tree"))?;
    // Chrome starts building its tree when an app reads this.
    let _ = role(&root);
    expose(pid, &root);
    let window =
        front_window(&root).ok_or_else(|| format!("{name} has no window open on this screen"))?;
    let until = Instant::now() + SEARCH_TIME;
    let budget = Budget {
        nodes: SEARCH_NODES,
        until,
    };
    let tree = App::new();
    loop {
        let Search {
            best,
            saw_page,
            cut_short,
        } = find::find(&tree, window.clone(), query, budget);
        if let Some((node, element)) = best {
            node.limit_waiting();
            if scroll {
                node.scroll_to_visible();
            }
            return Ok(Found { node, element });
        }
        if cut_short || Instant::now() + RETRY_AFTER >= until {
            let why = if cut_short {
                " before the search ran out of time"
            } else if saw_page {
                ""
            } else {
                ". Its window showed no web page content"
            };
            return Err(format!(
                "Found nothing with {} in {name}{why}. Check that the right page is in front, \
                 or pass `rect`.",
                query.describe()
            ));
        }
        std::thread::sleep(RETRY_AFTER);
    }
}

/// The window an app would type into, or its first one. An app can name itself instead of a
/// window, as while the screen is locked, and a search of that would go in circles.
fn front_window(app: &Node) -> Option<Node> {
    let is_window = |node: &Node| role(node).is_some_and(|role| role != "AXApplication");
    ["AXFocusedWindow", "AXMainWindow"]
        .into_iter()
        .filter_map(|name| app.element_attribute(name))
        .find(is_window)
        .or_else(|| {
            let windows = app.attribute("AXWindows")?;
            nodes(&windows).into_iter().find(is_window)
        })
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

fn running_app(wanted: Option<&str>) -> Result<(i32, String), String> {
    let apps = NSWorkspace::sharedWorkspace().runningApplications();
    let named = |pid: i32| {
        apps.iter()
            .find(|app| app.processIdentifier() == pid)
            .and_then(|app| app.localizedName())
            .map_or_else(|| "the app in front".to_owned(), |name| name.to_string())
    };
    let Some(wanted) = wanted else {
        let pid = frontmost_external_pid().ok_or("No app is in front")?;
        return Ok((pid, named(pid)));
    };
    let lower = wanted.to_lowercase();
    let names = || {
        apps.iter().filter_map(|app| {
            let name = app.localizedName()?.to_string();
            Some((app.processIdentifier(), name))
        })
    };
    names()
        .find(|(_, name)| name.to_lowercase() == lower)
        .or_else(|| names().find(|(_, name)| name.to_lowercase().contains(&lower)))
        .ok_or_else(|| format!("No running app is named {wanted}"))
}

/// Turns on `AXManualAccessibility` when it's off, which Electron apps need before they build a
/// tree. `restore` turns it back off. `AXEnhancedUserInterface` would also work but changes how
/// the app's windows move, so it stays alone.
fn expose(pid: i32, app: &Node) {
    let mut exposed = EXPOSED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let exposed = exposed.get_or_insert_with(HashSet::new);
    if exposed.contains(&pid) {
        return;
    }
    let on = app
        .attribute(MANUAL_ACCESSIBILITY)
        .and_then(|value| value.downcast::<CFBoolean>())
        .is_some_and(bool::from);
    if !on && set_manual_accessibility(app, true) {
        exposed.insert(pid);
    }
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

/// Turns `AXManualAccessibility` back off in the apps `expose` turned it on for.
pub fn restore() {
    let exposed = EXPOSED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
        .unwrap_or_default();
    for app in exposed.into_iter().filter_map(Node::app) {
        set_manual_accessibility(&app, false);
    }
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

/// Names the element at `point`, or a nearby parent when it has neither an id nor text.
pub fn describe_at(point: [f64; 2]) -> Option<String> {
    if !crate::ui::platform::accessibility_granted() {
        return None;
    }
    let tree = App::new();
    let mut node = node_at(point)?;
    for _ in 0..4 {
        let element = tree.element(&node)?;
        if element.role == WEB_AREA {
            return None;
        }
        if element.id.is_some() || !element.texts.is_empty() {
            return Some(find::describe(&element));
        }
        node = node.element_attribute("AXParent")?;
    }
    None
}

/// Names what a circle goes around: the largest element that fits in `region`, starting from
/// the one at its center.
pub fn describe_in(region: Rect) -> Option<String> {
    if !crate::ui::platform::accessibility_granted() {
        return None;
    }
    let tree = App::new();
    let center = [region[0] + region[2] / 2.0, region[1] + region[3] / 2.0];
    let mut node = node_at(center)?;
    let mut best = None;
    for _ in 0..8 {
        let Some(element) = tree.element(&node) else {
            break;
        };
        let fits = element.frame.is_some_and(|frame| fits(frame, region));
        if element.role == WEB_AREA || (best.is_some() && !fits) {
            break;
        }
        if element.id.is_some() || !element.texts.is_empty() {
            best = Some(find::describe(&element));
        }
        let Some(parent) = node.element_attribute("AXParent") else {
            break;
        };
        node = parent;
    }
    best
}

/// Whether `frame` is inside `region`, with some room for a loose circle.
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
    fn a_loose_circle_still_holds_its_element() {
        let circle = [100.0, 100.0, 200.0, 100.0];
        assert!(fits([90.0, 105.0, 190.0, 80.0], circle));
        assert!(!fits([0.0, 105.0, 400.0, 80.0], circle));
    }

    #[test]
    fn without_the_permission_a_search_says_what_to_do() {
        if crate::ui::platform::accessibility_granted() {
            return;
        }
        let error = find(None, &Query::default(), true)
            .err()
            .unwrap_or_default();
        assert!(error.contains("Pass `rect`"), "{error}");
        assert!(describe_at([10.0, 10.0]).is_none());
    }
}
