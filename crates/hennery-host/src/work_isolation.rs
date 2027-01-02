//! Linux-only fixed lockfile check. No agent, shell, local workspace or
//! provider credential crosses this boundary. The installed binary is trusted.
use anyhow::{Result, ensure};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

/// kill_on_drop alone can leave a zombie until an unrelated SIGCHLD
/// wakes the Tokio orphan queue. Request termination immediately and
/// explicitly reap this PID even if the IO future was cancelled.
pub(crate) struct CheckedChild(pub(crate) Option<tokio::process::Child>);
impl Drop for CheckedChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take()
            && child.id().is_some()
        {
            let _ = child.start_kill();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    let _ = child.wait().await;
                });
            }
        }
    }
}

static AVAILABLE: AtomicBool = AtomicBool::new(false);
pub(crate) fn available() -> bool {
    AVAILABLE.load(Ordering::Acquire)
}

/// A library embedding hennery-host alone does not implement the re-exec
/// entrypoint. Only the CLI calls this before advertising the capability.
pub async fn probe() {
    if cfg!(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )) {
        let ok = execute(
            b"1",
            br#"{"version":"1"}"#,
            br#"{"version":"1","packages":{"":{"version":"1"}}}"#,
        )
        .await;
        AVAILABLE.store(matches!(ok, Ok(true)), Ordering::Release);
    }
}

pub(crate) async fn execute(expected: &[u8], package: &[u8], lock: &[u8]) -> Result<bool> {
    ensure!(cfg!(target_os = "linux") && expected.len() <= 96 && package.len() <= 65536 && lock.len() <= 65536);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        use std::process::Stdio;
        let child = Command::new("/proc/self/exe")
            .arg("--internal-work-lock-v1")
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut guard = CheckedChild(Some(child));
        let child = guard.0.as_mut().unwrap();
        let mut sink = child.stdin.take().unwrap();
        let source = child.stdout.take().unwrap();
        // One private, immutable, two-file checkout. The command consumes
        // fixed slots, never strings interpreted as paths.
        for bytes in [expected, package, lock] {
            sink.write_all(&(bytes.len() as u32).to_le_bytes()).await?;
            sink.write_all(bytes).await?;
        }
        drop(sink);
        let mut out = Vec::new();
        source.take(2).read_to_end(&mut out).await?;
        ensure!(
            child.wait().await?.success() && matches!(out.as_slice(), [0] | [1]),
            "unavailable"
        );
        Ok(out[0] == 1)
    })
    .await?
}

pub fn child() -> ExitCode {
    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
    if std::env::vars_os().next().is_none()
        && std::env::args_os().count() == 2
        && linux::confine().is_ok()
        && compare(std::io::stdin().lock(), std::io::stdout().lock()).is_ok()
    {
        return ExitCode::SUCCESS;
    }
    ExitCode::FAILURE
}

#[cfg(any(test, all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))))]
fn compare(mut input: impl std::io::Read, mut output: impl std::io::Write) -> Result<()> {
    let mut slot = |max: u32| -> Result<Vec<u8>> {
        let n = u32::from_le_bytes({
            let mut b = [0; 4];
            input.read_exact(&mut b)?;
            b
        });
        ensure!(n > 0 && n <= max);
        let mut bytes = vec![0; n as usize];
        input.read_exact(&mut bytes)?;
        Ok(bytes)
    };
    let expected = slot(96)?;
    let package = slot(65536)?;
    let lock = slot(65536)?;
    ensure!(input.read(&mut [0])? == 0);
    output.write_all(&[u8::from(matches_versions(&expected, &package, &lock)?)])?;
    Ok(())
}

#[cfg(any(test, all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))))]
fn matches_versions(expected: &[u8], package: &[u8], lock: &[u8]) -> Result<bool> {
    use serde::Deserialize;
    #[derive(Deserialize)]
    struct Package {
        version: String,
    }
    #[derive(Deserialize)]
    struct Lock {
        version: String,
        packages: Roots,
    }
    #[derive(Deserialize)]
    struct Roots {
        #[serde(rename = "")]
        root: Package,
    }
    // serde also decodes structs from positional arrays. Require objects
    // even at the nested root entry. The struct pass rejects duplicate keys.
    let object = |bytes: &[u8]| -> Result<serde_json::Value> {
        let v: serde_json::Value = serde_json::from_slice(bytes)?;
        ensure!(v.is_object());
        Ok(v)
    };
    object(package)?;
    let v = object(lock)?;
    ensure!(v["packages"].is_object() && v["packages"][""].is_object());
    let p: Package = serde_json::from_slice(package)?;
    let l: Lock = serde_json::from_slice(lock)?;
    Ok(p.version.as_bytes() == expected && p.version == l.version && p.version == l.packages.root.version)
}

#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
mod linux {
    use super::*;
    use libc::{sock_filter as Insn, sock_fprog};
    // Linux UAPI audit.h. Reject foreign syscall ABIs before comparing numbers.
    #[cfg(target_arch = "x86_64")]
    const ARCH: u32 = 0xc000003e;
    #[cfg(target_arch = "aarch64")]
    const ARCH: u32 = 0xc00000b7;

    pub(super) fn confine() -> Result<()> {
        // serde_json can use IndexMap. Seed this thread's RandomState
        // before closing /dev/urandom and denying getrandom.
        let _ = std::collections::hash_map::RandomState::new();
        let load = |offset| Insn {
            code: 0x20,
            jt: 0,
            jf: 0,
            k: offset,
        }; // BPF_LD W ABS
        let eq = |n| Insn {
            code: 0x15,
            jt: 0,
            jf: 1,
            k: n,
        }; // JEQ, skip next on mismatch
        let ret = |k| Insn {
            code: 0x06,
            jt: 0,
            jf: 0,
            k,
        };
        let deny = ret(libc::SECCOMP_RET_ERRNO | libc::EPERM as u32);
        let allow = ret(libc::SECCOMP_RET_ALLOW);
        let mut filter = vec![
            load(4),
            Insn {
                code: 0x15,
                jt: 1,
                jf: 0,
                k: ARCH,
            },
            deny,
            load(0),
        ];
        for nr in [
            libc::SYS_read,
            libc::SYS_write,
            libc::SYS_exit,
            libc::SYS_exit_group,
            libc::SYS_brk,
            libc::SYS_munmap,
            libc::SYS_mremap,
        ] {
            filter.extend([eq(nr as u32), allow]);
        }
        // Only non-executable anonymous allocator mappings. No open, socket,
        // exec, clone, ptrace, fd transfer, process control or privilege calls.
        filter.extend([
            Insn {
                code: 0x15,
                jt: 1,
                jf: 0,
                k: libc::SYS_mmap as u32,
            },
            deny,
            load(32),
            Insn {
                code: 0x45,
                jt: 0,
                jf: 1,
                k: libc::PROT_EXEC as u32,
            },
            deny,
            load(40),
            Insn {
                code: 0x45,
                jt: 0,
                jf: 1,
                k: libc::MAP_ANONYMOUS as u32,
            },
            allow,
            deny,
        ]);
        let policy = sock_fprog {
            len: filter.len() as u16,
            filter: filter.as_mut_ptr(),
        };
        // SAFETY: single-threaded re-exec before reading stdin. The kernel
        // copies the complete filter while both arrays and pointers are live.
        unsafe {
            ensure!(libc::syscall(libc::SYS_close_range, 2u32, u32::MAX, 0u32) == 0);
            for (resource, max) in [
                (libc::RLIMIT_CORE, 0),
                (libc::RLIMIT_CPU, 2),
                (libc::RLIMIT_AS, 128 << 20),
            ] {
                ensure!(
                    libc::setrlimit(
                        resource,
                        &libc::rlimit {
                            rlim_cur: max,
                            rlim_max: max
                        }
                    ) == 0
                );
            }
            ensure!(libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) == 0);
            ensure!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0);
            ensure!(libc::syscall(libc::SYS_seccomp, libc::SECCOMP_SET_MODE_FILTER, 0, &policy) == 0);
            // Negative canaries on every execution, before receiving content.
            let denied = |result| result == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
            ensure!(denied(libc::open(c"/".as_ptr(), libc::O_RDONLY)));
            ensure!(denied(libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0)));
            ensure!(denied(libc::dup(0)));
            ensure!(denied(libc::chdir(c"/".as_ptr())));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frame_accepts_only_the_three_bounded_slots() {
        let mut frame = Vec::new();
        for input in [
            "1",
            r#"{"version":"1"}"#,
            r#"{"version":"1","packages":{"":{"version":"1"}}}"#,
        ] {
            frame.extend_from_slice(&(input.len() as u32).to_le_bytes());
            frame.extend_from_slice(input.as_bytes());
        }
        let mut out = vec![];
        compare(&frame[..], &mut out).unwrap();
        frame[4] = b'2';
        compare(&frame[..], &mut out).unwrap();
        assert!(compare(&frame[..frame.len() - 1], &mut out).is_err());
        frame.push(1);
        assert!(compare(&frame[..], &mut out).is_err());
        frame[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(compare(&frame[..], &mut out).is_err());
        assert_eq!(out, [1, 0]);
    }

    #[test]
    fn both_root_versions_are_required() {
        let p = br#"{"version":"1","scripts":{"test":"ignored"}}"#;
        let ok = br#"{"version":"1","packages":{"":{"version":"1"}}}"#;
        assert!(matches_versions(b"1", p, ok).unwrap());
        assert!(!matches_versions(b"2", p, ok).unwrap());
        assert!(!matches_versions(b"1", p, br#"{"version":"1","packages":{"":{"version":"2"}}}"#).unwrap());
        for malformed in [
            r#"{"version":"1"}"#,
            r#"{"version":"1","packages":{"":["1"]}}"#,
            r#"{"version":"1","packages":{"":{"version":"1","version":"1"}}}"#,
        ] {
            assert!(matches_versions(b"1", p, malformed.as_bytes()).is_err());
        }
    }
}
