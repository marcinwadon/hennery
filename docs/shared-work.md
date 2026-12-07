# Resume shared work on another host

Use the project's authorized Work MCP connection for current task state. An
explicit repository binding resolves to a stable project UUID. Give the
incoming session that UUID and the task reference. The incoming session can
read the task's current checkpoint with `work_resume` and past entries with
`work_history`, even when the checkout that produced them is unavailable.

The service needs to run independently of the machines that do the work.
Mount the project's scoped connection on each intended Hennery host and hat.
Each incoming writing session opens its own actor. Use the same project UUID
across checkouts and provision each SSH or HTTPS repository spelling used by
clients. Access failures should be surfaced in the task workflow. Retain the
legacy local store for deliberate historical inspection and verify any import
before relying on its shared archive.

## Save a checkpoint

Save the following in the shared task before changing hosts, even if a
review, build, or decision is still pending.

- Current status, completed work, remaining work, and the agreed decisions
  that affect the next step.
- Evidence that the next host can open, such as a test command and result,
  a CI run, a PR, or an approved private artifact link and immutable revision.
- The repository remote and branch or PR, with the full commit SHA. When
  handing off code via Git, verify the expected commit can actually be fetched
  from the named remote or PR. For a branch at that exact commit,
  `git ls-remote --exit-code <authorized-remote> refs/heads/<branch>` should
  return the recorded SHA.
- Any blocker, including changes still confined to the original checkout, and
  the first concrete action the new owner should take. Share unfinished files
  only through an authorized project remote or private artifact destination.
  If that is unavailable, state which part of the task depends on them.

Keep task-specific decisions in the shared checkpoint. Put durable repository
decisions in the project's approved documentation and link them in the task.
A local note, transcript path, or branch name can add provenance. Verify the
task still makes sense if the incoming session cannot open any of them.

For a planned transfer, verify the recipient can read the project and has its
own actor, then checkpoint and hand off the claim. If the owner has already
gone offline, read its retained claim and checkpoint first. Use explicit
recovery only with the project's recovery permission, the observed version and
claim, and a reason. Read the resulting ownership before resuming writes.

## Verify recovery

Use a synthetic task in an isolated test project on a service independent of
the source host. From host A, checkpoint a decision, blocker, test result and
next action, along with a retrievable test revision. Disconnect the writer.
From host B, start with only the project UUID and task reference. Read the
checkpoint, fetch the exact revision in a fresh checkout, verify the original
claim still holds, and explicitly recover with an authorized actor. Confirm
that host B can update the task and that host A's former claim cannot. Record
whether the source host was powered off or only the writer disconnected.
