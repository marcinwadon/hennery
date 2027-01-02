//! One credentialed broker and a fixed, data-only test. No workspace,
//! executable, environment, URLs or commands are supplied by the caller.
use super::{api, name};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::process::Command;

const MAX: usize = 64 * 1024;
fn oid(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit())
}
fn file<'a>(tree: &'a Value, path: &str) -> Result<&'a str> {
    ensure!(tree["truncated"] == false, "incomplete tree");
    let mut entries = tree["tree"]
        .as_array()
        .context("missing tree")?
        .iter()
        .filter(|e| e["path"] == path);
    let f = entries.next().context("missing package")?;
    ensure!(
        entries.next().is_none()
            && f["mode"] == "100644"
            && f["type"] == "blob"
            && f["size"].as_u64().is_some_and(|s| s <= MAX as u64),
        "unsafe file"
    );
    f["sha"].as_str().filter(|s| oid(s)).context("missing oid")
}

// Each checkout slot holds one immutable regular file. Object
// names use Git's SHA-1 format. Evidence also records SHA-256 of the bytes.
fn checkout(blob: &Value, id: &str) -> Result<Vec<u8>> {
    ensure!(blob["sha"] == id && blob["encoding"] == "base64", "wrong object");
    let encoded = blob["content"]
        .as_str()
        .filter(|s| s.len() <= MAX * 2)
        .context("oversize")?;
    let bytes = STANDARD.decode(encoded.replace(['\n', '\r'], ""))?;
    ensure!(bytes.len() <= MAX && blob["size"] == bytes.len(), "wrong size");
    let git_id = sha1::Sha1::new()
        .chain_update(format!("blob {}\0", bytes.len()))
        .chain_update(&bytes)
        .finalize();
    ensure!(hex::encode(git_id) == id, "foreign blob");
    Ok(bytes)
}

// This is the entire verifier. No package manager, lifecycle hook, JS,
// templating, network, filesystem, credential or agent interface.
fn check(bytes: &[u8], expected: &str) -> Result<bool> {
    #[derive(Deserialize)]
    struct Manifest {
        version: String,
    }
    ensure!(
        bytes.iter().find(|c| !c.is_ascii_whitespace()) == Some(&b'{'),
        "expected object"
    );
    Ok(serde_json::from_slice::<Manifest>(bytes)?.version == expected)
}

pub(super) fn restrict(cmd: &mut Command) {
    cmd.env_clear();
    for key in [
        "PATH",
        "HOME",
        "XDG_CONFIG_HOME",
        "GH_CONFIG_DIR",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
}

pub(super) async fn run(
    mut cmd: Command,
    vars: &Value,
    n: u64,
    head: &str,
    expected: &str,
    binding: &str,
    isolated: Option<i64>,
) -> Result<Value> {
    let repo = format!("{}/{}", name(&vars["o"])?, name(&vars["r"])?);
    ensure!(
        vars.as_object().is_some_and(|v| v.len() == 2)
            && (1..=i32::MAX as u64).contains(&n)
            && oid(head)
            && binding.len() == 64
            && binding.bytes().all(|c| c.is_ascii_hexdigit())
            && !expected.is_empty()
            && expected.len() <= 96
            && expected
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c)),
        "invalid profile"
    );
    let program = cmd.as_std().get_program().to_owned();
    restrict(&mut cmd);
    let get = |path: String| {
        let mut next = Command::new(&program);
        restrict(&mut next);
        async move { api(next, &path, None).await }
    };
    let root = format!("repos/{repo}");
    let pr = api(cmd, &format!("{root}/pulls/{n}"), None).await?;
    ensure!(
        pr["number"] == n
            && pr["state"] == "open"
            && pr["head"]["sha"] == head
            && pr["base"]["repo"]["full_name"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(&repo)),
        super::GhFailure("source_changed")
    );
    let base = pr["base"]["sha"].as_str().filter(|s| oid(s)).context("missing base")?;
    let commit = get(format!("{root}/git/commits/{head}")).await?;
    ensure!(commit["sha"] == head, "wrong checkout");
    let tree_id = commit["tree"]["sha"]
        .as_str()
        .filter(|s| oid(s))
        .context("missing tree")?;
    let tree = get(format!("{root}/git/trees/{tree_id}")).await?;
    ensure!(tree["sha"] == tree_id, "wrong tree");
    let id = file(&tree, "package.json")?;
    let blob = get(format!("{root}/git/blobs/{id}")).await?;
    let bytes = checkout(&blob, id)?;
    if let Some(expires) = isolated {
        let lock_id = file(&tree, "package-lock.json")?;
        let lock_blob = get(format!("{root}/git/blobs/{lock_id}")).await?;
        let lock = checkout(&lock_blob, lock_id)?;
        ensure!(super::remaining(expires).is_some(), super::GhFailure("lease_expired"));
        let passed = crate::work_isolation::execute(expected.as_bytes(), &bytes, &lock)
            .await
            .map_err(|_| super::GhFailure("isolation_unavailable"))?;
        return Ok(
            json!({"binding":binding,"repository":repo,"number":n,"base":base,"head":head,
            "tree":tree_id,"blob":id,"sha256":hex::encode(Sha256::digest(&bytes)),"passed":passed,
            "isolated":{"command":"npm.lock_version.v1","lock_blob":lock_id,
                "lock_sha256":hex::encode(Sha256::digest(&lock))}}),
        );
    }
    let passed = check(&bytes, expected)?;
    Ok(
        json!({"binding":binding,"repository":repo,"number":n,"base":base,"head":head,
        "tree":tree_id,"blob":id,"sha256":hex::encode(Sha256::digest(&bytes)),"passed":passed}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hennery_proto::github::WorkGithubRead;

    #[test]
    fn refuses_unsafe_or_ambiguous_checkout_material() {
        let entry = json!({"path":"package.json","type":"blob","mode":"100644","sha":"a".repeat(40),"size":30});
        for (field, v) in [
            ("mode", json!("120000")),
            ("mode", json!("100755")),
            ("type", json!("commit")),
            ("path", json!(".github/package.json")),
            ("path", json!("../package.json")),
            ("size", json!(MAX + 1)),
        ] {
            let mut bad = entry.clone();
            bad[field] = v;
            assert!(file(&json!({"truncated":false,"tree":[bad]}), "package.json").is_err());
        }
        assert!(file(&json!({"truncated":true,"tree":[entry]}), "package.json").is_err());
        assert!(file(&json!({"truncated":false,"tree":[entry,entry]}), "package.json").is_err());
        assert!(check(br#"{"version":"a","version":"b"}"#, "a").is_err());
        assert!(check(br#"["a"]"#, "a").is_err());
        assert!(!check(br#"{"version":"a"}"#, "b").unwrap());
        let id = "b".repeat(40);
        assert!(checkout(&json!({"sha":id,"encoding":"base64","content":"YWJj","size":3}), &id).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fixed_probe_checks_git_objects_without_running_project_or_forwarding_secrets() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let tmp = tempfile::tempdir().unwrap();
        let executable = tmp.path().join("gh");
        let bytes = br#"{"version":"1.0.2","scripts":{"preinstall":"exit 13"},"secret":"omit me"}"#;
        let head = "a".repeat(40);
        let tree = "b".repeat(40);
        let id = hex::encode(
            sha1::Sha1::new()
                .chain_update(format!("blob {}\0", bytes.len()))
                .chain_update(bytes)
                .finalize(),
        );
        let mut script = String::from(
            "#!/bin/sh\nset -eu\ntest \"$PWD\" = /\ntest -z \"${UNRELATED_CREDENTIAL-}\"\ncase \"$*\" in\n",
        );
        for (path, value) in [
            (
                "pulls/7".to_owned(),
                json!({"number":7,"state":"open","head":{"sha":head},"base":{"repo":{"full_name":"fake/widget"},"sha":"c".repeat(40)}}),
            ),
            (format!("git/commits/{head}"), json!({"sha":head,"tree":{"sha":tree}})),
            (
                format!("git/trees/{tree}"),
                json!({"sha":tree,"truncated":false,"tree":[{"path":"package.json","type":"blob","mode":"100644","size":bytes.len(),"sha":id}]}),
            ),
            (
                format!("git/blobs/{id}"),
                json!({"sha":id,"encoding":"base64","content":STANDARD.encode(bytes),"size":bytes.len()}),
            ),
        ] {
            script.push_str(&format!(
                "'api --hostname github.com repos/fake/widget/{path}') echo '{value}' ;;\n"
            ));
        }
        script.push_str("*) exit 12 ;;\nesac\n");
        fs::write(&executable, script).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let read = WorkGithubRead::PackageVersion {
            number: 7,
            head: head.clone(),
            expected: "1.0.2".into(),
            binding: "d".repeat(64),
        };
        let vars = json!({"o":"fake","r":"widget"});
        let mut cmd = Command::new(&executable);
        cmd.env("UNRELATED_CREDENTIAL", "must not propagate");
        let v = super::super::execute(cmd, read.clone(), vars.clone()).await.unwrap();
        assert_eq!(v["passed"], true);
        assert_eq!(v["blob"], id);
        assert!(!v.to_string().contains("omit me"));
        for field in ["path", "command", "credential", "url", "mode"] {
            let mut extra = vars.clone();
            extra[field] = json!("override");
            assert!(
                super::super::execute(Command::new(&executable), read.clone(), extra)
                    .await
                    .is_err()
            );
        }
        assert_eq!(
            run(
                Command::new(&executable),
                &vars,
                7,
                &"e".repeat(40),
                "1.0.2",
                &"d".repeat(64),
                None
            )
            .await
            .unwrap_err()
            .to_string(),
            "source_changed"
        );
    }
}
