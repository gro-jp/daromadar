//! HTTP plumbing shared by every route group: the Host guard, security headers, request tracing, error answers
//! and request parsing (spec 09 §2, §4.1, §7.1).

pub(crate) mod errors;
pub(crate) mod extract;
pub(crate) mod headers;
pub(crate) mod host_guard;
pub(crate) mod trace;
