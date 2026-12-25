# Usage on demand: limits read from the hosts without a session

**Goal:** Settings › Usage, the rail and New session show every agent's
current limits on every host without a prompt and without the operator
starting a session.

**Architecture:** The collector asks a host to read an agent's account and
limits (`read_quota`); the host runs a disposable adapter as `probe_catalog`
does (no Hennery session, no outbox, no history) and answers `quota_read`.
The collector keeps the host's reading beside the sessions' reports (a
schema component of its own, `host_quota`), and `GET /api/usage/accounts`
composes both: for a hat, host and agent the newer reading wins. The web
page asks for a refresh on open (readings older than 15 minutes) and on
Refresh; the collector also reads after a host connects.

**Spec:** the dispatcher's brief of 2026-12-25 (agreed behaviour 1–9), on
top of `docs/design/redesign-2026-12/SPEC.md` §8 and §11.8 (fork,
`design/ui-redesign-2026-12`).

## Decisions

1. **One reading per host and agent, for every hat.** The host runs one
   `AgentCommand` (program, args, env) per agent for every hat
   (`HostConfig::roster`, `connection.rs` ignores `hat_id` of a start), and
   an agent's login lives in the agent home that command's env resolves to
   (`agent_home::resolve`). So the login is the same for every hat on that
   host: the frame names the agent only, and the collector files the
   reading under every hat.
2. **Storage without `user_version`.** `quota_reports` was appended to the
   sessions `MIGRATIONS` list, which bumps `user_version`; the brief forbids
   that. `host_agents` (#521, same stack) is a schema component
   (`hennery_kernel::db::migrate_component`), which a binary from before
   leaves alone. The host readings follow `host_agents`. *To confirm with
   the dispatcher.*
3. **An empty or failed reading changes nothing.** A report is stored only
   when it names an account or a limit, or when the adapter said explicitly
   that nobody is signed in (`auth/status` not `authenticated`, Grok's
   `methodId` null, or `session/new` answering `-32000`). "Not signed in"
   in the UI comes from such a stored report only; a failure keeps the last
   card and is named once.
4. **One read at a time per host and agent.** The collector joins a request
   to the read in flight; a read finished less than 30 s ago is not repeated;
   two adapters at most run at once per host (collector and host both).
   After a host connects, only agents whose newest reading is older than
   5 minutes are read.
5. **Only enabled, installed agents.** The pairs come from the host's
   `agents` report (`enabled && launchable`); an adapter that advertises
   neither `quota` nor Grok's billing is `unsupported`, silently.
6. **Compatibility.** Capability `quota_read`. A host of 0.19.0 or earlier (without it) is left as
   today; the collector sends it no `read_quota`.
7. **The host's read.** `initialize`, then `auth/status` + `quota/status`
   (or `_x.ai/auth/info` + `_x.ai/billing`) with no session; if that gave no
   limit, `session/new` (no MCP servers, the profile's `_meta`) and the same
   reads again; the adapter is terminated. Codex answers before a session;
   Claude needs the session; Grok is checked live.

## Tasks

### Task 1: protocol

- `Capability::QuotaRead` (`quota_read`); `CollectorFrame::ReadQuota {
  request_id, agent }` (probe, needs `QuotaRead`); `HostFrame::QuotaRead {
  request_id, agent, report: QuotaReport }` (probe reply).
- `HatAccount.session_id: Option<String>` (absent: the host's own reading).
- `UsageAccounts.reads: Vec<QuotaRead>` (default, skipped when empty);
  `QuotaRead { host_id, agent, outcome: QuotaReadOutcome, code:
  Option<String> }`; `QuotaReadOutcome: read | fresh | unsupported |
  failed`; `RefreshUsageRequest { max_age_secs: Option<u64> }`.
- Tests in `crates/hennery-proto/tests/frames.rs`; regenerate
  `web/src/generated/protocol.ts` and the schema.

### Task 2: host

- `session.rs`: `disposable_connection` shared by `probe_catalog` and the
  new `probe_quota_read(command, cwd, profile, bound) ->
  anyhow::Result<QuotaReport>`; `read_quota_parts(conn, quota, auth,
  billing)` shared with `probe_quota`.
- `quota_read.rs`: `QuotaReads` (2 slots, one per agent, bound 40 s) with
  `read(agent, command, profile, cwd) -> Result<QuotaReport>`; errors
  `busy`, `timeout`, `quota_unsupported`, `empty`, `adapter_failed`.
- `connection.rs`: `Probes.quota`, the `ReadQuota` arm (`unknown_agent` when
  the roster has no command), `Capability::QuotaRead` in `hello`.
- Fake adapter options (`hennery-testkit`): `quota_needs_session`,
  `quota_delay_ms`, `quota_exit`.
- Tests: `crates/hennery-testkit/tests/usage_on_demand.rs` (host part):
  connection-wide, session needed, unsupported, slow, empty, crash,
  signed out.

### Task 3: collector

- `host_quota.rs`: component `host_quota`, table `host_quota_reports`;
  `record_host_quota`, `host_quota_rows`; in `owner_filter` `SOURCES`.
- `account_usage.rs`: `compose(rows, host_rows, hat_ids, hosts,
  generated_at)`; newer wins per hat, host and agent; host rows for every
  hat; `reads` carried through.
- `quota_reads.rs`: `QuotaReads::new(min_interval, timeout)`,
  `refresh(state, max_age, host) -> Vec<QuotaRead>`, `read(state, host,
  agent)`, `on_agents(state, host, conn_id)`; `AppState.quota_reads`.
- `ws.rs`: `HostFrame::QuotaRead` as a probe reply; the first `agents` of
  a connection starts `on_agents`.
- `api.rs`: `POST /api/usage/accounts/refresh`.
- Tests: store (component beside `user_version`), compose, and the
  collector part of `usage_on_demand.rs`: connect trigger without a
  session, two requests at once, old host, host gone mid-read, a failure
  keeps the last reading.

### Task 4: web

- `api/usage.ts`: `refreshAccountUsage(client, maxAgeSecs?)`.
- `useAccountUsage`: takes a refreshed `UsageAccounts` from a window event.
- `Usage.tsx`: POST on open with `max_age_secs: 900`, Refresh posts with
  none; the button reads "Refreshing…" while it runs; failures as one
  status line ("Could not read Codex on neura-dev."); texts of the empty
  page and the hat table.
- Tests: `Usage.test.tsx`; e2e `web/e2e/usage.spec.ts` on a real host and
  collector (a reading without a session, Refresh, a host whose adapter
  fails).

### Task 5: changelog, docs, battery, live trial

- `CHANGELOG.md` under Unreleased, after #522's entry.
- fmt, clippy, Rust tests, vitest, typecheck, codegen `--check`, e2e
  (usage, agents-on-hosts, history, shell).
- Live: a collector and host built from this branch in temporary
  directories, `HENNERY_*` cleared, the manifest's adapters (Claude ACP
  0.119.2, Codex ACP 2.18.0, Grok 1.0.116), the operator's own CLI logins.
