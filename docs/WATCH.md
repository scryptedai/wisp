# Watching changes (`wisp watch`, `wisp subscribe`)

`wisp watch` reports changes to a whole bundle, to named documents, or to single sections. Agents use it to work on one long document together: each agent watches the sections it depends on and reads them again when they change. Nothing is leased or locked; a watch only reads. `wisp subscribe` is the same command.

It works in every profile. Plain markdown documents are described in [MARKDOWN.md](./MARKDOWN.md).

## Targets

```sh
wisp watch                                  # everything on the ref
wisp watch DESIGN.md                        # one document
wisp watch "DESIGN.md#Risks"                # one section, by heading
wisp watch "DESIGN.md#01JV...9K" notes.md   # by section id; several targets
```

A section is named by id or by heading. A heading must occur once in the document; otherwise the command fails with exit 2, `error.details.code = "ambiguous_section"`, and the candidate ids in `error.details.sections`. A target that does not exist is exit 6.

Targets are resolved to ids when the command starts. A watch therefore keeps following a document that is moved and a section that is retitled.

## Three ways to read

| Form | Behaviour |
|------|-----------|
| `wisp watch <targets> --since <cursor>` | Return the matching changes after `<cursor>` at once |
| `wisp watch <targets> --wait <seconds>` | Block until the first matching change, or until the time is up |
| `wisp watch <targets> --follow` | Stream one JSON object per line until interrupted |

`--since` takes a feed position (`0` is the beginning) or `now` (the default). Without `--follow`, the result is one envelope:

```json
{
  "ok": true,
  "command": "watch",
  "data": {
    "cursor": 42,
    "timed_out": false,
    "targets": [{ "watch": "DESIGN.md#Risks", "path": "DESIGN", "concept": "01...", "section": "01..." }],
    "events": [
      {
        "seq": 42, "event": "upsert", "op": "update_section",
        "path": "DESIGN", "heading": "Risks",
        "concept": "01...", "section": "01...",
        "version": "01...", "change": "01...", "changeset": "01...",
        "actor": "agent-b/1", "at": "2026-11-29T22:34:18Z",
        "watch": "DESIGN.md#Risks"
      }
    ]
  }
}
```

Pass `data.cursor` as the next `--since`. A wait that ends with no change exits 0 with `events: []` and `timed_out: true`. `--wait 0` asks once and returns.

### The loop an agent runs

```sh
cursor=now
while :; do
  out=$(wisp subscribe "DESIGN.md#Interfaces" --since "$cursor" --wait 60 --json)
  cursor=$(printf '%s' "$out" | jq -r .data.cursor)
  printf '%s' "$out" | jq -e '.data.events | length > 0' >/dev/null || continue
  wisp cat "DESIGN.md#Interfaces" --json    # read what changed; data.version is the new base
  # ...decide, then write against that version...
done
```

## Events

Events never carry content. Read the section with `wisp cat` when one arrives.

| Field | Meaning |
|-------|---------|
| `seq` | Feed position of the changeset; every change in one commit shares it |
| `event` | `upsert`, `remove`, `restore`, or `erase` |
| `op` | The operation: `update_section`, `append_section`, `add_section`, `remove_section`, `move`, `set_key`, ... |
| `path`, `heading` | The document and section as they read now (`heading` is absent for document-level changes and removed sections) |
| `concept`, `section` | Ids; stable across renames |
| `version` | The section's new version: the `--base` for the next `wisp update` |
| `actor`, `at` | Who committed and when (UTC) |
| `watch` | The target, as written, that this event matched |

What a target matches:

- **A section:** changes to that section; its erasure; and the removal, restoration, or erasure of its document.
- **A document:** every change to it, including frontmatter, sections added and removed, and moves.
- **No target:** every change on the ref.

A watcher sees its own writes too; compare `actor` to skip them.

## Delivery

- `watch` reads the same feed as `wisp feed`, by polling the ledger a few times a second. Nothing is pushed and no process needs to be running for a watch to work.
- Every committed change is delivered once per cursor, in commit order. A watcher that was not running misses nothing: start again from the last cursor.
- With `[runtime] enabled = true` the command asks the runtime socket and never opens the ledger, for any actor ([RUNTIME.md](./RUNTIME.md)).
- A watch is local to one replica. Changes made elsewhere appear after `wisp pull`.
