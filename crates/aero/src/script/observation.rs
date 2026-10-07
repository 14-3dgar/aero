//! Owned observations of the shared native layout, never a retained DOM borrow.
use super::view::ViewState;
use crate::{
    dom::{Document, NodeId},
    protocol,
    render::{BoxFragment, BoxPseudo, Rect},
};
use aero_style::{ComputedStyle, Direction, shorthand_longhands};
use std::collections::HashMap;

type Owner = (NodeId, Option<BoxPseudo>);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    document: NodeId,
    revision: u64,
    view: u64,
}

#[derive(Default)]
pub(super) struct ObservationCache {
    key: Option<Key>,
    snapshot: Option<Snapshot>,
    #[cfg(test)]
    pub builds: usize,
}

pub(super) struct Snapshot {
    boxes: HashMap<Owner, Vec<BoxFragment>>,
    styles: HashMap<Owner, ComputedStyle>,
}

impl ObservationCache {
    pub fn get(
        &mut self,
        document: &Document,
        view: &ViewState,
        revision: u64,
    ) -> anyhow::Result<&Snapshot> {
        let key = Key {
            document: document.root,
            revision,
            view: view.generation,
        };
        if self.key != Some(key) {
            // A failed observation must not poison a previously valid entry.
            let snapshot = Snapshot::build(document, view)?;
            self.snapshot = Some(snapshot);
            self.key = Some(key);
            #[cfg(test)]
            {
                self.builds += 1;
            }
        }
        Ok(self.snapshot.as_ref().expect("matching observation"))
    }
}

impl Snapshot {
    fn build(document: &Document, view: &ViewState) -> anyhow::Result<Self> {
        let inputs = &view.inputs;
        let prepared = protocol::prepare_layout(
            document,
            inputs.width,
            inputs.height,
            inputs.url.as_deref(),
            &inputs.resources,
            false,
        )?;
        let mut boxes: HashMap<Owner, Vec<BoxFragment>> = HashMap::new();
        for fragment in prepared.display_list.boxes {
            boxes
                .entry((fragment.metrics.node, fragment.metrics.pseudo))
                .or_default()
                .push(fragment);
        }
        let mut styles = HashMap::new();
        if let Some(styled) = prepared.styled {
            styles.extend(styled.tree.styles.into_iter().map(|(element, style)| {
                ((element.id, None), std::sync::Arc::unwrap_or_clone(style))
            }));
            styles.extend(styled.tree.pseudo_styles.into_iter().map(
                |((element, pseudo), style)| {
                    (
                        (element.id, Some(pseudo.into())),
                        std::sync::Arc::unwrap_or_clone(style),
                    )
                },
            ));
        }
        Ok(Self { boxes, styles })
    }

    pub fn rects(&self, node: NodeId, scroll: f32, height: f32) -> Vec<Rect> {
        self.boxes
            .get(&(node, None))
            .into_iter()
            .flatten()
            .map(|fragment| fragment.client_rect(scroll, height))
            .collect()
    }

    fn owner(node: NodeId, pseudo: &str) -> Option<Owner> {
        Some((
            node,
            match pseudo {
                ":before" | "::before" => Some(BoxPseudo::Before),
                ":after" | "::after" => Some(BoxPseudo::After),
                "::marker" => Some(BoxPseudo::Marker),
                value if !value.starts_with(':') => None,
                _ => return None,
            },
        ))
    }

    pub fn names(&self, node: NodeId, pseudo: &str) -> Vec<String> {
        let Some(style) = Self::owner(node, pseudo).and_then(|owner| self.styles.get(&owner))
        else {
            return Vec::new();
        };
        let mut names = supported_longhands().to_vec();
        names.extend(
            style
                .custom_properties
                .iter()
                .flat_map(|map| map.keys().map(ToString::to_string)),
        );
        names
    }

    pub fn resolved(&self, node: NodeId, pseudo: &str, property: &str) -> String {
        let Some(owner) = Self::owner(node, pseudo) else {
            return String::new();
        };
        let Some(style) = self.styles.get(&owner) else {
            return String::new();
        };
        if property.starts_with("--") {
            return style
                .custom_properties
                .as_ref()
                .and_then(|map| map.get(property))
                .map_or(String::new(), ToString::to_string);
        }
        let property = property.to_ascii_lowercase();
        let Some(ids) = shorthand_longhands(&property) else {
            return String::new();
        };
        let metrics = self
            .boxes
            .get(&owner)
            .and_then(|boxes| boxes.first())
            .map(|fragment| &fragment.metrics);
        let values: Vec<_> = ids
            .into_iter()
            .map(|id| {
                let id = if style.direction == Direction::Rtl
                    && (property.contains("-inline-")
                        || property.starts_with("border-start-")
                        || property.starts_with("border-end-"))
                {
                    id.mirrored()
                } else {
                    id
                };
                super::computed_style::value(style, metrics, id)
            })
            .collect();
        if values.len() == 1 {
            return values[0].clone();
        }
        // Common axis/side shorthands share their resolved longhand values.
        // Complex shorthand canonicalization remains separate from longhands.
        if matches!(
            property.as_str(),
            "margin" | "padding" | "inset" | "border-width" | "border-style" | "border-color"
        ) {
            let mut n = values.len();
            if n == 4 && values[3] == values[1] {
                n = 3;
            }
            if n == 3 && values[2] == values[0] {
                n = 2;
            }
            if n == 2 && values[1] == values[0] {
                n = 1;
            }
            return values[..n].join(" ");
        }
        if values.len() == 2
            && (property.contains("-inline")
                || property.contains("-block")
                || matches!(property.as_str(), "overflow" | "gap" | "grid-gap"))
        {
            return if values[0] == values[1] {
                values[0].clone()
            } else {
                values.join(" ")
            };
        }
        String::new()
    }
}

fn supported_longhands() -> &'static [String] {
    static NAMES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        super::cssom::properties()
            .into_iter()
            .filter(|name| shorthand_longhands(name).is_some_and(|ids| ids.len() == 1))
            .collect()
    })
}

pub(super) fn rect_json(rect: Rect) -> serde_json::Value {
    // JSON cannot encode nonfinite native results. Preserve the unrestricted
    // double value through a string rather than accidentally turning null into 0.
    let number = |value: f32| {
        if value.is_finite() {
            serde_json::json!(value)
        } else {
            serde_json::json!(if value.is_nan() {
                "NaN"
            } else if value.is_sign_negative() {
                "-Infinity"
            } else {
                "Infinity"
            })
        }
    };
    serde_json::json!({ "x":number(rect.x), "y":number(rect.y),
        "width":number(rect.width), "height":number(rect.height) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::{ScriptView, ScriptViewport};

    #[test]
    fn json_geometry_preserves_nonfinite_values_across_the_ffi_boundary() {
        let value = rect_json(Rect {
            x: f32::NAN,
            y: f32::INFINITY,
            width: f32::NEG_INFINITY,
            height: 0.,
        });
        assert_eq!(value["x"], "NaN");
        assert_eq!(value["y"], "Infinity");
        assert_eq!(value["width"], "-Infinity");
        assert_eq!(value["height"], 0.);
    }

    #[test]
    fn public_style_reads_use_final_metrics_and_refresh_without_retaining_borrows() {
        let mut document=crate::parser::parse(br#"<!doctype html><style>
            body{margin:0} #parent{width:200px;container-type:inline-size;--Inherited:yes}
            #box{width:50%;height:30px;padding:5px 10px;border:2px solid;line-height:1.5;transform:scale(2);--Answer:blue;--cycle:var(--cycle)}
            #box::before{content:'hello';display:block;width:30px;height:10px;color:rgb(2,3,4)}
            #query{width:10px} @container(min-width:150px){#query{width:77px}}
            </style><div id=parent><div id=box></div><div id=query></div></div>"#).unwrap();
        let box_node = document.get_element_by_id("box").unwrap();
        let parent = document.get_element_by_id("parent").unwrap();
        let query = document.get_element_by_id("query").unwrap();
        let view = ViewState::new(Default::default()).unwrap();
        let mut cache = ObservationCache::default();
        let snapshot = cache.get(&document, &view, 0).unwrap();
        for (name, expected) in [
            ("width", "100px"),
            ("height", "30px"),
            ("padding", "5px 10px"),
            ("line-height", "24px"),
            ("transform", "matrix(2, 0, 0, 2, 0, 0)"),
            ("--Answer", "blue"),
            ("--Inherited", "yes"),
        ] {
            assert_eq!(snapshot.resolved(box_node, "", name), expected, "{name}");
        }
        assert_eq!(snapshot.resolved(query, "", "width"), "77px");
        assert_eq!(snapshot.rects(box_node, 0., 600.)[0].width, 248.);
        assert_eq!(snapshot.resolved(box_node, "::before", "width"), "30px");
        assert_eq!(
            snapshot.resolved(box_node, ":before", "content"),
            "\"hello\""
        );
        assert_eq!(snapshot.resolved(box_node, "::bogus", "width"), "");
        assert!(snapshot.names(box_node, "::bogus").is_empty());
        assert_eq!(snapshot.resolved(box_node, "", "--cycle"), "");
        let names = snapshot.names(box_node, "");
        assert!(!names.iter().any(|name| name == "--cycle"));
        let ordinary: Vec<_> = names
            .iter()
            .filter(|name| !name.starts_with("--"))
            .collect();
        assert!(ordinary.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(
            cache.builds, 1,
            "all property/geometry reads share a layout"
        );
        document
            .set_attribute(parent, "style", "width:240px")
            .unwrap();
        let snapshot = cache.get(&document, &view, 1).unwrap();
        assert_eq!(snapshot.resolved(box_node, "", "width"), "120px");
        assert_eq!(cache.builds, 2);
        document.detach(box_node).unwrap();
        let snapshot = cache.get(&document, &view, 2).unwrap();
        assert_eq!(snapshot.resolved(box_node, "", "width"), "");
        assert!(snapshot.names(box_node, "").is_empty());
    }

    #[test]
    fn observations_are_lazy_shared_and_refresh_after_mutation_view_and_resource_changes() {
        let mut document = crate::parser::parse(
            br#"<!doctype html><link rel=stylesheet href=site.css><style>
          body{margin:0} #box{width:40px;height:20px} @media(min-width:500px){#box{width:80px}}
        </style><div id=box></div>"#,
        )
        .unwrap();
        let node = document.get_element_by_id("box").unwrap();
        let mut view = ViewState::new(ScriptView {
            width: 320,
            height: 200,
            url: Some("file:///test/index.html".into()),
            ..Default::default()
        })
        .unwrap();
        let mut cache = ObservationCache::default();
        assert_eq!(cache.builds, 0);
        let old = cache
            .get(&document, &view, 0)
            .unwrap()
            .rects(node, 0., 200.);
        assert_eq!(old[0].width, 40.);
        assert_eq!(
            cache
                .get(&document, &view, 0)
                .unwrap()
                .resolved(node, "", "width"),
            "40px"
        );
        assert_eq!(cache.builds, 1);
        document
            .set_attribute(node, "style", "height:30px")
            .unwrap();
        document.set_attribute(node, "class", "changed").unwrap();
        assert_eq!(cache.builds, 1, "mutations alone do not build a layout");
        assert_eq!(
            cache
                .get(&document, &view, 2)
                .unwrap()
                .rects(node, 0., 200.)[0]
                .height,
            30.
        );
        assert_eq!(
            cache.builds, 2,
            "unobserved mutations share the next layout"
        );
        view.viewport(ScriptViewport {
            width: 640,
            height: 300,
            scroll_y: 10.,
        })
        .unwrap();
        let rect = cache
            .get(&document, &view, 2)
            .unwrap()
            .rects(node, 10., 300.)[0];
        assert_eq!((rect.width, rect.y), (80., -10.));
        assert_eq!(cache.builds, 3);
        view.supply(protocol::Resource {
            url: "file:///test/site.css".into(),
            bytes: Some(b"#box{width:99px!important}".to_vec()),
        })
        .unwrap();
        assert_eq!(
            cache
                .get(&document, &view, 2)
                .unwrap()
                .rects(node, 10., 300.)[0]
                .width,
            99.
        );
        assert_eq!(cache.builds, 4);
        assert_eq!(old[0].width, 40., "earlier observations are snapshots");
        document.detach(node).unwrap();
        assert!(
            cache
                .get(&document, &view, 3)
                .unwrap()
                .rects(node, 10., 300.)
                .is_empty()
        );
        assert_eq!(
            cache
                .get(&document, &view, 3)
                .unwrap()
                .resolved(node, "", "width"),
            ""
        );
        assert_eq!(cache.builds, 5);
    }

    #[test]
    fn final_container_styles_agree_with_geometry_and_failed_reads_do_not_poison_cache() {
        let document=crate::parser::parse(br#"<!doctype html><style>body{margin:0} #container{width:200px;container-type:inline-size} #box{width:10px;height:20px;--Answer:ok} @container(min-width:150px){#box{width:77px}}</style><div id=container><div id=box></div></div>"#).unwrap();
        let node = document.get_element_by_id("box").unwrap();
        let mut view = ViewState::new(Default::default()).unwrap();
        let mut cache = ObservationCache::default();
        let snapshot = cache.get(&document, &view, 0).unwrap();
        assert_eq!(snapshot.resolved(node, "", "width"), "77px");
        assert_eq!(snapshot.rects(node, 0., 600.)[0].width, 77.);
        assert_eq!(snapshot.resolved(node, "", "--Answer"), "ok");
        assert_eq!(snapshot.resolved(node, "", "--answer"), "");
        let generation = view.generation;
        view.inputs.width = 0;
        view.generation += 1;
        assert!(cache.get(&document, &view, 0).is_err());
        assert_eq!(cache.builds, 1);
        view.inputs.width = 800;
        view.generation = generation;
        assert_eq!(
            cache
                .get(&document, &view, 0)
                .unwrap()
                .resolved(node, "", "width"),
            "77px"
        );
        assert_eq!(cache.builds, 1);
        let fresh =
            crate::parser::parse(b"<div id=box style='width:13px;height:20px'></div>").unwrap();
        let fresh_node = fresh.get_element_by_id("box").unwrap();
        assert_eq!(
            cache
                .get(&fresh, &view, 0)
                .unwrap()
                .rects(fresh_node, 0., 600.)[0]
                .width,
            13.
        );
        assert_eq!(cache.builds, 2, "document identity belongs to the key");
    }
}
