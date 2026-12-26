//! The mapping table `case/mapping.json` (data, not code) and the shape summary
//! `case/shapes-light.json` generated from it.

use crate::{ExportError, Result};
use flown6_catalog::Description;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

pub const MAPPING_JSON: &str = include_str!("../../case/mapping.json");
pub const SHAPES_LIGHT_JSON: &str = include_str!("../../case/shapes-light.json");

#[derive(Debug, Deserialize)]
pub struct Mapping {
    pub case_version: String,
    pub uco_version: String,
    pub fallback_class: String,
    pub class_aliases: BTreeMap<String, String>,
    /// Additional types per class (anticipating UCO 2.0.0, e.g. OperatingSystem ⊂ Software).
    #[serde(default)]
    pub extra_types: BTreeMap<String, Vec<String>>,
    pub objects: BTreeMap<String, ObjectSpec>,
    pub classes: BTreeMap<String, ClassSpec>,
}

/// A standalone object deduplicated by its value (account, URL, phone account).
#[derive(Debug, Deserialize)]
pub struct ObjectSpec {
    pub class: String,
    pub facet: String,
    pub property: String,
    /// The value identifies an account: deduplicated by the rules of `case/identity.rs`.
    #[serde(default)]
    pub account: bool,
}

#[derive(Debug, Deserialize)]
pub struct ClassSpec {
    pub facets: Vec<FacetSpec>,
}

#[derive(Debug, Deserialize)]
pub struct FacetSpec {
    #[serde(rename = "type")]
    pub ty: String,
    pub properties: Vec<PropSpec>,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    #[serde(rename = "string")]
    String,
    #[serde(rename = "integer")]
    Integer,
    #[serde(rename = "decimal")]
    Decimal,
    #[serde(rename = "boolean")]
    Boolean,
    #[serde(rename = "datetime")]
    Datetime,
    #[serde(rename = "anyURI")]
    AnyUri,
    #[serde(rename = "object")]
    Object,
    #[serde(rename = "inline")]
    Inline,
}

#[derive(Debug, Deserialize)]
pub struct PropSpec {
    pub property: String,
    pub kind: Kind,
    #[serde(default)]
    pub from: Vec<String>,
    /// For `kind: object`: key in `objects`.
    #[serde(default)]
    pub object: Option<String>,
    /// Several values (JSON list in the field) allowed.
    #[serde(default)]
    pub multi: bool,
    /// For `kind: inline`: class of the embedded node.
    #[serde(default, rename = "type")]
    pub ty: Option<String>,
    #[serde(default)]
    pub properties: Vec<PropSpec>,
}

#[derive(Debug, Deserialize)]
pub struct ShapesLight {
    pub case_version: String,
    pub uco_version: String,
    /// Class → direct superclasses.
    pub classes: BTreeMap<String, Vec<String>>,
    pub properties: BTreeSet<String>,
    pub shapes: BTreeMap<String, Vec<PropShape>>,
}

#[derive(Debug, Deserialize)]
pub struct PropShape {
    pub path: String,
    #[serde(default)]
    pub datatype: Option<String>,
    #[serde(default)]
    pub class: Option<String>,
    #[serde(default)]
    pub node_kind: Option<String>,
    #[serde(default)]
    pub min: Option<u64>,
    #[serde(default)]
    pub max: Option<u64>,
    #[serde(default, rename = "in")]
    pub one_of: Option<Vec<String>>,
}

impl ShapesLight {
    /// All superclasses including the class itself.
    pub fn closure(&self, class: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut todo = vec![class.to_string()];
        while let Some(c) = todo.pop() {
            if out.insert(c.clone())
                && let Some(s) = self.classes.get(&c)
            {
                todo.extend(s.iter().cloned());
            }
        }
        out
    }

    pub fn is_subclass(&self, class: &str, of: &str) -> bool {
        self.closure(class).contains(of)
    }
}

static MAPPING: OnceLock<std::result::Result<Mapping, String>> = OnceLock::new();
static SHAPES: OnceLock<std::result::Result<ShapesLight, String>> = OnceLock::new();

pub fn mapping() -> Result<&'static Mapping> {
    MAPPING
        .get_or_init(|| serde_json::from_str(MAPPING_JSON).map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| ExportError::Other(format!("case/mapping.json: {e}")))
}

pub fn shapes() -> Result<&'static ShapesLight> {
    SHAPES
        .get_or_init(|| serde_json::from_str(SHAPES_LIGHT_JSON).map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| ExportError::Other(format!("case/shapes-light.json: {e}")))
}

/// Resolves a selector (`field:x`, `view:chat.body`, `view:timeline.0`, `primary_time`) to a
/// field name of the description file.
pub fn resolve_selector<'a>(sel: &'a str, d: &'a Description) -> Option<&'a str> {
    if sel == "primary_time" {
        return d.primary_time_field();
    }
    if let Some(f) = sel.strip_prefix("field:") {
        return d.fields.contains_key(f).then_some(f);
    }
    let rest = sel.strip_prefix("view:")?;
    let (view, key) = rest.split_once('.')?;
    let views = d.views.as_ref()?;
    let field: Option<&str> = match view {
        "chat" => {
            let c = views.chat.as_ref()?;
            match key {
                "thread" => Some(c.thread.as_str()),
                "sender" => Some(c.sender.as_str()),
                "body" => Some(c.body.as_str()),
                "time" => Some(c.time.as_str()),
                "direction" => c.direction.as_deref(),
                "recipient" => c.recipient.as_deref(),
                "media" => c.media.as_deref(),
                _ => None,
            }
        }
        "map" => {
            let m = views.map.as_ref()?;
            match key {
                "lat" => Some(m.lat.as_str()),
                "lon" => Some(m.lon.as_str()),
                "time" => m.time.as_deref(),
                "label" => m.label.as_deref(),
                _ => None,
            }
        }
        "gallery" => {
            let g = views.gallery.as_ref()?;
            match key {
                "media" => Some(g.media.as_str()),
                "time" => g.time.as_deref(),
                _ => None,
            }
        }
        "timeline" => {
            let i: usize = key.parse().ok()?;
            views.timeline.as_ref()?.get(i).map(String::as_str)
        }
        _ => None,
    };
    field.filter(|f| d.fields.contains_key(*f))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn walk<'a>(props: &'a [PropSpec], out: &mut Vec<&'a PropSpec>) {
        for p in props {
            out.push(p);
            walk(&p.properties, out);
        }
    }

    #[test]
    fn mapping_is_consistent_with_shapes() {
        let m = mapping().expect("mapping");
        let s = shapes().expect("shapes");
        assert_eq!(m.case_version, s.case_version);
        assert_eq!(m.uco_version, s.uco_version);
        assert!(s.classes.contains_key(&m.fallback_class));
        for t in m.extra_types.values().flatten() {
            assert!(s.classes.contains_key(t), "{t}");
        }
        for target in m.class_aliases.values() {
            assert!(s.classes.contains_key(target), "{target}");
        }
        for o in m.objects.values() {
            assert!(s.classes.contains_key(&o.class), "{}", o.class);
            assert!(s.properties.contains(&o.property), "{}", o.property);
        }
        for (class, spec) in &m.classes {
            assert!(s.classes.contains_key(class), "{class}");
            for f in &spec.facets {
                assert!(s.is_subclass(&f.ty, "uco-core:Facet"), "{}", f.ty);
                let mut all = Vec::new();
                walk(&f.properties, &mut all);
                for p in all {
                    assert!(s.properties.contains(&p.property), "{}", p.property);
                    match p.kind {
                        Kind::Object => assert!(
                            p.object.as_ref().is_some_and(|o| m.objects.contains_key(o)),
                            "{}",
                            p.property
                        ),
                        Kind::Inline => assert!(
                            p.ty.as_ref().is_some_and(|t| s.classes.contains_key(t)),
                            "{}",
                            p.property
                        ),
                        _ => assert!(!p.from.is_empty(), "{}", p.property),
                    }
                    for sel in &p.from {
                        assert!(
                            sel == "primary_time"
                                || sel.starts_with("field:")
                                || sel.starts_with("view:"),
                            "{sel}"
                        );
                    }
                }
            }
        }
    }
}
