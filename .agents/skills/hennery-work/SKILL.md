---
name: hennery-work
description: Capture private Hennery project work, resume it across hosts, reserve tasks, and checkpoint decisions and evidence through the shared Work MCP.
---

# Private project work

Use the project's shared Work MCP when it is authoritative. The
[handoff guide](../../../docs/shared-work.md) covers what another host needs
to continue.

## Find and claim work

- Discover the advertised Work tools and inspect their schemas. Gateway tool
  names may be prefixed. Resolve the actual Git remote with
  `work_project_resolve`, or verify access to a supplied project UUID with
  `work_project_list`. Repository bindings are explicit. If resolution fails,
  report the remote and access problem before proceeding on shared state.
- Resume a named task with `work_resume`. Otherwise, search the project's tasks
  across pages before creating a new one. Use `work_history` for context missing
  from the current task. For imported intake records, use the bounded
  `work_legacy_archive` and `work_legacy_attachment` tools when available.
- Open your own actor with `work_actor_open` before writing. Keep the actor key
  private. For capture, save the problem, agreed scope, desired outcome, and
  acceptance criteria with `work_item_create`. Capture does not authorize
  implementation or publication.
- Claim an assigned task at its observed version with `work_claim`. For a
  request to take the next eligible task, let that tool select it atomically.
  Read back ownership after a conflict or an uncertain result. On writes use the
  current version and claim ID/generation when held. Retry an uncertain write
  with the same request ID and arguments. Read current state before acting on a
  replayed receipt.

## Checkpoint and continue

- After meaningful progress and before yielding, use `work_item_update` to
  checkpoint status, decisions, evidence, blockers and one concrete next step.
  Preserve still-current decisions and questions when replacing context.
  Record verified review, merge and release facts in private task history.
- Record where a new host can retrieve the exact work. Verify the commit through
  the authorized remote, or identify the approved private artifact and its
  revision. If required files exist only on this host, record that blocker
  immediately. Never publish private material to make it portable.
- Use `work_handoff` to checkpoint and transfer ownership to the recipient's
  own actor, or `work_release` to return the task for pickup. Claims persist
  across disconnects. Explicit recovery requires permission and the observed
  claim/version. Record the reason using `work_recover`. Never transfer actor
  keys or guess that a stopped session released its claim.
- If the shared Work MCP is missing, denied, or unavailable, report the access
  failure and any unsaved state. The [legacy intake
  CLI](../../../docs/private-intake.md) is available for explicitly requested
  historical work. Keep new shared work out of local fallback queues.

## Public issues

Prepare a separate public title and body with synthetic examples. Leave private
notes, raw attachments, credentials and internal references in Work. Show the
exact title, body, destination repository and digest for explicit publication
approval. Changed content needs renewed approval. Record the confirmed issue
link privately after publication. Implementation and private capture are
separate from public issue approval.
