# Changelog

User-visible changes to the wisp Community Release. Spec deviations and their reasons are in [DECISIONS.md](DECISIONS.md).

## Unreleased

### Added

- **Plain markdown.** `wisp init --markdown [--only <glob>]...` creates a bundle with the `markdown` profile: any `.md` files, tracked section by section, with no required frontmatter and nothing written into them (no `wisp_id`, no anchors, no generated `index.md` or `log.md`). Section identity is kept by aligning each file against its last recorded version; a file renamed on disk is recognised by its text or heading outline. `--only` (stored as `[track] only` in the manifest, adopted by clones) limits the bundle to matching files, so it can live inside a source tree. See [docs/MARKDOWN.md](docs/MARKDOWN.md).
- `wisp watch [<path>[#<section>]]...` (alias `wisp subscribe`): changes to the bundle, to documents, or to single sections. `--since <cursor>` returns at once, `--wait <seconds>` blocks until the first matching change, `--follow` streams JSON lines. See [docs/WATCH.md](docs/WATCH.md).
- A section target may name the section by heading (`DESIGN.md#Risks`) in `cat`, `update`, `remove-section`, `why`, `tokens`, `watch`, in `wisp apply` ops (`"path": "DESIGN.md#Risks"`), and in `add-section --after`. The heading must occur once in the document; a repeated heading is exit 2 with `details.code = "ambiguous_section"` and the candidate ids. `wisp erase` takes ids only.
- `wisp feed` events carry `actor` and `at`.
- In a plain-markdown bundle, `wisp create <path>` needs no `--type`, writes no frontmatter, and cuts `--content` into sections at its headings so each is addressable at once.
- Library: `wisp_profile::Markdown` and the `Profile` switches `requires_frontmatter`, `writes_identity`, `generates_views`; `wisp_match::match_sections_with`, `MatchOptions`, `Decision::Aligned`, `Alignment`, `DocShape`, `match_renamed`; `wisp_engine::watch`; `wisp_engine::headless::name_sections`.

- `wisp clone <url> [dir] [--ref R] [--origin NAME] [--keys DIR]`: create a replica of a bundle from a path, `file://`, or an `http(s)://` remote, pull the ref, check it out, and record the source as a remote. See [docs/HUB.md](docs/HUB.md).
- `wisp/v2` replay over HTTP: `GET /wisp/v2/info`, `GET /wisp/v2/pack.zst`, `POST /wisp/v2/push`. The receiver stages the pack and replays changesets; refs move by fast-forward only. A diverged push is refused with exit 3 (`non_fast_forward`); a diverged pull fetches, records the remote head in `<remote>/<ref>`, and exits 3 (`diverged`). Thin packs leave out payloads the receiver holds.
- `wisp login <host>` (device sign-in or `--token-stdin`) and `wisp logout <host>`: host-scoped bearer tokens in `credentials.toml` under `WISP_CONFIG_DIR`. `WISP_CREDENTIAL_HELPER` names a helper command.
- `wisp serve --http <addr> --require-signatures`: refuse pushes that carry unsigned or badly signed changesets (exit 4).
- `wisp push` and `wisp pull` default the remote to `origin`.
- Library: `wisp_sync::v2` (`build_pack`, `apply_pack`, `PreReceive`, `RequireSignatures`), `wisp_sync::HttpServer`, `wisp_sync::clone_remote`, `wisp_sync::credentials`.

- `wisp export --html <new-dir> [--ref <name>] [--no-content] [--since <changeset>] [--ids-only] [--sign] [--json]` and `wisp export --verify <dir>`: static offline HTML export with activity/actors/merges/removals indexes, paginated section history (100/page), line and word diffs, provenance SVG, optional Ed25519 receipt signing, and manifest verification. See [docs/EXPORT-HTML.md](docs/EXPORT-HTML.md).
- `wisp impact <path|concept-id>[#section] [--depth N] [--ref R]`: read-only, historical-mode forward tracing from a source to the recorded work that depends on it, with the evidence chain for each result. Works for retracted sources by path and for erased or removed sources by concept id.
- `--input <path>#<section>@<changeset>` pins the snapshot an input was read at (`head` from `wisp cat --json`). Pins are validated.
- `--inputs-complete` (and `inputs_complete` in `wisp apply` batches) declares that a change's inputs are its complete dependency set; otherwise a new section version inherits the dependencies of the version it replaced.
- `wisp apply` ops accept their own `inputs`, overriding the batch-level inputs for that op. Batch format: [docs/APPLY.md](docs/APPLY.md).
- `wisp erase` (preview and result) reports recorded dependents on every ref, grouped by ref (`dependents_by_ref`); `flagged` is their union.
- `wisp retract` lists recorded direct dependents of the retracted concept on the ref (`flagged`, the same shape as `wisp erase`), read-only.
- Writes by non-human actors that add or change section content without declaring inputs return a `no_declared_inputs` warning (never a refusal).

### Changed

- Split and merge detection on `wisp record` ignores blank lines, so cutting a section in two with a heading that has a blank line above and below it is recorded as a split (and the reverse as a merge) in every profile.
- A target with a section part that is not an id (`notes.md#Intro`) used to fail with exit 2 `bad section id`; it now resolves as a heading, and is exit 6 when no section has that heading. `wisp erase` keeps the exit 2.

- `wisp push` and `wisp pull` to an `http(s)://` remote use `wisp/v2` when the remote answers `GET /wisp/v2/info`, and the v1 whole-pack route otherwise. A fast-forward over `wisp/v2` refreshes managed checkouts of the ref.
- A stored or helper-supplied token is sent only to its own host, and not over cleartext `http://` to a non-loopback host unless `WISP_ALLOW_INSECURE_HTTP=1`.

- **`wisp why` is scoped to the selected ref** (default: the ref checked out in the working tree; `--ref` to override). It used to list every change to the section in the ledger, including changes on unrelated branches. Its JSON now includes `ref`.
- `--input` with a malformed section id is a usage error (exit 2) instead of silently recording a whole-concept input.
- `at` in `wisp apply` inputs is validated: the changeset must exist and the section must exist at it.

### Fixed

- With `[runtime] enabled = true`, the CLI refused every actor that was not `human:*` before it reached the socket (`runtime_direct_open_forbidden`), so agents could not run `cat`, `pack`, `search`, `why`, `impact`, `tokens`, `feed`, `apply`, or the write verbs through the runtime. Socket commands run for any actor. `source add` and `source rm` opened the store even under the runtime; they go over the socket too (`source add` then needs `--id`). Only commands that open the store in the calling process stay reserved for `human:*`, and their refusal message says so. See [docs/RUNTIME.md](docs/RUNTIME.md).
- `wisp record` failed with exit 8 (`section payload: missing field level`) when the working tree was last written at a section version made by `append_section` or `prepend_section` and the ledger had moved on since. The base for the three-way comparison is rebuilt from the section's last whole-body version plus the fragments after it.

### Compatibility

- Ledgers gain a nullable `changes.inputs_complete` column, added automatically on open.
- The first use of `--inputs-complete` raises `manifest.toml` `repo.format` to `2` (repositories that never use it stay at `1`). From this release on, wisp refuses a format newer than it knows with "this repository uses a newer format; upgrade wisp". wisp 0.1.0 does not check the format: on a format-2 repository its `fsck` reports digest mismatches for changesets that use `--inputs-complete`, so upgrade every reader before using the flag.
