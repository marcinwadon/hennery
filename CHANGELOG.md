# Changelog

## Unreleased

## 0.26.0

- Verify the literal root package version of one GitHub pull request at its exact observed head with a one-shot, read-only host check.
- Run trusted cross-repository Work with the saved project runtime. Follow independently verified GitHub checks and review, and bound total attempts. Jira links remain context for paused intake.
- Preview and apply versioned Work plans as paused tickets. An operator can approve a bounded software autopilot run for a reviewed plan. Autopilot starts off in every project.
- Inspect the fleet-wide Work queue and drain admission for maintenance. Running turns can finish. Recover unsent launches without replaying an uncertain effect after collector loss.

## 0.25.0

- Delegate an exact GitHub issue or pull request as paused Work and read its observed state. Jira links can carry context for a paused ticket.
- Keep ordinary Work question tools discoverable when access changes or a native session resumes. Each call checks its current consent and turn origin.
- Tell a worker which ticket and attempt Hennery admitted, so the historical paused-import instruction does not ask it to wait again.
- Let a connected app with separate project consent run one eligible native Work ticket and follow its in-project prerequisites. Manual starts preserve the runner settings.

## 0.24.0

- Run or stop one Work ticket from desktop and mobile Work. Manual starts preserve the project's automatic scheduling setting.
- Read Work execution status and grant project-scoped connected apps access to read, paused intake, limited edits or project changes.
- View work across hats and review current operator decisions in My Work and Inbox.
- Delegate ordinary ticket questions to an authorized session or connected app while retaining operator controls for runtime permissions, GO and settings.

## 0.23.0

- Import a local Work backlog in one operation. Tickets stay paused, dependencies keep their native IDs, and manual GO gates require an operator decision. Project sessions can page through tickets and attempts to verify the result.
- Set a model, permission mode and effort for a project runner. Configured attempts verify the host's available options and wait for matching adapter settings before delivering work.
- Keep the Work project picker above the settings and make all ticket actions reachable from the ticket menu.

## 0.22.0

- Keep Google Workspace MCP connections signed in. Google gives a refresh token only to a consent that asks for offline access, so a Drive, Calendar or Gmail connection stopped an hour after **Connect** and asked to be connected again. Connect now asks Google for offline access and a fresh consent. Connect each existing Google connection once more to get the refresh token. Other vendors are asked exactly as before.
- Say why a vendor refused a connection's credential. When an MCP server answered 401, the connection showed only that it needs signing in again. Its status now adds the vendor's own reason (`error` and `error_description` from its `WWW-Authenticate` challenge, cleaned and cut to 300 characters), and the collector logs it.
- Keep transcript ingestion fast with a long operation history. Every streamed message or thought chunk reconciled all of the owner's delegated operations, so ingestion slowed down as unrelated receipts and settled queue rows piled up and could fall behind the host. Chunks that carry no configuration now skip that reconciliation; updates that carry configuration, control events and reconnects are handled as before.
- Let a session schedule its own later turn. The built-in `hennery_schedule` MCP server gives the agent `session_schedule_turn` (a prompt, in N minutes or at a time), `session_scheduled_turns` and `session_cancel_scheduled_turn`, so "check the PR every 15 minutes until it is ready" needs no one at the keyboard: each entry runs once and the turn it opens decides whether to schedule the next. A hat permits it with **Sessions can schedule their own turns**, off by default; turning it off cancels what waits in the hat. What waits shows above the message box, collapsed to its time and the start of its prompt, with how many scheduled turns ran in a row since your last message, and you can run it now, edit it or cancel it; the session's row and header show the next time, and a turn that ran is marked in the conversation. Your own message neither cancels a scheduled turn nor waits for it. A busy session runs it after the current turn, an offline host once after it returns, an idle-parked session is resumed, and one you parked waits for you. From 1 minute to 30 days ahead, at most five per session; delegated sessions and Work attempts cannot schedule. A scheduled turn notifies only when it fails, and one stopped by a usage limit continues where the hat's **Auto continue** is on.
- Show accounts by host in Settings › Usage. An account is signed in on a host, not in a hat, yet each card listed every hat with the same hosts after it. A card now lists the hosts the account is signed in on, each once, with the hats a session there can get: the host's default hat and those its path rules name. The table below has a group per host, with its hats and a row per agent, so it no longer scrolls sideways however many agents there are. The rail's hat letters and a card's warning name the same hats, so a hat that cannot run on an account's host is no longer named. `GET /api/usage/accounts` gains `hosts`, and an account's `hats` follows it.
- Limit a hat to some hosts. A hat's **Name, colour and folders** page has a new **Hosts** group: all hosts, as before, or selected ones. On any other host the hat cannot be the default or have folders, and its sessions do not start, resume or move there (`hat_not_allowed`); a running session goes on. A host that still uses the hat cannot be left out: the refusal says where it is used (`hat_in_use`). The hat new hosts start with stays on all hosts. A folder no rule covers still gets its host's default hat. API: `PUT /api/hats/{id}/hosts`, `HatItem.allowed_host_ids`.
- Keep the reset time of a continuation scheduled after a usage limit when an external client's prompt behind it goes away. The prompt cleared the time of a schedule you had edited, and of one kept while a resumed session confirms its settings, so once the prompt was withdrawn, failed or lost its access, the schedule went out before the limit had reset. The time is now only passed over while the prompt waits, and holds again when it is gone. The time also holds after the host refuses the schedule as busy: the short delay before the next try no longer takes its place. The prompt still does not wait for the reset, and your own newer message works as before.
- Keep a Grok subagent's late count out of the main loop. A background subagent the host had given up after fifteen minutes without a word (its entry ended unknown) could still end its turn; the host, watching it no longer, took that `turn_completed` for a turn of the root's: outside a prompt it became an uncounted continuation and marked the session's total partial, inside a prompt its id was learnt as the prompt's own, and either way the subagent's tokens, model calls and price were dropped. The host now knows a subagent's frames by the root session's id (and, until the root is known, by the spawns it saw): a late count is the subagent's, where it would have gone in time (not in the counts above between turns, of unknown relation inside a later one, the price with it), it ends no turn, pays no continuation, learns no prompt id and reopens nothing. Tracking stays bounded: one root id beside the limits already in place. No schema change.
- Read a session without waiting for the database's writer. Every page of a session and every stream that resumed took SQLite's write lock, though there was nothing to write once the session's transcript index stood, so a read waited for whatever else was writing (up to five seconds, then failed) and held the other writers up in turn. The lock is now taken only to make the index's first row or to fold events the index lacks, and what another reader or a rebuild did meanwhile is looked at again under it. A page or a resume that a rebuild of the index overtakes while it reads is read again, or told to resync, so it never mixes history from before and after the rebuild. No schema change, and nothing is indexed again.

## 0.21.0

- Continue a turn that an external MCP client started after a usage limit, as the hat's **Auto continue** already does for your own turns. No new setting: the hat's switch and the client's session-control consent permit it, also in hats where the switch is already on. The continuation is an operation of that client, never operator input, and its access is checked again while it waits, when its turn opens and at the handoff; a revoked or expired client, a lost hat or host, a closed session or the switch turned off end it as cancelled with the reason. Turning the switch off cancels these and leaves your own scheduled messages. The client reads it from the operation it sent (`result.continuation` in `operation_get` and `session_wait`) and in `session_queue`, and can withdraw it with `operation_cancel`; you see it in the session's queue with the client's name and can remove it. One stop has at most one continuation, also across a collector restart; a newer message from you or any client replaces it and runs at once; an offline host is waited for; a session that fails to resume ends it as `resume_failed`. Messages between sessions and delegated work are not continued. Before going back to an older collector, turn **Auto continue** off: an older one sends a waiting continuation at once.
- Do not let a client's prompt hold its session for good after a collector restart. A prompt that resumed a parked session kept that resume's request, so a collector that stopped before the prompt was sent took it for one the host may have, and every later prompt of the session waited behind it. A prompt proven unsent now returns to the queue with its text; one already stuck ends as `not_delivered`.
- Update dependencies: tokio 1.55, standardwebhooks 1.4.2, openssl 0.10.83 and the rest of the cargo group; TypeScript 7.1, Vite 8.4.6 and @vitejs/plugin-react 6.4 (jsdom stays at 31.1.0, whose successor Vitest cannot read Blobs from); the CI's Nix installer action 32.1.1.

## 0.20.0

- Keep a subagent's words apart from the root's reply. Grok Build 1.0.116 (ACP v1) streams a background subagent's text, thoughts, tool calls and plan on the root's connection under the subagent's session id and without a message id, and the view read each chunk by its update alone: the subagent's text was spliced into the root's message, its tool call with the root's call id overwrote the root's, its plan replaced the root's, and the host took its title and slash commands for the session's (the collector dropped them, but only when the session's id was known). Over ACP v2 (codex-acp 2.18.0, claude-agent-acp 0.119.2) a subagent's text and tools were already their own entries, but nothing said whose they were, and a subagent's plan replaced the root's there too. The collector now knows a subagent's update by the session's roots (every agent session id a start or resume the collector applied reported, and the current one; a start it did not apply makes no root; with none known, nothing is a subagent's and nothing of the root's is ever hidden), and every reader folds the same marked events: the transcript, the live stream, the resume, the entity seeds, Work, `session_get`, a delegated child's report and status, and a plugin's activity feed. A subagent's entries stay in the conversation, each under a chip naming the subagent (the title of its entry, else "Subagent", numbered when two share one), its text in one run per subagent that never cuts the root's message in two, its tool calls grouped apart from the root's, its plan its own (the Plan panel shows the root's); a subagent's questions are asked as before. Items carry `subagent` (the child's native session id) on a page, the stream and `session_read`; nothing is left out. The session's last message and its time, its unseen mark, its title and its commands are the root's alone: the time is the root's last chunk's wherever it lies, found through the partial index newest first, so a list row reads one row when the root spoke last and a subagent's stream since the root last spoke otherwise (the preview's text comes from the newest 512 events as before, so a longer subagent stream leaves it empty rather than showing the subagent's words as the root's). A root learnt after updates under other ids were stored (a session started before its start was recorded) rebuilds that session's index once and resyncs its streams, so the index, the stream and a page read the same; a stream that reconnects after that rebuild with its old position is told to resync too, and the page it reads then gives it one that resumes (a session's page and stream epoch carries its index's generation); a resume under a new id leaves the index standing. A plugin's excerpt of a turn reads the turn's events alone, never what a message held before the turn (which may be from before the plugin's grant), and items before a session's first turn are named the same by the index and by the stream. A stored entity snapshot from before this change is the subagent's when a subagent's event reads it back; a subagent's terminal with the root's id is its own; any number of subagents leave the fold's window its size, and the fold keeps at most 32 subagents' runs open (the oldest forgotten starts a new message). Two subagents never share a chip, and a long title never hides a chip's number. Stored sessions are read again under the new fold version, newest first, in the background. No schema change.
- Count what a Grok Build turn costs, and what its background subagents are doing. Grok (1.0.116, ACP v1) reports the turn's tokens, models and price in the prompt response's `_meta.usage` and not in `usage`, so a Grok session showed no usage at all; the host now reads it when the adapter has said it is Grok (the flat `_meta.inputTokens`, the last call alone, is never read): the input without its cache, the model rows, the price in USD with whether it is partial, and the count's own precision, so the Usage panel's Last turn says "Grok reported this count as incomplete" when it was, This session sums those turns ("1.2M of it from 2 turns Grok reported as incomplete") and the costs, subagents included ("Priced by Grok, not your bill."), and `session_usage` gets `precision`, `cost`, `incomplete` and `wakes`. A background subagent Grok spawns is an entry in the conversation from its spawn, titled from its description, ending succeeded, failed, cancelled or unknown; while it runs the session reads Background and is not parked, and after fifteen minutes without a word the entry ends unknown and lets the session park, until the next progress reopens it. The turn Grok runs on its own after a subagent wakes it is held the same way until it completes, and its count enters the session's total as the main loop's ("· 1 continuation after a subagent"), never as the subagents'. Grok runs one such turn per subagent and names it after the subagent, so each is counted once and settles its own subagent alone, the session staying Background until the last; a prompt sent meanwhile waits in Grok's queue and both turns count once. A subagent's own turn is counted by the turn it started in, because Grok's count holds the subagents that ended inside the turn and no correction comes: ended in the same turn, "included in the counts above"; ended between turns, "not in the counts above" and added; ended in a later turn or in an incomplete one, no claim. The host passes Grok's rows and never the notification: no output, running text, paths or token lists. No schema migration; an older collector reads the rows as commands as before, and no other agent enters these paths. Known and left for a later change: a background subagent's streamed text joins the root's reply in one message.
- Count a turn that ended without a count from its model calls. A Codex or Claude turn over ACP v2 that is interrupted, cancelled, or whose idle brings no `_meta.quota.token_count` read "No token counts were reported" and was missing from the totals, though the adapter had reported each of its model calls as `token_usage`. The collector now sums the root session's calls of that turn when, and only when, the idle gave no number: the turn is marked approximate (`~` before its number, a note under it), and This session and Family say how many turns and tokens of the total are such (`12 of 14 completed turns · 2 approximate`); `session_usage` gets `precision` and `approximate`. An idle with a count discards the sum, an idle with an invalid `usage` leaves the turn unknown as before, a subagent's calls stay apart, and an exact count that arrives late replaces the approximate one, never the reverse. The sum may be low for an interrupted turn: a call still in flight never reports. Turns stored without a count since 0.18.1 can be filled from the events the collector kept with `hennery collector recount-usage` (a preview that changes nothing unless `--write`; the collector must be stopped; the idle's count first, the sum only without it, the same mark; a second run adds nothing, and a session's totals are never lowered). No schema change.
- Show a native subagent that works in the background as what it is. codex-acp 2.18.0 and claude-agent-acp 0.119.2 list one in ACP v2 as `{"type":"subagent","sessionId":…}`; the collector knew terminals and tool calls alone, so the entry was shown under its raw JSON key, always ended "Unknown", and once its group closed the key was retired: the same subagent run again in the background (the agent reuses its session) was not listed, and the session read Idle while it worked. The entry is now keyed by the subagent's session, titled from its `subagent_update` (or "Subagent"), and ends with the stop reason of its idle: `end_turn` succeeded, `cancelled` cancelled, `error`, `refusal`, `max_tokens` and `max_turn_requests` failed, no stop reason or one not understood "Unknown", never a guessed success. A subagent is not retired when its group closes: listed again it is a fresh run, with its title kept; terminals and tool calls are retired as before. A title or an end that arrives before the list, after it, or again counts once; a list that still names an ended subagent closes with its outcome; a subagent's own subagents are the subagent's, not the root's. A stored state from before, with the old key, is read as the subagent, and the host still keeps a session with a listed subagent from parking. No schema change.
- Count what a Codex turn's native subagents spent. codex-acp 2.18.0 reports a subagent's model calls as `token_usage` updates on the subagent's own ACP v2 session, and the turn's `_meta.quota` is the root thread alone, so a session with subagents looked cheaper than it was. The collector now sums those calls apart from the turn's count, which keeps its meaning: the Usage panel's Last turn, This session and Family each get one line (`Subagents 5K in 2 calls, not in the counts above`), and `session_usage` over MCP gets `subagents` and `reports_calls`. Whether the calls are outside the shown numbers is read from the idle's shape, never from the adapter's version: Codex's one model row equals its count, so they are apart; Claude's rows (claude-agent-acp 0.120.1, which sends the same updates) are the increment of `result.modelUsage` and already hold its subagents, so they are "within the model rows" and are not added; rows that exceed the count by less than the calls, a turn without a count, and calls carried from between turns make no claim either way, and are shown without one. A call reported after the idle is pending until the next turn ends; a turn without a count keeps its calls in the session's total. No subagents and a runtime that reports no calls show no line; the data tells them apart. Nothing changes in the host or the schema, so a host of 0.19.0 counts the same, and Grok and ACP v1 are untouched.
- Clear removed ACP plans from the current plan panel while keeping earlier turns’ plan snapshots, and show each context compaction as one entry with its summary available to expand. Stored conversations pick up the fix when their view indexes rebuild.
- Record a Claude turn that a usage limit ended as failed also when the adapter closes it with a plain `end_turn` (seen over ACP v2 when a message was steered in just before the limit). Hennery showed it as finished: "finished" in the push, no failed marker, no "Continue after reset" and no auto-continue. The host now takes the adapter's own structured signals of the session itself, a rejected plan window and an error notice with no work after them, never the notice's words, and reports the limit with its reset; with no reset reported, only "Continue later" is offered. A turn you cancelled stays cancelled or finished, and turns already stored are not changed. Needs the updated host.
- Let a new message replace a continuation scheduled after a usage limit: a message you or an external client sends before the reset removes the scheduled "Continue the interrupted task…" and runs at once. It waited behind the schedule until the reset, and then both ran. The same holds for a failed message you retry. A continuation the host already has runs once and the message follows; if the host refuses it, the message goes and the continuation does not come back. A schedule you edited is your own message: it is never removed, stops waiting and goes first. Messages from other sessions still wait, and a limit schedules nothing while an external client's message is queued.
- Show what an agent's adapter tells you (ACP v2 `notice`) as an entry of the conversation, not as "Unsupported update (acp_update/notice)": an error, a warning or a notice, each with its words and colour, its text in the open and its web addresses as links. Claude's adapter reports a usage limit this way ("You've hit your Fable limit · resets 4pm (UTC)…"), and the turn can end with nothing else saying why. Both adapters send notices to every v2 client, whatever it announced. Stored sessions show them too: their view index is rebuilt.
- Stop showing "Unsupported update (acp_update/token_usage)" in Codex and Claude sessions over ACP v2, and count their turns again. codex-acp 2.18.0 (and claude-agent-acp from 0.120.1) reports each model call as a `token_usage` update and leaves `usage` out of the turn's idle; the view now treats `token_usage` as a count and not conversation (also for a subagent's calls, also in stored sessions, whose view index is rebuilt), and the host reads the turn's count from the idle's `_meta.quota.token_count`, the same numbers the field held, so a turn counts as before, the models, the session and family totals, Settings › Usage and `session_usage` with it. Steered turns still add up; a running total on `usage_update` is never added; a turn with neither field stays unknown, not zero. The source is known by the response's shape, never by the adapter's version. A `usage` that is there is read as before, and one that is there but invalid stays unknown, whatever the quota says; ACP v1 and Grok are unchanged.
- Make the session list's rows on a phone two lines of about 52 px: the title with a short time ("now", "1h"), then the agent, the model, the host where a project spans hosts, and a state only when it says something (running, waiting on you, failed with "Why it failed", host offline, starting, closed). A parked session shows its pause icon alone, without "Parked, resumes when you write" and "Resume" in every row. The hat letter appears only when the list is not grouped by hat; a project heading is one line with its counts, and its path only when two projects share a name, truncated from the start. The menu's tap target is 44 px without a taller row; the hat bar and the tabs lose spare height. The desktop is unchanged.
- Show a Codex account's credits as what they are, a balance and not a limit. codex-acp 2.18.0 reports an account with no bought credits as a `credits` pool whose `balance` meter has nothing remaining and the status `exceeded`; the rail's ring took that as a reached limit (all red, "—"), the card showed "balanc … Full" and warned that work waits, and the account was ordered first with its week at 4%. A balance is known by its shape (an amount remaining, no window, percentage or limit), never by the agent's name, and is no meter, headline, warning or order. With a limit beside it, credits left are a line ("Credits: 120 left", the unit from the report) under the meters on the page and in the rail's card, and a reached limit says work goes on with them; none left is not shown. Without any limit, the credits are the account's state: gone, the ring is full and red with "Empty" under it, the card says "No credits left" and the warning names no time; left, a dashed ring and the line. A reached limit without a reset time reads "Full" and "no reset time reported", never a dash. A spend cap (`used`, `limit`) stays a limit at used of limit, on the page and in the order. The rail card's first column takes a meter's whole short name and wraps it instead of cutting it after six letters. The web and the collector are tested against the same cases in codex-acp's shape.
- Read every agent's current limits on every host without a prompt or a session: the collector asks a connected host for each agent that is on and installed there (`read_quota`, capability `quota_read`; the host answers from a disposable adapter it ends within 40 s; the session Claude's adapter needs for it is opened with no settings sources, so the operator's hooks do not run) after the host reports its agents, when Settings › Usage opens with data older than 15 minutes, and on Refresh (`POST /api/usage/accounts/refresh`, the owner only, with the age it accepts). No timer, one read at a time per host and agent, two at once per host, none within 30 s of the last. A host's reading stands for every hat and is kept apart from the sessions' (`host_quota_reports`); per hat, host and agent the newer reading wins. A failed, empty or unsupported read changes nothing: an account that answers with no limits keeps the ones it last reported, limits without a named account are no reading, and a read goes on and is kept even when the page that asked is gone. The page keeps the cards from before, shows Refresh running and what the hosts have answered so far, and names the agent and host that could not be read. A host of 0.19.0 or earlier announces no `quota_read`, gets no such frame and works as before. Hennery reads no credentials: the adapter answers with the account and the percentages, as in a session's report.
- Add `usage_limits` to the external MCP, so a client choosing an agent and a host before `session_create` can see the plan limits the collector has for the agents on its granted hosts: one entry per account (its agent and plan, each limit meter with `used_percent`, `status`, `resets_at` and whether the reset has passed, credits as a balance and not a limit, when it was reported and how old that is, from a host or a session with no session id) with the places that bill it, so a limit shared by several hats and hosts counts once; one entry per place, a host's agent with the hats it stands for (a sign-in belongs to the host and the agent; a hat whose reading differs is listed apart), with the agent's switch, launchability and sign-in from the host's report, whether the host is connected and can be read, and how a read of it went (`fresh`, `read`, `unsupported`, `failed` with its code, `skipped` with why, or `pending`); and one entry per host. A limit whose reset has passed shows no percentage, as the page shows none, only what it last read. A client sees only its own hats and hosts, also in who shares an account; nothing of an account but its agent and plan goes out, and its id is a keyed hash. Reading takes the metadata consent, as `runtime_catalog` and `session_usage` do; `max_age_secs` (30 s to a day) reads the hosts whose newest reading is older, which starts an adapter there and so takes the session-control consent, as `runtime_catalog refresh` does. The call waits at most 10 s for the reads it started and answers with what is there; a read still running is `pending`, ends on its own, and the next call has its result. Missing data is `unknown` or `never_reported`, never a percentage. `session_usage` says the plan limits are there.
- Keep a session's view where a script put it: opening a session on its waiting question, or focusing a field of a question card, scrolled the transcript, and a render in the same frame (the browser tells of a scroll a frame later) pinned the end or put the old place back, leaving the card or its Send button out of view. The view now reads where it stands before it keeps the end or the reader's place. It also keeps the end when the box below it changes shape: a composer that grows as you type no longer hides the last lines of the conversation.

## 0.19.0

- Turn agents on and off per host in Settings (`PUT /api/hosts/{id}/agents/{agent}`, the owner only, stepped up): the host takes the agent's name and the switch, nothing else, and reports where every agent stands (`agents` frames, capability `agent_switch`; the host list carries `agents`, `agents_fixed` and `agents_reported_at`). Claude and Codex stay on; a host started with `--agent` commands has a fixed list. Turning an agent off keeps new sessions and resumes from using it there; running sessions go on.
- Pin Grok Build (1.0.116) as a program a host installs when it is turned on: downloaded from its npm platform package, checked against the pinned digest before and after decompression, run once, and kept beside the managed set; a failed download leaves the host as it was. A Hennery update that pins a newer version downloads it in the background after the host starts, while the installed one keeps running. `--use-cli grok=<path>` keeps working.
- Add `hennery host login <agent>` (claude, codex, grok): the agent's own sign-in, in a terminal, with the program the host uses; Hennery sees none of it. Doctor and the session footer point at it.
- Add Grok to the Settings menu after Codex, with "Off" while it is on for no host; a Hosts tab on every agent page (off, downloading with progress, sign in with the command and "Check again", ready, download failed with "Try again", offline, Hennery on the host too old); a confirmation before turning an agent off where sessions use it; which agents each host runs on the Hosts page; New session, "Use X instead", Jump to and the hat pages take the agents from the hosts' reports.
- Show Grok's plan usage in the rail, under Settings › Usage and in New session, from its billing answer: the usage percent, the period and its reset, and the plan's name, never the balance.
- Link synced skills into `~/.grok/skills` too, where a `~/.grok` exists.
- Read two more pages of a session's history in the background once its newest page is shown: the session opens as fast as before, and the way up is three pages long before anything loads. The pages come one at a time when the browser is idle and the tab is shown, within the hat's limit, with no spinner and nothing announced; what is on screen stays where it is; a page that fails leaves no error, and scrolling up loads as before. A jump, a resync or leaving the session ends them.

## 0.18.1

- Update managed Claude ACP to 0.119.2 with Claude Agent SDK 0.3.358. Preserve native ACP v2 steering.
- Update managed Codex ACP to 2.18.0 with Codex CLI 0.180.0.

## 0.18.0

- Redesign the web interface across sessions, Work, settings, and sign-in.
- Show usage limits, session status counts, and what remains after session deletion.
- Recover from failed worktree preparation without losing the first message.
- Allow external MCP grants with no expiration.
- Keep enabled switch knobs inside their tracks.
- Add Grok Build as an optional ACP agent.
- Let each hat opt in to continuing sessions after usage limits reset.
- Load session history on demand and configure agent defaults for all hats.

- Redesign the shell: a compact rail with one hat switch, five destinations and Recent sessions; configuration pages live under Settings (`/settings/…`, old addresses redirect); depth comes from shadows instead of borders.
- Redesign the session list and Needs you: status tabs with the server's counts, a search and sort bar with a Filters popover, a "Needs you" box with the question in each row, hat sections with a box per project, a first-start checklist, and Needs you cards grouped by what they wait for. The list page sends tab counts and each hat's waiting count (`counts`, `hats_waiting`), on the list stream too.
- Redesign the session view: a page head with a crumb (Sessions / hat / project), the title with its status and one line of facts; your words in a soft bubble, the agent's plain; tool runs as thin rows; the state bar (parked, closed, failed, host offline) above a one-box composer with text Stop and Send buttons and a `Context N%` meter; Details as a 312px panel. On a phone the session header is a compact bar and the list header holds search and Filters as icons.
- Tell a deleted session from an unknown id: `GET /api/sessions/{id}` answers 410 `deleted` for a deleted session, `GET /api/sessions/{id}/leftovers` lists what it left (the agent's transcript on the host, a kept worktree), and `DELETE` names the worktree it worked in. The client shows a toast when nothing is left, otherwise "What is left" with the saved draft; a link to no session says so.
- Redesign New session: the message first, the project and its host as selectors with a popover of recent and other repositories, the hat as a line under the project, "Where it works" as two cards (the folder, with who works there and its branch, or a new worktree with Start from, a drawing of the branch it makes, a note when the folder is dirty and "Get the copy ready"), the agent as a segmented choice with its settings in one line, and a footer sentence that says what Start does. "New like this" is the same dialog with the source's setup in words, an optional first message and its own bases ("Where that session is now", "Where that session started").
- Keep a worktree whose preparation failed: `POST /api/sessions` answers 409 `workspace_prep_failed` with the worktree, the command's output and exit code; the form offers "Run it again" (`POST /api/workspaces/{id}/prepare`, on a host with the `workspace_prepare` capability; it takes an unused failed worktree only and keeps files it copied before), "Start without it" (`workspace: {"existing": id}`) and "Remove the worktree" (`POST /api/workspaces/{id}/discard`, now also for an unused failed worktree, after a confirmation). The worktree preview also tells the folder's branch, the base's name and whether the folder has uncommitted changes.
- Redesign Work: one list for every hat or the chosen one, grouped by what each ticket needs (Needs you, In progress, Waiting, Queued, Finished), each card led by its source (GitHub, Jira, a feed, or added here) with "+N" for more linked objects, source chips to filter, a quick request box and Active/Changed/Archive tabs; the ticket as a card with its sources on top, "Your decision" with where it stands, state bars for running, queued, waiting and paused tickets, Overview/Activity/Scope tabs, results as rows with "Accept and archive" and "Send back with a note"; New ticket, Add source and New source as dialogs; Project rules as a page with rows for how agents work, what quick requests may do, where tickets come from and the labels and milestones. On a phone the list and the ticket are separate pages.
- Count the external objects linked to a listed ticket beyond its origin: `GET /api/hats/{hat}/tickets` adds `linked_sources` to each ticket that has any.
- Redesign Settings: one menu grouped You, Agents, Hats, Connections and System beside each page, with a row per hat and New hat; Account (password, passkeys, where you are signed in, the devices that get notifications), This browser (theme, tool calls, notifications here), a page per hat (child sessions, access to other sessions, the agents in it with a way to their pages, what its notifications show, with a preview) and its Name, colour and folders page (colour swatches, the folders on each host, a folder tester, MCP sources, deleting the hat after seeing what goes), Session limits (idle parking saved as it changes, a custom time in minutes saved on request, child limits), Worktrees (those that need a decision apart from those in use) and Collector (address, version, stored images, the push contact, transcript cleanup). The step-up dialog becomes "Confirm it is you" with the passkey first. On a phone the menu is the Settings list with a line of status under each page.
- Show plan usage per account: the host reads each session's account and limits from the adapter (`quota/status`, `auth/status`, their pushes; capability `unstable_quota`) and sends `quota_status` frames; the collector keeps the latest per session and serves `GET /api/usage/accounts`. The rail shows a ring per account grouped by agent, with the hats that use it; Settings › Usage shows a card per account with its meters and reset times, and which account each hat uses on each host.
- Redesign the Jump to palette: a session row shows the list's state glyph, its hat and when it last changed (its host only where two rows would read alike), the typed fragment of a name in bold, unread names bold with the dot in the margin; typed, the results are Sessions, then Go to (the pages, Settings pages as "Settings, session limits") and Actions, empty they are Needs you, Recent and Actions; the list fades where it is cut, the search status shows only while a search runs, and the footer's "?" opens the keyboard shortcuts.
- Redesign sign-in and setup: one centred card with the H mark and a theme switch below; the passkey first, a 429 counted down in a callout with the passkey still working; setup with Password, Address and First hat; without a token the page names `hennery admin setup-url` with a copy button; "Hennery is ready" offers the passkey. A collector that does not answer gets its own card with "Try again" and a retry of its own after 20 seconds; a missing page shows its address, All sessions and Jump to.
- Redesign the app access consent (external MCP OAuth): the request and "What you are allowing" as one live sentence on the left with the warnings, Deny and Allow access; what the app can do, where (hats, hosts, folder, existing sessions) and for how long on the right; one column on a phone. Every default is as before. A consent may choose "Never": `POST /api/external-oauth/consent` takes `never_expires: true` with `expires_in_days: 0` for a grant that ends only by revocation (`GET /api/external-clients` adds `never_expires`, and `expires_at` is `null` for such a grant there and in the `hennery_capabilities` tool, which adds `never_expires` too); a used refresh token is remembered for the grant's whole life (for ever, for such a grant), so that its reuse revokes the grant at any time, and the memory goes when the grant is revoked.
- Let a dialog go when its save or confirmation gets no answer: after 30 s it says that the outcome is unknown and can be closed, and what answers late changes nothing on the page; the confirmation of a password or passkey itself gives up after 20 s and says so.
- Keep a worktree taken while its host may still be preparing it: when the host does not answer `POST /api/workspaces/{id}/prepare` (its connection dropped, or the wait of two minutes ran out), the worktree stays `preparing` until the collector's cleanup gives the preparation up after five minutes, and the 409 says the outcome is unknown and when it can be tried again. Before, it was marked `failed` at once, so Run it again or Remove the worktree could run alongside the command still running on the host.

- Page a session's transcript by entries: `GET /api/view/sessions/{id}?entries=N[&before=<cursor>]` answers the last `N` items the session's events ever made, or the `N` before a cursor, with the session's open questions pinned and the turn the page starts in; a turn of any length pages like any other and is never cut. The collector keeps the transcript as an index behind the events (schema component `history`), built by a task of its own and caught up on demand; the page without `entries=` is as before. A session whose index has more to catch up than a page waits for (about a second) answers 503 `index_building`, one whose index cannot be used answers 503 `index_unavailable`, and the page by turns opens the session meanwhile. An index a session's events cannot rebuild is never in the way of the events: it is reset and built again, once an hour at most, or left for the page by turns. A binary from before the index deletes a session without clearing its entries; the next start of this version forgets them.
- Stream a turn of any length: the session's item stream holds a window of its turn and reads an item the window let go back from the transcript index when a later event changes it, so a long turn is never elided in the stream; a question of an earlier turn that changes is sent as it stands, however many change at once.
- Walk a turn of any length over MCP: `session_read` reads the transcript by entries from the index, newest first across turns, so a long turn is reached by the same cursor while the session goes on; each item carries its `entry`, `item_id` finds an item wherever its turn is, a cursor from before this version answers `resync_required` once, and `hennery_capabilities` says `history: "entries"`. The same for peer reads.
- Limit how much of a turn the transcript loads by itself, per hat: `GET/PUT /api/hats/{id}/history` `{entries_per_turn}` takes a whole number from 100 to 100,000 or `null` (the default, no limit), `HatItem.history_limit` tells it and an entry page tells it as `limit`. The collector keeps every entry whatever the limit.
- Read a turn of any length in the session view: the transcript opens on the newest hundred entries and loads a hundred older ones each time the reader nears the top, with the rows on screen staying where they are, also when what is above them changes height; a strip under the header names the message that started the turn the top row is in (with its time and how long it ran) and goes to it, loading what lies between with a progress line and a way to stop; "Jump to", a link to a message, an earlier question's "Show in the transcript" and the strip reach entries not loaded yet. A page that fails shows "Could not load older entries." with "Try again"; a cursor the transcript no longer knows starts over from the newest, once. "Latest N new entries" counts what came in while the reader was scrolled up and takes them there; the session's open questions stay pinned above the rows whatever is loaded. The hat's limit shows as a card where the button was ("Limit reached: N entries per turn in <hat>", how many older entries are saved but not loaded, "Load them anyway" for this turn in this view, "Change the limit"); the newest entries, the final answer and a waiting question are never behind it. A session whose index is still building, or cannot be used, opens by turns as before, and switches to entries when the index is ready without moving what is on screen.
- Choose the limit on the hat's settings page: "Conversation history" with "Limit entries per turn" (off by default), presets of 1,000, 2,000 and 5,000 entries or a custom whole number from 100 to 100,000, saved at once after a confirmation; the setting says what an entry is and that the newest ones always show.
- Keep a hat's folders from overwriting each other between two pages: `GET /api/hosts/{id}/path-rules` answers `{rules, revision}`, the set's revision being a digest of the set as stored, and `PUT` names the `revision` it read; a set changed meanwhile answers 409 `rules_changed` and keeps what it holds. The hat's page then says the folders changed from another page, saves nothing over them, keeps the folder typed and reads them again on request. A `PUT` without `revision` still replaces the set, for one release.
- Set an agent's values for all hats: `GET/PUT /api/session-defaults?agent=<id>` keep an `OwnerSessionDefaults {agent, revision, config}` record per agent (schema component `launcher`), written with the revision that was read, 409 `defaults_changed` otherwise, with the same Origin and step-up guards as a hat's values. What a new session gets is Host > All hats > hat > session: the new-session form composes it from the saved values and sends it whole, saying "agent default" by leaving a field out, which the collector sends on as it came (as before); an MCP `session_create`, which names only what it chose, gets the hat's saved value over the all-hats value filled in underneath, less a saved model or axis the host's saved catalogue for the folder no longer offers (a saved mode or security axis is still requested); "new like this", `session_clone`, existing sessions and resumes are unchanged. A hat that names `v1` as its protocol keeps it over the all-hats protocol: the record carries an explicit `v1`, shown as the hat's own value. A binary from before this version ignores the component and starts sessions from the hat records alone.
- Set them on the agent's page: the All hats tab is a form like a hat's, a row per setting with "Same as the host" where nothing is set, saved with the revision it read and kept over a conflict until "Reload and review"; a hat's rows and its result per host show the value for all hats as what the hat gets without its own, Compare fills its All hats column, and the new-session form names "All hats" as a value's source.
- Start again with another agent when a session failed: the state bar offers "Use <agent> instead" for the host's other agents (two at most), which opens New session in the same project with that agent and the session's first message as the draft.

## 0.17.0

- Show the public MCP endpoint in External MCP settings, with a copy button.
- Let agents request push notifications when enabled for their hat. Existing mute and detail settings apply.
- Deliver explicitly authorized external MCP session events through webhooks and experimental HTTP streams.

- Preserve the requested ACP protocol after live configuration changes, including MCP configuration and subsequent resumes.

## 0.16.5

- Give a Work ticket instructions for its next round: add to them or replace them, optionally starting a waiting or paused ticket. Workers receive them as `operator_instructions` and a working session picks them up at its next report.
- Delete a Work ticket with its history. Rules do not recreate a ticket for a deleted source until it is linked again.
- Stop suspending a Work ticket that links a source owned by a finished ticket. The linking ticket takes ownership, tickets already waiting for or observing such a steward resume automatically, and `work_link_source` tells the session when another active ticket owns the object.

## 0.16.4

- Advertise OAuth offline access and issue refresh tokens when a compatible MCP client omits scopes, so ChatGPT connections can renew after the access token expires.

## 0.16.3

- Keep the session header and composer in place when scrolling a conversation on mobile.
- Prioritize running sessions and active background work within each session-list sort mode.
- Add credential-free diagnostics for external MCP OAuth token issuance, refresh rejection and grant revocation.

## 0.16.2

- List runner-only projects in Work settings and allow operators to select an existing project or create a new one.
- Update the managed Claude Agent SDK to 0.3.351.

- Render Work agent questions, results, evidence and checkpoints with safe Markdown, readable spacing and mobile wrapping.
- Format imported descriptions and rule instructions, and show linked pull request review, checks, threads and commit separately.
- Guide Work agents to use concise paragraphs, lists, links and code without a fixed template.

## 0.16.1

- Show progress while previewing edited Work rules and reduce GitHub request load during pull request discovery.

## 0.16.0

- Observe pull requests across multiple repositories in one Work rule using the GitHub CLI on a paired host.
- Start work from a plain-language request, ticket name or pull request number and let the assigned session look up its source.

## 0.15.0

- Track work across sessions with project tickets, acceptance criteria, subtasks, labels, milestones and a board for each hat.
- Resume parked work, surface operator questions and react to pull request or HTTPS feed updates through project rules.

- Expose negotiated `acp_protocol` and `acp_fallback` in external MCP session list/get metadata.

## 0.14.1

- Keep the mobile session view inside the viewport while preserving scrollable sign-in screens.
- Give queued attachments a separate 64 MiB budget and clear stale attachment size errors.

## 0.14.0

- Close and archive sessions from the UI or scoped MCP tools, retaining history and preventing resume after confirmed close.
- Authorize operator-created workspaces outside configured roots while preserving delegated workspace and cleanup boundaries.
- Render native ACP subagent activity and inter-session messages with stable identities, safe content and bounded streaming.

## 0.13.1

- Recognize managed Claude ACP 0.115.1 native steering for strict ACP v2 sessions, preserving permission modes and unknown-version rejection.
- Add isolated operator steering qualification instructions and offline checks.

## 0.13.0

- Resume existing conversations with an explicit ACP v1, required v2, or v2/v1 fallback preference.
- Apply hat ACP defaults to MCP child sessions and report background work counts.
- Show readable conversation compaction updates with collapsed summaries.

- Configure default expansion of tool calls and terminal output.
- Keep ACP cursor metadata out of session transcripts.
- Tag stdio MCP servers for ACP v2 sessions.
- Advance memory activity tracking past inputs that cannot be verified.

## 0.12.1

- Update p521 and its ECDSA dependency to address RUSTSEC-2026-0662.
- 0.12.0 was tagged but never published: the fresh advisory audit blocked
  publication before any channel wrote a release.

- Update managed Claude ACP to 0.115.1 with Agent SDK 0.3.337, and Codex CLI
  to 0.175.0. Live runtime acceptance was explicitly waived for this update;
  package and portable CI checks passed.

- Offer workspace base commit choices and recover failed revision previews.
- Report the negotiated ACP version for ordinary v1 session attachments.
- Return authenticated, exact-revision artifact download links to agents.
- Explain explicit runtime refusals and authentication failures; improve OAuth
  diagnostics and configuration confirmation when resuming operator prompts.
- Retry undelivered queued prompts, recover Recent after overview failures,
  preserve links when copying replies and reduce blocked workspace cleanup work.
- Report external launch mode confirmation and clarify native session roles
  and MCP connection scopes.
- Back up collector data/configuration/keys before upgrading. Database migrations
  are forward-only; downgrade requires a compatible backup. Update collector
  and agent hosts together.

## 0.11.0

- Collapse peer-session messages by default, with the original content available
  on expansion.
- Verify required merged PRs and exact-source CI/packaging before release tags;
  preserve supervised CI waits across restarts.

- Add optional ACP v2 negotiation, background-task activity and native Claude
  prompt steering. Existing sessions retain ACP v1 defaults; unsupported v2
  configurations fail visibly. Background telemetry can remain uncertain when
  adapters do not report completion.
- Update the Claude ACP adapter to 0.115.0 and its pinned SDK dependencies.
  Supported archive targets remain Linux musl x86_64/arm64 and macOS arm64.
- Preserve the initial identity and state of ACP v2 tool calls and confirm
  loaded model-dependent settings when resuming queued operator prompts.
- Back up collector data/configuration/keys before upgrading: database migrations
  are forward-only; downgrade requires a compatible backup. Restart collector
  and agent hosts together when rolling out this version.

## 0.10.0

- Show messages from an explicitly marked inbox watch/worker external client as
  a collapsed, labelled row that expands to the original text, and group
  adjacent tool calls of one turn into a single collapsed row. The marker is
  set only when the client is issued; ordinary external-client messages still
  render in full.
- Update serde_json to 1.0.157 (RUSTSEC-2026-0649 and 0650), rustls to 0.23.48
  (keeping the ring provider) and sha2 to 0.11.3, and refresh web and CI
  dependencies.
- Accept a second pinned release signing key, `AF4FB6FF51F0D0352890862760368CA460C6C8B8`,
  beside the existing one in the tag verifier, installer and crate metadata.
- Back up collector data before upgrading; database migrations require a
  compatible backup for downgrade. Update collector and agent hosts together.

## 0.9.0

- Preserve SQLite's POSIX database and shared-memory locks when opening
  additional stores, preventing collector SIGBUS crashes during external reads.
- Index completed-activity paging and move bounded feed requests off async
  runtime workers so memory synchronization does not stall session operations.
- Recover a lost gateway response with one deduplicated prompt retry, retain an
  explicit Retry send action, and keep systemd crash artifacts in the data directory.

- Native MCP starts ordinary standalone sessions with an initial task and
  durable creation receipts, without a parent-child relationship.
- Update managed Node to 24.23.0, Claude ACP to 0.114.0 with Agent SDK 0.3.336,
  and Codex ACP to 2.13.0 with CLI 0.174.0. Refresh Rust, frontend and CI
  dependencies, including scalar arithmetic and cross-spawn security fixes.
- Back up collector data before upgrading; database migrations require a
  compatible backup for downgrade. Update collector and agent hosts together.

## 0.8.0

- Add independent same-hat session collaboration through native MCP: discover
  sessions across hosts, read retained canonical histories and send attributed
  messages through the durable queue and steering transport. A separate per-hat
  setting permits reads or reads and messages; delegation remains independent.

## 0.7.1

- Update Claude ACP to 0.113.0 and Codex ACP to 2.12.1. Keep Claude Agent SDK
  0.3.332, Codex CLI 0.172.0 and Node 24.22.3 unchanged.
- Add Claude adapter handling for `/plugin` and Remote Control startup according
  to the CLI's reported settings, policy or rollout. Preserve an explicit
  `/remote-control off` across query restarts. The update also fixes upstream
  background-task tracking and aligns Codex's declared CLI dependency range.
- Qualify this adapter update through package checks, source review and CI;
  live-agent acceptance was explicitly waived for this update.

## 0.7.0

- Add the Skills catalogue: upload Agent Skills directories once on the
  **Skills** screen, choose the hosts that receive each skill, and the host
  links it into `~/.claude/skills` and `~/.codex/skills` (phase 1, behind the
  `skills` feature flag). Add hook sets (phase 2, behind the `hook_sets` flag):
  command hooks assigned per host on the **Hook sets** tab, injected into each
  session at start through the adapter (Codex trust is recorded by the host)
  and shown in session details. A start fails closed when the hooks cannot be
  applied.

- External MCP prompts can steer the current turn. Set delivery to queue to wait
  for a new turn. Operation receipts report the route and actual target turn.

- Send operator follow-ups into the current turn automatically when the host
  and adapter support steering. Queued messages still offer manual steering.

- Attach generic files to prompts and publish versioned session artifacts.
  Download immutable output revisions from the Files panel even when the host
  is offline or its workspace has been removed.
- Create sessions in managed Git worktrees or a shared directory. Save explicit
  preparation profiles, share workspace membership across sessions, archive
  closed sessions, and inspect retained workspaces in Settings. Automatic
  cleanup preserves branches and refuses workspaces with local files.
- Update managed Claude ACP to 0.112.0 with Agent SDK 0.3.332 and Codex ACP to
  2.12.0 with CLI 0.172.0. Keep Node at 24.22.3 and refresh supported Rust and
  frontend dependencies, including the URL parsing security fix.
- Runtime acceptance for this update covers four real Codex checks on macOS
  arm64. Claude and the full multi-platform/delegation matrix were not rerun.
- Back up collector data before upgrading; migrations require a compatible
  backup for downgrade. Update the collector and agent hosts together to use
  session files, managed workspaces, skills and hook sets.

## 0.6.0

- Send selected queued messages as steering input to running Claude Code and
  Codex sessions. Keep messages available when delivery cannot be confirmed.
- Share session activity, recent responses, pending inputs, queues and plans
  across UI and MCP reads without acknowledging results or changing execution.
- Configure external MCP clients' live session capacity and creation limits,
  with actionable errors and retry-safe request keys.
- Apply hat defaults when external clients create sessions and use the selected
  hat's recent projects in New session.
- Update managed Claude ACP to 0.107.3 with Agent SDK 0.3.326, Codex ACP to 2.7.0
  with CLI 0.169.0, and Node to 24.22.3.
- Refresh Rust, frontend and CI dependencies, remediate security advisories,
  and retain exact ACP dependency licence sources in release packages.
- Preserve raw audit findings while temporarily accepting the unpatched,
  development-tool-only picomatch ReDoS through 2026-12-01. Production paths
  and other advisories still block qualification.
- Back up collector data before upgrading; session-store migrations require
  a compatible backup for downgrade. Update collector and agent hosts together
  to use steering.

## 0.5.3

- Accept OAuth client metadata documents that support public authentication
  alongside `private_key_jwt`, fixing ChatGPT external MCP authorization.
- Keep private-key-only clients rejected and retain PKCE, redirect validation
  and explicit operator consent for public clients.

## 0.5.2

- Keep the app viewport fixed while scrolling panels, including short desktop
  and mobile windows, and prevent hidden live regions from enlarging the page.
- Accept shared OAuth client metadata documents that list additional grant
  types, fixing Claude's external MCP sign-in without enabling unsupported grants.
- Reuse fully qualified main archives, crates and images for the exact signed
  release source; retain native installation proofs and fresh tag-time audits.
- Avoid repeating OpenSSL's upstream tests when starting a development shell;
  production Nix packages retain their full upstream test suite.
- Select Nix package checks independently from source tests and README recipes;
  avoid rebuilding archives for unrelated CI workflow and tooling changes.
- Add a read-only CI watcher with exact-source run binding, atomic checkpoints,
  failure/stall detection and an optional local notification callback.
- Keep real-agent sessions outside routine coding and CI. The operator or an
  explicitly configured automation in their Hennery owns native-host acceptance
  with local credentials, including synthetic-provider CLI probes.
- Add the explicit runtime acceptance driver and an offline verifier requiring
  matching source/input digests and complete reports from all three host platforms.

## 0.5.1

Publication did not complete because GitHub could not assign a macOS ARM runner.
The signed tag is retained; these changes ship with 0.5.2.

- Replace unsupported bundled OpenSSL 3.6.3 with checksum-pinned OpenSSL
  3.5.9 LTS in static release archives and the Nix package. Cargo source
  installs now require platform OpenSSL development files; remove the old
  `vendored-openssl` build flag. Prebuilt archives remain self-contained.
  `hennery --version` reports the actual linked crypto library.
- Update managed Claude Code to 2.1.318 (ACP 0.100.0, Agent SDK 0.3.318)
  and Codex to 0.166.0 (ACP 2.5.0); retain Node 24.22.2.
- Refresh Rust, web and GitHub Actions dependencies, preserving ACP startup
  compatibility and the Nix web dependency integrity check.
- Allow external MCP grants to cover multiple hats and hosts within the
  client's approved scope.
- Preserve existing grant scopes and credentials during the collector's grant
  migration. Back up collector data before upgrading; downgrades require a
  compatible backup.
- Qualify all four Claude/Codex parent-child combinations and native Codex
  deletion on every supported host platform. Linux x64 provider checks use
  emulation; native CI separately verifies its MCP sources and installers.

## 0.5.0

- Expose external session management through the public HTTPS MCP endpoint,
  with OAuth sign-in and explicit hat, host, workspace and session grants.
- Offer 30 tools for session creation, prompting, transcript reads, lifecycle
  control, ordinary forms, runtime configuration, queues, usage and images.
  Metadata-only clients retain seven read tools; agent permission requests
  still require approval in Hennery.
- Preserve accepted commands across disconnects with durable request keys,
  operation receipts, bounded queues and authorization checks at host handoff.
- Upload images in bounded chunks and read them only through an authorized
  session's transcript references. Support session renaming, pinning and
  cloning reported settings into a fresh standalone session.
- Show both Hennery and native agent session IDs and search conversations by
  their native ID, with filters and richer session details available over MCP.
- Configure automatic session parking in Settings: choose an idle timeout,
  disable automatic parking, or inherit the host setting. Busy sessions,
  unanswered questions and parking holds keep their existing protection.
- Update the collector and agent hosts to use the shared parking preference.
  External remote-client acceptance remains a separate deployment check;
  automated HTTP, host, OAuth and browser coverage does not establish live
  Claude Desktop compatibility.

## 0.4.0

- Add Usage to session details, with a composer context meter, per-turn input,
  output and cache counters, durable session totals and visible family totals.
- Show reported model accounting, observation age and missing-data coverage;
  runtime cost readings remain separate from billing or subscription limits.
- Let bundled Claude sessions request inherited, five-minute or one-hour prompt
  cache retention on the next resume, without changing global settings. Codex
  and custom runtimes keep their own retention policy.
- Offer Compact when the runtime advertises it, preserving the composer draft
  and using the normal prompt admission path.
- Update both collector and agent hosts to collect new turn counts. Earlier
  sessions remain readable; historical counts are shown as unknown.

## 0.3.11

- Security: bound public HTTP connections, request bodies and WebSocket
  admission; apply deadlines and resource limits before expensive work.
- Security: bound queued password verification and passkey ceremonies, preserve
  active sign-ins under load, and use host-scoped session cookies on HTTPS.
- Security: accept host replies only for matching pending commands and their
  owning sessions, preventing unsolicited replies from changing session state.
- Security: bound memory MCP authentication and preserve individual client
  budgets behind explicitly trusted reverse proxies.
- Isolate automated pin generation from write credentials and audit both
  managed adapter lockfiles on the daily security schedule.
- Collapse parent instructions and child reports in the transcript, with
  controls to expand them, and show sidebar pinning as a stateful switch.
- Existing HTTPS browser sessions must sign in again. Update agent hosts before
  the collector if their legacy hello state exceeds 64 KiB; smaller legacy
  hellos remain compatible.
- Qualify releases with matching compiler toolchains and explicit Rustup proxy
  roles, including Homebrew manager wrappers.

## 0.3.10

Not published: the cold macOS packaging test exposed a wrapped Rustup entrypoint.
The signed tag is retained; its intended changes ship in 0.3.11.

## 0.3.9

Not published: a macOS packaging regression test failed before publication.
The signed tag is retained; its intended changes ship in 0.3.11.

## 0.3.8

- Update managed Claude Code to 2.1.312 (ACP 0.99.0, Agent SDK 0.3.312),
  Codex to 0.165.0 (ACP 2.3.0) and Node to 24.22.2.
- Detect new CLI and SDK releases independently of ACP adapter releases,
  refresh the dependency cutoff, and check MCP source behavior in pin CI.
- Keep successful child results queued for a busy or offline parent instead
  of escalating them into a response-deadline alert.
- Attempt push once per attention episode, including across collector
  restarts, to prevent repeated notifications for the same unresolved item.
- Enable transcript result review for delegated children and restore existing
  results while preserving earlier reads.

## 0.3.7

- Give the prompt field the full composer width and move model, mode and other
  session settings into Details, with a compact action bar on mobile.
- Share session actions between the session list and the session header,
  including rename, sidebar pin, idle parking hold and lifecycle actions.
- Select sessions from the list and close them together, with confirmation,
  individual results and fresh state checks before retrying uncertain requests.
- Configure MCP sources separately for each ACP in each hat. The bundled Claude
  adapter supports Hennery-only or Hennery plus native sources; Codex retains
  its existing adapter behavior independently. Settings apply on the next real
  start or resume, and session details distinguish requested and applied policy.

## 0.3.6

- Support existing HTTPS loopback OAuth callbacks with a temporary local TLS
  receiver and a browser preparation step, preserving the provider's exact
  registered redirect URI without changing the shared OAuth app.
- Correct the public attestation-bundle fetch instructions used to verify
  release downloads.

## 0.3.5

- Fix stale configuration errors after changing the model in an existing
  operator session, including when the new model no longer reports an option.
- Save queued-message edits with Cmd+Enter or Ctrl+Enter, preserving edits
  when a save is refused or delivery has already started.

## 0.3.4

- Show the full session ID as selectable text in the session details panel,
  on desktop and mobile (#262).

## 0.3.3

- Fix the managed Claude adapter's body-parser and fast-uri security advisories (#258)
  without changing the adapter or bundled CLI versions. Audit both managed
  adapter lockfiles in pins CI and before release packaging.

- Security: update the Web Push arithmetic stack to p256 0.14 and
  crypto-bigint 0.7.6 (RUSTSEC-2026-0387). Replace web-push-native's older
  dependency with a bounded RFC 8291 adapter and the existing record library.
  Saved VAPID keys and browser subscriptions remain compatible (#257).

- New like this (#245). Start an empty, standalone session using another
  session's last reported host, directory, agent, model, mode and options,
  including from a closed session. Its history and family are not copied;
  the new composer opens empty and focused.
- Unseen activity (#249). A bold title and accent dot show unread agent
  activity during work and after completion, with an Unseen filter. Reading
  the transcript's end in a focused, visible window clears only the activity
  already shown, and synchronizes across devices. Finished results alone no
  longer enter Needs you; that queue is reserved for operator attention.
- Pin sessions to the sidebar (#248). Persistent shortcuts across hats and
  session states, independent of the "Do not park" idle hold.
- Recent keeps its visible positions when switching sessions or receiving
  updates (#246). Closed sessions leave Recent, its shortcuts and the command
  palette's Recent section (#250).
- Clearer Needs you cards and primary "Open to answer" actions for questions
  (#252). "Mark as read" also appears beside the completed transcript result.
  Session rename controls stay aligned on desktop (#244).
- Security: ctutils 0.4.5 includes fixes for non-constant-time mask generation
  and `u128` comparisons (RUSTSEC-2026-0385, #251).
- Repository workflow: private intake and a scoped work queue (#247).
- Database migrations 32–33 run on first start. An older binary cannot open
  the upgraded database: back it up before upgrading if you may roll back.

## 0.3.2

Not published: the final release audit caught RUSTSEC-2026-0387 before any
channel published. The signed tag is retained. Its intended changes ship in 0.3.3.

## 0.3.1

- Results to review (#241). A finished operator-driven turn stays in Needs
  you as "To review" until you read it: Mark as read, or it is read once the
  result's end has been in view in a focused window. A prompt you send
  acknowledges the result shown when you began; delegated children's
  completions never enter the inbox. Queued prompts and wakes that start the
  next turn at once no longer hide the result.
- Security: Node 24.22.1 for ACP adapters (the managed runtime) and in the Nix
  toolchain, fixing CVE-2026-111497 in the bundled Brotli decoder (#242).
- Child sessions in the family panel show what happened ("Start child: Done",
  "Close: Done"); a child its parent closed reads Closed, not
  operator-driven and needing attention (#239).
- Sessions in a project section are indented under its heading (#238).
- Database migration 31 runs on first start. An older binary cannot open the
  upgraded database: back it up before upgrading if you may roll back.

## 0.3.0

- Message queue (#233). Send while a turn is running: messages wait in a
  durable, editable queue and go out in order when the turn ends; a pending
  question or permission is never answered by a queued message. On a parked
  session Send becomes "Resume and send" (keyboard shortcut too), and the
  parked notice sits above the input. An explicit Park holds the queue until
  you resume. Failed messages stay available to copy; deleting a session
  deletes its unsent messages and images.
- Session switching (#230). Recent in the sidebar (up to six visited sessions
  with status and hat colour), Option/Alt+1–5 to open them, backtick for this
  window's previous session, and Recent first in the command palette. The
  selected hat now scopes everything: sessions, Needs you, Recent and counts.
- Sessions overview (#235). Group by Hat or Host, then by Project or Nothing;
  collapsible project sections with path, hosts, running count and sessions
  needing you; families stay together. Sort by Needs you first, Last activity
  or Started (stable). Hosts report a repository root, so worktrees and
  subdirectories group with their repository. The header stays on one line at
  1024 px.
- Runtime catalog cache (#229). New session and Defaults show the last known
  models and options instantly, with Refresh to probe again; Start no longer
  waits for a preview. "Agent default" is the adapter's own default, never a
  previous session's choice. Hat overrides on permission mode are always sent;
  unavailable model/effort overrides fall back with a notice.
- Local OAuth callback (#234). Connect an MCP server's OAuth when the collector
  is remote: pick a local callback and run the shown `hennery oauth-callback`
  command on the browser's computer. Tokens never pass through it.
- The MCP gateway accepts a body-less 202/204 that names a non-JSON content
  type, as some servers send for `notifications/initialized` (#231).
- The project picker's outside-tap choice no longer races the listing (#232).
- Database migrations 28–30 run on first start. An older binary cannot open
  the upgraded database.

## 0.2.2

- Updates replace immediately (#224). A new version takes over at once and
  every open hennery window reloads onto it, including windows still on 0.2.1;
  no button, no waiting for other windows. Saved message drafts survive, and a
  draft whose send was interrupted notes that it may already have been sent.
  Unsent images and other unsaved input may be lost.
- Delegation (#225, #226):
  - Session tools say plainly that a child may use any model, mode and option
    its runtime offers, including modes that never ask for permission;
    permission requests raised by a child go to you.
  - A child inherits the parent's permission mode when none is given: the same
    mode on the same runtime, and Claude `bypassPermissions` ↔ Codex
    `agent-full-access` across runtimes. An explicit mode always wins.
  - Delegation limits are global settings (Settings → Delegation limits): live
    children per parent, child starts and automatic parent wake-ups per message
    you send. Defaults stay 8, 32 and 20; each is 1–64.
- The page and collector versions show quietly in the sidebar footer and at the
  bottom of Settings and More, with a small hint when an older page is open
  (#223).
- New session directory browsing (#227): "Use this directory" stays beside the
  current path; Enter or a tap/click outside chooses the shown directory, and
  Escape closes without choosing. Starting while browsing starts in the shown
  directory.
- Database migration 27 runs on first start. An older binary cannot open the
  upgraded database.

## 0.2.1

- Delegation is strictly on or off per hat (#218). On means a child may use any
  model, mode and option its runtime offers at that moment: a runtime signed in
  later, or models added by an adapter update, work without toggling again.
  Enabling no longer probes hosts, so one signed-out runtime cannot block it.
  - Upgrading drops the execution grants of 0.2.0: hats with Delegation on now
    allow everything their runtimes offer.
  - A runtime that cannot be used fails only that child, with a readable reason
    (for example "codex on laptop: not signed in"). Your own sessions still
    show the login steps.
  - Cheaper and steadier child starts: limits are checked before any probe,
    probes are shared, and queued work settles with a reason instead of waiting.
- "Reload to update" in the update banner (#217). Every open hennery window is
  asked first; a busy or silent window defers it, stored drafts survive, and
  unsent images or answers need a confirmation. All windows reload once onto the
  new version, and old offline caches are removed.
- Typography follows the design system (#219): Roboto for headings, text,
  buttons and labels; Inter for form values and table cells; paths stay
  monospace. Roboto italic is bundled.
- Database migration 26 runs on first start. An older binary cannot open the
  upgraded database.

## 0.2.0

- Redesigned web UI. Light and dark themes, the hat's colour as the accent, and
  self-hosted Inter and Roboto. A new shell with a hat rail and a phone tab
  bar. All sessions grouped by hat, host, project or time, with children under
  their parent. A "Needs you" queue with short previews, dismiss and one-click
  permission answers. A session view with message bubbles, a compact composer
  with a settings chip, and Family / Plan / Details panels. A ⌘K command palette
  and keyboard shortcuts (#202–#214).
- Per-hat session defaults (model, permission mode, effort): edited in a
  Defaults matrix, applied in New session. New session has path autocomplete
  (#208, #212).
- Delegation is one per-hat switch in Settings. Children start with any model
  and mode and cannot start their own children (#210, #212).
- Rename sessions. Untitled sessions get a provisional name from their first
  prompt (#213, #214).
- "Do not park": parents stay awake while their children work, and any session
  can be pinned (#205, #207).
- Reliability:
  - Event streams reconnect after silent connections, and SSE responses ask
    reverse proxies not to buffer (`X-Accel-Buffering: no`) (#211).
  - The requested model is applied after the mode and confirmed. A
    configuration that cannot be confirmed fails with a readable reason
    instead of waiting forever.
  - Catalog previews work without `workspace_roots`.
  - Closed sessions no longer appear as needing you (#213).
- Security: rustls-webpki 0.103.16 and webpki-roots 1.0.10
  (RUSTSEC-2026-0381, RUSTSEC-2026-0382) (#211).
- Database migrations 23–25 run on first start. An older binary cannot open the
  upgraded database.

## 0.1.4

- Managed adapters: Node 24.22.0, claude-agent-acp 0.93.0 and codex-acp 2.2.2
  with bundled Codex 0.160.1. New picker models: Codex gpt-6.1-sol, Claude
  Sonnet 5.5 and Haiku 5.5.
- GHCR images now tagged `:<version>` and `:latest` (#192).
- crates.io trusted publishing through OIDC, with no long-lived token.
- Faster CI and releases (#179–#183).
- Automatic upstream watch (pins-watch) and Dependabot (#184, #185).
- Dependency updates (#186, #187, #189).

## 0.1.3

- First complete release on all four channels: GitHub Releases, Homebrew,
  crates.io and GHCR, following the partial crates.io publication of 0.1.2.
- Verify the whole release once before the crates writer starts, rather than
  at every gate call (#179), so publishing can finish within its deadline.
- Faster qualification and CI through one cached locked install of the frozen
  crate tarballs, weekly unlocked/MSRV checks, parallel tests with nextest and
  fewer redundant Nix builds (#180, #181).

## 0.1.2

- Published on GitHub Releases and Homebrew. On crates.io, only
  `hennery-proto`, `hennery-kernel`, `hennery-view` and `hennery-host` 0.1.2
  were published. The tag's crates writer re-verified the whole release at
  every gate call and exhausted its deadline before publishing the rest.
- Check crate existence through the crates.io version API before uploading.
  Missing downloads return a CDN 403, which must not decide existence. Send an
  identifying User-Agent and wait for API/CDN propagation after upload before
  checking the remote digest and index.

## 0.1.1

- 0.1.0 was tagged but never published: the GHCR SBOM predicate check failed
  before any channel wrote a release. Verify official `actions/attest-sbom`
  output with its exact `https://spdx.dev/Document/v2.3` predicate in both the
  publisher and consumer CLI. The stable release includes the changes below.

## 0.1.0

First stable release, building on the published alpha.3.

- Stable distribution through all four channels: GitHub Releases, Homebrew,
  crates.io and GHCR. Seven crates publish in dependency order from frozen
  tarballs, with registry/index propagation checks before dependent uploads.
- Six GitHub release assets: three native archives (Linux musl x86_64/arm64
  and macOS arm64), the installer, `SHA256SUMS` and one combined SBOM. Licence
  notices inside each archive link exact MPL dependency sources; hennery source
  remains public at the signed tag and GitHub's automatic source downloads.
- Shared packaging builds the UI once and reuses accepted archives for installers,
  Homebrew and images. Linux-only PR checks avoid macOS queues; main retains
  macOS smoke and full macOS/ARM suites run weekly, alongside scheduled audits.
- Simpler release verification binds attested bytes to the maintainer-signed tag,
  exact tagged workflow and source digest. Official attestation actions and the
  standard GitHub publisher retain protected approval, immutable uploads and
  explicit recovery for partial releases, without producing-run/name policies.

## 0.1.0-alpha.3

- Assemble the exact native release material while validating cargo-dist staging
  directories and refusing unexpected files, symlinks and conflicting inputs.
- Rehearse the production release graph and artifact transport on pull requests
  and main, through archive assembly, freezing, native installers and local
  verification, without signed tags, attestation or publication authority.
- Alpha.2 failed assembly before publication and was never published.

## 0.1.0-alpha.2

- Update rustls to fix RUSTSEC-2026-0346, RUSTSEC-2026-0347,
  RUSTSEC-2026-0348 and RUSTSEC-2026-0349.
- Align release qualification with CI's Linux test isolation and file descriptor
  limits, and check fresh Rust and web advisories on pull requests and daily.
- Alpha.1 failed pre-publication qualification and was never published.

## 0.1.0-alpha.1

First alpha for early testers. Expect rough edges and back up your data.

- Self-hosted cockpit for Claude and Codex sessions, with transcripts, tools,
  questions and session controls in the browser.
- Hats group projects, hosts and MCP access; the MCP gateway supports local
  servers, remote connections and OAuth.
- HTTPS/WSS transport and reverse-proxy deployment, phone answers and push
  notifications, and delegation between agent sessions.
- Optional memory plug-in with scoped search, management and import.
- Session deletion and per-hat purge, with host transcript cleanup receipts.
- GitHub-only alpha: Linux musl (x86_64 and arm64) and macOS arm64 archives,
  a verified installer, corresponding source, licence notices and SBOMs.
  Homebrew, crates.io and GHCR are prepared for the stable release.

Generated with Claude AI — please review before distribution.
