# D1 and D2 · Review one paused plan

[Operator guide](../native-work.md#review-a-native-project-plan) · [Flow and 42-row fixture](../specs/2027-01-01-work-execution-flows.md#from-conversation-to-bounded-execution) · [Roadmap](2027-01-01-work-execution.md)

## Decision

Use the project selected in **Work → Projects** as the destination. A conversation may produce the JSON. The operator reviews and applies it in the authenticated browser. No new session tools or connected-client permissions. Existing paused imports keep their original hashes, receipts and operator-turn validation. Arbitrary project names cannot create a new destination through this path.

### Preview

`POST /api/hats/{hat}/work/plans/preview` accepts a schema 1 document with the exact project and 1–128 complete ticket definitions. The limit is 64 KiB including the envelope. Return 413 above it. Use A3’s ticket grammar plus optional `expected_version`, `milestone` and unique `resources` from `device`, `simulator`, `offline`, `checkout`. These labels alone authorize no scheduling or permissions. A separate operator review uses them for resource selection. Reject unexpected fields, commands, supplied proof and any initial status other than paused.

1. Recheck operator session and recent authentication in an immediate transaction. Resolve the current project ID inside owner and hat. Load keys and ticket bodies in bounded queries. Refuse projects above 2,048 tickets, 8 MiB of ticket JSON or 4,096 retained keys. Limit review rows together to 1 MiB. A legacy dependency crossing the project boundary prevents full validation and returns a generic reference error.
2. Resolve ID and key aliases before duplicate detection. Compare current definitions, preserving criteria order and comparing dependency and resource sets canonically. Use both current and proposed prerequisite graphs, including child edges. Topological ordering exposes prerequisites first. Show a path on cycles. A deleted key remains reserved. Missing or foreign references disclose no target details.
3. Return `hat`, `hat_id`, `project`, `revision`, `rows`, `edits`, `changes`, `conflicts`, `digest`, `preview_id` and `expires_at`. Each row shows the key, current version and definition if present, proposed definition and conflicts. The UI displays all changed fields and requires explicit confirmation before edits. Changing the draft discards the preview. Navigating away from the destination drops the editor.
4. Save only actionable reviews for ten minutes. Cap outstanding reviews at 64 per owner. The next actionable preview removes expired inputs. The digest includes the owner, hat, non-reusable project identity, binding, runner and rule configuration, plan revision, submitted definitions and versions, current mapping and ticket versions. This intentionally fences unrelated changes within the project too. Store the operator session identity separately. Preview writes no Work ticket, schedule, decision or event.

### Apply

`POST /api/hats/{hat}/work/plans/apply` accepts only `project`, `preview_id`, `digest` and `confirm_changes: true`. The ID is the idempotency key. Verify owner, hat, project ID, principal, digest, expiry and fresh authentication. Reconstruct the entire review under the write lock. Return 409 on drift and discard all changes. The same authenticated operator session can repeat a committed request to recover the original mapping without applying twice.

Use the A3 paused creation path for additions. Edits require the exact reviewed version and an unarchived paused native ticket with no attempt, linked source, special authority or delivery. Preserve gate type. Protect prerequisites of active or protected work. Replace the reviewed fields and clear criterion evidence. An earlier prerequisite edit can advance the version of a paused dependent inside this transaction. Read that version again under the same lock. Omission of a ticket leaves its definition in place. Normal prerequisite history notifications still apply.

Store milestone and resource metadata in the ticket. Ticket history and normal Work change events commit together with a single receipt containing the new revision, created and edited counts and submitted key-to-ID mapping. New receipts also retain the keys of fresh additions for optional plan execution. Erase the stored manifest on apply. Retiring the project removes reviews and receipts. No GO, assignment or resume is part of this transaction.

## Qualification

- Exercise the two simulators, 29 offline tasks, one manual GO and ten device tasks through HTTP with both runner policies. Race two applies and check a stable mapping, 42 paused tasks and zero attempts.
- Exercise stale policy, competing insertion, expiry, fresh session, external bearer, same-hat project and foreign hat. Check the 64 KiB limit, gate conversion, old graph cycle, alias duplication, omitted row, criterion changes and rejected active edits.
- In Chromium at 390 and 1440 px, preview and apply the batch. Verify the changed fields, confirmation and rejection after a competing edit, then review and apply the updated version.
- [D3](2027-01-02-work-autopilot.md) requires separate approval of eligible additions and reserves resources on admission. No resource class here grants hardware access or imposes checkout isolation.
