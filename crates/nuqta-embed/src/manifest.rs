//! Pinned model manifests and the download origins (spec 02 §20.3).
//!
//! The revisions, SHA-256 digests and sizes were recorded by build step P, probe PE-1 (2026-12-03): each file was
//! downloaded from `https://huggingface.co/{model_id}/resolve/{revision}/{path}` at the pinned commit, its size and
//! SHA-256 computed locally (for the large files they equal the Hub's LFS `sha256`), and the redirect chain recorded
//! for [`MODEL_ORIGINS`]. A fast test fails if a manifest ever holds the all-zero placeholder again.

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

#[cfg(test)]
const ZERO_REVISION: &str = "0000000000000000000000000000000000000000";
#[cfg(test)]
const ZERO_SHA256: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// An all-zero (unpinned) file entry, for tests of the placeholder rule.
#[cfg(test)]
pub(crate) const fn placeholder(path: &'static str) -> ModelFile {
    ModelFile {
        path,
        sha256: ZERO_SHA256,
        size: 0,
    }
}

const fn file(path: &'static str, sha256: &'static str, size: u64) -> ModelFile {
    ModelFile { path, sha256, size }
}

/// `BAAI/bge-small-en-v1.5`, 384 dimensions, CLS pooling, MIT (`CandleBert`, spec 02 §20.2). Pinned by PE-1.
pub const BGE_SMALL_EN_V1_5: ModelManifest = ModelManifest {
    model_id: "BAAI/bge-small-en-v1.5",
    revision: "5c38ec7c405ec4b44b94cc5a9bb96e735b38267a",
    files: &[
        file(
            "config.json",
            "094f8e891b932f2000c92cfc663bac4c62069f5d8af5b5278c4306aef3084750",
            743,
        ),
        file(
            "tokenizer.json",
            "d241a60d5e8f04cc1b2b3e9ef7a4921b27bf526d9f6050ab90f9267a1f9e5c66",
            711_396,
        ),
        file(
            "model.safetensors",
            "3c9f31665447c8911517620762200d2245a2518d6e7208acc78cd9db317e21ad",
            133_466_304,
        ),
    ],
    dims: 384,
    licence: "MIT",
};

/// `minishlab/potion-retrieval-32M`, 512 dimensions, MIT (`StaticEmbedder`). Pinned by PE-1, which also confirmed
/// the file names: the `embeddings` tensor (F32, 63,091 × 512) of `model.safetensors`, a WordPiece `tokenizer.json`
/// whose unknown token `[UNK]` has id 1, and `"normalize": true` in `config.json`.
pub const POTION_RETRIEVAL_32M: ModelManifest = ModelManifest {
    model_id: "minishlab/potion-retrieval-32M",
    revision: "6fc8051fab2a1e0ee76689cf08c853792ac285e7",
    files: &[
        file(
            "config.json",
            "63c00d90824c832c04ec1d02b6a983fb90489bf049f29fbff15ba481b8a432ee",
            202,
        ),
        file(
            "tokenizer.json",
            "7d75cbc54318138807c401b0f0c9721117c628b39de8e8e0edb6cb17e0ee7d18",
            1_493_150,
        ),
        file(
            "model.safetensors",
            "07609e5bd33aad37900b3fd62f4ec96f6daec88ca4d46b9d8b928bfababf6ea0",
            129_210_456,
        ),
    ],
    dims: 512,
    licence: "MIT",
};

/// `minishlab/blink-8M`, 256 dimensions, MIT (`StaticEmbedder`). Pinned by PE-1, which also confirmed the file
/// names: the `embeddings` tensor (F32, 30,000 × 256) of `model.safetensors`, a WordPiece `tokenizer.json` whose
/// unknown token `[UNK]` has id 0, and `"normalize": true` and `"max_length": 8192` in `config.json`.
pub const BLINK_8M: ModelManifest = ModelManifest {
    model_id: "minishlab/blink-8M",
    revision: "54c84674b9493639220a4762db2ce261a61daa4d",
    files: &[
        file(
            "config.json",
            "daa72b103b89a3fe0a5620710f518b5723347301a0142eef7b0413600382fa9a",
            200,
        ),
        file(
            "tokenizer.json",
            "37cd76732f3877bd1863b9dbc209984ebd70f8361e4e322f8d06426848e0ced1",
            718_504,
        ),
        file(
            "model.safetensors",
            "e10d60e7e4b2cbaafaf3282f1eec108b597047f8013088f77178aa2ef0055866",
            30_720_088,
        ),
    ],
    dims: 256,
    licence: "MIT",
};

/// Every built-in manifest.
pub const MANIFESTS: &[&ModelManifest] = &[&BGE_SMALL_EN_V1_5, &POTION_RETRIEVAL_32M, &BLINK_8M];

/// Origins a `Fetcher` must allow: the resolve host plus the hosts it redirects file downloads to. PE-1
/// (2026-12-03, from the dev machine) saw small files redirected within `https://huggingface.co`
/// (`/api/resolve-cache/…`) and the three `model.safetensors` files redirected to `https://us.aws.cdn.hf.co`.
/// Integrity rests on the SHA-256 pin, not on this set.
pub const MODEL_ORIGINS: &[&str] = &["https://huggingface.co", "https://us.aws.cdn.hf.co"];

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
            "https://huggingface.co/BAAI/bge-small-en-v1.5/resolve/\
             5c38ec7c405ec4b44b94cc5a9bb96e735b38267a/model.safetensors"
        );
        assert_eq!(
            m.tag(),
            "BAAI/bge-small-en-v1.5@5c38ec7c405ec4b44b94cc5a9bb96e735b38267a"
        );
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
        // The const helpers, also called at run time.
        assert_eq!(
            file("a", "b", 3),
            ModelFile {
                path: "a",
                sha256: "b",
                size: 3
            }
        );
        assert_eq!(
            (placeholder("a").sha256, placeholder("a").size),
            (ZERO_SHA256, 0)
        );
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

    /// Spec 02 §20.3: a fast test fails while any manifest still holds a placeholder (PE-1 recorded the pins).
    #[test]
    fn manifests_hold_no_placeholders() {
        let pending: Vec<&str> = MANIFESTS
            .iter()
            .filter(|m| m.is_placeholder())
            .map(|m| m.model_id)
            .collect();
        assert!(
            pending.is_empty(),
            "manifests hold placeholders: {pending:?}"
        );
    }
}
