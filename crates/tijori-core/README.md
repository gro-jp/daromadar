# tijori-core

tijori (تجوری, "strongbox") keeps secrets (API keys, passwords, OAuth2 tokens, TOTP seeds) for programs that act on
behalf of a language model, so that the model never sees them. Code and model text refer to a secret only by a
**handle** such as `vault://github/deploy_token`. Plaintext leaves the vault only through a **typed sink** ("put it
in the `Authorization` header of a request to this pinned origin"), inside a closure, after the target was checked
against the secret's **pins**. A streaming **scrubber** removes any secret value that still shows up in output.

This crate holds all of it and does no network, database, process or file I/O:

- the key hierarchy: a random master key (MK) wrapped in **key slots** (passphrase with Argon2id, opt-in OS keychain
  through the `KeychainBackend` trait), sub-keys derived with HKDF, and `derive_subkey` for host keys;
- envelope encryption: one random data key per secret version, XChaCha20-Poly1305 with a length-prefixed binary AAD
  that binds vault, scope, handle, version, kind, pins and label;
- MAC'd secret **heads** (current and minimum version, tombstone), a MAC'd vault row with digests over all heads and
  slots, and an Ed25519-signed **checkpoint** after every commit, so a database writer cannot roll a secret back
  unnoticed;
- origin pins (exact `scheme://host:port`, optional path prefix, opt-in one-label wildcards, a shared-hosting
  refusal list) and the public matcher `match_origin`;
- six typed sinks (`HttpHeaderSink`, `BasicAuthSink`, `BrowserFillSink`, `TotpSink`, `EnvVarSink`,
  `OAuth2RefreshSink`), with a durable `UseGate` hook before any plaintext is handed out;
- RFC 6238 TOTP, the stream scrubber (raw, base64, percent and JSON forms), scoped short-value sets and leak-scan
  matchers;
- the `VaultStore` trait, the in-memory `MemVaultStore` and `MemCheckpointStore`, and (feature `testkit`) the store
  contract macro `assert_vault_store_contract!` with deterministic test doubles.

- **Status:** implemented (milestone M3a, [spec 11 §3.5](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)); the
  PostgreSQL and redb stores and the `tijori` command-line tool follow in M3b. Pre-1.0: the API may change.
- **Defined by:** [spec 04](../../specs/04-TIJORI-VAULT.md), the normative text; this README explains it.
- **Licence:** MIT OR Apache-2.0. **MSRV:** Rust 1.94.
- **Standalone:** tijori never depends on daromadar or on another engine. The daromadar host passes its workspace id
  as the opaque `ScopeId`.

## What it protects, and what it does not

tijori is **LLM-blind**, not zero-knowledge: the process that holds an unsealed vault holds plaintext. It defends
against the model (and content steering it) choosing handles, URLs and fields; against someone reading the database
or its backups; and against someone writing the database (changing a row, restoring an old one or the whole
database). It does not defend against a compromised host process or same-user malware, scripts of a page the host
filled, values shorter than 8 bytes in the global scrubber, other encodings (hex, base32, compression, …), images, or
an attacker who can rewrite both the database and the checkpoint directory. Spec 04 §2 lists every case.

## A complete example

The example uses the in-memory stores and the production clock, entropy and Argon2id defaults (64 MiB, 3 passes),
so it takes a moment. It is compiled and run by `cargo test -p tijori-core --doc`.

```rust
use std::sync::Arc;

use tijori_core::system::{OsEntropy, SystemClock, UuidV7Gen};
use tijori_core::{
    Handle, HeaderDelivery, HttpHeaderSink, HttpTarget, InlineKdf, MemCheckpointStore, MemVaultStore, NewSlot, NoGate,
    NoObserver, PinSpec, PutRequest, ScopeId, SecretKind, SecretMaterial, TijoriError, UseRequest, Vault, VaultConfig,
    VaultDeps,
};

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), TijoriError> {
let deps = VaultDeps {
    store: Arc::new(MemVaultStore::new()),          // tijori-pg or tijori-redb in a real program
    checkpoints: Arc::new(MemCheckpointStore::new()), // a FileCheckpointStore (feature `fs`) outside the database
    clock: Arc::new(SystemClock),
    entropy: Arc::new(OsEntropy),
    ids: Arc::new(UuidV7Gen),
    kdf: Arc::new(InlineKdf), // an async host offloads Argon2id to a blocking thread instead
    keychain: None,
    observer: Arc::new(NoObserver),
    use_gate: Arc::new(NoGate), // a host that keeps an audit log records each use here first
};
let vault = Vault::open(VaultConfig::default(), deps).await?;
vault
    .init(NewSlot::Passphrase {
        label: "main".to_owned(),
        passphrase: "correct horse battery staple".into(),
        params: None, // the Argon2id defaults
    })
    .await?;

// Store a token pinned to one origin. The value never appears in an error, event or Debug output.
let handle = Handle::parse("vault://github/deploy_token")?;
vault
    .put(PutRequest {
        scope: ScopeId::DEFAULT,
        handle: handle.clone(),
        kind: SecretKind::BearerToken,
        material: SecretMaterial::BearerToken { token: "ghp_example_token_value".into() },
        pins: vec![PinSpec::Origin {
            url: "https://api.github.com".to_owned(),
            allow_subdomains: false,
            insecure_loopback: false,
        }],
        label: "GitHub deploy token".to_owned(),
    })
    .await?;

// Use it: the pin is checked before anything is decrypted; the header lives only inside the closure.
let request = |url: &str| UseRequest {
    scope: ScopeId::DEFAULT,
    handle: handle.clone(),
    target: HttpTarget { url: url.to_owned(), method: "GET".to_owned() },
    correlation: Some("call-1".to_owned()),
};
let sent = vault
    .use_secret(HttpHeaderSink, request("https://api.github.com/user"), async |h: HeaderDelivery| {
        // Attach h.name / h.value to the request you are about to send (one hop; never follow redirects with it).
        h.name.as_str() == "authorization" && h.value.expose().starts_with("Bearer ")
    })
    .await?;
assert!(sent);

// A look-alike origin is refused, and nothing was decrypted for it.
let refused = vault
    .use_secret(HttpHeaderSink, request("https://api.github.com.evil.example/"), async |_h: HeaderDelivery| ())
    .await;
assert!(matches!(refused, Err(TijoriError::PinViolation { .. })));

// Anything that reaches model-visible text goes through the scrubber first.
let (clean, _hits) = vault.scrubber().scrub_str("token=ghp_example_token_value");
assert_eq!(clean, "token=[REDACTED:vault://github/deploy_token]");
# Ok(())
# }
```

## Concepts

| term | meaning | spec 04 |
|---|---|---|
| handle | `vault://<namespace>/<key>`; what code and the model see | §3 |
| scope | an opaque 16-byte id; the same handle in two scopes is two secrets | §3, decision 1 |
| key slot | one way to open the MK: passphrase (Argon2id with stored, bounded parameters) or keychain | §4 |
| version | each `put`/`rotate`/`repin` makes a new version with a fresh data key; the old one is destroyed | §9 |
| head | the MAC'd pointer to the current version, with `min_version` and the tombstone | §9.1 |
| checkpoint | a signed note of the vault counter and digests, kept outside the database | §9.5 |
| pin | where a secret may go: `https://host:port[/prefix]`, an opt-in `*.base` wildcard, or `env:NAME` | §10 |
| sink | the only ways plaintext leaves the vault, each with its own target checks | §11 |

## Seal, unseal and quarantine

A vault starts `Sealed` (or `Uninitialized`). `unseal` opens a slot, then verifies the vault row MAC, the slot set,
every head MAC and the checkpoint before it decrypts anything; any mismatch puts it in `Quarantined(reason)` with
the keys dropped. A restored backup looks exactly like an attack: the owner accepts it with `UnsealOptions {
accept_rollback: true, .. }` through a passphrase slot (never the keychain slot), which re-baselines the counter.
While unsealed, every use compares the store counter with the cached one and re-verifies when it moved. After five
failed unseals, attempts are spaced out up to 60 s. `seal(SealMode::KeepScrubber)` keeps the scrub set armed;
`seal(SealMode::Full)` clears it.

`list`, `describe`, `history` and `pin_check` work while sealed and report `verified = false`: their data is then
only display data, and every use still needs an unsealed vault.

## Using secrets

| sink | target | kinds | delivered |
|---|---|---|---|
| `HttpHeaderSink` | `HttpTarget` | bearer, api-key, oauth2 (access token) | `HeaderDelivery { name, value }` |
| `BasicAuthSink` | `HttpTarget` | basic | `authorization: Basic …` |
| `BrowserFillSink` | `BrowserFillTarget` (frame, ancestors, form action, submit override, field) | web-login | username or password |
| `TotpSink` | `BrowserFillTarget` with role `Otp` | web-login with TOTP | `TotpDelivery { code, step, valid_until_ms }` |
| `EnvVarSink` | `EnvTarget { name }` | bearer, api-key, opaque | needs an `env:NAME` pin |
| `OAuth2RefreshSink` | `HttpTarget` (token endpoint) | oauth2 | client id, secret, refresh token, version |

The order of checks is fixed (spec 04 §11.2): state, store counter, head, version row, kind × sink, target and pins
(no ciphertext touched so far), data-key unwrap, payload decrypt, then `UseGate::before_use` with the version that
will be delivered, then the closure. A gate error releases nothing and returns `AuditUnavailable`.

Pass the target you are **about** to contact, once per request hop, and do not follow redirects with a credential.
Pins match names, not addresses: DNS and IP policy are your duty. For browser fills, read the frame, ancestors and
form attributes from the live page right before the fill (spec 04 §11.3, §19).

## The scrubber

`Vault::scrubber()` returns a `Scrubber` whose set holds every current secret value of 8 bytes or more in raw,
base64 (three alignments, standard and URL-safe), percent and JSON-escaped forms; values of superseded versions stay
for 24 h. Use `scrub` / `scrub_str` for whole texts and `stream()` for byte streams: `push` returns what is safe to
emit and holds back at most the longest pattern minus one byte; call `finish` at the end. For values the host mints
(per-turn tokens, proxy credentials) use `register_ephemeral`; for short values typed into one browser session use a
`ScopedScrubber` (`scoped("browser:<id>")`, 4–1,024 bytes, raw form only, only that set's streams). It is defence in
depth, not a guarantee (spec 04 §12.6).

## Testing your code and your store

With the feature `testkit` (dev-dependencies only): `FixedClock`, `SeededEntropy`, `SeqIdGen`, `RecordingObserver`,
`KdfPolicy::TestOnly` (Argon2id from 8 KiB, so tests are fast), the `MemVaultStore` tamper hooks (`tamper_version`,
`tamper_head`, `snapshot`, `restore_snapshot`, …) and the store contract:

```rust,ignore
// In a store adapter's tests: one #[tokio::test] per contract case, each on a fresh store.
tijori_core::assert_vault_store_contract!(async { Some(std::sync::Arc::new(MyStore::fresh().await)) });
```

The contract checks round trips, CAS on the counter, atomic batches, destroy and conditional rewrap, ordering, scope
and vault isolation, concurrent commits and 64 KiB values (spec 04 §14).

## Features

| feature | adds | who enables it |
|---|---|---|
| `fs` | `system::FileCheckpointStore` (atomic file per vault, never lowered; a lock file serialises writers in several processes) | `tijori-cli`, `daromadar-daemon` |
| `reveal` | `Vault::reveal`, the only plaintext-returning call; needs a freshly typed passphrase | `tijori-cli` only |
| `testkit` | the test doubles and the contract macro above | dev-dependencies only |
| `age` | age key slots, `Vault::export` / `Vault::import`, the backup stream helpers `age_encrypt_to` / `age_decrypt_with` (see below) | `tijori-cli`; `daromadar-daemon`'s feature `age` |

## age: key slots, export and backups (feature `age`)

tijori uses the [age](https://age-encryption.org/) file format (crate `age` 0.13) with native X25519 keys only:
`age1…` recipients and `AGE-SECRET-KEY-1…` identities. Plugin and SSH recipients, plugin identities and age's
post-quantum keys (`age1pq1…`) are refused; age's plugin feature is never built, so no plugin program can run.

- `AgeRecipient::parse(text)` and `AgeIdentity::parse(&identity_file_contents)` check keys. Errors carry an
  `AgeErrorKind` only, never the input. `AgeIdentity` has no `Clone`, prints only its public recipient, and its
  secret key is wiped on drop.
- **Age key slot:** `add_slot(NewSlot::Age { label, recipient })` stores the master key age-encrypted to the
  recipient, together with the vault and slot ids; `unseal(UnsealInput::Age { slot, identity })` opens it. A wrong
  identity is `BadCredential` and counts towards the unseal throttle; identity text that does not parse is
  `Age(_)` and does not count. `rekey` re-encrypts age slots (the recipient is public).
- **Export and import:** `export(ExportTarget::Recipient(..) | ExportTarget::Passphrase(..))` returns an age file
  holding every live secret in plaintext form; whoever has the identity or passphrase has the secrets, so write it
  with mode 0600. `import(bundle, ImportKey::Identity(..) | ImportKey::Passphrase(..), ImportPolicy { on_conflict })`
  checks every entry and applies them all in one commit (`OnConflict::Skip`, `Replace` or `Fail`); version numbers
  start again. A passphrase export takes about a second to write and to read (age tunes its scrypt cost to the
  machine).
- **Backup streams:** `age_encrypt_to(&recipient, &mut reader, &mut writer)` and
  `age_decrypt_with(&identity, &mut reader, &mut writer)` encrypt and decrypt any stream in 64 KiB chunks without a
  vault. They are synchronous: run them on a blocking thread in async code. Decryption checks each chunk as it goes,
  so on any `Err` throw the output away, even if some bytes were already written.

## Working on this crate

Read [spec 04](../../specs/04-TIJORI-VAULT.md) completely first, then [CLAUDE.md](../../CLAUDE.md) and
[CONTRIBUTING.md](../../CONTRIBUTING.md). Unit tests live next to the code in `src/` (`vault/tests/` for the vault,
`scrub/tests/` for the scrubber, `vault/tests/redteam/` for the SEC-VLT rows of spec 14) and run with
`cargo nextest run -p tijori-core --lib`; the slow tier (real Argon2id, large proptests) with `--profile slow`.
`src/system.rs` is the only module that reads the OS clock or random source.
