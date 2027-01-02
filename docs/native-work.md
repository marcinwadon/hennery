# Running work across sessions

Open **Work** in a hat to see its tickets. Enter a task name, ticket key, PR number or plain instructions in **Quick request** and choose **Add to Work**. Work saves the full request and opens the ticket. An enabled project runner can pick it up, look up its source and work to verified delivery. By default, submitting a PR through Quick request authorizes addressing review feedback, fixing CI and merging once required approvals and checks are current and conversations are resolved. Include narrower instructions such as “review only” when you want a different finish. Repository protections apply. With execution disabled the ticket stays queued. Use **New ticket** for a description, acceptance criteria, steps, labels or a milestone. A step is a checklist entry. A child has its own ticket, attempts, criteria and history. Use a dependency when one ticket needs a separate ticket's result.

## Delegate linked work

Use **Work → Delegate linked work** to select a single external task. Confirm the hat and project, enter the URL and describe the local task, scope and completion criterion. A new task starts **paused**, even under an enabled runner. Repeating the delegation opens the same ticket unchanged. Existing discovery rules and Quick request keep their own behaviour. Do not enable a discovery rule just to read one issue.

- For a **GitHub** issue or pull request select a connected host whose default hat matches this project. **Read once and delegate** uses the host's GitHub CLI identity for that one object. No token is copied into Work. A missing observer, an incomplete result or another steward can prevent delegation. An issue URL for a pull request resolves to the pull request.
- For a **Jira Cloud** link use `https://example.atlassian.net/browse/LAB-7`. Hennery keeps the site and key unverified. It makes no Jira request. Enter the requirements you are authorised to share in the local task. No sprint or business lifecycle is imported.

The ticket's **External source** section separates external state from local progress. **Read once via …** authorises a fresh check on the original observer. The dashboard reads saved facts. After 15 minutes or a failed check it marks observations stale. On failure it keeps the last complete read and reports the failed attempt. Use **Compare source and local scope** to compare the original and current local requirements with both external snapshots. Review changed scope, assignees, closure or a new head before starting work. A check never changes the task, releases a dependency or resumes an attempt.

The local title, scope, criterion and source reference are ticket data. Keep sensitive information out of those fields. Raw GitHub snapshots are reserved for operator review. Treat the displayed source text as untrusted. A green rollup is informational. A head check covers the PR only. Linked tickets stay out of **Verified outcomes** until their full criteria can be independently attested. Starting work separately uses the existing project runner with its actual credentials. This intake grants no execution, writeback, merge or deployment permission.

### Check a package version

Open the **External source** section of a paused GitHub pull request delegated above. Use **Package version check** when you need to verify the literal version in the root `package.json`. Check the task, selected host and head. Enter the expected version, for example `1.2.3`, and choose **Verify package version once**. This authorises a single read-only check by the original host using its GitHub CLI identity, including a final check of the PR. You may need to confirm your operator session. No agent starts and no package script runs.

**Inspect proof** shows the result, commit, observed base, tree, blob, file digest and contract binding. A match proves only this comparison. The ticket stays paused, with its broader acceptance criterion unchanged. A different file, a GitHub issue or a Jira link cannot use this check. A missing file, a symlink, an invalid manifest or a read failure yields no evidence.

The receipt is valid for at most five minutes and never beyond the original observation. A new source read or ticket version invalidates it. If the host or provider is unavailable, check the reason and try again manually after recovery. **Revoke check** invalidates the result, including one still in flight. Reads already sent to the host can finish. A new check requires fresh consent and supersedes the last one.

### Choose the start path

| Case | Ready today | Separate authority or future work |
|---|---|---|
| Native ticket | In a trusted native session with the project binding and an authenticated operator turn use `work_run_ticket`. A connected client with separate **Allow manual Work runs** can request a targeted native start using the exact project, binding, capability, runner and ticket versions. | Read, import and ordinary answers never authorise start. The connected-client request requires immediate admission. Operator **Run now** can queue while offline. |
| Jira Cloud task | Delegate one link, describe the outcome and repositories, review the paused ticket and choose **Run now** as operator. The worker can use the configured session across repositories, link the resulting PR and wait for CI. | `jira.link_only` means unverified. No Jira account, API read, issue update, automatic sprint import or inferred approval. A secondary PR link does not opt into finish checks. |
| GitHub pull request | Delegate its exact pull URL and optionally select **Require passing CI and approval on the exact PR head**. Start the paused ticket separately. | Connected client starts exclude linked intake. PR verification supplies no merge, deploy, manual GO or writeback rights. |

### Require an independent PR check

**Delegate with finish checks** authorises one fixed read on the original observer at each worker finish, for up to 24 hours and the first 12 attempt generations. This option starts off. It only applies to a new GitHub pull request delegation. A duplicate cannot add or renew it. **Revoke finish reads** stops further automatic reads and prevents acceptance of an in-flight reply. Withdrawal and expiry leave the requirement in place. Review the work as operator if automatic verification is no longer available. Existing one-read delegations keep their original consent.

The worker supplies `observed_head` with `work_report` outcome `done` and evidence for the task criterion. The collector reads the PR independently. It requires the same open, non-draft PR, the exact commit, a successful nonempty rollup with every returned context successful, GitHub approval, current-head writer approvals and all threads resolved. Each connection is bounded to 50 entries. Missing or partial coverage, skipped checks, a different head or an old approval cannot pass. A failed verification returns a wait or a budget question. Re-read the returned status before announcing completion. A lost probe consumes its reservation. An expired or revoked permit rejects completion.

**Activity** records the check as of that attempt. The evidence digest identifies the inputs. A newer push can invalidate that observation. No mergeability or protection guarantee follows from it. Task criteria and provider checks are separate. A worker's own delivery alone never enters **Verified outcomes**. Manual source refresh shows the latest independently observed PR facts without completing a task.

## Review a native project plan

Open **Work → Projects**, choose the exact hat and project and select **Review plan**. Ask the planning conversation for a schema 1 JSON document with stable keys. Paste it into **Plan JSON**, then select **Preview changes**. Keep the document under 64 KiB and at most 128 rows. Exclude credentials and private logs.

```json
{
  "schema": 1,
  "project": "Lab",
  "tickets": [
    {"external_key": "SIM", "title": "Build simulator", "milestone": "Offline", "resources": ["simulator"], "criteria": [{"text": "Record test output"}]},
    {"external_key": "GO", "title": "Inspect the bench", "manual_gate": true, "dependencies": [{"key": "SIM"}]},
    {"external_key": "DEVICE", "title": "Measure response", "resources": ["device"], "dependencies": [{"key": "GO"}]}
  ]
}
```

Check the destination, prerequisites and milestones. To edit an existing paused task, include its displayed `expected_version` and **all** desired fields for that key. Missing optional fields revert to defaults. Omitting an entire key preserves that ticket. Edited criteria lose their prior evidence. Review the changes, confirm edits and choose **Apply N paused**. Changes apply together. Every affected task stays paused even with automatic start enabled. Review again after ten minutes or if the project changed.

For manual work choose **Run now** on an eligible ticket. Approve a manual GO in the inbox only after checking its requirements. See [plan review limits and version checks](plans/2027-01-02-work-plan-review.md).

### Run a bounded software plan

**Autopilot starts off in every project.** Applying the example above creates three paused tasks. Only SIM can enter a separate autopilot review. GO and DEVICE stay outside the run, even after you approve GO.

1. In **Projects** open the same hat and project and choose **Autopilot · Off**. This requires an enabled runner. Review the existing queue before enabling a runner because that setting can start other queued work.
2. Check the host, folder, agent, scope, criteria and dependencies. Only untouched additions from the latest applied revision with criteria and explicit `offline`, `checkout` or `simulator` labels qualify. Every prerequisite must be in the same selection. Existing imports, edits, linked tasks, hardware and gate descendants stay out. Use manual starts for other work.
3. Choose 1–64 total attempts, a delay of 0–60 minutes and a window of 1–240 minutes. Confirm the displayed selection and choose **Enable autopilot for this plan** within five minutes. This authorizes one run for that revision. Retries and resumed workers each consume another attempt. The last admitted attempt can finish within the window.
4. Check the reservation count and reason on the project. Open **Inbox** for decisions. A blocked member holds further starts until resolved within the remaining budget. Offline hosts can reconnect within the window. Missed windows expire.
5. **Stop autopilot** closes admission and withdraws active assignments. Wait for the reservation count to reach zero before reusing a folder. Expiry, runner disablement, policy changes, a newer applied plan or changing the approved scope also end the run. Review remaining tasks for a one-off operator **Run now**. An external run grant cannot restart a former plan member.

One project uses its configured checkout serially. Different folders can run together within Work limits. Sessions retain configured permissions, including Full Access and cross-repository access. Resource labels guide the scheduler. They provide no runtime isolation or additional authority for hardware, external changes, merge or deployment. See [reservation and recovery details](plans/2027-01-02-work-autopilot.md).

### Drain Work for maintenance

Open **Work → Work queue** to see queue counts across all hats and projects. Review the counts, confirm and choose **Drain Work**. This prevents new Work launches, including manual and connected-client starts. Other sessions continue. Already issued turns can finish. Reservations awaiting an initial prompt are paused and any associated plan closes. Stop active plans separately to cancel their remaining work.

Wait for **Work drained**. Check any unconfirmed stop on the ticket and verify uncertain effects before continuing. The interlock survives collector restart. Recheck the counts after maintenance. **Resume Work admission** can start queued tasks and eligible tasks in unexpired plans immediately. Review paused tasks separately.

Only versions supporting this interlock can enforce the gate. See the [D4 rollout and rollback checklist](plans/2027-01-02-work-drain.md) before the first upgrade or a downgrade.

## My Work and Inbox

Choose **All hats** for an operator overview or restrict the rail to one hat. **Projects** separates equally named projects by hat. Open a project to see completion, milestones, source references and local execution. A linked item keeps its business status outside Work. Check the source timestamp in the ticket before relying on an observation. An unverified link carries no live status. No sprint or remote backlog is loaded by the dashboard.

Search **Find tickets** by title, import key, URL or ticket ID. **Active**, **Changed** and **Archive** retain the existing review workflow. A task appears in one group. **Ready to run** means queued for admission under the current runner. **Running** includes assignment and stopping. Passive waits, capacity and undelivered answers go to **Awaiting external**. **Verified outcomes** requires a recorded delivery and matching evidence. Inspect results in detail for live access, artifacts and legacy records. **Other tasks** includes paused tasks and unmet dependencies. On a phone use **Back to Work** to return to the same filters.

The execution timeline distinguishes the task from its attempt. Last worker progress comes from a worker report that changed the next action, criteria, steps or result. A connection check does not move it. **Activity** shows the last 100 attempts, requested and observed runtime settings when available, checkpoints, session links and ticket history. Inspect the criteria beside the recorded result. An unknown runtime or missing proof stays unknown.

Open **Inbox** and check the hat, project and risk. Only a live session request, a pending settings proposal, a worker question or a manual gate ready for review enters this view. Routine checks never require acknowledgement. Stop verification and uncertain effects have their own recovery controls in **Needs you**.

- A permission opens the exact pending request in the owning session. An answer already queued for delivery needs no second click.
- A settings proposal shows its requesting session and the current and proposed fields. Apply or dismiss one proposal. Use the session for an existing grouped approval.
- A worker answer returns the ticket to its existing queue. The scheduler still checks runner authority and admission conditions.
- **Approve GO** requires a manual verification note. Inspect each prerequisite first. **Keep paused** records that choice and leaves the gate open for a later review. Reopening an approved gate invalidates dependent completion and blocks admission until fresh evidence is recorded.

If a worker stopped after asking whether an imported ticket may proceed, open **Inbox → Question**. Review the current ticket, version and scope. Use **Send and continue** for an ordinary clarification, or [delegate ordinary Work answers](work-answers.md). A paused import describes initial admission. Each other paused ticket still needs an explicit start. See the [historical pause regression](plans/2027-01-01-work-execution.md#field-regression--historical-pause-after-an-authorised-start).

The review expires in five minutes. Confirm your operator identity when prompted. After a conflict, expiry or uncertain response, read the current ticket or proposal again. A new review requires a new choice. An unavailable hat is shown separately. A temporary read failure leaves the last successful list marked stale. Refresh before acting. **Load more** extends a partial list. Check the destination hat and project before using Quick request.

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
For an exact import-key lookup, pass `external_key` and omit `after`. The
response includes at most one matching ticket and its full acceptance criteria.
`work_list_attempts` takes the same project and revision plus `ticket_id`,
optional `limit` and `before` (pass its numeric `next_cursor`).
It returns only attempts for that project's ticket and flags manual attempts. Reads require the same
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

### Start one ticket manually

Open a paused or queued ticket and select **Run now** on the card or in
**More actions**. The project still needs a configured host, folder and agent.
With **Start work automatically** off, only explicitly requested tickets run.
**Resume** and **Queue the next round** put a ticket in the regular queue.
A manual GO gate requires its own approval.

Hennery queues the manual request if the host is offline or the project is
at capacity. Manual requests share the project's concurrency limit and are
selected in request order ahead of automatic work. An unresolved dependency
or external effect must be addressed before requesting execution. A ticket
edit or changes to the runner's host, folder, agent or runtime settings void
a queued manual request. Review the current state before requesting it again.

Each request authorizes one attempt with the project's approved runtime
settings. Turning autostart off leaves the manual attempt running. Use
**Stop** to pause the ticket and stop its attempt or withdraw its queued
request. The existing stop fence applies before any replacement attempt.
With autostart off, retry a failed manual attempt with a new **Run now**
after resolving any blocker.

The browser sends `POST /api/hats/{hat}/work/tickets/{id}/run` with
`expected_version`, `runner_revision` and `request_key`. The current
request state and generation are available on the ticket's `execution` read.
Native Work MCP exposes the same operation as `work_run_ticket` with
`project`, `expected_runner_revision`, `ticket_id`, `expected_version` and
`request_key`. It requires the same scoped session binding and an authenticated
open operator turn as import. A repeat with the same key and payload
returns the original receipt. Use `work_list_attempts` to see the generation
and whether the attempt was started manually.

### Follow CI, review and transient failures

Select a trusted project, host and agent in **Project rules**. The worker keeps the session's configured access to other repositories. Codex Full Access can reach files, credentials and the network available to that user. Use it only when you trust the agent and the inputs it handles. Work cannot restrict shell commands in this mode. Full Access grants no Work approval, client access, manual GO, merge, deployment or writeback rights. Keep those permissions explicit in the assignment. A linked intake starts paused. Use **Run now** to start it after reviewing the scope and source.

An assigned worker can link a GitHub pull request with `work_link_source`, read `work_current` and call `work_report` with the current ticket version and a new request key. For example, a synthetic worker waiting for CI might report

```json
{
  "request_key": "check-42-1",
  "expected_version": 7,
  "outcome": "wait",
  "wait_reason": "ci",
  "wait_source": "https://github.com/fake/widget/pull/42",
  "observed_head": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "note": "Tests are queued. Verify the current head before repairing a failure."
}
```

| Reason | Required input | Initial timer |
|---|---|---|
| `ci` | Linked GitHub PR URL and observed 40-character lowercase commit ID | 60 seconds |
| `review` | Same as CI | 5 minutes |
| `network` | Omit source or use `timer`, omit head | 30 seconds |
| `provider_limit` | Same as network | 5 minutes |

The timer doubles on each consecutive attempt waiting for the same reason, source and head, up to 30 minutes. Use a later `next_check` in Unix seconds for a known reset time. An existing observation rule can wake a PR wait early on a source change. Linking alone installs no rule. A timer-only wait cannot wake from a source change. Untyped waits still require a future `next_check`. After six consecutive rechecks the next identical wait opens one ordinary question in **Needs you**. A changed condition or an intervening attempt without that feedback starts a new sequence. A separate limit counts every generation of the same ticket, including earlier starts, failures, operator starts, ordinary answers that lead to a new attempt and changes of reason or head. After 12 generations, automatic assignment pauses the ticket and connected-client start returns `work_outcome_budget`. Review the work and use operator **Run now** for one further attempt at a time. This does not reset the count, waive blockers or extend finish-read consent. This is an attempt limit. It does not bound tokens, time or the cost of a single session.

**Start work automatically** allows the queue to dispatch another eligible attempt after a wake. With this setting off, the ticket returns to the queue and needs another **Run now**. An open GO, unresolved effect or unconfirmed stop still blocks dispatch. Pausing stops automatic continuation. **Activity** records the reason, timer and worker-reported head. A successor reads the prior checkpoint, actual runtime and compact `source_snapshot` in `work_current`, checks live feedback, repairs in-scope failures and records fresh evidence. The snapshot describes cached source facts and freshness. A Jira link remains unverified. A reported commit is a hint for the live check. Work does not independently verify CI, review or a repair from this report.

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
From the same active session, pass the returned ID to
`work_config_status({"proposal_id": "..."})` to read `pending`, `accepted`
or `dismissed`. Status reads require the session's current Work grant. They
remain available between turns and return decision metadata.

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

The [external client access plan](plans/2027-01-01-native-work-client-access.md)
covers project consent, approval handoffs and additional readback.

## Follow an assignment

The ticket links to its attempts. If a session ends before reporting completion, the collector reconciles the recorded session state with the assignment. A successor reads the ticket and its checkpoints. If the worker has recorded the start of an external action whose outcome is unknown, the ticket asks for verification before retry. Use **Needs you** to answer questions. If a ticket asks again and the displayed previous answer still applies, choose **Resume with previous answer**. Hennery records which answer you reused and queues the ticket again. Pausing the ticket or disabling a project runner suspends new execution. Keep the collector and a compatible host available for automatic progress.

A waiting ticket records its condition and next check. A source change can wake it earlier. Ticket completion requires a result and evidence for the acceptance criteria. Open the result history to inspect the delivered text, an immutable session artifact revision or an external link. For an external result, record when its availability was confirmed. Later checks can mark a result unavailable, lost or expired. You can reopen a ticket for a correction and see the original delivery in its history.

## Steer or remove a ticket

Use **Instructions for the next round** on an open ticket to direct the worker without pausing it. **Add to next round** appends to the current instructions; **Replace instructions** supersedes all earlier ones. The next session receives them with the ticket and follows them over earlier next steps and checkpoints. A session that is already working picks them up at its next report. For a waiting or paused ticket, select **Queue the next round** to queue it immediately. The ticket history keeps every instruction.

**Delete ticket** removes a ticket with its history, checkpoints and instructions. It is refused while a session is working on the ticket, or while child tickets or dependencies refer to it. A Work rule does not recreate a ticket for a source object whose ticket was deleted. Linking that object to a ticket again resumes tracking.

An explicitly authorised session or connected app can answer an ordinary
ticket question. See [delegate ordinary Work answers](work-answers.md) for the
operator controls and native MCP workflow.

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

The runner directory is a shared starting directory. Record each branch and path to help a successor resume. A separate worktree is optional and useful for concurrent edits. Set concurrency to one for tools that require exclusive access to a shared resource.

The collector reconciles execution every five seconds. Source checks are normally scheduled two minutes apart. Concurrent scans, provider rate limits and outages can extend this interval. Use the timestamps and coverage shown on the rule to determine what Hennery has actually observed.

## Let a connected app follow one project

In **Settings → Connected apps**, find the connection and expand **Work projects**. Check the connection ID, hat, project name and project ID. Choose **Allow read access** for each project you want that client to follow. This uses operator step-up authentication. Choose **Remove access** to withdraw just that project's read permission. Revoking the connection withdraws all its access.

Existing connections start with no Work projects. Even an all-hats connection needs a separate choice for each project. Project consent applies to the project's current and future tickets, including their titles, criteria and recorded evidence. Check those fields for sensitive material first. It adds no session, source, execution or editing permissions. Session permissions already granted to the app remain in effect. For a reader, leave session metadata, conversations, control and events off when connecting the app.

Work uses the existing external MCP endpoint at `/mcp/external/hennery`. Refresh the tool list after changing consent. Projects appear once they have a runner or ticket. A local directory needs no Git remote. The client cannot choose a folder. A runner host, folder or agent change withdraws that project's access. A concurrency change keeps the same project ID and permission.

| Read tool | Arguments |
|---|---|
| `work_capabilities` | None. Returns allowed project IDs, names, hats, limits and grant expiry. |
| `work_list_tickets` | `project_id`, optional `after` or exact `external_key` |
| `work_get_ticket` | `project_id`, `ticket_id`, optional `after` for criteria and reported evidence. Includes prerequisite IDs, status and import keys within the granted project. |
| `work_list_attempts` | `project_id`, `ticket_id`, optional `before` for older generations |
| `work_list_proposals` | `project_id`, optional `after` |
| `work_proposal_get` | `project_id`, `proposal_id`. Returns the kind and decision state without the proposed configuration. |

Read `structuredContent.data`. Pages accept `limit` from 1 to 50, default 25. Pass `next_cursor` unchanged into the same read until null. Pages reflect live state. Cursors expire after 15 minutes. A revised ticket invalidates its criteria cursor. Restart pagination after an invalid cursor. A scope mismatch returns `not_found`.

Search **Find tickets** by import key even when the title has no key. The board and ticket execution panel use the same `projection` as client summaries. `task_state` describes the commitment, `execution_state` describes current activity and `phase` records the latest attempt. Read `primary_reason` for the cause, `next_check` for a known due time and `host_ready` for the runner connection at sampling time. A null launch confirmation means evidence is unavailable. A stopped attempt is insufficient evidence of task completion. Clients can also follow durable changes as described below.

### Grant paused intake, edits or change notifications

After granting read access, expand **Work projects** on that same connection. Each permission is independent and initially off. Check the client, hat, project and ID before granting access. Removing a permission leaves the other choices in place. Removing read access withdraws all of the extra permissions. New grants receive fresh IDs. A stale settings form returns HTTP 409. Reload before trying again.

| Button | Permission key | What the client can do |
|---|---|---|
| Allow paused intake | `intake` | Use `work_create_ticket(fields)` or `work_import(tickets)` to add paused work with stable keys, dependencies and optional manual gates. |
| Allow next-step edits | `edit` | Use `work_edit_ticket(ticket_id, expected_version, patch)` to change only `next_action` (1–2048 UTF-8 bytes) on a paused ticket without attempts or a manual gate. |
| Allow change feed | `events` | Poll `work_changes(project_id, after, limit?)` for changes since a snapshot. No callback address or session event permission is involved. |
| Allow ordinary Work answers | `answer` | Read and answer the current ordinary question under its exact ticket version and attempt generation. |
| Allow manual Work runs | `run` | Start one selected eligible paused or queued ticket with the project's configured runner. |

GO, authority changes, privileged approvals and runner configuration retain their operator controls. Ticket history identifies connected app changes by client and operation ID.

For `work_run_ticket`, use the `run` capability and binding from `work_capabilities`, the current runner revision, the exact ticket ID and version, and a stable request key. The runner must be online and in the connected app's authorized host and folder scope. Tickets created through operator linked intake retain their separate source contract. The request reserves one attempt and returns its generation. If the runner cannot admit it now, the request leaves the ticket unchanged. Resolve the blocker, then retry with the same key and payload. Read `work_list_attempts` for progress. Removing permission before worker handoff prevents the queued handoff. A turn that has already started retains its existing Work scope.

Refresh `tools/list` after a change. A tool can be available in just one project. Use the exact row from `work_capabilities().projects` for every command. Read is common to all returned projects. Extra grants appear in that row's `permissions` object. Copy the relevant ID to `capability_id`, copy `binding` unchanged, and pass `runner_revision` as `expected_runner_revision` (zero if there is no runner). For edits use the current `projection.ticket_version`. Never supply a path, operator identity or session. For example, these arguments to `work_import` create a simulator and a dependent gate.

```json
{
  "project_id": "<project_id>",
  "binding": "<binding>",
  "expected_runner_revision": 1,
  "capability_id": "<permissions.intake>",
  "request_key": "simulators-v1",
  "tickets": [
    {"external_key": "SIM-1", "title": "Check simulator", "criteria": [{"text": "Smoke tests pass"}]},
    {"external_key": "GO-1", "title": "Review simulator evidence", "manual_gate": true,
     "dependencies": [{"key": "SIM-1"}]}
  ]
}
```

For a single create replace `tickets` with `fields` containing one such object. For an edit use the edit ID, a fresh key, `ticket_id`, `expected_version` and e.g. `"patch": {"next_action": "Check the simulator fixture"}`. Commands share a request-key namespace per client and project. Use 1–160 UTF-8 bytes. Retry a lost response with the same arguments, including array order, key, permission ID and revisions. The server verifies current access before replay. A different payload under a used key returns `request_key_conflict`. Reusing an identical ticket definition under a new request can resolve the existing ID. A deleted key stays retired.

Read `structuredContent.data`. A successful command returns `state: committed`, `operation_id`, `committed_at` and the original `outcome` (including `ticket_ids` and `created` for intake). Retrieve it with `work_operation_get(project_id, operation_id)` while that same permission is live. This records the local transaction only. Get current ticket state separately. The limit is 4096 receipts per client and project. At capacity new keys fail with `operation_limit`. Existing receipts remain replayable. On `stale_revision` refresh capabilities and review the binding. On `stale_version` re-read the ticket before making a new decision. Scope misses return `not_found` or an unavailable tool.

The entire external JSON-RPC request, including its envelope, must fit in 65,536 bytes. HTTP 413 rejects larger requests before execution. The native session import limit of 512 KiB for arguments does not increase that allowance. Both paths accept at most 128 tickets. Staged upload remains unavailable. Do not split one atomic manifest into independent operations to work around the limit.

### Follow project changes

1. Obtain the first unfiltered `work_list_tickets` page and save its `snapshot_cursor` before following ticket pages. Rebuild the local project snapshot, including proposals as needed. Later pages read live data.
2. Call `work_changes` with that first cursor as `after`. Read up to 50 events and persist `next_cursor` only after handling the page. Drain while `has_more` is true. Keep the returned cursor even for an empty page. Poll again on reconnect.
3. Deduplicate by `event_id` within the project, process contiguous `sequence` values and ignore older deliveries. Recover gaps from the last acknowledged cursor. On `resync_required` replace the snapshot and restart from its first watermark. Cursors expire after 15 minutes. The project keeps at most 4096 changes. A new subscription starts at the current watermark.
4. Events are invalidations. Use `ticket_id` or `proposal_id` to refresh an authorised GET. Refresh project summaries on runner or capacity changes. A deleted ticket disappears. A `ready.changed` event asks for a fresh eligibility check. It never authorises execution. An `operation_id` is visible only to the client with the corresponding live command permission.

The feed covers ticket changes, deletion, blocked work, review of completed results, changed prerequisite facts, attempt phases and waits, runner revisions and configuration proposal decisions. It carries no transcripts, checkpoint text, proposal bodies or external credentials. Connection readiness and other transient host evidence still require periodic reads. Existing session events remain separate. This feed adds no outbound Work webhook or launch watchdog. Scheduled worker rechecks run independently of feed delivery.
