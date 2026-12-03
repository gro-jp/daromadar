//! The integration model cache (spec 00 row 33, spec 11 §3.1 `it-setup`, §5.3).
//!
//! With `DAROMADAR_IT_MODELS_DIR` set, `cargo xtask it-setup` fills that directory with every file of
//! nuqta-embed's pinned manifests ([`nuqta_embed::MANIFESTS`]), in spec 02 §20.3's `FsModelCache`
//! layout: `<dir>/<model_id with "/" → "__">/<revision>/<path>`. nuqta-embed's real-model tests and
//! daromadar-memory's real-model eval then read the files from there; tests never download.
//!
//! Each missing file is fetched by a spawned `curl` (xtask has no Rust HTTP client): https only, for
//! redirects too, with a body size cap ([`max_filesize`]), into `<path>.partial`. Its size and SHA-256 are then
//! checked against the pin, and only a matching file is renamed to its final path. A failed fetch or
//! a mismatch removes the partial file and fails the run, so nothing unverified is ever left at a
//! final path. A file already present with the pinned size and digest is not fetched again, so a
//! second run downloads nothing; one failing its pin is removed and fetched again. Integrity rests
//! on the SHA-256 pin (spec 02 decision 31), not on the hosts the download passes through.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use nuqta_embed::{ModelFile, ModelManifest};
use sha2::{Digest, Sha256};

use crate::output;
use crate::verify::exec::{Cmd, Exec};

/// Where `f` of `m` lives in a cache rooted at `root` (spec 02 §20.3 `FsModelCache` layout).
pub fn cache_path(root: &Path, m: &ModelManifest, f: &ModelFile) -> PathBuf {
    root.join(m.model_id.replace('/', "__"))
        .join(m.revision)
        .join(f.path)
}

/// `<path>.partial`, where a download is written before it is verified.
pub fn partial_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".partial");
    PathBuf::from(name)
}

/// The smallest body size cap [`curl_cmd`] passes.
pub const MIN_MAX_FILESIZE: u64 = 64 * 1024;

/// The `--max-filesize` of a download: the pinned size, but at least [`MIN_MAX_FILESIZE`]. curl applies
/// the cap to every response it reads, redirects included, and Hugging Face's `307` to
/// `/api/resolve-cache/…` carries a body of about 300 bytes (seen with curl 8.7.1 on 2026-12-03), more
/// than the pinned 200 and 202 bytes of the two Model2Vec `config.json` files; with the exact size curl
/// aborts them with "Maximum file size exceeded". The cap only bounds the transfer; the size and SHA-256
/// check after it decides.
pub fn max_filesize(f: &ModelFile) -> u64 {
    f.size.max(MIN_MAX_FILESIZE)
}

/// The `curl` command that fetches `f` of `m` into `out` (spec 00 row 33): https only (also after
/// a redirect), fail on HTTP errors, follow redirects, refuse a body above [`max_filesize`].
pub fn curl_cmd(m: &ModelManifest, f: &ModelFile, out: &Path) -> Cmd {
    Cmd::new("curl").args([
        "--proto".to_owned(),
        "=https".to_owned(),
        "--proto-redir".to_owned(),
        "=https".to_owned(),
        "-fL".to_owned(),
        "--silent".to_owned(),
        "--show-error".to_owned(),
        "--max-filesize".to_owned(),
        max_filesize(f).to_string(),
        "--output".to_owned(),
        out.display().to_string(),
        m.url(f),
    ])
}

/// Size and lowercase hex SHA-256 of the file at `path`, or `None` when there is no file.
fn measure(path: &Path) -> anyhow::Result<Option<(u64, String)>> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("opening {}", path.display())),
    };
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    let mut buf = vec![0_u8; 1 << 20];
    loop {
        let n = file
            .read(&mut buf)
            .with_context(|| format!("reading {}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    let hex = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(Some((size, hex)))
}

/// Whether the file at `path` exists and matches `f`'s size and SHA-256.
fn holds_pin(path: &Path, f: &ModelFile) -> anyhow::Result<bool> {
    Ok(measure(path)?.is_some_and(|(size, hex)| size == f.size && hex == f.sha256))
}

/// What [`ensure_file`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The file was present with the pinned size and digest.
    Cached,
    /// The file was downloaded, verified and moved into place.
    Fetched,
}

/// Makes sure `f` of `m` is present and verified under `root`. `fetch` runs the [`curl_cmd`] (the
/// real one spawns it; tests fake it).
///
/// # Errors
///
/// When the manifest is unpinned, the fetch fails, or the download does not match the pin; the
/// partial file is removed and nothing is left at the final path.
pub fn ensure_file(
    fetch: &mut dyn FnMut(&Cmd) -> anyhow::Result<()>,
    root: &Path,
    m: &ModelManifest,
    f: &ModelFile,
) -> anyhow::Result<Outcome> {
    if m.is_placeholder() {
        bail!(
            "{}: the manifest still holds a placeholder pin (spec 02 §20.3)",
            m.model_id
        );
    }
    let path = cache_path(root, m, f);
    if holds_pin(&path, f)? {
        return Ok(Outcome::Cached);
    }
    let what = format!("{}@{}/{}", m.model_id, m.revision, f.path);
    let dir = path.parent().unwrap_or(root);
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let partial = partial_path(&path);
    for stale in [&path, &partial] {
        match std::fs::remove_file(stale) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                return Err(err).with_context(|| format!("removing {}", stale.display()));
            }
            _ => {}
        }
    }
    let verified = fetch(&curl_cmd(m, f, &partial))
        .and_then(|()| match measure(&partial)? {
            None => bail!("the download wrote no file"),
            Some((size, _)) if size != f.size => {
                bail!("size {size} bytes, pinned {}", f.size)
            }
            Some((_, hex)) if hex != f.sha256 => {
                bail!("SHA-256 {hex}, pinned {}", f.sha256)
            }
            Some(_) => Ok(()),
        })
        .and_then(|()| {
            std::fs::rename(&partial, &path)
                .with_context(|| format!("renaming into {}", path.display()))
        });
    if let Err(err) = verified {
        let _ = std::fs::remove_file(&partial);
        return Err(err.context(format!("model file {what}")));
    }
    Ok(Outcome::Fetched)
}

/// Runs [`ensure_file`] for every file of `manifests`, in order, and returns how many files were
/// already cached and how many were fetched.
///
/// # Errors
///
/// At the first file that cannot be provisioned.
pub fn ensure_all(
    fetch: &mut dyn FnMut(&Cmd) -> anyhow::Result<()>,
    root: &Path,
    manifests: &[&ModelManifest],
) -> anyhow::Result<(usize, usize)> {
    let (mut cached, mut fetched) = (0, 0);
    for m in manifests {
        for f in m.files {
            match ensure_file(fetch, root, m, f)? {
                Outcome::Cached => cached += 1,
                Outcome::Fetched => {
                    fetched += 1;
                    output::notice(&format!(
                        "it-setup: fetched {}@{}/{} ({} bytes, SHA-256 verified)",
                        m.model_id, m.revision, f.path, f.size
                    ));
                }
            }
        }
    }
    Ok((cached, fetched))
}

/// Runs a [`curl_cmd`] through `exec` and fails unless it exits 0.
///
/// # Errors
///
/// When `curl` cannot be started or exits non-zero.
pub fn run_curl(exec: &mut dyn Exec, cmd: &Cmd) -> anyhow::Result<()> {
    let out = exec
        .output(cmd)
        .with_context(|| format!("running `{}` (is curl installed?)", cmd.display()))?;
    if !out.status.success() {
        bail!(
            "`{}` failed ({}): {}",
            cmd.display(),
            out.status,
            out.stderr.trim()
        );
    }
    Ok(())
}

/// `it-setup`'s model step: provisions every pinned manifest of nuqta-embed under `root`.
///
/// # Errors
///
/// As [`ensure_all`].
pub fn provision(exec: &mut dyn Exec, root: &Path) -> anyhow::Result<()> {
    let mut fetch = |cmd: &Cmd| run_curl(exec, cmd);
    let (cached, fetched) = ensure_all(&mut fetch, root, nuqta_embed::MANIFESTS)?;
    output::notice(&format!(
        "it-setup: model cache {} holds every pinned file ({cached} already cached, {fetched} fetched)",
        root.display()
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::exec::fake::FakeExec;
    use crate::verify::exec::scratch_dir;

    const BODY: &[u8] = b"pinned model bytes";

    fn body_sha256() -> String {
        Sha256::digest(BODY)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// A one-file manifest pinned to `sha256` and `size`.
    fn manifest(sha256: &'static str, size: u64) -> ModelManifest {
        let files: &'static [ModelFile] = Box::leak(Box::new([ModelFile {
            path: "model.safetensors",
            sha256,
            size,
        }]));
        ModelManifest {
            model_id: "org/tiny",
            revision: "0123456789abcdef0123456789abcdef01234567",
            files,
            dims: 4,
            licence: "MIT",
        }
    }

    fn pinned() -> ModelManifest {
        manifest(Box::leak(body_sha256().into_boxed_str()), BODY.len() as u64)
    }

    /// A fake curl that writes `body` to the `--output` path and records each command.
    fn writer<'a>(
        body: &'a [u8],
        seen: &'a mut Vec<Cmd>,
    ) -> impl FnMut(&Cmd) -> anyhow::Result<()> + 'a {
        move |cmd: &Cmd| {
            let at = cmd.args.iter().position(|a| a == "--output").unwrap();
            std::fs::write(&cmd.args[at + 1], body).unwrap();
            seen.push(cmd.clone());
            Ok(())
        }
    }

    #[test]
    fn layout_and_curl_arguments_follow_the_specs() {
        let m = pinned();
        let f = &m.files[0];
        let path = cache_path(Path::new("/models"), &m, f);
        assert_eq!(
            path,
            Path::new(
                "/models/org__tiny/0123456789abcdef0123456789abcdef01234567/model.safetensors"
            )
        );
        assert_eq!(
            partial_path(&path),
            Path::new(
                "/models/org__tiny/0123456789abcdef0123456789abcdef01234567/model.safetensors.partial"
            )
        );
        let cmd = curl_cmd(&m, f, &partial_path(&path));
        assert_eq!(cmd.program, "curl");
        assert_eq!(
            cmd.args,
            [
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "-fL",
                "--silent",
                "--show-error",
                "--max-filesize",
                "65536",
                "--output",
                "/models/org__tiny/0123456789abcdef0123456789abcdef01234567/model.safetensors.partial",
                "https://huggingface.co/org/tiny/resolve/0123456789abcdef0123456789abcdef01234567/model.safetensors",
            ]
        );
    }

    #[test]
    fn the_size_cap_is_the_pin_but_never_below_the_redirect_bodies() {
        let small = ModelFile {
            path: "config.json",
            sha256: "ab",
            size: 202,
        };
        let big = ModelFile {
            size: 133_466_304,
            ..small
        };
        assert_eq!(max_filesize(&small), MIN_MAX_FILESIZE);
        assert_eq!(max_filesize(&big), 133_466_304);
        assert!(
            nuqta_embed::MANIFESTS
                .iter()
                .flat_map(|m| m.files)
                .all(|f| max_filesize(f) >= f.size)
        );
    }

    #[test]
    fn fetches_once_then_uses_the_cache() {
        let root = scratch_dir("models-once");
        let m = pinned();
        let mut seen = Vec::new();
        let mut fetch = writer(BODY, &mut seen);
        assert_eq!(ensure_all(&mut fetch, &root, &[&m]).unwrap(), (0, 1));
        // Second run: the file holds its pin, so nothing is fetched.
        assert_eq!(ensure_all(&mut fetch, &root, &[&m]).unwrap(), (1, 0));
        drop(fetch);
        assert_eq!(seen.len(), 1);
        let path = cache_path(&root, &m, &m.files[0]);
        assert_eq!(std::fs::read(&path).unwrap(), BODY);
        assert!(!partial_path(&path).exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_corrupt_cached_file_is_fetched_again() {
        let root = scratch_dir("models-corrupt");
        let m = pinned();
        let path = cache_path(&root, &m, &m.files[0]);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"pinned model bytez").unwrap();
        let mut seen = Vec::new();
        let outcome = ensure_file(&mut writer(BODY, &mut seen), &root, &m, &m.files[0]).unwrap();
        assert_eq!(outcome, Outcome::Fetched);
        assert_eq!(std::fs::read(&path).unwrap(), BODY);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_mismatch_leaves_neither_the_file_nor_the_partial() {
        let root = scratch_dir("models-mismatch");
        let size_pin = manifest(Box::leak(body_sha256().into_boxed_str()), 17);
        let digest_pin = manifest(
            "ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01ab01",
            BODY.len() as u64,
        );
        for (m, why) in [(&size_pin, "size 18 bytes"), (&digest_pin, "SHA-256")] {
            let mut seen = Vec::new();
            let err = ensure_file(&mut writer(BODY, &mut seen), &root, m, &m.files[0]).unwrap_err();
            let text = format!("{err:#}");
            assert!(text.contains(why) && text.contains("org/tiny@"), "{text}");
            let path = cache_path(&root, m, &m.files[0]);
            assert!(!path.exists() && !partial_path(&path).exists());
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_failed_or_empty_download_and_an_unpinned_manifest_fail() {
        let root = scratch_dir("models-fail");
        let m = pinned();
        let path = cache_path(&root, &m, &m.files[0]);
        // curl exits non-zero after writing part of the body.
        let mut exec = FakeExec::new();
        exec.reply(22, "", "curl: (22) The requested URL returned error: 404");
        let mut fetch = |cmd: &Cmd| {
            let at = cmd.args.iter().position(|a| a == "--output").unwrap();
            std::fs::write(&cmd.args[at + 1], &BODY[..4]).unwrap();
            run_curl(&mut exec, cmd)
        };
        let err = format!(
            "{:#}",
            ensure_file(&mut fetch, &root, &m, &m.files[0]).unwrap_err()
        );
        assert!(err.contains("404") && err.contains("curl"), "{err}");
        assert!(!path.exists() && !partial_path(&path).exists());
        // curl "succeeds" without writing anything.
        let err = format!(
            "{:#}",
            ensure_file(&mut |_: &Cmd| Ok(()), &root, &m, &m.files[0]).unwrap_err()
        );
        assert!(err.contains("wrote no file"), "{err}");
        // curl is not installed.
        let mut exec = FakeExec::new();
        exec.not_found();
        let err = format!(
            "{:#}",
            ensure_file(
                &mut |cmd: &Cmd| run_curl(&mut exec, cmd),
                &root,
                &m,
                &m.files[0]
            )
            .unwrap_err()
        );
        assert!(err.contains("is curl installed"), "{err}");
        // An unpinned manifest is refused before anything is fetched.
        let unpinned = manifest(
            "0000000000000000000000000000000000000000000000000000000000000000",
            0,
        );
        let err = ensure_file(
            &mut |_: &Cmd| unreachable!(),
            &root,
            &unpinned,
            &unpinned.files[0],
        )
        .unwrap_err();
        assert!(err.to_string().contains("placeholder"), "{err}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn provision_reads_the_pinned_manifests() {
        // A fake curl writes nothing, so the first pinned file fails its check and the run stops there,
        // naming it; the real manifests are only read.
        let root = scratch_dir("models-provision");
        let mut exec = FakeExec::new();
        let err = format!("{:#}", provision(&mut exec, &root).unwrap_err());
        let first = nuqta_embed::MANIFESTS[0];
        assert!(
            err.contains(&format!(
                "{}@{}/{}",
                first.model_id, first.revision, first.files[0].path
            )),
            "{err}"
        );
        assert_eq!(exec.seen.len(), 1);
        assert_eq!(
            exec.seen[0].args.last().map(String::as_str),
            Some(first.url(&first.files[0]).as_str())
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
