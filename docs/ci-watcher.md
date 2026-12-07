# Watching CI without repeated model turns

## Verify core CI before merging a PR

Before merging a Hennery PR, verify core CI against the current PR head and
target branch. Pass the full SHA you intend to merge, then use that same SHA
with `gh pr merge --match-head-commit` after checking review and any additional
workflows required by the change.

```sh
nix develop .#release -c python3 packaging/ci_watch.py \
  --repo marcinwadon/hennery --pr <number> --sha <full-pr-head-SHA>
```

This read requires the latest matching `ci.yml` PR run and its `result` job to
succeed. The aggregate job checks that every selected core job ran successfully.
The output includes the run attempt, base SHA and job conclusions, including
which jobs were skipped. Exit 1 means core CI failed, 2 means the evidence could
not be verified, and 3 means the run is pending. GitHub can omit the PR link for
a run, in which case this command cannot verify it. If the branch moved, read
the new head and base and verify them before merging.

This covers core PR CI. Check packaging or other required workflows separately.
For a failing check that may predate the change, reproduce the same check with
the same inputs on the recorded base in a clean checkout and keep both results.
For UI changes, use controlled fixtures and exercise the affected path in the
browser. Core PR CI uses a fake agent for browser tests. Real-runtime acceptance
is described in [the operator acceptance workflow](runtime-acceptance.md).

## Watch explicit workflow runs

`packaging/ci_watch.py` watches explicit GitHub Actions run IDs for one full
source SHA. It reads GitHub through `gh` and can optionally queue a wake-up in
the Hennery session that owns the work.

Run from the release dev shell on the host that owns the work:

```sh
nix develop .#release -c python3 packaging/ci_watch.py \
  --repo marcinwadon/hennery --sha <full-source-SHA> \
  --run <ci-run-id> --run <packaging-run-id> \
  --state .superpowers/ci-watch/state.json
```

The process polls internally, prints only changed job/run states and atomically
saves the latest state. Jobs are paginated and tied to the current run attempt.
A failed job returns immediately, even while another job is still running.
Cancelled, skipped or timed-out workflows never count as successful runs.
Workflow success remains authoritative for deliberately skipped optional jobs.

| Exit | Meaning |
| --- | --- |
| 0 | All requested runs succeeded |
| 1 | A job or run failed |
| 2 | GitHub denied or rate limited a request, or three consecutive API or response validation errors occurred |
| 3 | Overall timeout or no transition within the stall interval |
| 4 | Notification acceptance is pending |
| 5 | The supervised checkpoint is invalid, belongs to another watch or is locked |

The overall default deadline is two hours. The watcher polls every 30 seconds
and reports a stall after 30 minutes without a transition. A stall asks the
owning session to check GitHub. For a run that waits on an environment reviewer,
set `--stall-after` and `--timeout` for the expected approval window. The
reviewer still approves or rejects the job in GitHub.

GitHub reads that return HTTP 502, 503 or 504 get up to three attempts within
the existing 30-second budget per read. An HTTP 401, 403 or 429 ends the watch
with the status recorded. When a refresh fails after a valid snapshot, the
error includes `last_success_at` and `last_success_age_seconds`. Those fields
report how old the evidence was at the time of the failure.

## Run independently of the session

On Unix, add `--resume` and run the watcher under an independent supervisor.
Use a private state directory and a fresh state file per watch. Keep the
command and state file around until the work is reconciled. Restarts reuse the
original deadline and the last observed transition. After a terminal result,
a restart retries only an unaccepted notification.

To wake Hennery, provision a dedicated
[external client grant](specs/2026-10-29-external-session-mcp.md#transport-and-authorization)
with session control and existing-session access scoped to the owning hat,
host and workspace. Store its bearer in a restricted file readable by the
supervisor. The watcher sends a queued prompt to one explicit session. It
reuses the same request key after an uncertain response and saves Hennery's
operation ID when the queue accepts it. Check the operation in Hennery if
the host remains offline or the session fails to resume.

Example systemd user unit at `~/.config/systemd/user/ci-watch-example.service`.
Replace the example paths and identifiers. Use a stable checkout and absolute
paths to the release shell's Python and an authenticated `gh`. Verify
`gh api user --jq .login` under the service account before starting the watch.

```ini
[Unit]
Description=Watch GitHub CI for one Hennery session
StartLimitIntervalSec=0

[Service]
Type=simple
UMask=0077
Environment=PATH=/absolute/directory/containing/gh:/usr/bin:/bin
ExecStart=/absolute/python3 /checkout/packaging/ci_watch.py --repo owner/repo --sha aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa --run 123 --resume --state %h/.local/state/ci-watch/example.json --hennery https://collector.example --session SESSION_ID --token-file %h/.config/ci-watch/hennery.token
Restart=on-failure
RestartSec=60s
RestartPreventExitStatus=1 2 3 5

[Install]
WantedBy=default.target
```

Run `systemctl --user daemon-reload` and
`systemctl --user enable --now ci-watch-example.service`. A user manager that
runs at boot, including with lingering where appropriate, can recover the
watch after a reboot. Review failures with `journalctl --user -u
ci-watch-example.service`; if a credential has expired, restore access for the
same grant before retrying. Disable the unit after reconciliation.

Use the state file to check whether CI is still `pending`, why it stopped, and
whether the wake-up was accepted. In the work tracker, record the state path,
owning session, run URLs and what should happen once GitHub reports a result.
Leave the task active while waiting. After wake-up, read the saved CI outcome
and verify the exact source on GitHub before proceeding.

For an existing notification bridge, use `--notify /absolute/callback` in
place of the Hennery flags. The executable receives the absolute state path
and has 30 seconds to enqueue a notification. In supervised mode it must use
`_watch.request_key` to deduplicate retries. For foreground waiting, keep the
tool call active until it returns.

Run offline tests with `nix develop .#release -c python3 -m unittest discover -s
packaging/tests -p test_ci_watch.py`. Core CI already discovers that directory.
