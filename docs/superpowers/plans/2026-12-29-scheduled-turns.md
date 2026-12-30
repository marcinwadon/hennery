# Scheduled turns Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task.

**Goal:** a session can queue its own later turn; the operator sees and controls it.

**Architecture:** a `scheduled_turns` schema component holds waiting entries. The
reconciliation worker moves a due one into `session_dispatch_queue` with
`InputOrigin::Scheduled`. A built-in MCP server and operator routes write it.

**Tech Stack:** Rust (rusqlite, axum), React 19, TypeScript.

**Spec:** `docs/superpowers/specs/2026-12-29-scheduled-turns-design.md`

## Global Constraints

- Hat switch absent = off. 1 minute to 30 days. 5 entries per session. Prompt at most 16 KiB.
- The store's own migration list must not grow (`schema_compat.rs`).
- Generated files come from `gen` and `gen-view`, never by hand.

## Review Focus

- The switch goes off between release and dispatch: the turn does not run.
- The host is away for hours: one turn when it returns, not several per entry.
- Several entries due at once: one turn each, in order of time.
- An operator's message is queued or being answered when an entry is due.
- An edit or cancel races with the release: a clear refusal, no lost text.

---

### Task 1: Store and release

**Files:** create `crates/hennery-sessions/src/scheduled_turns.rs`,
`crates/hennery-sessions/tests/scheduled_turns.rs`; modify `plugin.rs`, `rest.rs`
and `codegen.rs` in `hennery-proto`, every exhaustive match on `InputOrigin`,
`prompt_queue.rs`, `peer_messages.rs`, `delegation_worker.rs`, `delegation_attention.rs`.

**Produces:** `rest::ScheduledTurn { id, at, created_at, text, in_a_row, edited }`,
`rest::EditScheduledTurn { at, text }`, `InputOrigin::Scheduled { schedule_id }`;
`Store::hat_scheduled_turns(hat, change)`, `schedule_turn_in`, `scheduled_turns(session)`,
`edit_scheduled_turn`, `run_scheduled_turn`, `cancel_scheduled_turn`,
`release_scheduled_turns(&Hub, now_ms)`.

- [ ] Tests for every line of Decisions 1 to 8 and of Review Focus, seen failing
- [ ] Implement, tests pass, commit

### Task 2: Agent tools

**Files:** modify `scheduled_turns.rs`, `builtin.rs`, `session_tools.rs` (codes and
messages), gateway `session.rs`; test `tests/scheduled_turn_tools.rs`, gateway `tests/builtin.rs`.

**Produces:** `session_schedule_turn {prompt, in_minutes | at}`, `session_scheduled_turns {}`,
`session_cancel_scheduled_turn {id}` at `/mcp/builtin/schedule`.

- [ ] Tests: nothing listed while off, bounds, both or neither time refused, other session's id not found
- [ ] Implement, tests pass, commit

### Task 3: Operator API and streams

**Files:** `api.rs`, `view.rs`, `family.rs`, `hennery-view` `api.rs` and `codegen.rs`, testkit `auth.rs`.

**Produces:** `GET /api/sessions/{id}/scheduled-turns`, `PATCH|DELETE .../{turn}`,
`POST .../{turn}/run`, `GET|PUT /api/hats/{id}/scheduled-turns`, SSE `scheduled_changed`
with `ScheduledTurn[]`, `SessionSummary.next_scheduled_at`.

- [ ] Tests, implement, regenerate types, commit

### Task 4: Web

**Files:** create `web/src/components/ScheduledTurns.tsx` and its test; modify
`Session.tsx`, `SessionHeader.tsx`, `SessionRow.tsx`, `UserTurn.tsx`, `settings/Hat.tsx`,
`useSessionItems.ts`, `api/turns.ts`, `tokens.css`, `session.css`, `shell.css`.

- [ ] Component tests (collapsed text, overdue wording, more than two, edit, refusals), implement, screenshots light, dark and phone, commit

### Task 5: Changelog, README, full checks
