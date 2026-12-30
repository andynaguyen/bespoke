//! Finds the element an agent named in an app's accessibility tree. The search runs over the
//! `Tree` trait, so the tests need no running app.

use std::collections::VecDeque;
use std::time::Instant;

use crate::annotate::screens::Rect;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Element {
    /// The DOM `id` in a web page, or the accessibility identifier in a native app.
    pub id: Option<String>,
    /// Like `AXButton`.
    pub role: String,
    /// The title, description, value and placeholder that aren't empty.
    pub texts: Vec<String>,
    /// In global points.
    pub frame: Option<Rect>,
}

pub trait Tree {
    type Node: Clone;
    /// The element and its children, read together because each read is a round trip to the app.
    fn read(&self, node: &Self::Node) -> Option<(Element, Vec<Self::Node>)>;
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Query {
    pub id: Option<String>,
    pub text: Option<String>,
    /// Without the `AX` prefix and in lowercase, like `button`.
    pub role: Option<String>,
}

impl Query {
    pub fn is_empty(&self) -> bool {
        self.id.is_none() && self.text.is_none()
    }

    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(role) = &self.role {
            parts.push(format!("role {role}"));
        }
        if let Some(id) = &self.id {
            parts.push(format!("id \"{id}\""));
        }
        if let Some(text) = &self.text {
            parts.push(format!("text \"{text}\""));
        }
        parts.join(", ")
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Budget {
    pub nodes: usize,
    pub until: Instant,
}

#[derive(Debug)]
pub struct Search<N> {
    pub best: Option<(N, Element)>,
    /// Whether the app showed any web page content.
    pub saw_page: bool,
    /// Whether the budget ran out before the whole tree was read.
    pub cut_short: bool,
}

pub const WEB_AREA: &str = "AXWebArea";

const CONTROLS: [&str; 14] = [
    "AXButton",
    "AXLink",
    "AXTextField",
    "AXTextArea",
    "AXCheckBox",
    "AXRadioButton",
    "AXPopUpButton",
    "AXMenuButton",
    "AXMenuItem",
    "AXComboBox",
    "AXSlider",
    "AXSwitch",
    "AXHeading",
    "AXTabButton",
];

/// Searches breadth first. An id match ends the search. Text matches are ranked: the exact text
/// on a control, the exact text elsewhere, then text that contains it. Ties go to the page over
/// the browser's own toolbar and tabs, then to the smallest element.
pub fn find<T: Tree>(tree: &T, root: T::Node, query: &Query, budget: Budget) -> Search<T::Node> {
    let mut search = Search {
        best: None,
        saw_page: false,
        cut_short: false,
    };
    let wanted = query.text.as_deref().map(normalize);
    let mut best_rank = (u8::MAX, true, f64::MAX);
    let mut queue = VecDeque::from([(root, false)]);
    let mut read = 0;
    while let Some((node, in_page)) = queue.pop_front() {
        if read >= budget.nodes || Instant::now() >= budget.until {
            search.cut_short = true;
            break;
        }
        read += 1;
        let Some((element, children)) = tree.read(&node) else {
            continue;
        };
        search.saw_page |= in_page;
        let in_page = in_page || element.role == WEB_AREA;
        queue.extend(children.into_iter().map(|child| (child, in_page)));
        let area = element.frame.map_or(0.0, |[_, _, w, h]| w * h);
        if area <= 0.0 || !has_role(&element, query) {
            continue;
        }
        if query.id.is_some() && query.id == element.id {
            search.best = Some((node, element));
            return search;
        }
        let Some(rank) = wanted.as_deref().and_then(|want| rank(&element, want)) else {
            continue;
        };
        let rank = (rank, !in_page, area);
        if rank < best_rank {
            best_rank = rank;
            search.best = Some((node, element));
        }
    }
    search
}

/// The innermost element at `point`, starting from `root`. Of siblings that overlap, the last
/// one is on top.
pub fn deepest<T: Tree>(tree: &T, root: T::Node, point: [f64; 2], budget: Budget) -> T::Node {
    let holds =
        |[x, y, w, h]: Rect| (x..x + w).contains(&point[0]) && (y..y + h).contains(&point[1]);
    let mut read = 1;
    let mut children = tree.read(&root).map_or_else(Vec::new, |(_, below)| below);
    let mut at = root;
    while let Some(child) = children.pop() {
        if read >= budget.nodes || Instant::now() >= budget.until {
            break;
        }
        read += 1;
        if let Some((element, below)) = tree.read(&child)
            && element.frame.is_some_and(holds)
        {
            at = child;
            children = below;
        }
    }
    at
}

pub fn moved([x, y, w, h]: Rect, [dx, dy]: [f64; 2]) -> Rect {
    [x + dx, y + dy, w, h]
}

fn rank(element: &Element, want: &str) -> Option<u8> {
    if want.is_empty() {
        return None;
    }
    let texts: Vec<String> = element.texts.iter().map(|text| normalize(text)).collect();
    if texts.iter().any(|text| text == want) {
        let control = CONTROLS.contains(&element.role.as_str());
        return Some(u8::from(!control));
    }
    texts.iter().any(|text| text.contains(want)).then_some(2)
}

fn has_role(element: &Element, query: &Query) -> bool {
    query.role.as_deref().is_none_or(|role| {
        let own = plain_role(&element.role).replace(' ', "");
        let role = role.to_lowercase().replace([' ', '-', '_'], "");
        own == role.strip_prefix("ax").unwrap_or(&role)
    })
}

fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['…', ':'])
        .to_lowercase()
}

/// `AXTextField` as `text field`.
pub fn plain_role(role: &str) -> String {
    let mut out = String::new();
    for c in role.strip_prefix("AX").unwrap_or(role).chars() {
        if c.is_uppercase() && !out.is_empty() {
            out.push(' ');
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// The element's role and id, like `button (#apply)`. Leaves out its text, which can be what
/// the user typed or received.
pub fn role_and_id(element: &Element) -> String {
    let element = Element {
        texts: Vec::new(),
        ..element.clone()
    };
    describe(&element)
}

const MAX_LABEL: usize = 60;

/// Names an element for the agent, like `button "Apply" (#apply)`.
pub fn describe(element: &Element) -> String {
    let mut out = match element.role.as_str() {
        "" | "AXGroup" | "AXUnknown" => "element".to_owned(),
        role => plain_role(role),
    };
    if let Some(text) = element.texts.first() {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut label: String = text.chars().take(MAX_LABEL).collect();
        if label.len() < text.len() {
            label.push('…');
        }
        out.push_str(&format!(" \"{label}\""));
    }
    if let Some(id) = &element.id {
        out.push_str(&format!(" (#{id})"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    struct Page(Vec<(Element, Vec<usize>)>);

    impl Tree for Page {
        type Node = usize;
        fn read(&self, node: &usize) -> Option<(Element, Vec<usize>)> {
            self.0.get(*node).cloned()
        }
    }

    fn element(role: &str, id: &str, text: &str, size: f64) -> Element {
        Element {
            id: (!id.is_empty()).then(|| id.to_owned()),
            role: role.into(),
            texts: if text.is_empty() {
                Vec::new()
            } else {
                vec![text.into()]
            },
            frame: Some([0.0, 0.0, size, 10.0]),
        }
    }

    fn checkout() -> Page {
        Page(vec![
            (element("AXWindow", "", "Apply - Chrome", 900.0), vec![1, 2]),
            (element("AXRadioButton", "", "Apply", 20.0), vec![]),
            (element(WEB_AREA, "", "Checkout", 800.0), vec![3]),
            (element("AXGroup", "discount", "", 300.0), vec![4, 5, 7]),
            (
                element("AXStaticText", "", "Apply a discount code", 200.0),
                vec![],
            ),
            (element("AXButton", "apply", "Apply", 60.0), vec![6]),
            (element("AXStaticText", "", "Apply", 40.0), vec![]),
            (element("AXButton", "", "Order  total:", 0.0), vec![]),
        ])
    }

    fn search(query: Query, nodes: usize) -> Search<usize> {
        let budget = Budget {
            nodes,
            until: Instant::now() + Duration::from_secs(5),
        };
        find(&checkout(), 0, &query, budget)
    }

    fn found(query: Query) -> Option<usize> {
        search(query, 100).best.map(|(node, _)| node)
    }

    fn text(text: &str) -> Query {
        Query {
            text: Some(text.into()),
            ..Query::default()
        }
    }

    #[test]
    fn an_id_names_one_element() {
        let id = |id: &str| Query {
            id: Some(id.into()),
            ..Query::default()
        };
        assert_eq!(found(id("discount")), Some(3));
        assert_eq!(found(id("nope")), None);
    }

    #[test]
    fn text_prefers_the_control_in_the_page() {
        assert_eq!(found(text(" apply ")), Some(5));
        assert_eq!(found(text("discount code")), Some(4));
        let role = Query {
            role: Some("static text".into()),
            ..text("Apply")
        };
        assert_eq!(found(role), Some(6));
    }

    #[test]
    fn elements_without_a_size_are_skipped() {
        assert_eq!(found(text("Order total")), None);
    }

    #[test]
    fn a_small_budget_is_reported() {
        let search = search(text("discount code"), 2);
        assert!(search.best.is_none() && search.cut_short && !search.saw_page);
    }

    #[test]
    fn a_point_names_the_innermost_element_on_top() {
        let budget = Budget {
            nodes: 100,
            until: Instant::now() + Duration::from_secs(5),
        };
        let at = |x: f64, y: f64| deepest(&checkout(), 2, [x, y], budget);
        assert_eq!(at(30.0, 5.0), 6);
        assert_eq!(at(50.0, 5.0), 5);
        assert_eq!(at(150.0, 5.0), 4);
        assert_eq!(at(500.0, 5.0), 2);
        assert_eq!(at(30.0, 50.0), 2);
    }

    #[test]
    fn describes_elements_for_the_agent() {
        assert_eq!(
            describe(&element("AXTextField", "code", "Discount code", 9.0)),
            "text field \"Discount code\" (#code)"
        );
        assert_eq!(describe(&element("AXGroup", "", "", 9.0)), "element");
    }
}
