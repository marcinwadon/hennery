# D4 · Work maintenance and handoff recovery

[Operator guide](../native-work.md#drain-work-for-maintenance) · [D3 reservations](2027-01-02-work-autopilot.md) · [Roadmap](2027-01-01-work-execution.md)

## Failure reproduced

Kill the collector while the synthetic host holds the catalog probe, after assignment commits and before attach. On the next authenticated Hello with an empty list, the previous collector marked the session failed with `start_not_delivered` even though `launch_sent=0`. A one-attempt plan had already spent its only slot.

Preserve a starting session only when the exact Work assignment is current, attach was never sent, the initial operation is still queued without a turn and close was never requested. All other starting sessions keep normal host reconciliation. This uses the existing durable attempt and prompt. No new transport or credentials.

## Delivery and shutdown boundaries

- A committed turn awaiting reconciliation is in flight. Its frame may still arrive during drain. Wait for the host snapshot and replay before deciding whether it was lost. Absence authorizes requeue only with `PromptMailboxSnapshot`. A retransmission uses a new wire turn under the same operation, session, generation and budget slot. A reported mailbox turn or a replayed start suppresses retry. A duplicate host sequence cannot create another turn.
- The owner-wide Work interlock is initially open. Operator-only `GET /api/work/maintenance` reads one snapshot. POST accepts `expected_revision`, `draining` and `request_key`. The current authenticated session must have fresh step-up at commit. A matching retry returns current status. Conflicting intent, another principal, a stale revision or early resume fails. Transitions record the operator session hash and time. No MCP mutation or client capability controls this gate.
- The immediate writer transaction orders drain against new assignments, manual starts and plan activation. Recheck before attach and prompt, including retries. Pause reserved work with no issued turn and withdraw its initial operation. This also closes the affected software plan through its existing pause rule. Recheck lost deliveries during reconciliation. Already issued turns may finish. Ordinary answers, expiry and cancellation keep their existing fences. Existing approved windows continue to age. A new review is required for an unsubmitted approval after a maintenance cycle.
- The queue can grow during maintenance. Inspect queued, waiting and blocked tasks and open plans before resuming. `rollout_ready` requires drain, zero reserved/starting, running or stopping attempts, zero unsettled Work handoffs and zero unresolved effect markers. This is a gate for collector versions that implement this interlock. It does not certify external effect completion, host-wide inactivity, other sessions or downgrade safety.
- After 300 seconds unreachable, existing reconciliation begins stopping. A presumed park is inconclusive. Keep capacity until a confirmed terminal state or the operator verifies the stop with evidence after 180 seconds of stopping. Do not clear an unresolved effect based on silence.

## Release gates

1. Check the exact proposed tree with schema compatibility, owner filtering, Rust protocol tests and mobile and desktop browser tests. During a first upgrade from a version without the interlock, independently quiesce Work under the old release procedure. A new binary cannot retroactively fence an older writer.
2. On drain-aware versions use **Work queue → Drain Work**. Read the gate again before stopping the service. Close uncertain stops and reconcile effects with independent evidence. Keep the gate closed across restart. Recheck with the new collector and paired hosts, then review queued work and remaining windows before an operator resumes admission. An unreachable API or stale snapshot is inconclusive.
3. For rollback to a version without this gate, also stop plans, disable automatic Work runners, withdraw queued manual requests and client launch permissions, and verify no unissued Work operations, waits or effects can wake. Refuse rollback while any authority remains unresolved. Old-schema readability alone is insufficient.
4. Before broader rollout, separately authorize live checks with a disposable trusted project and a real supported host. Check mailbox replay after collector loss, an interrupted real runtime, long disconnection and safe stop, credential withdrawal, preserved dirty files, and provider-side reconciliation of an ambiguous effect. No live write or deployment is part of this qualification.

## Evidence and limits

The recovery harness starts the production session router, gateway, scheduler and dispatch worker in killable test processes over the same temporary database. It uses signed WebSocket Hello, catalog, attach, a lost prompt, duplicate outbox delivery, real worker MCP checkpoints and replay of a synthetic effect receipt. A separate disconnect test advances only recorded deadlines. It checks stop confirmation, stale generation rejection and absence of launches across a scheduler tick before explicit resume. The browser exercises drain, reload and resume at 390 and 1440 px.

No real agent, provider transaction, package rollout or physical device was exercised. The receipt test verifies local idempotency after commit. A remote write without a receipt still requires independent reconciliation. Jira remains link-only. A plan uses one configured runner folder serially. Distinct paths can still alias the same repository. The scheduler has no authority over other Full Access sessions or cross-repository access.
