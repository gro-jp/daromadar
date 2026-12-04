//! Authentication (spec 09 §3). At milestone M2 only the `/api/v1` bearer path exists: the local API token
//! ([`token`]) and the layer that turns it into a [`crate::Caller`] ([`layer`]). Console login, sessions, CSRF and
//! re-authentication arrive with `m7-console`.

pub mod layer;
pub mod token;
