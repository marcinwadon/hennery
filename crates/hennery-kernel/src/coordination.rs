//! Process ownership and the owner lifecycle gate. Every writer opens through
//! `db::open`, even before the first optional registration exists.

use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};

type Identity = (u64, u64);
type Registry = Mutex<HashMap<Identity, Weak<Coordination>>>;
fn registry() -> &'static Registry {
    static OWNERS: OnceLock<Registry> = OnceLock::new();
    OWNERS.get_or_init(Mutex::default)
}

fn identity(metadata: &std::fs::Metadata) -> Identity {
    (metadata.dev(), metadata.ino())
}

/// Reentrant on one thread so a store can call a second module while it
/// owns the gate. Guards cannot cross an await or move to another thread.
#[derive(Debug, Default)]
pub struct Gate {
    state: Mutex<GateState>,
    ready: Condvar,
}
#[derive(Debug, Default)]
struct GateState {
    owner: Option<std::thread::ThreadId>,
    depth: usize,
}
pub struct GateGuard {
    gate: Arc<Gate>,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}
impl Gate {
    pub fn lock(self: &Arc<Self>) -> GateGuard {
        let thread = std::thread::current().id();
        let mut state = self.state.lock().expect("lifecycle gate");
        while state.owner.is_some_and(|owner| owner != thread) {
            state = self.ready.wait(state).expect("lifecycle gate");
        }
        state.owner = Some(thread);
        state.depth += 1;
        GateGuard {
            gate: self.clone(),
            _thread: std::marker::PhantomData,
        }
    }
}
impl Drop for GateGuard {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock().expect("lifecycle gate");
        state.depth -= 1;
        if state.depth == 0 {
            state.owner = None;
            self.gate.ready.notify_all();
        }
    }
}

#[derive(Debug, Default)]
pub struct Coordination {
    pub gate: Arc<Gate>,
    // Pin the identity used by OWNERS even after the last SQLite connection
    // closes. An unlinked inode must not be recycled into a live registry key.
    _database: Option<std::fs::File>,
    _ownership: Option<std::fs::File>,
    identity: Option<Identity>,
    // Closing ANY descriptor for an inode drops this process's POSIX locks
    // on that inode, including SQLite's. Reuse these descriptors for chmod
    // and retain them until every SQLite connection has closed.
    files: Mutex<Vec<std::fs::File>>,
}

impl Coordination {
    pub(crate) fn acquire(path: &Path) -> Result<Arc<Self>> {
        loop {
            let mut owners = registry().lock().expect("writer registry");
            match std::fs::symlink_metadata(path) {
                Ok(metadata) => {
                    anyhow::ensure!(metadata.is_file(), "a symlink is refused: {}", path.display());
                    anyhow::ensure!(metadata.nlink() == 1, "hard-linked databases are refused");
                    if let Some(entry) = owners.get(&identity(&metadata)) {
                        if let Some(owner) = entry.upgrade() {
                            drop(owners);
                            owner
                                ._database
                                .as_ref()
                                .expect("owned database")
                                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
                            return Ok(owner);
                        }
                        // Its last Arc is being dropped. Let Drop close the old
                        // descriptors before a new SQLite connection can open.
                        drop(owners);
                        std::thread::yield_now();
                        continue;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)
                .with_context(|| format!("open {} (a symlink is refused)", path.display()))?;
            let metadata = file.metadata()?;
            let id = identity(&metadata);
            // A path replacement between lstat and open must not make us
            // close a descriptor belonging to an already-live SQLite inode.
            if let Some(entry) = owners.get(&id) {
                if let Some(owner) = entry.upgrade() {
                    owner.files.lock().expect("database descriptors").push(file);
                    drop(owners);
                    anyhow::ensure!(
                        metadata.is_file() && metadata.nlink() == 1,
                        "hard-linked databases are refused"
                    );
                    owner
                        ._database
                        .as_ref()
                        .expect("owned database")
                        .set_permissions(std::fs::Permissions::from_mode(0o600))?;
                    return Ok(owner);
                }
                drop(file); // No live connections remain for this dying owner.
                drop(owners);
                std::thread::yield_now();
                continue;
            }
            anyhow::ensure!(
                metadata.is_file() && metadata.nlink() == 1,
                "hard-linked databases are refused"
            );
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            let owner = Arc::new(Self::first(file, path, id)?);
            owners.insert(id, Arc::downgrade(&owner));
            return Ok(owner);
        }
    }

    fn first(file: std::fs::File, path: &Path, id: Identity) -> Result<Self> {
        // Darwin SQLite may itself use flock on its database. Ownership
        // therefore has a distinct private sidecar, never the SQLite file.
        let canonical = path.canonicalize()?;
        let mut lock_path = canonical.as_os_str().to_os_string();
        lock_path.push(".writer.lock");
        let lock_file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(lock_path)?;
        anyhow::ensure!(
            lock_file.metadata()?.nlink() == 1,
            "hard-linked writer locks are refused"
        );
        // SAFETY: lock_file owns this descriptor; released when the handle closes.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
                if std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    continue;
                }
                bail!("another process owns this database writer");
            }
            return Err(err).context("acquire database writer ownership");
        }
        Ok(Self {
            gate: Arc::default(),
            _database: Some(file),
            _ownership: Some(lock_file),
            identity: Some(id),
            files: Mutex::default(),
        })
    }

    pub(crate) fn secure_sidecars(&self, path: &Path) -> Result<()> {
        let _gate = self.gate.lock();
        let mut files = self.files.lock().expect("database descriptors");
        for suffix in ["-wal", "-shm"] {
            let mut name = path.as_os_str().to_os_string();
            name.push(suffix);
            let path = Path::new(&name);
            let metadata = match std::fs::symlink_metadata(path) {
                Ok(metadata) => metadata,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            anyhow::ensure!(
                metadata.is_file() && metadata.nlink() == 1,
                "unsafe SQLite sidecar: {}",
                path.display()
            );
            let id = identity(&metadata);
            let existing = files
                .iter()
                .position(|f| f.metadata().is_ok_and(|m| identity(&m) == id));
            let index = if let Some(index) = existing {
                index
            } else {
                let file = match std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(path)
                {
                    Ok(file) => file,
                    // The last SQLite connection may unlink its sidecars
                    // between metadata and open. Check newly created ones
                    // again after establishing the next connection.
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e.into()),
                };
                // Retain before any fallible check: even an error must not
                // close a descriptor while SQLite still owns this inode.
                files.push(file);
                files.len() - 1
            };
            anyhow::ensure!(
                identity(&files[index].metadata()?) == id,
                "SQLite sidecar changed while opening"
            );
            files[index].set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }
}

impl Drop for Coordination {
    fn drop(&mut self) {
        if let Some(id) = self.identity {
            // The weak entry marks teardown in progress. Serialize actual
            // closes with acquire, including a concurrent reopen of this DB.
            let mut owners = registry().lock().unwrap_or_else(|e| e.into_inner());
            self.files.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
            self._database.take();
            self._ownership.take();
            owners.remove(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inspect_descriptor(descriptor: std::os::fd::RawFd) -> std::io::Result<libc::stat> {
        // SAFETY: fstat only inspects the descriptor; the output is read only
        // when libc reports that it initialized the stat structure.
        let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe { libc::fstat(descriptor, metadata.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(unsafe { metadata.assume_init() })
    }

    #[test]
    fn registry_identity_stays_pinned_until_coordination_is_released() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hennery.db");
        let owner = Coordination::acquire(&path).unwrap();
        let descriptor = owner._database.as_ref().unwrap().as_raw_fd();
        let identity = inspect_descriptor(descriptor).unwrap();
        // Model fixture teardown or removal while a recovery worker still
        // holds coordination after the last SQLite connection has closed.
        std::fs::remove_file(&path).unwrap();
        let metadata = inspect_descriptor(descriptor).expect("registry identity descriptor was closed");
        assert_eq!((metadata.st_dev, metadata.st_ino), (identity.st_dev, identity.st_ino));
        assert_eq!(metadata.st_nlink, 0);
        drop(owner);
    }

    #[test]
    fn repeated_opens_reuse_pinned_descriptors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let first = crate::db::open(&path).unwrap();
        first.execute_batch("CREATE TABLE t(x)").unwrap();
        let owner = first.coordination();
        for _ in 0..64 {
            let another = crate::db::open(&path).unwrap();
            another
                .query_row("SELECT count(*) FROM t", [], |r| r.get::<_, i64>(0))
                .unwrap();
        }
        assert_eq!(owner.files.lock().unwrap().len(), 2);
    }

    #[test]
    fn sqlite_close_waits_for_the_owner_gate() {
        let dir = tempfile::tempdir().unwrap();
        let connection = crate::db::open(&dir.path().join("db")).unwrap();
        connection.execute_batch("CREATE TABLE t(x)").unwrap();
        let owner = connection.coordination();
        let gate = owner.gate.lock();
        let (started, ready) = std::sync::mpsc::channel();
        let (closed, done) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            started.send(()).unwrap();
            drop(connection);
            let _ = closed.send(());
        });
        ready.recv().unwrap();
        assert!(done.recv_timeout(std::time::Duration::from_millis(100)).is_err());
        drop(gate);
        done.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn concurrent_last_close_and_reopen_are_serialized() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        crate::db::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE t(x)")
            .unwrap();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..32 {
                        let conn = crate::db::open(&path).unwrap();
                        assert_eq!(
                            conn.query_row("SELECT count(*) FROM t", [], |r| r.get::<_, i64>(0))
                                .unwrap(),
                            0
                        );
                    }
                });
            }
        });
    }
}
