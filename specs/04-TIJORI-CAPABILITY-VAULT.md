# 04 — `tijori`: Standalone Pure-Rust Zero-Knowledge Capability Vault

`tijori` (تجوری — Iron Strongbox) is a standalone pure-Rust envelope-encrypted secret vault (`MIT OR Apache-2.0`) engineered specifically for autonomous agents: **LLMs never receive plaintext secrets.**

---

## 1. Cryptographic & Security Architecture (`crates/tijori-core`)

1. **Two-Tier Envelope Encryption (`100% RustCrypto`, Zero OpenSSL/C FFI):**
   - **Master Key Encryption Key (`KEK`, 256-bit):** Derived at daemon unseal via `Argon2id` (`m_cost = 65536 KiB`, `t_cost = 3`, `p_cost = 4`) from operator passphrase OR unwrapped from an `age` X25519 identity key. Stored strictly inside `Zeroizing<[u8; 32]>`.
   - **Per-Secret Data Encryption Key (`DEK`, 256-bit):** Fresh CSPRNG 256-bit key generated per secret version.
   - **Payload Cipher:** `XChaCha20-Poly1305` (192-bit random nonce, eliminating nonce-reuse collision risks).
   - **Cryptographic Domain Pinning via AAD:** Both the wrapped DEK and encrypted secret payload bind canonical JSON Authenticated Additional Data (`AAD`):
     ```json
     {"workspace_id":"...","handle":"vault://github/deploy_token","version":3,"allowed_domains":["api.github.com","*.githubusercontent.com"],"secret_kind":"BearerToken"}
     ```
     Tampering with `allowed_domains` in PostgreSQL immediately causes Poly1305 MAC verification failure during unwrap!
2. **Opaque Capability Handles:**
   - Agents only ever see metadata: `SecretDescriptor { handle: "vault://stripe/live", kind: SecretKind::HttpHeader, allowed_domains: ["api.stripe.com"], totp_enabled: false }`.
3. **Built-In RFC 6238 TOTP 2FA Generator:**
   - Secrets of `SecretKind::WebLogin` can store an encrypted `totp_base32_seed`. When Playwright reaches a 2FA input on a domain matching `allowed_domains`, `tijori` computes the 6-digit TOTP code in Rust RAM and injects those 6 digits into the DOM—the TOTP seed never leaves `tijori`.
4. **Streaming Output & Log Redactor (`SecretScrubber`):**
   - Maintains an `ArcSwap<AhoCorasick>` automaton + HMAC/prefix fingerprint table of all active secret values (length >= 6 chars) plus base64-encoded variants (`Authorization: Basic ...`).
   - Scrubs stdout, stderr, HTTP responses, Playwright ARIA trees, and ClickStack telemetry payloads in `O(N)` single-pass time, replacing matches with `[REDACTED:vault://...]`.

---

## 2. Public Rust API (`crates/tijori-core`)

```rust
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VaultHandle(pub String); // Validated regex: ^vault://[a-z0-9_-]+/[a-z0-9_.-]+$

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SecretKind {
    BearerToken,
    ApiKeyHeader,
    BasicAuth,
    WebLogin,      // username + password + optional totp_seed
    OAuth2Refresh, // supports atomic refresh-token rotation
    CustomField,
}

#[derive(Zeroize, ZeroizeOnDrop)]
pub struct SecretMaterial {
    pub primary_value: String,
    pub username: Option<String>,
    pub totp_secret_base32: Option<String>,
    pub header_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretPolicyMeta {
    pub workspace_id: uuid::Uuid,
    pub handle: VaultHandle,
    pub version: u32,
    pub kind: SecretKind,
    pub allowed_domains: Vec<String>, // Exact host or "*.example.com" wildcard (never bare "*")
    pub description: String,
}

/// Plaintext bytes are NEVER returned as a String to callers outside injector closures.
pub trait CredentialReceiver {
    type Output;
    fn receive(self, material: &SecretMaterial, now_unix_sec: u64) -> Result<Self::Output, TijoriError>;
}

impl TijoriVault {
    pub async fn seal(&self);
    pub fn is_sealed(&self) -> bool;

    pub async fn put_secret(
        &self,
        meta: SecretPolicyMeta,
        material: SecretMaterial,
    ) -> Result<u32, TijoriError>;

    /// Verifies `target_url` host matches `allowed_domains` BEFORE unwrapping DEK,
    /// invokes `receiver` with borrowed `&SecretMaterial`, and zeroizes DEK/plaintext immediately on scope exit.
    pub async fn use_for_domain<R: CredentialReceiver>(
        &self,
        workspace_id: uuid::Uuid,
        handle: &VaultHandle,
        target_url: &str,
        now_ms: i64,
        receiver: R,
    ) -> Result<R::Output, TijoriError>;

    pub fn scrub_text(&self, input: &str) -> String;
}
```

---

## 3. Domain-Pinning Rules (Phishing & SSRF Prevention)

1. Bare `"*"`, IP literals targeting RFC1918/loopback, or punycode mismatches are rejected at `put_secret` validation time.
2. `"api.stripe.com"` matches ONLY `https://api.stripe.com/...` (HTTPS required unless `allow_insecure_localhost_dev` test flag is set).
3. `"*.github.com"` matches `api.github.com` and `gist.github.com`, **never** `evilgithub.com` or `github.com.attacker.net`.
4. If `target_url` fails host matching, `use_for_domain` returns `Err(TijoriError::DomainViolation { handle, target_host })` **before** touching `XChaCha20-Poly1305` decryption, so ClickStack logs an immediate `VAULT_DOMAIN_VIOLATION` alert.

---

## 4. PostgreSQL Schema (`migrations/postgres/0004_tijori_vault.sql`)

```sql
CREATE TABLE tijori_vault_header (
    vault_id            UUID PRIMARY KEY,
    kdf_salt_b64        TEXT NOT NULL,
    argon2_m_kib        INTEGER NOT NULL,
    argon2_t_cost       INTEGER NOT NULL,
    argon2_p_cost       INTEGER NOT NULL,
    kek_canary_nonce    BYTEA NOT NULL,
    kek_canary_ct       BYTEA NOT NULL, -- Verifies passphrase correctness at unseal
    created_at_ms       BIGINT NOT NULL
);

CREATE TABLE tijori_secrets (
    workspace_id        UUID NOT NULL,
    handle              TEXT NOT NULL,
    version             INTEGER NOT NULL,
    kind                TEXT NOT NULL,
    allowed_domains     JSONB NOT NULL,
    description         TEXT NOT NULL,
    dek_nonce           BYTEA NOT NULL, -- 24 bytes XChaCha20
    wrapped_dek_ct      BYTEA NOT NULL,
    payload_nonce       BYTEA NOT NULL, -- 24 bytes XChaCha20
    payload_ct          BYTEA NOT NULL,
    is_active           BOOLEAN NOT NULL DEFAULT TRUE,
    created_at_ms       BIGINT NOT NULL,
    rotated_at_ms       BIGINT,
    PRIMARY KEY (workspace_id, handle, version)
);
```

---

## 5. Unit & Adversarial Security Tests (95%+ Coverage)

1. **AAD Tamper Rejection:** Flip a single character inside `allowed_domains` or `version` in `MemSecretStore` and prove `use_for_domain` fails with `TijoriError::IntegrityTampered`.
2. **Phishing Subdomain Tricks:** Test `https://api.stripe.com@evil.com`, `https://evil-api.stripe.com.attacker.io`, `http://api.stripe.com` (HTTP downgrade), and `https://127.0.0.1` — 100% must fail with `DomainViolation`.
3. **RFC 6238 TOTP KAT Vectors:** Verify SHA-1/SHA-256 RFC 6238 test vectors at exact Unix timestamps (`59`, `1111111109`, `1234567890`).
4. **Scrubber Coverage:** Verify `scrub_text` redacts raw secrets, URL-encoded secrets, and Base64 `user:pass` tokens embedded inside multiline JSON/HTML/ARIA strings.
