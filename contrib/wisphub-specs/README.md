# Follow-up specs for wisp

The patches in `../patches` are implemented and tested. The specs here are **not implemented**. Each is sized for one pull request in the wisp repository and follows its TDD contract (`AGENTS.md`): fixtures and tests first, a `DECISIONS.md` entry for any spec deviation, man/help/docs updated together.

| # | Spec | Needed by Wisphub for | Size |
|---|------|-----------------------|------|
| S1 | [Large-pack upload sessions](S1-upload-sessions.md) | Pushes over 32 MiB through Cloud Run | S |
| S2 | [Actor binding and `wisp keys`](S2-actor-binding-and-keys.md) | Verified badges, required signatures for agents | M |
| S3 | [Per-changeset negotiation](S3-changeset-negotiation.md) | Bundles whose ledger snapshot is large | M |
| S4 | [Runtime over WebSocket](S4-runtime-websocket.md) | Agents that write without a clone | M |
| S5 | [Remote routing in the CLI](S5-remote-routing.md) | `wisp --remote hub cat …` | S |
| S6 | [Erase acknowledgements](S6-erase-acks.md) | Erasure receipts that list clones | M |
| S7 | [Embedding hardening](S7-embedding-hardening.md) | Many untrusted bundles in one process | M |
| S8 | [Fragment rendering](S8-fragment-rendering.md) | Hosted pages that match `export --html` | S |
| S9 | [Path-scoped policies (OWNERS)](S9-owners-policies.md) | Per-path write rules, local and hosted | M |
| S10 | [OS keychain helper](S10-keychain-helper.md) | Tokens out of plaintext files | S |
| S11 | [Watch without polling](S11-watch-push-delivery.md) | Section subscriptions for many agents; the hub's filtered event stream | S |
| S12 | [Markdown profile follow-ups](S12-markdown-followups.md) | `wisp append`, adopting a markdown bundle into OKF, non-heading formats | M |

Order that unblocks Wisphub fastest: S1, S2, S8, S5, S4, S6, S9, S7, S3, S10.
