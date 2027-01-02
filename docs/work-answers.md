# Delegate ordinary Work answers

An ordinary question is a worker's Work request for clarification on its
current ticket. Delegated answers are attributed to the responding principal
and clarify work within the ticket's existing authority. Runtime permission
and elicitation, manual GO, uncertain effects, runner or configuration changes,
and release decisions retain their dedicated operator controls.

## Grant a session or connected app access

- In **Work → Project rules → Work answers from sessions**, choose
  **Manage session access**. Select one eligible same-hat session and an
  expiry, then select **Grant answer access** and complete operator step-up.
  Verify the session ID, host, agent, directory and project in the form.
  The session can answer from a native operator turn. A turn controlled or
  steered by an external client uses that client's own grant instead.
  Choose **Revoke answer access** to withdraw the session's consent.
- In **Settings → Connected apps → Work projects**, grant read access to the
  project, then choose **Allow ordinary Work answers** and complete step-up.
  The extra capability applies to that authenticated connection and project.
  Removing the capability, removing project read access, or revoking the
  connection withdraws it. The connection's expiry also ends its access.

Both grants are fenced by the project's current host, agent and folder binding.
Session grants also bind the responding session's live identity and scope.
Renaming or guessing a session, passing an operator name in tool arguments or
sending a prompt into a session confers no Work authority.

## Read and answer

The session endpoint is `/mcp/builtin/work`. Refresh the tool list after
granting access. Call `work_decision_projects({})` for the authorised
`project_id`. On `/mcp/external/hennery`, use the corresponding project
from `work_capabilities({})` and look for `permissions.answer`.

On either endpoint, call `work_get_question({project_id,ticket_id})`.
It returns the current ordinary question's text, decision ID, ticket version,
attempt generation, expiry and link to Work. A null question means there is no
current ordinary question available through this grant. Only the exact worker
question from the current blocked version can be answered. Existing recent
questions are carried forward when their recorded attempt and ticket history
prove this association.

Call `work_answer` with `project_id`, `ticket_id`, the question's
`decision_id`, `expected_version` (the read's `version`), its
`generation`, a stable `request_key`, and the ordinary `answer` text.
The session endpoint also expects the read's `consent_id`. The external
endpoint expects the project `binding` and the answer grant ID as
`capability_id`. A successful response records the exact question, original
attempt generation and new ticket version. Retry the same key and payload
under the same live consent to retrieve the same receipt. Read again before
answering a changed or already answered question. Ordinary delegated questions
expire after seven days. The operator can still inspect the ticket in Work.

The answer puts that ticket back in the queue. With autostart enabled it can
continue under the configured runner after the prior attempt has stopped.
With autostart disabled the receipt reports `manual_start_required`. The
answer leaves the ticket queued for an explicit **Run now** when that feature
is available. Answering never changes autostart or creates an execution grant.
