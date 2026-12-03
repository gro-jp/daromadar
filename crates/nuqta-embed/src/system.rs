//! `FsModelCache` (spec 02 §20.3): the std-fs `ModelCache`. This is the only module of `nuqta-embed` that touches
//! the file system; it is excluded from the fast coverage gate and measured in the merged report (spec 00 §9.2).
//!
//! Layout: `root/<model_id with "/" → "__">/<revision>/<path>`; a write goes to `<path>.partial`, is fsynced and
//! renamed into place.

use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use nuqta_core::EmbedError;

use crate::fetch::ModelCache;

/// A model cache on the local file system (daromadar passes `<data>/models/`).
#[derive(Debug, Clone)]
pub struct FsModelCache {
    root: PathBuf,
}

fn cache_err(what: &str, e: &std::io::Error) -> EmbedError {
    EmbedError::Load(format!("model cache {what}: {:?}", e.kind()))
}

impl FsModelCache {
    /// A cache rooted at `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The file path of a cached model file; `None` for a component that could escape the root.
    #[must_use]
    pub fn file_path(&self, model_id: &str, revision: &str, path: &str) -> Option<PathBuf> {
        let safe = |s: &str| {
            !s.is_empty()
                && Path::new(s)
                    .components()
                    .all(|c| matches!(c, Component::Normal(_)))
        };
        let dir = model_id.replace('/', "__");
        if !safe(&dir)
            || !safe(revision)
            || dir.contains('/')
            || revision.contains('/')
            || !safe(path)
        {
            return None;
        }
        Some(self.root.join(dir).join(revision).join(path))
    }
}

impl ModelCache for FsModelCache {
    fn read(
        &self,
        model_id: &str,
        revision: &str,
        path: &str,
    ) -> Result<Option<Vec<u8>>, EmbedError> {
        let p = self
            .file_path(model_id, revision, path)
            .ok_or(EmbedError::ModelUnavailable("bad cache path"))?;
        match fs::read(&p) {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(cache_err("read", &e)),
        }
    }

    fn write_atomic(
        &self,
        model_id: &str,
        revision: &str,
        path: &str,
        bytes: &[u8],
    ) -> Result<(), EmbedError> {
        let p = self
            .file_path(model_id, revision, path)
            .ok_or(EmbedError::ModelUnavailable("bad cache path"))?;
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).map_err(|e| cache_err("mkdir", &e))?;
        }
        let mut partial = p.clone().into_os_string();
        partial.push(".partial");
        let partial = PathBuf::from(partial);
        let mut f = fs::File::create(&partial).map_err(|e| cache_err("create", &e))?;
        f.write_all(bytes).map_err(|e| cache_err("write", &e))?;
        f.sync_all().map_err(|e| cache_err("fsync", &e))?;
        drop(f);
        fs::rename(&partial, &p).map_err(|e| cache_err("rename", &e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_under_the_root() {
        let c = FsModelCache::new("/models");
        assert_eq!(
            c.file_path("BAAI/bge-small-en-v1.5", "abc", "model.safetensors"),
            Some(PathBuf::from(
                "/models/BAAI__bge-small-en-v1.5/abc/model.safetensors"
            ))
        );
        assert_eq!(
            c.file_path("org/m", "abc", "sub/file.json"),
            Some(PathBuf::from("/models/org__m/abc/sub/file.json"))
        );
        assert!(c.file_path("org/m", "..", "x").is_none());
        assert!(c.file_path("org/m", "abc", "../x").is_none());
        assert!(c.file_path("org/m", "abc", "/etc/x").is_none());
        assert!(c.file_path("", "abc", "x").is_none());
        assert!(c.file_path("org/m", "a/b", "x").is_none());
    }
}
