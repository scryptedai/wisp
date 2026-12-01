# S12. Markdown profile follow-ups

Four small items left out of the `markdown` profile patch. Each can be its own pull request.

## 1. `wisp append <path>#<section>` and `wisp prepend`

`append_section` and `prepend_section` exist only as `wisp apply` ops. Shared running sections (decision logs, open questions) are the commonest thing several agents write to in one document, and a one-line verb removes the JSON. Flags as for `update` minus `--base`. Tests: two processes append to one section concurrently; both lines present, commit order kept.

## 2. Adopt a markdown bundle into OKF

`wisp migrate --to 0.2` from `markdown` is refused. Build it as an explicit adoption: `wisp migrate --to 0.2 --type <Type> [--type-map <glob>=<Type>]...`. One changeset sets `type` (and `title` from the first heading when absent) on every concept, switches `repo.profile`, and the next checkout renders `wisp_id`, anchors, `index.md`, and `log.md`. Section and concept ids are unchanged, so history and watches carry over. Refuse when a tracked file is named `index.md` or `log.md` (they become reserved); say which. The reverse direction (`--to markdown`) strips managed keys and anchors on the next checkout and needs no type.

## 3. Report lost identity

`wisp record --json` lists inferred pairings in `explanations` (`how`: `moved`, `retitled`, `retitled_and_edited`). It says nothing when a pairing was *not* made. Add one entry per section recorded as removed while a new section appeared at the same level in the same slot (`"rule": "7.5.8 not aligned"`, with both headings and the share of words kept), so an author can see that a retitle-and-rewrite started a new history and split the commit. `wisp diff --json` gets both kinds in `explain`.

## 4. Sections that are not headings

Long documents are not always cut where an agent wants to work: a 400-line section is one unit. Options to evaluate, in order of cost: (a) a manifest setting `[sections] max_level = N` so deeper headings do not start sections (coarser units, fewer ids); (b) `[sections] also = ["hr"]` so a thematic break starts an unnamed section; (c) paragraph-level units inside a section, addressed by ordinal, with section-level identity unchanged. Write the decision into `DECISIONS.md` before code: (c) changes the unit of conflict and needs its own matcher rules.

## Files

- `crates/wisp-cli/src/{cli,run}.rs`, `crates/wisp-engine/src/{headless,query,record}.rs` (`query::migrate`), `crates/wisp-match/src/lib.rs`, `docs/MARKDOWN.md`, `docs/APPLY.md`, `contrib/man/wisp.1`.
