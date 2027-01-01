use std::collections::VecDeque;
use std::time::Instant;

use crate::annotate::screens::Rect;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Element {
    pub id: Option<String>,
    pub role: String,
    pub texts: Vec<String>,
    /// The one of `texts` that is what the element holds.
    pub value: Option<String>,
    pub frame: Option<Rect>,
}

impl Element {
    /// The text that names it. A text area's value doesn't, because that can be a whole document
    /// or terminal, most of it out of view.
    pub fn label(&self) -> Option<&String> {
        let names_it =
            |text: &&String| self.role != TEXT_AREA || self.value.as_ref() != Some(*text);
        self.texts.iter().find(names_it)
    }

    pub fn is_named(&self) -> bool {
        self.id.is_some() || self.label().is_some()
    }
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
    pub saw_page: bool,
    pub cut_short: bool,
}

pub const WEB_AREA: &str = "AXWebArea";
pub const TEXT_AREA: &str = "AXTextArea";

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
        return Some(u8::from(!is_control(element)));
    }
    texts.iter().any(|text| text.contains(want)).then_some(2)
}

pub fn is_control(element: &Element) -> bool {
    CONTROLS.contains(&element.role.as_str())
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

pub fn role_and_id(element: &Element) -> String {
    let element = Element {
        texts: Vec::new(),
        ..element.clone()
    };
    describe(&element)
}

const MAX_LABEL: usize = 60;

pub fn describe(element: &Element) -> String {
    let mut out = match element.role.as_str() {
        "" | "AXGroup" | "AXUnknown" => "element".to_owned(),
        role => plain_role(role),
    };
    if let Some(text) = element.label() {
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
            value: None,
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
        let text_area = |value: &str, placeholder: &str| Element {
            texts: [value, placeholder].map(String::from).to_vec(),
            value: Some(value.into()),
            ..element("AXTextArea", "", "", 9.0)
        };
        assert_eq!(
            describe(&text_area("$ export TOKEN=abc", "Ask anything")),
            "text area \"Ask anything\""
        );
    }
}
