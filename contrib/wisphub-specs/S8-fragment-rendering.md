# S8. Fragment rendering

## Problem

`wisp export --html` renders a whole site. A hub needs one section or one concept at a time, with the same markup.

## Design

Public API in `wisp-html`:

```rust
pub fn render_section(input: &SectionInput, opts: &RenderOptions) -> SectionHtml;
pub fn render_concept(input: &ConceptInput, opts: &RenderOptions) -> ConceptHtml;
pub fn render_diff(old: &SectionInput, new: &SectionInput, opts: &RenderOptions) -> DiffHtml;
```

- `SectionHtml { html, toc_entry, link_targets, token_estimate }`. Output is sanitized by the existing sanitizer; no `<script>`, no inline event handlers, links limited to `http`, `https`, `mailto`, and in-bundle targets expressed as `wisp:concept/<id>#<section>` for the caller to resolve.
- `export --html` is rebuilt on these functions, so the offline site and a hub agree byte for byte on section bodies.
- Engine entry point `wisp_engine::html_export::section_inputs(repo, ref, concept)` builds inputs from the hot tier.

## Files

- `crates/wisp-html/src/*`, `crates/wisp-engine/src/html_export.rs`, `docs/EXPORT-HTML.md`.

## Tests

- Golden: section HTML from `render_section` equals the matching fragment of `export --html` for the `spy-options` corpus bundle.
- Sanitizer: `javascript:` links and raw HTML blocks are neutralized in fragments.

## Acceptance

- A caller can render one section from the hot tier without writing files.
