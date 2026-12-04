//! `MemTurnDir` and `MemProfileLocks`: in-memory doubles of the two filesystem ports (spec 05 §3.2).
//!
//! `MemTurnDir` records every call, so a test can prove that no code path reads under `<data>/providers/`
//! ([`MemTurnDir::assert_no_read_under`], the "Filesystem seam" test of spec 05 and SEC-VND-02's recording fake).
//! `MemProfileLocks` keeps a shared/exclusive table; [`MemProfileLocks::hold`] takes a lock "from another process".

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::cli::turn_dir::{CHILD_PID, MAX_CHILD_PID_BYTES};
use crate::ports::{EntryType, LockMode, ProfileLockGuard, ProfileLocks, TurnDir};

/// One recorded [`TurnDir`] call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnDirCall {
    /// `create`.
    Create(PathBuf),
    /// `ensure_dir`.
    EnsureDir(PathBuf),
    /// `write_private`.
    WritePrivate(PathBuf),
    /// `remove_all`.
    RemoveAll(PathBuf),
    /// `child_pid_files`.
    ChildPidFiles(PathBuf),
    /// `codex_home_entries`.
    CodexHomeEntries(PathBuf),
}

impl TurnDirCall {
    fn path(&self) -> &Path {
        match self {
            TurnDirCall::Create(p)
            | TurnDirCall::EnsureDir(p)
            | TurnDirCall::WritePrivate(p)
            | TurnDirCall::RemoveAll(p)
            | TurnDirCall::ChildPidFiles(p)
            | TurnDirCall::CodexHomeEntries(p) => p,
        }
    }
}

#[derive(Clone, Debug)]
enum Node {
    Dir { mode: u32 },
    File { mode: u32, bytes: Vec<u8> },
}

type Hook = Arc<dyn Fn(&TurnDirCall) + Send + Sync>;

#[derive(Default)]
struct Fs {
    nodes: BTreeMap<PathBuf, Node>,
    calls: Vec<TurnDirCall>,
    fail_write: Option<(String, std::io::ErrorKind)>,
    hook: Option<Hook>,
}

impl Fs {
    fn mkdirs(&mut self, path: &Path) {
        for a in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
            if a.as_os_str().is_empty() {
                continue;
            }
            self.nodes
                .entry(a.to_path_buf())
                .or_insert(Node::Dir { mode: 0o700 });
        }
    }
}

/// See the module docs.
#[derive(Clone, Default)]
pub struct MemTurnDir {
    st: Arc<Mutex<Fs>>,
}

impl std::fmt::Debug for MemTurnDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemTurnDir").finish_non_exhaustive()
    }
}

impl MemTurnDir {
    /// An empty tree.
    pub fn new() -> MemTurnDir {
        MemTurnDir::default()
    }

    fn st(&self) -> std::sync::MutexGuard<'_, Fs> {
        self.st.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn record(&self, call: TurnDirCall) {
        let hook = {
            let mut st = self.st();
            st.calls.push(call.clone());
            st.hook.clone()
        };
        if let Some(hook) = hook {
            hook(&call);
        }
    }

    /// Runs `hook` on every call, after it was recorded and before it acts.
    pub fn on_call(&self, hook: impl Fn(&TurnDirCall) + Send + Sync + 'static) {
        self.st().hook = Some(Arc::new(hook));
    }

    /// The next `write_private` of a file named `name` fails with `kind`.
    pub fn fail_write(&self, name: &str, kind: std::io::ErrorKind) {
        self.st().fail_write = Some((name.to_owned(), kind));
    }

    /// Puts a file (0600) without recording a call; parents are created.
    pub fn put_file(&self, path: &Path, bytes: &[u8]) {
        let mut st = self.st();
        if let Some(parent) = path.parent() {
            st.mkdirs(parent);
        }
        st.nodes.insert(
            path.to_path_buf(),
            Node::File {
                mode: 0o600,
                bytes: bytes.to_vec(),
            },
        );
    }

    /// Every call so far.
    pub fn calls(&self) -> Vec<TurnDirCall> {
        self.st().calls.clone()
    }

    /// The mode of `path`, if it exists.
    pub fn mode(&self, path: &Path) -> Option<u32> {
        self.st().nodes.get(path).map(|n| match n {
            Node::Dir { mode } | Node::File { mode, .. } => *mode,
        })
    }

    /// The contents of the file `path`.
    pub fn read(&self, path: &Path) -> Option<Vec<u8>> {
        match self.st().nodes.get(path) {
            Some(Node::File { bytes, .. }) => Some(bytes.clone()),
            _ => None,
        }
    }

    /// Whether `path` exists.
    pub fn exists(&self, path: &Path) -> bool {
        self.st().nodes.contains_key(path)
    }

    /// Every file below `root`.
    pub fn files_under(&self, root: &Path) -> Vec<PathBuf> {
        self.st()
            .nodes
            .iter()
            .filter(|(p, n)| p.starts_with(root) && matches!(n, Node::File { .. }))
            .map(|(p, _)| p.clone())
            .collect()
    }

    /// Panics unless every call that touched `providers_root` (`<data>/providers`) was an `ensure_dir`, or a
    /// `codex_home_entries` of the codex home (spec 05 Tests, "Filesystem seam").
    pub fn assert_no_read_under(&self, providers_root: &Path) {
        let codex_home = providers_root.join("codex").join("home");
        for call in self.calls() {
            if !call.path().starts_with(providers_root) {
                continue;
            }
            let allowed = matches!(call, TurnDirCall::EnsureDir(_))
                || call == TurnDirCall::CodexHomeEntries(codex_home.clone());
            assert!(allowed, "TurnDir call under {providers_root:?}: {call:?}");
        }
    }
}

fn err(kind: std::io::ErrorKind) -> std::io::Error {
    std::io::Error::from(kind)
}

#[async_trait::async_trait]
impl TurnDir for MemTurnDir {
    async fn create(&self, path: &Path) -> std::io::Result<()> {
        self.record(TurnDirCall::Create(path.to_path_buf()));
        let mut st = self.st();
        if st.nodes.contains_key(path) {
            return Err(err(std::io::ErrorKind::AlreadyExists));
        }
        st.mkdirs(path);
        Ok(())
    }

    async fn ensure_dir(&self, path: &Path) -> std::io::Result<()> {
        self.record(TurnDirCall::EnsureDir(path.to_path_buf()));
        let mut st = self.st();
        match st.nodes.get_mut(path) {
            Some(Node::Dir { mode }) => *mode = 0o700,
            Some(Node::File { .. }) => return Err(err(std::io::ErrorKind::NotADirectory)),
            None => st.mkdirs(path),
        }
        Ok(())
    }

    async fn write_private(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        self.record(TurnDirCall::WritePrivate(path.to_path_buf()));
        let mut st = self.st();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        if let Some((fail, kind)) = st.fail_write.clone()
            && name.as_deref() == Some(fail.as_str())
        {
            st.fail_write = None;
            return Err(err(kind));
        }
        let parent_ok = path
            .parent()
            .is_some_and(|p| matches!(st.nodes.get(p), Some(Node::Dir { .. })));
        if !parent_ok {
            return Err(err(std::io::ErrorKind::NotFound));
        }
        if st.nodes.contains_key(path) {
            return Err(err(std::io::ErrorKind::AlreadyExists));
        }
        st.nodes.insert(
            path.to_path_buf(),
            Node::File {
                mode: 0o600,
                bytes: bytes.to_vec(),
            },
        );
        Ok(())
    }

    async fn remove_all(&self, path: &Path) -> std::io::Result<()> {
        self.record(TurnDirCall::RemoveAll(path.to_path_buf()));
        self.st().nodes.retain(|p, _| !p.starts_with(path));
        Ok(())
    }

    async fn child_pid_files(&self, run_root: &Path) -> std::io::Result<Vec<(PathBuf, Vec<u8>)>> {
        self.record(TurnDirCall::ChildPidFiles(run_root.to_path_buf()));
        let st = self.st();
        let found = st
            .nodes
            .iter()
            .filter_map(|(p, n)| match n {
                Node::File { bytes, .. } => Some((p, bytes)),
                Node::Dir { .. } => None,
            })
            .filter(|(p, _)| {
                let depth = p.strip_prefix(run_root).map(|r| r.components().count());
                p.file_name() == Some(std::ffi::OsStr::new(CHILD_PID)) && matches!(depth, Ok(2 | 3))
            })
            .map(|(p, b)| {
                (
                    p.clone(),
                    b[..b.len().min(MAX_CHILD_PID_BYTES + 1)].to_vec(),
                )
            })
            .collect();
        Ok(found)
    }

    async fn codex_home_entries(
        &self,
        codex_home: &Path,
    ) -> std::io::Result<Vec<(OsString, EntryType)>> {
        self.record(TurnDirCall::CodexHomeEntries(codex_home.to_path_buf()));
        let st = self.st();
        Ok(st
            .nodes
            .iter()
            .filter(|(p, _)| p.parent() == Some(codex_home))
            .filter_map(|(p, n)| {
                let ty = match n {
                    Node::Dir { .. } => EntryType::Dir,
                    Node::File { .. } => EntryType::File,
                };
                p.file_name().map(|name| (name.to_os_string(), ty))
            })
            .collect())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Held {
    shared: u32,
    exclusive: bool,
}

type Table = Arc<Mutex<BTreeMap<PathBuf, Held>>>;

/// See the module docs.
#[derive(Clone, Debug, Default)]
pub struct MemProfileLocks {
    table: Table,
}

/// A held [`MemProfileLocks`] lock; dropping it releases the lock.
#[derive(Debug)]
pub struct MemLockGuard {
    table: Table,
    path: PathBuf,
    mode: LockMode,
}

impl ProfileLockGuard for MemLockGuard {}

impl Drop for MemLockGuard {
    fn drop(&mut self) {
        let mut t = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(h) = t.get_mut(&self.path) {
            match self.mode {
                LockMode::Shared => h.shared = h.shared.saturating_sub(1),
                LockMode::Exclusive => h.exclusive = false,
            }
        }
    }
}

impl MemProfileLocks {
    /// An empty table.
    pub fn new() -> MemProfileLocks {
        MemProfileLocks::default()
    }

    /// Takes the lock as another process would; `None` when it is held in a conflicting mode.
    pub fn hold(&self, path: &Path, mode: LockMode) -> Option<MemLockGuard> {
        let mut t = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let h = t.entry(path.to_path_buf()).or_default();
        let free = match mode {
            LockMode::Shared => !h.exclusive,
            LockMode::Exclusive => !h.exclusive && h.shared == 0,
        };
        if !free {
            return None;
        }
        match mode {
            LockMode::Shared => h.shared += 1,
            LockMode::Exclusive => h.exclusive = true,
        }
        Some(MemLockGuard {
            table: Arc::clone(&self.table),
            path: path.to_path_buf(),
            mode,
        })
    }

    /// `(shared holders, exclusively held)` of `path`.
    pub fn holders(&self, path: &Path) -> (u32, bool) {
        let t = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        t.get(path).map_or((0, false), |h| (h.shared, h.exclusive))
    }
}

#[async_trait::async_trait]
impl ProfileLocks for MemProfileLocks {
    async fn try_lock(
        &self,
        path: &Path,
        mode: LockMode,
    ) -> std::io::Result<Option<Box<dyn ProfileLockGuard>>> {
        Ok(self
            .hold(path, mode)
            .map(|g| Box::new(g) as Box<dyn ProfileLockGuard>))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mem_turn_dir_mirrors_the_port_rules() {
        let fs = MemTurnDir::new();
        let dir = Path::new("/d/run/r/1-1-t");
        fs.create(dir).await.unwrap();
        assert_eq!(fs.mode(Path::new("/d/run")), Some(0o700));
        assert_eq!(
            fs.create(dir).await.unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        let f = dir.join("mcp.json");
        fs.write_private(&f, b"x").await.unwrap();
        assert_eq!(fs.mode(&f), Some(0o600));
        assert_eq!(fs.read(&f).as_deref(), Some(&b"x"[..]));
        assert_eq!(
            fs.write_private(&f, b"y").await.unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            fs.write_private(Path::new("/nope/x"), b"y")
                .await
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(
            fs.ensure_dir(&f).await.unwrap_err().kind(),
            std::io::ErrorKind::NotADirectory
        );
        fs.fail_write("settings.json", std::io::ErrorKind::StorageFull);
        let s = dir.join("settings.json");
        assert!(fs.write_private(&s, b"{}").await.is_err());
        fs.write_private(&s, b"{}").await.unwrap();
        fs.put_file(&dir.join("child.pid"), b"pid = 1");
        fs.put_file(Path::new("/d/run/r/1-1-t/tmp/x/child.pid"), b"deep");
        fs.put_file(Path::new("/d/run/selftest-1/child.pid"), b"shallow");
        let found: Vec<PathBuf> = fs
            .child_pid_files(Path::new("/d/run"))
            .await
            .unwrap()
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        assert_eq!(
            found,
            [
                dir.join("child.pid"),
                PathBuf::from("/d/run/selftest-1/child.pid")
            ]
        );
        fs.remove_all(dir).await.unwrap();
        fs.remove_all(Path::new("/missing")).await.unwrap();
        assert!(!fs.exists(&f));
        let home = Path::new("/d/providers/codex/home");
        fs.ensure_dir(home).await.unwrap();
        fs.put_file(&home.join("auth.json"), b"never read");
        fs.ensure_dir(&home.join("sessions")).await.unwrap();
        let entries = fs.codex_home_entries(home).await.unwrap();
        assert_eq!(
            entries,
            [
                (OsString::from("auth.json"), EntryType::File),
                (OsString::from("sessions"), EntryType::Dir)
            ]
        );
        fs.assert_no_read_under(Path::new("/d/providers"));
        fs.child_pid_files(Path::new("/d/providers")).await.unwrap();
        let caught =
            std::panic::catch_unwind(|| fs.assert_no_read_under(Path::new("/d/providers")));
        assert!(caught.is_err());
    }

    #[test]
    fn mem_locks_share_and_exclude() {
        let locks = MemProfileLocks::new();
        let p = Path::new("/d/run/provider-claude.lock");
        let a = locks.hold(p, LockMode::Shared).unwrap();
        let b = locks.hold(p, LockMode::Shared).unwrap();
        assert_eq!(locks.holders(p), (2, false));
        assert!(locks.hold(p, LockMode::Exclusive).is_none());
        drop((a, b));
        let x = locks.hold(p, LockMode::Exclusive).unwrap();
        assert!(locks.hold(p, LockMode::Shared).is_none());
        assert!(locks.hold(p, LockMode::Exclusive).is_none());
        drop(x);
        assert_eq!(locks.holders(p), (0, false));
        assert_eq!(locks.holders(Path::new("/other")), (0, false));
    }
}
