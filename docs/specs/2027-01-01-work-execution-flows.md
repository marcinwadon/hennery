# Work execution flows

Proposal v1 · 2027-01-01 · companion to [Work execution](2027-01-01-work-execution.md)

The screens below show the intended end state. Ship each action only with its [delivery slice](../plans/2027-01-01-work-execution.md). All examples are synthetic.

## A morning on a phone

Open My Work. See the one decision that needs a person, inspect the proof and answer. Return to the same filtered position. Ordinary waits stay quiet. A dot means new information. Reading a result clears the dot only for the observed version.

```text
My Work                 [All hats ▾]
[Find ticket, import key or PR     ]
[Inbox 1]   [Projects]   [All tasks]

Needs you                         1
Lab · Device plan       High · GO
Bench test needs a human     [Open]

Ready to run                      2
Lab · SIM-A        Paused · can run
Signal simulator          [Run now]
Lab · SIM-B        Paused · can run
Load simulator            [Run now]

Running                           1
Office · APP-7       Fix empty view
Attempt 2 · tests passed     3m ago

Awaiting external                 2
Office · APP-9         Waiting · CI
2 of 3 checks · recheck in 2m
Lab · TOOLS           Host offline
Reconnect will resume admission

Verified outcomes                 1
Office · APP-5         4/4 criteria
PR ready · issue still open  [Proof]
```

These rows are independent examples from several milestones. One ticket appears in one primary section. Prioritise actionable decisions, then active execution, then external waits or future admission, then runnable work and verified outcomes. Stopping shows under Running until verification is needed. A paused task appears in Ready only if manual start is eligible and enabled for the viewer. For queued work show whether automatic admission is enabled. Never show Run now twice for a pending intent. Use All tasks for drafts, non-runnable paused items, cancelled tickets, legacy results, blocked dependencies and archives. Show their counts and filter links on the project. Separate inaccessible projects from empty results. Keep last successful read labelled stale on disconnect and disable stale writes.

The operator can aggregate hats. Show hat and project on every row and pin actions to the selected ticket's hat. New intake from All requires a visible destination. Grant-bound clients see only their own inventory. Changing hats clears the selected detail, query cache, suggestions, optimistic actions and event subscription.

## Two project pages

```text
Lab / Device plan            Native
Phase 1   Simulation          0 / 2
SIM-A and SIM-B can start together
Phase 2   Offline checks     0 / 29
Needs both simulators
Phase 3   Bench GO            0 / 1
Human test after simulation
Phase 4   Device work        0 / 10
Excluded until GO and a new scope
[Plan] [Queue] [Runner and policy]

Office / Web               External
3 delegated · 1 waiting · 1 verified
[Delegate issue or PR] [Connections]
APP-7   In progress · source 4m ago
Work    Running · attempt 2    [Open]
APP-9   Link only · unverified
Work    Checking PR · CI pending
[Show linked objects] [Policy]
```

External intake first shows identity, account scope, existing steward, last observation and the proposed finish. Choose one object and confirm delegation once, or use an already scoped intake command. A duplicate opens existing work if permitted. Link-only intake says which details were supplied manually. No sprint list or source transition button without capability.

## Execution detail and one decision inbox

```text
‹ My Work       Office / Web · APP-7
Source  In progress · observed 4m ago
Outcome PR ready for review    [Scope]
Local   Accepted · waiting for CI
Next    Check lint on head abc in 2m
Last progress  Tests passed · 10:32

Proof on abc                   2 / 3
✓ Empty state     component test [Log]
✓ PR opened       draft removed [PR]
… Checks          lint pending  [CI]

Attempts
2  worker A · model X confirmed
   Review fixed · parked       [Logs]
1  startup failed · config     [Why]
Activity                         [All]
10:32  Tests passed on abc
10:20  Review requested empty state
10:07  PR opened
[Stop continuation]       [More ▾]
```

Show raw phase, trigger, launch error, branch and last checkpoint on expansion. Separate last meaningful progress from last scan and heartbeat. Logs open the exact authorised session or a scoped evidence artifact. Show unavailable when purged or denied. A Work grant alone never opens session history. A changed head invalidates green checks. A failed result access check offers recovery on the closed ticket.

```text
Inbox          [Project ▾] [Risk ▾]
Lab / Device plan       High · 1
GO · bench test        expires 17:00
Both simulations passed. Device test
has no operator evidence.
Recommended  Run the bench test now
[Procedure] [Simulation proof]
[Record result                    ]
[Approve GO] [Keep paused]

Office / Web              Scope · 1
APP-7  Requirement changed
Was   Empty results only
Now   Also remove saved preferences
Risk  Existing users lose settings
Recommend  Keep the original scope
[Compare source] [Keep scope]
[Revise contract] [Stop]
```

Each row states the decision, cause, consequence, recommendation, actor, exact scope and next action. Sort high risk then earliest expiry then oldest, grouped by project. Deduplicate by decision ID and revision. No bulk GO. A privileged proposal opens a full diff, requester, expiry and fresh authentication. Show the resulting receipt to both parties. Expired or stale items reload without replaying the submitted choice. Keeping paused grants nothing. A scope answer can resume within existing rights only. A runtime permission opens the live pending request. Never replace it with a ticket comment. Notifications link to this same decision and contain no source body.

## From conversation to bounded execution

```text
Lab / Device plan      Preview v12
42 added · 0 changed · 0 conflicts
[Changes] [Dependencies] [List]
SIM-A   ─┬→ OFF-01 … OFF-29
SIM-B   ─┘  each requires A and B
A + B ───→ GO (human) → DEV-01 … 10
[Inspect criteria] [Apply 42 paused]

Plan v13               Run preview
Only offline work · no devices
2 now · 29 after A+B · 11 excluded
Project 2 · host 2 · global 4
Max 31 tasks · 40 attempts · 4 hours
Stop at human boundary per path
[Review scope] [Start bounded run]
[Stop new starts] [Stop and cancel]
```

1. The conversation emits one manifest with stable keys, milestone, criteria, gate flag, resource tags and dependency keys. Treat text as data. Preview runs the same normalisation and validation as apply. Show additions, unchanged, field/edge diffs, missing references, cycles with path, exclusions and collisions by key. Omitted rows stay. No implicit deletion. Start with create/identical only. Changed definitions block the batch until revised or explicit update support ships.
2. Persist a scoped, expiring preview with canonical digest, schema version, plan revision, policy and binding revisions, affected ticket and referenced dependency versions. Include all displayed fields and proposed edges in the digest. Reject duplicate keys, aliases to the same edge, foreign references and cycles over the resulting graph including existing relationships. Apply once with compare-and-swap inside an immediate transaction. Recompute the diff before committing, including keys that were absent. On concurrent edit return stale with fresh preview action and zero changes. Increment plan revision once per material batch. Preserve original import digests and receipts. Later explicit edits use ticket versions and a separate plan revision history.
3. Applying creates no launch authority. Reopen the plan to see the next eligible frontier. List mode always explains blocking edges. Graph is optional. A bounded run freezes selection, exclusions, contract revisions, resource needs, maximum starts, budgets and expiry. Reject unknown resource classes for offline-only execution. Excluded prerequisites stay excluded. Scheduler checks each frontier against live edges and policy. Changes to scope suspend affected paths. Expected completion updates may advance the frontier without reauthorising the whole plan.
4. In the example the operator and agent agree on a plan of 42 rows. Both simulator tasks run first if capacity permits. Only after both pass can 29 offline tasks compete for slots. The human GO becomes actionable after the simulators. Other independent safe paths may drain. The gate never launches. Ten device tasks remain excluded even after GO. An operator must supply physical proof and separately authorise any newly eligible device work. The sample distribution is a test fixture, not an inventory of a real project.

| Control | Authority and stopping rule |
|---|---|
| Run now | One eligible ticket, one attempt, even with autostart off. A changed ticket or binding voids pending intent. |
| Queue / Resume | Existing normal queue under project autostart. No promise of a launch when disabled. |
| Schedule | Future one-ticket intent with earliest time, timezone displayed, expiry and same revision checks. Missed expired window does nothing. |
| Follow outcome | Explicit single-ticket continuation budget through CI/review until verified, paused, expired or stopped. |
| Bounded plan | Same continuation policy over the reviewed set only. No global setting change. Stop new starts drains active work within existing limits. Stop and cancel also fences active generations. Neither mode releases excluded work to the ordinary queue. |

## Policy examples

**Team web project, external.** A user delegates one issue with acceptance text. If a Jira adapter is absent, show the key and supplied snapshot as unverified. With a separately authorised GitHub connection follow the resulting PR. Permit frontend edits, isolated tests, branch updates, PR creation and up to two repair rounds within four hours. Allow CI and review fixes, including straightforward conflicts inside approved files. Require a PR ready for review, passing checks on its latest head and no unresolved actionable threads. Await required review when specified. Deny comments, merge, issue edits and deployment. After a failed check, repair, push, discard stale green signals and verify again. Stop at destructive scope changes. No prompt for naming a local helper. No external issue for attempts. The operator chooses a trusted runtime for the web and shared library repositories. Full Access lets the agent inspect both projects. Scope and approval instructions depend on that trust. Unauthorised provider operations remain unavailable through Work. Per-outcome budgets and independent check verification are future controls. Today the operator starts linked work and the project queue can resume scheduled checks.

**Community repository, external.** Resolve one GitHub issue and its existing PR. Observe workflow approval, maintainer review and QA separately. If only a maintainer can approve, show Awaiting external. Never ask the local operator to impersonate the maintainer. Complete at the agreed handoff, even if merge is out of scope.

**Device project, native.** Allow simulated I/O, fixture tests and isolated branches. Deny physical ports, production credentials, deployment, remote publishing and automatic GO. The human records device identity and test result privately. Reopening or revising the gate suspends dependent work and requires new evidence.

## Desktop and accessibility

```text
Hat rail | My Work / project + search | Ticket / Plan                 |
         | Inbox by risk              | Outcome, next action, source  |
         | Ready / Running / Waiting  | Proof | Attempts | Activity   |
         | Verified / All             | Selected decision or diff     |
```

Reuse the current 768px split. On narrow screens each detail is a route with back navigation, preserved filters and scroll. At 360px wrap keys, use a single primary action, put secondary controls in More, keep the focused input above the keyboard and reserve space for bottom actions. No nested horizontal scrolling except an optional graph with equivalent list. Keyboard users can follow every edge, inspect proof, dismiss review and return focus. Announce state changes without stealing focus. Use text plus icons for risk and freshness.
