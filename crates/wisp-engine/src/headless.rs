//! Headless writes (§11.3): commit directly to a ref without touching any file first.

use crate::checkout;
use crate::commit::{commit, Assertion, CommitRequest, PlannedOp, PolicyFacts, Precondition};
use crate::erase::resolve_target;
use crate::payloads::*;
use crate::repo::{Repository, MAIN_REF};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use wisp_model::*;
use wisp_store::{Hot, Ledger};

/// The `apply` batch format (§11.3).
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ApplyBatch {
    #[serde(default)]
    pub r#ref: Option<String>,
    #[serde(default)]
    pub base: Option<ChangesetId>,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    pub ops: Vec<ApplyOp>,
    #[serde(default)]
    pub inputs: Vec<ApplyInput>,
    #[serde(default)]
    pub assert: Vec<ApplyAssert>,
    #[serde(default)]
    pub assert_head: Option<ChangesetId>,
    /// The batch-level `inputs` are the complete dependency set of each content change that
    /// receives them (see docs/APPLY.md).
    #[serde(default)]
    pub inputs_complete: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct ApplyInput {
    pub concept: String,
    #[serde(default)]
    pub section: Option<SectionId>,
    #[serde(default)]
    pub at: Option<ChangesetId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ApplyAssert {
    pub path: String,
    #[serde(default)]
    pub section: Option<SectionId>,
    pub version: ChangeId,
}

/// `base_version` is a change ID, `"absent"`, or `"any"`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ApplyOp {
    pub op: String,
    pub path: String,
    #[serde(default)]
    pub section: Option<SectionId>,
    #[serde(default)]
    pub base_version: Option<String>,
    #[serde(default)]
    pub heading: Option<String>,
    #[serde(default)]
    pub level: Option<u8>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub after: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub value: Option<Value>,
    #[serde(default)]
    pub r#type: Option<String>,
    #[serde(default)]
    pub frontmatter: Option<Value>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub split_from: Option<SectionId>,
    #[serde(default)]
    pub merged_from: Option<Vec<SectionId>>,
    /// Derivation inputs for this op only. When present they replace the batch-level `inputs`
    /// for this op's content changes; when absent the batch-level inputs apply (docs/APPLY.md).
    #[serde(default)]
    pub inputs: Option<Vec<ApplyInput>>,
    /// Overrides the batch-level `inputs_complete` for this op.
    #[serde(default)]
    pub inputs_complete: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    Version(ChangeId),
    Absent,
    Any,
}

pub fn parse_base(s: Option<&str>) -> Result<Option<Base>> {
    match s {
        None => Ok(None),
        Some("absent") => Ok(Some(Base::Absent)),
        Some("any") => Ok(Some(Base::Any)),
        Some(v) => {
            Ok(Some(Base::Version(v.parse().map_err(|_| {
                WispError::usage(format!("bad base version {v:?}"))
            })?)))
        }
    }
}

fn heading_line_for(level: u8, heading: &str, le: &str) -> String {
    format!("{} {}{}", "#".repeat(level.max(1) as usize), heading, le)
}

fn ensure_trailing_newline(mut s: String, le: &str) -> String {
    if !s.is_empty() && !s.ends_with('\n') {
        s.push_str(le);
    }
    s
}

/// `wisp cat <path>[#section] --json`: content, version, and the ref head (how agents obtain base versions).
pub fn cat(
    repo: &mut Repository,
    ref_name: &str,
    spec: &str,
    version: Option<ChangeId>,
) -> Result<Value> {
    let head = repo.head(ref_name)?;
    if let Some(v) = version {
        // Historical read from the cold tier.
        let ch = Ledger::get_change(repo.ledger.conn(), v)?
            .ok_or_else(|| WispError::not_found(format!("no change {v}")))?;
        let pr = ch
            .payload
            .ok_or_else(|| WispError::not_found("change has no content"))?;
        let pt = repo
            .read_payload(ch.scope, &pr)?
            .ok_or_else(|| WispError::key_unavailable("content erased"))?;
        let content = match ch.op {
            Op::AddSection | Op::UpdateSection | Op::Split | Op::MoveSection => {
                let sb = SectionBody::decode(&pt)?;
                json!({ "heading": sb.heading, "level": sb.level, "content": sb.body })
            }
            Op::AppendSection | Op::PrependSection => {
                let f = crate::payloads::SectionFragment::decode(&pt)?;
                json!({ "content": f.content })
            }
            _ => json!({ "content": String::from_utf8_lossy(&pt) }),
        };
        return Ok(
            json!({ "ref": ref_name, "head": head.map(|h| h.to_string()), "version": v.to_string(), "op": ch.op.as_str(), "data": content }),
        );
    }
    let (c, section) = resolve_target(repo, ref_name, spec)?;
    let conn = repo.hot(ref_name)?.conn();
    match section {
        Some(s) => {
            let st = Hot::section(conn, s)?.ok_or_else(|| WispError::not_found("section"))?;
            Ok(json!({
                "ref": ref_name, "head": head.map(|h| h.to_string()),
                "path": c.path, "concept": c.concept.to_string(), "section": s.to_string(),
                "version": st.version.to_string(), "heading": st.heading, "level": st.level, "content": st.body
            }))
        }
        None => {
            let sections: Vec<Value> = Hot::sections_of(conn, c.concept)?
                .into_iter()
                .map(|s| json!({ "section": s.section.to_string(), "version": s.version.to_string(), "heading": s.heading, "level": s.level, "content": s.body }))
                .collect();
            let entries: Vec<Value> = Hot::frontmatter_of(conn, c.concept)?
                .into_iter()
                .map(|e| json!({ "key": e.key, "raw": e.raw, "version": e.version.to_string() }))
                .collect();
            Ok(json!({
                "ref": ref_name, "head": head.map(|h| h.to_string()),
                "path": c.path, "concept": c.concept.to_string(), "version": c.version.to_string(),
                "content_version": c.content_version.map(|v| v.to_string()),
                "type": c.type_, "status": c.status.map(|s| s.as_str()),
                "frontmatter": entries, "sections": sections
            }))
        }
    }
}

/// Plan one `apply` operation against the ref's hot tier.
fn plan_op(repo: &mut Repository, ref_name: &str, o: &ApplyOp, le: &str) -> Result<PlannedOp> {
    let base = parse_base(o.base_version.as_deref())?;
    let op = Op::parse(&o.op).ok_or_else(|| WispError::usage(format!("unknown op {:?}", o.op)))?;
    let pre_section = |section: SectionId, cur: ChangeId| -> Precondition {
        match base {
            Some(Base::Version(v)) => Precondition::SectionVersion {
                section,
                version: v,
            },
            Some(Base::Any) => Precondition::Any,
            Some(Base::Absent) | None => Precondition::SectionVersion {
                section,
                version: cur,
            },
        }
    };
    match op {
        Op::CreateConcept => {
            let path = concept_path_of(&o.path);
            let checkout_file = format!("{path}.md");
            if repo.is_reserved_path(&checkout_file) {
                return Err(WispError::refused(format!(
                    "cannot create concept at {:?}: {checkout_file} is reserved (OKF §3.1: index.md and log.md are generated views, not concept documents)",
                    o.path
                )));
            }
            let cid = ConceptId::new();
            let cscope = ScopeId::new();
            repo.new_scope_key(cscope)?;
            // A type is frontmatter; a profile that requires none creates plain documents.
            let type_ = match &o.r#type {
                Some(t) => Some(t.clone()),
                None if !repo.profile.requires_frontmatter() => None,
                None => return Err(WispError::usage("create requires --type")),
            };
            let mut p = PlannedOp::new(Op::CreateConcept, Target::Concept { concept: cid }, cscope)
                .with_new_scope(ScopeKind::Concept { concept: cid })
                .with_payload(PayloadKind::Path, path.as_bytes().to_vec())
                .with_precondition(Precondition::PathFree(path.clone()))
                .with_path(format!("{path}.md"));
            p.policy = PolicyFacts {
                concept_type: type_,
                ..Default::default()
            };
            Ok(p)
        }
        Op::AddSection | Op::Split => {
            let (c, _) = resolve_target(repo, ref_name, &o.path)?;
            let heading = o
                .heading
                .clone()
                .ok_or_else(|| WispError::usage("add-section requires --heading"))?;
            let level = o.level.unwrap_or(2);
            let after = match o.after.as_deref() {
                None | Some("^") | Some("") => None,
                Some(k) => match k.parse::<SectionId>() {
                    Ok(id) => Some(id),
                    // Not an id: a heading of this document.
                    Err(_) => {
                        let spec = format!("{}#{}", o.path.split('#').next().unwrap_or(&o.path), k);
                        resolve_target(repo, ref_name, &spec)?.1
                    }
                },
            };
            let body = ensure_trailing_newline(o.content.clone().unwrap_or_default(), le);
            let sid = SectionId::new();
            let sscope = ScopeId::new();
            let sb = SectionBody {
                level,
                heading: heading.clone(),
                heading_line: heading_line_for(level, &heading, le),
                body,
                after,
                at_start: false,
            };
            let mut p = PlannedOp::new(
                op,
                Target::Section {
                    concept: c.concept,
                    section: sid,
                },
                sscope,
            )
            .with_new_scope(ScopeKind::Section {
                concept: c.concept,
                section: sid,
            })
            .with_payload(PayloadKind::Section, sb.encode())
            .with_precondition(Precondition::ConceptLive(c.concept))
            .with_path(format!("{}.md", c.path));
            p.policy = PolicyFacts {
                concept_type: c.type_.clone(),
                section_heading: Some(heading),
                ..Default::default()
            };
            p.note = o.note.clone();
            if let Some(from) = o.split_from {
                p.lineage = Some(Lineage::SplitFrom { section: from });
            }
            Ok(p)
        }
        Op::UpdateSection => {
            let spec = match o.section {
                Some(s) => format!("{}#{}", o.path, s),
                None => o.path.clone(),
            };
            let (c, section) = resolve_target(repo, ref_name, &spec)?;
            let s = section.ok_or_else(|| WispError::usage("update requires <path>#<section>"))?;
            let st = Hot::section(repo.hot(ref_name)?.conn(), s)?
                .ok_or_else(|| WispError::not_found("section"))?;
            let level = o.level.unwrap_or(st.level);
            let heading = o.heading.clone().unwrap_or_else(|| st.heading.clone());
            let heading_line = if o.heading.is_some() || o.level.is_some() {
                heading_line_for(level, &heading, le)
            } else {
                st.heading_line.clone()
            };
            let body =
                ensure_trailing_newline(o.content.clone().unwrap_or_else(|| st.body.clone()), le);
            let sb = SectionBody {
                level,
                heading: heading.clone(),
                heading_line,
                body,
                after: None,
                at_start: false,
            };
            let mut p = PlannedOp::new(
                Op::UpdateSection,
                Target::Section {
                    concept: c.concept,
                    section: s,
                },
                st.scope,
            )
            .with_payload(PayloadKind::Section, sb.encode())
            .with_precondition(pre_section(s, st.version))
            .with_path(format!("{}.md", c.path));
            p.policy = PolicyFacts {
                concept_type: c.type_.clone(),
                section_heading: Some(st.heading.clone()),
                ..Default::default()
            };
            p.note = o.note.clone();
            if let Some(m) = &o.merged_from {
                p.lineage = Some(Lineage::MergedFrom {
                    sections: m.clone(),
                });
            }
            Ok(p)
        }
        Op::AppendSection | Op::PrependSection => {
            let spec = match o.section {
                Some(s) => format!("{}#{}", o.path, s),
                None => o.path.clone(),
            };
            let (c, section) = resolve_target(repo, ref_name, &spec)?;
            let s = section
                .ok_or_else(|| WispError::usage("append/prepend requires <path>#<section>"))?;
            let st = Hot::section(repo.hot(ref_name)?.conn(), s)?
                .ok_or_else(|| WispError::not_found("section"))?;
            let content = o
                .content
                .clone()
                .ok_or_else(|| WispError::usage("append/prepend requires --content"))?;
            let frag = crate::payloads::SectionFragment {
                content: ensure_trailing_newline(content, le),
            };
            let mut p = PlannedOp::new(
                op,
                Target::Section {
                    concept: c.concept,
                    section: s,
                },
                st.scope,
            )
            .with_payload(PayloadKind::SectionFragment, frag.encode())
            .with_precondition(Precondition::Any)
            .with_path(format!("{}.md", c.path));
            p.policy = PolicyFacts {
                concept_type: c.type_.clone(),
                section_heading: Some(st.heading.clone()),
                ..Default::default()
            };
            p.note = o.note.clone();
            Ok(p)
        }
        Op::RemoveSection => {
            let spec = match o.section {
                Some(s) => format!("{}#{}", o.path, s),
                None => o.path.clone(),
            };
            let (c, section) = resolve_target(repo, ref_name, &spec)?;
            let s = section
                .ok_or_else(|| WispError::usage("remove-section requires <path>#<section>"))?;
            let st = Hot::section(repo.hot(ref_name)?.conn(), s)?
                .ok_or_else(|| WispError::not_found("section"))?;
            let mut p = PlannedOp::new(
                Op::RemoveSection,
                Target::Section {
                    concept: c.concept,
                    section: s,
                },
                st.scope,
            )
            .with_precondition(pre_section(s, st.version))
            .with_path(format!("{}.md", c.path));
            p.policy = PolicyFacts {
                concept_type: c.type_.clone(),
                section_heading: Some(st.heading.clone()),
                ..Default::default()
            };
            p.note = o.note.clone();
            Ok(p)
        }
        Op::SetKey | Op::UnsetKey => {
            let (c, _) = resolve_target(repo, ref_name, &o.path)?;
            let key = o
                .key
                .clone()
                .ok_or_else(|| WispError::usage("set/unset require a key"))?;
            if repo.profile.managed_keys().contains(&key.as_str()) || key == repo.identity_key() {
                return Err(WispError::refused(format!(
                    "`{key}` is a managed key; it is rendered from the log"
                )));
            }
            let existing = Hot::frontmatter_entry(repo.hot(ref_name)?.conn(), c.concept, &key)?;
            let pre = match base {
                Some(Base::Version(v)) => Precondition::EntryVersion {
                    concept: c.concept,
                    key: key.clone(),
                    version: Some(v),
                },
                Some(Base::Absent) => Precondition::EntryVersion {
                    concept: c.concept,
                    key: key.clone(),
                    version: None,
                },
                Some(Base::Any) => Precondition::Any,
                None => Precondition::EntryVersion {
                    concept: c.concept,
                    key: key.clone(),
                    version: existing.as_ref().map(|e| e.version),
                },
            };
            let raw = if op == Op::SetKey {
                let v = o
                    .value
                    .clone()
                    .ok_or_else(|| WispError::usage("set requires a value"))?;
                let yv: serde_yaml::Value = serde_yaml::to_value(&v)
                    .map_err(|e| WispError::usage(format!("value: {e}")))?;
                wisp_parse::frontmatter::format_entry(&key, &yv, le)
            } else {
                String::new()
            };
            let key_commit = {
                let k = repo.scope_key(c.scope)?;
                wisp_crypto::commitment(
                    &k.commit_key(repo.repo_id()),
                    PayloadKind::FrontmatterEntry,
                    key.as_bytes(),
                )
            };
            let mut p = PlannedOp::new(
                op,
                Target::FrontmatterKey {
                    concept: c.concept,
                    key_commit,
                },
                c.scope,
            )
            .with_payload(
                PayloadKind::FrontmatterEntry,
                encode_frontmatter(&key, &raw),
            )
            .with_precondition(pre)
            .with_path(format!("{}.md", c.path));
            p.policy = PolicyFacts {
                concept_type: c.type_.clone(),
                key: Some(key),
                ..Default::default()
            };
            p.note = o.note.clone();
            Ok(p)
        }
        Op::SetStatus => {
            let (c, _) = resolve_target(repo, ref_name, &o.path)?;
            let v = o
                .value
                .as_ref()
                .and_then(|v| v.as_str())
                .ok_or_else(|| WispError::usage("set_status requires a value"))?;
            let st = Status::parse(v)
                .ok_or_else(|| WispError::usage("status must be draft, stable, or deprecated"))?;
            let mut p = PlannedOp::new(
                Op::SetStatus,
                Target::Concept { concept: c.concept },
                c.scope,
            )
            .with_payload(PayloadKind::Status, st.as_str().as_bytes().to_vec())
            .with_precondition(Precondition::ConceptLive(c.concept))
            .with_path(format!("{}.md", c.path));
            p.policy = PolicyFacts {
                concept_type: c.type_.clone(),
                ..Default::default()
            };
            Ok(p)
        }
        Op::Verify => {
            let (c, _) = resolve_target(repo, ref_name, &o.path)?;
            let cv = c.content_version.unwrap_or(c.version);
            let mut p = PlannedOp::new(Op::Verify, Target::Concept { concept: c.concept }, c.scope)
                .with_precondition(match base {
                    Some(Base::Version(v)) => Precondition::ContentVersion {
                        concept: c.concept,
                        version: v,
                    },
                    _ => Precondition::ContentVersion {
                        concept: c.concept,
                        version: cv,
                    },
                })
                .with_path(format!("{}.md", c.path));
            p.policy = PolicyFacts {
                concept_type: c.type_.clone(),
                ..Default::default()
            };
            Ok(p)
        }
        Op::SourcePut | Op::SourceRemove => {
            let (c, _) = resolve_target(repo, ref_name, &o.path)?;
            let id = o
                .key
                .clone()
                .or_else(|| {
                    o.value
                        .as_ref()
                        .and_then(|v| v.get("id"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                })
                .ok_or_else(|| WispError::usage("source ops need an id"))?;
            let existing = Hot::sources_of(repo.hot(ref_name)?.conn(), c.concept)?
                .into_iter()
                .find(|s| s.source_id == id);
            let mut p = PlannedOp::new(
                op,
                Target::Source {
                    concept: c.concept,
                    source: id.clone(),
                },
                c.scope,
            )
            .with_precondition(Precondition::SourceVersion {
                concept: c.concept,
                id: id.clone(),
                version: existing.map(|e| e.version),
            })
            .with_path(format!("{}.md", c.path));
            if op == Op::SourcePut {
                let mut rec = o.value.clone().unwrap_or(json!({}));
                if rec.get("id").is_none() {
                    rec["id"] = json!(id);
                }
                p.payload = Some((PayloadKind::SourceRecord, encode_source(&id, &rec)));
            }
            p.policy = PolicyFacts {
                concept_type: c.type_.clone(),
                ..Default::default()
            };
            Ok(p)
        }
        other => Err(WispError::usage(format!(
            "{} is not a headless operation",
            other.as_str()
        ))),
    }
}

pub use crate::apply_resolve::{
    apply_with_resolve, patch_batch_from_conflicts, ApplyResolvePolicy, ApplyResolveStats,
};

/// `wisp apply`: one batch, one changeset. Routes through the runtime when `[runtime] enabled` is true.
pub fn apply(repo: &mut Repository, batch: ApplyBatch, default_ref: Option<&str>) -> Result<Value> {
    if repo.manifest.runtime.enabled {
        return apply_via_runtime(repo, batch, default_ref);
    }
    apply_direct(repo, batch, default_ref)
}

fn apply_via_runtime(
    repo: &Repository,
    batch: ApplyBatch,
    default_ref: Option<&str>,
) -> Result<Value> {
    let timeout_ms = repo.manifest.runtime.timeout_ms.max(1);
    let actor = batch
        .actor
        .clone()
        .unwrap_or_else(|| "process:agent".into());
    let v = serde_json::to_value(&batch)?;
    crate::runtime::rpc_apply(&repo.wisp_dir, &actor, v, default_ref, timeout_ms)
}

/// Commit on this `Repository` handle (ledger writer path).
pub fn apply_direct(
    repo: &mut Repository,
    batch: ApplyBatch,
    default_ref: Option<&str>,
) -> Result<Value> {
    crate::timing::phase("apply.total", || apply_inner(repo, batch, default_ref))
}

/// Rewrite section ops whose `path` is `<path>#<heading>` to carry the section id, so the
/// rest of the write path (preconditions, conflict refresh) sees ids only. The heading must
/// occur exactly once in the document ([`resolve_target`]).
pub fn name_sections(repo: &mut Repository, ref_name: &str, batch: &mut ApplyBatch) -> Result<()> {
    for o in batch.ops.iter_mut() {
        if o.section.is_some()
            || !matches!(
                o.op.as_str(),
                "update_section" | "append_section" | "prepend_section" | "remove_section"
            )
        {
            continue;
        }
        let Some((path, _)) = o.path.split_once('#') else {
            continue;
        };
        let path = path.to_string();
        let (_, section) = resolve_target(repo, ref_name, &o.path)?;
        o.path = path;
        o.section = section;
    }
    Ok(())
}

fn apply_inner(
    repo: &mut Repository,
    mut batch: ApplyBatch,
    default_ref: Option<&str>,
) -> Result<Value> {
    let ref_name = batch
        .r#ref
        .clone()
        .or_else(|| default_ref.map(|s| s.to_string()))
        .unwrap_or_else(|| MAIN_REF.to_string());
    name_sections(repo, &ref_name, &mut batch)?;
    let actor = batch.actor.clone().unwrap_or_else(|| repo.default_actor());
    let le = "\n";
    let mut ops = Vec::with_capacity(batch.ops.len());
    for o in &batch.ops {
        ops.push(crate::timing::phase("apply.plan_op", || {
            plan_op(repo, &ref_name, o, le)
        })?);
    }
    // A `create` may be followed by frontmatter and content in the same batch.
    // Extra planned ops, each tagged with the index of the batch op it belongs to.
    let mut extra: Vec<(usize, PlannedOp)> = Vec::new();
    for (oi, (o, p)) in batch.ops.iter().zip(ops.iter()).enumerate() {
        if p.op == Op::CreateConcept {
            let Target::Concept { concept } = &p.target else {
                continue;
            };
            let cscope = p.scope;
            let mut fm = serde_json::Map::new();
            if let Some(t) = &o.r#type {
                fm.insert("type".into(), json!(t));
            }
            if let Some(Value::Object(m)) = &o.frontmatter {
                for (k, v) in m {
                    fm.insert(k.clone(), v.clone());
                }
            }
            for (k, v) in fm {
                if repo.profile.managed_keys().contains(&k.as_str()) || k == repo.identity_key() {
                    continue;
                }
                let yv: serde_yaml::Value = serde_yaml::to_value(&v)
                    .map_err(|e| WispError::usage(format!("value: {e}")))?;
                let raw = wisp_parse::frontmatter::format_entry(&k, &yv, le);
                let key_commit = {
                    let key = repo.scope_key(cscope)?;
                    wisp_crypto::commitment(
                        &key.commit_key(repo.repo_id()),
                        PayloadKind::FrontmatterEntry,
                        k.as_bytes(),
                    )
                };
                let mut e = PlannedOp::new(
                    Op::SetKey,
                    Target::FrontmatterKey {
                        concept: *concept,
                        key_commit,
                    },
                    cscope,
                )
                .with_payload(PayloadKind::FrontmatterEntry, encode_frontmatter(&k, &raw))
                .with_path(p.path.clone().unwrap_or_default());
                e.policy = PolicyFacts {
                    concept_type: o.r#type.clone(),
                    key: Some(k),
                    ..Default::default()
                };
                extra.push((oi, e));
            }
            // The content. A profile that keeps identity in the ledger (plain markdown) cuts it
            // into sections here, so each heading is addressable at once; other profiles keep
            // it whole as the preamble and section it on the next record.
            let text = ensure_trailing_newline(o.content.clone().unwrap_or_default(), le);
            let mut parts: Vec<(u8, String, String, String)> = Vec::new();
            if repo.profile.writes_identity() {
                parts.push((0, String::new(), String::new(), text));
            } else {
                for s in wisp_parse::sections::section(&text).sections {
                    parts.push((s.level, s.heading, s.heading_line, s.body));
                }
                if parts.first().map(|p| p.0) != Some(0) {
                    parts.insert(0, (0, String::new(), String::new(), String::new()));
                }
            }
            let mut prev: Option<SectionId> = None;
            for (level, heading, heading_line, body) in parts {
                let sid = SectionId::new();
                let sscope = ScopeId::new();
                let sb = SectionBody {
                    level,
                    heading: heading.clone(),
                    heading_line,
                    body,
                    after: prev,
                    at_start: level == 0,
                };
                let mut add = PlannedOp::new(
                    Op::AddSection,
                    Target::Section {
                        concept: *concept,
                        section: sid,
                    },
                    sscope,
                )
                .with_new_scope(ScopeKind::Section {
                    concept: *concept,
                    section: sid,
                })
                .with_payload(PayloadKind::Section, sb.encode())
                .with_path(p.path.clone().unwrap_or_default());
                if level != 0 {
                    add.policy = PolicyFacts {
                        concept_type: o.r#type.clone(),
                        section_heading: Some(heading),
                        ..Default::default()
                    };
                    prev = Some(sid);
                }
                extra.push((oi, add));
            }
        }
    }
    // Inputs: an op's own `inputs` replace the batch-level inputs for that op; otherwise the
    // batch-level inputs apply. They attach to content changes only.
    let batch_inputs = crate::timing::phase("apply.resolve_inputs", || {
        resolve_inputs(repo, &ref_name, &batch.inputs)
    })?;
    let mut op_inputs: Vec<Vec<InputRef>> = Vec::with_capacity(batch.ops.len());
    for o in &batch.ops {
        op_inputs.push(match &o.inputs {
            Some(own) => crate::timing::phase("apply.resolve_inputs", || {
                resolve_inputs(repo, &ref_name, own)
            })?,
            None => batch_inputs.clone(),
        });
    }
    let op_complete: Vec<bool> = batch
        .ops
        .iter()
        .map(|o| o.inputs_complete.unwrap_or(batch.inputs_complete))
        .collect();
    for (oi, p) in ops.iter_mut().enumerate() {
        if p.op.is_content_change() {
            p.inputs = op_inputs[oi].clone();
            p.inputs_complete = op_complete[oi];
        }
    }
    for (oi, p) in extra.iter_mut() {
        if p.op.is_content_change() {
            p.inputs = op_inputs[*oi].clone();
            p.inputs_complete = op_complete[*oi];
        }
    }
    ops.extend(extra.into_iter().map(|(_, p)| p));

    let mut req = CommitRequest::new(&ref_name, &actor);
    req.base = batch.base;
    req.message = batch.message.clone();
    req.assert_head = batch.assert_head;
    for a in &batch.assert {
        let (c, _) = resolve_target(repo, &ref_name, &a.path)?;
        match a.section {
            Some(s) => req.asserts.push(Assertion::Section {
                section: s,
                version: a.version,
                path: a.path.clone(),
            }),
            None => req.asserts.push(Assertion::Concept {
                concept: c.concept,
                version: a.version,
                path: a.path.clone(),
            }),
        }
    }
    req.ops = ops;
    let out = crate::timing::phase("apply.commit", || commit(repo, req))?;
    let versions: Vec<Value> = out
        .changes
        .iter()
        .filter(|c| c.op != Op::RegisterActor)
        .map(|c| {
            let mut v = json!({ "op": c.op.as_str(), "version": c.id.to_string() });
            if let Some(s) = c.target.section() {
                v["section"] = json!(s.to_string());
            }
            if let Some(cp) = c.target.concept() {
                v["concept"] = json!(cp.to_string());
            }
            v
        })
        .collect();
    let mut result = json!({
        "ref": ref_name,
        "changeset": out.changeset.to_string(),
        "seq": out.seq,
        "head": out.changeset.to_string(),
        "changes": versions,
    });
    if let Some(w) = missing_inputs_warning(&actor, &out.changes) {
        result["warnings"] = json!([w]);
    }
    Ok(result)
}

/// Parse `<path>[#<section>[@<changeset>]]` (the `--input` syntax). A section id that does not
/// parse is an error rather than a silent fall back to a whole-concept input.
pub fn parse_input_spec(spec: &str) -> Result<ApplyInput> {
    let Some((path, rest)) = spec.split_once('#') else {
        return Ok(ApplyInput {
            concept: spec.to_string(),
            section: None,
            at: None,
        });
    };
    let (sec, at) = match rest.split_once('@') {
        Some((s, a)) => (s, Some(a)),
        None => (rest, None),
    };
    let section = sec.parse::<SectionId>().map_err(|_| {
        WispError::usage(format!(
            "--input {spec:?}: bad section id {sec:?} (expected <path>[#<section>[@<changeset>]])"
        ))
    })?;
    let at =
        match at {
            Some(a) => Some(a.parse::<ChangesetId>().map_err(|_| {
                WispError::usage(format!("--input {spec:?}: bad changeset id {a:?}"))
            })?),
            None => None,
        };
    Ok(ApplyInput {
        concept: path.to_string(),
        section: Some(section),
        at,
    })
}

/// Resolve declared inputs against `ref_name` and validate any pinned snapshot: the changeset
/// must exist and the section (or concept) must exist at it, under the concept the path names.
/// An input without `at` stays unpinned; the read snapshot is never inferred from the head.
pub fn resolve_inputs(
    repo: &mut Repository,
    ref_name: &str,
    inputs: &[ApplyInput],
) -> Result<Vec<InputRef>> {
    let mut out = Vec::with_capacity(inputs.len());
    for i in inputs {
        let (c, _) = resolve_target(repo, ref_name, &i.concept)?;
        if let Some(at) = i.at {
            validate_pin(repo, &i.concept, c.concept, i.section, at)?;
        }
        out.push(InputRef::Concept {
            concept: c.concept,
            section: i.section,
            at: i.at,
        });
    }
    Ok(out)
}

fn validate_pin(
    repo: &Repository,
    path: &str,
    concept: ConceptId,
    section: Option<SectionId>,
    at: ChangesetId,
) -> Result<()> {
    let conn = repo.ledger.conn();
    let mut h = crate::snapshot::History::new(conn)?;
    if !h.changeset_exists(at)? {
        let as_change = ChangeId::from_bytes(at.bytes());
        if Ledger::get_change(conn, as_change)?.is_some() {
            return Err(WispError::usage(format!(
                "input pin {at} is a change (section version), not a changeset; pin the snapshot you read, e.g. `head` from `wisp cat --json`"
            )));
        }
        return Err(WispError::not_found(format!(
            "input pin {at}: no such changeset"
        )));
    }
    match section {
        Some(s) => {
            let st = h.section_at(s, at, None)?.ok_or_else(|| {
                WispError::not_found(format!(
                    "input {path}#{s}@{at}: section does not exist at that snapshot"
                ))
            })?;
            if st.target.concept() != Some(concept) {
                return Err(WispError::usage(format!(
                    "input {path}#{s}@{at}: at that snapshot the section belongs to another concept"
                )));
            }
        }
        None => {
            if !h.concept_exists_at(concept, at)? {
                return Err(WispError::not_found(format!(
                    "input {path}@{at}: concept does not exist at that snapshot"
                )));
            }
        }
    }
    Ok(())
}

/// A structured warning (never a refusal) when a non-human actor writes section content and
/// declares no inputs. It checks that inputs were declared, not that they are complete.
pub fn missing_inputs_warning(actor: &str, changes: &[Change]) -> Option<Value> {
    if actor.starts_with("human:") {
        return None;
    }
    let sections: Vec<Value> = changes
        .iter()
        .filter(|c| {
            crate::snapshot::writes_section_content(c.op)
                && c.inputs.is_empty()
                && !c.inputs_complete
        })
        .filter_map(|c| c.target.section().map(|s| json!(s.to_string())))
        .collect();
    if sections.is_empty() {
        return None;
    }
    Some(json!({
        "code": "no_declared_inputs",
        "message": "section content was written by a non-human actor with no declared inputs; pass --input <path>#<section>@<changeset> for what it was derived from",
        "actor": actor,
        "sections": sections,
    }))
}

/// After a headless commit to a ref checked out in the main worktree, rewrite affected files whose
/// on-disk content still matches `checkout.idx`; files with unrecorded edits keep their old base.
pub fn refresh_worktree_after_headless(
    repo: &mut Repository,
    ref_name: &str,
) -> Result<Vec<String>> {
    if ref_name != MAIN_REF {
        return Ok(vec![]);
    }
    let root = repo.root.clone();
    let _lock = crate::timing::phase("worktree.lock", || {
        checkout::WorktreeLock::acquire(&repo.wisp_dir)
    })?;
    let idx_path = checkout::checkout_idx_path(repo, &root);
    let Some(old) = crate::timing::phase("worktree.load_index", || {
        checkout::CheckoutIndex::load(&idx_path)
    })?
    else {
        return Ok(vec![]);
    };
    // Which files have unrecorded edits?
    let mut dirty: std::collections::HashSet<String> = std::collections::HashSet::new();
    crate::timing::phase("worktree.scan_dirty", || {
        for (rel, rec) in &old.files {
            if checkout::file_changed(&root.join(rel), rec) {
                dirty.insert(rel.clone());
            }
        }
    });
    // Render the new view into a temp dir, then copy over only clean files.
    let tmp = repo
        .wisp_dir
        .join("cache")
        .join(format!("headless-{}", ChangeId::new()));
    std::fs::create_dir_all(&tmp)?;
    let fresh = crate::timing::phase("worktree.write_tree", || {
        checkout::write_tree(repo, ref_name, &tmp, false, false, false)
    })?;
    let mut new_idx = old.clone();
    new_idx.head = fresh.head;
    let mut rewritten = Vec::new();
    crate::timing::phase("worktree.sync_files", || -> Result<()> {
        for (rel, rec) in &fresh.files {
            if dirty.contains(rel) {
                continue;
            }
            let src = tmp.join(rel);
            let dst = root.join(rel);
            let bytes = std::fs::read(&src).map_err(|e| {
                let listing: Vec<String> = std::fs::read_dir(&tmp)
                    .map(|rd| {
                        rd.flatten()
                            .map(|x| x.file_name().to_string_lossy().to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                WispError::internal(format!(
                    "read {}: {e}; tmp exists={} listing={:?} files={:?}",
                    src.display(),
                    tmp.exists(),
                    listing,
                    fresh.files.keys().collect::<Vec<_>>()
                ))
            })?;
            let same = std::fs::read(&dst).map(|b| b == bytes).unwrap_or(false);
            if !same {
                checkout::write_atomic(&dst, &bytes)?;
                rewritten.push(rel.clone());
            }
            new_idx.files.insert(
                rel.clone(),
                checkout::file_record(&dst, &rec.kind, rec.id.clone())?,
            );
        }
        Ok(())
    })?;
    // Base versions for clean concepts advance; dirty files keep their old base.
    for (cid, base) in &fresh.concepts {
        let rel = format!("{}.md", base.path);
        if !dirty.contains(&rel) {
            new_idx.concepts.insert(cid.clone(), base.clone());
        }
    }
    new_idx.assets = fresh.assets.clone();
    crate::timing::phase("worktree.save_index", || new_idx.save(&idx_path))?;
    crate::timing::phase("worktree.cleanup_tmp", || {
        let _ = std::fs::remove_dir_all(&tmp);
    });
    Ok(rewritten)
}

/// Convenience: a single-op batch.
pub fn single(
    repo: &mut Repository,
    ref_name: Option<&str>,
    actor: Option<String>,
    message: Option<String>,
    base: Option<ChangesetId>,
    op: ApplyOp,
) -> Result<Value> {
    let batch = ApplyBatch {
        r#ref: ref_name.map(|s| s.to_string()),
        base,
        actor,
        message,
        ops: vec![op],
        inputs: vec![],
        assert: vec![],
        assert_head: None,
        inputs_complete: false,
    };
    apply(repo, batch, None)
}
