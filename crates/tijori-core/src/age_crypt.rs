//! age support (feature `age`, spec 04 §4.4, §17): X25519 recipients and identities with tijori's own parsing
//! rules, the backup stream helpers [`age_encrypt_to`] and [`age_decrypt_with`], and the in-memory helpers the age
//! key slot and export/import use. Only native X25519 keys are accepted; age's plugin feature is never enabled
//! (spec 00 §12), so no plugin binary can run. Errors carry an [`AgeErrorKind`] only, never input text.

use std::io::{self, Read, Write};
use std::str::FromStr;

use zeroize::Zeroizing;

use crate::error::{AgeErrorKind, TijoriError};
use crate::secret::SecretString;

/// Read and write buffer size (age's chunk size).
const BUF: usize = 64 * 1024;

/// age's classic X25519 recipient. age 0.13 deprecates it in favour of its hybrid post-quantum recipient
/// (`age1pq1…`); spec 04 §4.4 and §17.2 use native X25519 keys only (spec 04 decision 39), so the deprecation is
/// allowed here, in this one place. Its parser and its `Recipient` impl need age's feature `legacy` (PZ-04-4).
#[allow(deprecated)]
type X25519Recipient = ::age::x25519::Recipient;

fn age_err(kind: AgeErrorKind) -> TijoriError {
    TijoriError::Age(kind)
}

/// An X25519 recipient (`age1…`, Bech32). Debug and Display print the recipient string (public data).
#[derive(Clone, PartialEq, Eq)]
pub struct AgeRecipient {
    inner: X25519Recipient,
    text: String,
}

impl AgeRecipient {
    /// Parses a native X25519 recipient. Surrounding ASCII whitespace is trimmed.
    ///
    /// # Errors
    ///
    /// `Age(PluginRecipient)` for `age1<plugin>1…`; `Age(UnsupportedRecipient)` for `ssh-ed25519 …` and
    /// `ssh-rsa …`; `Age(InvalidRecipient)` for anything else that is not an X25519 recipient.
    pub fn parse(s: &str) -> Result<Self, TijoriError> {
        let s = s.trim_ascii();
        if s.starts_with("ssh-ed25519 ") || s.starts_with("ssh-rsa ") {
            return Err(age_err(AgeErrorKind::UnsupportedRecipient));
        }
        let lower = s.to_ascii_lowercase();
        // A native recipient's human-readable part is exactly `age`; the Bech32 data part never contains `1`, so
        // a further `1` means a longer part such as `age1yubikey`, a plugin recipient.
        if let Some(rest) = lower.strip_prefix("age1")
            && rest.contains('1')
        {
            return Err(age_err(AgeErrorKind::PluginRecipient));
        }
        let inner =
            X25519Recipient::from_str(s).map_err(|_| age_err(AgeErrorKind::InvalidRecipient))?;
        let text = inner.to_string();
        Ok(AgeRecipient { inner, text })
    }

    /// The canonical recipient string.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub(crate) fn inner(&self) -> &X25519Recipient {
        &self.inner
    }
}

impl std::fmt::Debug for AgeRecipient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::fmt::Display for AgeRecipient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// An X25519 identity. No `Clone`, no `Serialize`; Debug prints `AgeIdentity(<recipient>)` only. The secret key is
/// age's x25519 identity, whose `StaticSecret` zeroizes on drop (age 0.13 enables x25519-dalek's `zeroize`
/// feature; probe PZ-04-8).
pub struct AgeIdentity {
    inner: ::age::x25519::Identity,
    recipient: AgeRecipient,
}

impl AgeIdentity {
    /// Parses the CONTENTS of an age identity file (the host reads the file and checks its mode). Blank lines and
    /// lines starting with `#` are ignored; exactly one line must remain, an `AGE-SECRET-KEY-1…` key
    /// (case-insensitive Bech32).
    ///
    /// # Errors
    ///
    /// `Age(PluginIdentity)` for an `AGE-PLUGIN-…` line; `Age(InvalidIdentity)` for zero or several keys or any
    /// other line. Errors never echo the input.
    pub fn parse(file_contents: &SecretString) -> Result<Self, TijoriError> {
        let mut key: Option<&str> = None;
        let mut count = 0usize;
        for line in file_contents.expose().lines() {
            let line = line.trim_ascii();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line
                .get(..11)
                .is_some_and(|p| p.eq_ignore_ascii_case("AGE-PLUGIN-"))
            {
                return Err(age_err(AgeErrorKind::PluginIdentity));
            }
            count += 1;
            key = Some(line);
        }
        let key = match (key, count) {
            (Some(k), 1)
                if k.get(..16)
                    .is_some_and(|p| p.eq_ignore_ascii_case("AGE-SECRET-KEY-1")) =>
            {
                k
            }
            _ => return Err(age_err(AgeErrorKind::InvalidIdentity)),
        };
        let upper = Zeroizing::new(key.to_ascii_uppercase());
        let inner = ::age::x25519::Identity::from_str(&upper)
            .map_err(|_| age_err(AgeErrorKind::InvalidIdentity))?;
        let public = inner.to_public();
        let recipient = AgeRecipient {
            text: public.to_string(),
            inner: public,
        };
        Ok(AgeIdentity { inner, recipient })
    }

    /// The public recipient of this identity.
    pub fn recipient(&self) -> AgeRecipient {
        self.recipient.clone()
    }

    pub(crate) fn inner(&self) -> &::age::x25519::Identity {
        &self.inner
    }
}

impl std::fmt::Debug for AgeIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AgeIdentity({})", self.recipient.text)
    }
}

fn io_err(e: &io::Error) -> TijoriError {
    age_err(AgeErrorKind::Io(e.kind()))
}

/// A writer that remembers the kind of the first error its inner writer returned: age's header writer reports a
/// failed write as `Other`, and the host should see its own error kind.
struct TrackedWrite<'a> {
    inner: &'a mut dyn Write,
    failed: Option<io::ErrorKind>,
}

impl TrackedWrite<'_> {
    fn err(&self, e: &io::Error) -> TijoriError {
        age_err(AgeErrorKind::Io(self.failed.unwrap_or(e.kind())))
    }
}

impl Write for TrackedWrite<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf).inspect_err(|e| {
            if self.failed.is_none() {
                self.failed = Some(e.kind());
            }
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Reads all of `input` into the stream writer, then finishes the age stream.
fn encrypt_with(
    enc: ::age::Encryptor,
    input: &mut dyn Read,
    output: &mut dyn Write,
) -> Result<u64, TijoriError> {
    let mut out = TrackedWrite {
        inner: output,
        failed: None,
    };
    let res = (|| {
        let mut w = enc.wrap_output(&mut out)?;
        let mut buf = Zeroizing::new(vec![0u8; BUF]);
        let mut total = 0u64;
        loop {
            let n = match input.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Ok(Err(io_err(&e))),
            };
            w.write_all(&buf[..n])?;
            total += n as u64;
        }
        w.finish()?;
        Ok(Ok(total))
    })();
    match res {
        Ok(r) => r,
        Err(e) => Err(out.err(&e)),
    }
}

/// Encrypts `input` to exactly one X25519 recipient, writing the binary age format (no ASCII armor) to `output`
/// (spec 04 §17.2). Streams in age's 64 KiB chunks, so memory use does not grow with the input. Calls the age
/// stream writer's `finish()` before returning `Ok`, so `Ok` means `output` holds a complete file; it does not
/// flush or sync `output`. Returns the number of plaintext bytes read from `input`. Emits no event and needs no
/// vault.
///
/// # Errors
///
/// `Age(Io(kind))` when `input.read` or `output.write` fails (the `std::io::ErrorKind` only).
pub fn age_encrypt_to(
    recipient: &AgeRecipient,
    input: &mut dyn Read,
    output: &mut dyn Write,
) -> Result<u64, TijoriError> {
    let r: &dyn ::age::Recipient = recipient.inner();
    let enc = ::age::Encryptor::with_recipients(std::iter::once(r))
        .map_err(|_| age_err(AgeErrorKind::InvalidRecipient))?;
    encrypt_with(enc, input, output)
}

/// Encrypts `input` to a passphrase (age's scrypt recipient, work factor calibrated by age to about one second on
/// this machine).
pub(crate) fn encrypt_to_passphrase(
    passphrase: &SecretString,
    input: &mut dyn Read,
    output: &mut dyn Write,
) -> Result<u64, TijoriError> {
    let pass = ::age::secrecy::SecretString::from(passphrase.expose().to_owned());
    encrypt_with(::age::Encryptor::with_user_passphrase(pass), input, output)
}

/// A reader that remembers the kind of the first error its inner reader returned, so that a failure of the
/// host's reader is told apart from a payload that does not authenticate.
struct Tracked<'a> {
    inner: &'a mut dyn Read,
    failed: Option<io::ErrorKind>,
}

impl Read for Tracked<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf).inspect_err(|e| {
            if e.kind() != io::ErrorKind::Interrupted && self.failed.is_none() {
                self.failed = Some(e.kind());
            }
        })
    }
}

/// Decrypts with any age identity (X25519, or scrypt for a passphrase bundle).
pub(crate) fn decrypt_with(
    identity: &dyn ::age::Identity,
    input: &mut dyn Read,
    output: &mut dyn Write,
) -> Result<u64, TijoriError> {
    let mut src = Tracked {
        inner: input,
        failed: None,
    };
    // No stanza opened: an X25519 identity skips stanzas it cannot open (`NoMatchingKeys`); a passphrase identity
    // whose key does not open its scrypt stanza reports `DecryptionFailed`. Both mean "not this key".
    let header_err = |e: ::age::DecryptError, failed: Option<io::ErrorKind>| match (e, failed) {
        (_, Some(kind)) => age_err(AgeErrorKind::Io(kind)),
        (::age::DecryptError::NoMatchingKeys | ::age::DecryptError::DecryptionFailed, None) => {
            age_err(AgeErrorKind::NoMatchingIdentity)
        }
        _ => age_err(AgeErrorKind::Header),
    };
    let dec = match ::age::Decryptor::new(&mut src) {
        Ok(d) => d,
        Err(e) => {
            let failed = src.failed;
            return Err(header_err(e, failed));
        }
    };
    let mut reader = match dec.decrypt(std::iter::once(identity)) {
        Ok(r) => r,
        Err(e) => return Err(header_err(e, None)),
    };
    let mut buf = Zeroizing::new(vec![0u8; BUF]);
    let mut total = 0u64;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                // The stream reader passes the host reader's errors through; any other error is a chunk that
                // did not authenticate, a truncation or trailing data.
                drop(reader);
                return Err(match src.failed {
                    Some(kind) => age_err(AgeErrorKind::Io(kind)),
                    None => age_err(AgeErrorKind::Payload),
                });
            }
        };
        output.write_all(&buf[..n]).map_err(|e| io_err(&e))?;
        total += n as u64;
    }
    Ok(total)
}

/// Decrypts a binary age file from `input` with `identity`, writing plaintext to `output` (spec 04 §17.2).
/// Returns the number of plaintext bytes written. age authenticates per 64 KiB chunk, so an `Err` can come after
/// plaintext of earlier chunks was written: the host treats `output` as invalid on any `Err`. Emits no event and
/// needs no vault.
///
/// # Errors
///
/// `Age(NoMatchingIdentity)` when no header stanza opens with this identity (also for passphrase and plugin
/// files; nothing is written); `Age(Header)` for a malformed header or a header MAC failure (nothing is written);
/// `Age(Payload)` when a chunk fails authentication, the stream is truncated or has trailing data;
/// `Age(Io(kind))` when `input.read` or `output.write` fails.
pub fn age_decrypt_with(
    identity: &AgeIdentity,
    input: &mut dyn Read,
    output: &mut dyn Write,
) -> Result<u64, TijoriError> {
    decrypt_with(identity.inner(), input, output)
}

/// A writer into a zeroizing buffer that refuses to grow past `cap` bytes (`FileTooLarge`).
pub(crate) struct CappedBuf {
    pub buf: Zeroizing<Vec<u8>>,
    cap: usize,
}

impl CappedBuf {
    /// A buffer that holds at most `cap` bytes; `reserve` bytes are allocated up front so that the plaintext is
    /// not copied by a reallocation.
    pub(crate) fn new(cap: usize, reserve: usize) -> Self {
        CappedBuf {
            buf: Zeroizing::new(Vec::with_capacity(reserve.min(cap))),
            cap,
        }
    }
}

impl Write for CappedBuf {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.buf.len() + data.len() > self.cap {
            return Err(io::Error::from(io::ErrorKind::FileTooLarge));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Encrypts a small in-memory plaintext to `recipient` (the age key slot, spec 04 §4.4).
pub(crate) fn seal_to(recipient: &AgeRecipient, plaintext: &[u8]) -> Result<Vec<u8>, TijoriError> {
    let mut out = Vec::with_capacity(plaintext.len() + 512);
    age_encrypt_to(recipient, &mut &plaintext[..], &mut out)?;
    Ok(out)
}

/// Decrypts a small in-memory age file of at most `cap` plaintext bytes.
pub(crate) fn open_with(
    identity: &dyn ::age::Identity,
    ciphertext: &[u8],
    cap: usize,
) -> Result<Zeroizing<Vec<u8>>, TijoriError> {
    let mut out = CappedBuf::new(cap, ciphertext.len());
    decrypt_with(identity, &mut &ciphertext[..], &mut out)?;
    Ok(out.buf)
}

#[cfg(test)]
pub(crate) mod tests;
