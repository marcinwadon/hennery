# Running work across sessions

Open **Work** in a hat to see its tickets. Enter a task name, ticket key, PR number or plain instructions in **Quick request** and choose **Add to Work**. Work saves the full request and opens the ticket. An enabled project runner can pick it up, look up its source and work to verified delivery. By default, submitting a PR through Quick request authorizes addressing review feedback, fixing CI and merging once required approvals and checks are current and conversations are resolved. Include narrower instructions such as “review only” when you want a different finish. Repository protections apply. With execution disabled the ticket stays queued. Use **New ticket** for a description, acceptance criteria, steps, labels or a milestone. A step is a checklist entry. A child has its own ticket, attempts, criteria and history. Use a dependency when one ticket needs a separate ticket's result.

## Enable execution for a project

In a session in the hat, describe the runner, discovery rules or ticket categories you want to configure. The session needs the native Work MCP server. The session’s MCP delivery report shows what the host supplied at its last start or resume. The session can inspect current settings and propose changes. For example, ask it to use the current host and directory, watch several repositories through the host GitHub CLI, or change the default finish and permitted actions for Quick request. Each new Quick request shows the current project authority and saves it on the ticket. Existing tickets retain the instructions under which they started. The conversation shows the hat, project and proposed values. Choose **Apply Work settings** there to authorize the change, or **Dismiss proposal**. Changes proposed together for the same project can be applied in a single confirmation. Applying uses your operator account and can ask you to authenticate again.

In **Project rules**, choose the project and configure its runner. Select the paired host, agent and working directory that belong to this hat. Set the number of sessions that may run concurrently, enable the runner and save. Changing runner authority requires fresh operator authentication. The collector stores the configuration. It can dispatch work while your browser is closed.

When you approve an enabled runner proposed by this conversation, the session can immediately capture tickets if its host, agent and working directory match. Other sessions receive ticket tools when they start or resume in the configured runner directory. The Work board also accepts tickets through **Quick request**. Ask it to capture an instruction as a ticket, optionally including the source URL in your message. The tool returns the ticket ID. Hennery retains the original request when it imports source details. A session executing a ticket can enrich it from the request, save checkpoints, check off steps and create children. Put the result you expect in the request, including whether the worker may change a remote system. The worker's runtime credentials determine which external operations it can perform.

To capture a single paused ticket while **Start work automatically** is off, use
a standalone session in the project's configured host, agent and canonical
working directory. In your current turn, ask the session to read
`work_config_read({"project":"local-project"})` and use the returned runner
revision in `work_capture`:

```json
{
  "project": "local-project",
  "expected_runner_revision": 2,
  "request_key": "review-checklist-1",
  "title": "Review the local checklist",
  "criteria": [{"text": "Confirm all required steps are documented"}]
}
```

This form requires the session's Work configuration grant and an open operator
turn. It checks the current project binding within the session's hat and checks
that the runner is still disabled at the supplied revision. It works with a
local directory without a Git remote. Repeat the same arguments and key in
the same operator turn and session for a retry. The ticket is saved as paused. Use **Start the
next round now** on the Work board when you intend to queue it. Source URL
intake and proposals use the regular capture workflow.

## Import a local backlog

Open a standalone session on the configured host, with the configured agent
and canonical project folder. Use `work_config_read` for the project key and
current runner revision. Ask the session to import the manifest in the current
operator turn. Native Work checks the live binding in the session's hat and
works with automatic start disabled and a folder without a Git remote.

```json
{
  "project": "local-project",
  "expected_runner_revision": 2,
  "request_key": "backlog-v1",
  "tickets": [
    {
      "external_key": "PLAN",
      "title": "Approve the rollout plan",
      "status": "paused",
      "manual_gate": true,
      "criteria": [{"text": "The rollback procedure is verified"}]
    },
    {
      "external_key": "BUILD",
      "title": "Implement the approved plan",
      "description": "Use the criteria in the approved plan.",
      "dependencies": [{"key": "PLAN"}]
    }
  ]
}
```

Send the object as arguments to `work_import`. Each batch supports 1–128
tickets and up to 512 KiB of arguments. Each ticket has an `external_key` and
`title`, optional `description`, `criteria` (text entries), `manual_gate`, and
`dependencies`. The only initial status is `paused`, which is also the default.
A dependency is either `{"key":"PLAN"}` referring to the batch or a previously
imported key, or `{"id":"<ticket-id>"}` referring to an existing ticket in the
same project. Keys are project-scoped and case-sensitive. If any row has a
conflicting definition or the graph has duplicate, missing, or cyclic edges,
the whole operation is refused. No runner settings are accepted by import.

The response contains `ticket_ids` (external key to native ID) and `created`.
Retry the same batch key and manifest to recover the same IDs. A different
batch may reference or repeat a previously imported definition. A changed
definition is a conflict, even if its native ticket was edited or deleted by
the operator. Use ordinary ticket operations for edits. Those edits and
ticket statuses survive import retries. Refresh the runner revision if the
project settings have changed.

Call `work_list_tickets` with `project`, `expected_runner_revision`, and optional
`limit` (1–50) and `after`. The result includes a total and compact ticket
records with status, external key, in-project dependency IDs and counts of blocked dependencies, criteria and
attempts. Dependencies in another project contribute to the blocked count
without exposing their IDs. Pass `next_cursor` as `after` until it is null.
`work_list_attempts` takes the same project and revision plus `ticket_id`,
optional `limit` and `before` (pass its numeric `next_cursor`).
It returns only attempts for that project's ticket. Reads require the same
project binding and can run outside an open operator turn. Counts and pages
reflect current state.

All imported tickets start paused. For an executable ticket, explicitly
resume it on the board when ready. A manual gate never runs a session. Open
its ticket, select **Review GO**, enter a verification note and select
**Approve GO**. The authenticated operator action records the note and version
in ticket history. It succeeds only when the gate is paused and its
prerequisites are complete. A GO satisfies the dependency for successors.
Each successor still needs its own release if paused. The browser uses
`POST /api/hats/{hat}/work/tickets/{id}/go` with `expected_version`,
`request_key`, and `note`. Session tools have no GO action.

### Set the runner's model, mode and effort

In **Project rules**, choose the host, agent and folder. Select **Load runtime
options** and choose the values for this project's launches. **From Settings**
uses the existing defaults. Saving settings requires fresh operator
authentication. Codex **Full Access** is available when the runtime offers
`agent-full-access`. It applies to this project's attempts and does not change
the hat, host or global defaults.

A standalone session may propose the same settings through `work_config_propose`
with `kind: "runner"`. Use the live revision and the full runner configuration.
The operator must review and apply the proposal in the conversation.

```json
{
  "project": "local-project",
  "kind": "runner",
  "request_key": "runner-runtime-v1",
  "config": {
    "revision": 2,
    "host_id": "paired-host",
    "agent": "codex",
    "cwd": "/projects/local-project",
    "enabled": false,
    "concurrency": 1,
    "session_config": {
      "model": "gpt-6.1-sol",
      "mode": "agent-full-access",
      "effort": {"axis": "reasoning_effort", "value": "high"}
    }
  }
}
```

Use the adapter's actual option IDs from the runtime catalog. Effort accepts
the `reasoning_effort` or `effort` axis, depending on the adapter. Omit
`session_config` to preserve overrides on the current binding, or send an
empty object to clear them. If a runner with overrides moves to a different
host, folder or agent, explicitly choose or clear the runtime values.
Changing runtime overrides stops the previous active attempts before admitting
new ones.

Each configured launch checks a fresh host catalog before attach and waits
for matching adapter read-back before sending the assignment. The host checks
the same configuration revision immediately before admitting the prompt. Unavailable
settings or a reported mismatch leave a visible attempt failure instead of
substituting another model, mode or effort. Review the attempt under
**Activity** or through `work_list_attempts`. Configured attempts include
`launch.requested`, `launch.actual`, `launch.confirmed` and `launch.error`.
The original host workspace-root and hat checks still apply to Work launches.

## Follow an assignment

The ticket links to its attempts. If a session ends before reporting completion, the collector reconciles the recorded session state with the assignment. A successor reads the ticket and its checkpoints. If the worker has recorded the start of an external action whose outcome is unknown, the ticket asks for verification before retry. Use **Needs you** to answer questions. If a ticket asks again and the displayed previous answer still applies, choose **Resume with previous answer**. Hennery records which answer you reused and queues the ticket again. Pausing the ticket or disabling a project runner suspends new execution. Keep the collector and a compatible host available for automatic progress.

A waiting ticket records its condition and next check. A source change can wake it earlier. Ticket completion requires a result and evidence for the acceptance criteria. Open the result history to inspect the delivered text, an immutable session artifact revision or an external link. For an external result, record when its availability was confirmed. Later checks can mark a result unavailable, lost or expired. You can reopen a ticket for a correction and see the original delivery in its history.

## Steer or remove a ticket

Use **Instructions for the next round** on an open ticket to direct the worker without pausing it. **Add to next round** appends to the current instructions; **Replace instructions** supersedes all earlier ones. The next session receives them with the ticket and follows them over earlier next steps and checkpoints. A session that is already working picks them up at its next report. For a waiting or paused ticket, select **Start the next round now** to queue it immediately. The ticket history keeps every instruction.

**Delete ticket** removes a ticket with its history, checkpoints and instructions. It is refused while a session is working on the ticket, or while child tickets or dependencies refer to it. A Work rule does not recreate a ticket for a source object whose ticket was deleted. Linking that object to a ticket again resumes tracking.

## Deliver and recover a result

Put the deliverable text itself on the ticket, or supply the complete download URL for a published Hennery artifact revision. The collector verifies that the revision and its bytes are accessible in the ticket's hat. The file remains tied to its publishing session. For a linked GitHub result the collector can retain a recent authenticated observation of the exact object. To require an operator's browser check even for GitHub, select **Require me to verify access to external results** on the ticket. Other external URLs always require an operator access check. The card tracks each linked output separately. The operator can also record a known expiry.

Use **Check availability** on the ticket to inspect the recorded result again. For an external URL the card shows the last reported access check. **Update result** records a new check or a recovered deliverable on the completed ticket. Each record keeps its own criteria and evidence. Recovery leaves the ticket closed and starts no external action. **Reopen** resumes work when a criterion still needs attention.

## Observe existing work

Use **Take over existing work** for a single source. You can attach several distinct source objects to one ticket. To discover work automatically, add a project rule. Specify the source, optional author, finish condition, granted authority and whether to include existing items. Preview the matches before enabling the rule. The coverage indicator and last successful check show when Hennery could observe the source.

For GitHub enter up to 32 repositories in **Repositories**, one `owner/repo` per line. A rule applies the same author filter, finish condition and permitted actions to every listed repository. Choose **GitHub CLI on a host** and select a paired **Observer host** whose default hat matches this project. The host needs `gh` signed in with read access to the repositories, reviews and checks. Its credential stays on the host. An offline host or missing access appears in the rule’s coverage status. You can also choose **Collector read token**. Existing token-based rules keep using their saved credentials until you change the access method. Hennery periodically queries open ready-for-review pull requests and continues following previously observed ones through closure. The observer also checks recent closures to recover work that opened and closed between scans. State, changes to review threads, the head commit and checks feed the ticket. An authority such as “address feedback and repair failing CI” or “merge when the required approvals and checks are current” tells the worker which actions the operator authorized. The observer uses the selected access method for reads. The worker needs its own runtime access to perform authorized changes.

For other systems, a rule can read an HTTPS JSON feed. Use an endpoint reachable from the collector through its public egress policy. A rule credential, if supplied, is sent to that endpoint as a bearer token. Supply a stable HTTPS object URL per item and a revision that changes for every relevant change. The following example describes a document undergoing review.

```json
{
  "complete": true,
  "items": [{
    "url": "https://example.org/documents/42",
    "title": "Publish the revised handbook",
    "description": "Address editorial feedback and obtain approval.",
    "author": "editor",
    "created_at": 1797379200,
    "criteria": ["Approval is recorded"],
    "revision": "review-7",
    "observation": "Two editorial comments await a response."
  }]
}
```

Use Unix seconds for creation time. Include a final revision for a completed object so its ticket can observe the outcome. Set `complete` to false if observations are missing. An `external_owner` string identifies another active steward. When the source releases that steward, use the ticket's handoff control to confirm which ticket should take over. A ticket that links an object owned by another active ticket only observes it until a handoff; an object owned by a done or cancelled ticket passes to the linking ticket automatically, and tickets waiting for such a finished owner resume. Disabling discovery preserves observation of already accepted work. Feeds accept up to 2,000 items within a 2 MiB response. Failed reads leave the previous confirmed observation available and the rule reports a coverage problem.

The runner directory is a shared starting directory. For code changes the worker is instructed to use an isolated checkout and record its branch and path. Set concurrency to one for tools that require exclusive access to a shared resource.

The collector reconciles execution every five seconds. Source checks are normally scheduled two minutes apart. Concurrent scans, provider rate limits and outages can extend this interval. Use the timestamps and coverage shown on the rule to determine what Hennery has actually observed.

## Let a connected app follow one project

In **Settings → Connected apps**, find the connection and expand **Work projects**. Check the connection ID, hat, project name and project ID. Choose **Allow read access** for each project you want that client to follow. This uses operator step-up authentication. Choose **Remove access** to withdraw just that project's read permission. Revoking the connection withdraws all its access.

Existing connections start with no Work projects. Even an all-hats connection needs a separate choice for each project. Project consent applies to the project's current and future tickets, including their titles, criteria and recorded evidence. Check those fields for sensitive material first. It adds no session, source, execution or editing permissions. Session permissions already granted to the app remain in effect. For a reader, leave session metadata, conversations, control and events off when connecting the app.

Work uses the existing external MCP endpoint at `/mcp/external/hennery`. Refresh the tool list after changing consent. Projects appear once they have a runner or ticket. A local directory needs no Git remote. The client cannot choose a folder. A runner host, folder or agent change withdraws that project's access. A concurrency change keeps the same project ID and permission.

| Read tool | Arguments |
|---|---|
| `work_capabilities` | None. Returns allowed project IDs, names, hats, limits and grant expiry. |
| `work_list_tickets` | `project_id`, optional `after` or exact `external_key` |
| `work_get_ticket` | `project_id`, `ticket_id`, optional `after` for criteria and reported evidence |
| `work_list_attempts` | `project_id`, `ticket_id`, optional `before` for older generations |
| `work_list_proposals` | `project_id`, optional `after` |
| `work_proposal_get` | `project_id`, `proposal_id`. Returns the kind and decision state without the proposed configuration. |

Read `structuredContent.data`. Pages accept `limit` from 1 to 50, default 25. Pass `next_cursor` unchanged into the same read until null. Pages reflect live state. Cursors expire after 15 minutes. A revised ticket invalidates its criteria cursor. Restart pagination after an invalid cursor. A scope mismatch returns `not_found`.

Search **Find tickets** by import key even when the title has no key. The board and ticket execution panel use the same `projection` as client summaries. `task_state` describes the commitment, `execution_state` describes current activity and `phase` records the latest attempt. Read `primary_reason` for the cause, `next_check` for a known due time and `host_ready` for the runner connection at sampling time. A null launch confirmation means evidence is unavailable. A stopped attempt is insufficient evidence of task completion. This version supports polling. Intake, commands and Work subscriptions for external clients remain planned.
