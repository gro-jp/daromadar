//! Model download and cache (spec 02 §20.3): the injected [`Fetcher`] (the composition root's HTTP client) and
//! [`ModelCache`] (file system in `system::FsModelCache`), and [`ensure_model`], which pins every file by SHA-256 and
//! size.

use std::collections::BTreeMap;

use nuqta_core::EmbedError;
use sha2::{Digest, Sha256};

use crate::manifest::ModelManifest;

/// Downloads a URL. Implemented by the composition root with its HTTP client.
#[async_trait::async_trait]
pub trait Fetcher: Send + Sync {
    /// GET `url`, following redirects only within `MODEL_ORIGINS`; `Err` if the body exceeds `max_bytes`.
    async fn get(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>, EmbedError>;
}

/// Where verified model files are kept.
pub trait ModelCache: Send + Sync {
    /// The cached bytes of `path`, if any.
    ///
    /// # Errors
    ///
    /// The cache's own failures.
    fn read(
        &self,
        model_id: &str,
        revision: &str,
        path: &str,
    ) -> Result<Option<Vec<u8>>, EmbedError>;
    /// Stores `bytes` so a reader sees either the old state or all of them.
    ///
    /// # Errors
    ///
    /// The cache's own failures.
    fn write_atomic(
        &self,
        model_id: &str,
        revision: &str,
        path: &str,
        bytes: &[u8],
    ) -> Result<(), EmbedError>;
}

/// The verified files of one model, by path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFiles {
    /// The model id.
    pub model_id: String,
    /// The pinned revision.
    pub revision: String,
    files: BTreeMap<String, Vec<u8>>,
}

impl ModelFiles {
    /// The bytes of `path`.
    #[must_use]
    pub fn get(&self, path: &str) -> Option<&[u8]> {
        self.files.get(path).map(Vec::as_slice)
    }

    /// The bytes of `path`, or `ModelUnavailable`.
    ///
    /// # Errors
    ///
    /// `ModelUnavailable("file missing")`.
    pub fn require(&self, path: &str) -> Result<&[u8], EmbedError> {
        self.get(path)
            .ok_or(EmbedError::ModelUnavailable("file missing"))
    }

    /// Files assembled in memory (fixtures, tests).
    #[must_use]
    pub fn from_parts(
        model_id: &str,
        revision: &str,
        files: impl IntoIterator<Item = (String, Vec<u8>)>,
    ) -> Self {
        Self {
            model_id: model_id.to_owned(),
            revision: revision.to_owned(),
            files: files.into_iter().collect(),
        }
    }
}

/// Lowercase hex SHA-256.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let d = Sha256::digest(bytes);
    let mut s = String::with_capacity(64);
    for b in d {
        s.push(char::from(HEX[usize::from(b >> 4)]));
        s.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    s
}

fn matches_pin(bytes: &[u8], sha256: &str, size: u64) -> bool {
    u64::try_from(bytes.len()).ok() == Some(size) && sha256_hex(bytes) == sha256
}

/// Makes every file of `m` available, verified.
///
/// Per file: a cached copy whose size and SHA-256 match is used; a mismatching one counts as absent. An absent file
/// with no `fetcher` → `ModelUnavailable("not cached")`; otherwise it is fetched from
/// `https://huggingface.co/{model_id}/resolve/{revision}/{path}` with `max_bytes = size`, checked (size and SHA-256:
/// `DigestMismatch`, nothing written) and written with `write_atomic`. A manifest that still holds a placeholder pin is
/// never fetched (`ModelUnavailable("manifest not pinned")`).
///
/// # Errors
///
/// As above, plus the fetcher's and the cache's errors.
pub async fn ensure_model(
    m: &ModelManifest,
    cache: &dyn ModelCache,
    fetcher: Option<&dyn Fetcher>,
) -> Result<ModelFiles, EmbedError> {
    let mut files = BTreeMap::new();
    for f in m.files {
        if let Some(bytes) = cache.read(m.model_id, m.revision, f.path)?
            && matches_pin(&bytes, f.sha256, f.size)
        {
            files.insert(f.path.to_owned(), bytes);
            continue;
        }
        let Some(fetcher) = fetcher else {
            return Err(EmbedError::ModelUnavailable("not cached"));
        };
        if m.is_placeholder() {
            return Err(EmbedError::ModelUnavailable("manifest not pinned"));
        }
        let bytes = fetcher.get(&m.url(f), f.size).await?;
        if !matches_pin(&bytes, f.sha256, f.size) {
            return Err(EmbedError::DigestMismatch {
                file: f.path.to_owned(),
            });
        }
        cache.write_atomic(m.model_id, m.revision, f.path, &bytes)?;
        files.insert(f.path.to_owned(), bytes);
    }
    Ok(ModelFiles {
        model_id: m.model_id.to_owned(),
        revision: m.revision.to_owned(),
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{BGE_SMALL_EN_V1_5, ModelFile};
    use crate::testkit::{MapFetcher, MemModelCache};

    const REV: &str = "0123456789abcdef0123456789abcdef01234567";

    fn manifest(files: &'static [ModelFile]) -> ModelManifest {
        ModelManifest {
            model_id: "org/model",
            revision: REV,
            files,
            dims: 4,
            licence: "MIT",
        }
    }

    fn leak(path: &'static str, bytes: &[u8]) -> ModelFile {
        let sha: &'static str = Box::leak(sha256_hex(bytes).into_boxed_str());
        ModelFile {
            path,
            sha256: sha,
            size: u64::try_from(bytes.len()).unwrap(),
        }
    }

    fn files(list: Vec<ModelFile>) -> &'static [ModelFile] {
        Box::leak(list.into_boxed_slice())
    }

    #[test]
    fn hex_digest() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[tokio::test]
    async fn cached_hit_uses_no_fetcher() {
        let m = manifest(files(vec![
            leak("a.json", b"{}"),
            leak("w.bin", b"weights"),
        ]));
        let cache = MemModelCache::new();
        cache
            .write_atomic("org/model", REV, "a.json", b"{}")
            .unwrap();
        cache
            .write_atomic("org/model", REV, "w.bin", b"weights")
            .unwrap();
        let got = ensure_model(&m, &cache, None).await.unwrap();
        assert_eq!(got.get("w.bin"), Some(&b"weights"[..]));
        assert_eq!(got.require("a.json").unwrap(), b"{}");
        assert!(matches!(
            got.require("x"),
            Err(EmbedError::ModelUnavailable("file missing"))
        ));
        assert_eq!(
            (got.model_id.as_str(), got.revision.as_str()),
            ("org/model", REV)
        );
    }

    #[tokio::test]
    async fn missing_without_fetcher_is_unavailable() {
        let m = manifest(files(vec![leak("a.json", b"{}")]));
        let r = ensure_model(&m, &MemModelCache::new(), None).await;
        assert!(matches!(r, Err(EmbedError::ModelUnavailable("not cached"))));
    }

    #[tokio::test]
    async fn fetches_verifies_and_caches() {
        let m = manifest(files(vec![leak("a.json", b"{}")]));
        let cache = MemModelCache::new();
        let fetcher = MapFetcher::new([(m.url(&m.files[0]), b"{}".to_vec())]);
        let got = ensure_model(&m, &cache, Some(&fetcher)).await.unwrap();
        assert_eq!(got.get("a.json"), Some(&b"{}"[..]));
        assert_eq!(fetcher.calls(), vec![(m.url(&m.files[0]), 2)]);
        assert_eq!(cache.writes(), 1);
        // A second run hits the cache.
        ensure_model(&m, &cache, Some(&fetcher)).await.unwrap();
        assert_eq!(fetcher.calls().len(), 1);
    }

    #[tokio::test]
    async fn cached_but_corrupt_is_refetched() {
        let m = manifest(files(vec![leak("a.json", b"{}")]));
        let cache = MemModelCache::new();
        cache
            .write_atomic("org/model", REV, "a.json", b"[]")
            .unwrap();
        let fetcher = MapFetcher::new([(m.url(&m.files[0]), b"{}".to_vec())]);
        let got = ensure_model(&m, &cache, Some(&fetcher)).await.unwrap();
        assert_eq!(got.get("a.json"), Some(&b"{}"[..]));
        assert_eq!(
            cache.read("org/model", REV, "a.json").unwrap(),
            Some(b"{}".to_vec())
        );
        // Without a fetcher a corrupt cached copy counts as absent.
        cache
            .write_atomic("org/model", REV, "a.json", b"[]")
            .unwrap();
        assert!(matches!(
            ensure_model(&m, &cache, None).await,
            Err(EmbedError::ModelUnavailable("not cached"))
        ));
    }

    #[tokio::test]
    async fn digest_mismatch_writes_nothing() {
        let m = manifest(files(vec![leak("a.json", b"{}")]));
        let cache = MemModelCache::new();
        let fetcher = MapFetcher::new([(m.url(&m.files[0]), b"[]".to_vec())]);
        match ensure_model(&m, &cache, Some(&fetcher)).await {
            Err(EmbedError::DigestMismatch { file }) => assert_eq!(file, "a.json"),
            other => panic!("expected DigestMismatch, got {other:?}"),
        }
        assert_eq!(cache.writes(), 0);
        assert_eq!(cache.read("org/model", REV, "a.json").unwrap(), None);
    }

    #[tokio::test]
    async fn oversize_body_is_rejected() {
        let m = manifest(files(vec![leak("a.json", b"{}")]));
        let cache = MemModelCache::new();
        // The fake fetcher enforces max_bytes like a real one.
        let fetcher = MapFetcher::new([(m.url(&m.files[0]), b"{}  ".to_vec())]);
        assert!(matches!(
            ensure_model(&m, &cache, Some(&fetcher)).await,
            Err(EmbedError::Fetch(_))
        ));
        // A fetcher that ignores max_bytes still trips the size pin.
        let lax = MapFetcher::new([(m.url(&m.files[0]), b"{}  ".to_vec())]).without_limit();
        assert!(matches!(
            ensure_model(&m, &cache, Some(&lax)).await,
            Err(EmbedError::DigestMismatch { .. })
        ));
        assert_eq!(cache.writes(), 0);
        // A URL the fetcher does not know.
        let empty = MapFetcher::new([]);
        assert!(matches!(
            ensure_model(&m, &cache, Some(&empty)).await,
            Err(EmbedError::Fetch(_))
        ));
    }

    /// Exit test of spec 11 §3.5 ("fast tier never reads a real model file"), checked on the sources. A model
    /// file reaches a runner only as [`ModelFiles`] from a [`ModelCache`]; the only cache that reads the file system
    /// is `system::FsModelCache`. So no source file other than `system.rs` may use `std::fs`, the environment or
    /// `include_bytes!`, or build an `FsModelCache`, and `system.rs`'s own tests only compute paths. The fast tier
    /// is `--lib`, so the integration target (which reads the real files) is not part of it.
    #[tokio::test]
    async fn fast_tier_never_reads_a_real_model_file() {
        // The needles are assembled at run time so that this file's own text does not match them.
        let needles: Vec<String> = [
            ["std::", "fs"],
            ["fs::", "File"],
            ["fs::", "read"],
            ["std::", "env"],
            ["include_", "bytes!"],
            ["FsModel", "Cache::new"],
            ["FsModel", "Cache {"],
        ]
        .iter()
        .map(|p| p.concat())
        .collect();
        let sources = [
            ("lib.rs", include_str!("lib.rs")),
            ("hash.rs", include_str!("hash.rs")),
            ("manifest.rs", include_str!("manifest.rs")),
            ("fetch.rs", include_str!("fetch.rs")),
            ("safetensors.rs", include_str!("safetensors.rs")),
            ("pool.rs", include_str!("pool.rs")),
            ("testkit.rs", include_str!("testkit.rs")),
            ("candle_bert.rs", include_str!("candle_bert.rs")),
            ("static_embedder.rs", include_str!("static_embedder.rs")),
        ];
        for (file, text) in sources {
            for (n, line) in text.lines().enumerate() {
                let code = line.trim_start();
                if code.starts_with("//") {
                    continue;
                }
                for needle in &needles {
                    assert!(
                        !code.contains(needle.as_str()),
                        "{file}:{}: `{needle}` outside system.rs",
                        n + 1
                    );
                }
            }
        }
        let system = include_str!("system.rs");
        let tests = system.split_once("mod tests").map_or("", |(_, t)| t);
        assert!(!tests.is_empty(), "system.rs has a tests module");
        for call in [".read(", ".write_atomic("] {
            assert!(
                !tests.contains(call),
                "system.rs tests must not call FsModelCache{call}…)"
            );
        }
        // And with nothing cached, every built-in model is unavailable without a fetcher.
        for m in crate::manifest::MANIFESTS {
            let r = ensure_model(m, &MemModelCache::new(), None).await;
            assert!(matches!(r, Err(EmbedError::ModelUnavailable("not cached"))));
        }
    }

    #[tokio::test]
    async fn placeholder_manifests_are_never_fetched() {
        const UNPINNED: &[ModelFile] = &[crate::manifest::placeholder("model.safetensors")];
        let m = ModelManifest {
            revision: "0000000000000000000000000000000000000000",
            files: UNPINNED,
            ..BGE_SMALL_EN_V1_5
        };
        let cache = MemModelCache::new();
        let fetcher = MapFetcher::new([]);
        let r = ensure_model(&m, &cache, Some(&fetcher)).await;
        assert!(matches!(
            r,
            Err(EmbedError::ModelUnavailable("manifest not pinned"))
        ));
        assert!(fetcher.calls().is_empty());
    }
}
