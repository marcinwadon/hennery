# SQLite locks, feed paging and prompt recovery

## Problem and change

An unrelated raw close of the database or its `-shm` releases SQLite's POSIX
locks. A later external reader can consequently reinitialize shared memory
still mapped by the collector, causing SIGBUS. Ownership now reuses retained
descriptors for permission checks, pins sidecar identities and serializes the
last close against a concurrent reopen. No-symlink checks and mode 0600 remain.
Every SQLite close holds the owner gate so sidecar unlink cannot race another
connection's permission checks.

Completed-activity SQL now explicitly selects its three eligible event kinds,
with partial candidate and operator-input indexes. A synthetic transcript
backlog test bounds SQLite VM instructions instead of wall time. Feed HTTP
handlers perform synchronous work on blocking workers with bounded admission;
client cancellation retains its permit until work actually finishes. Existing
scope, origin, watch, revocation and delivery fences remain in that work.

The memory consumer logs fixed failure categories and namespace identifiers,
never upstream errors or grant credentials. Existing retry backoff and
fail-closed lease behavior remain.

After a gateway 502/504 (or an unclassified proxy 503), the composer retries
once using exactly the same content and durable request key. It checks that
the pending draft still owns that key before each repeated HTTP attempt,
including after step-up. A retained uncertain submission exposes Retry send;
legacy/conflicted drafts without a usable key retain their warning. A confirmed
logout or replaced draft cancels automatic replay.

Generated systemd units use the private data directory as their working
directory so a relative kernel core filename has a writable destination.
Externally managed units need the equivalent WorkingDirectory setting in their
own configuration. Crash dumps contain process memory and must remain private.

## Verification

The original SIGBUS mechanism was reproduced twice with the released collector
on a disposable database, no agents, and a delayed normal SHM initialization by
an external read-only SQLite process. The fault address was inside `-shm`.
The original paging query and indexed query returned identical candidate rows
in a private diagnostic benchmark; the indexed query removed the full backlog
scan. No private source data is committed here.

Implementation checks and regression/removal-probe results are recorded in the
PR. A live-agent acceptance run is operator-owned and is not launched by this
coding session. Updating the service that hosts a session requires the
operator's separately authorized deployment procedure.
