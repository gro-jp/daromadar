//! Authentication-row digests and the `auth_mac` envelope (spec 00 §15.7, spec 13 §6.11, spec 14 INV-22).
//!
//! `api_tokens`, `console_sessions` and `console_credentials` carry `auth_mac =
//! HMAC-SHA256(K_auth, auth_mac_input(table, row_digest))`, where `K_auth` is the key in
//! `<data>/auth-mac.key`. A database writer without `<data>/` can then neither insert nor edit a
//! row that authenticates. This module is the one implementation of the three row digests and of
//! the MAC input, so the daemon's `AuthStore` adapter (which holds `K_auth` and verifies), the
//! control-store contract cases and the PostgreSQL tests compute the same bytes.
//!
//! No HMAC is computed here: this crate has no `hmac` dependency and never holds `K_auth`.
//!
//! ```
//! use daromadar_types::auth_mac::{api_token_digest, auth_mac_input, ApiTokenFields, AuthTable};
//! use daromadar_types::{ActorId, ApiTokenId, WorkspaceId};
//! use uuid::Uuid;
//!
//! let scopes = ["owner".to_owned()];
//! let row = ApiTokenFields {
//!     token_id: ApiTokenId::from_uuid(Uuid::from_u128(1)),
//!     workspace_id: WorkspaceId::from_uuid(Uuid::from_u128(2)),
//!     actor_id: ActorId::from_uuid(Uuid::from_u128(3)),
//!     role: "owner",
//!     kind: "local_cli",
//!     token_hash: &[7; 32],
//!     scopes: &scopes,
//!     created_at_ms: 1_767_225_600_000,
//!     expires_at_ms: None,
//! };
//! let digest = api_token_digest(&row);
//! let input = auth_mac_input(AuthTable::ApiTokens, &digest);   // the daemon HMACs these bytes
//! assert_eq!(&input[..4], b"DRCN");
//! // Any MAC'd field changes the digest, so a copied or edited row no longer verifies.
//! assert_ne!(api_token_digest(&ApiTokenFields { role: "viewer", ..row }), digest);
//! ```

use crate::canon;
use crate::{ActorId, ApiTokenId, CredentialId, SessionId, WorkspaceId};

/// Canon domain of the MAC envelope (`1 Str table`, `2 Digest row_digest`).
pub const AUTH_MAC_DOMAIN: &str = "daromadar.auth-mac.v1";
/// Canon domain of the `api_tokens` row digest.
pub const API_TOKEN_DOMAIN: &str = "daromadar.api-token.v1";
/// Canon domain of the `console_sessions` row digest.
pub const CONSOLE_SESSION_DOMAIN: &str = "daromadar.console-session.v1";
/// Canon domain of the `console_credentials` row digest.
pub const CONSOLE_CREDENTIAL_DOMAIN: &str = "daromadar.console-credential.v1";

string_enum! {
    /// A table whose rows carry an `auth_mac`. `as_str()` is the `Str` of envelope tag 1.
    pub enum AuthTable {
        /// `daromadar.api_tokens`.
        ApiTokens => "api_tokens",
        /// `daromadar.console_sessions`.
        ConsoleSessions => "console_sessions",
        /// `daromadar.console_credentials`.
        ConsoleCredentials => "console_credentials",
    }
}

/// The MAC'd fields of an `api_tokens` row, in spec 13 §6.11's tag order.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ApiTokenFields<'a> {
    /// Tag 1, `Uuid`.
    pub token_id: ApiTokenId,
    /// Tag 2, `Uuid`.
    pub workspace_id: WorkspaceId,
    /// Tag 3, `Uuid`.
    pub actor_id: ActorId,
    /// Tag 4, `Str`: the actor's `actors.role` at write time (`owner`).
    pub role: &'a str,
    /// Tag 5, `Str`: `api_tokens.kind` (`local_cli`, `device`).
    pub kind: &'a str,
    /// Tag 6, `Digest`: `api_tokens.token_hash`.
    pub token_hash: &'a [u8; 32],
    /// Tag 7, `Set<Str>`: `api_tokens.scopes`, in any order (the encoding sorts them).
    pub scopes: &'a [String],
    /// Tag 8, `I64`.
    pub created_at_ms: i64,
    /// Tag 9, `I64`, omitted when `None`.
    pub expires_at_ms: Option<i64>,
}

/// The MAC'd fields of a `console_sessions` row, in spec 13 §6.11's tag order.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ConsoleSessionFields<'a> {
    /// Tag 1, `Uuid`.
    pub session_id: SessionId,
    /// Tag 2, `Uuid`.
    pub workspace_id: WorkspaceId,
    /// Tag 3, `Uuid`.
    pub actor_id: ActorId,
    /// Tag 4, `Str`: the actor's role at write time.
    pub role: &'a str,
    /// Tag 5, `Digest`: `console_sessions.token_hash`.
    pub token_hash: &'a [u8; 32],
    /// Tag 6, `I64`.
    pub created_at_ms: i64,
    /// Tag 7, `I64`.
    pub expires_at_ms: i64,
    /// Tag 8, `I64`, omitted when `None`.
    pub reauth_at_ms: Option<i64>,
}

/// The MAC'd fields of a `console_credentials` row, in spec 13 §6.11's tag order.
#[derive(Copy, Clone, PartialEq, Eq)]
pub struct ConsoleCredentialFields<'a> {
    /// Tag 1, `Uuid`.
    pub credential_id: CredentialId,
    /// Tag 2, `Uuid`.
    pub workspace_id: WorkspaceId,
    /// Tag 3, `Uuid`.
    pub actor_id: ActorId,
    /// Tag 4, `Str`: the actor's role at write time.
    pub role: &'a str,
    /// Tag 5, `Str`.
    pub login_name: &'a str,
    /// The stored PHC string. Tag 6 is its SHA-256 (`Digest`), never the string itself.
    pub phc: &'a str,
    /// Tag 7, `I64`.
    pub updated_at_ms: i64,
}

impl std::fmt::Debug for ConsoleCredentialFields<'_> {
    /// Leaves the password hash out.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsoleCredentialFields")
            .field("credential_id", &self.credential_id)
            .field("workspace_id", &self.workspace_id)
            .field("actor_id", &self.actor_id)
            .field("role", &self.role)
            .field("login_name", &self.login_name)
            .field("phc", &"<omitted>")
            .field("updated_at_ms", &self.updated_at_ms)
            .finish()
    }
}

/// The row digest of an `api_tokens` row (domain [`API_TOKEN_DOMAIN`]).
pub fn api_token_digest(f: &ApiTokenFields<'_>) -> [u8; 32] {
    canon::sha256(&api_token_bytes(f))
}

/// The row digest of a `console_sessions` row (domain [`CONSOLE_SESSION_DOMAIN`]).
pub fn console_session_digest(f: &ConsoleSessionFields<'_>) -> [u8; 32] {
    canon::sha256(&console_session_bytes(f))
}

/// The row digest of a `console_credentials` row (domain [`CONSOLE_CREDENTIAL_DOMAIN`]); field
/// 6 is the SHA-256 of `phc`.
pub fn console_credential_digest(f: &ConsoleCredentialFields<'_>) -> [u8; 32] {
    canon::sha256(&console_credential_bytes(f))
}

/// The canon bytes the HMAC covers: domain [`AUTH_MAC_DOMAIN`], tag 1 `Str` table name, tag 2
/// `Digest` row digest.
pub fn auth_mac_input(table: AuthTable, row_digest: &[u8; 32]) -> Vec<u8> {
    let mut row = Row::new(AUTH_MAC_DOMAIN);
    row.field(1, table.as_str().as_bytes());
    row.field(2, row_digest);
    row.finish()
}

fn api_token_bytes(f: &ApiTokenFields<'_>) -> Vec<u8> {
    let mut row = Row::new(API_TOKEN_DOMAIN);
    row.field(1, f.token_id.as_uuid().as_bytes());
    row.field(2, f.workspace_id.as_uuid().as_bytes());
    row.field(3, f.actor_id.as_uuid().as_bytes());
    row.field(4, f.role.as_bytes());
    row.field(5, f.kind.as_bytes());
    row.field(6, f.token_hash);
    row.field(7, &str_set(f.scopes));
    row.field(8, &f.created_at_ms.to_be_bytes());
    if let Some(expires) = f.expires_at_ms {
        row.field(9, &expires.to_be_bytes());
    }
    row.finish()
}

fn console_session_bytes(f: &ConsoleSessionFields<'_>) -> Vec<u8> {
    let mut row = Row::new(CONSOLE_SESSION_DOMAIN);
    row.field(1, f.session_id.as_uuid().as_bytes());
    row.field(2, f.workspace_id.as_uuid().as_bytes());
    row.field(3, f.actor_id.as_uuid().as_bytes());
    row.field(4, f.role.as_bytes());
    row.field(5, f.token_hash);
    row.field(6, &f.created_at_ms.to_be_bytes());
    row.field(7, &f.expires_at_ms.to_be_bytes());
    if let Some(reauth) = f.reauth_at_ms {
        row.field(8, &reauth.to_be_bytes());
    }
    row.finish()
}

fn console_credential_bytes(f: &ConsoleCredentialFields<'_>) -> Vec<u8> {
    let mut row = Row::new(CONSOLE_CREDENTIAL_DOMAIN);
    row.field(1, f.credential_id.as_uuid().as_bytes());
    row.field(2, f.workspace_id.as_uuid().as_bytes());
    row.field(3, f.actor_id.as_uuid().as_bytes());
    row.field(4, f.role.as_bytes());
    row.field(5, f.login_name.as_bytes());
    row.field(6, &canon::sha256(f.phc.as_bytes()));
    row.field(7, &f.updated_at_ms.to_be_bytes());
    row.finish()
}

/// A canon `Set<Str>` value: `count:u32be`, then each element as `len:u32be bytes`, sorted by its
/// bytes. For a valid row (distinct scopes) this is exactly what `canon::Value::Set` writes; a
/// duplicated scope is kept rather than refused, so it changes the digest and the row no longer
/// verifies, and the digest functions stay total.
fn str_set(items: &[String]) -> Vec<u8> {
    let mut elems: Vec<&[u8]> = items.iter().map(|s| s.as_bytes()).collect();
    elems.sort_unstable();
    let mut out = Vec::new();
    push_len(&mut out, elems.len());
    for elem in elems {
        push_len(&mut out, elem.len());
        out.extend_from_slice(elem);
    }
    out
}

/// Appends a `u32be` length. Row fields are far below 4 GiB; the saturation only avoids a panic
/// path.
fn push_len(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_be_bytes());
}

/// One canon encoding built from canon's infallible pieces.
///
/// The digests have no error case (spec 00 §15.7 returns `[u8; 32]`): the domains are valid
/// constants and the tags increase, and the 16 MiB limit of `canon::Encoder` is not applied, so a
/// row with an oversized field still gets a distinct digest (it then verifies against nothing the
/// daemon wrote). For every row within the limit the bytes equal `canon::Encoder`'s output, which
/// the tests check.
struct Row {
    buf: Vec<u8>,
}

impl Row {
    fn new(domain: &str) -> Self {
        Self {
            buf: canon::record_start(domain),
        }
    }

    fn field(&mut self, tag: u8, value: &[u8]) {
        canon::push_field(&mut self.buf, tag, value);
    }

    fn finish(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(canon::MAGIC.len() + 1 + self.buf.len());
        out.extend_from_slice(&canon::MAGIC);
        out.push(canon::VERSION);
        out.extend_from_slice(&self.buf);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canon::{Encoder, Value};
    use uuid::Uuid;

    /// Reads `testdata/auth_mac/<name>.hex`: the complete encoding and its `# sha256` line.
    fn vector(name: &str) -> (Vec<u8>, [u8; 32]) {
        let path = format!(
            "{}/testdata/auth_mac/{name}.hex",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        let mut hex = String::new();
        let mut sha = None;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("# sha256 ") {
                sha = crate::hex::decode_lower::<32>(rest.trim());
            } else if !line.starts_with('#') {
                hex.push_str(line.trim());
            }
        }
        let hex = hex.to_ascii_lowercase();
        let bytes = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        (bytes, sha.unwrap())
    }

    fn uuid(text: &str) -> Uuid {
        text.parse().unwrap()
    }

    const WS: &str = "0190f3a2-7b1c-7def-8000-0000000000a1";
    const ACTOR: &str = "0190f3a2-7b1c-7def-8000-0000000000a2";
    const PHC: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2hoYXNoaGFzaGhhc2g";

    fn counting(from: u8) -> [u8; 32] {
        std::array::from_fn(|i| from + u8::try_from(i).unwrap())
    }

    fn scopes() -> Vec<String> {
        ["runs:write", "approvals:decide", "runs:read"]
            .map(String::from)
            .to_vec()
    }

    fn token<'a>(hash: &'a [u8; 32], scopes: &'a [String]) -> ApiTokenFields<'a> {
        ApiTokenFields {
            token_id: ApiTokenId::from_uuid(uuid("0190f3a2-7b1c-7def-8000-0000000000b1")),
            workspace_id: WorkspaceId::from_uuid(uuid(WS)),
            actor_id: ActorId::from_uuid(uuid(ACTOR)),
            role: "owner",
            kind: "device",
            token_hash: hash,
            scopes,
            created_at_ms: 1_767_225_600_000,
            expires_at_ms: Some(1_769_817_600_000),
        }
    }

    fn session(hash: &[u8; 32], reauth_at_ms: Option<i64>) -> ConsoleSessionFields<'_> {
        ConsoleSessionFields {
            session_id: SessionId::from_uuid(uuid("0190f3a2-7b1c-7def-8000-0000000000c1")),
            workspace_id: WorkspaceId::from_uuid(uuid(WS)),
            actor_id: ActorId::from_uuid(uuid(ACTOR)),
            role: "owner",
            token_hash: hash,
            created_at_ms: 1_767_225_600_000,
            expires_at_ms: 1_767_268_800_000,
            reauth_at_ms,
        }
    }

    fn credential() -> ConsoleCredentialFields<'static> {
        ConsoleCredentialFields {
            credential_id: CredentialId::from_uuid(uuid("0190f3a2-7b1c-7def-8000-0000000000d1")),
            workspace_id: WorkspaceId::from_uuid(uuid(WS)),
            actor_id: ActorId::from_uuid(uuid(ACTOR)),
            role: "owner",
            login_name: "owner",
            phc: PHC,
            updated_at_ms: 1_767_225_600_000,
        }
    }

    /// spec 13 Tests `auth_row_digest_vectors`: one fixed row per domain (the session with and
    /// without `reauth_at_ms`) and the envelope, byte-exact against vectors computed outside Rust.
    #[test]
    fn auth_row_digest_vectors() {
        let (hash, scopes) = (counting(0), scopes());
        let row = token(&hash, &scopes);
        let (bytes, sha) = vector("api_token");
        assert_eq!(api_token_bytes(&row), bytes);
        assert_eq!(api_token_digest(&row), sha);

        let session_hash = counting(32);
        let (bytes, sha) = vector("console_session");
        assert_eq!(console_session_bytes(&session(&session_hash, None)), bytes);
        assert_eq!(console_session_digest(&session(&session_hash, None)), sha);
        let (bytes, sha) = vector("console_session_reauth");
        let reauth = session(&session_hash, Some(1_767_225_900_000));
        assert_eq!(console_session_bytes(&reauth), bytes);
        assert_eq!(console_session_digest(&reauth), sha);

        let (bytes, sha) = vector("console_credential");
        assert_eq!(console_credential_bytes(&credential()), bytes);
        assert_eq!(console_credential_digest(&credential()), sha);

        let (bytes, sha) = vector("auth_mac_input");
        let input = auth_mac_input(AuthTable::ApiTokens, &api_token_digest(&row));
        assert_eq!(input, bytes);
        assert_eq!(canon::sha256(&input), sha);
    }

    /// For rows within canon's limits the hand-built bytes equal `canon::Encoder`'s output.
    #[test]
    fn bytes_equal_the_canon_encoder() {
        let (hash, scopes) = (counting(0), scopes());
        let row = token(&hash, &scopes);
        let set = scopes.iter().map(|s| Value::Str(s)).collect();
        let mut e = Encoder::new(API_TOKEN_DOMAIN).unwrap();
        e.field(1, Value::Uuid(row.token_id.as_uuid()))
            .unwrap()
            .field(2, Value::Uuid(row.workspace_id.as_uuid()))
            .unwrap()
            .field(3, Value::Uuid(row.actor_id.as_uuid()))
            .unwrap()
            .field(4, Value::Str(row.role))
            .unwrap()
            .field(5, Value::Str(row.kind))
            .unwrap()
            .field(6, Value::Digest(row.token_hash))
            .unwrap()
            .field(7, Value::Set(set))
            .unwrap()
            .field(8, Value::I64(row.created_at_ms))
            .unwrap()
            .opt_field(9, row.expires_at_ms.map(Value::I64))
            .unwrap();
        assert_eq!(api_token_bytes(&row), e.finish());

        let no_expiry = ApiTokenFields {
            expires_at_ms: None,
            ..row
        };
        let decoded = canon::decode(&api_token_bytes(&no_expiry)).unwrap();
        assert_eq!(decoded.domain, API_TOKEN_DOMAIN);
        assert_eq!(decoded.field(9), None);

        let session_hash = counting(32);
        let s = session(&session_hash, None);
        let mut e = Encoder::new(CONSOLE_SESSION_DOMAIN).unwrap();
        e.field(1, Value::Uuid(s.session_id.as_uuid()))
            .unwrap()
            .field(2, Value::Uuid(s.workspace_id.as_uuid()))
            .unwrap()
            .field(3, Value::Uuid(s.actor_id.as_uuid()))
            .unwrap()
            .field(4, Value::Str(s.role))
            .unwrap()
            .field(5, Value::Digest(s.token_hash))
            .unwrap()
            .field(6, Value::I64(s.created_at_ms))
            .unwrap()
            .field(7, Value::I64(s.expires_at_ms))
            .unwrap()
            .opt_field(8, None)
            .unwrap();
        assert_eq!(console_session_bytes(&s), e.finish());

        let c = credential();
        let phc_digest = canon::sha256(PHC.as_bytes());
        let mut e = Encoder::new(CONSOLE_CREDENTIAL_DOMAIN).unwrap();
        e.field(1, Value::Uuid(c.credential_id.as_uuid()))
            .unwrap()
            .field(2, Value::Uuid(c.workspace_id.as_uuid()))
            .unwrap()
            .field(3, Value::Uuid(c.actor_id.as_uuid()))
            .unwrap()
            .field(4, Value::Str(c.role))
            .unwrap()
            .field(5, Value::Str(c.login_name))
            .unwrap()
            .field(6, Value::Digest(&phc_digest))
            .unwrap()
            .field(7, Value::I64(c.updated_at_ms))
            .unwrap();
        assert_eq!(console_credential_bytes(&c), e.finish());

        let digest = [5u8; 32];
        for table in AuthTable::ALL {
            let mut e = Encoder::new(AUTH_MAC_DOMAIN).unwrap();
            e.field(1, Value::Str(table.as_str()))
                .unwrap()
                .field(2, Value::Digest(&digest))
                .unwrap();
            assert_eq!(auth_mac_input(*table, &digest), e.finish());
        }
    }

    /// Every MAC'd field is bound: changing one changes the digest (a forged, edited or copied
    /// row no longer verifies, spec 11 §3.4's auth-row case).
    #[test]
    fn every_field_is_bound() {
        let (hash, scopes) = (counting(0), scopes());
        let base = token(&hash, &scopes);
        let d = api_token_digest(&base);
        let other_hash = counting(1);
        let fewer = vec!["runs:read".to_owned()];
        let id = |n: u128| Uuid::from_u128(n);
        for changed in [
            ApiTokenFields {
                token_id: ApiTokenId::from_uuid(id(9)),
                ..base
            },
            ApiTokenFields {
                workspace_id: WorkspaceId::from_uuid(id(9)),
                ..base
            },
            ApiTokenFields {
                actor_id: ActorId::from_uuid(id(9)),
                ..base
            },
            ApiTokenFields {
                role: "admin",
                ..base
            },
            ApiTokenFields {
                kind: "local_cli",
                ..base
            },
            ApiTokenFields {
                token_hash: &other_hash,
                ..base
            },
            ApiTokenFields {
                scopes: &fewer,
                ..base
            },
            ApiTokenFields {
                created_at_ms: 1,
                ..base
            },
            ApiTokenFields {
                expires_at_ms: None,
                ..base
            },
        ] {
            assert_ne!(api_token_digest(&changed), d, "{changed:?}");
        }
        // Scope order does not matter; a duplicated scope does.
        let reordered: Vec<String> = scopes.iter().rev().cloned().collect();
        assert_eq!(
            api_token_digest(&ApiTokenFields {
                scopes: &reordered,
                ..base
            }),
            d
        );
        let mut doubled = scopes.clone();
        doubled.push("runs:read".to_owned());
        assert_ne!(
            api_token_digest(&ApiTokenFields {
                scopes: &doubled,
                ..base
            }),
            d
        );

        let session_hash = counting(32);
        let s = session(&session_hash, None);
        assert_ne!(
            console_session_digest(&s),
            console_session_digest(&session(&session_hash, Some(0)))
        );
        assert_ne!(
            console_session_digest(&s),
            console_session_digest(&ConsoleSessionFields {
                role: "viewer",
                ..s
            })
        );
        let c = credential();
        for changed in [
            ConsoleCredentialFields {
                login_name: "admin",
                ..c
            },
            ConsoleCredentialFields { phc: "$x", ..c },
            ConsoleCredentialFields {
                updated_at_ms: 0,
                ..c
            },
        ] {
            assert_ne!(
                console_credential_digest(&changed),
                console_credential_digest(&c)
            );
        }
        // The table is bound into the envelope.
        assert_ne!(
            auth_mac_input(AuthTable::ApiTokens, &d),
            auth_mac_input(AuthTable::ConsoleSessions, &d)
        );
        // Domains differ, so equal field bytes of two tables never share a digest.
        assert_ne!(
            canon::decode(&console_session_bytes(&s)).unwrap().domain,
            canon::decode(&api_token_bytes(&base)).unwrap().domain
        );
    }

    #[test]
    fn table_names_and_debug() {
        assert_eq!(
            AuthTable::NAMES,
            ["api_tokens", "console_sessions", "console_credentials"]
        );
        for t in AuthTable::ALL {
            assert_eq!(t.as_str().parse::<AuthTable>().unwrap(), *t);
        }
        let debug = format!("{:?}", credential());
        assert!(debug.contains("<omitted>") && !debug.contains("argon2id"));
    }
}
