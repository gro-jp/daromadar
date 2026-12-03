//! `FsModelCache` (spec 02 §20.3) on the real file system: atomic writes through `<path>.partial`, reads, the paths
//! it refuses and its I/O errors. The directory is fresh under Cargo's `CARGO_TARGET_TMPDIR`, never the models
//! directory, and is removed at the end.

use std::path::PathBuf;

use nuqta_core::EmbedError;
use nuqta_embed::ModelCache;
use nuqta_embed::system::FsModelCache;

#[test]
fn fs_model_cache_writes_atomically_reads_back_and_reports_io_errors() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("nuqta-embed-fs-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let c = FsModelCache::new(&root);
    let dir = root.join("org__m").join("abc");

    assert_eq!(c.read("org/m", "abc", "f.json").unwrap(), None);
    c.write_atomic("org/m", "abc", "f.json", b"{}").unwrap();
    assert_eq!(
        c.read("org/m", "abc", "f.json").unwrap(),
        Some(b"{}".to_vec())
    );
    // A second write replaces the file; no partial file is left behind.
    c.write_atomic("org/m", "abc", "f.json", b"[1]").unwrap();
    assert_eq!(std::fs::read(dir.join("f.json")).unwrap(), b"[1]");
    assert!(!dir.join("f.json.partial").exists());

    // Paths that could leave the root are refused before any I/O.
    assert!(matches!(
        c.read("org/m", "..", "x"),
        Err(EmbedError::ModelUnavailable(_))
    ));
    assert!(matches!(
        c.write_atomic("org/m", "abc", "../x", b""),
        Err(EmbedError::ModelUnavailable(_))
    ));

    // I/O errors are `Load` errors naming the step, never the path or contents.
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub").join("x"), b"x").unwrap();
    std::fs::create_dir_all(dir.join("p.partial")).unwrap();
    let load = |r: Result<_, EmbedError>| match r {
        Err(EmbedError::Load(m)) => m,
        other => panic!("expected Load, got {other:?}"),
    };
    assert!(load(c.read("org/m", "abc", "sub").map(|_| ())).starts_with("model cache read"));
    assert!(
        load(c.write_atomic("org/m", "abc", "f.json/inner", b"")).starts_with("model cache mkdir")
    );
    assert!(load(c.write_atomic("org/m", "abc", "p", b"")).starts_with("model cache create"));
    assert!(load(c.write_atomic("org/m", "abc", "sub", b"y")).starts_with("model cache rename"));

    std::fs::remove_dir_all(&root).unwrap();
}
