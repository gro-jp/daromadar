//! age stream helpers and key parsing (spec 04 §17.2, Tests "Backup streams"). The identities are test keys
//! generated once and stored under `testdata/age/`.

use std::io::{self, Cursor, Read, Write};

use super::*;

pub(crate) const ID1: &str = include_str!("../../testdata/age/identity-1.txt");
pub(crate) const ID2: &str = include_str!("../../testdata/age/identity-2.txt");

pub(crate) fn identity(text: &str) -> AgeIdentity {
    AgeIdentity::parse(&SecretString::from(text)).unwrap()
}

/// The `# public key:` comment of an identity file.
pub(crate) fn public_comment(text: &str) -> &str {
    text.lines()
        .find_map(|l| l.strip_prefix("# public key: "))
        .unwrap()
}

fn kind(r: Result<u64, TijoriError>) -> AgeErrorKind {
    match r {
        Err(TijoriError::Age(k)) => k,
        other => panic!("expected an age error, got {other:?}"),
    }
}

fn encrypt(plain: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let n = age_encrypt_to(&identity(ID1).recipient(), &mut &plain[..], &mut out).unwrap();
    assert_eq!(n, plain.len() as u64);
    out
}

fn decrypt(id: &str, ct: &[u8]) -> (Result<u64, TijoriError>, Vec<u8>) {
    let mut out = Vec::new();
    let r = age_decrypt_with(&identity(id), &mut Cursor::new(ct), &mut out);
    (r, out)
}

#[test]
fn age_stream_roundtrip() {
    const K: usize = 64 * 1024;
    // A 251-byte pattern (a prime, so it never lines up with a chunk), copied block by block: a per-byte loop
    // would cost most of the fast tier's 100 ms in a debug build.
    let pattern: Vec<u8> = (0..=250).collect();
    for len in [0, 1, K - 1, K, K + 1, 1024 * 1024] {
        let mut plain = vec![0u8; len];
        for block in plain.chunks_mut(pattern.len()) {
            block.copy_from_slice(&pattern[..block.len()]);
        }
        let ct = encrypt(&plain);
        assert!(ct.starts_with(b"age-encryption.org/v1\n"), "len {len}");
        let (r, out) = decrypt(ID1, &ct);
        assert_eq!(r.unwrap(), len as u64);
        assert!(out == plain, "len {len}");
    }
}

#[test]
fn age_stream_wrong_identity() {
    let ct = encrypt(b"backup bytes");
    let (r, out) = decrypt(ID2, &ct);
    assert_eq!(kind(r), AgeErrorKind::NoMatchingIdentity);
    assert!(out.is_empty());
}

#[test]
fn age_stream_truncated_or_tampered() {
    const K: usize = 64 * 1024;
    let plain = vec![7u8; 2 * K + 10];
    let ct = encrypt(&plain);
    // Cut at the start of the last chunk (10 plaintext bytes + 16-byte tag).
    let (r, _) = decrypt(ID1, &ct[..ct.len() - 26]);
    assert_eq!(kind(r), AgeErrorKind::Payload);
    // One flipped payload byte.
    let mut bad = ct.clone();
    let n = bad.len();
    bad[n - 5] ^= 1;
    assert_eq!(kind(decrypt(ID1, &bad).0), AgeErrorKind::Payload);
    // Trailing bytes.
    let mut long = ct.clone();
    long.extend_from_slice(b"xx");
    assert_eq!(kind(decrypt(ID1, &long).0), AgeErrorKind::Payload);
    // A flipped header byte: the header no longer parses, its MAC fails, or no stanza opens.
    for pos in [3, 30, 60] {
        let mut bad = ct.clone();
        bad[pos] ^= 0x20;
        let (r, out) = decrypt(ID1, &bad);
        assert!(
            matches!(
                kind(r),
                AgeErrorKind::Header | AgeErrorKind::NoMatchingIdentity
            ),
            "pos {pos}"
        );
        assert!(out.is_empty());
    }
    // A header with no payload at all.
    let header_end = ct.windows(4).position(|w| w == b"\n---").unwrap();
    let (r, out) = decrypt(ID1, &ct[..header_end]);
    assert_eq!(kind(r), AgeErrorKind::Header);
    assert!(out.is_empty());
}

#[test]
fn age_recipient_parse() {
    let r1 = public_comment(ID1);
    let r = AgeRecipient::parse(&format!("  {r1}\n")).unwrap();
    assert_eq!(r.as_str(), r1);
    assert_eq!(format!("{r}"), r1);
    assert_eq!(format!("{r:?}"), r1);
    assert_eq!(r, identity(ID1).recipient());
    let plugin = "age1yubikey1qwt50d05nh5vutpdzmlg5wn80xq5negm4uj9ghv0snvdd3yysf5yw3rhl3t";
    for (input, want) in [
        (plugin, AgeErrorKind::PluginRecipient),
        (
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHsKLqeplhpW+uObz5dvMgjz1OxfM/XXUB+VHtZ6isGN",
            AgeErrorKind::UnsupportedRecipient,
        ),
        (
            "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQ",
            AgeErrorKind::UnsupportedRecipient,
        ),
        ("age1notavalidkey", AgeErrorKind::InvalidRecipient),
        ("hello", AgeErrorKind::InvalidRecipient),
        ("", AgeErrorKind::InvalidRecipient),
    ] {
        assert_eq!(
            AgeRecipient::parse(input).unwrap_err(),
            TijoriError::Age(want),
            "{input}"
        );
    }
}

#[test]
fn age_identity_parse() {
    let id = identity(ID1);
    assert_eq!(id.recipient().as_str(), public_comment(ID1));
    assert_eq!(
        format!("{id:?}"),
        format!("AgeIdentity({})", public_comment(ID1))
    );
    let key = ID1.lines().find(|l| l.starts_with("AGE-SECRET")).unwrap();
    // Blank lines, comments and surrounding whitespace are ignored; the key is case-insensitive.
    let lower = format!("\n# comment\n\n  {}  \n", key.to_ascii_lowercase());
    assert_eq!(identity(&lower).recipient(), identity(ID1).recipient());
    let key2 = ID2.lines().find(|l| l.starts_with("AGE-SECRET")).unwrap();
    let parse = |s: &str| AgeIdentity::parse(&SecretString::from(s)).unwrap_err();
    assert_eq!(
        parse("AGE-PLUGIN-YUBIKEY-1QQQQQQQQQQQQQQQQQQQQQQQQQ"),
        TijoriError::Age(AgeErrorKind::PluginIdentity)
    );
    for bad in [
        String::new(),
        "# only a comment\n".to_owned(),
        format!("{key}\n{key2}\n"),
        format!("{key}\nsomething else\n"),
        "AGE-SECRET-KEY-1NOTBECH32".to_owned(),
        public_comment(ID1).to_owned(),
    ] {
        assert_eq!(parse(&bad), TijoriError::Age(AgeErrorKind::InvalidIdentity));
    }
}

/// A reader or writer that fails with `kind` after `ok` bytes.
struct Failing {
    ok: usize,
    kind: io::ErrorKind,
}

impl Read for Failing {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.ok == 0 {
            return Err(io::Error::from(self.kind));
        }
        let n = buf.len().min(self.ok);
        buf[..n].fill(b'a');
        self.ok -= n;
        Ok(n)
    }
}

impl Write for Failing {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.ok < buf.len() {
            return Err(io::Error::from(self.kind));
        }
        self.ok -= buf.len();
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Fails with `Interrupted` once, then reads from `inner`.
struct Interrupting<R> {
    inner: R,
    interrupted: bool,
}

impl<R: Read> Read for Interrupting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.interrupted {
            self.interrupted = true;
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        self.inner.read(buf)
    }
}

#[test]
fn age_stream_io_errors() {
    let r = identity(ID1).recipient();
    let mut failing = Failing {
        ok: 10,
        kind: io::ErrorKind::BrokenPipe,
    };
    let mut out = Vec::new();
    assert_eq!(
        kind(age_encrypt_to(&r, &mut failing, &mut out)),
        AgeErrorKind::Io(io::ErrorKind::BrokenPipe)
    );
    let mut sink = Failing {
        ok: 0,
        kind: io::ErrorKind::StorageFull,
    };
    assert_eq!(
        kind(age_encrypt_to(&r, &mut &b"data"[..], &mut sink)),
        AgeErrorKind::Io(io::ErrorKind::StorageFull)
    );
    // Decrypt: the reader fails in the header, or in the payload; the writer fails.
    let ct = encrypt(&vec![1u8; 70_000]);
    let id = identity(ID1);
    for ok in [10, ct.len() - 100] {
        let mut src = Cursor::new(ct.clone()).take(ok as u64).chain(Failing {
            ok: 0,
            kind: io::ErrorKind::ConnectionReset,
        });
        assert_eq!(
            kind(age_decrypt_with(&id, &mut src, &mut Vec::new())),
            AgeErrorKind::Io(io::ErrorKind::ConnectionReset),
            "ok {ok}"
        );
    }
    let mut sink = Failing {
        ok: 0,
        kind: io::ErrorKind::StorageFull,
    };
    assert_eq!(
        kind(age_decrypt_with(&id, &mut Cursor::new(&ct), &mut sink)),
        AgeErrorKind::Io(io::ErrorKind::StorageFull)
    );
    // An interrupted read is retried, on both sides.
    let mut out = Vec::new();
    let mut src = Interrupting {
        inner: &b"interrupted"[..],
        interrupted: false,
    };
    age_encrypt_to(&r, &mut src, &mut out).unwrap();
    let mut src = Interrupting {
        inner: Cursor::new(out),
        interrupted: false,
    };
    let mut plain = Vec::new();
    assert_eq!(age_decrypt_with(&id, &mut src, &mut plain).unwrap(), 11);
    assert_eq!(plain, b"interrupted");
}

#[test]
fn age_errors_never_contain_keys() {
    let keys: Vec<&str> = [ID1, ID2]
        .iter()
        .filter_map(|t| t.lines().find(|l| l.starts_with("AGE-SECRET")))
        .collect();
    let mut rendered = Vec::new();
    for k in [
        AgeErrorKind::InvalidRecipient,
        AgeErrorKind::PluginRecipient,
        AgeErrorKind::UnsupportedRecipient,
        AgeErrorKind::InvalidIdentity,
        AgeErrorKind::PluginIdentity,
        AgeErrorKind::NoMatchingIdentity,
        AgeErrorKind::Header,
        AgeErrorKind::Payload,
        AgeErrorKind::Io(io::ErrorKind::Other),
    ] {
        let e = TijoriError::Age(k);
        rendered.push(format!("{e} {e:?}"));
    }
    rendered.push(format!("{:?}", identity(ID1)));
    for key in &keys {
        // The key with its last character changed: an invalid key, whose error must not echo it.
        let mut bad = key.to_string();
        bad.pop();
        bad.push('Q');
        rendered.push(format!(
            "{:?}",
            AgeIdentity::parse(&SecretString::from(bad.as_str()))
        ));
    }
    for r in &rendered {
        for key in &keys {
            assert!(!r.to_ascii_uppercase().contains(&key[16..40]), "{r}");
        }
    }
}

#[test]
fn in_memory_helpers() {
    let id = identity(ID1);
    let ct = seal_to(&id.recipient(), b"small plaintext").unwrap();
    assert_eq!(
        open_with(id.inner(), &ct, 64).unwrap().as_slice(),
        b"small plaintext"
    );
    // A plaintext larger than the cap is refused.
    assert_eq!(
        open_with(id.inner(), &ct, 4).unwrap_err(),
        TijoriError::Age(AgeErrorKind::Io(io::ErrorKind::FileTooLarge))
    );
    let mut b = CappedBuf::new(4, 4);
    b.flush().unwrap();
    assert!(b.write(b"12345").is_err());
}
