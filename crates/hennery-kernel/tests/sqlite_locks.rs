//! A second process observes SQLite's real POSIX locks. In-process SQLite
//! connections share bookkeeping and cannot detect an unrelated raw close.
use hennery_kernel::db;
use std::os::fd::AsRawFd;
use std::process::Command;

#[test]
fn sqlite_lock_probe_child() {
    let Some(path) = std::env::var_os("HENNERY_TEST_LOCK_PATH") else {
        return;
    };
    let offset: libc::off_t = std::env::var("HENNERY_TEST_LOCK_OFFSET").unwrap().parse().unwrap();
    let file = std::fs::OpenOptions::new().read(true).write(true).open(path).unwrap();
    // SAFETY: all fields are initialized below and fcntl writes only this flock.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as _;
    lock.l_whence = libc::SEEK_SET as _;
    lock.l_start = offset;
    lock.l_len = 1;
    // F_GETLK observes locks only; it does not acquire or release one.
    assert_eq!(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut lock) }, 0);
    assert_ne!(
        lock.l_type,
        libc::F_UNLCK as libc::c_short,
        "SQLite's POSIX lock was lost"
    );
}

fn assert_locked(path: &std::path::Path, offset: i64) {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "sqlite_lock_probe_child", "--nocapture"])
        .env("HENNERY_TEST_LOCK_PATH", path)
        .env("HENNERY_TEST_LOCK_OFFSET", offset.to_string())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
}

#[test]
fn opening_a_database_preserves_its_shared_memory_deadman_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let seed = rusqlite::Connection::open(&path).unwrap();
    seed.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES(1)")
        .unwrap();
    let _conn = db::open(&path).unwrap();
    assert_locked(&dir.path().join("db-shm"), 128);
}

#[test]
fn opening_another_owned_connection_preserves_database_and_shm_locks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let first = db::open(&path).unwrap();
    first
        .execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES(1)")
        .unwrap();
    assert_locked(&path, 1_073_741_826);
    let second = db::open(&path).unwrap();
    assert_locked(&path, 1_073_741_826);
    assert_locked(&dir.path().join("db-shm"), 128);
    assert_eq!(
        second.query_row("SELECT x FROM t", [], |r| r.get::<_, i64>(0)).unwrap(),
        1
    );
}

#[test]
fn a_symlinked_sidecar_is_refused_before_sqlite_or_chmod_can_follow_it() {
    use std::os::unix::fs::PermissionsExt;
    for suffix in ["-wal", "-shm"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        drop(db::open(&path).unwrap());
        let target = dir.path().join("elsewhere");
        std::fs::write(&target, b"untouched").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join(format!("db{suffix}"))).unwrap();
        assert!(db::open(&path).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
        assert_eq!(std::fs::metadata(target).unwrap().permissions().mode() & 0o777, 0o644);
    }
}
