//! Test support for hennery: the fake ACP adapter binary and shared helpers.

use serde::{Deserialize, Serialize};
pub mod reverse_proxy;
pub mod tls;

/// Behaviour of `hennery-fake-acp`, passed as JSON in `HENNERY_FAKE_ACP_SCRIPT`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FakeScript {
    /// Optional standard usage returned by the prompt response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_usage: Option<serde_json::Value>,
    /// Optional usage_update before the prompt response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_update: Option<serde_json::Value>,
    /// Text chunks streamed as `agent_message_chunk` updates for every prompt.
    pub chunks: Vec<String>,
    /// Delay before each chunk, in milliseconds.
    #[serde(default)]
    pub chunk_delay_ms: u64,
    /// Advertise the Claude-like promptQueueing extension; collector queues must not depend on it.
    #[serde(default)]
    pub prompt_queueing: bool,
    /// Advertise steering and answer the extension with this outcome.
    #[serde(default)]
    pub steering_outcome: Option<String>,
    /// Hold the steering response after logging admission until this file exists.
    #[serde(default)]
    pub steering_gate: Option<String>,
    /// Crash mid-turn: after sending this many chunks of a prompt, write a
    /// line to stderr and exit with status 3 without answering the prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_after_chunks: Option<usize>,
    /// Lines written to stderr at startup (e.g. a fake token, to test that
    /// the host scrubs the stderr tail).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stderr_lines: Vec<String>,
    /// Lines written raw (not JSON-RPC) to stdout right before answering
    /// `session/new`: written while that answer does not exist yet, so the
    /// ACP crate has no JSON-RPC line of its own still being written to the
    /// same stdout (e.g. a fake token, to test that the host's log never
    /// shows what an adapter prints to its own stdout, plan 8c).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stdout_lines: Vec<String>,
    /// At startup, spawn a long-lived `sleep` child (a grandchild of the
    /// host) in the adapter's process group and write its pid to this file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grandchild_pid_file: Option<String>,
    /// Spawn the grandchild at the first `session/new` or `session/load`
    /// instead of at startup: a probe that opens no session (the host's
    /// limits read of an adapter that answers connection-wide, or of one
    /// without limits) then spawns none and the file stays the session
    /// adapter's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub grandchild_at_session: bool,
    /// Test the documented process-group boundary by calling setsid in the child.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub grandchild_detached: bool,
    /// Raw ACP `update` objects streamed as `session/update` during
    /// `session/load`, in order, before the load is answered. Sent untyped,
    /// so unknown `sessionUpdate` kinds reach the host as they are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replay: Vec<serde_json::Value>,
    /// Answer `session/load` with this JSON-RPC error code (after the replay).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_error: Option<i32>,
    /// Answer `session/new` with this JSON-RPC error code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_session_error: Option<i32>,
    /// `new_session_error` only while this file does not exist: an agent
    /// signed in later (its file made by the test).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_session_error_until: Option<String>,
    /// `new_session_error`'s message quotes the request's `mcpServers` (an
    /// adapter that echoes the config it refuses, plan 8c).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub new_session_error_echoes: bool,
    /// Answer every `session/prompt` with a JSON-RPC error carrying this
    /// message (an adapter whose error quotes its config, plan 8c).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_error: Option<String>,
    /// Answer every `session/set_config_option` with a JSON-RPC error
    /// carrying this message, as `prompt_error`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_error: Option<String>,
    /// Advertise `loadSession: false` in `initialize`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_load_session: bool,
    /// Receive `session/cancel` but keep streaming the prompt as if it
    /// never came (an adapter that does not honour cancellation).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignore_cancel: bool,
    /// Append a line to this file the instant `session/cancel` is received
    /// on the wire — before deciding whether to honour or (`ignore_cancel`)
    /// ignore it. A marker of when the notification *arrived*, independent
    /// of how long streaming then takes to actually stop: lets a test prove
    /// the host forwarded a cancel promptly without waiting out however
    /// much backlog is left to drain afterwards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_received_file: Option<String>,
    /// Answer a cancelled prompt with this JSON-RPC error code instead of
    /// the `cancelled` stop reason (an agent whose aborted work throws).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_error: Option<i32>,
    /// Config options (ACP `SessionConfigOption` JSON) announced by
    /// `session/new` and `session/load` and switched by
    /// `session/set_config_option`. A switch is validated like a real
    /// adapter does: an unknown id, or a value the option does not offer, is
    /// refused with `-32602`. A boolean option is announced as a boolean
    /// only to a client whose `initialize` advertises
    /// `session.configOptions.boolean`; any other client gets an `on` /
    /// `off` select instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config_options: Vec<serde_json::Value>,
    /// A switch of the model option also sets the mode option to this value
    /// (a model that clamps the mode, ACP core §12 scenario 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_switch_sets_mode: Option<String>,
    /// Claude's plan-mode switch can reset the selected model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_switch_sets_model: Option<String>,
    /// Every prompt first sets the mode option to this value and announces
    /// it with a `config_option_update` (an agent that leaves plan mode on
    /// its own).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_sets_mode: Option<String>,
    /// Append one `id=value` line per `session/set_config_option` call to
    /// this file, refused calls included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_log: Option<String>,
    /// Append one JSON line per `session/new` and `session/load` to this
    /// file: `{"method", "params"}`, the request as the fake parsed it
    /// (plan 8c: its `mcpServers` and `_meta`). A file, never stderr, which
    /// would reach `adapter_exited`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_log: Option<String>,
    /// Also record actual prompt admissions in `session_log`, for retry probes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub log_prompts: bool,
    /// Apply switches but answer them with an empty `configOptions` list (a
    /// read-back the host cannot use).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub empty_config_read_back: bool,
    /// Never answer `session/set_config_option` (a hung switch).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hang_config: bool,
    /// Answer a switch of the model option only after this many
    /// milliseconds, while other requests are handled meanwhile, and apply
    /// `model_switch_sets_mode` only after that answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_model_switch_ms: Option<u64>,
    /// Switches of these option ids are accepted but change nothing (an
    /// adapter that reports a value other than the one it was given).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sticky_options: Vec<String>,
    /// Announce the config options in a `config_option_update` sent just
    /// before the `session/new` / `session/load` answer, which then has
    /// none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub config_in_update_only: bool,
    /// A switch of the model option also drops this option id from the
    /// catalogue (a model that no longer offers some other option) — for
    /// testing that a queued switch is validated against the catalogue
    /// *after* the switch ahead of it, not the one in effect when it
    /// arrived (fix round 1, F3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_switch_drops_option: Option<String>,
    /// Send a `config_option_update` announcing mode `bypass`, right after
    /// answering a `session/set_config_option` request (the normal, fast
    /// path only) — an agent that independently changes its own config
    /// right after answering a switch. For testing the race between a
    /// switch's own (now stale) read-back and a notification sent right
    /// after it (fix round 1 and 2, F2, case B: N postdates R).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub announce_after_switch: bool,
    /// Send a `config_option_update` announcing the catalogue as it stood
    /// *before* this switch, immediately before answering a
    /// `session/set_config_option` request (the normal, fast path only). For
    /// testing that a notification older than a switch's own read-back
    /// (fix round 2, F2, case A: N0 predates R) never wins over it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub announce_before_switch: bool,
    /// Stream `chunks` over and over, back to back and without sleeping,
    /// until the prompt is cancelled (an adapter flooding the host).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub flood: bool,
    /// With `flood`, sleep this long between chunks instead: still endless,
    /// but the host's connection task is idle between them, as it is for
    /// an agent that streams no faster than the host reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flood_interval_ms: Option<u64>,
    /// Before answering a switch of the model option, send this many
    /// `agent_message_chunk` notifications with no sleep between them, then
    /// answer. Sent inline (not from a spawned task), so they land on the
    /// wire strictly before the switch's own answer: the host sees a known,
    /// deterministic backlog ahead of the answer, rather than one whose size
    /// depends on racing another task's timing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_switch_chunks_first: Option<usize>,
    /// Answer a switch of the model option only once this file exists,
    /// from a task of its own (other requests are handled meanwhile), with
    /// `model_switch_chunks_first`'s backlog sent right before the answer
    /// rather than on receipt: a switch answered exactly when the test says
    /// so, instead of after a delay that races the host's own deadlines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_switch_answer_on_file: Option<String>,
    /// Questions asked at the start of every prompt, before its chunks, in
    /// order, each awaited before the next. Each answer is echoed as an
    /// `agent_message_chunk` (see `FakeAsk`), so a test sees what reached
    /// the agent. A prompt cancelled meanwhile asks nothing more and ends
    /// `cancelled` once its open questions are answered.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asks: Vec<FakeAsk>,
    /// Original schema for ordinary form elicitation compatibility tests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elicitation_schema: Option<serde_json::Value>,
    /// Send every ask at once, then await the answers in the asks' order
    /// (several questions open together).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asks_at_once: bool,
    /// Send the asks, then crash (exit status 3) without awaiting their
    /// answers: an adapter lost with its questions open.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub crash_while_asking: bool,
    /// Send the first ask right before answering `session/load`, and echo
    /// its answer once it comes, outside any turn: a question that arrives
    /// while the host is still attaching the session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ask_on_load: bool,
    /// With `ask_on_load`: answer `session/load` only once that ask is
    /// answered (an adapter that blocks its load on a question).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ask_on_load_waits: bool,
    /// Withdraw every ask right after sending it (`$/cancel_request`), as an
    /// agent that no longer needs the answer does. The echo is whatever the
    /// client answers then, usually `<name>:error:-32800`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withdraw_asks: bool,
    /// Offer no images in `initialize` (`promptCapabilities.image: false`),
    /// like an agent that takes text only. By default the fake offers them,
    /// and echoes each image of a prompt, before its chunks, as a chunk
    /// `image:<mimeType>:<SHA-256 of the decoded bytes>\n`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_images: bool,
    /// Raw ACP `update` objects streamed as `session/update` at the start of
    /// every prompt, in order, before its asks and chunks. Sent untyped,
    /// like `replay`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompt_updates: Vec<serde_json::Value>,
    /// Send `prompt_updates` this many times over (once when 0 or 1), the
    /// text `{n}` in any string of them replaced by the round, from 1: a
    /// turn of thousands of tool calls from a script of one.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub prompt_updates_repeat: usize,
    /// The agent session id `session/new` answers with, instead of
    /// `fake-session-1`: a lowercase UUID, as Claude's SDK makes (plan 9d).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// On `session/delete` (advertised as `sessionCapabilities.delete`),
    /// append the environment and cwd it ran with to this file, one
    /// `name=value` line each: `CLAUDE_CONFIG_DIR`, `cwd`,
    /// `CLAUDE_CODE_PROJECT_DIR_NAME` and `CODEX_SQLITE_HOME` (`-` when
    /// unset). The delete itself acts as Claude's SDK does: it removes
    /// `<CLAUDE_CONFIG_DIR>/projects/*/<id>.jsonl` (following links) and
    /// the `<id>/` beside it, and answers an error when there is none. With
    /// no `CLAUDE_CONFIG_DIR` it removes nothing: the fake never touches a
    /// real home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_log: Option<String>,
    /// Answer `session/delete` only once this file exists, from a task of
    /// its own (its `delete_log` lines are written on receipt): a forget
    /// held in flight for exactly as long as the test says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_waits_for_file: Option<String>,
    /// On `session/delete`, act as codex-acp 1.13.0 does instead of
    /// Claude's SDK (plan 9d-ii, decision 10): Codex's `thread/archive`,
    /// which moves each rollout of the session under
    /// `$CODEX_HOME/sessions/` (at most three levels down) to
    /// `$CODEX_HOME/archived_sessions/`, deleting nothing. It appends the
    /// environment and cwd it ran with to this file first: `CODEX_HOME`,
    /// `cwd` and `CODEX_SQLITE_HOME` (`-` when unset). With no `CODEX_HOME`
    /// it moves nothing: the fake never touches a real home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_archive_log: Option<String>,
    /// After the archive, move `$CODEX_HOME` aside and make a fresh,
    /// empty directory in its place: a root swapped while the adapter ran.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub codex_archive_replaces_home: bool,
    /// After the archive, move `archived_sessions/` here and leave a
    /// symlink to it in its place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_archive_links_archived: Option<String>,
    /// At the start of every prompt, print the `mcpServers` of the latest
    /// `session/new` or `session/load` as an agent message chunk, their
    /// headers' values included: an agent that prints its gateway token
    /// (plan 8e decision 11).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub echo_servers: bool,
    /// Echo the actual ACP content blocks for same-prompt delivery tests.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub echo_prompt: bool,
    /// Answer codex-acp's hook extension methods (skills spec §8): with
    /// `None` they are `-32601 Method not found`, as from an adapter
    /// without them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_hooks: Option<FakeCodexHooks>,
    /// Advertise `quota` in `initialize` and answer `quota/status` with
    /// this `{pools}` (redesign 2026-12 §11.8); with `None` the method is
    /// not advertised and `-32601 Method not found`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_status: Option<serde_json::Value>,
    /// Sent as a `quota/status_update` notification before each prompt's
    /// answer, as an adapter that learnt of a limit during the turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_update: Option<serde_json::Value>,
    /// Advertise `auth.status` in `initialize` and answer `auth/status`
    /// with this `{state, accounts}`; with `None`, as `quota_status`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_status: Option<serde_json::Value>,
    /// Answer `quota/status` with `{"pools": []}` until a `session/new` or
    /// `session/load` succeeded on this connection, as Claude's adapter,
    /// which reads its usage through a live session (usage on demand).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub quota_needs_session: bool,
    /// Wait this long before answering `quota/status`: a slow adapter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_delay_ms: Option<u64>,
    /// After answering `auth/status`, push this as an `auth/status_update`
    /// notification a moment later: codex-acp's way, whose answer is
    /// `{"state":"unknown"}` until the update.
    #[serde(default)]
    pub auth_push: Option<serde_json::Value>,
    /// Exit instead of answering `quota/status`: an adapter that crashes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub quota_exit: bool,
}

/// What the fake answers `_codex/hooks/list` and `_codex/hooks/trust` with.
/// Both calls are logged to `session_log` as `{"method", "params"}` lines,
/// and a `CODEX_CONFIG` the fake starts with as an `{"env": {"CODEX_CONFIG"}}`
/// line, whether or not this is set.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FakeCodexHooks {
    /// Listed instead of the hooks of the `CODEX_CONFIG` the fake started
    /// with ([`FakeHookEntry::listed_from`]), as an adapter that lists
    /// other hooks than it was given would.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_list: Option<Vec<FakeHookEntry>>,
    /// `_codex/hooks/trust`'s `trusted`.
    pub trusted: bool,
}

/// The events Codex runs (`hennery_proto::hooks::CODEX_EVENTS`): the
/// pinned adapter lists hooks of these only.
pub const FAKE_CODEX_EVENTS: &[&str] = &[
    "SessionStart",
    "SessionEnd",
    "PreToolUse",
    "PostToolUse",
    "PermissionRequest",
    "PreCompact",
    "PostCompact",
    "SubagentStart",
    "SubagentStop",
];

/// The timeout the fake lists for a handler without one, in seconds.
pub const FAKE_DEFAULT_TIMEOUT_SEC: u64 = 600;

/// One `_codex/hooks/list` entry, listed with `source: "sessionFlags"` and
/// `trustStatus: "untrusted"`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FakeHookEntry {
    pub key: String,
    pub handler_type: String,
    pub command: String,
    pub matcher: Option<String>,
    pub timeout_sec: u64,
    pub current_hash: String,
}

impl FakeHookEntry {
    /// The entries the pinned codex-acp lists for a `CODEX_CONFIG`: one
    /// per `command` handler of an event Codex runs, keyed
    /// `/<session-flags>/config.toml:<event_snake>:<group>:<handler>`, its
    /// hash `sha256:` and the hex SHA-256 of its command. None for a value
    /// that is not a JSON object with a `hooks` object.
    pub fn listed_from(codex_config: &str) -> Vec<FakeHookEntry> {
        use sha2::Digest;
        let config: serde_json::Value = serde_json::from_str(codex_config).unwrap_or_default();
        let Some(hooks) = config.get("hooks").and_then(serde_json::Value::as_object) else {
            return Vec::new();
        };
        let mut entries = Vec::new();
        for (event, groups) in hooks {
            if !FAKE_CODEX_EVENTS.contains(&event.as_str()) {
                continue;
            }
            let groups = groups.as_array().map(Vec::as_slice).unwrap_or_default();
            for (g, group) in groups.iter().enumerate() {
                let handlers = group["hooks"].as_array().map(Vec::as_slice).unwrap_or_default();
                for (h, handler) in handlers.iter().enumerate() {
                    if handler["type"] != "command" {
                        continue;
                    }
                    let command = handler["command"].as_str().unwrap_or_default().to_string();
                    entries.push(FakeHookEntry {
                        key: format!("/<session-flags>/config.toml:{}:{g}:{h}", snake_case(event)),
                        handler_type: "command".into(),
                        matcher: group["matcher"].as_str().map(str::to_string),
                        timeout_sec: handler["timeout"].as_u64().unwrap_or(FAKE_DEFAULT_TIMEOUT_SEC),
                        current_hash: format!("sha256:{}", hex::encode(sha2::Sha256::digest(command.as_bytes()))),
                        command,
                    });
                }
            }
        }
        entries
    }
}

/// `PreToolUse` is `pre_tool_use`.
fn snake_case(event: &str) -> String {
    let mut out = String::with_capacity(event.len() + 4);
    for (i, c) in event.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// One question the fake asks its client during a prompt, and the chunk it
/// echoes the answer as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FakeAsk {
    /// `session/request_permission` for tool call `call-1`, with options
    /// `allow` (`allow_once`) and `reject` (`reject_once`). Echoed as
    /// `permission:selected:<option>` or `permission:cancelled`.
    Permission,
    /// `elicitation/create` in form mode, asking for a `name` string: only
    /// of a client whose `initialize` advertised `elicitation.form`, as the
    /// real adapters do (P-19). Echoed as `elicitation:accept:<content>`,
    /// `elicitation:decline`, `elicitation:cancel`, or, when not asked,
    /// `elicitation:unsupported`.
    Elicitation,
    /// An unsafe regular-expression form, which must be refused promptly.
    UnsafeElicitation,
    /// `_fake/unknown`, a method no client serves. Echoed as
    /// `unknown:error:<JSON-RPC code>`.
    Unknown,
    /// Like `Permission`, with a second option `allow_session` of a kind
    /// this build's schema does not know (`allow_for_session`): an adapter
    /// newer than hennery. Echoed like `Permission`.
    FuturePermission,
}

impl Default for FakeScript {
    fn default() -> Self {
        Self {
            prompt_usage: None,
            usage_update: None,
            chunks: vec!["Hello".into(), " world".into()],
            chunk_delay_ms: 0,
            prompt_queueing: false,
            steering_outcome: None,
            steering_gate: None,
            exit_after_chunks: None,
            stderr_lines: Vec::new(),
            stdout_lines: Vec::new(),
            grandchild_pid_file: None,
            grandchild_at_session: false,
            grandchild_detached: false,
            replay: Vec::new(),
            load_error: None,
            new_session_error: None,
            new_session_error_until: None,
            new_session_error_echoes: false,
            prompt_error: None,
            config_error: None,
            no_load_session: false,
            ignore_cancel: false,
            cancel_received_file: None,
            cancel_error: None,
            config_options: Vec::new(),
            model_switch_sets_mode: None,
            mode_switch_sets_model: None,
            prompt_sets_mode: None,
            config_log: None,
            session_log: None,
            log_prompts: false,
            empty_config_read_back: false,
            hang_config: false,
            slow_model_switch_ms: None,
            sticky_options: Vec::new(),
            config_in_update_only: false,
            model_switch_drops_option: None,
            announce_after_switch: false,
            announce_before_switch: false,
            flood: false,
            flood_interval_ms: None,
            model_switch_chunks_first: None,
            model_switch_answer_on_file: None,
            asks: Vec::new(),
            elicitation_schema: None,
            asks_at_once: false,
            crash_while_asking: false,
            ask_on_load: false,
            ask_on_load_waits: false,
            withdraw_asks: false,
            no_images: false,
            prompt_updates: Vec::new(),
            prompt_updates_repeat: 0,
            session_id: None,
            delete_log: None,
            delete_waits_for_file: None,
            codex_archive_log: None,
            codex_archive_replaces_home: false,
            codex_archive_links_archived: None,
            echo_servers: false,
            echo_prompt: false,
            codex_hooks: None,
            quota_status: None,
            quota_update: None,
            auth_status: None,
            quota_needs_session: false,
            quota_delay_ms: None,
            auth_push: None,
            quota_exit: false,
        }
    }
}

/// The `public_url` every test collector is set up with, and so the
/// `Origin` its state-changing requests carry.
pub const PUBLIC_URL: &str = "https://hennery.example";

/// The owner's password in test collectors.
pub const OWNER_PASSWORD: &str = "correct horse battery";

/// The owner's PHC string, from a check of `OWNER_PASSWORD` as a login
/// makes: what `Operator::open_session` opens a session on.
pub fn owner_phc(operator: &hennery_kernel::operator::Operator) -> String {
    operator
        .verify_password(OWNER_PASSWORD)
        .unwrap()
        .expect("the owner's password")
}

/// A client signed in as the owner of `operator`'s collector (kernel spec
/// §3.2), which is set up first if it is not: every request carries the
/// session cookie and the `public_url`'s `Origin`. The session is opened
/// through the operator directly, as a login would.
pub fn operator_client(operator: &hennery_kernel::operator::Operator) -> reqwest::Client {
    let now = hennery_kernel::secret::unix_now();
    if !operator.is_set_up().unwrap() {
        let token = operator.issue_setup_token(now).unwrap().unwrap();
        operator.set_up(&token, OWNER_PASSWORD, PUBLIC_URL, now).unwrap();
    }
    let token = operator
        .open_session("hennery-testkit", &owner_phc(operator), now)
        .unwrap()
        .unwrap();
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::COOKIE,
        format!("{}={token}", hennery_kernel::operator::SECURE_SESSION_COOKIE)
            .parse()
            .unwrap(),
    );
    headers.insert(reqwest::header::ORIGIN, PUBLIC_URL.parse().unwrap());
    reqwest::Client::builder().default_headers(headers).build().unwrap()
}

/// Environment variable carrying the script.
pub const SCRIPT_ENV: &str = "HENNERY_FAKE_ACP_SCRIPT";

/// Environment variable carrying `hennery-fake-codex`'s script.
pub const CODEX_SCRIPT_ENV: &str = "HENNERY_FAKE_CODEX_SCRIPT";

/// Behaviour of `hennery-fake-codex`, a stand-in for Codex 0.155.1's CLI
/// as a forget runs it (plan 9d-ii, decision 9): `--version`, and
/// `app-server` speaking its JSON-RPC (one JSON object per line, no
/// `jsonrpc` field) as 0.155.1 does.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FakeCodex {
    /// What `--version` prints after `codex-cli `.
    pub version: String,
    /// Appended to, one JSON object per line: first `{"spawn": …}` (the
    /// arguments, `CODEX_HOME`, `CODEX_SQLITE_HOME`,
    /// `CLAUDE_CODE_PROJECT_DIR_NAME` and the cwd), then `{"recv": line}`
    /// for every line the app-server reads, verbatim.
    pub log: String,
    #[serde(default)]
    pub initialize: FakeInitialize,
    /// `codexHome` in `initialize`'s answer; else `$CODEX_HOME`
    /// canonicalised, as Codex answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_home: Option<String>,
    #[serde(default)]
    pub delete: FakeDelete,
    /// The app-server writes its pid here, and ignores SIGTERM if
    /// `ignore_term`: only the group's SIGKILL ends it then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid_file: Option<String>,
    #[serde(default)]
    pub ignore_term: bool,
    /// `--version` never ends (writing `pid_file` first).
    #[serde(default)]
    pub hang_version: bool,
    /// The app-server starts a child of its own (`sleep`, in its process
    /// group, its stdio detached, SIGTERM ignored) and writes the child's
    /// pid here: for the group kill (the review's item 6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grandchild_pid_file: Option<String>,
}

/// Whether `name` is one of `thread`'s rollout files, as Codex names them
/// (`rollout-<timestamp>-<thread>[_<rollout>].jsonl[.zst]`): what the fakes
/// standing in for Codex find, as Codex finds them by its own index. Loose
/// on the timestamp; the host's own matcher is the strict one.
pub fn names_rollout_of(name: &str, thread: &str) -> bool {
    let Some(rest) = name.strip_prefix("rollout-").and_then(|r| r.get(20..)) else {
        return false;
    };
    let Some(rest) = rest.strip_prefix(thread) else {
        return false;
    };
    let rest = rest.strip_suffix(".zst").unwrap_or(rest);
    let Some(rest) = rest.strip_suffix(".jsonl") else {
        return false;
    };
    rest.is_empty() || rest.starts_with('_')
}

/// Whether `name` is a date directory `depth` levels under `sessions/`
/// (`YYYY`, then `MM`, then `DD`), as Codex lays them out.
pub fn is_codex_date_dir(name: &str, depth: usize) -> bool {
    let len = if depth == 1 { 4 } else { 2 };
    name.len() == len && name.bytes().all(|b| b.is_ascii_digit())
}

/// How the fake answers `initialize`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FakeInitialize {
    /// As Codex does: `userAgent`, `codexHome`, `platformFamily`,
    /// `platformOs`, then a `remoteControl/status/changed` notification.
    #[default]
    Answer,
    /// `-32600`, as Codex answers a client name it cannot use.
    Error,
    /// Never.
    Hang,
    /// It exits at once, answering nothing.
    Exit,
}

/// How the fake answers `thread/delete` (after `initialize`; before it,
/// `-32600 Not initialized`, as Codex does).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FakeDelete {
    /// As Codex does: each rollout of the thread under `sessions/` (at most
    /// three levels down) and `archived_sessions/` is removed, then `{}`
    /// and a `thread/deleted` notification; with none, `-32600 no rollout
    /// found for thread id <id>`.
    #[default]
    Delete,
    /// `{}`, but the rollouts stay: for the check afterwards (B4).
    AnswerButKeep,
    /// `-32600 cannot delete thread <id>: forked history still references it`.
    ForkedHistory,
    /// `-32600 thread is not persisted and cannot be deleted: <id>`.
    Ephemeral,
    /// `-32600 live internal threads can only be removed by their owner`.
    LiveWorker,
    /// The method is unknown to this Codex: `-32600 Invalid request:
    /// unknown variant`, as 0.155.1 answers any method it does not know.
    UnknownMethod,
    /// `-32601`, JSON-RPC's own method not found.
    MethodNotFound,
    /// `-32603 failed to delete thread: …`: a failure midway.
    Internal,
    /// Never.
    Hang,
    /// The app-server exits once it has read the request, answering
    /// nothing: the delete may have run.
    Exit,
}

/// Exit status of the fake adapter when `exit_after_chunks` fires.
pub const CRASH_EXIT_CODE: i32 = 3;

/// Run `program --version` once and wait for it to end, before a test times
/// anything that runs it. macOS checks a newly built program at its first
/// exec, one program at a time for the whole machine: 4–15 s here, more in
/// a workspace run, which would otherwise land inside a deadline the test
/// means to measure (a Codex forget's app-server share is 8 s). The host's
/// install runs the programs it downloads once for the same reason
/// (`install::first_runs`).
pub fn first_exec(program: &str) {
    let status = std::process::Command::new(program)
        .arg("--version")
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap_or_else(|err| panic!("{program} --version: {err}"));
    assert!(status.success(), "{program} --version: {status}");
}

/// Whether a process with this pid is still alive (signal 0 probe). A zombie
/// counts as alive until its parent reaps it.
pub fn pid_alive(pid: i32) -> bool {
    // SAFETY: kill(2) with signal 0 only checks for existence/permission.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Make `fd` this process's descriptor `at`, open across `exec`: for a
/// `pre_exec` hook that hands a child a descriptor at a fixed number. When
/// `fd` already is `at`, `dup2` would be a no-op that keeps close-on-exec,
/// so the flag is cleared instead. Async-signal-safe (`dup2`, `fcntl`).
pub fn place_fd(fd: i32, at: i32) -> std::io::Result<()> {
    // SAFETY: dup2(2) and fcntl(2) on descriptor numbers; neither allocates.
    let rc = unsafe {
        if fd == at {
            libc::fcntl(at, libc::F_SETFD, 0)
        } else {
            libc::dup2(fd, at)
        }
    };
    if rc < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// A config catalogue like a real adapter's, for `FakeScript::config_options`:
/// `model` (category `model`: `small` | `large`, current `small`), `effort`
/// (category `thought_level`: `low` | `high`, current `low`), `fast` (a
/// boolean, off) and `mode` (category `mode`: `default` | `plan` |
/// `bypass`, current `default`).
pub fn sample_config_options() -> Vec<serde_json::Value> {
    let select = |id: &str, category: &str, current: &str, values: &[&str]| {
        let options: Vec<serde_json::Value> = values
            .iter()
            .map(|v| serde_json::json!({ "value": v, "name": v }))
            .collect();
        serde_json::json!({
            "id": id, "name": id, "category": category, "type": "select",
            "currentValue": current, "options": options
        })
    };
    vec![
        select("model", "model", "small", &["small", "large"]),
        select("effort", "thought_level", "low", &["low", "high"]),
        serde_json::json!({ "id": "fast", "name": "fast", "type": "boolean", "currentValue": false }),
        select("mode", "mode", "default", &["default", "plan", "bypass"]),
    ]
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// `value` with `{n}` in every string replaced by `round`.
pub fn numbered(value: &serde_json::Value, round: usize) -> serde_json::Value {
    match value {
        serde_json::Value::String(text) => serde_json::Value::String(text.replace("{n}", &round.to_string())),
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(|item| numbered(item, round)).collect())
        }
        serde_json::Value::Object(fields) => serde_json::Value::Object(
            fields
                .iter()
                .map(|(key, item)| (key.clone(), numbered(item, round)))
                .collect(),
        ),
        other => other.clone(),
    }
}
