use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::annotate::screens::Rect;

pub type WindowPoint = [f64; 2];

#[derive(Debug, PartialEq)]
pub struct Places {
    element_centers: HashMap<String, WindowPoint>,
    window_size: [f64; 2],
    points_per_pixel: Option<[f64; 2]>,
}

impl Places {
    pub fn read(state: &Value) -> Option<Self> {
        let [x, y, w, h] = rect(&state["window_bounds"])?;
        let element_centers = state["elements"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|element| {
                let side = |name: &str| element["frame"][name].as_f64();
                let center = [
                    side("x")? - x + side("w")? / 2.0,
                    side("y")? - y + side("h")? / 2.0,
                ];
                Some((element["element_token"].as_str()?.to_owned(), center))
            })
            .collect();
        let pixels = |side: &str| state[side].as_f64().filter(|pixels| *pixels > 0.0);
        let points_per_pixel = pixels("screenshot_width")
            .zip(pixels("screenshot_height"))
            .map(|(across, down)| [w / across, h / down]);
        Some(Self {
            element_centers,
            window_size: [w, h],
            points_per_pixel,
        })
    }

    pub fn find_in_window(&self, arguments: &Map<String, Value>) -> Option<WindowPoint> {
        let number = |name: &str| arguments.get(name).and_then(Value::as_f64);
        let [x, y] = match arguments.get("element_token").and_then(Value::as_str) {
            Some(token) => *self.element_centers.get(token)?,
            None => {
                let [across, down] = self.points_per_pixel?;
                [number("x")? * across, number("y")? * down]
            }
        };
        let [w, h] = self.window_size;
        ((0.0..=w).contains(&x) && (0.0..=h).contains(&y)).then_some([x, y])
    }
}

pub fn rect(bounds: &Value) -> Option<Rect> {
    let side = |name: &str| bounds[name].as_f64();
    Some([side("x")?, side("y")?, side("width")?, side("height")?])
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_cursor_goes_to_the_middle_of_what_the_agent_picked() {
        let places = Places::read(&json!({
            "window_bounds": {"x": 100.0, "y": 50.0, "width": 400.0, "height": 300.0},
            "screenshot_width": 800,
            "screenshot_height": 600,
            "elements": [
                {"element_token": "s1:1", "frame": {"x": 120.0, "y": 70.0, "w": 40.0, "h": 20.0}},
                {"element_token": "s1:2", "frame": {"x": 120.0, "y": 900.0, "w": 40.0, "h": 20.0}},
                {"element_token": "s1:3", "frame": null},
            ],
        }))
        .unwrap();
        let find = |arguments: Value| places.find_in_window(arguments.as_object().unwrap());
        assert_eq!(find(json!({"element_token": "s1:1"})), Some([40.0, 30.0]));
        assert_eq!(find(json!({"x": 200, "y": 100})), Some([100.0, 50.0]));
        for nowhere in [
            json!({"element_token": "s1:2"}),
            json!({"element_token": "s1:3"}),
            json!({"key": "return"}),
        ] {
            assert_eq!(find(nowhere.clone()), None, "{nowhere}");
        }
        assert_eq!(Places::read(&json!({})), None);
    }
}
