//! shellbags extractor (ADR 0044): opened folders from the `BagMRU` tree, see
//! [`crate::shellbags`]. Opens the hive (UsrClass.dat or NTUSER, with `.LOG` if the hive is
//! dirty), reconstructs the full folder path from each node and yields one row per
//! folder. Columns: `path`, `name`, `last_written` (FILETIME of the node), `slot`, `source_key`.

use super::{Emit, ExtractCtx, ExtractError, Extractor, Row};
use crate::registry::{RegData, RegKey};
use crate::shellbags;
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;
use std::collections::HashMap;

pub struct ShellbagsExtractor;

const MAX_HIVE: u64 = 512 << 20;

struct Node {
    last_written: u64,
    values: HashMap<String, Vec<u8>>,
    slot: Option<i64>,
}

impl Extractor for ShellbagsExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        _spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        if ctx.entry.size > MAX_HIVE {
            return Err(ExtractError::TooLarge {
                kind: "shellbags",
                size: ctx.entry.size,
                limit: MAX_HIVE,
            });
        }
        // The same hive as for the registry descriptions (NTUSER.DAT): read once.
        let loaded = super::registry::load(file, ctx, "shellbags")?;
        let Some(hive) = loaded.hive("shellbags")? else {
            return Ok(());
        };
        // Collect all BagMRU nodes (lower-case path as key); values are read only
        // for them.
        let mut nodes: HashMap<String, Node> = HashMap::new();
        let mut want = |path: &str| path.to_lowercase().contains("bagmru");
        let collect = &mut |k: &RegKey| {
            let lp = k.path.to_lowercase();
            let mut values = HashMap::new();
            let mut slot = None;
            for v in &k.values {
                if v.name.eq_ignore_ascii_case("NodeSlot") {
                    if let RegData::Int(i) = v.data {
                        slot = Some(i);
                    } else if !v.raw.is_empty() {
                        slot = Some(i64::from(u32::from_le_bytes([
                            *v.raw.first().unwrap_or(&0),
                            *v.raw.get(1).unwrap_or(&0),
                            *v.raw.get(2).unwrap_or(&0),
                            *v.raw.get(3).unwrap_or(&0),
                        ])));
                    }
                } else if v.name.bytes().all(|b| b.is_ascii_digit()) && !v.name.is_empty() {
                    values.insert(v.name.clone(), v.raw.clone());
                }
            }
            nodes.insert(
                lp,
                Node {
                    last_written: k.last_written,
                    values,
                    slot,
                },
            );
        };
        let damage = hive.walk_where(&mut want, collect);
        super::registry::note_damage(ctx, damage);

        // Reconstruct the path for every node below BagMRU.
        let mut idx = 0usize;
        // Folders whose own name or a level above it could not be decoded.
        let (mut incomplete, mut unnamed) = (0usize, 0usize);
        // Deterministic order.
        let mut keys: Vec<&String> = nodes.keys().collect();
        keys.sort();
        for kp in keys {
            // Segments after "bagmru".
            let Some(after) = kp.split("bagmru\\").nth(1) else {
                continue; // the root node "…\bagmru" itself: not a folder.
            };
            if after.is_empty() {
                continue;
            }
            let segs: Vec<&str> = after.split('\\').collect();
            // Prefix up to and including "…bagmru".
            let base = &kp[..kp.len() - after.len()]; // ends with "bagmru\\"
            let base = base.trim_end_matches('\\');
            let mut comps: Vec<String> = Vec::new();
            let mut cur = base.to_string();
            let mut ok = true;
            for seg in &segs {
                let name = nodes
                    .get(&cur)
                    .and_then(|n| n.values.get(*seg))
                    .map(|raw| shellbags::item_name(raw))
                    .unwrap_or_default();
                comps.push(name);
                cur = format!("{cur}\\{seg}");
            }
            if comps.iter().all(|c| c.is_empty()) {
                ok = false;
            }
            if !ok {
                unnamed += 1;
                continue;
            }
            incomplete += usize::from(comps.iter().any(String::is_empty));
            let node = &nodes[kp];
            let path = comps
                .iter()
                .filter(|c| !c.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join("\\");
            let name = comps.last().cloned().unwrap_or_default();
            let mut m = IndexMap::new();
            m.insert("path".into(), Value::Text(path));
            m.insert("name".into(), Value::Text(name));
            m.insert("last_written".into(), Value::Int(node.last_written as i64));
            m.insert("slot".into(), node.slot.map_or(Value::Null, Value::Int));
            m.insert("source_key".into(), Value::Text(kp.clone()));
            emit(Row {
                source_ref: format!("shellbag:{idx}"),
                node: Value::Map(m),
                key: None,
                index: Some(idx),
            })?;
            idx += 1;
        }
        if incomplete + unnamed > 0 {
            ctx.report.borrow_mut().note(format!(
                "ShellBags: {incomplete} folder(s) with path levels of an unknown kind (missing in `path`), {unnamed} folder(s) without any readable name not listed"
            ));
        }
        Ok(())
    }
}
