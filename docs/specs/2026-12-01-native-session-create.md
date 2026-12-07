# Native standalone session creation

The operator requested native MCP creation of ordinary independent sessions.
A coordinating conversation can start a task, while the operator can open and
continue the resulting conversation normally.

## Tools and authority

The existing session-bound `hennery` server adds `session_create` and
`session_create_status`. They require the existing per-hat session-tools
execution grant; enabling peer history or peer messaging alone does not grant
permission to launch an agent. The existing direct-child tools retain their
family restrictions.

`session_create` accepts the same bounded launch arguments as `session_spawn`:
`operation_key`, `cwd`, `brief`, `config` (use `{}` for defaults), and optional
`agent`, `name` and `worktree_base`. It starts on the caller's host, within the caller's hat. Use
`session_capabilities` to discover available runtimes and settings. Explicit
unavailable configuration is refused; omitted settings use the hat and runtime
defaults rather than inheriting the coordinator's selected model or mode.
The canonical path and authority are checked again at transactional allocation.
Both initial discovery and initial attach retain the host workspace-root fence;
the independent scheduling class never grants operator launch authority.

Creation uses a caller-scoped durable retry key, sharing the native mutation
key space. An identical retry returns the original session; changed arguments
conflict. Deleting the target preserves a scrubbed `gone` receipt for identical
retries, preventing accidental recreation. `session_create_status` accepts `operation_key` and returns
`session_id`, operation/turn identifiers and the initial task's delivery state.
It neither acknowledges operator attention nor establishes task completion.
Removing an unstarted initial task from the operator queue cancels its receipt
and visibly fails the unlaunched allocation; a retry cannot create a duplicate.

## Independent lifecycle

The session is allocated without a family row or delegated-child flag. It is
visible and controllable as an ordinary operator session from the beginning.
Closing the creator does not close it, hide its questions, or give the creator
permission to close it or answer its permission requests. Subsequent agent
collaboration uses the separately enabled peer read/send tools.

The initial task is durably queued in the shared independent scheduler. The
worker starts the adapter and confirms its requested configuration before
sending the brief. For new requests, Hennery identifies the recipient as an
independent operator session in a preamble before the quoted peer task. The
creating peer is a collaborator and has no parent role. The typed input origin
remains `Peer`, identifying the creating session without granting operator
approval. The scheduler's historical internal `operator` class grants no
operator authority.

Accepted but undispatched task input is rechecked against the execution grant,
source/target hats, host revocation and purge state before attach and prompt
handoff. Deleting its source scrubs the pending peer task and creation receipt,
while leaving the independent target session. An explicit operator edit becomes
operator input and survives source deletion. Already started sessions retain
their independent lifecycle. A never-started allocation whose source authority
is lost is visibly failed instead of remaining indefinitely in `starting`.

Existing start and active-session limits include independent starts. A shared
per-hat creation budget between real operator turns prevents a newly created
session from renewing the budget by becoming another coordinator. Agent input
cannot reset that budget.

## Verification

Use scratch stores and fake host frames: independent lifecycle and operator
follow-up, unchanged child controls, restart-safe retries and key conflicts,
configuration-before-brief, the delivered role preamble and peer provenance,
revoked execution permission, source deletion and operator-edited input, and
shared creation bounds. Retain native argument/discovery snapshots, peer,
owner-isolation and delegation regressions. Real-agent acceptance remains
operator-owned.
