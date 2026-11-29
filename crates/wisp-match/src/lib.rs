//! `wisp-match`: section identity on record (§7.5) and concept identity on record (§7.4).
//!
//! Identity is deterministic: no similarity scoring. Every decision names the rule that made it,
//! which `wisp diff --explain` prints.

use std::collections::{HashMap, HashSet};
use wisp_model::{ConceptId, SectionId};
use wisp_parse::{Anchor, ParsedSection};

/// A section as the target ref's hot tier knows it.
#[derive(Clone, Debug)]
pub struct PriorSection {
    pub id: SectionId,
    pub level: u8,
    pub heading: String,
    pub heading_line: String,
    pub body: String,
}

/// What the matcher needs to know about the rest of the repository.
pub trait Context {
    /// The concept that currently owns `section`, if it is a known section of another concept.
    fn owner_of(&self, section: SectionId) -> Option<ConceptId>;
    /// Whether that owner still contains the section in the files being recorded now.
    fn owner_still_has(&self, section: SectionId) -> bool;
    /// Whether this ID belongs to an erased scope (never reused, §7.5 rule 4).
    fn is_erased(&self, section: SectionId) -> bool;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Rule 1: known anchor, same concept.
    Same { id: SectionId },
    /// Rule 2: known anchor of another concept whose owner no longer has it.
    Moved { id: SectionId, from: ConceptId },
    /// Rule 2/3: a copy; new ID with CopiedFrom lineage.
    Copied {
        new_id: SectionId,
        from_concept: ConceptId,
        from_section: SectionId,
    },
    /// Rule 4: anchor of an erased scope; new ID.
    Reminted {
        new_id: SectionId,
        erased: SectionId,
    },
    /// Rule 5: unknown well-formed anchor, adopted as the ID.
    Adopted { id: SectionId },
    /// Rule 6a: anchor repaired by heading/level or exact body.
    Repaired { id: SectionId },
    /// Rule 8: no anchors in the file; aligned to a prior section by heading, body, or slot.
    Aligned { id: SectionId },
    /// Rule 6b: split from the preceding anchored section.
    Split { new_id: SectionId, from: SectionId },
    /// Rule 6c: a new section.
    Added { new_id: SectionId },
}

impl Decision {
    pub fn id(&self) -> SectionId {
        match self {
            Decision::Same { id }
            | Decision::Moved { id, .. }
            | Decision::Adopted { id }
            | Decision::Repaired { id }
            | Decision::Aligned { id } => *id,
            Decision::Copied { new_id, .. }
            | Decision::Reminted { new_id, .. }
            | Decision::Split { new_id, .. }
            | Decision::Added { new_id } => *new_id,
        }
    }
    pub fn rule(&self) -> &'static str {
        match self {
            Decision::Same { .. } => "7.5.1 known anchor, same concept",
            Decision::Moved { .. } => "7.5.2 known anchor, another concept: move",
            Decision::Copied { .. } => "7.5.2/3 copy: new ID, CopiedFrom",
            Decision::Reminted { .. } => "7.5.4 erased anchor: new ID",
            Decision::Adopted { .. } => "7.5.5 unknown anchor adopted",
            Decision::Repaired { .. } => "7.5.6 anchor repaired",
            Decision::Aligned { .. } => "7.5.8 unanchored section aligned",
            Decision::Split { .. } => "7.5.6 split from preceding section",
            Decision::Added { .. } => "7.5.6 new section",
        }
    }
    /// Whether the file must be rewritten to carry this section's anchor.
    pub fn needs_anchor_write(&self) -> bool {
        !matches!(
            self,
            Decision::Same { .. }
                | Decision::Moved { .. }
                | Decision::Adopted { .. }
                | Decision::Aligned { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removed {
    pub id: SectionId,
    /// Rule 7: the surviving section whose new body contains this section's previous body.
    pub merged_into: Option<SectionId>,
}

#[derive(Clone, Debug, Default)]
pub struct MatchResult {
    /// One decision per parsed section, in document order.
    pub decisions: Vec<Decision>,
    pub removed: Vec<Removed>,
    pub reports: Vec<String>,
    /// Rule 8 pairings that were inferred (everything but an unchanged heading in order).
    pub aligned: Vec<Alignment>,
}

/// One inferred rule 8 pairing: the parsed section at `index` continues the prior section
/// `id`, which was headed `was`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alignment {
    /// Index into the parsed sections.
    pub index: usize,
    /// The prior section it continues.
    pub id: SectionId,
    /// `moved` (same heading, new position), `retitled` (same body, new heading), or
    /// `retitled_and_edited` (same slot, most words kept).
    pub how: &'static str,
    /// The prior section's heading.
    pub was: String,
}

/// Normalize for comparison: line endings to `\n`, trailing whitespace trimmed per line, and
/// trailing blank lines collapsed to one line break (§7.5).
pub fn normalize(s: &str) -> String {
    let s = s.replace("\r\n", "\n");
    let mut out = String::with_capacity(s.len());
    for line in s.split_inclusive('\n') {
        let (content, nl) = match line.strip_suffix('\n') {
            Some(c) => (c, "\n"),
            None => (line, ""),
        };
        out.push_str(content.trim_end());
        out.push_str(nl);
    }
    let trimmed = out.trim_end_matches('\n');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}\n")
    }
}

/// [`normalize`] with blank lines removed. Split and merge detection compare with it, since
/// joining or cutting sections changes the blank lines around the heading.
fn without_blank_lines(s: &str) -> String {
    normalize(s)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| format!("{l}\n"))
        .collect()
}

fn normalize_heading(h: &str) -> String {
    h.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// How [`match_sections_with`] treats sections that carry no anchor.
#[derive(Clone, Copy, Debug, Default)]
pub struct MatchOptions {
    /// Align unanchored sections to prior sections by heading, body, and slot (rule 8). Used by
    /// profiles that keep identity out of the file, where no section ever has an anchor.
    pub align_unanchored: bool,
}

/// Resolve the identity of each parsed section of one concept.
pub fn match_sections(
    parsed: &[ParsedSection],
    prior: &[PriorSection],
    ctx: &dyn Context,
) -> MatchResult {
    match_sections_with(parsed, prior, ctx, MatchOptions::default())
}

/// Rule 8 (`MatchOptions::align_unanchored`): pair unanchored parsed sections with prior
/// sections that no anchor claimed. Deterministic, in four passes:
///
/// 1. longest common subsequence on (level, heading), which keeps document order;
/// 2. a (level, heading) that is unique among the leftovers on both sides (a moved section);
/// 3. a non-empty body that is unique among the leftovers on both sides (a renamed heading);
/// 4. one leftover on each side in the same slot between two paired neighbours, same level,
///    whose bodies share at least half the words of the longer one (renamed and edited at
///    once).
fn align_unanchored(
    parsed: &[ParsedSection],
    prior: &[PriorSection],
    decisions: &mut [Option<Decision>],
    matched_prior: &mut HashSet<SectionId>,
    aligned: &mut Vec<Alignment>,
) {
    let key = |level: u8, heading: &str| (level, normalize_heading(heading));
    let open_parsed = |d: &[Option<Decision>]| -> Vec<usize> {
        (0..parsed.len()).filter(|i| d[*i].is_none()).collect()
    };
    let open_prior = |m: &HashSet<SectionId>| -> Vec<usize> {
        (0..prior.len())
            .filter(|j| !m.contains(&prior[*j].id))
            .collect()
    };
    let mut pair = |i: usize,
                    j: usize,
                    how: &'static str,
                    decisions: &mut [Option<Decision>],
                    matched: &mut HashSet<SectionId>| {
        decisions[i] = Some(Decision::Aligned { id: prior[j].id });
        matched.insert(prior[j].id);
        // In-order heading matches are the normal case; report only the inferred ones.
        if how != "heading" {
            aligned.push(Alignment {
                index: i,
                id: prior[j].id,
                how,
                was: prior[j].heading.clone(),
            });
        }
    };

    // Pass 1: longest common subsequence on (level, heading).
    let u = open_parsed(decisions);
    let m = open_prior(matched_prior);
    if !u.is_empty() && !m.is_empty() && u.len().saturating_mul(m.len()) <= 16_000_000 {
        let ku: Vec<_> = u
            .iter()
            .map(|i| key(parsed[*i].level, &parsed[*i].heading))
            .collect();
        let km: Vec<_> = m
            .iter()
            .map(|j| key(prior[*j].level, &prior[*j].heading))
            .collect();
        let w = m.len() + 1;
        let mut lcs = vec![0u32; (u.len() + 1) * w];
        for a in (0..u.len()).rev() {
            for b in (0..m.len()).rev() {
                lcs[a * w + b] = if ku[a] == km[b] {
                    lcs[(a + 1) * w + b + 1] + 1
                } else {
                    lcs[(a + 1) * w + b].max(lcs[a * w + b + 1])
                };
            }
        }
        let (mut a, mut b) = (0, 0);
        while a < u.len() && b < m.len() {
            if ku[a] == km[b] {
                pair(u[a], m[b], "heading", decisions, matched_prior);
                a += 1;
                b += 1;
            } else if lcs[(a + 1) * w + b] >= lcs[a * w + b + 1] {
                a += 1;
            } else {
                b += 1;
            }
        }
    }

    // Passes 2 and 3: a key that is unique among the leftovers on both sides.
    for by_body in [false, true] {
        let u = open_parsed(decisions);
        let m = open_prior(matched_prior);
        let mut left: HashMap<(u8, String), Vec<usize>> = HashMap::new();
        let mut right: HashMap<(u8, String), Vec<usize>> = HashMap::new();
        for i in &u {
            let k = if by_body {
                (0, normalize(&parsed[*i].body))
            } else {
                key(parsed[*i].level, &parsed[*i].heading)
            };
            left.entry(k).or_default().push(*i);
        }
        for j in &m {
            let k = if by_body {
                (0, normalize(&prior[*j].body))
            } else {
                key(prior[*j].level, &prior[*j].heading)
            };
            right.entry(k).or_default().push(*j);
        }
        let mut pairs: Vec<(usize, usize)> = Vec::new();
        for (k, is) in &left {
            if by_body && k.1.trim().is_empty() {
                continue;
            }
            if let (1, Some(js)) = (is.len(), right.get(k)) {
                if js.len() == 1 {
                    pairs.push((is[0], js[0]));
                }
            }
        }
        pairs.sort();
        for (i, j) in pairs {
            let how = if by_body { "retitled" } else { "moved" };
            pair(i, j, how, decisions, matched_prior);
        }
    }

    // Pass 4: one leftover on each side in the same slot.
    let prior_pos: HashMap<SectionId, usize> =
        prior.iter().enumerate().map(|(j, p)| (p.id, j)).collect();
    let pos_of = |d: &Option<Decision>| -> Option<usize> {
        d.as_ref().and_then(|d| prior_pos.get(&d.id()).copied())
    };
    let u = open_parsed(decisions);
    let m = open_prior(matched_prior);
    let slot = |i: usize, d: &[Option<Decision>]| -> (Option<usize>, Option<usize>) {
        let lo = (0..i).rev().find_map(|x| pos_of(&d[x]));
        let hi = (i + 1..parsed.len()).find_map(|x| pos_of(&d[x]));
        (lo, hi)
    };
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for i in &u {
        let (lo, hi) = slot(*i, decisions);
        if u.iter()
            .filter(|x| slot(**x, decisions) == (lo, hi))
            .count()
            != 1
        {
            continue;
        }
        let inside: Vec<usize> = m
            .iter()
            .copied()
            .filter(|j| lo.map(|l| *j > l).unwrap_or(true) && hi.map(|h| *j < h).unwrap_or(true))
            .collect();
        let [j] = inside[..] else {
            continue;
        };
        if prior[j].level != parsed[*i].level {
            continue;
        }
        let overlap = shares_half_its_words(&prior[j].body, &parsed[*i].body);
        if overlap {
            pairs.push((*i, j));
        }
    }
    for (i, j) in pairs {
        if decisions[i].is_none() && !matched_prior.contains(&prior[j].id) {
            pair(i, j, "retitled_and_edited", decisions, matched_prior);
        }
    }
}

/// True when two bodies share at least half the words of the longer one (words are runs of
/// letters and digits, compared in lower case and counted with repetition). The evidence the
/// slot pass asks for before it calls a retitled and edited section the same section.
fn shares_half_its_words(old: &str, new: &str) -> bool {
    fn words(s: &str) -> HashMap<String, usize> {
        let mut m = HashMap::new();
        for w in s
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
        {
            *m.entry(w.to_lowercase()).or_insert(0) += 1;
        }
        m
    }
    let (a, b) = (words(old), words(new));
    let (na, nb): (usize, usize) = (a.values().sum(), b.values().sum());
    if na == 0 || nb == 0 {
        return false;
    }
    let shared: usize = a
        .iter()
        .map(|(w, n)| (*n).min(b.get(w).copied().unwrap_or(0)))
        .sum();
    shared * 2 >= na.max(nb)
}

/// [`match_sections`] with explicit options.
pub fn match_sections_with(
    parsed: &[ParsedSection],
    prior: &[PriorSection],
    ctx: &dyn Context,
    options: MatchOptions,
) -> MatchResult {
    let mut res = MatchResult::default();
    let prior_by_id: HashMap<SectionId, &PriorSection> = prior.iter().map(|p| (p.id, p)).collect();
    let mut decisions: Vec<Option<Decision>> = vec![None; parsed.len()];
    let mut seen_in_file: HashSet<SectionId> = HashSet::new();
    let mut matched_prior: HashSet<SectionId> = HashSet::new();

    // Pass 1: anchored sections.
    for (i, s) in parsed.iter().enumerate() {
        let Some(anchor) = &s.anchor else {
            // The preamble is identified by position: there is exactly one per concept.
            if s.level == 0 {
                if let Some(p) = prior
                    .iter()
                    .find(|p| p.level == 0 && !matched_prior.contains(&p.id))
                {
                    matched_prior.insert(p.id);
                    decisions[i] = Some(Decision::Repaired { id: p.id });
                }
            }
            continue;
        };
        let id = match anchor {
            Anchor::Valid(id) => *id,
            Anchor::Malformed(m) => {
                res.reports
                    .push(format!("section {i}: malformed anchor {m:?} ignored"));
                continue;
            }
        };
        // Rule 3: duplicate within the file.
        if seen_in_file.contains(&id) {
            let from_concept = prior_by_id
                .get(&id)
                .map(|_| None)
                .unwrap_or_else(|| ctx.owner_of(id));
            let d = Decision::Copied {
                new_id: SectionId::new(),
                from_concept: from_concept.unwrap_or_else(|| ConceptId::from_bytes([0u8; 16])),
                from_section: id,
            };
            res.reports.push(format!(
                "section {i}: duplicate anchor {id} treated as copy"
            ));
            decisions[i] = Some(d);
            continue;
        }
        seen_in_file.insert(id);
        // Rule 4: erased.
        if ctx.is_erased(id) {
            res.reports.push(format!(
                "section {i}: anchor {id} belongs to an erased scope; minted a new ID"
            ));
            decisions[i] = Some(Decision::Reminted {
                new_id: SectionId::new(),
                erased: id,
            });
            continue;
        }
        // Rule 1: same concept.
        if prior_by_id.contains_key(&id) {
            matched_prior.insert(id);
            decisions[i] = Some(Decision::Same { id });
            continue;
        }
        // Rule 2: another concept.
        if let Some(owner) = ctx.owner_of(id) {
            if ctx.owner_still_has(id) {
                res.reports.push(format!(
                    "section {i}: anchor {id} is owned by another concept that still has it; copied"
                ));
                decisions[i] = Some(Decision::Copied {
                    new_id: SectionId::new(),
                    from_concept: owner,
                    from_section: id,
                });
            } else {
                decisions[i] = Some(Decision::Moved { id, from: owner });
            }
            continue;
        }
        // Rule 5: unknown, well-formed.
        decisions[i] = Some(Decision::Adopted { id });
    }

    if options.align_unanchored {
        align_unanchored(
            parsed,
            prior,
            &mut decisions,
            &mut matched_prior,
            &mut res.aligned,
        );
    }

    // Pass 2: unanchored sections, in order.
    let mut missing: Vec<&PriorSection> = prior
        .iter()
        .filter(|p| !matched_prior.contains(&p.id))
        .collect();
    for i in 0..parsed.len() {
        if decisions[i].is_some() {
            continue;
        }
        let s = &parsed[i];
        // Repair.
        if missing.len() == 1 {
            let m = missing[0];
            let heading_match = m.level == s.level
                && normalize_heading(&m.heading) == normalize_heading(&s.heading);
            let body_match = m.body == s.body;
            if heading_match || body_match {
                res.reports
                    .push(format!("section {}: anchor_repaired to {}", i, m.id));
                decisions[i] = Some(Decision::Repaired { id: m.id });
                matched_prior.insert(m.id);
                missing.clear();
                continue;
            }
        }
        // Split.
        if i > 0 {
            if let Some(prev) = decisions[i - 1].as_ref() {
                if let Some(p_prior) = prior_by_id.get(&prev.id()) {
                    // A heading inserted into P's body: the old body is P's new body followed by this
                    // section's body, with or without the new heading line (DECISIONS.md §7.5).
                    // Blank lines are left out of the comparison: a heading is normally
                    // written with one above and one below it, which the old body never had.
                    let with_heading = without_blank_lines(&format!(
                        "{}{}{}",
                        parsed[i - 1].body,
                        s.heading_line,
                        s.body
                    ));
                    let without_heading =
                        without_blank_lines(&format!("{}{}", parsed[i - 1].body, s.body));
                    let old = without_blank_lines(&p_prior.body);
                    if !old.is_empty() && (old == with_heading || old == without_heading) {
                        decisions[i] = Some(Decision::Split {
                            new_id: SectionId::new(),
                            from: p_prior.id,
                        });
                        continue;
                    }
                }
            }
        }
        // Add.
        decisions[i] = Some(Decision::Added {
            new_id: SectionId::new(),
        });
    }

    // Rule 7: missing sections.
    let survivors: Vec<(SectionId, String)> = parsed
        .iter()
        .zip(decisions.iter())
        .filter_map(|(s, d)| d.as_ref().map(|d| (d.id(), without_blank_lines(&s.body))))
        .collect();
    for m in prior.iter().filter(|p| !matched_prior.contains(&p.id)) {
        let old = without_blank_lines(&m.body);
        let merged_into = if old.trim().is_empty() {
            None
        } else {
            survivors
                .iter()
                .find(|(id, body)| *id != m.id && body.contains(&old))
                .map(|(id, _)| *id)
        };
        res.removed.push(Removed {
            id: m.id,
            merged_into,
        });
    }

    res.decisions = decisions
        .into_iter()
        .map(|d| d.expect("every section decided"))
        .collect();
    res
}

/// Concept identity on record (§7.4). `known` maps wisp_id → current path for known concepts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConceptDecision {
    /// A known concept at its current path, or at a new path (a move).
    Known {
        id: ConceptId,
        moved_from: Option<String>,
    },
    /// A second file carrying an ID already claimed by the file at the concept's current path.
    Copy { of: ConceptId, new_id: ConceptId },
    /// No `wisp_id`, or an unknown one: a new concept.
    New { id: ConceptId },
}

pub fn match_concepts(
    files: &[(String, Option<ConceptId>)], // (concept path, wisp_id)
    known: &HashMap<ConceptId, String>,
) -> Vec<ConceptDecision> {
    let mut out = Vec::with_capacity(files.len());
    // Which IDs appear in more than one file, and which file sits at the concept's current path.
    let mut claims: HashMap<ConceptId, Vec<usize>> = HashMap::new();
    for (i, (_, id)) in files.iter().enumerate() {
        if let Some(id) = id {
            claims.entry(*id).or_default().push(i);
        }
    }
    for (i, (path, id)) in files.iter().enumerate() {
        match id {
            Some(id) if known.contains_key(id) => {
                let current = &known[id];
                let claimants = &claims[id];
                if claimants.len() > 1 {
                    // The file at the current path keeps the ID; others are copies. If none is at the
                    // current path, the first in order keeps it.
                    let keeper = claimants
                        .iter()
                        .find(|&&j| &files[j].0 == current)
                        .copied()
                        .unwrap_or(claimants[0]);
                    if keeper != i {
                        out.push(ConceptDecision::Copy {
                            of: *id,
                            new_id: ConceptId::new(),
                        });
                        continue;
                    }
                }
                let moved_from = if path != current {
                    Some(current.clone())
                } else {
                    None
                };
                out.push(ConceptDecision::Known {
                    id: *id,
                    moved_from,
                });
            }
            Some(id) => {
                // Unknown wisp_id: adopt it as a new concept's ID unless two files claim it.
                let claimants = &claims[id];
                if claimants[0] == i {
                    out.push(ConceptDecision::New { id: *id });
                } else {
                    out.push(ConceptDecision::New {
                        id: ConceptId::new(),
                    });
                }
            }
            None => out.push(ConceptDecision::New {
                id: ConceptId::new(),
            }),
        }
    }
    out
}

/// What a document looks like when its file carries no identity: its heading outline and
/// its whole text. Used to recognise a file renamed on disk (§7.4.4).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DocShape {
    /// (level, normalized heading) of every section below the preamble, in order.
    pub outline: Vec<(u8, String)>,
    /// Heading lines and bodies concatenated in order.
    pub text: String,
}

impl DocShape {
    /// Build a shape from sections given as (level, heading, heading line, body).
    pub fn of<'a>(sections: impl IntoIterator<Item = (u8, &'a str, &'a str, &'a str)>) -> Self {
        let mut shape = DocShape::default();
        for (level, heading, heading_line, body) in sections {
            if level > 0 {
                shape.outline.push((level, normalize_heading(heading)));
            }
            shape.text.push_str(heading_line);
            shape.text.push_str(body);
        }
        shape
    }

    fn same_document(&self, other: &DocShape) -> bool {
        (!self.text.trim().is_empty() && self.text == other.text)
            || (!self.outline.is_empty() && self.outline == other.outline)
    }
}

/// Rule 7.4.4, for profiles that write no identity into files: a new file is a tracked
/// document that went missing when the two have the same text or the same heading outline
/// and neither fits any other candidate. Returns, for each new file, the index into `gone`
/// it continues, if any. A file that fits two missing documents (or two files that fit one)
/// stays new: nothing is guessed.
pub fn match_renamed(fresh: &[DocShape], gone: &[DocShape]) -> Vec<Option<usize>> {
    let fits: Vec<Vec<usize>> = fresh
        .iter()
        .map(|f| {
            (0..gone.len())
                .filter(|j| f.same_document(&gone[*j]))
                .collect()
        })
        .collect();
    fits.iter()
        .map(|js| match js[..] {
            [j] if fits.iter().filter(|other| other.contains(&j)).count() == 1 => Some(j),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wisp_parse::sections::section;

    struct NoCtx;
    impl Context for NoCtx {
        fn owner_of(&self, _: SectionId) -> Option<ConceptId> {
            None
        }
        fn owner_still_has(&self, _: SectionId) -> bool {
            false
        }
        fn is_erased(&self, _: SectionId) -> bool {
            false
        }
    }

    fn prior_from(body: &str) -> (Vec<PriorSection>, Vec<SectionId>) {
        let s = section(body);
        let mut out = Vec::new();
        let mut ids = Vec::new();
        for p in s.sections {
            let id = match p.anchor {
                Some(Anchor::Valid(id)) => id,
                _ => SectionId::new(),
            };
            ids.push(id);
            out.push(PriorSection {
                id,
                level: p.level,
                heading: p.heading,
                heading_line: p.heading_line,
                body: p.body,
            });
        }
        (out, ids)
    }

    #[test]
    fn same_anchor_survives_rewrite() {
        let id = SectionId::new();
        let (prior, _) = prior_from(&format!("## A <!-- ^{id} -->\nold body\n"));
        let parsed = section(&format!(
            "## Completely New Heading <!-- ^{id} -->\nnew body entirely\n"
        ));
        let r = match_sections(&parsed.sections, &prior, &NoCtx);
        assert_eq!(r.decisions[1], Decision::Same { id });
        assert!(r.removed.is_empty());
    }

    #[test]
    fn repair_by_heading_and_by_body() {
        let id = SectionId::new();
        let (prior, _) = prior_from(&format!("## Schema <!-- ^{id} -->\ncolumns\n"));
        let parsed = section("## Schema\ncolumns changed\n");
        let r = match_sections(&parsed.sections, &prior, &NoCtx);
        assert_eq!(r.decisions[1], Decision::Repaired { id });
        let parsed2 = section("## Renamed\ncolumns\n");
        let r2 = match_sections(&parsed2.sections, &prior, &NoCtx);
        assert_eq!(r2.decisions[1], Decision::Repaired { id });
    }

    #[test]
    fn split_and_merge_detection() {
        let id = SectionId::new();
        let (prior, _) = prior_from(&format!(
            "## A <!-- ^{id} -->\nfirst part\n\n### B\nsecond part\n"
        ));
        // prior has A (with body containing "### B" heading? No: B is its own section). Build prior manually:
        let a = PriorSection {
            id,
            level: 2,
            heading: "A".into(),
            heading_line: "## A\n".into(),
            body: "first part\n\n### B\nsecond part\n".into(),
        };
        let prior = vec![prior[0].clone(), a];
        let parsed = section(&format!(
            "## A <!-- ^{id} -->\nfirst part\n\n### B\nsecond part\n"
        ));
        let r = match_sections(&parsed.sections, &prior, &NoCtx);
        assert_eq!(r.decisions[1], Decision::Same { id });
        assert!(matches!(r.decisions[2], Decision::Split { from, .. } if from == id));

        // Merge: B's body now appears inside A's body and B is gone.
        let b = SectionId::new();
        let prior2 = vec![
            prior[0].clone(),
            PriorSection {
                id,
                level: 2,
                heading: "A".into(),
                heading_line: "## A\n".into(),
                body: "first part\n".into(),
            },
            PriorSection {
                id: b,
                level: 3,
                heading: "B".into(),
                heading_line: "### B\n".into(),
                body: "second part\n".into(),
            },
        ];
        let parsed2 = section(&format!("## A <!-- ^{id} -->\nfirst part\nsecond part\n"));
        let r2 = match_sections(&parsed2.sections, &prior2, &NoCtx);
        assert_eq!(
            r2.removed,
            vec![Removed {
                id: b,
                merged_into: Some(id)
            }]
        );
    }

    #[test]
    fn duplicates_erased_and_unknown() {
        struct Ctx(SectionId);
        impl Context for Ctx {
            fn owner_of(&self, _: SectionId) -> Option<ConceptId> {
                None
            }
            fn owner_still_has(&self, _: SectionId) -> bool {
                false
            }
            fn is_erased(&self, s: SectionId) -> bool {
                s == self.0
            }
        }
        let id = SectionId::new();
        let erased = SectionId::new();
        let unknown = SectionId::new();
        let (prior, _) = prior_from(&format!("## A <!-- ^{id} -->\nx\n"));
        let parsed = section(&format!(
            "## A <!-- ^{id} -->\nx\n## A2 <!-- ^{id} -->\nx\n## E <!-- ^{erased} -->\ny\n## U <!-- ^{unknown} -->\nz\n"
        ));
        let r = match_sections(&parsed.sections, &prior, &Ctx(erased));
        assert_eq!(r.decisions[1], Decision::Same { id });
        assert!(
            matches!(r.decisions[2], Decision::Copied { from_section, .. } if from_section == id)
        );
        assert!(matches!(r.decisions[3], Decision::Reminted { erased: e, .. } if e == erased));
        assert_eq!(r.decisions[4], Decision::Adopted { id: unknown });
    }

    #[test]
    fn concept_identity() {
        let known_id = ConceptId::new();
        let mut known = HashMap::new();
        known.insert(known_id, "a/b".to_string());
        let files = vec![
            ("a/b".to_string(), Some(known_id)),
            ("a/c".to_string(), Some(known_id)),
            ("new".to_string(), None),
            ("moved".to_string(), Some(known_id)),
        ];
        let d = match_concepts(&files, &known);
        assert_eq!(
            d[0],
            ConceptDecision::Known {
                id: known_id,
                moved_from: None
            }
        );
        assert!(matches!(d[1], ConceptDecision::Copy { of, .. } if of == known_id));
        assert!(matches!(d[2], ConceptDecision::New { .. }));
        assert!(matches!(d[3], ConceptDecision::Copy { .. }));
        let files2 = vec![("moved".to_string(), Some(known_id))];
        let d2 = match_concepts(&files2, &known);
        assert_eq!(
            d2[0],
            ConceptDecision::Known {
                id: known_id,
                moved_from: Some("a/b".into())
            }
        );
    }

    fn aligned(parsed_md: &str, prior_md: &str) -> (MatchResult, Vec<SectionId>) {
        let (prior, ids) = prior_from(prior_md);
        let parsed = section(parsed_md);
        let r = match_sections_with(
            &parsed.sections,
            &prior,
            &NoCtx,
            MatchOptions {
                align_unanchored: true,
            },
        );
        (r, ids)
    }

    #[test]
    fn unanchored_file_keeps_every_identity_when_only_bodies_change() {
        let before = "intro\n## A\none\n## B\ntwo\n## C\nthree\n";
        let after = "intro\n## A\none edited\n## B\ntwo\n## C\nthree edited\n";
        let (r, ids) = aligned(after, before);
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(r.decisions[i].id(), *id, "section {i}");
        }
        assert!(r.removed.is_empty());
        // Without the option the same edit loses every heading's identity.
        let (prior, _) = prior_from(before);
        let plain = match_sections(&section(after).sections, &prior, &NoCtx);
        assert!(matches!(plain.decisions[1], Decision::Added { .. }));
    }

    #[test]
    fn unanchored_alignment_handles_insert_delete_move_and_rename() {
        let before = "## A\na body\n## B\nb body\n## C\nc body\n## D\nd body\n";
        // B deleted, New inserted, D moved to the top, C renamed with the same body.
        let after = "## D\nd body\n## A\na body\n## New\nfresh\n## Sea\nc body\n";
        let (r, ids) = aligned(after, before);
        let (a, b, c, d) = (ids[1], ids[2], ids[3], ids[4]);
        assert_eq!(r.decisions[1], Decision::Aligned { id: d });
        assert_eq!(r.decisions[2], Decision::Aligned { id: a });
        assert!(matches!(r.decisions[3], Decision::Added { .. }));
        assert_eq!(r.decisions[4], Decision::Aligned { id: c });
        assert_eq!(r.removed.len(), 1);
        assert_eq!(r.removed[0].id, b);
    }

    #[test]
    fn repeated_headings_align_in_document_order() {
        let before = "## Notes\nfirst\n## Notes\nsecond\n## Notes\nthird\n";
        let after = "## Notes\nfirst\n## Notes\nsecond, edited\n## Notes\nthird\n";
        let (r, ids) = aligned(after, before);
        assert_eq!(r.decisions[1].id(), ids[1]);
        assert_eq!(r.decisions[2].id(), ids[2]);
        assert_eq!(r.decisions[3].id(), ids[3]);
    }

    #[test]
    fn rename_with_edit_keeps_identity_only_when_the_body_still_overlaps() {
        let before = "## A\na\n## Risks\nfirst line\nsecond line\n## Z\nz\n";
        // Renamed and extended: same slot, most of the words survive.
        let kept = "## A\na\n## Hazards\nfirst line\nsecond line, reworded\nthird\n## Z\nz\n";
        let (r, ids) = aligned(kept, before);
        assert_eq!(r.decisions[2], Decision::Aligned { id: ids[2] });
        // A one-line body with a word added.
        let (r, ids) = aligned(
            "## Intro\nHello there.\n## Z\nz\n",
            "## Start\nHello.\n## Z\nz\n",
        );
        assert_eq!(r.decisions[1], Decision::Aligned { id: ids[1] });
        // Replaced outright: a new section, and the old one is removed.
        let replaced = "## A\na\n## Timeline\nnothing in common\n## Z\nz\n";
        let (r, ids) = aligned(replaced, before);
        assert!(matches!(r.decisions[2], Decision::Added { .. }));
        assert_eq!(r.removed.len(), 1);
        assert_eq!(r.removed[0].id, ids[2]);
    }

    #[test]
    fn a_renamed_file_is_recognised_by_text_or_outline_and_never_guessed() {
        let shape = |text: &str| {
            let parsed = section(text);
            DocShape::of(parsed.sections.iter().map(|s| {
                (
                    s.level,
                    s.heading.as_str(),
                    s.heading_line.as_str(),
                    s.body.as_str(),
                )
            }))
        };
        let paper = shape("# Paper\nintro\n## Method\nm\n## Results\nr\n");
        let notes = shape("# Notes\nn\n");
        // Same text.
        assert_eq!(
            match_renamed(
                std::slice::from_ref(&paper),
                &[notes.clone(), paper.clone()]
            ),
            [Some(1)]
        );
        // Renamed and edited in one go: the outline still identifies it.
        let edited = shape("# Paper\nintro, reworded\n## Method\nm2\n## Results\nr\n");
        assert_eq!(
            match_renamed(
                std::slice::from_ref(&edited),
                &[paper.clone(), notes.clone()]
            ),
            [Some(0)]
        );
        // Two candidates for one file, or two files for one candidate: all stay new.
        assert_eq!(
            match_renamed(
                std::slice::from_ref(&edited),
                &[paper.clone(), paper.clone()]
            ),
            [None]
        );
        assert_eq!(
            match_renamed(&[paper.clone(), edited], std::slice::from_ref(&paper)),
            [None, None]
        );
        // Nothing in common, and a file with no headings and different text.
        assert_eq!(
            match_renamed(std::slice::from_ref(&notes), std::slice::from_ref(&paper)),
            [None]
        );
        assert_eq!(
            match_renamed(&[shape("plain text\n")], &[shape("other text\n")]),
            [None]
        );
        assert_eq!(match_renamed(&[shape("")], &[shape("")]), [None]);
    }

    #[test]
    fn split_and_merge_are_found_through_conventional_blank_lines() {
        let whole = "## Big\n\npart one\n\npart two\n\n## End\n\ne\n";
        let cut = "## Big\n\npart one\n\n## Second half\n\npart two\n\n## End\n\ne\n";
        let (r, ids) = aligned(cut, whole);
        assert_eq!(r.decisions[1].id(), ids[1]);
        assert!(
            matches!(r.decisions[2], Decision::Split { from, .. } if from == ids[1]),
            "{:?}",
            r.decisions[2]
        );
        let (r, ids) = aligned(whole, cut);
        assert_eq!(r.removed.len(), 1);
        assert_eq!(r.removed[0].id, ids[2]);
        assert_eq!(r.removed[0].merged_into, Some(ids[1]));
    }

    #[test]
    fn aligned_sections_need_no_anchor_write() {
        assert!(!Decision::Aligned {
            id: SectionId::new()
        }
        .needs_anchor_write());
    }
}
