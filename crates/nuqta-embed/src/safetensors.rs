//! nuqta's own safetensors reader (spec 02 §20.2; the `safetensors` crate is not a dependency): an 8-byte
//! little-endian header length `n`, a JSON header of `n` bytes mapping tensor names to
//! `{"dtype", "shape", "data_offsets": [start, end]}` (plus an optional `"__metadata__"` object), then the raw
//! little-endian tensor data; offsets are relative to the end of the header and the data must end exactly at the end
//! of the buffer. Dtypes `F32` and `F16` are supported; anything else → `Load`.

use std::collections::BTreeMap;

use half::f16;
use nuqta_core::EmbedError;

/// A supported element type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dtype {
    /// IEEE binary32.
    F32,
    /// IEEE binary16.
    F16,
}

impl Dtype {
    /// Bytes per element.
    #[must_use]
    pub fn size(self) -> usize {
        match self {
            Self::F32 => 4,
            Self::F16 => 2,
        }
    }

    /// The header name.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::F32 => "F32",
            Self::F16 => "F16",
        }
    }
}

/// Where one tensor lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TensorInfo {
    /// Element type.
    pub dtype: Dtype,
    /// Shape.
    pub shape: Vec<usize>,
    /// Data range, relative to the start of the data section.
    pub start: usize,
    /// End of the data range (exclusive).
    pub end: usize,
}

/// A parsed safetensors buffer.
#[derive(Debug)]
pub struct SafeTensors<'a> {
    data: &'a [u8],
    tensors: BTreeMap<String, TensorInfo>,
}

/// Largest accepted header (the reference implementation's limit is 100,000,000 bytes).
pub const MAX_HEADER: usize = 100_000_000;

fn load(msg: &str) -> EmbedError {
    EmbedError::Load(format!("safetensors: {msg}"))
}

fn usize_of(v: &serde_json::Value) -> Option<usize> {
    v.as_u64().and_then(|n| usize::try_from(n).ok())
}

impl<'a> SafeTensors<'a> {
    /// Parses and validates `bytes`.
    ///
    /// # Errors
    ///
    /// `Load` for a truncated buffer, a bad header, an unsupported dtype or inconsistent offsets.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, EmbedError> {
        let len_bytes: [u8; 8] = bytes
            .get(..8)
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| load("truncated"))?;
        let n =
            usize::try_from(u64::from_le_bytes(len_bytes)).map_err(|_| load("header too large"))?;
        if n > MAX_HEADER {
            return Err(load("header too large"));
        }
        let header = bytes
            .get(8..8 + n)
            .ok_or_else(|| load("truncated header"))?;
        let data = &bytes[8 + n..];
        let json: serde_json::Value =
            serde_json::from_slice(header).map_err(|_| load("bad header"))?;
        let obj = json.as_object().ok_or_else(|| load("bad header"))?;
        let mut tensors = BTreeMap::new();
        let mut ranges = Vec::new();
        for (name, v) in obj {
            if name == "__metadata__" {
                continue;
            }
            let dtype = match v.get("dtype").and_then(serde_json::Value::as_str) {
                Some("F32") => Dtype::F32,
                Some("F16") => Dtype::F16,
                Some(_) => return Err(load("unsupported dtype")),
                None => return Err(load("bad header")),
            };
            let shape: Vec<usize> = v
                .get("shape")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| load("bad header"))?
                .iter()
                .map(usize_of)
                .collect::<Option<_>>()
                .ok_or_else(|| load("bad header"))?;
            let offs = v
                .get("data_offsets")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| load("bad header"))?;
            let (Some(start), Some(end)) = (
                offs.first().and_then(usize_of),
                offs.get(1).and_then(usize_of),
            ) else {
                return Err(load("bad header"));
            };
            let elems = shape
                .iter()
                .try_fold(1usize, |a, d| a.checked_mul(*d))
                .ok_or_else(|| load("bad offsets"))?;
            let want = elems
                .checked_mul(dtype.size())
                .ok_or_else(|| load("bad offsets"))?;
            if offs.len() != 2 || start > end || end - start != want {
                return Err(load("bad offsets"));
            }
            ranges.push((start, end));
            tensors.insert(
                name.clone(),
                TensorInfo {
                    dtype,
                    shape,
                    start,
                    end,
                },
            );
        }
        ranges.sort_unstable();
        let mut cursor = 0usize;
        for (s, e) in ranges {
            if s != cursor {
                return Err(load("bad offsets"));
            }
            cursor = e;
        }
        if cursor != data.len() {
            return Err(load("bad offsets"));
        }
        Ok(Self { data, tensors })
    }

    /// Tensor names, sorted.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.tensors.keys().map(String::as_str)
    }

    /// The info of `name`.
    #[must_use]
    pub fn info(&self, name: &str) -> Option<&TensorInfo> {
        self.tensors.get(name)
    }

    /// The tensor `name` as f32 values (F16 widened), with its shape.
    ///
    /// # Errors
    ///
    /// `Load("…missing tensor")`, `Load("…non-finite")`.
    pub fn tensor_f32(&self, name: &str) -> Result<(Vec<usize>, Vec<f32>), EmbedError> {
        let t = self
            .tensors
            .get(name)
            .ok_or_else(|| load("missing tensor"))?;
        let raw = &self.data[t.start..t.end];
        let values: Vec<f32> = match t.dtype {
            Dtype::F32 => raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect(),
            Dtype::F16 => raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| f16::from_le_bytes(*c).to_f32())
                .collect(),
        };
        if values.iter().any(|v| !v.is_finite()) {
            return Err(load("non-finite"));
        }
        Ok((t.shape.clone(), values))
    }
}

/// Writes a safetensors buffer (fixtures and tests): tensors in the given order, contiguous.
#[must_use]
pub fn write(tensors: &[(&str, Dtype, Vec<usize>, Vec<f32>)]) -> Vec<u8> {
    let mut header = serde_json::Map::new();
    let mut data = Vec::new();
    for (name, dtype, shape, values) in tensors {
        let start = data.len();
        for v in values {
            match dtype {
                Dtype::F32 => data.extend_from_slice(&v.to_le_bytes()),
                Dtype::F16 => data.extend_from_slice(&f16::from_f32(*v).to_le_bytes()),
            }
        }
        header.insert(
            (*name).to_owned(),
            serde_json::json!({ "dtype": dtype.name(), "shape": shape, "data_offsets": [start, data.len()] }),
        );
    }
    let h = serde_json::Value::Object(header).to_string().into_bytes();
    let mut out = Vec::with_capacity(8 + h.len() + data.len());
    out.extend_from_slice(&u64::try_from(h.len()).unwrap_or(0).to_le_bytes());
    out.extend_from_slice(&h);
    out.extend_from_slice(&data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        write(&[
            (
                "emb",
                Dtype::F32,
                vec![2, 3],
                vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0],
            ),
            ("half", Dtype::F16, vec![2], vec![0.5, -1.0]),
        ])
    }

    fn err(b: &[u8]) -> String {
        match SafeTensors::parse(b) {
            Err(EmbedError::Load(m)) => m,
            other => panic!("expected Load, got {other:?}"),
        }
    }

    #[test]
    fn valid_file_roundtrips() {
        let b = sample();
        let st = SafeTensors::parse(&b).unwrap();
        assert_eq!(st.names().collect::<Vec<_>>(), vec!["emb", "half"]);
        assert_eq!(
            st.tensor_f32("emb").unwrap(),
            (vec![2, 3], vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0])
        );
        assert_eq!(st.tensor_f32("half").unwrap(), (vec![2], vec![0.5, -1.0]));
        assert_eq!(st.info("half").unwrap().dtype, Dtype::F16);
        assert!(err_of(st.tensor_f32("none")).contains("missing tensor"));
        assert_eq!(Dtype::F16.size(), 2);
    }

    fn err_of<T: std::fmt::Debug>(r: Result<T, EmbedError>) -> String {
        match r {
            Err(EmbedError::Load(m)) => m,
            other => panic!("expected Load, got {other:?}"),
        }
    }

    fn with_header(h: &str, data: &[u8]) -> Vec<u8> {
        let mut out = u64::try_from(h.len()).unwrap().to_le_bytes().to_vec();
        out.extend_from_slice(h.as_bytes());
        out.extend_from_slice(data);
        out
    }

    #[test]
    fn metadata_is_ignored() {
        let b = with_header(
            r#"{"__metadata__":{"format":"pt"},"a":{"dtype":"F32","shape":[1],"data_offsets":[0,4]}}"#,
            &1.0f32.to_le_bytes(),
        );
        assert_eq!(
            SafeTensors::parse(&b).unwrap().tensor_f32("a").unwrap().1,
            vec![1.0]
        );
    }

    #[test]
    fn truncated_and_bad_headers() {
        let b = sample();
        assert!(err(&b[..4]).contains("truncated"));
        assert!(err(&b[..20]).contains("truncated header"));
        assert!(err(&b[..b.len() - 1]).contains("bad offsets"));
        let mut huge = b.clone();
        huge[..8].copy_from_slice(&(200_000_000u64).to_le_bytes());
        assert!(err(&huge).contains("header too large"));
        assert!(err(&with_header("not json", &[])).contains("bad header"));
        assert!(err(&with_header("[1]", &[])).contains("bad header"));
        assert!(
            err(&with_header(
                r#"{"a":{"shape":[1],"data_offsets":[0,4]}}"#,
                &[0; 4]
            ))
            .contains("bad header")
        );
        assert!(
            err(&with_header(
                r#"{"a":{"dtype":"F32","data_offsets":[0,4]}}"#,
                &[0; 4]
            ))
            .contains("bad header")
        );
        assert!(
            err(&with_header(
                r#"{"a":{"dtype":"F32","shape":[-1],"data_offsets":[0,4]}}"#,
                &[0; 4]
            ))
            .contains("bad header")
        );
        assert!(
            err(&with_header(
                r#"{"a":{"dtype":"F32","shape":[1]}}"#,
                &[0; 4]
            ))
            .contains("bad header")
        );
        assert!(
            err(&with_header(
                r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[0]}}"#,
                &[0; 4]
            ))
            .contains("bad header")
        );
        assert!(
            err(&with_header(
                r#"{"a":{"dtype":"F32","shape":[2],"data_offsets":[0,4]}}"#,
                &[0; 4]
            ))
            .contains("bad offsets")
        );
        assert!(
            err(&with_header(
                r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[4,8]}}"#,
                &[0; 8]
            ))
            .contains("bad offsets")
        );
        assert!(
            err(&with_header(
                r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[0,4,8]}}"#,
                &[0; 4]
            ))
            .contains("bad offsets")
        );
    }

    #[test]
    fn unsupported_dtype_and_non_finite() {
        assert!(
            err(&with_header(
                r#"{"a":{"dtype":"BF16","shape":[1],"data_offsets":[0,2]}}"#,
                &[0; 2]
            ))
            .contains("unsupported dtype")
        );
        let b = with_header(
            r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[0,4]}}"#,
            &f32::NAN.to_le_bytes(),
        );
        assert!(err_of(SafeTensors::parse(&b).unwrap().tensor_f32("a")).contains("non-finite"));
    }
}
