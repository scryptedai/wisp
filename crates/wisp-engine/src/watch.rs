//! `wisp watch`: follow changes to a bundle, to documents, or to single sections.
//!
//! A watch is a filter over the change feed (`query::feed`). Targets are resolved once to
//! concept and section ids, so a watch keeps following a document that is renamed and a
//! section whose heading changes. See `docs/WATCH.md`.

use serde_json::{json, Value};
use std::collections::HashMap;
use wisp_model::{Result, WispError};

/// One thing being watched: a whole document, or one section of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The target as the caller wrote it (`notes.md` or `notes.md#Goals`).
    pub spec: String,
    /// Concept id.
    pub concept: String,
    /// Concept path when the watch started.
    pub path: String,
    /// Section id, when the target names a section.
    pub section: Option<String>,
    /// Section id to heading, as of when the watch started.
    pub headings: HashMap<String, String>,
}

/// Split `path[#section]`.
pub fn split_spec(spec: &str) -> (&str, Option<&str>) {
    match spec.split_once('#') {
        Some((p, s)) if !s.is_empty() => (p, Some(s)),
        Some((p, _)) => (p, None),
        None => (spec, None),
    }
}

/// A heading as compared when a section is named by its heading: lower case, single spaces.
pub fn heading_key(heading: &str) -> String {
    heading
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn same_heading(a: &str, b: &str) -> bool {
    heading_key(a) == heading_key(b)
}

/// Build a target from `spec` and the `wisp cat --json` data of its document.
///
/// A section is named by id or by heading. A heading that occurs more than once is a usage
/// error that lists the ids to choose from.
pub fn target_from_cat(spec: &str, cat: &Value) -> Result<Target> {
    let concept = cat["concept"]
        .as_str()
        .ok_or_else(|| WispError::internal("cat reply has no concept id"))?
        .to_string();
    let path = cat["path"].as_str().unwrap_or_default().to_string();
    let sections = cat["sections"].as_array().cloned().unwrap_or_default();
    let headings: HashMap<String, String> = sections
        .iter()
        .filter_map(|s| {
            Some((
                s["section"].as_str()?.to_string(),
                s["heading"].as_str().unwrap_or_default().to_string(),
            ))
        })
        .collect();
    let section = match split_spec(spec).1 {
        None => None,
        Some(sel) => {
            if headings.contains_key(sel) {
                Some(sel.to_string())
            } else {
                let hits: Vec<&String> = headings
                    .iter()
                    .filter(|(_, h)| same_heading(h, sel))
                    .map(|(id, _)| id)
                    .collect();
                match hits.as_slice() {
                    [one] => Some((*one).clone()),
                    [] => {
                        return Err(WispError::not_found(format!(
                            "no section {sel:?} in {path}"
                        )))
                    }
                    many => {
                        let mut ids: Vec<String> = many.iter().map(|s| (*s).clone()).collect();
                        ids.sort();
                        return Err(WispError::usage(format!(
                            "heading {sel:?} occurs {} times in {path}; name the section by id",
                            ids.len()
                        ))
                        .with_details(json!({ "code": "ambiguous_section", "sections": ids })));
                    }
                }
            }
        }
    };
    Ok(Target {
        spec: spec.to_string(),
        concept,
        path,
        section,
        headings,
    })
}

fn event_touches(event: &Value, target: &Target) -> bool {
    let concept = event["concept"].as_str();
    let section = event["section"].as_str();
    let affected = event["affected"].as_array().cloned().unwrap_or_default();
    match &target.section {
        // A whole document: anything on the concept, or an erase that names it.
        None => {
            concept == Some(target.concept.as_str())
                || affected
                    .iter()
                    .any(|a| a["concept"].as_str() == Some(target.concept.as_str()))
        }
        // One section: changes to it, erasures that name it or its document, and the
        // document being removed or restored as a whole.
        Some(sid) => {
            section == Some(sid.as_str())
                || affected.iter().any(|a| {
                    a["section"].as_str() == Some(sid.as_str())
                        || (a["section"].is_null()
                            && a["concept"].as_str() == Some(target.concept.as_str()))
                })
                || (concept == Some(target.concept.as_str())
                    && section.is_none()
                    && matches!(
                        event["event"].as_str(),
                        Some("remove" | "restore" | "erase")
                    ))
        }
    }
}

/// Keep the events that touch any target (all events when `targets` is empty), adding
/// `path`, `heading`, and `watch` (the matching target as written) where known.
pub fn select(events: &[Value], targets: &[Target]) -> Vec<Value> {
    let mut out = Vec::new();
    for e in events {
        if targets.is_empty() {
            out.push(e.clone());
            continue;
        }
        let Some(t) = targets.iter().find(|t| event_touches(e, t)) else {
            continue;
        };
        let mut e = e.clone();
        if let Some(o) = e.as_object_mut() {
            o.insert("watch".into(), json!(t.spec));
            o.insert("path".into(), json!(t.path));
            if o.get("op").and_then(|v| v.as_str()) != Some("remove_section") {
                if let Some(h) = o
                    .get("section")
                    .and_then(|s| s.as_str())
                    .and_then(|s| t.headings.get(s))
                {
                    o.insert("heading".into(), json!(h));
                }
            }
        }
        out.push(e);
    }
    out
}

/// Set `path` and `heading` on the events of one document from its current
/// `wisp cat --json` data, so a section added or retitled after the watch began is named
/// as it reads now.
pub fn label(events: &mut [Value], cat: &Value) {
    let Some(concept) = cat["concept"].as_str() else {
        return;
    };
    let headings: HashMap<&str, &str> = cat["sections"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| Some((s["section"].as_str()?, s["heading"].as_str()?)))
                .collect()
        })
        .unwrap_or_default();
    for e in events.iter_mut() {
        if e["concept"].as_str() != Some(concept) {
            continue;
        }
        let section = e["section"].as_str().map(|s| s.to_string());
        if let Some(o) = e.as_object_mut() {
            if let Some(p) = cat["path"].as_str() {
                o.insert("path".into(), json!(p));
            }
            match section.as_deref().and_then(|s| headings.get(s)) {
                Some(h) => {
                    o.insert("heading".into(), json!(h));
                }
                None if section.is_some() => {
                    o.remove("heading");
                }
                _ => {}
            }
        }
    }
}

/// The feed position after `events`, or `since` when there are none.
pub fn cursor_after(events: &[Value], since: i64) -> i64 {
    events
        .iter()
        .filter_map(|e| e["seq"].as_i64())
        .max()
        .unwrap_or(since)
        .max(since)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cat() -> Value {
        json!({
            "concept": "C1", "path": "design",
            "sections": [
                { "section": "S0", "heading": "", "level": 0 },
                { "section": "S1", "heading": "Goals", "level": 2 },
                { "section": "S2", "heading": "Risks", "level": 2 },
                { "section": "S3", "heading": "Notes", "level": 3 },
                { "section": "S4", "heading": "Notes", "level": 3 }
            ]
        })
    }

    fn ev(seq: i64, concept: &str, section: Option<&str>, event: &str) -> Value {
        json!({ "seq": seq, "concept": concept, "section": section, "event": event, "op": "update_section" })
    }

    #[test]
    fn section_by_heading_or_id_and_ambiguity() {
        let t = target_from_cat("design.md#goals", &cat()).unwrap();
        assert_eq!(t.section.as_deref(), Some("S1"));
        let t = target_from_cat("design.md#S2", &cat()).unwrap();
        assert_eq!(t.section.as_deref(), Some("S2"));
        assert_eq!(target_from_cat("design.md", &cat()).unwrap().section, None);
        let err = target_from_cat("design.md#Notes", &cat()).unwrap_err();
        assert_eq!(err.details["code"], "ambiguous_section");
        assert_eq!(err.details["sections"], json!(["S3", "S4"]));
        assert!(target_from_cat("design.md#Nope", &cat()).is_err());
    }

    #[test]
    fn label_drops_heading_for_removed_sections() {
        let mut events = vec![json!({
            "concept": "C1",
            "section": "S9",
            "heading": "Old",
            "op": "remove_section",
        })];
        let cat = json!({
            "concept": "C1",
            "path": "design",
            "sections": [{ "section": "S1", "heading": "Goals" }],
        });
        label(&mut events, &cat);
        assert!(events[0].get("heading").is_none());
        assert_eq!(events[0]["path"], "design");
    }

    #[test]
    fn select_filters_by_document_and_section() {
        let events = vec![
            ev(1, "C1", Some("S1"), "upsert"),
            ev(2, "C1", Some("S2"), "upsert"),
            ev(3, "C2", Some("X"), "upsert"),
            ev(4, "C1", None, "remove"),
        ];
        let doc = target_from_cat("design.md", &cat()).unwrap();
        let got = select(&events, &[doc]);
        assert_eq!(
            got.iter()
                .map(|e| e["seq"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            [1, 2, 4]
        );
        assert_eq!(got[0]["heading"], "Goals");
        assert_eq!(got[0]["path"], "design");

        let goals = target_from_cat("design.md#Goals", &cat()).unwrap();
        let got = select(&events, &[goals]);
        assert_eq!(
            got.iter()
                .map(|e| e["seq"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            [1, 4]
        );
        assert_eq!(got[0]["watch"], "design.md#Goals");

        assert_eq!(select(&events, &[]).len(), 4);
        assert_eq!(cursor_after(&events, 0), 4);
        assert_eq!(cursor_after(&[], 7), 7);
    }

    #[test]
    fn an_erase_reaches_the_section_watcher() {
        let erase = json!({ "seq": 9, "event": "erase", "op": "erase", "concept": null, "section": null,
            "affected": [{ "concept": "C1", "section": "S2" }] });
        let risks = target_from_cat("design.md#Risks", &cat()).unwrap();
        let goals = target_from_cat("design.md#Goals", &cat()).unwrap();
        assert_eq!(select(std::slice::from_ref(&erase), &[risks]).len(), 1);
        assert_eq!(select(&[erase], &[goals]).len(), 0);
    }
}
