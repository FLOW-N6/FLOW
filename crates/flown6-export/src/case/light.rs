//! Built-in structural check of a CASE JSON-LD document against the pinned shapes.
//!
//! Not a SHACL processor: what is checked is the subset that `tools/case/shapes_light.py`
//! extracts from the vendored Turtle files (`sh:datatype`, `sh:class`, `sh:nodeKind`,
//! `sh:minCount`, `sh:maxCount`, `sh:in` with severity Violation, inherited via the
//! superclasses), plus: context and prefixes, well-formed and unique IRIs, no blank nodes for UCO
//! nodes, known classes and properties, lexically valid literals (`xsd:dateTime`,
//! `xsd:integer`, `xsd:decimal`, `xsd:hexBinary`, `xsd:boolean`, `xsd:anyURI`), resolved
//! references and a bundle that contains all top-level nodes. The full check (SPARQL
//! constraints, OWL disjointness, vocabularies) is done by pyshacl in CI
//! (`tools/case-validate.sh`).

use super::mapping::{PropShape, ShapesLight, shapes};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
const UCO: &str = "https://ontology.unifiedcyberontology.org/uco/";
const CASE: &str = "https://ontology.caseontology.org/case/";

#[derive(Debug, Clone)]
enum Val {
    Ref(String),
    Lit { datatype: String, lexical: String },
}

#[derive(Debug)]
struct Node {
    id: String,
    types: Vec<String>,
    props: BTreeMap<String, Vec<Val>>,
    top: bool,
}

struct Ctx {
    prefixes: BTreeMap<String, String>,
}

impl Ctx {
    fn expand(&self, term: &str) -> Option<String> {
        if let Some((p, local)) = term.split_once(':') {
            if let Some(ns) = self.prefixes.get(p) {
                return Some(format!("{ns}{local}"));
            }
            if matches!(p, "http" | "https" | "urn") {
                return Some(term.to_string());
            }
        }
        None
    }

    /// Canonical short form as in `shapes-light.json` (`uco-core:name`, `xsd:string`).
    fn canon(&self, term: &str) -> String {
        let Some(full) = self.expand(term) else {
            return term.to_string();
        };
        if let Some(rest) = full.strip_prefix(UCO)
            && let Some((ns, local)) = rest.split_once('/')
        {
            return format!("uco-{ns}:{local}");
        }
        if let Some(rest) = full.strip_prefix(CASE)
            && let Some((ns, local)) = rest.split_once('/')
        {
            return format!("case-{ns}:{local}");
        }
        if let Some(local) = full.strip_prefix(XSD) {
            return format!("xsd:{local}");
        }
        full
    }
}

/// Checks a CASE JSON-LD document; empty list = no findings.
pub fn validate_case_light(jsonld: &Value) -> Vec<String> {
    let sh = match shapes() {
        Ok(s) => s,
        Err(e) => return vec![e.to_string()],
    };
    let mut issues = Vec::new();
    let Some(root) = jsonld.as_object() else {
        return vec!["Document is not a JSON object".into()];
    };
    let mut prefixes = BTreeMap::new();
    match root.get("@context") {
        Some(Value::Object(c)) => {
            for (k, v) in c {
                match v.as_str() {
                    Some(ns) => {
                        prefixes.insert(k.clone(), ns.to_string());
                    }
                    None => {
                        issues.push(format!("@context: `{k}` is not a simple prefix definition"))
                    }
                }
            }
        }
        _ => issues.push("@context missing or not an object".into()),
    }
    for (p, ns) in &prefixes {
        let expected = if let Some(x) = p.strip_prefix("uco-") {
            Some(format!("{UCO}{x}/"))
        } else {
            p.strip_prefix("case-").map(|x| format!("{CASE}{x}/"))
        };
        if let Some(e) = expected
            && *ns != e
        {
            issues.push(format!(
                "@context: prefix `{p}` points to {ns}, expected {e}"
            ));
        }
        if p == "xsd" && ns != XSD {
            issues.push(format!("@context: prefix `xsd` points to {ns}"));
        }
    }
    let ctx = Ctx { prefixes };
    let Some(graph) = root.get("@graph").and_then(Value::as_array) else {
        issues.push("@graph missing or not a list".into());
        return issues;
    };

    let mut nodes: Vec<Node> = Vec::new();
    for (i, item) in graph.iter().enumerate() {
        collect(
            &ctx,
            item,
            &format!("@graph[{i}]"),
            true,
            &mut nodes,
            &mut issues,
        );
    }

    // Unique IRIs and type index.
    let mut types: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for n in &nodes {
        if !seen.insert(n.id.clone()) {
            issues.push(format!("{}: IRI defined more than once", n.id));
        }
        let set = types.entry(n.id.clone()).or_default();
        for t in &n.types {
            set.extend(sh.closure(t));
        }
    }

    for n in &nodes {
        check_node(sh, n, &types, &mut issues);
    }

    // The bundle must contain all top-level nodes.
    for b in nodes
        .iter()
        .filter(|n| n.types.iter().any(|t| t == "uco-core:Bundle"))
    {
        let listed: BTreeSet<&str> = b
            .props
            .get("uco-core:object")
            .map(|v| {
                v.iter()
                    .filter_map(|x| match x {
                        Val::Ref(r) => Some(r.as_str()),
                        Val::Lit { .. } => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let missing = nodes
            .iter()
            .filter(|n| n.top && n.id != b.id && !listed.contains(n.id.as_str()))
            .count();
        if missing > 0 {
            issues.push(format!(
                "{}: {missing} top-level nodes missing in uco-core:object",
                b.id
            ));
        }
    }
    issues
}

fn collect(
    ctx: &Ctx,
    item: &Value,
    at: &str,
    top: bool,
    nodes: &mut Vec<Node>,
    issues: &mut Vec<String>,
) {
    let Some(o) = item.as_object() else {
        issues.push(format!("{at}: node is not an object"));
        return;
    };
    let id = match o.get("@id").and_then(Value::as_str) {
        Some(id) => {
            check_iri(ctx, id, at, issues);
            id.to_string()
        }
        None => {
            issues.push(format!(
                "{at}: node without @id (blank nodes are not allowed for UCO objects)"
            ));
            format!("_:{at}")
        }
    };
    let types: Vec<String> = match o.get("@type") {
        Some(Value::String(t)) => vec![ctx.canon(t)],
        Some(Value::Array(ts)) => ts
            .iter()
            .filter_map(Value::as_str)
            .map(|t| ctx.canon(t))
            .collect(),
        _ => Vec::new(),
    };
    if types.is_empty() {
        issues.push(format!("{id}: @type missing"));
    }
    let mut props: BTreeMap<String, Vec<Val>> = BTreeMap::new();
    for (k, v) in o {
        if k.starts_with('@') {
            continue;
        }
        let p = ctx.canon(k);
        let items: Vec<&Value> = match v {
            Value::Array(a) => a.iter().collect(),
            other => vec![other],
        };
        for (j, x) in items.into_iter().enumerate() {
            let val = match x {
                Value::Object(m) if m.contains_key("@value") => {
                    let dt = match (m.get("@type").and_then(Value::as_str), m.get("@value")) {
                        (Some(t), _) => ctx.canon(t),
                        (None, _) if m.contains_key("@language") => "rdf:langString".to_string(),
                        (None, Some(v)) => native_type(v).to_string(),
                        (None, None) => "xsd:string".to_string(),
                    };
                    let lexical = match m.get("@value") {
                        Some(Value::String(s)) => s.clone(),
                        Some(other) => other.to_string(),
                        None => String::new(),
                    };
                    Val::Lit {
                        datatype: dt,
                        lexical,
                    }
                }
                Value::Object(m) if m.contains_key("@id") && m.len() == 1 => {
                    let r = m.get("@id").and_then(Value::as_str).unwrap_or_default();
                    check_iri(ctx, r, &format!("{id} {p}"), issues);
                    Val::Ref(r.to_string())
                }
                Value::Object(_) => {
                    let before = nodes.len();
                    collect(ctx, x, &format!("{at}.{k}[{j}]"), false, nodes, issues);
                    // `collect` stores the node after its children: the last one is the node itself.
                    match nodes.last().filter(|_| nodes.len() > before) {
                        Some(n) => Val::Ref(n.id.clone()),
                        None => continue,
                    }
                }
                Value::String(s) => Val::Lit {
                    datatype: "xsd:string".into(),
                    lexical: s.clone(),
                },
                Value::Bool(b) => Val::Lit {
                    datatype: "xsd:boolean".into(),
                    lexical: b.to_string(),
                },
                Value::Number(n) => Val::Lit {
                    datatype: native_type(x).into(),
                    lexical: n.to_string(),
                },
                Value::Null => {
                    issues.push(format!("{id}: {p}: null is not an RDF value"));
                    continue;
                }
                Value::Array(_) => {
                    issues.push(format!("{id}: {p}: nested list"));
                    continue;
                }
            };
            props.entry(p.clone()).or_default().push(val);
        }
    }
    nodes.push(Node {
        id,
        types,
        props,
        top,
    });
}

fn native_type(v: &Value) -> &'static str {
    match v {
        Value::Bool(_) => "xsd:boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "xsd:integer",
        Value::Number(_) => "xsd:double",
        _ => "xsd:string",
    }
}

fn check_iri(ctx: &Ctx, id: &str, at: &str, issues: &mut Vec<String>) {
    if id.starts_with("_:") {
        issues.push(format!("{at}: blank node `{id}` (UCO requires IRIs)"));
        return;
    }
    if id.is_empty()
        || id.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '<' | '>' | '"' | '{' | '}' | '|' | '\\' | '^' | '`')
        })
    {
        issues.push(format!("{at}: IRI `{id}` is not well-formed"));
        return;
    }
    match ctx.expand(id) {
        Some(full) => {
            let scheme_ok = full.split_once(':').is_some_and(|(s, rest)| {
                !rest.is_empty()
                    && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            });
            if !scheme_ok {
                issues.push(format!("{at}: IRI `{id}` has no valid scheme"));
            }
        }
        None => issues.push(format!("{at}: IRI `{id}`: prefix not in @context")),
    }
}

fn check_node(
    sh: &ShapesLight,
    n: &Node,
    types: &BTreeMap<String, BTreeSet<String>>,
    issues: &mut Vec<String>,
) {
    let mut classes = BTreeSet::new();
    for t in &n.types {
        if !sh.classes.contains_key(t) {
            issues.push(format!(
                "{}: class `{t}` is not defined in CASE {}",
                n.id, sh.case_version
            ));
        }
        classes.extend(sh.closure(t));
    }
    for p in n.props.keys() {
        if !sh.properties.contains(p) {
            issues.push(format!(
                "{}: property `{p}` is not defined in CASE {}",
                n.id, sh.case_version
            ));
        }
    }
    for c in &classes {
        for s in sh.shapes.get(c).map(Vec::as_slice).unwrap_or(&[]) {
            check_shape(n, c, s, types, sh, issues);
        }
    }
}

fn check_shape(
    n: &Node,
    class: &str,
    s: &PropShape,
    types: &BTreeMap<String, BTreeSet<String>>,
    sh: &ShapesLight,
    issues: &mut Vec<String>,
) {
    let vals = n.props.get(&s.path).map(Vec::as_slice).unwrap_or(&[]);
    let count = vals.len() as u64;
    if let Some(min) = s.min
        && count < min
    {
        issues.push(format!(
            "{}: {}: at least {min} value(s) required ({class}), {count} present",
            n.id, s.path
        ));
    }
    if let Some(max) = s.max
        && count > max
    {
        issues.push(format!(
            "{}: {}: at most {max} value(s) allowed ({class}), {count} present",
            n.id, s.path
        ));
    }
    for v in vals {
        match (v, s.node_kind.as_deref()) {
            (Val::Lit { .. }, Some("sh:IRI" | "sh:BlankNodeOrIRI")) => {
                issues.push(format!(
                    "{}: {}: reference (IRI) expected, literal found",
                    n.id, s.path
                ));
                continue;
            }
            (Val::Ref(_), Some("sh:Literal")) => {
                issues.push(format!(
                    "{}: {}: literal expected, reference found",
                    n.id, s.path
                ));
                continue;
            }
            _ => {}
        }
        match v {
            Val::Lit { datatype, lexical } => {
                if let Some(dt) = &s.datatype {
                    if dt != datatype {
                        issues.push(format!(
                            "{}: {}: datatype {datatype}, required {dt}",
                            n.id, s.path
                        ));
                    } else if !lexical_ok(dt, lexical) {
                        issues.push(format!(
                            "{}: {}: `{lexical}` is not a valid {dt}",
                            n.id, s.path
                        ));
                    }
                }
                if let Some(one_of) = &s.one_of
                    && !one_of.iter().any(|x| x == lexical)
                {
                    issues.push(format!(
                        "{}: {}: `{lexical}` not in {one_of:?}",
                        n.id, s.path
                    ));
                }
            }
            Val::Ref(r) => {
                if let Some(c) = &s.class {
                    match types.get(r) {
                        None => issues.push(format!(
                            "{}: {}: reference to `{r}`, which is not defined in the document",
                            n.id, s.path
                        )),
                        Some(ts) if !ts.contains(c) && sh.classes.contains_key(c) => {
                            issues.push(format!("{}: {}: `{r}` is not a {c}", n.id, s.path));
                        }
                        Some(_) => {}
                    }
                }
            }
        }
    }
}

fn lexical_ok(dt: &str, s: &str) -> bool {
    match dt {
        "xsd:dateTime" => {
            crate::time::parse_iso(s).is_some()
                || crate::time::parse_iso(&format!("{s}Z")).is_some()
        }
        "xsd:integer" => {
            let t = s.strip_prefix(['+', '-']).unwrap_or(s);
            !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())
        }
        "xsd:nonNegativeInteger" => {
            let t = s.strip_prefix('+').unwrap_or(s);
            !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())
        }
        "xsd:decimal" => {
            let t = s.strip_prefix(['+', '-']).unwrap_or(s);
            let (a, b) = t.split_once('.').unwrap_or((t, ""));
            !(a.is_empty() && b.is_empty())
                && a.bytes().all(|c| c.is_ascii_digit())
                && b.bytes().all(|c| c.is_ascii_digit())
        }
        "xsd:hexBinary" => s.len().is_multiple_of(2) && s.bytes().all(|b| b.is_ascii_hexdigit()),
        "xsd:boolean" => matches!(s, "true" | "false" | "1" | "0"),
        "xsd:anyURI" => !s.chars().any(|c| c.is_whitespace() || c.is_control()),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc(graph: Value) -> Value {
        json!({ "@context": crate::case::context(), "@graph": graph })
    }

    #[test]
    fn minimal_valid_document() {
        let d = doc(json!([
            { "@id": "kb:tool-1", "@type": "uco-tool:Tool", "uco-core:name": "flowN6", "uco-tool:version": "0.1.0" },
            { "@id": "kb:bundle-1", "@type": "uco-core:Bundle", "uco-core:object": [{ "@id": "kb:tool-1" }] }
        ]));
        assert_eq!(validate_case_light(&d), Vec::<String>::new());
    }

    #[test]
    fn finds_structural_errors() {
        let d = doc(json!([
            { "@id": "_:b0", "@type": "uco-tool:Tool" },
            { "@id": "kb:rel", "@type": "uco-observable:ObservableRelationship",
              "uco-core:source": [{ "@id": "kb:nope" }], "uco-core:kindOfRelationship": "Contained_Within" },
            { "@id": "kb:h", "@type": "uco-types:Hash", "uco-types:hashMethod": "SHA256",
              "uco-types:hashValue": { "@type": "xsd:hexBinary", "@value": "xyz" } },
            { "@id": "kb:x", "@type": "uco-observable:Gibtsnicht", "uco-core:frobnicate": 1 },
            { "@id": "kb:t", "@type": "uco-tool:Tool", "uco-core:name": ["a", "b"] },
            { "@id": "kb:t", "@type": "uco-tool:Tool" }
        ]));
        let issues = validate_case_light(&d).join("\n");
        for needle in [
            "blank node",
            "uco-core:target: at least 1",
            "uco-core:isDirectional: at least 1",
            "kb:nope",
            "not a valid xsd:hexBinary",
            "class `uco-observable:Gibtsnicht`",
            "property `uco-core:frobnicate`",
            "at most 1",
            "defined more than once",
        ] {
            assert!(issues.contains(needle), "missing: {needle}\n{issues}");
        }
    }

    #[test]
    fn wrong_context_and_missing_graph() {
        let issues =
            validate_case_light(&json!({ "@context": { "uco-core": "http://example.org/" } }))
                .join("\n");
        assert!(issues.contains("prefix `uco-core`"), "{issues}");
        assert!(issues.contains("@graph missing"), "{issues}");
    }
}
