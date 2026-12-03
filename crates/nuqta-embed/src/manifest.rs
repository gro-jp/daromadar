//! Pinned model manifests and the download origins (spec 02 §20.3).
//!
//! The revisions, SHA-256 digests and sizes are recorded by build step P (probe PE-1, which also records the
//! redirect origins of the resolve URL and confirms the Model2Vec file names). Until then every manifest holds the
//! all-zero placeholder, [`ModelManifest::is_placeholder`] is true, `ensure_model` refuses to fetch, and the fast
//! test `manifests_hold_no_placeholders` fails on purpose.

/// One pinned file of a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelFile {
    /// Path inside the model repository.
    pub path: &'static str,
    /// Lowercase hex SHA-256 (64 characters).
    pub sha256: &'static str,
    /// Size in bytes.
    pub size: u64,
}

/// A model pinned to one commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelManifest {
    /// Hugging Face model id, e.g. `BAAI/bge-small-en-v1.5`.
    pub model_id: &'static str,
    /// Pinned commit hash (40 hex).
    pub revision: &'static str,
    /// The files the runner needs.
    pub files: &'static [ModelFile],
    /// Output dimension.
    pub dims: u32,
    /// The model's licence.
    pub licence: &'static str,
}

const ZERO_REVISION: &str = "0000000000000000000000000000000000000000";
const ZERO_SHA256: &str = "0000000000000000000000000000000000000000000000000000000000000000";

const fn placeholder(path: &'static str) -> ModelFile {
    ModelFile {
        path,
        sha256: ZERO_SHA256,
        size: 0,
    }
}

/// `BAAI/bge-small-en-v1.5`, 384 dimensions, CLS pooling, MIT (`CandleBert`, spec 02 §20.2). Placeholder until PE-1.
pub const BGE_SMALL_EN_V1_5: ModelManifest = ModelManifest {
    model_id: "BAAI/bge-small-en-v1.5",
    revision: ZERO_REVISION,
    files: &[
        placeholder("config.json"),
        placeholder("tokenizer.json"),
        placeholder("model.safetensors"),
    ],
    dims: 384,
    licence: "MIT",
};

/// `minishlab/potion-retrieval-32M`, 512 dimensions, MIT (`StaticEmbedder`). Placeholder until PE-1, which also
/// confirms the file names.
pub const POTION_RETRIEVAL_32M: ModelManifest = ModelManifest {
    model_id: "minishlab/potion-retrieval-32M",
    revision: ZERO_REVISION,
    files: &[
        placeholder("config.json"),
        placeholder("tokenizer.json"),
        placeholder("model.safetensors"),
    ],
    dims: 512,
    licence: "MIT",
};

/// `minishlab/blink-8M`, 256 dimensions, MIT (`StaticEmbedder`). Placeholder until PE-1, which also confirms the
/// file names.
pub const BLINK_8M: ModelManifest = ModelManifest {
    model_id: "minishlab/blink-8M",
    revision: ZERO_REVISION,
    files: &[
        placeholder("config.json"),
        placeholder("tokenizer.json"),
        placeholder("model.safetensors"),
    ],
    dims: 256,
    licence: "MIT",
};

/// Every built-in manifest.
pub const MANIFESTS: &[&ModelManifest] = &[&BGE_SMALL_EN_V1_5, &POTION_RETRIEVAL_32M, &BLINK_8M];

/// Origins a `Fetcher` must allow: the resolve host plus the hosts it redirects file downloads to (the redirect
/// origins are recorded by PE-1). Integrity rests on the SHA-256 pin, not on this set.
pub const MODEL_ORIGINS: &[&str] = &["https://huggingface.co"];

fn all_zero(s: &str) -> bool {
    s.bytes().all(|b| b == b'0')
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl ModelManifest {
    /// Whether the revision or any file still holds the all-zero placeholder (or a malformed pin).
    #[must_use]
    pub fn is_placeholder(&self) -> bool {
        all_zero(self.revision)
            || !is_hex(self.revision, 40)
            || self
                .files
                .iter()
                .any(|f| all_zero(f.sha256) || !is_hex(f.sha256, 64) || f.size == 0)
    }

    /// `https://huggingface.co/{model_id}/resolve/{revision}/{path}`.
    #[must_use]
    pub fn url(&self, file: &ModelFile) -> String {
        format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            self.model_id, self.revision, file.path
        )
    }

    /// `"{model_id}@{revision}"`, the embedder tag of collections built with this model.
    #[must_use]
    pub fn tag(&self) -> String {
        format!("{}@{}", self.model_id, self.revision)
    }

    /// The file with this path.
    #[must_use]
    pub fn file(&self, path: &str) -> Option<&ModelFile> {
        self.files.iter().find(|f| f.path == path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_origins_are_https_and_include_the_resolve_host() {
        assert!(MODEL_ORIGINS.contains(&"https://huggingface.co"));
        assert!(
            MODEL_ORIGINS
                .iter()
                .all(|o| o.starts_with("https://") && !o.ends_with('/'))
        );
    }

    #[test]
    fn urls_tags_and_dims() {
        let m = &BGE_SMALL_EN_V1_5;
        let f = m.file("model.safetensors").unwrap();
        assert_eq!(
            m.url(f),
            format!(
                "https://huggingface.co/BAAI/bge-small-en-v1.5/resolve/{ZERO_REVISION}/model.safetensors"
            )
        );
        assert_eq!(m.tag(), format!("BAAI/bge-small-en-v1.5@{ZERO_REVISION}"));
        assert!(m.file("nope").is_none());
        assert_eq!(
            MANIFESTS.iter().map(|m| m.dims).collect::<Vec<_>>(),
            vec![384, 512, 256]
        );
        assert!(MANIFESTS.iter().all(|m| m.licence == "MIT"));
    }

    #[test]
    fn placeholder_detection() {
        let good = ModelManifest {
            model_id: "x/y",
            revision: "0123456789abcdef0123456789abcdef01234567",
            files: &[ModelFile {
                path: "a",
                sha256: "ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01",
                size: 3,
            }],
            dims: 4,
            licence: "MIT",
        };
        assert!(!good.is_placeholder());
        assert!(
            ModelManifest {
                revision: ZERO_REVISION,
                ..good
            }
            .is_placeholder()
        );
        assert!(
            ModelManifest {
                revision: "0123",
                ..good
            }
            .is_placeholder()
        );
        const ZERO: &[ModelFile] = &[placeholder("a")];
        const UPPER: &[ModelFile] = &[ModelFile {
            path: "a",
            sha256: "AB01AB01AB01AB01AB01AB01AB01AB01AB01AB01AB01AB01AB01AB01AB01AB01",
            size: 3,
        }];
        const EMPTY: &[ModelFile] = &[ModelFile {
            path: "a",
            sha256: "ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01",
            size: 0,
        }];
        assert!(
            ModelManifest {
                files: ZERO,
                ..good
            }
            .is_placeholder()
        );
        assert!(
            ModelManifest {
                files: UPPER,
                ..good
            }
            .is_placeholder(),
            "digests are lowercase hex"
        );
        assert!(
            ModelManifest {
                files: EMPTY,
                ..good
            }
            .is_placeholder()
        );
    }

    /// Spec 02 §20.3: a fast test fails while any manifest still holds a placeholder. It stays red until build
    /// step P records PE-1 (revisions, digests, sizes) into the manifests above.
    #[test]
    fn manifests_hold_no_placeholders() {
        let pending: Vec<&str> = MANIFESTS
            .iter()
            .filter(|m| m.is_placeholder())
            .map(|m| m.model_id)
            .collect();
        assert!(
            pending.is_empty(),
            "manifests still hold placeholders (probe PE-1 pending): {pending:?}"
        );
    }
}
