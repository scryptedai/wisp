# Plain markdown (`markdown` profile)

wisp tracks any markdown file section by section, with or without the OKF layout. A bundle created with `wisp init --markdown` holds ordinary `.md` files: no required frontmatter, no `wisp_id`, no anchor comments, no generated `index.md` or `log.md`. wisp writes nothing into a file that you or an agent did not put there.

Use it for one long design document, a spec, a paper, a folder of notes, or the `.md` files inside a source tree. Use the OKF profiles ([OKF-PROFILE.md](./OKF-PROFILE.md)) when you want typed concepts, validated frontmatter, and generated views.

## Start

```sh
cd my-project
wisp init --markdown                    # every .md file under this directory
wisp init --markdown --only DESIGN.md   # or just the files you name (globs, repeatable)
wisp record -m "first"
```

`wisp init` adds `.wisp/` and `.wispignore` and touches nothing else. `--only` writes `[track] only = [...]` to `.wisp/manifest.toml`; files that match no pattern are neither recorded nor reported as new, so a bundle can live inside a source tree. A clone adopts the same patterns.

After `wisp record`, each file is a document and each heading starts a section. The text before the first heading is the preamble section. ATX (`## Goals`) and setext headings both count; `#` inside a fenced code block does not.

## What differs from an OKF bundle

| | OKF profiles | `markdown` |
|---|---|---|
| Frontmatter | Required; keys validated | Optional; tracked entry by entry when present; never added |
| Document identity | `wisp_id` in frontmatter | Path, kept in the ledger (below) |
| Section identity | `<!-- ^section-id -->` anchors | Alignment against the last recorded version (below) |
| `index.md`, `log.md` | Generated, reserved | Ordinary documents if you write them |
| `wisp validate` | Profile findings | No findings |
| `wisp verify`, `wisp lifecycle`, sources | Written to frontmatter | Recorded in the ledger only (`wisp cat --json`, `wisp why`) |

Everything else is the same: `log`, `show`, `diff`, `why`, `impact`, `search`, `pack`, `branch`, `merge`, `erase`, `clone`, `push`, `pull`, `export`, the headless write verbs, and `wisp apply`. `wisp migrate` between `markdown` and an OKF version is not available.

## Several writers, one document

Nobody checks a document out, takes a lease, or locks a section. Each writer reads a section's version, writes against it, and is told when someone else got there first.

```sh
wisp cat "DESIGN.md#Risks" --json          # data.version is the base for a write
wisp update "DESIGN.md#Risks" --base <version> --content-file risks.md -m "tighten risks"
```

- Two writers on **different sections** of the same file both succeed, in either order.
- Two writers on the **same section**: the second gets **exit 3** with `error.details.conflicts[0].theirs` (`actor`, `version`). It reads the section again, redoes its edit on top, and retries with the new version. `wisp apply --resolve` does the refresh for batches.
- Lines that only accumulate (logs, running notes) use `append_section` in a `wisp apply` batch: no base version, no conflict, commit order is line order.

A new document is `wisp create notes/plan.md --content-file plan.md` (or a `create_concept` op). No `--type` is needed, no frontmatter is written, and the content is cut into sections at its headings in the same commit.

A section is named by id or by heading: `DESIGN.md#Risks`, or `"path": "DESIGN.md#Risks"` in a batch op, or `--after Risks` on `wisp add-section`. Headings compare without regard to case or runs of spaces. A heading that occurs more than once in the document is a usage error (exit 2, `error.details.code = "ambiguous_section"`, with the candidate ids in `error.details.sections`); name that section by id. `wisp erase` takes ids only.

To learn about other writers' changes as they land, see [WATCH.md](./WATCH.md). Batch format: [APPLY.md](./APPLY.md). Conflict handling for fleets: [AGENT-WRITERS.md](./AGENT-WRITERS.md).

### People and agents together

Headless writes land in the ledger first; the file on disk follows within the materialize tick (`wisp materialize --wait` is the barrier). A person who edits the file in an editor runs `wisp record`: wisp compares the file with the version it last wrote, turns the differences into section changes, and merges them with whatever agents committed in the meantime. Different sections merge cleanly; the same section is a conflict to resolve ([MERGE.md](./MERGE.md), [WORKTREE.md](./WORKTREE.md)).

## Identity without anchors

History, `why`, and watches follow a section through edits, renames, and moves. With no anchors in the file, `wisp record` works out which section is which by aligning the file against the last recorded version. The steps are fixed, run in this order, and never guess:

1. **Same heading, same order.** Sections whose level and heading are unchanged pair up in document order (a longest common subsequence), so repeated headings such as several `## Notes` pair first-to-first.
2. **Moved.** A level-and-heading pair that is unique among what is left on both sides pairs up wherever it now sits.
3. **Retitled.** A body that is unique among what is left on both sides pairs up under its new heading.
4. **Retitled and edited.** One unmatched section on each side, in the same position between two paired neighbours, at the same level, sharing at least half the words of the longer body.

Anything still unmatched is an added section (new id) or a removed one. `wisp record --json` lists every pairing made by steps 2 to 4 in `data.explanations`: `rule` is `7.5.8 unanchored section aligned`, `how` is `moved`, `retitled`, or `retitled_and_edited`, and `was` is the heading the section had.

What this means in practice:

- Editing a section, in any amount, keeps its identity as long as its heading stays.
- Retitling a section keeps its identity if you leave the body alone, or change less than half of it, in the same commit.
- Retitling and rewriting a section in one commit, with other unmatched sections next to it, records a removal and an addition. Record the retitle and the rewrite separately if the history matters.
- Splitting one section into two, or merging two into one, is detected as in OKF bundles.

A **file renamed or moved on disk** is recognised as the same document when its text or its heading outline matches exactly one file that went missing in the same `wisp record` (rule 7.4.4 in `explanations`). When two candidates fit, wisp records a removal and a new document. `wisp mv <from> <to>` is always exact and also rewrites links.

## Blank lines

A section's body runs up to the next heading, including the blank lines before it. Adding a section after one that ended without a blank line therefore also changes that section by one line break, which shows as an `update_section` on it.

## Checks

```sh
wisp status        # changed / new / missing files; nothing written
wisp fsck          # ledger integrity
git diff           # if the directory is also a git repository: wisp adds no bytes to your files
```
