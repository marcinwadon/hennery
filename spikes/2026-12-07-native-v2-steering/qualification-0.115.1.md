# Claude ACP 0.115.1 native steering candidate

Status: source audit and fake-wire regression candidate. Live acceptance pending;
this document does not qualify deployment.

The published npm archives for 0.115.0 and 0.115.1 were compared. In `dist/v2`,
only `session.js` and declaration files changed. The runtime changes pass the
new `adapter` author argument for compaction and adapter-authored continuation
prompts. Client prompt submission, cancellation and pending-prompt sequencing
are unchanged there. `prompt-to-claude.js` defaults to client authorship and
retains human origin for client messages. Shared result handling also changes
successful auto-mode denial classification; shared transcript replay and command
handling changed. Source similarity is not live behavioral proof.

`dist/v2/agent.js` initialize reports the package name/version and protocol 2;
its metadata contains AIR and sessionRead, without steering advertisement.
The 0.115.1 `dist/v2/session.js` SHA-256 is
`ccce80a9c858185021bd69f5806917a0f32a0f78248b2e4ffca5f868e907c0df`.
No live initialize response or model call was captured by this audit.

The candidate recognizes exactly 0.115.0 and 0.115.1. Advertised steering keeps
precedence. Unknown versions fail closed. A manifest-linked regression requires
future managed Claude pin changes to revisit this strategy. No pin, SDK,
permission, configuration, lease or transport fallback is changed.

## Required external acceptance and recovery

The operator or separately configured Hennery automation must run real-agent
acceptance under `docs/runtime-acceptance.md`. The checked-in `streaming.py`
probe is a starting point for streaming/idle observations, not a complete
qualification: it needs local disposable authentication and does not verify
mode, cancellation or permission deferral. Do not copy production credentials
or run this probe from a coding session.

Record exact adapter/SDK/host source and initialization, then qualify streaming
steering, idle delivery, pending permission deferral, cancellation and close
using scratch projects. Preserve selected bypassPermissions for the managed
canary; permission-deferral qualification uses its own explicit manual fixture.
Verify protocol 2 with no fallback and the runtime-confirmed selected mode,
not merely requested configuration. Keep raw wire evidence private.

After required review and CI, use the sanctioned deployment path for only the
intended host. Coordinate with any existing rollout owner; do not restart a
host serving sessions or publish an unrelated release. A new package alone is
not evidence of an activated host source.

The controller owns recovery. Before releasing its single-worker lease, it
must independently read the canonical create operation's terminal failure and
confirm no live worker/unfinished create. An ambiguous timeout is not terminal.
Persist the failed operation and replacement reservation atomically in its
ledger; reserve at most one replacement and use one stable idempotency key
for retries of that create. Read its durable receipt after uncertain delivery.
Only after the isolated strict-v2 canary passes may the controller requeue that
one replacement. This patch does not change or operate the controller ledger.
