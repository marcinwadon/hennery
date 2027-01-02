//! Run only the built-in Work observation reads under this host's GitHub CLI identity.
mod package;
use crate::{projects::Probes, uplink::Uplink};
use anyhow::{Context, Result, ensure};
use hennery_proto::{frames::HostFrame, github::WorkGithubRead};
use serde_json::{Value, json};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

impl Probes {
    pub fn work_github(&self, uplink: &Uplink, request_id: String, read: WorkGithubRead, variables: Value) {
        let Ok(admission) = self.github_admissions.clone().try_acquire_owned() else {
            uplink.reply(failed(request_id, "busy"));
            return;
        };
        let reads = self.github_reads.clone();
        let uplink = uplink.clone();
        tokio::spawn(async move {
            let _admission = admission;
            let Ok(Ok(_slot)) = tokio::time::timeout(Duration::from_secs(26), reads.acquire_owned()).await else {
                uplink.reply(failed(request_id, "busy"));
                return;
            };
            let response =
                tokio::time::timeout(Duration::from_secs(25), execute(Command::new("gh"), read, variables)).await;
            uplink.reply(match response {
                Ok(Ok(result)) => HostFrame::WorkGithubResult { request_id, result },
                Ok(Err(err)) => failed(
                    request_id,
                    err.downcast_ref::<GhFailure>()
                        .map_or("host_github_unavailable", |e| e.0),
                ),
                Err(_) => failed(request_id, "source_temporary"),
            });
        });
    }
}
fn failed(request_id: String, code: &str) -> HostFrame {
    HostFrame::Error {
        request_id,
        code: code.into(),
        message: "Host GitHub read unavailable.".into(),
    }
}
fn name(value: &Value) -> Result<&str> {
    let s = value.as_str().context("missing name")?;
    ensure!(
        !s.is_empty()
            && s.len() <= 100
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')),
        "invalid name"
    );
    Ok(s)
}
fn endpoint(read: &WorkGithubRead, vars: &Value) -> Result<String> {
    use WorkGithubRead::*;
    let owner = name(&vars["o"])?;
    let repo = name(&vars["r"])?;
    let valid_number = |n: u64| (1..=i32::MAX as u64).contains(&n);
    let valid_cursor = |v: &Value| {
        v.as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 2048 && !s.chars().any(char::is_control))
    };
    let obj = vars.as_object().context("missing variables")?;
    let count = match read {
        Open { .. } | Closed { .. } => {
            ensure!(obj.contains_key("after") && (vars["after"].is_null() || valid_cursor(&vars["after"])));
            3
        }
        Threads { number } => {
            ensure!(valid_number(*number) && vars["n"].as_u64() == Some(*number) && valid_cursor(&vars["c"]));
            4
        }
        Pull { number } => {
            ensure!(valid_number(*number) && vars["n"].as_u64() == Some(*number));
            3
        }
        Tracked { numbers } => {
            ensure!(!numbers.is_empty() && numbers.len() <= 25 && numbers.iter().copied().all(valid_number));
            2
        }
        PackageVersion { .. } => anyhow::bail!("separate probe required"),
        Issue { number } => {
            ensure!(valid_number(*number) && obj.len() == 2);
            return Ok(format!("repos/{owner}/{repo}/issues/{number}"));
        }
    };
    ensure!(obj.len() == count);
    Ok("graphql".into())
}

#[derive(Debug)]
struct GhFailure(&'static str);

impl std::fmt::Display for GhFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for GhFailure {}

fn gh_failure(stderr: &[u8], stdout: &[u8]) -> GhFailure {
    let diagnostic = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    let errors = serde_json::from_slice::<Value>(stdout).ok();
    let rate_limited = errors
        .as_ref()
        .and_then(|v| v["errors"].as_array())
        .is_some_and(|errors| errors.iter().any(|e| e["type"] == "RATE_LIMITED"));
    GhFailure(
        if rate_limited || ["rate limit", "http 429"].iter().any(|s| diagnostic.contains(s)) {
            "source_limit"
        } else if ["http 401", "http 403", "gh auth login", "resource not accessible"]
            .iter()
            .any(|s| diagnostic.contains(s))
        {
            "source_auth"
        } else if ["http 500", "http 502", "http 503", "http 504", "timed out"]
            .iter()
            .any(|s| diagnostic.contains(s))
        {
            "source_temporary"
        } else {
            "host_github_unavailable"
        },
    )
}

async fn read_capped(stream: impl tokio::io::AsyncRead + Unpin, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    stream.take(limit + 1).read_to_end(&mut bytes).await?;
    ensure!(bytes.len() as u64 <= limit);
    Ok(bytes)
}

async fn execute(cmd: Command, read: WorkGithubRead, variables: Value) -> Result<Value> {
    if let WorkGithubRead::PackageVersion {
        number,
        head,
        expected,
        binding,
    } = read
    {
        return package::run(cmd, &variables, number, &head, &expected, &binding).await;
    }
    let path = endpoint(&read, &variables)?;
    let body = if matches!(read, WorkGithubRead::Issue { .. }) {
        None
    } else {
        Some(serde_json::to_vec(
            &json!({"query":read.query(),"variables":variables}),
        )?)
    };
    api(cmd, &path, body).await
}

async fn api(mut cmd: Command, path: &str, input: Option<Vec<u8>>) -> Result<Value> {
    cmd.current_dir("/")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .args(["api", "--hostname", "github.com", path]);
    if input.is_some() {
        cmd.args(["--method", "POST", "--input", "-"]);
    }
    let mut child = cmd
        .kill_on_drop(true)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(input) = input {
        child.stdin.take().context("stdin")?.write_all(&input).await?;
    }
    const LIMIT: u64 = 2 << 20;
    let stdout = child.stdout.take().context("stdout")?;
    let stderr = child.stderr.take().context("stderr")?;
    let (output, diagnostic) = tokio::try_join!(read_capped(stdout, LIMIT), read_capped(stderr, 8192))?;
    if !child.wait().await?.success() {
        return Err(gh_failure(&diagnostic, &output).into());
    }
    Ok(serde_json::from_slice(&output)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn github_errors_expose_only_a_fixed_category() {
        for (error, code) in [
            ("gh: HTTP 502", "source_temporary"),
            ("gh: API rate limit exceeded (HTTP 403)", "source_limit"),
            ("gh: HTTP 401", "source_auth"),
            ("sensitive diagnostic", "host_github_unavailable"),
        ] {
            assert_eq!(gh_failure(error.as_bytes(), b"").0, code);
        }
        assert_eq!(
            gh_failure(b"", br#"{"errors":[{"type":"RATE_LIMITED"}]}"#).0,
            "source_limit"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn gh_receives_fixed_query_on_stdin() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let tmp = tempfile::tempdir().unwrap();
        let executable = tmp.path().join("gh");
        fs::write(
            &executable,
            r#"#!/bin/sh
test "$PWD" = / || exit 1
test "$*" = "api --hostname github.com graphql --method POST --input -" || exit 1
cat
"#,
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let vars = json!({"o":"owner","r":"repository","after":null});
        let response = execute(
            Command::new(executable),
            WorkGithubRead::Open { inventory: false },
            vars.clone(),
        )
        .await
        .unwrap();
        assert_eq!(response["variables"], vars);
        assert!(response["query"].as_str().unwrap().contains("states:[OPEN]"));
    }

    #[test]
    fn only_fixed_reads_for_valid_objects() {
        let issue = WorkGithubRead::Issue { number: 42 };
        assert_eq!(
            endpoint(&issue, &json!({"o":"owner","r":"repo"})).unwrap(),
            "repos/owner/repo/issues/42"
        );
        for vars in [
            json!({"o":"..","r":"x"}),
            json!({"o":"owner","r":"x?redirect=1"}),
            json!({"o":"x","r":"y","query":"mutation{}"}),
        ] {
            assert!(endpoint(&issue, &vars).is_err());
        }
        assert!(
            endpoint(
                &WorkGithubRead::Tracked { numbers: vec![1; 26] },
                &json!({"o":"x","r":"y"})
            )
            .is_err()
        );
    }
}
