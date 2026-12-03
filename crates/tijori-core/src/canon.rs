//! tijori canon v1 (spec 04 §7.1): `"TJRI" 0x01` then `tag:u8 len:u32-BE value` fields in strictly increasing tag
//! order. Tag 1 is the purpose label. Integers are fixed-width big-endian,
//! UUIDs their 16 raw bytes, strings UTF-8 without terminator.
//!
//! The decoder rejects a wrong magic or version, an unknown, missing or out-of-order tag, a length beyond the data
//! or the record's limit, and trailing bytes. Nothing in tijori MACs or authenticates `serde_json` output.

use zeroize::Zeroizing;

/// `"TJRI"`.
pub(crate) const MAGIC: [u8; 4] = *b"TJRI";
/// `"TJCK"`, the checkpoint body magic (spec 04 §9.5).
pub(crate) const CHECKPOINT_MAGIC: [u8; 4] = *b"TJCK";
/// Format version 1.
pub(crate) const VERSION: u8 = 0x01;

/// Why a canon record did not decode. Carries no record bytes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum CanonError {
    /// Shorter than the header, or a field runs past the end.
    Truncated,
    /// Wrong magic.
    Magic,
    /// Wrong format version.
    Version,
    /// The record is longer than its limit.
    TooLong,
    /// Another tag than expected (unknown, missing or out of order).
    UnexpectedTag,
    /// The purpose label is not the expected one.
    Label,
    /// A fixed-width field has the wrong length, or a field exceeds its limit.
    Length,
    /// Bytes after the last field.
    Trailing,
    /// A string is not UTF-8, or a value is out of range.
    Value,
}

fn len_u32(n: usize) -> u32 {
    // Every encoded value is bounded far below 4 GiB (64 KiB material, 1 MiB records).
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Builds one canon record. The buffer is zeroized on drop because material encodings hold plaintext.
pub(crate) struct Writer {
    buf: Zeroizing<Vec<u8>>,
}

impl Writer {
    /// A record with magic `"TJRI"` and purpose label `label` (tag 1).
    pub(crate) fn new(label: &str) -> Self {
        Self::with_magic(MAGIC, label)
    }

    /// A record with another magic (the checkpoint body).
    pub(crate) fn with_magic(magic: [u8; 4], label: &str) -> Self {
        let mut buf = Zeroizing::new(Vec::with_capacity(256));
        buf.extend_from_slice(&magic);
        buf.push(VERSION);
        let mut w = Writer { buf };
        w.bytes(1, label.as_bytes());
        w
    }

    /// Makes room for `extra` more bytes. `Vec::reserve` would free the old allocation without wiping it, leaving a
    /// copy of the record so far (plaintext, for material encodings and export bundles) in freed memory; instead
    /// the bytes move to a new zeroizing allocation and the old one is wiped as it drops (spec 04 §17.1).
    fn reserve(&mut self, extra: usize) {
        let need = self.buf.len().saturating_add(extra);
        if need > self.buf.capacity() {
            let cap = need.max(self.buf.capacity().saturating_mul(2));
            let mut grown = Zeroizing::new(Vec::with_capacity(cap));
            grown.extend_from_slice(&self.buf);
            self.buf = grown;
        }
    }

    /// A field with raw bytes.
    pub(crate) fn bytes(&mut self, tag: u8, value: &[u8]) -> &mut Self {
        self.reserve(5 + value.len());
        self.buf.push(tag);
        self.buf
            .extend_from_slice(&len_u32(value.len()).to_be_bytes());
        self.buf.extend_from_slice(value);
        self
    }

    /// A UTF-8 string field.
    pub(crate) fn str(&mut self, tag: u8, value: &str) -> &mut Self {
        self.bytes(tag, value.as_bytes())
    }

    /// A `u8` field.
    pub(crate) fn u8(&mut self, tag: u8, value: u8) -> &mut Self {
        self.bytes(tag, &[value])
    }

    /// A `u32` field.
    pub(crate) fn u32(&mut self, tag: u8, value: u32) -> &mut Self {
        self.bytes(tag, &value.to_be_bytes())
    }

    /// A `u64` field.
    pub(crate) fn u64(&mut self, tag: u8, value: u64) -> &mut Self {
        self.bytes(tag, &value.to_be_bytes())
    }

    /// An `i64` field (two's complement).
    pub(crate) fn i64(&mut self, tag: u8, value: i64) -> &mut Self {
        self.bytes(tag, &value.to_be_bytes())
    }

    /// A UUID field (16 raw bytes).
    pub(crate) fn uuid(&mut self, tag: u8, value: &uuid::Uuid) -> &mut Self {
        self.bytes(tag, value.as_bytes())
    }

    /// A list of strings: `u32 count`, then `u32 len ‖ bytes` per item (the AAD pin list, spec 04 §7.2 tag 9).
    pub(crate) fn str_list(&mut self, tag: u8, items: &[String]) -> &mut Self {
        let mut v = Vec::with_capacity(4 + items.iter().map(|s| 4 + s.len()).sum::<usize>());
        v.extend_from_slice(&len_u32(items.len()).to_be_bytes());
        for s in items {
            v.extend_from_slice(&len_u32(s.len()).to_be_bytes());
            v.extend_from_slice(s.as_bytes());
        }
        self.bytes(tag, &v)
    }

    /// The finished record (zeroizing; for material encodings).
    pub(crate) fn finish(self) -> Zeroizing<Vec<u8>> {
        self.buf
    }

    /// The finished record as a plain vector (for non-secret records).
    pub(crate) fn into_vec(self) -> Vec<u8> {
        self.buf.to_vec()
    }
}

/// Reads one canon record field by field.
#[derive(Debug)]
pub(crate) struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    /// Checks magic `"TJRI"`, version, the record limit and the purpose label (tag 1).
    pub(crate) fn open(data: &'a [u8], label: &str, max_len: usize) -> Result<Self, CanonError> {
        Self::open_with_magic(data, MAGIC, label, max_len)
    }

    /// As [`Reader::open`] with another magic.
    pub(crate) fn open_with_magic(
        data: &'a [u8],
        magic: [u8; 4],
        label: &str,
        max_len: usize,
    ) -> Result<Self, CanonError> {
        if data.len() > max_len {
            return Err(CanonError::TooLong);
        }
        if data.len() < 5 {
            return Err(CanonError::Truncated);
        }
        if data[..4] != magic {
            return Err(CanonError::Magic);
        }
        if data[4] != VERSION {
            return Err(CanonError::Version);
        }
        let mut r = Reader { data, pos: 5 };
        if r.field(1)? != label.as_bytes() {
            return Err(CanonError::Label);
        }
        Ok(r)
    }

    fn peek_tag(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    /// The next field, which must carry `tag`.
    pub(crate) fn field(&mut self, tag: u8) -> Result<&'a [u8], CanonError> {
        let t = self.peek_tag().ok_or(CanonError::UnexpectedTag)?;
        if t != tag {
            return Err(CanonError::UnexpectedTag);
        }
        let len_bytes = self
            .data
            .get(self.pos + 1..self.pos + 5)
            .ok_or(CanonError::Truncated)?;
        let len =
            u32::from_be_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]) as usize;
        let start = self.pos + 5;
        let end = start.checked_add(len).ok_or(CanonError::Truncated)?;
        let value = self.data.get(start..end).ok_or(CanonError::Truncated)?;
        self.pos = end;
        Ok(value)
    }

    /// A fixed-width field.
    pub(crate) fn array<const N: usize>(&mut self, tag: u8) -> Result<[u8; N], CanonError> {
        let v = self.field(tag)?;
        <[u8; N]>::try_from(v).map_err(|_| CanonError::Length)
    }

    /// A `u8` field.
    pub(crate) fn u8(&mut self, tag: u8) -> Result<u8, CanonError> {
        Ok(self.array::<1>(tag)?[0])
    }

    /// A `u32` field.
    pub(crate) fn u32(&mut self, tag: u8) -> Result<u32, CanonError> {
        Ok(u32::from_be_bytes(self.array(tag)?))
    }

    /// A `u64` field.
    pub(crate) fn u64(&mut self, tag: u8) -> Result<u64, CanonError> {
        Ok(u64::from_be_bytes(self.array(tag)?))
    }

    /// An `i64` field.
    pub(crate) fn i64(&mut self, tag: u8) -> Result<i64, CanonError> {
        Ok(i64::from_be_bytes(self.array(tag)?))
    }

    /// A UUID field.
    pub(crate) fn uuid(&mut self, tag: u8) -> Result<uuid::Uuid, CanonError> {
        Ok(uuid::Uuid::from_bytes(self.array(tag)?))
    }

    /// A UTF-8 string field of at most `max` bytes.
    pub(crate) fn str(&mut self, tag: u8, max: usize) -> Result<&'a str, CanonError> {
        let v = self.field(tag)?;
        if v.len() > max {
            return Err(CanonError::Length);
        }
        std::str::from_utf8(v).map_err(|_| CanonError::Value)
    }

    /// Whether the next field carries `tag` (a repeated tag ends where this turns false).
    #[cfg(feature = "age")]
    pub(crate) fn next_is(&self, tag: u8) -> bool {
        self.peek_tag() == Some(tag)
    }

    /// A list written by [`Writer::str_list`]: at most `max_items` UTF-8 strings of at most `max_len` bytes.
    #[cfg(feature = "age")]
    pub(crate) fn str_list(
        &mut self,
        tag: u8,
        max_items: usize,
        max_len: usize,
    ) -> Result<Vec<String>, CanonError> {
        let v = self.field(tag)?;
        let take = |at: usize, n: usize| v.get(at..at + n).ok_or(CanonError::Truncated);
        let count =
            u32::from_be_bytes(<[u8; 4]>::try_from(take(0, 4)?).map_err(|_| CanonError::Length)?);
        let count = count as usize;
        if count > max_items {
            return Err(CanonError::Length);
        }
        let mut at = 4;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let n = u32::from_be_bytes(
                <[u8; 4]>::try_from(take(at, 4)?).map_err(|_| CanonError::Length)?,
            );
            let n = n as usize;
            if n > max_len {
                return Err(CanonError::Length);
            }
            let s = std::str::from_utf8(take(at + 4, n)?).map_err(|_| CanonError::Value)?;
            out.push(s.to_owned());
            at += 4 + n;
        }
        if at != v.len() {
            return Err(CanonError::Trailing);
        }
        Ok(out)
    }

    /// Fails unless every byte was consumed.
    pub(crate) fn finish(self) -> Result<(), CanonError> {
        if self.pos == self.data.len() {
            Ok(())
        } else {
            Err(CanonError::Trailing)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut w = Writer::new("t.v1");
        w.u8(2, 7)
            .u32(3, 0x0102_0304)
            .u64(4, 5)
            .i64(5, -1)
            .uuid(6, &uuid::Uuid::from_bytes([9; 16]))
            .str(7, "hé")
            .str_list(8, &["a".to_owned(), "bc".to_owned()]);
        w.into_vec()
    }

    /// A record that outgrows its first allocation keeps every byte, and growth is geometric, so a long record
    /// moves (and wipes its old copy) only a few times.
    #[test]
    fn writer_growth_keeps_the_record() {
        let mut w = Writer::new("g.v1");
        let first = w.buf.capacity();
        let parts: Vec<Vec<u8>> = (0..6u8).map(|i| vec![i; 300]).collect();
        let mut caps = Vec::new();
        for (i, p) in parts.iter().enumerate() {
            w.bytes(u8::try_from(i).unwrap() + 2, p);
            caps.push(w.buf.capacity());
        }
        assert!(caps[0] >= 2 * first);
        assert!(caps.windows(2).all(|c| c[1] == c[0] || c[1] >= 2 * c[0]));
        let rec = w.finish();
        let mut r = Reader::open(&rec, "g.v1", 1 << 16).unwrap();
        for (i, p) in parts.iter().enumerate() {
            assert_eq!(r.field(u8::try_from(i).unwrap() + 2).unwrap(), &p[..]);
        }
        r.finish().unwrap();
    }

    #[test]
    fn canon_encoder_layout() {
        let mut w = Writer::new("x");
        w.u32(2, 3);
        assert_eq!(
            w.into_vec(),
            [
                b'T', b'J', b'R', b'I', 1, 1, 0, 0, 0, 1, b'x', 2, 0, 0, 0, 4, 0, 0, 0, 3
            ]
        );
        let mut w = Writer::new("l");
        w.str_list(9, &["ab".to_owned()]);
        assert_eq!(
            &w.finish()[11..],
            &[9, 0, 0, 0, 10, 0, 0, 0, 1, 0, 0, 0, 2, b'a', b'b']
        );
    }

    #[test]
    fn canon_roundtrip() {
        let data = sample();
        let mut r = Reader::open(&data, "t.v1", 1024).unwrap();
        assert_eq!(r.u8(2).unwrap(), 7);
        assert_eq!(r.u32(3).unwrap(), 0x0102_0304);
        assert_eq!(r.u64(4).unwrap(), 5);
        assert_eq!(r.i64(5).unwrap(), -1);
        assert_eq!(r.uuid(6).unwrap(), uuid::Uuid::from_bytes([9; 16]));
        assert_eq!(r.str(7, 10).unwrap(), "hé");
        assert_eq!(r.field(8).unwrap().len(), 15);
        r.finish().unwrap();
    }

    #[test]
    fn canon_decoder_rejects() {
        let data = sample();
        // wrong label, magic, version, limit, truncation
        assert_eq!(
            Reader::open(&data, "t.v2", 1024).unwrap_err(),
            CanonError::Label
        );
        let mut bad = data.clone();
        bad[0] = b'X';
        assert_eq!(
            Reader::open(&bad, "t.v1", 1024).unwrap_err(),
            CanonError::Magic
        );
        let mut bad = data.clone();
        bad[4] = 2;
        assert_eq!(
            Reader::open(&bad, "t.v1", 1024).unwrap_err(),
            CanonError::Version
        );
        assert_eq!(
            Reader::open(&data, "t.v1", 10).unwrap_err(),
            CanonError::TooLong
        );
        assert_eq!(
            Reader::open(&data[..3], "t.v1", 10).unwrap_err(),
            CanonError::Truncated
        );
        assert_eq!(
            Reader::open_with_magic(&data, CHECKPOINT_MAGIC, "t.v1", 1024).unwrap_err(),
            CanonError::Magic
        );
        // missing tag 2 (asking for 3 first) = out of order / missing
        let mut r = Reader::open(&data, "t.v1", 1024).unwrap();
        assert_eq!(r.u32(3).unwrap_err(), CanonError::UnexpectedTag);
        // unknown tag
        let mut r = Reader::open(&data, "t.v1", 1024).unwrap();
        assert_eq!(r.field(99).unwrap_err(), CanonError::UnexpectedTag);
        // wrong width
        let mut r = Reader::open(&data, "t.v1", 1024).unwrap();
        assert_eq!(r.u32(2).unwrap_err(), CanonError::Length);
        // trailing bytes
        let mut r = Reader::open(&data, "t.v1", 1024).unwrap();
        r.u8(2).unwrap();
        assert_eq!(r.finish().unwrap_err(), CanonError::Trailing);
        // field running past the end
        let mut trunc = data.clone();
        trunc.truncate(data.len() - 1);
        let mut r = Reader::open(&trunc, "t.v1", 1024).unwrap();
        r.u8(2).unwrap();
        r.u32(3).unwrap();
        r.u64(4).unwrap();
        r.i64(5).unwrap();
        r.uuid(6).unwrap();
        r.str(7, 10).unwrap();
        assert_eq!(r.field(8).unwrap_err(), CanonError::Truncated);
        // header-only length bytes missing
        let mut r = Reader {
            data: &[2, 0, 0],
            pos: 0,
        };
        assert_eq!(r.field(2).unwrap_err(), CanonError::Truncated);
        // end of data where a field is expected
        let mut r = Reader { data: &[], pos: 0 };
        assert_eq!(r.field(2).unwrap_err(), CanonError::UnexpectedTag);
        // string limits and UTF-8
        let mut w = Writer::new("s");
        w.bytes(2, &[0xff]).str(3, "abc");
        let v = w.into_vec();
        let mut r = Reader::open(&v, "s", 100).unwrap();
        assert_eq!(r.str(2, 10).unwrap_err(), CanonError::Value);
        let mut r = Reader::open(&v, "s", 100).unwrap();
        r.field(2).unwrap();
        assert_eq!(r.str(3, 2).unwrap_err(), CanonError::Length);
    }
}

/// Slow tier (spec 04 Tests): every canon decoder over random bytes and over mutated valid records never panics.
#[cfg(test)]
mod slow {
    use proptest::prelude::*;

    use crate::kdf::Argon2Params;
    use crate::material::{SecretMaterial, TotpAlgorithm, TotpConfig};
    use crate::records::decode_checkpoint;
    use crate::secret::SecretBytes;

    /// Valid encodings of every record type the decoders accept.
    fn valid() -> Vec<Vec<u8>> {
        let params = Argon2Params {
            m_kib: 8,
            t_cost: 1,
            p_cost: 1,
            salt: vec![7; 32],
        };
        let web = SecretMaterial::WebLogin {
            username: "alice".into(),
            password: "password-1".into(),
            totp: Some(TotpConfig {
                seed: SecretBytes::from(&b"12345678901234567890"[..]),
                algorithm: TotpAlgorithm::Sha256,
                digits: 8,
                period_s: 30,
            }),
        };
        let oauth = SecretMaterial::OAuth2Refresh {
            client_id: "client".into(),
            client_secret: Some("secret".into()),
            refresh_token: "refresh".into(),
            access_token: None,
            access_expires_at_ms: Some(5),
        };
        let mut ckpt = crate::canon::Writer::with_magic(
            crate::canon::CHECKPOINT_MAGIC,
            "tijori.checkpoint.v1",
        );
        ckpt.uuid(2, &uuid::Uuid::from_bytes([1; 16]))
            .u64(3, 9)
            .bytes(4, &[2; 32])
            .bytes(5, &[3; 32])
            .i64(6, 4)
            .bytes(7, &[5; 32])
            .bytes(8, &[6; 64]);
        vec![
            params.encode(),
            web.encode().unwrap().to_vec(),
            oauth.encode().unwrap().to_vec(),
            ckpt.into_vec(),
        ]
    }

    fn decode_all(bytes: &[u8]) {
        let _ = Argon2Params::decode(bytes);
        let _ = SecretMaterial::decode(bytes);
        let _ = decode_checkpoint(bytes);
        let _ = crate::records::checkpoint_counter(bytes);
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 20_000, ..ProptestConfig::default() })]

        #[test]
        fn canon_decoders_never_panic_on_random_bytes(bytes in prop::collection::vec(any::<u8>(), 0..512)) {
            decode_all(&bytes);
            // The same bytes behind a valid header, so the field parser is reached.
            let mut framed = b"TJRI\x01".to_vec();
            framed.extend_from_slice(&bytes);
            decode_all(&framed);
        }

        #[test]
        fn canon_decoders_never_panic_on_mutated_records(
            which in 0usize..4,
            flips in prop::collection::vec((any::<usize>(), any::<u8>()), 0..8),
            cut in any::<usize>(),
        ) {
            let mut v = valid()[which].clone();
            for (pos, x) in flips {
                let n = v.len();
                v[pos % n] ^= x;
            }
            v.truncate(cut % (v.len() + 1));
            decode_all(&v);
        }
    }

    #[test]
    fn valid_records_decode() {
        let v = valid();
        assert!(Argon2Params::decode(&v[0]).is_ok());
        assert!(SecretMaterial::decode(&v[1]).is_ok());
        assert!(SecretMaterial::decode(&v[2]).is_ok());
        assert!(decode_checkpoint(&v[3]).is_ok());
    }
}
