# Project-scoped Work access for external clients

The operator should be able to give an external client authority over a specific
native Work project. The client can then import, edit and run authorised tickets
and follow their attempts from the same API. A project may use a local folder
with no Git remote.

## Current behaviour

| Workflow | Current contract and friction |
|---|---|
| Client discovery | `/mcp/external/hennery` authenticates an external principal. Its session, host and workspace grants cover the tools listed by that endpoint. It has no native Work tools. The session endpoint at `/mcp/builtin/work` authenticates a session principal with its own grants. [External MCP](../../crates/hennery-sessions/src/external_mcp.rs) · [Native dispatcher](../../crates/hennery-sessions/src/builtin.rs) |
| Import from a session | `work_import` checks the same hat and the exact host, agent, canonical folder and runner revision. A different project binding returns `not_found`. A correctly bound session with an open external-client turn still gets `operator_required` because the stored turn origin is `external_client`. The open operator turn supplies both authority and the original request on the imported tickets. [Project scope](../../crates/hennery-sessions/src/work_runner/project_tools.rs) · [Turn authority](../../crates/hennery-sessions/src/work_runner/tools.rs) · [Turn origin test](../../crates/hennery-sessions/src/external_continuation.rs) |
| Order and execute one ticket | The operator UI can edit a ticket and explicitly request one attempt. A standalone bound session can request an attempt during an operator turn. An external session-control grant cannot create a durable Work ticket edit or run authorisation. [Work operator guide](../native-work.md) · [Ticket API](../../crates/hennery-sessions/src/tickets/api.rs) |
| Runner settings | `work_config_propose` checks the request and proposed revision in the originating operator turn. The browser applies the change after operator step-up and transaction-time revalidation. `work_config_status` reads back `pending`, `accepted` or `dismissed` by proposal ID from the same live session and grant. This covers polling from the conversation. Approval in a separate operator context and an external client's readback still need a scoped handoff. [Proposal handling](../../crates/hennery-sessions/src/work_runner/config.rs) · [Operator review](../../web/src/components/WorkConfigProposals.tsx) |
| Read a project | `work_list_tickets` returns ticket versions, status, dependency IDs, counts and import keys. An exact `external_key` lookup returns the matching imported ticket's criteria and evidence. `work_list_attempts` returns phase, generation, session ID, next check when available and launch evidence. Both reads require the current runner revision even for readback after a settings-only change. The per-ticket operator view supplies runtime reasons such as offline host, concurrency and preceding attempt stopping. [Read models](../../crates/hennery-sessions/src/work_runner/project_tools.rs) · [Execution details](../../crates/hennery-sessions/src/work_runner/api.rs) |
| Find an imported ticket | Native MCP can look up the exact import key. The UI filters on ticket ID, title and text. A key such as `FEATURE-001` is searchable in the browser only when it also appears in one of those fields. [Mobile search](../../web/src/screens/work/WorkList.tsx) |
| Manifest size | Native import has a 128-ticket / 512 KiB tool-input limit. The current external MCP limits its entire request body to 64 KiB. An external manifest workflow needs an explicit size contract and an atomic staged commit for manifests above the inline limit. [Import limits](../../crates/hennery-sessions/src/work_runner/project_tools.rs) · [Transport limit](../../crates/hennery-sessions/src/external_mcp.rs) |

## Delivery order

### P1.1 Grant and discover a project

Extend the existing external-client consent with explicit native Work
capabilities for a stable project identity. Bind each grant to the authenticated
external principal, owner, hat and project. A consent screen shows exactly
which project and capabilities it grants. Offer independent capabilities for
read, paused intake, ticket edits, requesting a manual start, and requesting a
stop. Existing grants start with all Work capabilities off. Reuse the external
grant's revocation, expiry and refresh rules.

Keep the Work project identity separate from a conversation's working folder.
Resolve its runner's live binding when scheduling an attempt, and require
fresh consent after a change that broadens the granted scope. Any mismatch on
hat, project or transport identity uses the existing non-enumerating denial.
The client can discover the scope it actually holds through the authenticated
capabilities response. A permitted project's stale revision can return the
current revision or the read operation needed to refresh it.

**Acceptance.** Exercise the external HTTP entry point with two projects under
one hat, a same-named project under another hat, and a local-only project. A
read grant enumerates exactly the selected project and authorises no writes.
Refresh preserves scope. Deny creates no grant. Expiry and revocation cut
reads and undispatched writes even when a client replays a previously valid key.
Reassigning the host or project can never redirect a previously accepted run.

### P1.2 Admit typed Work commands and approval handoffs

Use the native Work store and validators for paused import, ticket create/edit,
manual start and stop. Authenticate the external grant directly. Store the
external principal in the audit record. Admit paused intake under an explicit
intake grant and preserve the client's supplied request as client-authored
content. Keep the existing operator-turn rule for session-token mutations
where that turn is the source of authority.

Require tool-specific capabilities and supported version fences. Use ticket
version for edit or run, runner revision for execution, and an attempt
generation for stopping an exact run. Bind every request key to the grant,
action, project, affected record and canonical payload. Same key and payload
replay one receipt. A changed payload conflicts. Give clients durable operation
IDs for queueing, admission and outcome.

For privileged changes, enqueue a typed proposal for operator review. Examples
include granting a runtime mode, modifying the runner binding or authorising a
manual GO. Review shows the exact scope, diff or selected gate, actor, version
and expiry. A fresh operator step-up records a one-shot approval against a
server-issued nonce and the proposed action. Require the exact proposal
revision and consume approval atomically with the mutation. Support
`pending`, `accepted`, `denied`, `expired`, `revoked` and `stale`
where applicable, with a client-visible receipt. The approved project runtime
is used as configured. Run admissions carry no user-supplied runtime overrides.

**Acceptance.** A synthetic client imports 42 paused tickets, updates one at
its expected version and requests a run of that ticket with autostart off.
Replay and reconnect show one attempt. A scoped loss of consent before
dispatch fences the request. Stopping generation one leaves generation two
untouched. Expired and dismissed approvals cannot be applied, including on
replay. A proposal from one client cannot grant another client's permission.
An external prompt cannot supply evidence of operator approval. If intake
needs staged uploads, an oversized or failed upload creates zero tickets and
the committed manifest matches the operator-visible digest.

### P1.3 Add ticket and attempt readback

Add a scoped ticket detail read with paginated criteria and evidence, blocker
IDs and a structured execution reason. Include attempt generation, trigger,
phase, host connection state, current runner revision, configuration readback and
an explicit next check, when available. Scope attempt pages and cursors to one
ticket and one current grant. Add imported keys to browser search and the
external client's exact lookup. Keep revision fencing for writes. Readers
should be able to follow a ticket across a settings change when their current
project grant still covers it.

**Acceptance.** A synthetic client distinguishes dependency blocked, gate
awaiting operator, queued with no slot, host offline, attached and running,
stopping, and terminal launch failure without inspecting session transcripts.
The polling API returns the same reason as the ticket UI. Test cursor replay
against another project, stale write revisions and host reconnect from the
actual MCP and ticket entry points. Assert the mobile browser can find an
imported ticket by key when its title lacks that key.
