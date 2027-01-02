# Codex uses a different command shell from fish

A service can have the expected PATH and `SHELL` while a command in a session
uses a different interpreter. A directory-specific account selected in
`config.fish` can therefore be missing. Stop before writing if the active
identity is unexpected. Do not switch a global account to fix a single directory.

## Check the affected execution path

Run `hennery doctor` on the agent machine. Check 5 compares the service PATH.
Check 13 warns when the host login shell is fish and the enabled, bundled
Codex reports 0.180.0. It names the fallback order. It does not observe an
individual command, read credentials, or infer behavior for a custom agent,
a CLI override or a different CLI version. The warning alone leaves exit code
zero. A successful adapter handshake or CLI login does not verify a repository
identity.

On an authorized test session, inspect the interpreter **inside the ordinary
command tool**, without specifying a shell. For example, on macOS run
`ps -p $$ -o comm= && true` in a suspected zsh command, or
`status fish-path` in fish. A nested fish process only tests that fish itself
works. After an approved rollout, in an authorized directory compare the
result of a read-only identity check such as `gh api user --jq .login` with
the expected account locally. Do not attach account names, environment dumps
or authentication output to a report.

## Where selection happens

* [Service installation](../../crates/hennery/src/service/path.rs) uses the
  login shell or `--shell` with `-l -i -c` to capture PATH. The service records
  the shell as `SHELL`. Arbitrary startup exports do not become service settings.
* [The host](../../crates/hennery-host/src/adapter.rs) starts the adapter
  directly in the session directory. The separate sh process guards the
  process group. It does not interpret agent commands. Work workers use
  the same adapter path.
* [The pinned adapter](../../adapters/codex/package.json),
  [codex-acp 2.18.0](https://www.npmjs.com/package/@agentclientprotocol/codex-acp/v/2.18.0),
  starts Codex app-server. In the distributed `dist/index.js`, see
  `startAcpServer`, `startCodexConnection` and `spawnCodexProcess`.
  `CODEX_PATH` selects a CLI. `CODEX_CONFIG` passes Codex configuration.
  The adapter reports command execution events. It does not delegate these
  launches through [ACP terminal/create](https://agentclientprotocol.com/protocol/v1/terminals).
  An ACP client cannot select their shell.
* [Codex configuration](https://developers.openai.com/codex/config-reference/)
  controls login flags, environment and snapshots. The 0.180.0
  [schema](https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/core/config.schema.json)
  has no Unix command-shell executable override. Bootstrapping the adapter
  with fish would freeze one directory's exports across commands and could
  expose them in another directory. Hennery does not do that.

## Upstream report draft

**Unix command selection drops a fish login shell and an explicit fish request.**
Reproduce with Codex rust-v0.180.0, commit
`cc8ab2ea5654c15673ca3095fee461c88429a0c3`. No account or model is required.
In [shell_detect.rs](https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/shell-command/src/shell_detect.rs)
pass an installed absolute fish path to the following functions.

| Input | Actual behavior |
| --- | --- |
| `detect_shell_type` | Returns `None` for both fish and its path. |
| `default_user_shell_from_path(Some(path))` | macOS tries zsh then bash. Linux tries bash then zsh. Both finally use /bin/sh. |
| `get_shell_by_model_provided_path(&path)` | Returns /bin/sh directly on Unix. |

Unix default selection reads the account via `getpwuid_r`. Exporting
`SHELL` cannot change that selection. The macOS
[fish_fallback_to_zsh test](https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/core/src/shell_tests.rs)
locks in the fallback. The optional `shell` argument in
[exec_command](https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/core/src/tools/handlers/unified_exec.rs)
is a model tool argument. It goes through the same type detection.
[Shell construction](https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/core/src/shell.rs)
also rejects fish in executor shell information.

Requested upstream change and acceptance criteria:

1. Recognize fish from a trusted account path on Unix and carry the type
   through executor discovery, shell information, prompts and command
   construction. Keep model-provided paths limited to selecting a known type.
   Report an unsupported explicit choice before execution.
2. Run noninteractive fish in each command's cwd. Cover login and non-login
   flags, spaces, quoting, cancellation, and a change of directory within a
   session. Preserve shell-specific parsing for approvals. Do not classify
   fish syntax as safe Bash or replay POSIX snapshots or hook scripts in fish.
   Keep unsupported credential masking and snapshot features disabled.
3. Exercise macOS and Linux, missing executables, other login shells,
   explicit supported shell requests, and local and remote executor selection.
   Provide a documented launcher capability if a per-session choice is possible.

## Hennery acceptance after upstream support

Requalify the adapter and CLI pins together. Prefer the account shell by
default. Only expose explicit selection if documented and capability-checked,
with operator configuration scoped to the host and hat. Resolve the same
trusted identity for start, resume and delegated Work before spawning. Require
an explicit unsupported result for an unavailable opt-in. Never take an
executable path from a ticket, workspace, prompt or external caller.

Test two synthetic directories with distinct markers, two hats, a custom CLI,
and a resumed session. Confirm the interpreter and marker in the actual command
tool on each path. The local fish control in `service::path` and mock ACP
handshake in `doctor` cover the two sides separately. Neither proves a live
Codex session runs fish. Remove the version-specific warning only with
evidence for the replacement pin.
