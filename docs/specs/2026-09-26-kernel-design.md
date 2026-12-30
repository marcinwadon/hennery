# hennery — kernel (subsystem spec)

- **Date:** 2026-09-26
- **Status:** Draft. Amended 2026-10-01 to match what plans 3a (host
  pairing), 3b-i, 3b-ii and 3b-iii (operator auth, `owner_id`) and 3c
  (passkeys) built, and the decisions confirmed with them. Where a section
  still describes something not built yet, it says so.
- **Refines:** [architecture spec](2026-09-25-hennery-architecture-design.md) §4
  (data model), §7 (auth and pairing), §8 (hats), §9 (kernel), §12.4
  (backups). Consumed by the [ACP core](2026-09-26-acp-core-design.md),
  [MCP gateway](2026-09-26-mcp-gateway-design.md) and
  [frontend](2026-09-26-frontend-design.md) specs.

The kernel is the `hennery-kernel` crate: what every mode of the collector needs
regardless of whether sessions or the gateway are enabled — operator auth,
host pairing and identity, hats, push delivery, outbound HTTP policy,
settings, storage and configuration.

---

## 1. Storage

- One SQLite database, `<data>/hennery.db`, WAL mode, `rusqlite` with the
  bundled SQLite (no system library; static builds). `secure_delete` is on: a
  deleted row's bytes are overwritten, not left in free pages (plan 9a).
- **One writer thread** owns the write connection and receives work over a
  channel; reads use a small pool. This serialises writes by construction,
  which idempotent ingest (ACP core §8) relies on.
  *Built so far:* no writer thread. The operator, the host registry and the
  sessions store each hold their own connection to `hennery.db`, and every
  transaction is `IMMEDIATE`: it takes the write lock as it begins and waits
  out a 5 s busy timeout. (A deferred transaction that reads first would fail
  its first write with `SQLITE_BUSY_SNAPSHOT`, which the timeout does not
  cover.)
- Raw descriptors for the database and SQLite sidecars stay pinned to the
  process ownership object until all its SQLite connections have closed.
  Reopens reuse those descriptors for permission checks. On POSIX, closing
  any descriptor for an inode releases that process's locks on it, including
  SQLite's database and shared-memory dead-man-switch locks. Ownership teardown
  and reacquisition are serialized; a security check must not invalidate a
  live SQLite connection's locks. Connection closes also hold the owner gate
  so SQLite's last-close sidecar removal cannot race open/security checks.
- Migrations are embedded SQL lists, one per component sharing the file: the
  sessions store keeps its version in `user_version`, the kernel's tables in a
  `schema_versions(component, version)` row. Each step reads the version in
  its own `IMMEDIATE` transaction, so two connections migrating one file apply
  it once. They run at startup before anything listens. A database (or a
  component) newer than the binary refuses to start with a clear message
  (downgrades are not supported).
- Every table has `owner_id` (umbrella §4); `owners` names its owner in `id`,
  and `schema_versions` (bookkeeping) has none. In v1 it is always the single
  owner's id and every query filters by it. Each component binds to the
  database's owner when it opens (the oldest row of `owners`, by `created_at`
  then `id`, the one query that does not filter); teams would take it from the
  request instead, and the statements already name it.
- **Data directory:** `$HENNERY_DATA_DIR`, else `$XDG_DATA_HOME/hennery`
  (Linux) / `~/Library/Application Support/hennery` (macOS); a host on the same
  machine keeps its own files there too (distribution §8; under `hennery up`
  in `<data>/collector` and `<data>/host`). Collector contents:
  `hennery.db`, `master.key`, `vapid.key`, `config.toml`, `admin.sock`,
  `setup-url` (until setup), `attachments/` (ACP core §7).

### 1.1 Kernel tables

```sql
owners(id TEXT PK, contact NULL, created_at, set_up_at NULL)  -- made at first start (§3.1)
password_credentials(owner_id PK, phc TEXT, updated_at)
passkeys(id TEXT PK, owner_id, credential_id UNIQUE, credential JSON, sign_count,
  label, created_at, last_used_at NULL)                       -- §3.2
auth_sessions(id_hash PK, owner_id, user_agent, created_at, last_seen_at,
  last_step_up_at NULL, expires_at)
hosts(id TEXT PK, owner_id, name, public_key, default_hat_id, platform,
  host_version, capabilities JSON, agents JSON, workspace_roots JSON,
  last_doctor JSON, last_seen_at, created_at, revoked_at NULL)
pairing_codes(code_hash PK, owner_id, created_at, expires_at, used_at NULL)
settings(owner_id, key, value, PRIMARY KEY(owner_id, key))   -- public_url, default_hat_id
hat_session_tools(owner_id, hat_id, delegation_enabled, revision, PRIMARY KEY(owner_id, hat_id))
project_recents(owner_id, host_id, hat_id, path, last_used_at,
  PRIMARY KEY(host_id, hat_id, path))
push_subscriptions(id TEXT PK, owner_id, endpoint UNIQUE, p256dh, auth, device_label,
  auth_session, created_at, expires_at NULL, last_success_at NULL,
  last_error NULL)                                            -- §6
hat_push_policies(hat_id PK, owner_id, muted, details, generic_title,
  FK(hat_id, owner_id) -> hats ON DELETE CASCADE)             -- §6
purged_hats(hat_id PK, owner_id, purged_at)                  -- §5.5
```

`hats` and `hat_path_rules` are in §5.1; a hat's logo is three columns of
`hats` there (plan 4d-B2).

Times are integer Unix seconds; the REST API shows RFC 3339.
`hosts.public_key` (lowercase hex) is unique, across owners too.
`passkeys.credential_id` is unique across owners, so one credential never signs
in to two accounts; `sign_count` is the counter last accepted (§3.2) and
`credential` is `webauthn-rs`'s `Passkey`.
The VAPID contact is `owners.contact` (§6). `push_subscriptions.auth_session`
is the signed-in session that subscribed (`auth_sessions.id_hash`); a
subscription's `endpoint` is unique across owners, like a credential id.

*Built so far:* `hosts` lacks `default_hat_id` (hats), `agents`,
`workspace_roots` (`probe_agents`) and `last_doctor`. `push_subscriptions` and
`hat_push_policies` are kernel migration 9 (plan 10a); `purged_hats` is kernel
migration 10 (plan 9c).

## 2. Configuration

Precedence: CLI flags > environment (`HENNERY_*`) > `<data>/config.toml` >
defaults. Settings that the operator edits in the UI (`public_url`, push
policy) live in the database, not in the file. Secrets are never accepted as
CLI flags (they would show in process listings); they come from files, the
environment, or systemd credentials. (A pairing code, single use and short
lived, may be `host join`'s argument; left out, it is read from stdin, §4.1.)

`config.toml` is read, never created. It has `proxy_client_ip_peers` (below), `listen` (§7) and
`public_url`, which also takes `--public-url` / `HENNERY_PUBLIC_URL`. An
unknown key, an empty `listen`, an empty `HENNERY_LISTEN` or a file its group
or others can write stops the start, naming the source. Before setup the
configured `public_url` is the setup link's base (§3.1); once set up, the
stored one stays in effect, and a configured one that differs only produces a
warning naming `hennery admin reset-public-url` (§4.2).

`proxy_client_ip_peers` defaults to empty and accepts at most eight exact
unicast IP addresses, with no duplicates after mapped-IPv4 normalization.
Only those TCP peers may assert one bare IP in `Hennery-Client-IP`; malformed
or duplicate fields are 400 before authentication. A missing field falls
back to the peer. Unconfigured peers' fields and all standard forwarding or
identity headers are ignored. This resolved address charges and clears
enrollment, password login/step-up and passkey login budgets, preserving
their existing bounds and IPv6 /64 grouping. It grants no authentication,
Origin or cookie exemption. The final proxy must overwrite every incoming
instance from its connection peer, with backend access restricted. See the
[WSS design](2026-10-14-wss-design.md) §5.2 and the W2 public deployment gate.

## 3. Operator authentication

### 3.1 Setup

- **The first start creates the owner** (`owner-` and 16 random hex digits)
  with no login method, so what is written before setup (`up`'s pairing code
  and host, §4.2) already has an owner. Setup completes it and sets
  `owners.set_up_at`; of two racing setups one wins and the other is told
  setup is done. "Set up" means `set_up_at` is set: before it no login opens a
  session and the admin resets (§4.2) refuse.
- Until set up: generate a 256-bit setup token and write
  `<public_url or http://localhost:PORT>/setup#<token>` to `<data>/setup-url`
  (mode 0600; the base is the configured `public_url`, §2, else the first
  listener's port). The token is in the fragment, so it never reaches a
  request line, a log or `Referer`; it leaves the browser only in the
  `POST /api/setup` body. The full link is printed to the terminal **only when
  stdout is a TTY**; otherwise (service, container) only the path of the
  `setup-url` file is logged, so the token never lands in a log collector.
  (`hennery admin setup-url`, §4.2, prints it on request, terminal or not.)
  Valid for 1 hour, single use; a restart before setup issues a new one and
  invalidates the old.
- Only the token's hash is kept, in memory. The file is written once the
  listener is bound, created 0600 under a temporary name and renamed into
  place, so a link at `setup-url` is replaced, never written through. It is
  removed when setup succeeds, and at any start once set up.
- The setup form sets the owner password, `public_url` (pre-filled from the
  request's origin, must be `https://` or a loopback `http://` origin), and the
  name of the default hat; it then offers passkey registration.
- `POST /api/setup {token, password, public_url}`: `Origin` must equal the
  submitted `public_url`'s origin (there is no stored one yet); a missing one
  is refused. Checks in order: the URL's shape (400 `invalid`), `Origin` (403
  `origin_mismatch`), an owner already set up (409 `already_set_up`), the
  token (401 `invalid_setup_token`: unknown, used or expired), the password
  (400 `invalid`). The token is used up only when the owner's row commits.
  201 `{public_url}` with the session cookie; the session counts as stepped up
  (§3.4), so setup's passkey offer needs no second check.
- **`public_url`** is stored as its origin as a browser serialises `Origin`
  (lowercase scheme and host, no default port, no trailing slash, IDNA
  punycode) and compared as a plain string. No path, query, fragment or
  credentials. Loopback means `localhost`, `127.0.0.0/8` or `[::1]`. A stored
  value that no longer parses stops the start.
- `/setup`, `/setup.js` and `/api/setup` answer with `Referrer-Policy:
  no-referrer` and `Cache-Control: no-store`.

*Built so far:* the setup page is a static page of the kernel's (until the
frontend), and `SetupRequest` has no default hat name; hats add it.

### 3.2 Login

- **Password:** Argon2id (PHC string, `password-auth`), verification on a
  blocking thread; at least 12 characters, at most 1024 bytes; at most two
  hashes or verifies at once, in two pools of one: logins, and step-ups with
  the admin socket's reset, so a login flood never delays a signed-in owner's
  step-up. Each pool lets four more checks wait; past that a check is refused
  at once with 503 `auth_busy` and `Retry-After: 1`, before it is counted
  against the address. A check's place stays taken until its verify ends,
  even if the client goes away. `POST /api/auth/login {password}` → 204 with
  the cookie, or 401 `invalid_password`. Login attempts are rate limited per
  client address (5 wrong passwords per minute, then a 60 s lockout doubling
  up to 1 h: 429 `rate_limited` with `Retry-After`); only a success clears the
  address. Constant-time failure path: an attempt that is neither busy nor
  rate limited runs exactly one Argon2 verify (against a dummy hash before
  setup); a limited one runs none, so the right password gets 429 too.
- **Rate limits** (here and §4.1) key on the canonical client address, IPv6
  per /64 and all of `127.0.0.0/8` as one; every attempt counts the moment it
  starts, so a parallel burst gets no more in than the budget. State is in
  memory, bounded, and a restart clears it; past capacity (4096 addresses) a
  live entry is never evicted: a new address shares its prefix's budget (an
  IPv4 /24, an IPv6 /48; at most 1024 prefixes), and past those one overflow
  budget, so rotating addresses gains at most (4096 + 1024 + 64 + 2) budgets
  a window. Loopback always keeps an entry of its own, and so do the last 64
  addresses that succeeded (known addresses): a flood cannot push the
  owner's usual address into a budget it has locked. Password and passkey
  login share their known addresses (a sign-in by either protects both),
  each keeping its own counts, which the other's success never clears.
  Known is no exemption: the same budget applies, and the credential is
  checked as always.
  `X-Forwarded-For` is not trusted. Behind an unconfigured proxy every
  client shares its budget; §2's exact-peer, dedicated-header policy
  provides address-only attribution.
- **Passkeys:** `webauthn-rs` with RP id and origin derived from `public_url`;
  subdomains and arbitrary ports not allowed. The RP id is `public_url`'s host
  exactly (not a registrable parent) and its origin the only one accepted; a
  `public_url` at an IP address has no RP id, so every passkey start answers
  409 `passkeys_unavailable` and the password works as before. No attestation
  is asked for; user verification is required.
  - **Ceremonies** are kept in memory, keyed by a random 256-bit ceremony id:
    single use (a finish takes it, whatever it then finds), 5 minutes, bound
    to the session that began it (registration, step-up), at most one per
    session and kind. Login ceremonies have a pool of their own, so a flood of
    login starts never pushes out a registration or a step-up. A login
    start first reserves its place, under the lock that checks there is
    one, and only then counts against the passkey budget: a start refused
    busy is never counted, however many race for the last place. No live
    login is ever pushed out, for its whole 5 minutes, not even for a start
    from its own rate-limit key (browsers behind one NAT share one): a
    client keeps at most eight live logins (loopback has no such cap, since
    behind a proxy that names no client it is everyone); unknown clients of
    one prefix (an IPv4 /24, an IPv6 /48, as §3.2 aggregates them) at most
    64 together, so one site's many keys cannot fill the pool; and the pool
    1024, of which 64 only for addresses that signed in before (§3.2's known
    addresses), whose logins no prefix quota counts or limits. Past any of
    these, a start answers 503 `auth_busy` with `Retry-After: 1` until one
    ends. A flood can delay a new login, not end one under way: a flood
    spread over 15 or more prefixes can still keep unknown addresses from
    starting a passkey login, while known addresses and password login go
    on. A login start whose reserved place a reset or `public_url` change
    cleared meanwhile was counted, and answers 409 `passkeys_unavailable`. A restart drops them. An unknown, used or
    expired
    ceremony answers 400 `invalid_ceremony`.
  - Several passkeys per owner, each with a label (1–64 characters, no control
    characters) and last-used time, listed in registration order. In v1
    passkeys add to the password and never replace it, so every passkey is
    removable.
  - **Login** is username-first: `login/start` offers every passkey of the
    owner's (`allowCredentials`), or answers 409 `no_passkeys`; discoverable
    login is not offered. Passkey login starts have their own per-address
    budget (30 a minute, then the same lockout), so a password lockout does
    not stop passkey login. Passkey step-up is bound to its session and has
    no limiter. A refused assertion answers 401 `passkey_refused`.
  - **Counter:** a login or step-up must send a signature counter above the
    one stored, unless both are 0 (synced passkeys); it is compared and set in
    the finish's transaction. A counter that does not move on is refused,
    writes nothing and logs a warning naming the passkey; the passkey is not
    disabled (that would hand a clone's holder a lever).
- **Sessions:** server-side (`auth_sessions`: random 256-bit id hashed at
  rest). Cookie `__Host-hennery_session` on HTTPS, `hennery_session` on a
  loopback `http://` `public_url`: `HttpOnly`, `Secure` (from `public_url`'s
  scheme, never from the peer address), `SameSite=Strict`, `Path=/`,
  `Max-Age` 30 days. Only the scheme's own name is read: on HTTPS an
  unprefixed `hennery_session`, which a sibling subdomain can set for the
  parent domain, is ignored, so a browser holding one from before the prefix
  signs in again. 30-day sliding expiry; use slides it at most once a
  minute, and a slid response re-sends the cookie. Up to four session
  cookies in a request are tried in order (another service on the same
  loopback host can plant a same-named one). Expired rows are pruned when a
  session opens; `User-Agent` is stored without control characters, at most
  256 characters. A login, password or passkey, opens a stepped-up session
  (§3.4), and only while the credential it checked is still current (the same
  statement), so a login checked just before a reset opens no session after
  it.
  - Settings lists sessions and can revoke them: `GET /api/auth/sessions`
    lists the live ones, most recently used first, with `current`;
    `DELETE /api/auth/sessions/{id}` (step-up) answers 204, or 404 for an
    unknown or expired one; revoking the request's own session clears its
    cookie. `POST /api/auth/logout` needs no session: 204, cookie cleared.
  - **Ending a session** (revoke, logout, expiry, a reset) ends every stream it
    holds open. Expiry is re-checked against the wall clock at least hourly,
    since the monotonic clock skips a suspend.
- **Changing `public_url`** changes the OAuth redirect URI: OAuth
  registrations must be redone. It changes the passkey RP id only when the
  host name changes; then it removes every passkey in its transaction, since
  authenticators scope them by RP id. A move to another port or scheme keeps
  them; they sign in at the new origin only. Every ceremony under way ends
  either way, and every finish re-reads the relying party under the database
  lock, so a change lands wholly before or after it. Settings says so before
  saving, and the change requires step-up (§3.4).
  - `PATCH /api/settings {public_url}` and `hennery admin reset-public-url`
    (§4.2) run one operator function, in one transaction: the value checked
    as setup checks it, the row and the cached origin replaced, every
    session ended (the caller's too) and so every stream and push
    subscription, the passkeys removed on a host-name change, every
    ceremony ended. The same origin again is a change like any other. A
    `contact` in the same body is set in the same transaction, or nothing
    is.
  - The API's write re-checks the caller's session, live and stepped up,
    as its first statement: a session revoked or a password reset after the
    request's checks changes nothing (401 `unauthenticated`, cookie cleared;
    or 403 `step_up_required`).
  - It answers 200 with the settings and `public_url_changed
    {sessions_ended, passkeys_removed}`, and clears the session cookie as
    the old `public_url` set it (`Secure` or not), since the answer goes to
    the old origin. It is logged at `warn` with the old and new origins.
  - From then on the old origin is refused (§3.3), so a wrong value locks
    every browser out; the way back is `hennery admin reset-public-url` on
    the collector's machine. A request already past the `Origin` check when
    the change lands still runs (any request already in flight; recorded,
    not closed). So does a password login checked before it: its session
    outlives "every session ended", and proves the password anyway.

*Deferred:* identity from a fronting proxy. A header trusted by peer address
is forgeable by any local process when the proxy runs on loopback; a later
version may accept signed assertions only (umbrella §7.1, §15).

### 3.3 Origin rules and CSRF

The session-bound MCP delivery design owns the opt-in built-in endpoint.
`GET/PATCH /api/hats/{id}/session-tools` use these browser rules; PATCH also
requires step-up. Every flag transition advances the revision. Enabling takes
effect on a fresh start/resume; disabling immediately denies built-in access
and cuts its separate grant watches without revoking external mounts. D2/D3
attach queued cancellation and operator attention to that same revision fence.

State-changing endpoints accept only `application/json`. `Origin` is checked
per route class:

| Route | Authentication | `Origin` |
|---|---|---|
| Browser routes, state-changing methods (every method but `GET` and `HEAD`) | Session cookie | Must match `public_url`; a missing `Origin` is rejected. Same rule on every listener (§7) |
| Browser routes, `GET` (JSON, SSE streams, attachments, logos) | Session cookie (`SameSite=Strict`) | Browsers do not send `Origin` on same-origin `GET`s, so these check `Sec-Fetch-Site` instead: `same-origin` or `none` accepted, anything else rejected; a present `Origin` must match |
| `GET /api/hosts/ws` | Unauthenticated until a valid `hello` proof (ACP core §3.5) | Exempt |
| `POST /api/setup` | Setup token (§3.1) | Must equal the submitted `public_url`'s origin; a missing `Origin` is rejected |
| `POST /api/hosts/enroll` | Pairing code | Exempt |
| `/mcp/{slug}` (external gateway proxy) | Bearer token | Exempt |
| `/mcp/builtin/hennery` (collector-local session MCP) | Live session bearer and its delivered delegation revision | Missing Origin accepted; a present Origin must exactly equal `public_url` origin, including GET/DELETE; no cookies or CORS |
| `GET /api/mcp/oauth/callback`, `GET /api/mcp/oauth/callback.js` | `state` plus the flow cookie (gateway §4.3); the script is static, no data | Exempt |
| `/healthz`, `/readyz` | None (no data) | Exempt |
| `GET /setup`, `GET /setup.js` (static, no data) | None | Exempt |

- State-changing means every method but `GET` and `HEAD`: `OPTIONS` is refused
  like `POST`, and hennery serves no CORS. Before setup every state-changing
  browser request is refused, 403 `setup_required`.
- A wrong or missing `Origin` answers 403 `origin_mismatch`; a non-ASCII one
  matches nothing. A `Content-Type` other than `application/json` (parameters
  allowed), or a body without one, answers 415 `unsupported_media_type`; a
  body-less request needs none.
- On `GET`/`HEAD` a missing `Sec-Fetch-Site` is accepted (curl, older
  browsers), which relies on **no `GET` or `HEAD` route changing state**; any
  value but `same-origin`/`none` answers 403 `cross_site`.
  - **The one exception** (plan 8f): `GET /api/mcp/oauth/callback` changes
    state (it stores an OAuth grant), authenticated by `state` plus the flow
    cookie (gateway §4.3), never by the session cookie. Its router sits
    outside the browser-`GET` `Sec-Fetch-Site` layer, since the vendor's
    redirect arrives `cross-site` and would otherwise get 403; it is
    Origin-exempt, as is its static script `GET /api/mcp/oauth/callback.js`.
    No other `GET` may change state.
- These rules run before the cookie check, so a cross-origin request gets 403
  before 401 `unauthenticated`.
- `/api/setup` and `/api/auth/*` read at most 16 KiB of body; more is 413
  `body_too_large`, before any parse or password check.
- A JSON body these routes or enrollment refuse keeps its status (400, 413,
  415, 422) with a fixed `ApiError` (`invalid_body`, `body_too_large`,
  `unsupported_media_type`), never the parser's message, which would quote the
  request back. *Built so far:* the session API still answers with the
  parser's text.

### 3.4 Step-up authentication

Some actions require a password or passkey check within the last **5
minutes** (`auth_sessions.last_step_up_at`), even inside a valid session:

- minting pairing codes;
- creating or deleting gateway connections, or editing their URLs,
  credential kinds, credentials, static header or prefix, pre-registered
  clients or the "internal network" flag (gateway spec §9);
- local stdio server configuration;
- registering or revoking passkeys; revoking hosts or auth sessions;
- deleting sessions, re-assigning a session to another hat, and purging hats;
- changing a hat (name, colour, the default for new hosts) or its logo
  (setting or removing it; plan 4d-B2), and replacing a host's path rules;
- changing `public_url`.

Without a fresh check the endpoint answers 403 `step_up_required`; the
frontend prompts and retries (frontend spec §3).

Fresh means strictly less than 300 s since `last_step_up_at`; setup and every
login stamp it. `POST /api/auth/step-up/password {password}` → 204, or 401
`invalid_password`; its limiter is its own, with the login policy, so a login
flood does not stop a signed-in owner stepping up and wrong step-ups do not
lock login. A passkey registration is checked at its start, at its finish and
again in its write: the `INSERT` requires the registering session to be live
and stepped up, so a session revoked or a password reset mid-ceremony stores
nothing.

*Built so far:* step-up guards minting pairing codes, revoking hosts and auth
sessions, registering and removing passkeys, the gateway's connections
(creating, deleting, setting a static credential, and a `PATCH` naming the
URL, kind, internal flag, header or prefix; plan 8a), and changing
`public_url` (a `PATCH /api/settings` naming it, checked before anything is
read and again in its write; plan 4d-B4); the other actions get it with their
endpoints.

## 4. Host identity and pairing

### 4.1 Pairing

1. `POST /api/hosts/pairing-codes` (operator, step-up) → code: 8 characters
   from a base32 alphabet without ambiguous characters, displayed as
   `XXXX-XXXX`; TTL 10 minutes; single use; stored hashed.
2. `hennery host join <public_url> [<code>]` on the machine (without the code,
   one line of at most 256 bytes is read from stdin, which keeps it out of
   argv and history; a longer one is refused and never echoed): the
   host generates an Ed25519 keypair (`host.key` in its data dir, 0600;
   distribution §8) and calls `POST /api/hosts/enroll {code, public_key, name,
   host_version, platform}`.
3. The collector creates the `hosts` row with the installation's default hat
   as its default hat and returns `{host_id}`. Transport security is TLS.
4. The host connects (`/api/hosts/ws`) and proves possession in `hello`
   (ACP core §3.5).

- **Codes** are Crockford base32 (40 bits): case, dashes and spaces are
  ignored, `O` reads as `0` and `I`/`L` as `1`. A code is dead exactly 600 s
  after minting, and is spent in the transaction that creates the host.
- **The table stays bounded:** every mint first deletes the spent and expired
  codes, and at most 16 codes are live at once; a mint past that is 409
  `too_many_codes` (the admin socket's mint fails with the same message).
  `hennery up`'s own mint at start (§4.2) is not capped, so live operator
  codes can never stop the all-in-one from pairing its host.
- **Enroll refusals:** a key paired already gets 409 `already_paired`; a
  malformed key, or a name, version or platform outside 1–64 printable
  characters (no control or Unicode format characters), gets 400 `invalid`;
  neither spends the code. A wrong code is 401 `invalid_code`. Host ids are
  collector-minted: `host-` and 16 hex digits.
- **The URL** is `https://`, or `http://` to loopback only, with no path; the
  WebSocket URL is derived from it (`wss`/`ws`, `/api/hosts/ws`). Enrollment
  uses no proxy or redirect. *Built so far (W1):* enrollment, WSS and doctor
  share one native-root or collector-only private-CA TLS policy. An upgrade
  and nonce preflight precedes enrollment; a durable journal written before
  its one POST prevents automatic replay after an ambiguous outcome. See
  [the WSS design](2026-10-14-wss-design.md) §§3–4 for recovery and migration.

**Idempotent:** if a pairing exists, `host join` first sends a probe `hello`
(nothing attached and no `resend_complete`, so the host never becomes ready):
- `hello_ack` or `already_connected`: nothing changes and no code is spent;
- `revoked`: a new key and host id replace the pairing;
- `bad_proof` is ambiguous (a reset or restored collector): `join` refuses
  pending an explicit operator recovery decision. Endpoint or trust changes
  use `host transport set`, retaining the key, id and outbox. Only two
  validated plaintext loopback URLs may alias different names or ports;
  WSS requires exact equality or an explicit secure migration before hello.

Whenever a new identity is written beside an outbox, that outbox is moved
aside as `outbox.db.orphaned-<old host id>` (or `-unpaired`), never deleted.
The new key is written to `host.key.pending` before enrolling, so a directory
that cannot hold it costs no code. An unresolved journal or lone pending
artifact blocks every host entry point and needs id-bound archive recovery
after checking/revoking any possible remote enrollment. Once enrollment answers, `host.toml.pending` is written before
anything is renamed, then the key and `host.toml` are renamed into place, and
nothing after the enrollment deletes the key it enrolled. `host.toml` names the
enrolled public key: loading a pairing rolls a staged `host.toml.pending`
forward only onto the key it names (a crash between the renames), and refuses
a staged or stored `host.toml` whose key is another. A `host.toml` from before
it named its key still loads.

Enrollment is rate limited **per client address** (5 wrong codes per 10
minutes, then a 60 s lockout doubling up to 1 h; §3.2 for how addresses are
keyed); wrong codes never invalidate other outstanding codes. Every attempt
counts the moment it starts, and a success clears the address. A locked-out
address gets 429 `rate_limited` with `Retry-After`, and its code is not
checked, so not spent. A flood from any number of addresses gets at most
(4096 + 1024 + 64 + 2) budgets in a 10-minute window (§3.2), about 8 guesses
each with the lockout: some 41,500 guesses against at most 16 live 40-bit
codes, a chance of about 6 × 10⁻⁷ a window.

### 4.2 All-in-one pairing and the admin socket

`hennery up`'s supervisor pairs its own host with no operator step. When the
host has no pairing yet, the supervisor creates one pipe and hands its write
end to the collector child and its read end to the host child, each as an
**inherited file descriptor**; the supervisor never reads the code. The
collector mints one code once it has migrated and is listening, and writes it
there; the host joins over loopback, and sees end-of-file if the collector dies
first. The code is never on a command line or in the environment. Each child
checks its descriptor at start, before anything else: it must be 3 or above,
open, and a pipe; the host reads at most 256 bytes from it. An existing
pairing gets no pipe: `up` never re-pairs a key the collector does not know.
The host child is handed the collector's current loopback URL, which aliases
the stored one only when both are validated plaintext loopback endpoints.
A stored WSS endpoint refuses this override before hello, without starting
children or minting a pairing code. The code and the host carry the
owner the first start made (§3.1), so a host paired before setup is the
owner's once setup completes.

**A revoked all-in-one host is not re-paired automatically, and does not take
`up` down:** `host run` exits 78 (`EX_CONFIG`), and `up` logs which files to
remove and keeps the collector serving, on every later start too until they
are removed.

The collector listens on `<data>/admin.sock` (Unix socket, mode 0600) for
`hennery admin …` recovery commands (print setup URL, reset password, reset
`public_url`, list hosts, mint a pairing code, restart pending) and for
`hennery backup` / `hennery restore`. **State-changing commands** (backup,
restore, password reset, `public_url` reset, pairing-code minting) require a
typed `yes` on a terminal; without a terminal the CLI refuses and sends
nothing. `setup-url` and `hosts` need none. There is no `--yes`: scripts mint
pairing codes over the HTTP API with step-up. A new password is typed twice on
the terminal with echo off, never as an argument (§2). The confirmation is
enforced by the CLI: it stops accidental and non-interactive use, not a process
that speaks the socket protocol directly (§10).

- **Protocol:** one JSON line each way, at most 16 KiB, within 10 s; anything
  else is answered `refused` and changes nothing. Each connection's peer uid
  must equal the collector's effective uid, or it is dropped unanswered; the
  CLI in turn refuses a socket served by another uid before sending anything.
  Only a command's name is logged, never its arguments; state-changing ones at
  `warn`, with the peer's pid.
- **One collector per data directory:** at start the collector connects to an
  existing `admin.sock`. If it answers, the start fails; if the connection is
  refused (left by a killed collector), the socket is replaced; any other error
  stops the start, naming the path. The socket is bound before the database and
  the setup link, and removed when the collector stops. Two simultaneous starts
  can still race (an `flock` would close that; not taken). When the path does
  not fit `sockaddr_un.sun_path` (104 bytes on macOS, 108 on Linux), the
  collector warns and runs without the socket.
- **The CLI side:** before any prompt, `hennery admin` checks the socket: that
  its path fits `sun_path` (a path too long is named, with the limit, rather
  than reported as a failed connection), that it connects, and that it is the
  same uid's. A connection closed without a request, which that check makes,
  is not answered and not warned about. Each command gets 30 s for connect,
  request and answer; past that the CLI says the outcome is unknown. For
  `hennery up`'s data directory the socket is `<data>/collector/admin.sock`.
- **`setup-url`** returns the live link, or issues a fresh one once its hour is
  up (the old token dies); once set up it fails.
- **`reset-password` is the recovery.** It refuses before setup, takes a
  password as login does (§3.2), replaces the credential (changing nothing
  unless exactly one row was replaced), ends every session and stream, clears
  the login limiters, and **removes every passkey** and ends every ceremony: a
  stolen password alone can register a passkey, so recovery must not depend on
  the owner spotting it. The CLI says so before it asks for the password, and
  reports the sessions ended and passkeys removed. A later change-password
  route must not be the recovery: it keeps the passkeys.
- **`reset-public-url <url>`** refuses before setup, replaces the stored value
  with no restart, ends every session, and removes the passkeys only when the
  host name changes (§3.2). The CLI warns about passkeys before it asks, and
  reports how many it removed. Settings changes `public_url` the same way
  (`PATCH /api/settings`, step-up); this reset is the way back when a wrong
  value there locks every browser out.

### 4.3 Host lifecycle

- Rename, change default hat, **revoke** (step-up). Revoking closes the host's
  connection, rejects future `hello`s with `revoked`, and calls the lifecycle
  hooks (§5.5): sessions are parked and their gateway tokens revoked. The
  host's adapters keep running until it next connects; it is then told it is
  revoked and stops them.
- **Revoke order:** mark the host revoked; revoke its gateway session tokens
  and cut what is open on them at once (plan 8e; a failure is logged and the
  revoke goes on: the hooks revoke them again); kick its connection and wait,
  at most 10 s, until it is unregistered; then call the hooks; answer 200
  `HostItem`. The socket task re-checks revocation right after registering and
  never reconciles or marks a revoked host ready; when a revoked host's socket
  ends, the hooks run again, so a revoke whose wait timed out converges. A
  failed registry check there is retried (after 200 ms, 1 s and 5 s), then
  logged with the remedy: revoke the host again. A
  repeated revoke re-runs every step. A connected host is kicked, so it learns
  of the revoke when it reconnects, at once.
- `last_seen`, versions, platform, capabilities, workspace roots, agent
  availability and the last doctor report are updated from `hello` and
  `probe_agents`. *Built so far:* an accepted `hello` updates `host_version`
  (only if it has enrollment's shape), `capabilities` and `last_seen_at`, which
  is the last accepted `hello`, not liveness; no rename or default hat yet.
  Since plan 8e it also keeps the `hello`'s per-agent `mcp_isolation`
  (`hosts.mcp_isolation`, JSON, `NULL` until such a `hello`), so the host list
  shows each agent's MCP delivery while the host is away (`HostItem`, plan 8e
  decision E7).
- One live connection per host (ACP core §3.5).

## 5. Hats

### 5.1 Model

```sql
hats(id TEXT PK, owner_id, name, colour, created_at,
  logo_mime NULL, logo_bytes NULL, logo_etag NULL)  -- all three or none; push policy: hat_push_policies (§1.1, §6)
hat_path_rules(id TEXT PK, owner_id, host_id, prefix, hat_id, verified BOOL)
```

`hosts.default_hat_id` names each host's default hat. Setup creates one hat; it
is the default for new hosts until changed. A hat referenced by a host default
cannot be deleted; otherwise hats are removed by purge (§5.5).

**Logos** are uploaded as a **PNG only** (≤ 64 KiB decoded, as standard
base64 in a JSON body of at most 96 KiB), and **re-encoded server-side**: the
header alone is read first and an image over 1024 pixels either way refused
before any pixel buffer exists; the first frame is decoded to 8-bit pixels
(palettes and transparency expanded, 16-bit cut) and written afresh as `IHDR`,
`IDAT` and `IEND` only, so no text, metadata, profile, animation or trailing
bytes of the upload survive; the result is at most 256 KiB. SVG is not taken:
a document format served from this origin could run script if its URL were
opened directly, and Rust has no maintained SVG sanitiser; WebP is not taken
either (`image-webp` 0.2.4 sizes a VP8 frame's buffers from the inner header
before the canvas check). The web UI turns an SVG, WebP or JPEG into a PNG in
the browser before it uploads (plan 4d-B2, its security review's ruling B).
They are served from `GET /api/hats/{id}/logo` (a browser `GET`, §3.3) as
`image/png`, chosen by the kind stored, with `nosniff`,
`Content-Security-Policy: default-src 'none'; sandbox; frame-ancestors 'none'`,
`Content-Disposition: inline; filename="logo.png"`,
`Cross-Origin-Resource-Policy: same-origin`, and `Cache-Control: private,
no-cache` with a strong `ETag` (304 when `If-None-Match` names it), so the
URL opened as a page is still an inert image. `HatItem.logo` is that `ETag`,
absent without a logo. `PUT` and `DELETE` need step-up (§3.4); a hat frozen
for its purge takes no new logo (409 `hat_purging`) but can lose its own; the
purge takes the logo with the hat's row. The frontend renders them only as
`<img>`, never inline.

**History limit.** `hat_history(owner_id, hat_id, entries_per_turn)` (schema
component `history`, with the transcript index) holds, per hat, how many
entries of one turn the transcript loads by itself in the hat's sessions: a
whole number from 100 to 100,000, checked by the table and by `PUT
/api/hats/{id}/history` (400 `invalid_limit`); no row is no limit, the
default, and `null` clears it. `HatItem.history_limit` tells it with the hat,
and an entry page of a session in the hat tells it as `limit`. The limit is
the client's alone: the collector keeps every entry and serves any page
asked for, so neither the index nor the agent sees it. `PUT` needs step-up
(§3.4) and a hat frozen for its purge takes none (409 `hat_purging`); the row
goes with the hat's (`ON DELETE CASCADE`).

**Host list.** `hat_hosts(owner_id, hat_id, host_id)` (schema component
`hat_hosts`) holds the only hosts a hat may be used on; no row is every host, the default. `PUT
/api/hats/{id}/hosts` (step-up) replaces the list, at least one paired host,
or lifts it with `null`; `HatItem.allowed_host_ids` tells it. The kernel keeps
one invariant: no host's default hat or path rule names a hat that is not
allowed on that host. A list that would break it is refused (409 `hat_in_use`,
saying where), and so are a default and a rule (409 `hat_not_allowed`). The
hat new hosts get has no list, since a host paired later would be on none.
What a path resolves to is therefore always allowed, for every way to start a
session. The store checks again as it inserts a session, resumes one the list
left behind, or moves one (409 `hat_not_allowed`). A running session goes on.
Revoked hosts do not count.

### 5.2 Resolution

Given `(host_id, path)`:

1. The path is **canonical**: absolute, symlinks resolved, no `.`/`..`, no
   trailing slash. Canonicalisation happens **on the host**, which is where the
   filesystem is (`resolve_path` request, §5.4). Rule prefixes are stored
   canonicalised the same way: resolved through the host when the rule is
   saved, so rules are saved only while their host is connected (409
   `host_offline` otherwise; plan 5b, the security review's B1). A rule for a
   path that does not exist keeps its deepest existing ancestor resolved, the
   rest applied by its text, and is marked unverified; a `..` after the part
   that exists, a dangling symlink there, and a canonical form that is not
   UTF-8 are refused. `~` and `~/…` are the host user's home.
2. Candidate rules are those of that host whose prefix equals the path or is a
   **path-segment prefix** of it (`/p/acme` matches `/p/acme` and `/p/acme/x`,
   never `/p/acme-infra`).
3. The longest candidate prefix wins; with no candidate, the host's default
   hat.

**At start:** `resolve_path` → rule match → the hat is stored on the session
with the canonical cwd → `start_session` (ACP core §4.3). **At resume** the
hat is re-resolved; a mismatch refuses the resume until the operator
re-assigns the session. Re-assignment is allowed for any session with no
running adapter (parked, closed or failed), with a warning, and writes a `hat_reassigned{from, to}` timeline event
(ACP core §4.9).

### 5.3 Where hats are enforced (kernel side)

- Project recents are stored per (host, hat). `GET /api/hosts/{id}/projects`
  returns those of the hat the optional canonical `path` resolves to; without
  a path, optional `hat` selects an existing hat of the owner (empty: 400;
  unknown or another owner's: 404). Without either selector, the host's default
  hat applies. A path takes precedence over a nonempty `hat`. The UI supplies
  its sidebar hat before choosing a path; this never changes path rules or the
  hat used to start a session.
- Push notifications follow the session's hat policy (§6).
- The gateway's `MountPolicy` joins mounts with the principal's hat (gateway
  spec §3.1).

### 5.4 Protocol addition

`resolve_path{path}` → `resolved_path{canonical, exists, is_dir}` (or `error`)
is part of the frame catalogue (ACP core §3.3). It is used for typed paths in
New session, for session start and resume, for rule saving, and by the hat
tester. It goes only to a host that announces the `resolve_path` capability
(409 `resolve_unsupported` otherwise). The collector accepts an answer only in
canonical form (502 `bad_host_answer`); a refusal coded `invalid` is 400, any
other code 502 `host_refused` (plan 5b).

### 5.5 Lifecycle hooks and purge

The kernel defines a `LifecycleHooks` trait with `on_host_revoked(host_id)`
and `on_hat_purged(hat_id)`; `hennery-sessions` and `hennery-gateway` each
implement it, so the kernel never imports either. Hooks must be idempotent: a
repeated revoke, and a revoked host's socket ending, call them again (§4.3).
*Built so far:* `on_host_revoked` and `on_hat_purged`, implemented by the sessions module. The gateway's part of a purge (its connections with their credentials, OAuth clients and mounts, its pending OAuth flows, its stdio sets, its session tokens, their streams cut) runs through `SessionMcp::purge_hat`, first: the purge route and the hook owe the purge's checkpoint, then run the gateway's part, then the sessions' (plan 8e; A15), so a hat stuck frozen cannot reach MCP meanwhile, and a failed gateway part stops the purge before any session is deleted.

**Purge a hat** (`POST /api/hats/{id}/purge`, step-up; the default hat of any
host, revoked ones included, and the `default_hat_id` setting's hat cannot be
purged until they are moved to another hat: 409 `hat_is_default`). As built
(plan 9c):

- **Refused before anything changes:** 404 for an unknown hat; 409
  `sessions_running` while a session of the hat is `starting` or `active` on a
  reachable host (close it first). Sessions no adapter the collector can reach
  holds (presumed parked; active or starting on a host that is away) are
  closed collector-side and deleted, and listed in the result as
  `unconfirmed`: their host closes them when it returns.
- **Freeze first:** one transaction checks the defaults again, records the
  hat in `purged_hats` and deletes its path rules. From then on no session
  starts, resumes or is re-assigned into or out of the hat, and no rule or
  default names it (409 `hat_purging`); `HatItem.purging` shows it.
- **Then** the gateway's hook (plan 8), each session's delete in its own
  transaction, and last the hat row, its project recents and push policies
  with it. A refusal or a crash after the freeze leaves the hat frozen; a
  re-POST finishes the purge. The WAL is checkpointed once, after the last
  delete, the debt recorded before the first (ACP core §4.10).
- **`GET /api/hats/{id}/purge`** previews it (no step-up): the counts of
  sessions, rules and recents, the sessions that would refuse it, and the
  sessions with no hat (`hat_id = ''`), which no purge deletes.
- 200 `PurgeResult {sessions, rules, unconfirmed, host_transcripts}`: the last counts the sessions' agent transcripts on their hosts removed, partly removed and pending, with the pending ids (ACP core §4.10, plan 9d-i).

- sessions: every session of the hat is deleted as in ACP core §4.10;
- gateway: its connections with their grants, mounts, session tokens,
  standalone clients and stdio servers are deleted (gateway §2);
- kernel: its path rules, project recents and the hat row are deleted, and the
  hat is recorded in `purged_hats`;
- hosts: after every handshake the collector sends `forget_hat{hat_id}` for
  each hat in `purged_hats` (kept for good: a host away for any time still
  forgets); the host deletes its composed agent home for that hat (ACP core
  §6) once no process of that hat runs, and only for a `hat-<hex>` id.
  Deletion is idempotent.

## 6. Push

- **VAPID key:** a P-256 key in `<data>/vapid.key`: 32 raw bytes, the private
  scalar, mode 0600. It is made once, written to a temporary name and
  hard-linked into place, so of two starts racing the first key wins, and it
  is **never replaced**: regenerating it would break every subscription
  without a word. A symlink, anything but a regular file (a FIFO is refused at
  once), a file with any group or other permission bit, another length or an
  invalid scalar stops the start; a wrong length names the two ways out:
  restore it, or remove it and subscribe every device again. Its bytes are zeroized; `Debug` and errors
  show the public key or the file name only, never the private key. The data
  directory belongs on a local filesystem (the link needs hard links).
- **The VAPID token (RFC 8292)** is signed by the collector itself with
  `p256::ecdsa`, without a JWT library or an RSA dependency:
  - ES256, deterministic (RFC 6979), as raw `r ‖ s`, 64 bytes, never DER;
    every part base64url without padding;
  - header `{"typ":"JWT","alg":"ES256"}`; the claims exactly `aud`, `exp`,
    `sub`: `aud` is the endpoint's origin (`scheme://host[:port]`, the port
    only when not the default), `exp` 12 hours ahead;
  - `sub` is `mailto:<owner contact>` if set, else the `public_url` origin
    when it is `https`; with neither (an `http://localhost` collector) the
    token has **no `sub`**, never a non-routable placeholder (Apple refuses
    any but `mailto:` or `https:`, and records that as the subscription's
    `last_error`);
  - sent as `Authorization: vapid t=<token>, k=<public key>`, one token per
    (audience, subject), reused until an hour before it expires.
- **The contact** is not asked at setup. `PATCH /api/settings {contact}` sets
  it (no step-up, unless the body names `public_url` too, §3.2), trimmed;
  empty clears it. It is a plain e-mail address
  (ASCII letters, digits and `.+_-` before the `@`, a dotted domain after, at
  most 254 characters), so it goes into `mailto:` unescaped.
- **Subscriptions:**
  - an endpoint is checked when subscribed: `https` only, the default port,
    no user info or fragment, a dotted domain name (IP literals refused,
    including the forms a URL parser normalises), none of the special-use
    suffixes (`localhost`, `local`, `localdomain`, `lan`, `internal`,
    `home.arpa`, `onion`, `test`, `invalid`, `example`, `alt`), at most
    2048 bytes. It is stored and sent to as parsed. `p256dh` must be a valid
    uncompressed P-256 point, `auth` exactly 16 bytes. No allowlist: a
    self-hosted push service (UnifiedPush) is legitimate;
  - the endpoint is a capability URL: never returned by the API, never
    logged (only its host is);
  - subscribing needs a fresh step-up (§3.4). A subscription belongs to the
    signed-in session that made it: revoking or signing out that session
    removes it in the same transaction, and a password or `public_url` reset
    ends every session and so every subscription. An *expired* session keeps
    its subscriptions (marked `signed_out` in the list);
  - at most 32 per owner (409 `too_many_subscriptions`); the same endpoint
    again replaces its keys, session and expiry and keeps its id (200, a new
    one 201); another owner's endpoint is 409 `endpoint_taken`; an
    `expirationTime` already past is refused;
  - **rotation** (`pushsubscriptionchange`, which has no page to step up on):
    `POST /api/push/subscriptions/rotate {old_endpoint, subscription}` needs
    the owner's session but no step-up, and replaces only a subscription whose
    old endpoint the owner has, keeping its id. It moves a subscription, never
    adds one;
  - a sign-out racing the subscribe is 401; a device label is 1–64 printable
    characters, else the endpoint's host; the push routes read 16 KiB of body
    at most.
- **Policy** per hat, a `hat_push_policies` row that goes with its hat:
  `muted` (nothing is sent); `details` (the agent's question title as the
  body); `generic_title` ("Session needs your answer", "Session finished",
  "Session failed": nothing of the session's own, and no body unless
  `details` is also set, which still shows the question's title). Default, and
  for a hat with no row or one that no longer exists: not muted, no details,
  the session title shown. Setting it needs no step-up: the payload is
  encrypted to the browser, so a policy changes what a lock screen shows, not
  what leaves hennery in the clear. The question's title is agent text (a
  command line can hold a secret): Settings says so next to `details`. Triggers are defined by the modules that
  own them (ACP core §10, gateway §7); they queue a `Notice` in a per-tag
  coalescing queue (256 tags, the latest notice per tag) that never blocks
  ingest.
- **Delivery** (plan 10b-ii), one notice after another; a notice's
  subscriptions at most 8 at once:
  - expired subscriptions (past `expirationTime`) are removed first and sent
    nothing;
  - the payload `PushPayload {title, body, url, tag}` (JSON) is padded with
    trailing spaces to the next 512 bytes, at most 3993 (RFC 8291's room in
    4096), and encrypted to the browser (RFC 8291, aes128gcm) with
    a bounded RFC 8291 adapter over `p256` ECDH and HKDF-SHA256, with
    `ece-native` providing RFC 8188 record encryption;
  - headers `TTL: 3600`, `Urgency: high` for "needs your answer" and `normal`
    otherwise, `Content-Encoding: aes128gcm`,
    `Content-Type: application/octet-stream`, the VAPID `Authorization`;
    never `Topic`, which the push service would see;
  - sent through the collector's one egress client, public addresses only
    (§7.1): a non-public address is refused before anything is sent, and DNS
    rebinding with it. The collector builds one `Egress` before it serves; the
    gateway will share it (agreed with plan 8);
  - 2xx records `last_success_at` and clears `last_error`; 404 and 410 remove
    the subscription; 429, a 5xx, a timeout or a failed connection is tried
    again after 1 s and 4 s, or after the service's `Retry-After` (seconds
    only) when longer, up to 10 s. Each try has 10 s and a subscription 30 s
    in all: a retry that could not finish within it is not made. Any other
    answer, and the egress policy's refusal, is final and keeps the
    subscription;
  - an outcome is recorded only on a subscription that still has the endpoint
    pushed to, so a rotation meanwhile keeps the new one;
  - `last_error` is a short reason of delivery's own (a status code, "could
    not be reached"), never the endpoint or the service's answer;
  - a slow or silent push service holds the queue up 30 s per round of 8 at
    most; a notice whose every one of 32 services is silent, about 2 minutes.

**Security amendment (2026-10-24):** `p256` 0.14 and `crypto-bigint` 0.7.6
replace the vulnerable older arithmetic stack (RUSTSEC-2026-0387).
`web-push-native` is removed because its current release requires the older
`p256`. VAPID key storage and deterministic signatures stay compatible.
Every encrypted message has a fresh ephemeral key and salt, one final record
with `rs=4096`, and at most 4096 body bytes. The complete RFC 8291 example,
the 3993-byte boundary, authentication failures and independent Mozilla ECE
decryption cover the adapter; Mozilla ECE is a test-only dependency. Its
default encryption padding would exceed the existing body limit at the
largest accepted payload, so production retains the existing record library.

## 7. HTTP server

- `axum` on **one or more listeners** (`listen = ["127.0.0.1:7117"]` in
  `config.toml`; `--listen` repeatable; `HENNERY_LISTEN` comma-separated;
  default `127.0.0.1:7117`). Every listener serves the same router and the
  same authentication and `Origin` rules (§3.3). Start fails if any address
  cannot be bound. At most 8 listeners; they are bound in the order given,
  before the data directory is touched, and one that fails stops the others.
  TLS is provided by the deployment topology (umbrella §7.5); the kernel does
  not terminate TLS in v1.
- **Browser access is bound to `public_url`, not to a listener.** Passkeys
  need a domain as RP id (an IP address cannot be one) and state-changing
  requests must carry the `public_url` origin, so a browser has to reach the
  collector through the `public_url` address. Extra listeners are for
  origin-exempt clients: e.g. loopback for the local host child of
  `hennery up` plus a LAN or Tailscale address for remote hosts and gateway
  clients, without binding `0.0.0.0`. `doctor` warns when `public_url` reaches
  neither a listener nor a reverse proxy (distribution §7, check 16).
- Static assets are embedded (`rust-embed`, deterministic timestamps): hashed
  assets `Cache-Control: immutable`, `index.html` and the service worker
  `no-cache` with an ETag.
- Response compression for JSON and HTML only; **never** on SSE or the gateway
  proxy routes.
- Structured logging (`tracing`), JSON optional. Secrets never logged: tokens,
  cookies, `Authorization` headers and OAuth parameters are redacted by a
  shared layer.

### 7.1 Outbound HTTP (egress policy)

One shared policy for every outbound call — gateway proxy, OAuth
discovery/registration/token calls, Web Push — with one `reqwest` client per
allowance, plus an internal-only one for plain `http`, so a public-only
request never rides a pooled connection that an internal-network request
opened:

- redirects are never followed (a 3xx is the caller's answer), and no proxy
  from the environment is ever used;
- `https`, or plain `http` to loopback (a loopback literal or `localhost`,
  which always resolves to loopback, without a lookup); under the "internal
  network" allowance, plain `http` to an internal address too — RFC 1918,
  loopback and unique-local IPv6 — never to a public one, nor to one that is
  neither (link-local, and AWS's IPv6 metadata address `fd00:ec2::254`
  although it is unique-local: cloud metadata services answer plain `http`
  there; CGNAT, which may be the carrier's network; documentation, multicast,
  `0.0.0.0`, IPv4-mapped, NAT64, 6to4, Teredo). A literal is checked by the
  URL check; a name goes through a third client, used only for plain `http`
  under that allowance, whose resolver refuses the name if **any** address is
  not internal (the operator's decision of 2026-10-02, plan 8b-ii). A URL with
  credentials in it is refused, under either allowance;
- DNS is resolved by hennery and each address is checked before connecting:
  loopback, link-local (including `169.254.169.254`), RFC 1918, unique-local
  IPv6, CGNAT and other non-public ranges are refused, unless the caller
  passes an explicit "internal network" allowance (a gateway connection the
  operator marked so; never Web Push), which reaches any address over `https`,
  and internal ones only over plain `http` (above). Without the allowance, a
  name with **any** non-public address is refused, not filtered. An IP-literal
  host never reaches the resolver, so the URL check applies the same rule to
  it. IPv6 is public only inside `2000::/3`, outside Teredo and benchmarking
  `2001::/23`, 6to4 `2002::/16` and the documentation ranges; so IPv4-mapped
  and NAT64 addresses are never public either;
- a connect timeout (10 s) and a default deadline (30 s): for the whole
  exchange, or, for a streaming response, for its head only — the caller
  decides when a stream has been idle too long;
- errors never carry the URL, so they can be logged;
- per-caller limits on concurrent requests and on open streams, idle or not
  (gateway §5.7): a count of permits per caller key, refused at once past
  its cap (the proxy's 503).

It lives in the kernel so that push delivery can use it without depending on
the gateway.

*Built so far:* `hennery_kernel::egress` (plans 8b and 8b-ii) — `Egress`, its
`EgressClient::send` and `send_streaming`, `check_url`, `is_public` and
`Limiter`. Web Push delivery sends through its `PublicOnly` client (plan
10b-ii), and the gateway's proxy through the client its connection's marking
chooses (plan 8d), both from the collector's one `Egress`; OAuth discovery, registration, exchange and refresh use that same policy (plan 8f).

### 7.2 Content-Security-Policy

Every HTML response carries:

```
Content-Security-Policy: script-src 'self' 'sha256-<theme bootstrap>';
  img-src 'self' data: blob:; object-src 'none'; frame-ancestors 'none';
  base-uri 'none'
```

The only inline script is the theme bootstrap (frontend spec §8), whose hash is
computed at build time; a page with no inline script (the static setup page,
§3.1) leaves the hash out. One layer over the whole router sets the header on
every `text/html` response, so no page can be added without it. Together with the markdown pipeline (no raw HTML,
frontend spec §6.4) this makes agent output unable to run script in the UI.

*As built (plan 8f):* the layer (`csp::on_html`) is put on the sessions
module's router, and a router merged beside it is not covered. The gateway's
OAuth callback, the one HTML page outside it, layers it itself. One layer over
the whole merged router is a follow-up.

**Referrer-Policy.** Every file and page of the web app answers
`Referrer-Policy: no-referrer` (`web.rs`), and so do the setup routes (§3.1)
and the OAuth callback page: a vendor's consent page, opened from the app,
learns no hennery path (the API design of plans 8e and 8f, S6).

## 8. API

| Method & path | Purpose |
|---|---|
| `GET /api/capabilities` | `{mode: full \| gateway, features[], collector_version, source_commit}`; authenticated build identity, commit null when unrecorded |
| `POST /api/setup` | One-time owner setup |
| `GET /setup`, `GET /setup.js` | Static setup page, until the frontend (§3.1) |
| `POST /api/auth/login` / `logout` | Password login / logout |
| `POST /api/auth/passkeys/{register,login}/{start,finish}` | WebAuthn ceremonies (register: step-up) |
| `GET /api/auth/passkeys`, `DELETE /api/auth/passkeys/{id}` | List passkeys (label, created, last used); remove (step-up) |
| `POST /api/auth/step-up/password`, `…/step-up/passkey/{start,finish}` | Step-up (§3.4) |
| `GET/DELETE /api/auth/sessions[/{id}]` | Signed-in devices (revoke: step-up) |
| `GET/PATCH /api/settings` | `{public_url, contact}`; PATCH takes `{contact?, public_url?}`: `public_url` needs step-up and ends every session (§3.2), `contact` alone none (§6) |
| `POST /api/hosts/pairing-codes` | Mint a pairing code (step-up) → 201 `{code, expires_at}`, or 409 `too_many_codes` (§4.1) |
| `POST /api/hosts/enroll` | Host enrollment (code-authenticated, §4.1) → 201 `{host_id}` |
| `GET /api/hosts`, `PATCH/DELETE /api/hosts/{id}` | List, rename/default hat, revoke (step-up) |
| `GET /api/hosts/ws` | Host WebSocket (ACP core) |
| `GET/POST /api/hats`, `PATCH /api/hats/{id}` | Hats |
| `GET/PUT/DELETE /api/hats/{id}/logo` | The hat's logo: served as a re-encoded PNG; set from a PNG `{data}` in base64; removed (§5.1; PUT and DELETE: step-up) |
| `GET/PUT /api/hats/{id}/history` | The hat's history limit `{entries_per_turn}`: how many entries of one turn the transcript loads by itself in its sessions, 100 to 100,000, or `null` for none (§5.1; PUT: step-up) |
| `PUT /api/hats/{id}/hosts` | The only hosts the hat may be used on, `{host_ids}`, or `null` for every host (step-up, §5.1) |
| `POST /api/hats/{id}/purge` | Purge a hat (step-up, §5.5) |
| `GET/PUT /api/hosts/{id}/path-rules` | Path rules (full set), with the set's `revision`: `GET` answers `{rules, revision}` (a digest of the stored set); `PUT` names the `revision` it read and is refused with 409 `rules_changed` when the set changed meanwhile (redesign 2026-12, plan 9 B); without it the set is replaced regardless, for one release |
| `POST /api/hats/resolve` | `{host_id, path}` → `{canonical, exists, is_dir, hat_id, rule_id?}` |
| `GET /api/push/vapid` | The VAPID public key a browser subscribes with |
| `GET/POST/DELETE /api/push/subscriptions` | List (no endpoints), subscribe (step-up), unsubscribe this browser `{endpoint}` |
| `POST /api/push/subscriptions/rotate`, `DELETE /api/push/subscriptions/{id}` | Rotate (no step-up, §6); remove a device |
| `GET /api/push/policies`, `PUT /api/push/policies/{hat_id}` | Every hat's push policy; set one (all three fields) |
| `GET /healthz`, `GET /readyz` | Process up (200 `ok`) / the database answers within 2 s (200 `ready`, else 503 `not ready`); plain text, on every listener |

`GET /api/hosts` lists every paired host, revoked ones included, oldest first,
as `HostItem {host_id, name, platform, host_version, capabilities, connected,
created_at, last_seen_at?, revoked_at?, mcp_delivery?}`; `mcp_delivery` maps
each agent id to `isolated` or `default_hat_only` (which hats' sessions get
gateway MCP servers), from the `mcp_isolation` of the host's latest accepted
`hello` (plan 8e), absent before one is recorded and for a host without the
`mcp_servers` capability; `connected` means connected,
reconciled and not being kicked. `DELETE /api/hosts/{id}` answers 200
`HostItem`, or 404.

*Built so far:* the auth, passkey, host, push and health routes,
`/api/settings` (its `PATCH` taking `public_url` since plan 4d-B4),
`POST /api/setup` and the setup page. No `/api/capabilities`,
`PATCH /api/hosts/{id}`, hats or path rules yet.

## 9. Backups

`hennery backup <file>` (via the admin socket, TTY confirmation) writes a
tarball containing a consistent copy of `hennery.db` (SQLite online backup API),
`attachments/`, `master.key` and `vapid.key`, mode 0600, with a warning that it
contains every secret hennery holds. `hennery restore <file>` refuses to overwrite
an existing data directory without `--force`.

## 10. Threat model and deployment

- **In the default `hennery up` install the collector runs as the same OS user
  as every agent.** Any agent can therefore read `master.key`, `hennery.db` (all
  transcripts and every encrypted grant, which `master.key` decrypts) and use
  `admin.sock`. Hats do not change this (umbrella §8.4).
- **Recommendation:** whenever the gateway holds credentials for more than one
  hat, run the collector as a separate OS user or in a container (the Docker
  image), with the hosts paired to it like any remote host.
- **`hennery up` warns** at start, in Settings and in `doctor` when gateway
  credentials exist for more than one hat and the collector shares its OS user
  with the host child.
- The admin socket's TTY confirmation (§4.2) protects against accidents, not
  against a local process of the same user. The socket is operator-equivalent
  for any process of the collector's user: no password or session is needed to
  reset credentials, mint codes or read the setup link.
- Pairing codes are stored as unsalted SHA-256: 40 bits hash quickly, so this
  keeps a code out of a casual look at the database, not from a reader of a
  live `hennery.db`, who runs as the collector's user and holds every other
  secret anyway. The data directory is created 0700, and `hennery.db` with its
  `-wal`/`-shm` is made 0600 on every open, without following symlinks; a
  loose existing directory is warned about.
- The `hello` proof is not bound to the collector's identity: a local relay
  that forwards the upgrade and its nonce between a host and the real
  collector gets a valid `hello` through. TLS with the collector's certificate
  checked (`wss://`) is what closes this (ACP core §3.5).
- **`master.key` stays a file (0600) in v1, not an OS keystore entry**
  (decided 2026-09-27). A keystore would stop same-user agents from reading
  the file but not from asking the running collector through `admin.sock` or
  the database it decrypts, and it breaks headless and container installs. The
  separate OS user or container above is the real protection.

## 11. Testing

- Setup token single use and expiry; restart invalidates it; the link is
  printed only to a TTY, and appears in neither output stream otherwise.
- Login rate limiting; constant-time failure path, by counting the Argon2
  verifies per attempt (wall-clock timing is not asserted). A login checked
  before a password reset opens no session.
- A route table pins every operator route behind the browser rules and the
  cookie, and every exempt one.
- Passkey flows with a software authenticator (`webauthn-authenticator-rs`'s
  `SoftPasskey`, from the `webauthn-rs` project), at the kernel level and over
  HTTP: registration, login, step-up, a counter that goes back, another
  origin, a missing user verification. A browser's JSON and a real
  authenticator's scoping by RP id are not covered.
- Owner filter: every SQL statement of the operator, passkeys, host registry
  and sessions store is prepared under SQLite's authorizer; each table it
  touches must read its owner column, one compared with a parameter, every
  `INSERT` names `owner_id`, and the owner column is never returned or copied.
  A file with SQL outside the list fails unless exempted with a reason. A
  second owner's rows are invisible to, and unchanged by, every component.
- Admin socket: a live socket refused, a stale one replaced, an unknown or
  oversized request refused; confirmations driven through a pty, the
  password's echo off, a non-terminal refused; a `public_url` reset takes
  effect without a restart.
- `Origin` rules per route class (§3.3), including a missing `Origin`, on
  every listener; start fails when one of several addresses is taken.
- Step-up: every listed action refused without a fresh check, accepted within
  5 minutes, refused after.
- CSP header present on every HTML response; the theme bootstrap hash matches
  the built file.
- Egress: redirects not followed; private, link-local and metadata addresses
  refused; internal-network allowance honoured only where granted.
- Pairing: expiry, single use, per-address rate limiting without invalidating
  other codes; idempotent re-join; revoked host rejected in `hello`. Every
  typed spelling of a code; death at exactly 600 s; a parallel burst gets no
  more than five attempts; a forged, replayed or unsolicited `hello` gets
  `bad_proof`; a revoke while connected or mid-handshake never reattaches;
  re-join after a revoke moves the outbox aside; `https://` refused before a
  code is spent.
- Hat resolution table tests: segment match, longest prefix, default fallback,
  symlinked paths (canonical on host), unverified rules.
- Logo re-encoding: only `IHDR`/`IDAT`/`IEND` come out, with the pixels the
  upload decoded to; text, metadata, profiles, private chunks and a document
  after `IEND` do not survive; SVG, WebP, JPEG and GIF refused; the size
  checked from the header before anything is decoded; the logo URL fetched
  directly carries its sandbox policy, `nosniff` and its fixed type.
- Purge: sessions, gateway rows and rules removed; `forget_hat` sent after
  handshakes.
- Push: 410 removes the subscription; non-2xx logged; generic title honoured.
- Migration from every released schema version (fixtures kept per release).

## 12. Open questions

Open (for the maintainer; plan 8b-ii's security review, Q1–Q3):

- **Q1, link-local and metadata for plain `http`** under the "internal
  network" allowance: cloud metadata services answer plain `http` on
  link-local and on `fd00:ec2::254` (inside unique-local). Until answered,
  both are `https` only (§7.1); `https` under the allowance reaches any
  address, link-local included (plan 8b's decision).
- **Q2, CGNAT for plain `http`** under that allowance: it may be the
  carrier's network. Until answered, `https` only (§7.1).
- **Q3, a warning in the UI** that a credential on a plain-`http` connection
  crosses the network in clear (frontend).

Resolved by the operator on 2026-10-02:

- **Plain `http` to a LAN address for an "internal network" connection** —
  allowed only under that explicit marking, and only to internal addresses
  (RFC 1918, loopback, unique-local IPv6); a public address stays `https`
  only (§7.1; plan 8b decision 6, built in plan 8b-ii).

Resolved by the maintainer on 2026-09-27:

1. **Owner contact for VAPID** — not asked at setup; derived from
   `public_url` unless set in Settings (§6). Built in plan 10a: with neither
   a contact nor an `https` `public_url`, the token names no `sub`.
2. **Multiple listeners** — supported in v1; browser access stays bound to
   `public_url` (§7).
3. **`master.key` in the OS keystore** — no; a file in v1 (§10).
