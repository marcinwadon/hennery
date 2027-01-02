# Work as an execution control plane

Proposal v1 · 2027-01-01 · product and architecture decision for review

Follow the [umbrella architecture](2026-09-25-hennery-architecture-design.md), especially §§5–8, and the [native Work domain](2026-12-16-native-work-domain.md). See [screens and example contracts](2027-01-01-work-execution-flows.md) and [delivery and acceptance](../plans/2027-01-01-work-execution.md). All new interfaces below are proposals. The [operator guide](../native-work.md) describes shipped behaviour at this checkout.

## Decision and boundary

An operator delegates an outcome once. Work answers what can start, what changed, who can unblock it and which evidence closes it. A session is replaceable. The collector owns tickets, authorisations, attempts and reconciliation. The paired host owns the runtime, checkout and host credentials. Keep a single scheduler and the existing SQLite transaction that binds an attempt to a session and initial prompt.

| Project mode | Authoritative here | Outside Work | Intake |
|---|---|---|---|
| Native | Backlog, plan revision, dependencies, milestone labels, criteria, GO, execution | Linked evidence, e.g. PRs | Conversation → proposed manifest → diff → explicit apply paused |
| External | Only delegated outcomes, their local dependencies, attempts, decisions and proof | Issue, assignment, sprint, lifecycle and provider history | Explicit delegation of one exact object, or explicit selection of several individually reviewed objects |

A link alone never switches mode. An external project may track an issue and two PRs for one outcome. Internal subtasks stay local. No sprint mirror, issue creation on observation, bidirectional status mapping or automatic closure of the business issue. Keep existing opt-in discovery for legacy/native projects. In external mode block discovery **creation** at the store boundary including background scans, allow observation of linked objects only. Require an operator migration preview to disable conflicting discovery, list existing tickets and preserve ownership before switching. Never infer mode from URLs.

**Alternatives considered.** A separate tracker would duplicate the dependency graph and source ownership rules. A session proxy would make authorisation depend on turn origin and hide durable intent. Adding every waiting reason to ticket status would break existing validators and still lose the difference between paused work and a dying worker. Use one projection and narrow new records where the underlying facts are missing. This adds transaction and migration tests, but keeps old readers useful.

## One projection, two lifetimes

Expose raw ticket status, version, current generation (nullable), last attempt and pending intent separately. Compute the following labels from a consistent database snapshot plus timestamped host availability. The ticket label describes the commitment. The attempt label describes activity. A reason can exist between attempts. Never invent a session for a queue entry.

| Ticket view | Mapping and transitions |
|---|---|
| Draft | Unsaved manifest or preview only. Apply creates paused rows. |
| Paused | Stored paused, including imported tasks. Show unmet prerequisites separately. Run now may be available. A gate has only review actions. |
| Blocked | Stored blocked or an open released task with an unsatisfied dependency, parent, steward or policy hold. Clear derived holds by re-evaluation. A cancelled prerequisite still blocks. |
| Ready | Queued with prerequisites met and no admission yet. Expose automatic start off, schedule, host, retry or capacity separately. |
| Accepted | An authorised intent is pending, or work is in progress or waiting under the contract. Includes working and waiting. No new persisted status. This label never signs off a result. |
| Done / Cancelled | Retain terminal states and archive flag. Reopen through existing checks. Show remaining stop or effect reconciliation even on a closed ticket. |

| Execution view | Evidence and next transition |
|---|---|
| Queued | Admitted request awaiting launch, or eligible normal queue. Ticket version and trigger identify it until allocation. No countdown without a due time. |
| Assigned → Running | Reserved/starting → running after confirmed attach and launch settings. Include requested, actual and confirmed runtime separately. |
| Waiting | Typed condition on the current generation or durable continuation. Host offline, network, usage reset, CI, review, timer, operator, resource or handoff. Show last raw phase even when the session has parked. |
| Stopping → Stopped | Cancellation or supersession fences worker writes first. Retain the slot through confirmed stop or explicit verified recovery. |
| Failed / Completed | Record the generation's terminal cause alongside raw stopped phase. Launch failure, worker failure, intentional stop, yielded checkpoint and verified finish differ. Completed attempt alone cannot mark a ticket done. Legacy stopped without cause stays stopped with unknown outcome. |

Add a shared `execution_in` reader plus a batched list query. Return `as_of, ticket_version, runner_revision, task_state, trigger, intent_id, generation, phase, execution_state, primary_reason, reasons[], next_check, last_progress_at, actions[], decision_ref, evidence_state`. Each reason has code, since if known, responsible party, next event, safe target reference and retryability. Actions are filtered hints, validated again on write. Preserve existing free-text reason. Never parse prose to infer authorisation or wait type. Unknown legacy waits use `wait.unspecified`.

Resolve simultaneous conditions in this order, keeping secondary reasons visible.

1. Unresolved effect after interruption, unconfirmed stop past deadline, then active stopping. During an acknowledged in-flight effect show progress and prohibit duplicate effects.
2. Open runtime permission, actionable GO, scoped approval, source conflict, exhausted budget or explicit worker question. GO is actionable only with prerequisites satisfied.
3. Terminal, paused or prerequisite holds (`dependency.open`, `parent.paused`, `source.steward`), then invalid binding or revoked authority.
4. Typed wait (`wait.ci`, `wait.review`, `wait.network`, `wait.limit`, `wait.host`), scheduled retry, running/assigned or pending launch. For admission check missing configuration, disabled automatic start unless independently authorised, host, resource and capacity in that order. Include project/host/global limit codes without other tenants' details.

Only a resolvable human action enters the inbox. Missing worker heartbeat alone is a recovery condition. Progress advances on confirmed launch, checkpoint delta, new answer applied, relevant revision, proof or transition. Polls, unchanged scans and heartbeats never advance it. Preserve last failure across retries.

## Authority for an outcome

Version a project template and freeze its resolved contract on intake. Include original request and principal, scope (repos, base, paths, objects), target result, criterion IDs and proof types, required checks and review rules, permitted effects, pause conditions, risk, budgets, deadline and policy revision. A ticket can narrow defaults. Expansion requires explicit operator review. Effective permission is the intersection of contract, current project limits, launch authority, the configured runtime and provider grants. Revocation wins over a saved snapshot. Bind each decision and proof to contract revision and target revision. Authority text and external comments are context only for new controlled executions.

| Action | Required boundary |
|---|---|
| Inspect, change code, test, rebase or repair | Trusted runtime and approved task scope across relevant repositories. Respect test environment and path limits. Resolve routine conflicts only within scope. Escalate ambiguous semantics, destructive changes and protected paths. |
| Push, create/update PR, reply to review | Separate permissions per repository, branch and action. Comments require explicit audience and content policy. No implicit permission from a read token. |
| Merge | Explicit permission, exact observed head and base, current protections, checks, approvals and conversations. Require conditional execution at provider. Changed head invalidates proof. |
| Deploy, physical action, issue transition or external comment | Default deny. Separate environment or object grant and exact proposal when privileged. GO records human evidence only. It never grants device access or deploy authority. |

**Runtime decision, 2027-01-02.** Use the operator's project runner on the trusted host. Retain the agent's configured access to related repositories. Full Access can expose all host credentials available to that agent. Work gates its own admissions, decisions and provider calls. Instructions about scope and permissions depend on a trusted agent for direct shell access. A runtime mode alone grants no remote effects or client rights. Keep any host isolation optional and disabled by default, including probes. Reject unsupported restrictions if explicitly selected. Never turn Quick request's existing PR finish default into a new client's merge grant.

Require result and current evidence for every criterion using existing validators plus typed proof rows for controlled work (criterion, generation, contract version, subject/head, check or artifact revision, observation time, verifier, expiry). Reject missing, duplicate conflicting, stale and wrong-head proof atomically. Show legacy text evidence as reported. Verified outcomes require current proof and applicable delivery/access checks. Later expiry flags the result for recovery without silently reopening, publishing or changing business status.

## Direct client contract

Extend `/mcp/external/hennery` with native Work commands using its authenticated external identity. Preserve `/mcp/builtin/work`, operator REST and the separate private handoff service. The [P1 access plan at the reviewed revision](https://github.com/marcinwadon/hennery/blob/8a209eaf0ec4dd9632bcababb409fbe02ed45c4e/docs/plans/2027-01-01-native-work-client-access.md) defines the baseline. A session grant, prompt, source token or external turn confers zero Work rights.

Create an immutable project ID for each owner/hat/project key in runner and ticket inventory, including local-only projects. Tombstone retired IDs. Pin consent to principal, grant revision, owner, hat, project ID, capability set, binding scope and expiry. No future hats, wildcard projects, path selection, cwd fallback or client runtime override. Resolve live runner by ID. Refresh may preserve or narrow. Rebinding or broadening requires new consent. Existing grants start empty. Authorise before lookup, pagination, receipt replay, event delivery, dispatch and broker execution. Return uniform `not_found` on scope misses. Only authorised callers see revision conflicts. Omit foreign IDs, names, source details, questions, session links and free text outside scope. Expose only an opaque unmet prerequisite for hidden edges.

Proposed external tool names and independent capabilities follow. Advertise the actual subset and limits through discovery. Read access is explicit, including for follow-up status. Require read alongside command grants in consent.

| Capability | Tools and required input beyond project_id |
|---|---|
| discover | `work_capabilities()` returns granted projects, mode, scopes, expiry, binding revision, limits and supported operations only |
| read | `work_list_tickets(after?, external_key?)`, `work_get_ticket(ticket_id)`, `work_list_attempts(ticket_id,before?)`, `work_operation_get(operation_id)`, `work_proposal_get(proposal_id)`. Include paged evidence, wait and launch facts. Exact key excludes cursor. |
| intake / edit | `work_import(tickets)` paused only, `work_create_ticket(fields)` paused, `work_edit_ticket(ticket_id,patch)` allowlisted fields, no authority, gate or lifecycle bypass |
| run_one / stop | `work_run_ticket(ticket_id)`, `work_stop_ticket(ticket_id,intent_id,generation?)`. Require generation once assigned. A pending stop must conflict if assignment won. |
| propose | `work_propose(action,target,diff)` may request approval, including GO. Only the operator UI can confer privileges. |
| plan_preview / plan_apply / plan_run | `work_plan_preview(manifest_ref)`, `work_plan_apply(preview_id,digest)`, `work_plan_run(selection,limits)`. Apply means authorise this exact paused plan under an existing plan grant. A bounded run requires explicit execution authority. |
| events | `work_changes(after?)` scoped change pages. A subscriber also needs current read. |

Every mutation includes `request_key`, expected binding and runner revisions when applicable, ticket version on existing tickets, and expected object revisions for plans, decisions and sources. Reject unknown fields. Use opaque cursors bound to grant revision, project, query, ticket where applicable and expiry. Return schema version, server time, next cursor, data or typed error with retry advice. Example traces omit transport envelopes.

```json
{"tool":"work_run_ticket","project_id":"p1","ticket_id":"t7","expected_version":4,"expected_runner_revision":9,"binding_revision":2,"request_key":"start-7"}
{"v":1,"ok":true,"operation_id":"op7","intent_id":"i7","state":"queued","ticket_version":5,"generation":null,"primary_reason":"wait.host","next_check":null}
{"v":1,"ok":true,"operation_id":"op7","state":"assigned","generation":3,"trigger":"manual","ticket_version":6}
{"v":1,"ok":false,"error":{"code":"stale_version","current_version":6,"recovery":"work_get_ticket"}}
```

Persist unique (principal, grant, project, tool, request key) plus canonical payload digest, immutable admission receipt and separately evolving operation. Same authorised replay returns original receipt before version checks, differing payload returns conflict. Namespace downstream keys server-side to prevent collisions with session import receipts. Keep tombstones through replay lifetime. Status returns current queued, assigned, running, stopping, stopped, completed, failed or invalidated outcome. Track caller attribution across refresh. Resubmission under another grant cannot bypass domain uniqueness.

A proposal binds requester, action, scope, diff digest, expected versions, expiry and nonce. UI shows all fields and requires fresh operator authentication for privileged effects. Consume nonce, verify live grant and revisions and apply mutation with decision in one transaction. Terminal results are accepted, denied, expired, revoked or stale. Expose pending until then. Preserve legacy dismissed readback. Enforce the same gate checks on existing GO routes for controlled tickets. A client may approve a non-privileged exact plan within plan_apply, never its own elevation. Audit actor, decision, grant revision, target, request digest, reason and outcome without secrets. On revocation invalidate queued work, fence future writes and stop solely grant-backed active work safely. Retain uncertain effects for reconciliation.

## Linked objects and reliable continuation

Provide a typed adapter with `capabilities(binding)`, `resolve(ref)`, `observe(object,validator?)`, optional `changes(cursor)`, `apply(effect,expected_revision,key)` and `verify(effect)`. Bind independently to owner, hat, allowed project, provider tenant/installation, repository or site, object kinds, operations and expiry. No arbitrary URL fetch. Enforce host default hat or collector credential scope and egress policy. Redact secrets and treat provider content as untrusted. Cache per authorised binding. Shared stewardship within a hat must never copy observations into another project's response without independent access.

- Start with GitHub exact issue/PR reads through existing authenticated observer paths. Validate repository and object kind, canonicalise aliases including issue URLs for PRs. Keep canonical URL ownership and one steward in a hat. Add stable provider object ID where confirmed, unique under owner/hat/provider/tenant/kind. Bind roles (origin, implementation, evidence), aliases and ticket link separately. Concurrent delegation returns the existing authorised ticket or opaque ownership hold. Transfer only through existing validated handoff or finished-owner rules. Never conflate import key with provider identity.
- Persist source URL, display key, external status, head, revision/digest, observed and attempted times, freshness deadline, coverage error and last accepted base. A newer successful identical read renews freshness only. Failed or partial reads retain last good data with degraded coverage. Expired facts prohibit dependent effects. A digest is unordered. Fence reads by binding revision and monotonic scan epoch, re-fetch on unordered notifications and compare against last applied facts. Advance cursor atomically with accepted observations. Reconcile linked IDs after reconnect or gaps.
- Compare accepted base, current source and local contract. Informational changes update display only. New checks/reviews for the relevant head wake matching waits. Changed requirements, reassignment, closure, lost access or divergence pause affected actions for revalidation. Show old/new/local diff and recommend adopt, narrow, detach or stop. Never overwrite local evidence or infer completion. Writeback is independently opt-in per field/effect. Require conditional mutation and verification. Unsupported writes remain unavailable.
- The generic JSON feed remains a feed. A Jira-looking link can carry operator-supplied context marked unverified. No native Jira sync, status, writeback or implicit gateway access until a dedicated scoped adapter proves the contract. Missing source access may still allow separately authorised local work from supplied requirements.

### Wait, wake, stop

1. Save checkpoint, evidence references, remaining criteria, branch/base, last answer, effect ledger, typed condition, source and expected head/revision, due time, budget and wait epoch in the same transaction as yielding. Park safely and release compute after confirmed stop. Distinguish an in-session runtime permission from a ticket question.
2. Feed operator answer, host reconnect, rate reset, provider observation and watchdog through one reconciler. Require current ticket, contract, generation, wait epoch and matching predicate. Timers recheck the condition. With qualified provider observations, unchanged CI should not launch a worker. Today a scheduled recheck can start a worker under project queue authority. See the [bounded checks](../native-work.md#follow-ci-review-and-transient-failures). For a live runtime answer use existing acknowledged delivery on that session. Otherwise atomically consume one wait and enqueue at most one continuation with checkpoint references. A consumed manual start cannot fund another generation. With no remaining authority show Ready with a new start action.
3. Revalidate at dispatch. Reuse committed launch and outbox after restart. Persist effect intent before I/O, keyed by scope, contract, target revision and logical action across retries. Record receipt and verified result. After lost response verify first. Retry only with provider idempotency or conclusive absence and a safe precondition. Otherwise freeze as `effect.uncertain`. Exactly one local transition is enforceable. Arbitrary remote systems cannot guarantee exactly-once delivery.
4. Stop invalidates pending intent and waits, fences generation, cancels session and reconciles host acknowledgement. A late answer, report or reconnect cannot restart it. At the existing 180-second stop verification threshold show one recovery decision. Never free an uncertain checkout by timeout alone. Keep the existing eight-attempt ceiling or a lower contract budget. Suggested defaults for new policies are three transient retries with jittered 30/120/600-second delays, respecting longer provider deadlines. After two missed progress deadlines inspect liveness and evidence, then request safe stop or one decision. Never duplicate an unconfirmed start.

### Events and resource control

Append content-minimal Work facts with the state mutation. Use project sequence, event ID, ticket version, generation if applicable, kind, reason code, occurrence time and opaque input reference. Kinds include `ticket.changed`, `attempt.changed`, `blocked`, `review_needed`, `approval.changed`, `ready.changed`, `source.changed` and `outcome.verified`. Emit derived readiness deltas for affected dependents and persist sampled host changes through reconciliation. No transcript or raw URL in notifications. Resolve an input link on authorised read. Use cursor catch-up, dedupe event IDs, ignore stale projections, refetch on gaps or expiry and resume from a snapshot watermark. Retain polling on focus and as fallback. Session turn events alone miss manual decisions and parked waits.

Reserve project, host and collector capacity and exclusive resources atomically at assignment. Count starting through confirmed stop, including manual work. Use existing ready order and manual precedence within project, round-robin eligible projects across shared capacity. Expose starvation age. Lock canonical repository plus branch, checkout, ports, shared build directory and device as needed in deterministic order. Distinct verified worktrees may share immutable base objects. For parallel work reserve conflicting outputs and pin the base for proof. Serialize conflicting edits or use separate worktrees. Access to related repositories stays available. Never trust a client path. Record lease and generation, verify clean ownership before reuse or cleanup, preserve dirty work for handoff. Re-check shared dependencies before each effect. Stopping one consumer never cancels a shared prerequisite.

## Admission invariants for implementers

Keep command receipts separate from live eligibility. One shared evaluator should supply the projection and scheduler with facts. Only the scheduler may allocate. Do not let a client-funded queued row look like ordinary automatic work after consent expires.

| Event | Atomic change | Must remain impossible |
|---|---|---|
| Accept manual request | Record principal, scope, binding fingerprint, queued version and originating intent. Link to the one-attempt receipt. | Two pending starts, an implicitly released successor, or a request that later runs on a different host |
| Claim launch | Validate live grant, policy, budget, prerequisites, host and limits. Compare intent and queued versions. Bind one generation, leases, session and prompt. | Ordinary scheduler claiming a protected row, or manual and automatic claims both winning |
| Receive wait | Persist predicate and resume context, fence further worker effects, begin safe park. | New generation before prior stop is confirmed |
| Receive valid answer or observation | Compare wait epoch, cause and target, record consumed input once, derive the next eligible intent if authorised. | Reusing an old answer after scope changes, waking on an unrelated source, or treating an operator answer as GO |
| Stop, revoke or expire | Mark intent ineligible and retain hold, invalidate undispatched prompts, initiate cancellation where required. | Replaying a receipt to relaunch, or automatic fallback on the next tick |
| Complete | Verify current generation, criterion coverage and pending effects in one transaction. Emit outcome and recompute affected dependencies. | Session exit alone satisfying a dependency or stale proof closing a revised ticket |

For client-funded and bounded work, persist a protected admission class on the ticket before any queued transition. All ordinary selectors, including recovery and retry, must exclude protected rows. Supersession leaves a paused hold until a fresh authorised intent or explicit operator release. Existing operator queue behaviour remains unchanged for legacy work. Eligibility checks must also cover the final send boundary. If revocation races an already delivered action, record the exposure, cancel and reconcile its outcome before any replacement.

Use explicit client commands for subsequent capabilities. Add `work_delegate(source_ref,contract_ref)` under intake plus independent connector read, `work_follow_ticket(ticket_id,contract_revision,limits)` under follow, and `work_stop_plan(run_id,mode,expected_run_revision)` under plan_stop. Plan and follow grants cannot mint operator rights. Schedule is a time constraint on a granted intent. Return allowed modes in capabilities and reject unsupported values. Use `work_upload_begin`, `work_upload_part` and `work_upload_seal` under the corresponding intake or preview grant. An upload reference conveys no apply rights.
