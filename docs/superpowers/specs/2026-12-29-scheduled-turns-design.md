# Turns a session schedules for itself

Status: implemented.

## Intent

An agent that waits for something outside its session (a PR review, a deploy, a
CI run) can only stop and hope that the operator comes back. It should be able
to say "look again in 15 minutes" and be given that turn. The prompt is its own
words. Repeating is the agent's choice in every turn: schedule the next one, or
finish.

## Decisions (Artur, 2026-12-29)

1. A switch per hat, **off** by default. Off cancels what waits in that hat.
2. The agent can schedule (in N minutes or at a time), list and cancel.
3. Each entry runs once. There is no recurring entry.
4. The operator's message does not cancel a scheduled turn and does not wait
   for it.
5. A busy session gets the turn after the current one. An offline host gets it
   once, when it is back.
6. It wakes a session parked for idleness. One parked by hand waits for the
   operator.
7. At least 1 minute and at most 30 days ahead, at most 5 entries per session.
   The length of a loop has no limit, but the UI says which scheduled turn in a
   row it is since the operator's last message.
8. The operator can run it now, edit its time and text, or cancel it.

The look is on the design canvas, page "One session": a collapsed teal block
above the message field with the time and the start of the prompt.

## Approach

A table of its own holds what waits. The worker moves an entry into the
session's dispatch queue only when it is due and can start, so delivery,
resume, receipts and failures stay the queue's.

- **Not in the queue until due.** A delayed head of the queue holds everything
  behind it, also messages from other sessions. A loop would hold them for good.
- **A schema component of its own** (`scheduled_turns`), so release 0.18.0 and
  later still open the database. Triggers delete a session's entries when it is
  closed, archived or deleted, or moves to another hat.
- **Its own origin.** `InputOrigin::Scheduled`. The text is the agent's, so it
  is never operator input: it is no evidence for memory, it does not restart the
  count of turns in a row, and it stays so after the operator edits it.
- **Permission is read again** when the tool is called, when the entry is moved
  and when the turn opens.
- **Who may schedule.** Ordinary sessions. Not a delegated child and not a Work
  attempt: their turns are reported to somebody.
- **Tools** in a built-in server, `hennery_schedule`, delivered like
  `hennery_notifications`: always attached, listing nothing while the switch is
  off.
- **After a usage limit.** With **Auto continue** on, a scheduled turn that the
  limit ended goes on after the reset like the operator's, and stays scheduled
  input. Otherwise the loop would end there unseen.
- **Push.** A scheduled turn that finishes does not notify, or a loop would do so
  every time. One that fails does.

Rejected: a recurring entry with a stop condition. The agent has to judge the
condition anyway, and a forgotten one would go on without it.

## Risks

- A loop spends the plan's limits with nobody watching. The switch is off by
  default and the block shows the count.
- An agent sees the tools from its next start or resume on. The setting says so.
- A collector older than this one cannot read the new origin. It shows such a
  turn as an unrecognised entry. Its database still opens.
