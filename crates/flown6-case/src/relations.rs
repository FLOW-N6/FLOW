//! Curation of the "Relations" view in the sidecar (ADR 0030): own label, note,
//! pinning/excluding entities, merging and splitting identifiers, hidden
//! connections. Source data is never changed; every change can be undone and
//! is recorded in the activity log.
//!
//! Entities carry the identifiers of the view (`person:…`, `tel:…`, `mail:…`, `name:…`, `geraet…`,
//! `ort:…`); the sidecar checks only the form, the meaning is up to the viewer.

use crate::Result;
use crate::notes::{Notes, now_ms};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS relation_entities (
  entity_id TEXT PRIMARY KEY,
  label TEXT,
  focus TEXT CHECK (focus IN ('pin', 'exclude')),
  note TEXT NOT NULL DEFAULT '',
  author TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS relation_merges (
  member_id TEXT PRIMARY KEY,
  target_id TEXT,                     -- NULL = split off from its person
  author TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS relation_hidden_links (
  a TEXT NOT NULL,
  b TEXT NOT NULL,
  author TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (a, b)
) WITHOUT ROWID;
"#;

/// Maximum length of an entity identifier, a label and a note.
pub const MAX_ID: usize = 600;
pub const MAX_LABEL: usize = 200;
pub const MAX_NOTE: usize = 4000;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct EntityCuration {
    pub id: String,
    pub label: Option<String>,
    pub focus: Option<String>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Merge {
    pub member: String,
    /// `None` = split off.
    pub target: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HiddenLink {
    pub a: String,
    pub b: String,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct Curation {
    pub entities: Vec<EntityCuration>,
    pub merges: Vec<Merge>,
    pub hidden: Vec<HiddenLink>,
}

/// Form of an entity identifier of the view.
pub fn valid_entity(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID
        && !id.chars().any(char::is_control)
        && (["person:", "tel:", "mail:", "name:", "ort:", "geraet:"]
            .iter()
            .any(|p| id.len() > p.len() && id.starts_with(p))
            || id == "geraet")
}

/// Identifier that can be merged or split off (person or identifier).
pub fn mergeable(id: &str) -> bool {
    valid_entity(id) && !id.starts_with("ort:") && !id.starts_with("geraet")
}

fn ordered<'a>(a: &'a str, b: &'a str) -> (&'a str, &'a str) {
    if a <= b { (a, b) } else { (b, a) }
}

impl Notes {
    /// Whole curation in fixed order.
    pub fn relation_curation(&self) -> Result<Curation> {
        let c = self.conn();
        let mut st = c.prepare(
            "SELECT entity_id, label, focus, note FROM relation_entities ORDER BY entity_id",
        )?;
        let entities = st
            .query_map([], |r| {
                Ok(EntityCuration {
                    id: r.get(0)?,
                    label: r.get(1)?,
                    focus: r.get(2)?,
                    note: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut st =
            c.prepare("SELECT member_id, target_id FROM relation_merges ORDER BY member_id")?;
        let merges = st
            .query_map([], |r| {
                Ok(Merge {
                    member: r.get(0)?,
                    target: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut st = c.prepare("SELECT a, b FROM relation_hidden_links ORDER BY a, b")?;
        let hidden = st
            .query_map([], |r| {
                Ok(HiddenLink {
                    a: r.get(0)?,
                    b: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Curation {
            entities,
            merges,
            hidden,
        })
    }

    fn relation_entity(&self, id: &str) -> Result<EntityCuration> {
        Ok(self
            .conn()
            .query_row(
                "SELECT entity_id, label, focus, note FROM relation_entities WHERE entity_id = ?1",
                [id],
                |r| {
                    Ok(EntityCuration {
                        id: r.get(0)?,
                        label: r.get(1)?,
                        focus: r.get(2)?,
                        note: r.get(3)?,
                    })
                },
            )
            .optional()?
            .unwrap_or(EntityCuration {
                id: id.to_string(),
                label: None,
                focus: None,
                note: String::new(),
            }))
    }

    /// Set label, note and focus (`pin`, `exclude`, `None`) of an entity; `None` in
    /// `label`/`note`/`focus` leaves the value as is. An entry without content is removed.
    pub fn set_relation_entity(
        &self,
        id: &str,
        label: Option<Option<&str>>,
        note: Option<&str>,
        focus: Option<Option<&str>>,
        author: &str,
    ) -> Result<EntityCuration> {
        let old = self.relation_entity(id)?;
        let mut new = old.clone();
        if let Some(l) = label {
            new.label = l.map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        }
        if let Some(n) = note {
            new.note = n.trim().to_string();
        }
        if let Some(f) = focus {
            new.focus = f.map(String::from);
        }
        let tx = self.conn().unchecked_transaction()?;
        if new.label.is_none() && new.focus.is_none() && new.note.is_empty() {
            tx.execute("DELETE FROM relation_entities WHERE entity_id = ?1", [id])?;
        } else {
            tx.execute(
                "INSERT INTO relation_entities(entity_id, label, focus, note, author, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT(entity_id) DO UPDATE SET label = excluded.label, focus = excluded.focus, note = excluded.note, \
                 author = excluded.author, updated_at = excluded.updated_at",
                params![id, new.label, new.focus, new.note, author, now_ms()],
            )?;
        }
        let log = |action: &str, detail: Option<&str>| -> Result<()> {
            tx.execute(
                "INSERT INTO activity(at, author, action, target, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![now_ms(), author, action, id, detail],
            )?;
            Ok(())
        };
        if new.label != old.label {
            log("relation.label", new.label.as_deref())?;
        }
        if new.note != old.note {
            log("relation.note", Some(new.note.as_str()))?;
        }
        if new.focus != old.focus {
            match (old.focus.as_deref(), new.focus.as_deref()) {
                (_, Some("pin")) => log("relation.pin", None)?,
                (_, Some("exclude")) => log("relation.exclude", None)?,
                (Some("pin"), _) => log("relation.unpin", None)?,
                _ => log("relation.include", None)?,
            }
        }
        tx.commit()?;
        Ok(new)
    }

    /// Merge `member` (identifier or person) into `target`; `None` splits an identifier off
    /// from its person.
    pub fn set_relation_merge(
        &self,
        member: &str,
        target: Option<&str>,
        author: &str,
    ) -> Result<()> {
        let tx = self.conn().unchecked_transaction()?;
        tx.execute(
            "INSERT INTO relation_merges(member_id, target_id, author, created_at) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(member_id) DO UPDATE SET target_id = excluded.target_id, author = excluded.author, created_at = excluded.created_at",
            params![member, target, author, now_ms()],
        )?;
        tx.execute(
            "INSERT INTO activity(at, author, action, target, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                now_ms(),
                author,
                if target.is_some() {
                    "relation.merge"
                } else {
                    "relation.detach"
                },
                member,
                target
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Undo the merge or split of `member`.
    pub fn clear_relation_merge(&self, member: &str, author: &str) -> Result<bool> {
        let n = self
            .conn()
            .execute("DELETE FROM relation_merges WHERE member_id = ?1", [member])?;
        if n > 0 {
            self.log(author, "relation.unmerge", Some(member), None)?;
        }
        Ok(n > 0)
    }

    /// Hide or show again the connection between two entities.
    pub fn set_relation_hidden(&self, a: &str, b: &str, hidden: bool, author: &str) -> Result<()> {
        let (a, b) = ordered(a, b);
        let n = if hidden {
            self.conn().execute(
                "INSERT OR IGNORE INTO relation_hidden_links(a, b, author, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![a, b, author, now_ms()],
            )?
        } else {
            self.conn().execute(
                "DELETE FROM relation_hidden_links WHERE a = ?1 AND b = ?2",
                params![a, b],
            )?
        };
        if n > 0 {
            self.log(
                author,
                if hidden {
                    "relation.hide"
                } else {
                    "relation.unhide"
                },
                Some(a),
                Some(b),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curation_roundtrip_is_logged_and_reversible() {
        let dir = tempfile::tempdir().expect("tmp");
        let n = Notes::open_unbound(&dir.path().join("n.db")).expect("notes");
        assert!(valid_entity("tel:+9995550142") && valid_entity("geraet") && !valid_entity("x"));
        assert!(mergeable("person:tel:+9995550142") && !mergeable("ort:1_2"));
        n.set_relation_entity(
            "tel:+9995550142",
            Some(Some(" Werkstatt ")),
            Some("ruft oft an"),
            Some(Some("pin")),
            "a",
        )
        .expect("set");
        n.set_relation_merge("tel:+9995550142", Some("person:tel:+9995550107"), "a")
            .expect("merge");
        n.set_relation_merge("mail:quill@example.org", None, "a")
            .expect("detach");
        n.set_relation_hidden("tel:+9995550142", "person:nutzer", true, "a")
            .expect("hide");
        let c = n.relation_curation().expect("read");
        assert_eq!(c.entities[0].label.as_deref(), Some("Werkstatt"));
        assert_eq!(c.entities[0].focus.as_deref(), Some("pin"));
        assert_eq!(c.merges.len(), 2);
        assert_eq!(c.hidden[0].a, "person:nutzer");
        // Undo everything: tables empty, log stays.
        n.set_relation_entity("tel:+9995550142", Some(None), Some(""), Some(None), "a")
            .expect("clear");
        assert!(n.clear_relation_merge("tel:+9995550142", "a").expect("u"));
        assert!(
            n.clear_relation_merge("mail:quill@example.org", "a")
                .expect("u")
        );
        n.set_relation_hidden("person:nutzer", "tel:+9995550142", false, "a")
            .expect("unhide");
        assert_eq!(n.relation_curation().expect("read"), Curation::default());
        let actions: Vec<String> = n
            .activity(50, None)
            .expect("log")
            .into_iter()
            .map(|a| a.action)
            .collect();
        for a in [
            "relation.label",
            "relation.note",
            "relation.pin",
            "relation.unpin",
            "relation.merge",
            "relation.detach",
            "relation.unmerge",
            "relation.hide",
            "relation.unhide",
        ] {
            assert!(actions.iter().any(|x| x == a), "{a} missing in {actions:?}");
        }
    }
}
