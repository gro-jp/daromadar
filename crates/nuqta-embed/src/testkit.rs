//! Test support (feature `testkit`, spec 02 §20.4): an in-memory [`ModelCache`] and a map-backed [`Fetcher`].
//! Only dev edges enable the feature (spec 00 R8). Nothing here touches the network or the file system.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use nuqta_core::EmbedError;

use crate::fetch::{Fetcher, ModelCache};

type Key = (String, String, String);

/// An in-memory model cache that counts writes.
#[derive(Debug, Default)]
pub struct MemModelCache {
    files: Mutex<BTreeMap<Key, Vec<u8>>>,
    writes: Mutex<u64>,
}

impl MemModelCache {
    /// An empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of `write_atomic` calls.
    #[must_use]
    pub fn writes(&self) -> u64 {
        *self.writes.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ModelCache for MemModelCache {
    fn read(
        &self,
        model_id: &str,
        revision: &str,
        path: &str,
    ) -> Result<Option<Vec<u8>>, EmbedError> {
        let key = (model_id.to_owned(), revision.to_owned(), path.to_owned());
        Ok(self
            .files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .cloned())
    }

    fn write_atomic(
        &self,
        model_id: &str,
        revision: &str,
        path: &str,
        bytes: &[u8],
    ) -> Result<(), EmbedError> {
        let key = (model_id.to_owned(), revision.to_owned(), path.to_owned());
        self.files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, bytes.to_vec());
        *self.writes.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Ok(())
    }
}

/// A fetcher serving fixed bodies by URL, enforcing `max_bytes` like a real client, and recording calls.
#[derive(Debug)]
pub struct MapFetcher {
    bodies: BTreeMap<String, Vec<u8>>,
    calls: Mutex<Vec<(String, u64)>>,
    enforce_limit: bool,
}

impl MapFetcher {
    /// A fetcher serving `bodies`.
    #[must_use]
    pub fn new(bodies: impl IntoIterator<Item = (String, Vec<u8>)>) -> Self {
        Self {
            bodies: bodies.into_iter().collect(),
            calls: Mutex::new(Vec::new()),
            enforce_limit: true,
        }
    }

    /// The same fetcher, but returning bodies above `max_bytes` too (a misbehaving client).
    #[must_use]
    pub fn without_limit(mut self) -> Self {
        self.enforce_limit = false;
        self
    }

    /// `(url, max_bytes)` of every call so far.
    #[must_use]
    pub fn calls(&self) -> Vec<(String, u64)> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait::async_trait]
impl Fetcher for MapFetcher {
    async fn get(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>, EmbedError> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((url.to_owned(), max_bytes));
        let body = self
            .bodies
            .get(url)
            .ok_or_else(|| EmbedError::Fetch("status 404".into()))?;
        if self.enforce_limit && u64::try_from(body.len()).unwrap_or(u64::MAX) > max_bytes {
            return Err(EmbedError::Fetch("body exceeds the size limit".into()));
        }
        Ok(body.clone())
    }
}
