# 04 — tijori: LLM-blind Vault

`tijori` is a standalone, pure-Rust secret vault for programs that act on behalf of a language model. The model, and
any text that reaches it, works only with opaque handles (`vault://<namespace>/<key>`); plaintext is released only to
trusted host code, through a typed sink, after the target has been checked against the secret's pins. This spec
defines `tijori-core` (key hierarchy, envelope crypto, canonical AAD, secret heads and checkpoints, pins, sinks, TOTP,
stream scrubber, `VaultStore` trait, in-memory store, contract macro), the `tijori-pg` and `tijori-redb` adapters,
and the `tijori` CLI (`tijori-cli`). The engine knows nothing about agents or runs: a host scope is an opaque 16-byte
`ScopeId` (the daromadar host passes its `WorkspaceId`).

## 1. Crates, features and dependencies

| crate | contents | I/O |
|---|---|---|
| `tijori-core` | everything in §§3–14 plus `MemVaultStore`, `MemCheckpointStore`, the `KeychainBackend` trait and `MemKeychain`, `assert_vault_store_contract!` | none by default (see features) |
| `tijori-pg` | `PgVaultStore` (schema `tijori`, §15) | `sqlx` |
| `tijori-redb` | `RedbVaultStore` (§16) | `redb` |
| `tijori-cli` | binary `tijori` (§18) over redb or pg; its own `system::OsKeychain` (crate `keyring`) | yes |

`tijori-core` cargo features (all off by default in the library crates; only binaries and composition roots turn
them on):

| feature | adds | why gated | enabled by |
|---|---|---|---|
| `age` | age key slots (§4.4), age-encrypted export/import (§17.1) and the X25519 backup stream helpers `age_encrypt_to` / `age_decrypt_with` (§17.2) | `age` 0.13 brings a large tree (i18n-embed, hpke, ml-kem, the NIST curves) and one build-time advisory that spec 00 §6 ignores with a reason (basic-toml, unmaintained); a host that needs none of these features should not build it. It is on the workspace's RustCrypto line, so it adds no duplicate RustCrypto versions (decision 39; age 0.12 did) | `tijori-cli` (default features of the binary) and `daromadar-daemon` (its default-off feature `age` = `["tijori-core/age"]`), which `daromadar-cli` turns on by default (`age` = `["daromadar-daemon/age"]`): age slots at `init`, encrypted `daromadar backup` / `restore` (spec 00 rows 31–32, spec 10 §10.2–§10.3) |
| `fs` | `system::FileCheckpointStore` (std::fs, atomic rename) | file I/O | `tijori-cli`, `daromadar-daemon` |
| `reveal` | `Vault::reveal` (§11.1), the only plaintext-returning API | owner-only CLI command | `tijori-cli` only; never a daromadar crate |
| `testkit` | `KdfPolicy::TestOnly`, `SeededEntropy`, `FixedClock`, `SeqIdGen`, `MemCheckpointStore`, `RecordingObserver` and `assert_vault_store_contract!` for other crates' tests | must never reach a release build of a host (spec 00 rule R8) | dev-dependencies only (`tijori-pg`, `tijori-redb`, daromadar crates' tests) |

The feature name `testkit` is the same in all four engine cores (zaamin-core, nuqta-core, silsila-core, tijori-core).

There is no `keychain` feature. `tijori-core` defines only the `KeychainBackend` trait (§4.3) and the in-memory
`MemKeychain`; it never depends on `keyring`, in any feature combination. The OS implementation `OsKeychain` (crate
`keyring`, major 4: split into `keyring-core` plus per-platform stores; default store set is Apple keychain,
Windows, zbus Secret Service [research: deps Q7-support-crates]) is a small `KeychainBackend` impl in the `system`
module of each composition root that offers keychain slots: `tijori-cli` (§18) and `daromadar-daemon` (spec 00 crate
map; cargo-deny `[bans]` wraps `keyring` to exactly those two crates). Reason: `keyring` brings Security-framework
and D-Bus IPC (zbus), which spec 00's `cargo xtask dag` rules and cargo-deny reject in a core crate's closure, and
spec 00 runs both with `--all-features`, so even a default-off feature would fail the gate.

Direct dependencies of `tijori-core` (versions only in spec 00's verified table, `workspace = true` here):
`chacha20poly1305` (0.11 line), `argon2` (0.6 line), `hkdf` and `hmac` (0.13 line), `sha2` (0.11 line), `sha1`
(RustCrypto, for TOTP-SHA1), `ed25519-dalek` (checkpoint signatures), `zeroize`, `aho-corasick`, `arc-swap`, `url`
(floor 2.5.9, the RUSTSEC-2026-0592 fix [research: deps Q6-advisories]), `uuid`, `thiserror`, `async-trait`, `tokio`
(feature `sync` only), `age` (optional, feature `age` only, `default-features = false`, never its plugin feature).
RustCrypto line versions are from [research: deps Q1-rustcrypto]. **Probe:** the `sha1` and
`ed25519-dalek` releases that sit on the digest 0.11 / rand_core 0.10 line, and their licences (spec 00 table).
Not used: `keyring` (composition roots only, above), `totp-rs` (own RFC 6238 code, §13), any Public Suffix List crate (its data is MPL-2.0; brief §9), `base64`
/ `percent-encoding` / `data-encoding` crates (the few encoders needed are written in `tijori_core::encode`, ~150
lines, with tests), `mlock` (needs `unsafe`), `chrono`.

Every crate root has `#![forbid(unsafe_code)]`. No `SystemTime::now`, no OS RNG outside `system` modules (§3).

## 2. Threat model

Terminology: this is an **LLM-blind** vault. It is not zero-knowledge: the host process holds plaintext while
unsealed.

### 2.1 Adversaries

| id | adversary | capability |
|---|---|---|
| T1 | the model, or content steering it (prompt injection from web pages, files, tool results) | chooses tool arguments: handles, URLs, frames, fields; reads every tool result |
| T2 | at-rest reader | reads the database files, dumps or backups, and the checkpoint directory |
| T3 | database writer | arbitrary INSERT/UPDATE/DELETE on `tijori.*` rows (or the redb file), including restoring rows or the whole database from an old backup; cannot read process memory or write the checkpoint directory |
| T4 | hostile web origin | serves look-alike hosts, redirects, iframes, forms posting elsewhere |
| T5 | compromised host process / same-uid local malware | reads memory, keychain items, checkpoint files |
| T6 | same-origin script on a page we filled | reads DOM values of that origin |

### 2.2 What tijori defends

| goal | mechanism | section |
|---|---|---|
| G1 The model never sees plaintext | handles only; plaintext only into typed sinks inside a closure; errors and events carry handle + origin only; outputs pass through the stream scrubber | §§8, 11, 12 |
| G2 DB-at-rest compromise (T2) reveals nothing | random MK wrapped in key slots; per-version DEK; XChaCha20-Poly1305; Argon2id with stored, bounded params | §§4, 7 |
| G3 Row tampering (T3) is detected before plaintext is released | pins, kind, label, version, handle, scope and vault id bound into AAD of both wrapped DEK and payload; heads, slot set and vault row MAC'd | §§7, 9 |
| G4 Version rollback (T3) cannot re-enable an old, looser secret | MAC'd heads (`current_version`, `min_version`, tombstone); old DEKs destroyed on rotation; signed external checkpoint with a monotonic counter | §9 |
| G5 Phishing and redirect fills (T1, T4) | exact-origin pins checked BEFORE unwrap against the target the host is about to contact; frame-ancestor, form-action and field-type checks for browser fills; no credential across redirects | §§10, 11 |
| G6 Accidental echo of secrets into model-visible text (T1) | Aho-Corasick stream scrubber over raw and encoded forms | §12 |

### 2.3 What tijori does not defend (documented residual risk)

| non-goal | consequence |
|---|---|
| N1 Compromised host process or same-uid malware (T5) | it holds MK, sub-keys, decrypted DEKs and every scrubber pattern while unsealed; it can read keychain slot items and rewrite checkpoints |
| N2 Same-origin page scripts (T6) | after a browser fill, scripts of that origin can read the field value; tijori cannot prevent it. After login the session acts anywhere on the site [research: priorart A1c] |
| N3 Short secrets | the global scrub set skips values shorter than 8 bytes, so TOTP codes (6–8 digits) and short passwords are not scrubbed globally. A host can cover values of 4–7 bytes only inside streams of a `ScopedScrubber` it opened for one session (§12.7, raw form only, e.g. a browser fill window); values shorter than 4 bytes are never scrubbed |
| N4 Arbitrary transformations | hex, base32, compression, UTF-16, HTML entities, double encoding, reversal, splitting across separate tool results, paraphrase by the model: not scrubbed (§12.6) |
| N5 Images | screenshots, video and canvas pixels are not scrubbed; hosts mask or avoid capture (§19) |
| N6 Rollback to a state at or after the last checkpoint | undetectable by construction (§9.6) |
| N7 Attacker who can rewrite both the DB and the checkpoint directory | defeats rollback detection |
| N8 Memory hygiene | no `mlock`; `Zeroize` wipes buffers tijori owns, not copies inside the Aho-Corasick automaton, stale `Arc` readers, allocator reallocations, swap or core dumps [consult: codex Q9] [consult: agy Q9] |
| N9 Old physical copies | PostgreSQL dead tuples, WAL and backups keep "destroyed" wrapped DEKs; they need MK to open and are refused by heads (§9.4) |
| N10 DNS and IP policy | pins match names, not addresses; DNS rebinding and private-range blocking are host egress duties (§19) |

## 3. Identifiers and injected dependencies

```rust
pub struct VaultId(pub uuid::Uuid);      // UUIDv7 from IdGen
pub struct ScopeId(pub uuid::Uuid);      // opaque host scope; ScopeId::DEFAULT = nil UUID (CLI default)
pub struct SlotId(pub uuid::Uuid);
pub struct Handle(String);               // validated, immutable
impl Handle {
    /// ^vault://[a-z0-9][a-z0-9_-]{0,62}/[a-z0-9][a-z0-9_.-]{0,126}$
    pub fn parse(s: &str) -> Result<Self, TijoriError>;
    pub fn as_str(&self) -> &str;
    pub fn namespace(&self) -> &str;
    pub fn key(&self) -> &str;
}

pub trait Clock: Send + Sync { fn now_ms(&self) -> i64; }
pub trait IdGen: Send + Sync { fn new_id(&self) -> uuid::Uuid; }
pub trait EntropySource: Send + Sync {
    /// Cryptographic randomness for MK, DEKs, nonces, salts, slot keys.
    fn fill(&self, buf: &mut [u8]) -> Result<(), TijoriError>;
}
#[async_trait::async_trait]
pub trait KdfRunner: Send + Sync {
    /// Runs Argon2id. `InlineKdf` (core) runs it on the calling thread; hosts supply one that offloads
    /// (e.g. tokio spawn_blocking) so the async runtime is not blocked.
    async fn argon2id(&self, params: &Argon2Params, passphrase: &[u8]) -> Result<zeroize::Zeroizing<[u8; 32]>, TijoriError>;
}
pub trait VaultObserver: Send + Sync { fn on_event(&self, ev: &VaultEvent); } // must not block

/// What the vault is about to release, passed to the host's durability gate (§11.2 step 9, §12.8).
pub struct UseRecord<'a> { pub scope: &'a ScopeId, pub handle: &'a Handle, pub version: u32, pub sink: &'static str,
                           pub target_origin: &'a str, pub correlation: Option<&'a str> }
#[async_trait::async_trait]
pub trait UseGate: Send + Sync { async fn before_use(&self, rec: &UseRecord<'_>) -> Result<(), UseGateError>; }
pub struct UseGateError; // carries no text
pub struct NoGate;       // always Ok; used by tijori-cli and in tests
```

`UseGate` is the durability point that `VaultObserver` is not. The vault awaits `before_use` on every sink use and on
`leak_matcher`, after the payload has been decrypted and before the delivery is built, with the version it loaded
from the verified head (§11.2 step 4), so the host never looks the version up itself and cannot record a version a
concurrent rotation replaced. An `Err` releases nothing (§11.2). No vault lock is held while the gate runs.
`version` is the version the vault delivers; `sink` is `Sink::NAME` or `"leak_scan"`; `target_origin` and
`correlation` are the same values `SecretUsed` carries.

`system` module (the only place allowed `#[allow(clippy::disallowed_methods)]`): `SystemClock`, `OsEntropy`
(getrandom), `UuidV7Gen`, `FileCheckpointStore` (feature `fs`). `OsKeychain` is not in `tijori-core` (§1). Test doubles
(feature `testkit` and `cfg(test)`): `FixedClock`, `SeededEntropy` (SHA-256(seed ‖ u64 counter) stream; never
for production), `SeqIdGen`, `MemKeychain`, `MemCheckpointStore`, `RecordingObserver`.

`VaultEvent` variants (no secret material, no URL path or query, origins only):
`Unsealed{slot_id, slot_kind}`, `UnsealFailed{slot_id, slot_kind, reason: UnsealFailReason}`, `Sealed{mode}`,
`Committed{counter, op: CommitOp, scope: Option<ScopeId>, handle: Option<Handle>, version: Option<u32>,
previous_version: Option<u32>}`, `SecretUsed{scope, handle, version, sink, target_origin, correlation}`,
`UseDenied{scope, handle, sink, reason: UseDenyReason, target_origin, correlation}`, `IntegrityAlarm{scope, handle,
what}`, `RollbackDetected{db_counter, checkpoint_counter}`, `RollbackAccepted{counter}`, `CheckpointWritten{counter}`,
`CheckpointWriteFailed{counter}`, `ScrubberRebuilt{generation, patterns}`. `correlation` is an opaque host string
(≤ 128 bytes, e.g. a call id). `sink` is `Sink::NAME` (§11.1).

```rust
pub enum UnsealFailReason { BadCredential, KdfParamsOutOfBounds, SlotCorrupt /* Integrity(SlotBinding) */,
                            KeychainUnavailable /* any KeychainErrorKind */, AgeDecrypt }
pub enum CommitOp { Init, Put, Rotate, Repin, CasReplace, OAuth2Refresh, Delete, SlotAdd, SlotRemove,
                    ChangePassphrase, Rekey, Import, Rebaseline }
pub enum UseDenyReason { Sealed, Quarantined, NotFound, Tombstoned, KindMismatch, TargetRejected, PinViolation,
                         FieldRejected, Integrity, AuditUnavailable /* UseGate::before_use returned Err */ }
```
Throttled attempts emit no event (they never reach a slot).

## 4. Key hierarchy and key slots

### 4.1 Hierarchy

```
key slots (any one opens the vault)
  passphrase slot: KEK = Argon2id(passphrase, salt, stored params)      ─┐
  keychain slot:   KEK = 32 random bytes stored in the OS keychain      ─┼─ XChaCha20-Poly1305(KEK, MK, AAD_slot)
  age slot:        age-encrypt(recipient, canon(vault_id, slot_id, MK)) ─┘   (age slot: age ciphertext instead)
MK (32 random bytes, never stored unwrapped, never derived from a passphrase)
  ├─ KWK  = HKDF(MK, "dek-wrap")          wraps every DEK and the host root
  ├─ HMK  = HKDF(MK, "head-mac")          HMAC-SHA256 key for heads and the vault row
  └─ CSK  = HKDF(MK, "checkpoint-sign")   Ed25519 seed for vault checkpoints
host_root (32 random bytes, wrapped by KWK, survives rekey unless rotated)
  └─ derive_subkey(label) = HKDF(host_root, "host/<label>")
DEK (32 random bytes per secret VERSION) ── XChaCha20-Poly1305(DEK, material, AAD_payload)
```

A random MK means a passphrase change re-wraps 48 bytes, slots of different kinds open the same vault, and a lost
passphrase slot can be replaced without touching secrets [consult: codex Q9] [consult: agy Q9].

### 4.2 Passphrase slot

Params encoding (canon v1, §7.1): `1 "tijori.kdf.v1"`, `2 "argon2id"`, `3 version u8 = 0x13`, `4 m_kib u32`,
`5 t_cost u32`, `6 p_cost u32`, `7 salt (32 random bytes)`. Output length 32.

| setting | default | `KdfPolicy::Standard` accepted range | `KdfPolicy::TestOnly` (feature `testkit`) |
|---|---|---|---|
| m_kib | 65,536 | 32,768 ..= 2,097,152 | 8 ..= 2,097,152 |
| t_cost | 3 | 1 ..= 20 | 1 ..= 20 |
| p_cost | 4 | 1 ..= 16 | 1 ..= 16 |
| salt | 32 bytes | 16 ..= 64 bytes | same |

Bounds are checked on the DECODED params BEFORE any memory is allocated or the KDF runs; out of range →
`KdfParamsOutOfBounds` (a T3 writer cannot make unseal allocate gigabytes, and a buggy tool cannot store weak
params) [consult: codex Q9]. The defaults are the Gemini draft's values; `tijori kdf-bench` measures them and the
benchmark target is 0.5–2 s per unseal on the dev machine (Intel Mac, brief §4c), not a guarantee. Passphrase bytes
are used as given (UTF-8, no Unicode normalisation); the CLI requires ≥ 12 characters and warns on non-ASCII.
**Probe:** argon2 0.6 API (`Argon2::new(Algorithm::Argon2id, Version::V0x13, Params::new(m, t, p, Some(32)))`,
`hash_password_into`).

### 4.3 Keychain slot (opt-in)

Slot key = 32 random bytes stored as a generic password item: service `tijori`, account `<vault_id>/<slot_id>`.

```rust
/// Defined in tijori-core. Implementations: MemKeychain (tijori-core, tests) and OsKeychain (keyring) in the
/// `system` modules of tijori-cli and daromadar-daemon (§1). async so an impl can move blocking OS IPC off the
/// runtime (e.g. tokio spawn_blocking), like KdfRunner.
#[async_trait::async_trait]
pub trait KeychainBackend: Send + Sync {
    async fn get(&self, service: &str, account: &str) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, KeychainErrorKind>;
    async fn set(&self, service: &str, account: &str, value: &[u8]) -> Result<(), KeychainErrorKind>;
    async fn delete(&self, service: &str, account: &str) -> Result<(), KeychainErrorKind>; // absent item = Ok
}
pub enum KeychainErrorKind { Locked, AccessDenied, Unavailable, Platform } // no OS message text (may echo item data)
```
`VaultDeps.keychain = None` makes every keychain slot operation (add, unseal, rekey re-wrap) return
`Keychain(Unavailable)`; the slot rows stay and other slots still open the vault. Opening a keychain slot needs no
user input, so it enables unattended unseal; anyone with the uid's keychain access plus the database can decrypt
(N1). A login keychain may stay locked until the user logs in, so a service started at boot may fail to open it
[consult: codex Q9]; another CLI reports `secret keyring is locked` in that situation [research: agy Q1c].
**Probe:** `OsKeychain` (the tijori-cli and daromadar-daemon impls) under launchd (macOS) and a systemd user service
(Linux, Secret Service) before and after login; record the error the `keyring` crate returns and pin its mapping to
`KeychainErrorKind` in a fixture.

### 4.4 age slot (feature `age`)

Params: `1 "tijori.age-slot-params.v1"`, `2 recipient (age1… string)`. Wrapped blob = binary age ciphertext to that
recipient of `canon(1 "tijori.age-slot.v1", 2 vault_id, 3 slot_id, 4 MK)`. On unseal the identity file decrypts it;
vault_id and slot_id inside must equal the row's, else `Integrity(SlotBinding)`. age plugins are not enabled
(RUSTSEC-2024-0433 concerned plugin binary execution in ≤ 0.11; 0.12 is unaffected [research: deps
Q6-advisories]). **Probe:** the age 0.12 feature names needed for X25519 recipients without plugin support —
settled `changed` 2026-12-03 on age 0.13 (PZ-04-4, decision 39): `default-features = false` plus feature `legacy`,
because age 0.13 puts the X25519 recipient's parser and its encryption behind `legacy` (decryption behind
`legacy-decrypt`, which `legacy` includes); plugin support is the feature `plugin`, which is never enabled.

### 4.5 Slot row and slot AAD

`KeySlotRecord { slot_id, kind: SlotKind{Passphrase=1, Keychain=2, Age=3}, label: String (≤ 64), params: Vec<u8>,
wrap_nonce: Option<[u8; 24]>, wrapped_mk: Vec<u8>, created_at_ms }`. For passphrase and keychain slots
`wrapped_mk = XChaCha20-Poly1305(KEK, wrap_nonce, MK, AAD_slot)` (48 bytes) with
`AAD_slot = canon(1 "tijori.slot.v1", 2 vault_id, 3 slot_id, 4 kind u8, 5 params)`. Binding params into AAD means
a changed salt or cost fails the tag. The set of slots is MAC'd through `slots_digest` (§9.2), so a T3 writer who
re-inserts a removed slot is detected after unseal (§5).

Slot operations: `add_slot(NewSlot)`, `remove_slot(SlotId)` (refused if it is the last slot), `change_passphrase`
(= add + remove in one commit). Removing a slot does not protect against someone who already has an old slot row
and its passphrase; that is an MK compromise → `rekey` (§4.6) and rotate the credentials at their issuers.

### 4.6 Rekey

`rekey(RekeyOptions { full: bool, rotate_host_root: bool, passphrases: Vec<(SlotId, SecretString)>,
export_previous: Vec<HostKeyLabel> }) -> Result<RekeyReport, TijoriError>`: new MK′;
re-wrap every current, not-destroyed DEK under KWK′ with a fresh 24-byte dek_nonce, committed as
`CommitBatch.rewrap_versions` (§14) conditioned on the old wrapped_dek (or, with `full`, decrypt and re-encrypt every
current version as a new version with a fresh DEK and destroy the old); re-wrap keychain slots (slot key readable)
and age slots (recipient public); passphrase slots are re-created only for passphrases supplied, others are dropped
(refused if no slot would remain); new checkpoint key: the committed vault row sets `checkpoint_prev_pubkey` = the
old `checkpoint_pubkey`, `checkpoint_pubkey` = the key from CSK′ and `checkpoint_key_since` = the rekey commit's
counter; one commit. Rekey (with or without `full` or `rotate_host_root`) refuses with `CheckpointLagging` unless
the checkpoint for the current counter was written successfully, whatever `require_checkpoint` says. The file
therefore never lags by more than one checkpoint key. host_root is re-wrapped unchanged unless `rotate_host_root`,
so `derive_subkey` outputs (§6) change only with `rotate_host_root`.

A plain rekey keeps every version number, `payload_nonce` and `payload_ct`; only `dek_nonce` and `wrapped_dek`
change (the DEK-wrap AAD of §7.2 binds the version number, not the key, so the old row is updated in place). If any
row's stored `wrapped_dek` no longer equals the one the rekey read, the whole commit fails (`Store(Corrupt)`) and
nothing is applied.

`RekeyOptions` also carries `export_previous: Vec<HostKeyLabel>` (default empty). With `rotate_host_root`, tijori
derives each listed label under the OLD host_root before rotating and returns them in
`RekeyReport.previous_subkeys: Vec<(HostKeyLabel, zeroize::Zeroizing<[u8; 32]>)>`, so a host can endorse its new
key with the old one (daromadar: the audit checkpoint key, spec 08 §7.2), or check values it MAC'd under the old
key and MAC them again under the new one (daromadar: `daromadar.control-mac/v1`, the control-row MACs, spec 07 §9.5
"Host-root rotation"). Without `rotate_host_root` the list is ignored and `previous_subkeys` is empty (nothing
changed).

Every value a host signed or MAC'd with a host sub-key stops verifying under the new sub-key after a
`rotate_host_root`. tijori keeps no copy of the old host_root after the commit: the `previous_subkeys` returned by
this call are the only way to reach the old sub-keys, and a host that drops them (or exits) before it has finished
re-signing cannot get them back. A host that keys durable data from a sub-key therefore lists that label in
`export_previous` on every rotation and does its re-signing from the returned seeds before it uses the new key
(§19 item 12). A rotation that does not export a label leaves every value keyed by that label unverifiable; the
`tijori` CLI warns about this and asks for confirmation (§18).

## 5. Seal / unseal state machine

`VaultState::{Uninitialized, Sealed, Unsealed, Quarantined(QuarantineReason)}`. State is in memory only; a
process starts in `Uninitialized` (no vault row) or `Sealed`. `QuarantineReason::{RollbackDetected,
CheckpointMissing, CheckpointInvalid, VaultMacInvalid, HeadMacInvalid, UnknownSlot, SlotSetChanged}`.

| state | event | guard | next | effects |
|---|---|---|---|---|
| Uninitialized | `init(first_slot)` | no vault row (create is CAS on absence) | Unsealed | MK, host_root, slot; vault row counter = 1; checkpoint written; scrubber empty-armed |
| Uninitialized | any other op | — | Uninitialized | `Err(Uninitialized)` |
| Sealed | `unseal(input)` | throttle window open | Sealed | `Err(UnsealThrottled{retry_after_ms})` |
| Sealed | `unseal(input)` | slot tag fails / keychain item absent / age decrypt fails | Sealed | failures += 1; `UnsealFailed`; `Err(BadCredential)` |
| Sealed | `unseal(input)` | slot opens; vault MAC ok; slot set digest ok; checkpoint ok (§9.5); all head MACs ok | Unsealed | failures = 0; load and verify heads; decrypt current versions; build scrubber; write catch-up checkpoint if DB ahead |
| Sealed | `unseal(input)` | slot opens but vault MAC, a head MAC, the heads or slot-set digest, or the checkpoint check fails | Quarantined(r) | MK and sub-keys dropped; `RollbackDetected` or `IntegrityAlarm` |
| Quarantined | `unseal(input, accept_rollback = true)` | slot kind is passphrase or age (never keychain) | Unsealed | re-baseline commit: counter jumps to `max(db, checkpoint) + 1`, new checkpoint written; `RollbackAccepted` |
| Quarantined | anything else | — | Quarantined | `Err(Quarantined(r))` |
| Unsealed | `seal(mode)` | — | Sealed | drop MK, KWK, HMK, CSK, host_root, head cache; scrubber kept or cleared per `SealMode` |
| Unsealed | use / write | store counter == cached | Unsealed | normal |
| Unsealed | use / write / `refresh()` | store counter > cached | Unsealed | refresh: re-verify vault MAC, heads, slot digest; rebuild scrubber |
| Unsealed | use / write / `refresh()` | store counter < cached, vault MAC invalid, a head MAC invalid, or digests differ from the MAC'd vault row | Quarantined(r) | drop keys; alarm |
| Unsealed | one version fails AAD | — | Unsealed | that (scope, handle) marked `Corrupt` (every use → `Integrity`); `IntegrityAlarm` |

Throttle: after 5 consecutive failures, wait `min(1000 · 2^(n−5), 60000)` ms between attempts (clock-injected,
in memory, per process). It is UI hygiene; offline guessing is bounded only by Argon2id cost (G2).

`SealMode::{KeepScrubber, Full}`. `KeepScrubber` (default for idle and explicit seal) keeps the current scrub set
armed so outputs of sessions that received secrets earlier are still scrubbed; `Full` also clears it (used before
process exit and by `tijori seal --forget`). Neither mode can wipe automaton memory (N8).

API:
```rust
impl Vault {
    pub async fn open(cfg: VaultConfig, deps: VaultDeps) -> Result<Self, TijoriError>; // reads vault row only
    pub fn state(&self) -> VaultState;
    pub async fn init(&self, first: NewSlot) -> Result<InitReport, TijoriError>;
    pub async fn unseal(&self, input: UnsealInput, opts: UnsealOptions) -> Result<UnsealReport, TijoriError>;
    pub fn seal(&self, mode: SealMode);
    pub async fn refresh(&self) -> Result<RefreshReport, TijoriError>;
    pub async fn list_slots(&self) -> Result<Vec<SlotDescriptor>, TijoriError>; // works while sealed
}
pub enum UnsealInput { Passphrase { slot: Option<SlotId>, passphrase: SecretString }, Keychain { slot: Option<SlotId> },
                       Age { slot: Option<SlotId>, identity: SecretString } }
pub struct UnsealOptions { pub accept_rollback: bool, pub accept_missing_checkpoint: bool }
pub enum NewSlot { Passphrase { label: String, passphrase: SecretString, params: Option<Argon2Params> },
                   Keychain { label: String }, Age { label: String, recipient: String } }
```
When `slot` is `None`, slots of the input's kind are tried in `created_at_ms` order (one KDF run per passphrase
slot, at most 4; beyond that the slot id is required).

## 6. Sub-key derivation

`HKDF-SHA256(ikm, salt = vault_id (16 bytes), info = canon(1 "tijori.hkdf-info.v1", 2 purpose label), L = 32)`.

| purpose label | ikm | use |
|---|---|---|
| `dek-wrap` | MK | KWK: wrap DEKs and host_root |
| `head-mac` | MK | HMK: HMAC-SHA256 over heads, the vault row |
| `checkpoint-sign` | MK | Ed25519 signing-key seed for vault checkpoints |
| `host/<label>` | host_root | `derive_subkey` for hosts |

```rust
pub struct HostKeyLabel(String); // ^[a-z0-9][a-z0-9._-]{0,63}/v[0-9]{1,4}$, e.g. "example.audit-checkpoint/v1"
impl HostKeyLabel {
    pub fn parse(s: &str) -> Result<Self, TijoriError>; // mismatch → InvalidHostKeyLabel; no normalisation
    pub fn as_str(&self) -> &str;
}
impl Vault {
    /// Requires Unsealed. Stable across rekey unless host_root is rotated. Hosts derive signing seeds or MAC keys;
    /// the label namespace is the host's own; tijori prefixes "host/" so it cannot collide with internal labels.
    pub fn derive_subkey(&self, label: &HostKeyLabel) -> Result<zeroize::Zeroizing<[u8; 32]>, TijoriError>;
}
```
The daromadar host derives its audit checkpoint signing seed this way (spec 08 §7.2; brief §9) with the label
`daromadar.audit-checkpoint-sign/v1` (`HostKeyLabel::parse("daromadar.audit-checkpoint-sign/v1")`), turns the 32
bytes into an Ed25519 key with its own implementation (only the bytes cross the crate boundary), and must store the
matching public key with each checkpoint, because rotating host_root changes the sub-key. The version suffix `/vN`
is mandatory: a label such as `daromadar.audit.checkpoint-sign.v1` (version as a dotted suffix) does not match the
pattern and is rejected by `HostKeyLabel::parse`, so no sub-key can be derived from it. The constructor is
`HostKeyLabel::parse`; there is no `HostKeyLabel::new`.

Labels the daromadar host uses (the host owns their meaning; tijori only derives):

| label | use | owner |
|---|---|---|
| `daromadar.audit-checkpoint-sign/v1` | Ed25519 seed for audit checkpoints | spec 08 §7.2 |
| `daromadar.control-mac/v1` | HMAC key for authority-bearing control rows (grants, approval decisions, schedules, policy versions, skill enablement); verified before use | specs 07, 12, 13, 14 |

The daromadar daemon lists both labels in `RekeyOptions.export_previous` on every `rotate_host_root`: the
checkpoint seed so it can endorse the new key (spec 08 §7.2), and the control-MAC key so it can verify each control
row under the old key and MAC again under the new one only the rows that verify (spec 07 §9.5 "Host-root
rotation"; spec 13 `ControlStore::remac_rows`).

Both need `Unsealed`: while the vault is Sealed or Quarantined `derive_subkey` returns `Err(Sealed)` /
`Err(Quarantined(r))`, and the host treats rows it cannot verify as unverified (daromadar: MAC'd grants count as
absent, schedules whose MAC cannot be checked park as `waiting_unseal`, checkpoint signing is deferred).

| label input | `HostKeyLabel::parse` |
|---|---|
| `example.audit-checkpoint/v1` | ok |
| `daromadar.audit-checkpoint-sign/v1` | ok |
| `daromadar.control-mac/v1` | ok |
| `daromadar.audit.checkpoint-sign.v1` | `InvalidHostKeyLabel` (no `/vN`) |
| `Daromadar.audit/v1` | `InvalidHostKeyLabel` (uppercase) |
| `daromadar.audit/v12345` | `InvalidHostKeyLabel` (more than 4 version digits) |
| `host/x/v1` | `InvalidHostKeyLabel` (`/` inside the name) |

Test vectors (MK = bytes 0x00..0x1f, vault_id = `0190f3c2-5a4b-7c3d-8e9f-0a1b2c3d4e5f`):

| label | info (hex) | output (hex) |
|---|---|---|
| `dek-wrap` | `544a524901010000001374696a6f72692e686b64662d696e666f2e7631020000000864656b2d77726170` | `14ea34529980c0596def4f36a799514c0207d86265be7b4162ec606ca9382bb2` |
| `head-mac` | `544a524901010000001374696a6f72692e686b64662d696e666f2e76310200000008686561642d6d6163` | `57d1804aa4e62183032e84874b3813032302c56909e8ef888ec28e88331ebe50` |
| `checkpoint-sign` | `544a524901010000001374696a6f72692e686b64662d696e666f2e7631020000000f636865636b706f696e742d7369676e` | `293bfb4de9660e64767f24074fa81dbea9fd0b076adb18e71a95ec8a88c08039` |
| `host/example.audit-checkpoint/v1` with host_root = 32 × 0xa5 | — | `97993545848d5c7febaaeed4287dd462d4c4504b74dbf4d5c9f613e121d4b89f` |

## 7. Canonical encoding and AAD (normative)

### 7.1 tijori canon v1

```
encoding := MAGIC VERSION field*
MAGIC    := 0x54 0x4A 0x52 0x49          ; ASCII "TJRI"
VERSION  := 0x01
field    := tag:u8  len:u32 big-endian  value:len bytes
```
Rules: fields appear in strictly increasing tag order, except where a record says a tag repeats (lists); every
listed field is present (an empty value has len 0); integers are fixed-width big-endian (`u8`, `u32`, `u64`; `i64`
two's complement); UUIDs are their 16 raw bytes; strings are UTF-8 bytes with no terminator; tag 1 is always the
purpose label. Decoders reject unknown tags, missing tags, wrong order, trailing bytes, and lengths beyond the
record's limit. Nothing in tijori hashes, MACs or authenticates `serde_json` output.

### 7.2 Secret AAD

The wrapped DEK and the payload use the same field list with different purpose labels, so a DEK cannot be moved to
another secret, version, pin set or label, and a payload cannot be decrypted under another identity
[consult: codex Q9]:

| tag | field | encoding |
|---|---|---|
| 1 | purpose | `tijori.dek-wrap.v1` or `tijori.payload.v1` |
| 2 | algorithm | `xchacha20poly1305` |
| 3 | vault_id | 16 bytes |
| 4 | scope_id | 16 bytes |
| 5 | handle | UTF-8 |
| 6 | version | u32 |
| 7 | kind code | u8 (§8.1) |
| 8 | kind param | ApiKeyHeader: lowercase header name; WebLogin: `totp` when the material has a TOTP config, else empty; others: empty |
| 9 | pins | u32 count, then per pin u32 len + canonical pin string (§10.1); sorted ascending bytewise, deduplicated |
| 10 | label | UTF-8, ≤ 200 bytes |

Encryption: `wrapped_dek = XChaCha20-Poly1305(KWK, dek_nonce, DEK, AAD(dek-wrap))` (48 bytes);
`payload_ct = XChaCha20-Poly1305(DEK, payload_nonce, material_encoding, AAD(payload))`. Both nonces are 24 fresh
random bytes. A DEK encrypts exactly one plaintext; KWK encrypts many DEKs, and random 192-bit nonces make a
collision negligible [consult: codex Q9]. Before decrypting, the expected AAD is built from the IDENTITY THE CALLER
ASKED FOR (scope, handle, the version the verified head names) plus the row's kind, pins and label; a row that
claims a different handle or version therefore fails the tag. **Probe:** chacha20poly1305 0.11 / aead 0.6 call
shapes (`XChaCha20Poly1305::new`, `encrypt(&nonce, Payload { msg, aad })`).

### 7.3 Test vectors

vault_id `0190f3c2-5a4b-7c3d-8e9f-0a1b2c3d4e5f`, scope_id `0190f3c2-0000-7000-8000-000000000001`.

A1 — payload AAD; handle `vault://github/deploy_token`, version 3, BearerToken (1), no param, pins
`["https://api.github.com:443"]`, label `GitHub deploy token`. 206 bytes:
```
544a524901010000001174696a6f72692e7061796c6f61642e76310200000011786368616368613230706f6c79313330350300000010
0190f3c25a4b7c3d8e9f0a1b2c3d4e5f04000000100190f3c2000070008000000000000001050000001b7661756c743a2f2f67697468
75622f6465706c6f795f746f6b656e06000000040000000307000000010108000000000900000022000000010000001a68747470733a
2f2f6170692e6769746875622e636f6d3a3434330a00000013476974487562206465706c6f7920746f6b656e
SHA-256 = a491f6fad5fca64e9320b53d255d4abbb5c07ff42f20087b3083285a76482a22
```
A2 — the same with purpose `tijori.dek-wrap.v1` (207 bytes): SHA-256 =
`5094c87db7ef9e6821ba7d6741d0e9b16d40adc91430abd3d64455cfacc9d88d`.

A3 — payload AAD; handle `vault://anthropic/api`, version 1, ApiKeyHeader (2) with param `x-api-key`, pins given
unsorted with a duplicate `["https://api.anthropic.com:443", "https://api.anthropic.com:443",
"https://a.example:8443"]` (encoded as 2 pins, `https://a.example:8443` first), empty label. 219 bytes:
```
544a524901010000001174696a6f72692e7061796c6f61642e76310200000011786368616368613230706f6c79313330350300000010
0190f3c25a4b7c3d8e9f0a1b2c3d4e5f04000000100190f3c200007000800000000000000105000000157661756c743a2f2f616e7468
726f7069632f6170690600000004000000010700000001020800000009782d6170692d6b6579090000003f0000000200000016687474
70733a2f2f612e6578616d706c653a383434330000001d68747470733a2f2f6170692e616e7468726f7069632e636f6d3a3434330a00
000000
SHA-256 = c772cd1ec6a8215c53c783f1e79be5f9ebfae06319e53baa76b7910a35eb757b
```
(Line breaks above are for layout only; the vectors are single hex strings.) The unit test compares bytes exactly,
then seals and opens with `SeededEntropy` and checks that changing any single field fails decryption.

## 8. Secret kinds and material

### 8.1 Kinds

| code | `SecretKind` | material fields (`SecretMaterial`) | scrub values (§12.2) |
|---|---|---|---|
| 1 | `BearerToken` | `token` | token |
| 2 | `ApiKeyHeader { header: HeaderName }` | `value` | value |
| 3 | `BasicAuth` | `username`, `password` | password; `username:password` |
| 4 | `WebLogin` | `username`, `password`, `totp: Option<TotpConfig>` | password; TOTP seed in base32 |
| 5 | `OAuth2Refresh` | `client_id`, `client_secret: Option`, `refresh_token`, `access_token: Option`, `access_expires_at_ms: Option<i64>` | refresh token, access token, client secret |
| 6 | `Opaque` | `bytes` (≤ 16 KiB) | bytes |

`HeaderName`: RFC 9110 token characters, stored lowercase, 1..=64 bytes; refused: `host`, `content-length`,
`transfer-encoding`, `connection`, `upgrade`, `te`, `trailer`, `keep-alive`, `proxy-authorization`,
`proxy-connection`. `pub struct HeaderName` (newtype over a lowercase `String`) has
`pub fn parse(s: &str) -> Result<HeaderName, TijoriError>` (validates as above and lowercases),
`pub fn as_str(&self) -> &str` (always lowercase) and `PartialEq`/`Eq`/`Clone`/`Debug`. tijori-core does not depend
on the `http` crate; hosts convert with `as_str()` (spec 06 §7.3).

Kind names (`SecretKind::name()`, used by `HandleDescriptor` consumers, `tijori put --kind` and hosts' wire formats):
`bearer`, `api-key`, `basic`, `web-login`, `oauth2`, `opaque` for codes 1–6.

`WebLogin` stores whether it has a TOTP config in its kind param (`totp` or empty, §7.2 tag 8), so `has_totp` is
known from metadata and bound into the AAD; a payload whose `totp` presence disagrees with the kind param fails with
`Integrity(Payload)`. Adding or removing TOTP on a `WebLogin` secret is a `cas_replace` with the new material (a new
version; the kind param follows the material).

```rust
#[derive(zeroize::ZeroizeOnDrop)]               // no Clone, no Serialize; Debug prints "SecretMaterial::<Kind>(<redacted>)"
pub enum SecretMaterial {
    BearerToken { token: SecretString },
    ApiKeyHeader { value: SecretString },
    BasicAuth { username: SecretString, password: SecretString },
    WebLogin { username: SecretString, password: SecretString, totp: Option<TotpConfig> },
    OAuth2Refresh { client_id: SecretString, client_secret: Option<SecretString>, refresh_token: SecretString,
                    access_token: Option<SecretString>, access_expires_at_ms: Option<i64> },
    Opaque { bytes: SecretBytes },
}
pub struct SecretString(zeroize::Zeroizing<String>); // expose() -> &str; no Clone/Display/Serialize; Debug "<redacted len=N>"
pub struct SecretBytes(zeroize::Zeroizing<Vec<u8>>); // expose() -> &[u8]; same rules
#[derive(zeroize::ZeroizeOnDrop)]
pub struct TotpConfig { pub seed: SecretBytes, pub algorithm: TotpAlgorithm, pub digits: u8, pub period_s: u32 }
```
Material encoding (encrypted only): canon `1 "tijori.material.v1"`, `2 kind u8`, then kind fields in the table
order as tags 3.. (absent `Option` = len 0; `access_expires_at_ms` absent = len 0, present = i64; TOTP = nested
canon `1 "tijori.totp.v1"`, `2 alg u8`, `3 digits u8`, `4 period u32`, `5 seed`). Limit 64 KiB per encoding. Usernames
are encrypted but are not scrub patterns (they are often shown on pages).

### 8.2 Descriptors (what a model may see)

```rust
pub struct HandleDescriptor {
    pub scope: ScopeId, pub handle: Handle, pub kind: SecretKind /* header name included */, pub pins: Vec<String>,
    pub label: String, pub current_version: u32,
    pub has_username: bool, // kind is BasicAuth or WebLogin
    pub has_totp: bool,     // kind is WebLogin with kind param "totp" (§8.1)
    pub created_at_ms: i64,
    pub verified: bool, // true when unsealed and the wrapped-DEK AAD of the current version verified
}
impl Vault {
    pub async fn list(&self, scope: Option<ScopeId>) -> Result<Vec<HandleDescriptor>, TijoriError>; // sealed: verified=false
    pub async fn describe(&self, scope: ScopeId, handle: &Handle) -> Result<HandleDescriptor, TijoriError>;
    pub async fn history(&self, scope: ScopeId, handle: &Handle) -> Result<Vec<VersionMeta>, TijoriError>;
}
```
Verification for `list` unwraps only the 72-byte DEK blob (the AAD covers pins and label), never the payload.

State behaviour of `list`, `describe` and `history` (normative; hosts rely on it, e.g. spec 16 `vault_list_handles`):

| state | result |
|---|---|
| Uninitialized | `Err(Uninitialized)` |
| Sealed | `Ok`: descriptors built from the store's head and current-version metadata rows, every one with `verified = false`; never `Err(Sealed)`. Head MACs and the AAD cannot be checked without HMK and KWK, so a T3 writer can alter what is shown (pins, label, version) |
| Quarantined(r) | `Ok` as for Sealed (`verified = false`); hosts show the quarantine reason next to the list |
| Unsealed | `Ok` from the verified head cache; `verified = true` only for descriptors whose current version's wrapped DEK unwrapped under the expected AAD; a `Corrupt` handle is listed with `verified = false` |

An unverified descriptor is display data only; every use still goes through §11.2, which needs Unsealed.

## 9. Versions, heads, rotation, checkpoints

### 9.1 Rows

`VersionRecord { scope, handle, version: u32 (1..), kind, kind_param, pins: Vec<String>, label, created_at_ms,
created_counter: u64, sealed: Option<SealedPayload { dek_nonce, wrapped_dek, payload_nonce, payload_ct }>,
destroyed_at_ms: Option<i64> }`. Pins and label are immutable per version: changing pins (`repin`) or label
creates a new version with a fresh DEK.

`HeadRecord { scope, handle, current_version: u32, min_version: u32, tombstoned: bool, kind_code: u8,
updated_counter: u64, updated_at_ms, mac: [u8; 32] }` with
`mac = HMAC-SHA256(HMK, canon(1 "tijori.head.v1", 2 vault_id, 3 scope_id, 4 handle, 5 current_version u32,
6 min_version u32, 7 tombstoned u8, 8 kind_code u8, 9 updated_counter u64))`.

Head MAC test vector (HMK from §6 `head-mac`, head for A1 with current = min = 3, not tombstoned, kind 1, counter
42): input
`544a524901010000000e74696a6f72692e686561642e763102000000100190f3c25a4b7c3d8e9f0a1b2c3d4e5f03000000100190f3c2000070008000000000000001040000001b7661756c743a2f2f6769746875622f6465706c6f795f746f6b656e0500000004000000030600000004000000030700000001000800000001010900000008000000000000002a`,
MAC `5e7c305e68ac2467251fd7d3047e1f6a160c118f8350f3b2d2932908a60950a8`.

`VaultRecord { vault_id, format_version: u8 = 1, counter: u64, heads_digest: [u8; 32], slots_digest: [u8; 32],
checkpoint_pubkey: [u8; 32], checkpoint_prev_pubkey: [u8; 32], checkpoint_key_since: u64,
host_root_nonce: [u8; 24], host_root_ct: Vec<u8> /* 48 */, created_at_ms, updated_at_ms, mac }` with
`mac = HMAC-SHA256(HMK, canon(1 "tijori.vault.v1", 2 vault_id, 3 format_version u8, 4 counter u64, 5 heads_digest,
6 slots_digest, 7 checkpoint_pubkey, 8 host_root_nonce ‖ host_root_ct, 9 created_at_ms i64,
10 checkpoint_prev_pubkey, 11 checkpoint_key_since u64))`. host_root AAD = `canon(1 "tijori.host-root.v1",
2 vault_id)`. `checkpoint_prev_pubkey` is the checkpoint public key in force before the last rekey (32 zero bytes
when there has been no rekey); `checkpoint_key_since` is the counter of the commit that introduced
`checkpoint_pubkey` (1 at init). Only a rekey commit changes either field (§4.6); every other commit, including the
re-baseline commit, copies them unchanged.

### 9.2 Digests

`heads_digest = SHA-256(canon(1 "tijori.heads-digest.v1", 2 count u64, 3* head MAC input))`, the repeated tag 3
carrying each head's MAC input (§9.1) in ascending (scope_id bytes, handle bytes) order. `slots_digest` likewise
with `"tijori.slots-digest.v1"` over `canon(1 "tijori.slot-record.v1", 2 slot_id, 3 kind u8, 4 label, 5 params,
6 wrap_nonce or empty, 7 wrapped_mk)` in ascending slot_id order. Digests are recomputed in full on every commit
(O(n) over heads; n is hundreds to low thousands). An incremental XOR-of-hashes digest is NOT used: an attacker
holding many historical MAC'd heads could solve for a combination with the target XOR.

### 9.3 Mutations (all one `commit`, CAS on the vault counter)

Every mutation takes the in-process writer lock, checks the store counter equals the cached counter (else refresh
or quarantine per §5), builds the new state, increments `counter` by 1 (the only exception is the re-baseline
commit of `accept_rollback` / `accept_missing_checkpoint`, which sets it to `max(db, checkpoint) + 1` so checkpoint
counters never decrease), recomputes digests and the vault MAC, and
calls `VaultStore::commit(expected_counter, batch)`.

| op | API | effect |
|---|---|---|
| put (new handle) | `put(PutRequest { scope, handle, kind, material, pins: Vec<PinSpec>, label })` | version 1; head current = min = 1; error `AlreadyExists` if a live head exists; a tombstoned head is revived at version = last + 1 |
| rotate | `rotate(scope, handle, material, expected_version: Option<u32>)` | version v+1, same pins/label; head current = min = v+1; old version DEK destroyed |
| repin / relabel | `repin(scope, handle, pins, label, expected_version)` | same material re-encrypted as v+1 with new DEK; old destroyed |
| CAS replace | `cas_replace(scope, handle, expected_version: u32, material)` | as rotate but `VersionConflict{current}` unless current == expected |
| OAuth2 refresh commit | `oauth2_commit_refresh(scope, handle, expected_version, OAuth2Update { access_token, access_expires_at_ms, refresh_token: Option<SecretString> })` | CAS replace of an `OAuth2Refresh` secret; a `None` refresh token keeps the old one |
| delete | `delete(scope, handle, expected_version: Option<u32>)` | head `tombstoned = true`, min = current + 1; all DEKs destroyed; head kept forever |
| slot add/remove, change passphrase | §4.5 | slots_digest changes |
| rekey | §4.6 | plain: `rewrap_versions` for every current version (same numbers); `full`: new versions + destroys; vault row gets the new checkpoint key fields |

"Destroyed" means the version row's `sealed` fields are set to NULL and `destroyed_at_ms` set in the same commit;
metadata rows stay for history. `rotate` does not keep the previous version usable; there is no grace window in
the vault (the scrubber keeps old patterns for a while, §12.4).

OAuth2 rotation: an in-process per-(scope, handle) async mutex serialises refreshes; across processes the CAS
loses cleanly (`VersionConflict`), and the loser re-reads and uses the winner's access token. The host sends the
refresh request to the token endpoint through `OAuth2RefreshSink` (§11), so the endpoint must match a pin.

### 9.4 Use-time checks (rollback within the live database)

For a use of (scope, handle): the head comes from the verified in-memory cache, refreshed whenever the store
counter is ahead; version = head.current; require `!tombstoned`, `version >= min_version`, row present and not
destroyed. A T3 writer who restores an old version row (even with its original wrapped DEK from a backup) cannot
make it current: the head MAC covers `current_version` and `min_version`, and the AAD covers the version number. A
T3 writer who restores an old, validly MAC'd head row changes `heads_digest`, which no longer matches the MAC'd
vault row → `Quarantined(VaultMacInvalid)` on the next refresh. Restoring the old vault row too lowers the counter
below the cached one (live process → quarantine) or below the checkpoint (at unseal → quarantine).

### 9.5 Checkpoint file

`CheckpointStore` trait (sync, small files): `read(vault_id) -> Result<Option<Vec<u8>>>`,
`write(vault_id, bytes) -> Result<()>`. `FileCheckpointStore` writes `<dir>/tijori-<vault_id>.ckpt` via temp file,
fsync, rename, fsync dir, mode 0600; it never replaces a file whose decoded counter is higher. Each write holds an
exclusive lock on `<dir>/tijori-<vault_id>.lock` (mode 0600) from that counter check to the rename, so writers in
several processes on one store (§9.3) neither lower the file nor share a temp file (decision 42). The directory must
be outside the database's write and restore authority [consult: codex Q9]; the daromadar host uses
`<data>/checkpoints/` (brief §9).

Format: `body = "TJCK" 0x01 canon-fields(1 "tijori.checkpoint.v1", 2 vault_id, 3 counter u64, 4 heads_digest,
5 slots_digest, 6 written_at_ms i64, 7 checkpoint_pubkey)`; file = `body ‖ field(8, Ed25519 signature over body)`.
Written after every successful commit (the same record is also inserted into the store's `checkpoints` table and
passed to `VaultObserver` so a host can mirror it elsewhere; the file is the authority).

Unseal comparison (DB vault row D, checkpoint C). Signature rule: verify C's signature with D.checkpoint_pubkey,
which must equal the pubkey derived from CSK, else `Quarantined(VaultMacInvalid)`. If C does not verify under
D.checkpoint_pubkey, and
D.checkpoint_prev_pubkey is non-zero, and C.counter < D.checkpoint_key_since, and C verifies under
D.checkpoint_prev_pubkey, then treat C as valid and continue with the counter rows. Here C.counter < D.counter always
holds, so the result is "ok (checkpoint lagged); write a catch-up checkpoint" signed with the new key. Any other
signature failure → `Quarantined(CheckpointInvalid)`.

The only order is DB commit, then file. The file is never written before its commit succeeds, so both sides of the
file replacement are covered: an old file is accepted under the previous key, and a new file is accepted under the
current key. A file signed by an older key than the previous one is `CheckpointInvalid`.

| condition | result |
|---|---|
| C missing | `Quarantined(CheckpointMissing)` unless `accept_missing_checkpoint` |
| D.checkpoint_pubkey ≠ pubkey derived from CSK | `Quarantined(VaultMacInvalid)` |
| C verifies under D.checkpoint_prev_pubkey (non-zero) and C.counter < D.checkpoint_key_since | ok (checkpoint lagged across a rekey); write a catch-up checkpoint signed with the current key |
| signature invalid under both keys (or the previous-key case with C.counter ≥ D.checkpoint_key_since), or C.vault_id ≠ D.vault_id | `Quarantined(CheckpointInvalid)` |
| C.counter > D.counter | `Quarantined(RollbackDetected)` |
| C.counter = D.counter and digests differ | `Quarantined(RollbackDetected)` |
| C.counter = D.counter and digests equal | ok |
| C.counter < D.counter | ok (checkpoint lagged); write a catch-up checkpoint |

`VaultConfig.require_checkpoint` (default true): when a checkpoint write fails, uses continue but further mutations
fail with `CheckpointLagging` until a write succeeds. `rekey` fails with `CheckpointLagging` while the checkpoint
for the current counter is unwritten even when `require_checkpoint = false` (§4.6).

### 9.6 Rollback detection limits (state these to users)

1. A rollback to any state whose counter is ≥ the last written checkpoint is undetectable; with a checkpoint per
   commit the exposure is the commits whose checkpoint write failed.
2. An attacker who can rewrite the checkpoint directory as well as the DB defeats detection (N7); deleting the file
   only forces an owner decision (`CheckpointMissing`).
3. Restoring a legitimate backup looks exactly like an attack; the owner accepts it with
   `unseal --accept-rollback` using a passphrase or age slot, which re-baselines: the DB counter jumps above the
   checkpoint's and a new checkpoint is written.
4. Tombstones are heads, so undoing a delete is a rollback and is detected under the same rules.
5. The live-process check (§9.4) catches DB rewrites made while the vault is unsealed, from the next use on.
6. An attacker who holds the pre-rekey MK and can write the checkpoint directory can forge a checkpoint below
   `checkpoint_key_since`. It is accepted only as a lagging checkpoint, so it cannot cause or hide a rollback beyond
   N7.

## 10. Pins

### 10.1 Pin syntax and canonical form

```rust
pub enum PinSpec {
    Origin { url: String, allow_subdomains: bool, insecure_loopback: bool },
    EnvVar { name: String },              // ^[A-Z_][A-Z0-9_]{0,127}$
}
pub fn canonical_pin(spec: &PinSpec) -> Result<String, PinError>;
```

| input | canonical | rule |
|---|---|---|
| `https://API.Example.com` | `https://api.example.com:443` | lowercase, explicit port |
| `https://api.example.com:8443/` | `https://api.example.com:8443` | root path = no prefix |
| `https://login.example.com/auth/` | `https://login.example.com:443/auth` | path prefix, no trailing `/` |
| `https://bücher.example` | `https://xn--bcher-kva.example:443` | IDNA to ASCII via `url`; CLI shows both forms |
| `https://*.example.com` + `allow_subdomains` | `https://*.example.com:443` | opt-in only; no path prefix allowed |
| `https://[2001:db8::1]` | `https://[2001:db8::1]:443` | IPv6 serialisation by `url` |
| `http://127.0.0.1:11434` + `insecure_loopback` | `http://127.0.0.1:11434` | `http` only for IP literals in 127.0.0.0/8 or `::1` |
| `env:EXAMPLE_TOKEN` | `env:EXAMPLE_TOKEN` | env pin, used only by `EnvVarSink` |

Rejected at creation (`PinError`): bare `*`, `*` anywhere except a leading `*.` label; userinfo; query or fragment;
trailing dot; schemes other than `https` (and `http` under `insecure_loopback`); `http` for anything but loopback IP
literals; wildcard on an IP literal; wildcard without the opt-in; path prefix containing `%2f` / `%5c` (any case);
more than 16 pins per version; zero pins (every secret has at least one pin).

Wildcard pins (opt-in) are also rejected when the base (the part after `*.`) has fewer than 2 labels, when the TLD
is two letters and the second label is one of `co com net org gov edu ac or ne go gob nic mil` and the base has fewer
than 3 labels (`*.co.uk`, `*.com.au`), or when the base equals or ends with an entry of the built-in shared-hosting
list. Initial list (extend with `VaultConfig.extra_shared_suffixes`): `githubusercontent.com`, `github.io`,
`gitlab.io`, `bitbucket.io`, `herokuapp.com`, `appspot.com`, `googleusercontent.com`, `storage.googleapis.com`,
`web.app`, `firebaseapp.com`, `cloudfront.net`, `amazonaws.com`, `azurewebsites.net`, `azureedge.net`,
`azurestaticapps.net`, `blob.core.windows.net`, `vercel.app`, `netlify.app`, `pages.dev`, `workers.dev`,
`r2.dev`, `trycloudflare.com`, `ngrok.io`, `ngrok-free.app`, `onrender.com`, `fly.dev`, `glitch.me`, `repl.co`,
`surge.sh`, `blogspot.com`, `wordpress.com`. This is a heuristic, not a Public Suffix List; wildcards stay opt-in
for that reason [consult: agy Q9] [consult: codex Q9]. A wildcard matches exactly ONE label below the base
(`*.example.com` matches `a.example.com`, not `a.b.example.com`) and never the base itself; a deeper host needs its
own pin.

### 10.2 Matching algorithm (normative)

```
check_origin(pins, target: &str) -> Result<&Pin, TijoriError>
 1. url = url::Url::parse(target) (WHATWG)            else TargetRejected(Unparseable)
 2. url.username() != "" or url.password() != None     -> TargetRejected(Userinfo)
 3. scheme not in {https, http}                        -> TargetRejected(Scheme)
 4. host = url.host(): Domain (ASCII, lowercase) | Ipv4 | Ipv6; none -> TargetRejected(NoHost)
 5. Domain ending in "."                               -> TargetRejected(TrailingDot)
 6. port = url.port_or_known_default()
 7. path = url.path() (serialised, percent-encoded, dot segments resolved)
 8. for pin in origin pins (canonical order):
      scheme == pin.scheme && port == pin.port &&
      (host_str == pin.host ||
         (pin.wildcard && host is Domain && host_str.ends_with("." + pin.base) &&
          label = host_str[..len(host_str) - len(pin.base) - 1] && label != "" && !label.contains("."))) &&
      (pin.path_prefix is None ||
         ((path == prefix || path.starts_with(prefix + "/")) && !lower(path).contains("%2f") && !lower(path).contains("%5c")))
      -> return Ok(pin)
 9. -> PinViolation(NoMatchingPin)
```
Comparison is on the parsed form only; the raw string is never compared. Errors report `target_origin` (scheme,
host, port), never path or query.

The matcher is public so hosts can compute a pin decision before any use (daromadar: the policy context's
`pin_match`, spec 07 §4.3) with the same algorithm `use_secret` applies:

```rust
/// Pure function over canonical pin strings (§10.1); never touches ciphertext. Err: TargetRejected / PinViolation.
pub fn match_origin<'p>(pins: &'p [String], target: &str) -> Result<&'p str, TijoriError>;
pub struct PinCheck { pub matched: bool, pub target_origin: String, pub verified: bool }
impl Vault {
    /// Pins of the current version of (scope, handle) against `target`. Works in every state except
    /// Uninitialized; `verified` has the meaning of HandleDescriptor.verified (§8.2). Display and policy input
    /// only: `use_secret` repeats the check from verified rows at use time (§11.2).
    pub async fn pin_check(&self, scope: ScopeId, handle: &Handle, target: &str) -> Result<PinCheck, TijoriError>;
}
```
Canonical pins always carry an explicit port (`https://api.example.com:443`); hosts compare origins through
`match_origin`, never by string equality with an origin form that omits default ports.

### 10.3 Test vectors (unit test table; "Reject" means any rejection reason)

| # | pin (canonical) | target | expected |
|---|---|---|---|
| 1 | `https://api.stripe.com:443` | `https://api.stripe.com/v1/charges` | Match |
| 2 | same | `https://API.Stripe.COM/v1` | Match |
| 3 | same | `https://api.stripe.com:443/x` | Match |
| 4 | same | `https://api.stripe.com:8443/` | Reject (port) |
| 5 | same | `http://api.stripe.com/` | Reject (downgrade) |
| 6 | same | `https://api.stripe.com@evil.com/` | Reject (userinfo; host is evil.com) |
| 7 | same | `https://evil.com@api.stripe.com/` | Reject (userinfo) |
| 8 | same | `https://api.stripe.com.evil.com/` | Reject |
| 9 | same | `https://evil-api.stripe.com.attacker.io/` | Reject |
| 10 | same | `https://evilapi.stripe.com/` | Reject |
| 11 | same | `https://stripe.com/` | Reject |
| 12 | same | `https://api.stripe.com./` | Reject (trailing dot) |
| 13 | same | `https://evil.com\@api.stripe.com/` | Reject |
| 14 | same | `https://api.stripe.com%2eevil.com/` | Reject |
| 15 | same | `wss://api.stripe.com/` | Reject (scheme) |
| 16 | same | `https://api.stripe.com#@evil.com` | Match (fragment is not sent) |
| 17 | `https://*.example.com:443` | `https://a.example.com/` | Match |
| 18 | same | `https://a.b.example.com/` | Reject (two labels below the base) |
| 19 | same | `https://example.com/` | Reject (apex) |
| 20 | same | `https://aexample.com/` | Reject |
| 21 | same | `https://a.example.com.evil.net/` | Reject |
| 22 | `https://paypal.com:443` | `https://pаypal.com/` (U+0430) → `xn--pypal-4ve.com` | Reject (homograph) |
| 23 | `https://xn--bcher-kva.example:443` | `https://bücher.example/` | Match |
| 24 | same | `https://xn--bcher-kva.example/` | Match |
| 25 | `https://203.0.113.10:8443` | `https://203.0.113.10:8443/` | Match |
| 26 | same | `https://203.0.113.10/` | Reject (port) |
| 27 | same | `https://0xCB.0.113.10:8443/` | Match after WHATWG IPv4 parsing (**Probe:** `url` behaviour) |
| 28 | `https://api.example.com:443` | `https://93.184.216.34/` | Reject (IP is not the name) |
| 29 | `https://[2001:db8::1]:443` | `https://[2001:0db8:0:0::1]/` | Match |
| 30 | `https://login.example.com:443/auth` | `https://login.example.com/auth` | Match |
| 31 | same | `https://login.example.com/auth/signin?x=1` | Match |
| 32 | same | `https://login.example.com/authevil` | Reject |
| 33 | same | `https://login.example.com/auth/../admin` | Reject (parsed path `/admin`) |
| 34 | same | `https://login.example.com/auth%2F..%2Fadmin` | Reject (encoded slash) |
| 35 | `http://127.0.0.1:11434` | `http://127.0.0.1:11434/api` | Match |
| 36 | same | `http://localhost:11434/api` | Reject |
| 37 | `https://api.github.com:443` | `https://api.github.com:443/` but pin set contains only `env:GH_TOKEN` | Reject (no origin pin) |

Creation vectors: `https://*.githubusercontent.com` → `SharedHostingSuffix`; `https://*.co.uk`, `https://*.com`,
`https://*` → `WildcardTooBroad`; `https://*.203.0.113.10` → `WildcardOnIp`; `http://example.com` →
`InsecureScheme`; `https://user@host` → `Userinfo`; `https://host.` → `TrailingDot`.

Property tests (slow tier): random URL strings from a grammar of hosts, ports, userinfo, separators and encodings;
any `Match` must have `url.host_str() == pin.host` (or exactly one non-empty label in front of a wildcard base), equal
port and scheme.

## 11. Typed sinks and the use path

### 11.1 API

```rust
pub trait Sink: sealed::Sealed + Send {           // only tijori-core implements Sink
    type Target: Send;                             // what the host verified and is about to act on
    type Delivered: zeroize::ZeroizeOnDrop + Send; // owned, no Clone/Debug/Serialize
    const NAME: &'static str;
}
pub struct HttpHeaderSink;  pub struct BasicAuthSink;  pub struct BrowserFillSink;
pub struct TotpSink;        pub struct EnvVarSink;     pub struct OAuth2RefreshSink;
// NAME: "http_header", "basic_auth", "browser_fill", "totp", "env_var", "oauth2_refresh" (in that order);
// VaultEvent::SecretUsed also uses "leak_scan" for Vault::leak_matcher (§12.8), which is not a Sink

pub struct UseRequest<T> { pub scope: ScopeId, pub handle: Handle, pub target: T, pub correlation: Option<String> }

impl Vault {
    /// Checks state, head, kind and pins BEFORE unwrapping; then unwraps and decrypts. After decrypting it awaits
    /// `use_gate.before_use` with the version it loaded at §11.2 step 4. If that returns Err, it drops (zeroizes)
    /// the plaintext, emits `UseDenied{reason: AuditUnavailable}` and returns `TijoriError::AuditUnavailable`
    /// without calling `f`. Otherwise it builds the delivery, emits `SecretUsed`, awaits `f(delivery)` and drops
    /// (zeroizes) it. No lock is held while the gate or `f` runs.
    pub async fn use_secret<S: Sink, F, R>(&self, sink: S, req: UseRequest<S::Target>, f: F) -> Result<R, TijoriError>
    where F: AsyncFnOnce(S::Delivered) -> R;
}
```

| sink | Target | Delivered |
|---|---|---|
| `HttpHeaderSink` | `HttpTarget { url: String, method: String }` | `HeaderDelivery { pub name: HeaderName, pub value: SecretString }` — `authorization: Bearer <t>`, `<header>: <v>`, or OAuth2 access token as Bearer |
| `BasicAuthSink` | `HttpTarget` | `HeaderDelivery { name: "authorization", value: "Basic base64(u:p)" }` |
| `BrowserFillSink` | `BrowserFillTarget` (§11.3) with role Username or Password | `FillDelivery { role, value: SecretString }` |
| `TotpSink` | `BrowserFillTarget` with role Otp | `TotpDelivery { code: SecretString, step: u64, valid_until_ms: i64 }` |
| `EnvVarSink` | `EnvTarget { name: String }` | `EnvDelivery { name: String, value: SecretString }` |
| `OAuth2RefreshSink` | `HttpTarget` (the token endpoint) | `OAuth2RefreshDelivery { version: u32, client_id, client_secret: Option, refresh_token }` |

Kind × sink matrix (anything else → `KindMismatch`):

| kind | Header | Basic | BrowserFill | Totp | EnvVar | OAuth2Refresh |
|---|---|---|---|---|---|---|
| BearerToken | yes | – | – | – | yes | – |
| ApiKeyHeader | yes | – | – | – | yes | – |
| BasicAuth | – | yes | – | – | – | – |
| WebLogin | – | – | yes | yes if `totp` set (else `NoTotp`) | – | – |
| OAuth2Refresh | yes (access token; expired or absent → `AccessTokenExpired`) | – | – | – | – | yes |
| Opaque | – | – | – | – | yes | – |

HTTP, browser and TOTP sinks require an origin pin match (§10.2); `EnvVarSink` requires an `env:` pin whose name
equals `EnvTarget.name` exactly. Plaintext goes only to sinks; there is no `get_plaintext` API in the library.
`tijori reveal` (§18) is a command of the standalone `tijori` binary only. It uses
`Vault::reveal(scope, &handle, passphrase: SecretString) -> Result<SecretMaterial, TijoriError>`, which exists only
under the `tijori-core` feature `reveal` (default off, enabled only by `tijori-cli`; spec 00 must keep it off every
daromadar crate's closure). `reveal` requires Unsealed and re-runs the KDF of a passphrase slot with the given
passphrase (a fresh proof; the unlock that opened the vault does not count), else `BadCredential`. The CLI accepts
that passphrase only from an interactive TTY on stdin and stdout, typed for this command: never the keychain slot,
never an age identity file, never `--passphrase-stdin`. It is never exposed through the daromadar daemon, `/api/v1`
or the console.

### 11.2 Use path (order is normative)

| step | check | failure |
|---|---|---|
| 1 | state Unsealed | `Sealed` / `Quarantined` / `Uninitialized` |
| 2 | store counter vs cached (§5) | refresh or `Quarantined` |
| 3 | head exists, not tombstoned, not Corrupt | `NotFound` / `Tombstoned` / `Integrity` |
| 4 | load version row `head.current`; present, not destroyed, `version >= min` | `Integrity(VersionRow)` |
| 5 | kind × sink | `KindMismatch` |
| 6 | target validation + pin match (row pins) | `TargetRejected` / `PinViolation` / `FieldRejected` |
| 7 | unwrap DEK with AAD(dek-wrap) built from the requested identity and row metadata | `Integrity(DekWrap)` — row pins or label were tampered |
| 8 | decrypt payload with AAD(payload); decode material | `Integrity(Payload)` |
| 9 | `use_gate.before_use(UseRecord{version = the row loaded at step 4, sink = S::NAME, target_origin, correlation})`.await | `AuditUnavailable` (plaintext dropped, `f` never called) |
| 10 | build delivery; `VaultObserver::SecretUsed`; `f(delivery).await`; drop | — |

A denied use (steps 5–6) emits `UseDenied` and never touches ciphertext; a tampered pin that passes step 6 fails at
step 7 before plaintext exists. A gate failure (step 9) emits `UseDenied{reason: AuditUnavailable}`, not
`SecretUsed`, and the decrypted material is zeroized before `use_secret` returns. Every error's `Display`/`Debug` contains at most handle, scope, sink name, kind
name, target origin, version numbers and reason codes.

### 11.3 Browser fill target

```rust
pub struct BrowserFillTarget {
    pub frame_url: String,                 // URL of the frame that owns the input (not only the top page)
    pub ancestor_urls: Vec<String>,        // top-level page first, then each parent frame; empty = host asserts top-level
    pub form_action: Option<String>,       // resolved absolute action attribute of the owning form, if any
    pub submit_override: Option<String>,   // resolved formaction of the form's default button (rule below)
    pub role: FieldRole,                   // Username | Password | Otp
    pub input_type: String,                // lowercase type attribute ("" = text)
    pub document_id: String,               // host's id for the document/navigation; echoed in events only
}
```
Checks: (1) `frame_url` matches a pin (§10.2, path prefix applies); (2) every ancestor has the same scheme, host
and port as `frame_url` (a login frame inside a foreign page, or a foreign frame inside the login page, is refused);
`ancestor_urls` empty is valid only when the host asserts the frame is top-level; tijori cannot check this, so the
host must reject a sub-frame with an empty ancestor list (daromadar: spec 06 §14.5 step 4); (3) `form_action` and `submit_override`, when present, parse, are not `javascript:` and match some origin pin of
the secret (path prefix ignored); (4) role vs type: Password → `password`; Username → `text`, `email`, `tel` or
empty; Otp → `text`, `tel`, `number` or `password`. Failures → `FieldRejected(reason)`. These checks follow the
review finding that a top-level `page.url()` check misses cross-origin iframes and form-action hijacks
[consult: agy Q9] [consult: codex Q9], and Nod's rule that a login is entered only into a field whose real frame
origin matches the sign-in origin [research: priorart A1c]. tijori cannot observe the page; the host supplies these
values from the browser it controls and must re-read them immediately before the fill (§19). A host passes the
`BrowserFillTarget` built from that re-inspection unchanged to `use_secret`, and binds the same origins (frame,
ancestors, form action, submit overrides) into whatever approval digest it keeps, so an approval and the tijori
check cover the same page (daromadar: spec 16 `ResourceBinding::BrowserSecret`, spec 06 §14.5, which also maps its
`component` argument to `FieldRole` and checks every `formaction` override of the form, not only the submit
control's).

`submit_override` is the formaction of the HTML default button (the first submit or image-submit control in tree
order whose form owner is the form, including controls outside the form that use `form=`), and `form_action` is
read from the form's action attribute, never from a named-property lookup (DOM clobbering). Hosts that cannot
guarantee both must pass a target that fails check (3).
**Probe:** (spec 06 P-SBX-09 extension) that `browser_evaluate` with an element target runs the v3 inspector and a
submit evaluate (with the bound values as embedded JSON constants), that `HTMLElement.prototype.click.call(def)`
inside it submits the form with the submitter's formaction, and that `browser_type{submit:false}` on a stale ref
after navigation fails with "ref not found" and does not type into the new document.

## 12. Stream scrubber

### 12.1 API

```rust
#[derive(Clone)]
pub struct Scrubber { /* Arc<ArcSwap<ScrubSet>> */ }
impl Scrubber {
    pub fn armed(&self) -> bool;                   // false before first unseal or after SealMode::Full
    pub fn generation(&self) -> u64;
    pub fn scrub(&self, input: &[u8]) -> ScrubOutput;          // one-shot; ScrubOutput { bytes, hits: Vec<ScrubHit> }
    pub fn scrub_str(&self, input: &str) -> (String, Vec<ScrubHit>); // lossy only if an Opaque pattern splits a code point
    pub fn stream(&self) -> ScrubStream;
    /// Adds a host-minted value to the GLOBAL set (every stream of every holder). label ^[a-z0-9][a-z0-9:._-]{0,95}$.
    /// expires_at_ms = i64::MAX means "until remove_ephemeral".
    pub fn register_ephemeral(&self, label: &str, value: SecretString, expires_at_ms: i64) -> EphemeralId;
    pub fn remove_ephemeral(&self, id: EphemeralId);    // drops the value and rebuilds the set
    /// A pattern set private to one host session; see §12.7. Never merged into the global set.
    pub fn scoped(&self, label: &str) -> Result<ScopedScrubber, TijoriError>;
}
pub struct ScrubStream { /* Arc<ScrubSet>, buf: Vec<u8>, hits */ }
impl ScrubStream {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8>;  // returns bytes safe to emit now
    pub fn finish(self) -> (Vec<u8>, Vec<ScrubHit>);  // flushes the holdback at EOF
    pub fn held(&self) -> usize;                      // always <= longest_pattern - 1 after push returns
}
pub struct ScrubHit { pub label: String /* handle or "ephemeral:<label>" */, pub count: u32 }
```
`Vault::scrubber()` returns the vault's `Scrubber`; it holds the vault's `Clock` for expiry. (CLAUDE.md's
`tijori-core::SecretScrubber` is this type; the name is `Scrubber`, with no alias.) Ephemeral patterns let
a host scrub non-vault values it minted (per-turn MCP bearer tokens, per-container proxy and relay credentials);
they join the global set, follow the same variant rules and `min_len` (8 bytes) as vault values, and expire by
clock. A value shorter than `min_len` is not added (counted as skipped in `ScrubberRebuilt`), so hosts mint such
credentials with ≥ 32 random bytes. A credential embedded in a URL's userinfo
(`http://<id>:<token>@proxy:3128`) is caught by the raw pattern of the token; base64url tokens have no characters
that percent-encoding changes. The daromadar host registers its proxy tokens as `proxy:<sandbox_id>` and
`proxy-relay:<relay_id>` with `expires_at_ms = i64::MAX` and removes them when the container is removed (spec 06).
Replacement text: `[REDACTED:vault://<ns>/<key>]`, `[REDACTED:ephemeral:<label>]` or `[REDACTED:scoped:<label>]`
(§12.7).

### 12.2 Patterns

For each scrub value `s` (§8.1 table) of every non-destroyed current version in every scope, plus ephemeral values,
with `len(s) >= 8` bytes (shorter values are skipped and counted in `ScrubberRebuilt`):

| variant | definition |
|---|---|
| raw | `s` |
| base64 standard, alignment k ∈ {0,1,2} | encode `k zero bytes ‖ s` without padding; drop the first 0/2/3 characters (k = 0/1/2); keep only full groups plus 1 extra character if `(k+len) mod 3 = 1`, 2 if `= 2` (characters that depend on unknown neighbouring bytes are removed) |
| base64 URL-safe, k ∈ {0,1,2} | same with `-_` alphabet |
| percent, upper and lower hex | every byte outside `A–Z a–z 0–9 - . _ ~` as `%XX`; plus a form variant (space → `+`) if `s` contains a space |
| JSON-escaped | escaping as `serde_json` does (`"` `\` and control characters); plus a `\/` variant if `s` contains `/` |

Variants equal to another are deduplicated; variants shorter than 8 bytes are dropped. Values longer than 1,024
bytes contribute raw windows of 256 bytes at every 128-byte offset instead of full variants, so the longest pattern
is bounded (3 × 1,024 bytes for percent-encoding) and the holdback stays small.

Example (`s = s3cr3t-T0ken`): k=0 `czNjcjN0LVQwa2Vu`, k=1 `MzY3IzdC1UMGtlb`, k=2 `zM2NyM3QtVDBrZW` (standard and
URL-safe coincide). Example with special characters (`s = p>w?d~/"x1`): standard k=0/1/2 `cD53P2R+LyJ4M`,
`A+dz9kfi8ieD`, `wPnc/ZH4vIngx`; URL-safe `cD53P2R-LyJ4M`, `A-dz9kfi8ieD`, `wPnc_ZH4vIngx`; percent
`p%3Ew%3Fd~%2F%22x1`; JSON `p>w?d~/\"x1`. The unit test asserts each alignment pattern is a substring of
`base64(prefix ‖ s ‖ suffix)` for prefixes of length 0–5 and suffixes of length 0–3.

Automaton: `aho_corasick::AhoCorasick` with `MatchKind::LeftmostLongest`, byte patterns, case-sensitive.

### 12.3 Stream algorithm

```
push(chunk): buf += chunk
  L = set.longest; E = len(buf) - (L - 1)   (E <= 0: emit nothing)
  scan buf with leftmost-longest, non-overlapping; out = []; pos = 0; cut = max(E, 0)
  for m in matches:
      if m.start >= E: break                  // could still grow; keep in holdback
      out += buf[pos..m.start] + marker(m); pos = m.end; cut = max(cut, m.end)
  out += buf[pos..cut]; buf = buf[cut..]; return out
finish(): scan the whole remaining buf, replace every match, return it
```
A match starting before `E` lies entirely inside `buf` (length ≤ L), so its leftmost-longest decision is final.
Normative property: for every input and every way of splitting it into chunks, `concat(push outputs) ‖ finish()`
equals `scrub(input)`. Codex and agy both called for a stateful stream with a `longest − 1` holdback
[consult: codex Q9] [consult: agy Q9].

### 12.4 Rebuild and rotation

The scrub set is rebuilt after unseal, every commit and ephemeral change, and swapped in with `ArcSwap`. A stream
picks up a newer set at the start of its next `push`; bytes already emitted are not rescanned. Values of superseded
versions (rotation, OAuth2 refresh, delete) stay in the set for `ScrubConfig.retain_superseded_ms` (default
86,400,000) because the old credential may still be valid and in transit; they are not persisted, so a restart
forgets them. Build cost is a slow-tier benchmark target (10,000 secrets on the dev machine).

### 12.5 Limits

`ScrubConfig { min_len: 8 (not configurable below 8), max_patterns: 200_000, long_value_threshold: 1024,
retain_superseded_ms, scoped_min_len: 4 (not configurable below 4), scoped_max_len: 1024,
scoped_max_patterns: 64 }`. Exceeding `max_patterns` refuses the commit that would exceed it
(`Limits(ScrubPatterns)`). `min_len` applies to the global set (vault values and ephemeral values); the `scoped_*`
limits apply only to `ScopedScrubber` sets (§12.7) and never lower the global minimum.

### 12.6 What scrubbing does not do

It is defence in depth, not a guarantee (brief §9). Not covered: values < 8 bytes in the global set (values of 4–7
bytes only inside a `ScopedScrubber`'s own streams, raw form only, §12.7; values < 4 bytes never); hex, base32, gzip, UTF-16,
HTML entities, double or mixed encodings; secrets split across separate tool results or streams; partial
substrings of values ≤ 1,024 bytes; images; text the model paraphrases. The marker reveals that a secret was present
and which handle. The automaton holds plaintext patterns in heap memory while armed (N8).

### 12.7 Scoped pattern sets (`ScopedScrubber`)

A host sometimes knows that one exact value is exposed to one output channel for a short time: daromadar types a
password or a 6-digit TOTP code into a browser page, and that session's later snapshots may echo it (spec 06 §14.5,
"fill window"). Such values are often shorter than the global 8-byte minimum, and adding them globally would redact
unrelated short strings everywhere. A `ScopedScrubber` holds them in a separate set that only its own streams apply
[consult: codex Q9 "scoped patterns for known exposure windows"].

```rust
/// Clone shares one pattern list; the patterns are zeroized when the last clone drops.
/// Debug prints the label and the live pattern count only.
#[derive(Clone)]
pub struct ScopedScrubber { /* base: Scrubber, label: String, set: Arc<Mutex<Vec<ScopedPattern>>> */ }
pub struct ScopedId(u64);
impl ScopedScrubber {
    pub fn label(&self) -> &str;
    /// Copies `value` into a Zeroizing buffer. 4..=1024 bytes, at most 64 live patterns, raw form only.
    pub fn add(&self, value: &[u8], expires_at_ms: i64) -> Result<ScopedId, TijoriError>;
    pub fn remove(&self, id: ScopedId);                       // unknown or expired id: no-op; zeroizes the buffer
    pub fn clear(&self);                                      // removes and zeroizes every pattern
    pub fn len(&self) -> usize;                               // live (unexpired) patterns
    pub fn scrub(&self, input: &[u8]) -> ScrubOutput;         // global pass, then scoped pass
    pub fn scrub_str(&self, input: &str) -> (String, Vec<ScrubHit>);
    pub fn stream(&self) -> ScopedStream;
}
pub struct ScopedStream { /* global ScrubStream + scoped stage buffer + Arc to the shared set */ }
impl ScopedStream {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8>;
    pub fn finish(self) -> (Vec<u8>, Vec<ScrubHit>);
    pub fn held(&self) -> usize;  // <= (global longest − 1) + (scoped longest − 1) after push returns
}
```

Rules (normative):

| rule | definition |
|---|---|
| label | `Scrubber::scoped(label)`: label `^[a-z0-9][a-z0-9:._-]{0,95}$` (daromadar: `browser:<session_id>`), else `Limits(ScopedLabel)` |
| length | `scoped_min_len` (4) ≤ `len(value)` ≤ `scoped_max_len` (1,024) bytes, else `Limits(ScopedPatternLength)`; no variant is generated, so the bounds apply to the raw value |
| count | at most `scoped_max_patterns` (64) live patterns per set, else `Limits(ScopedPatterns)` |
| variants | raw bytes only, case-sensitive. No base64, percent or JSON forms: those of a 4–7 byte value are short enough to collide with ordinary text, and a page echoes a typed value raw |
| reach | applied only by `ScopedScrubber::{scrub, scrub_str, stream}` of that set (and its clones). `Scrubber::{scrub, scrub_str, stream}`, every other `ScopedScrubber`, `generation()`, `ScrubberRebuilt` counts and `max_patterns` never see scoped patterns |
| order | the global pass runs first; the scoped pass runs over its output. A value that is both a vault secret and a scoped pattern is reported once, as the handle. A scoped value that happens to occur inside a global marker is also replaced (over-redaction is accepted) |
| matching | leftmost-longest, non-overlapping, by tijori's own scan over the `Zeroizing` buffers (≤ 64 × 1,024 bytes; no Aho-Corasick automaton), so dropping a pattern wipes the only copy tijori made (unlike the global automaton, N8) |
| stream | the scoped stage holds back `Ls − 1` bytes, where `Ls` is the longest live scoped pattern at that `push`; the set is read once at the start of each `push`, so a pattern added between pushes also covers bytes still held back; bytes already emitted are never rescanned. The §12.3 property holds for the composition: for a fixed pattern set, `concat(push outputs) ‖ finish()` equals `ScopedScrubber::scrub(input)` for every chunking |
| expiry | `expires_at_ms` is compared with the scrubber's `Clock` at every `add`, `len`, `scrub` and `push`; expired patterns are removed and zeroized. A value whose `expires_at_ms` is already ≤ now is rejected with `Limits(ScopedPatternExpired)` |
| seal | scoped sets are owned by the host session and are not changed by `seal(KeepScrubber)` or `seal(Full)`; the global stage follows the seal mode. A host that wants them gone drops or `clear()`s the set |
| marker | `[REDACTED:scoped:<label>]`; `ScrubHit.label = "scoped:<label>"` |

Scoped sets do not make short secrets safe in general: they cover only the exact values the host added, only in
that set's streams, and only until expiry or removal. The daromadar host opens one set per browser session, adds
the value it is about to type inside the `BrowserFillSink` / `TotpSink` closure (§11.1), and clears it when the
fill window closes (spec 06 §14.5 steps 6 and 9; spec 14 INV-01, R-06).

### 12.8 Leak-scan matcher (`LeakMatcher`)

For an owner-run search of stored data for one value that may have leaked (daromadar: `audit purge-scan`, spec 08
§9.2), tijori builds a short-lived matcher with the §12.2 pattern forms without handing the plaintext to the host.

```rust
/// Debug prints the pattern count only; no Clone; patterns are Zeroizing buffers wiped on drop.
pub struct LeakMatcher { /* Vec<(ScrubForm, Zeroizing<Vec<u8>>)> */ }
pub enum ScrubForm { Raw, Base64Std { k: u8 }, Base64Url { k: u8 }, Percent, PercentForm, Json, JsonSlash }
pub struct LeakMatch { pub start: usize, pub end: usize, pub form: ScrubForm }
impl LeakMatcher {
    /// From an owner-typed value (no-echo prompt). 4..=65,536 bytes, else Limits(LeakValueLength).
    pub fn from_value(value: &SecretBytes) -> Result<Self, TijoriError>;
    pub fn find(&self, haystack: &[u8]) -> Vec<LeakMatch>;  // leftmost-longest, non-overlapping
    pub fn pattern_count(&self) -> usize;
}
impl Vault {
    /// Requires Unsealed. Every scrub value (§8.1 table) of the CURRENT version of (scope, handle); destroyed
    /// versions cannot be scanned for, because their DEKs are gone (§9.3). Goes through the use path checks of
    /// §11.2 steps 1–4, 7, 8 (no pin check: nothing leaves the process). After step 8 and before building the
    /// matcher it runs the §11.2 step 9 gate (`UseRecord` with sink "leak_scan", target_origin ""); an Err drops
    /// the plaintext, emits `UseDenied{reason: AuditUnavailable}`, returns `AuditUnavailable` and builds no matcher.
    /// On success it emits `SecretUsed` with sink "leak_scan" and target_origin "".
    pub async fn leak_matcher(&self, scope: ScopeId, handle: &Handle) -> Result<LeakMatcher, TijoriError>;
}
```
Forms: values ≥ 8 bytes get every §12.2 variant that is itself ≥ 8 bytes; values of 4–7 bytes get the raw form only
(as §12.7); values > 1,024 bytes use the §12.2 raw windows. Matching is tijori's own scan over the zeroizing
buffers (no Aho-Corasick automaton), so dropping the matcher wipes the only copies tijori made. The host must not
send the matcher's input or output values to any external system (spec 08 keeps the scan inside PostgreSQL rows and
local files).

## 13. TOTP (RFC 6238)

```rust
pub enum TotpAlgorithm { Sha1 = 1, Sha256 = 2, Sha512 = 3 }
pub fn totp_at(cfg: &TotpConfig, now_ms: i64) -> Result<TotpCode, TijoriError>; // T0 = 0
pub struct TotpCode { pub code: SecretString, pub step: u64, pub valid_until_ms: i64 }
pub fn base32_decode(s: &str) -> Result<SecretBytes, TijoriError>; // RFC 4648, case-insensitive, ignores spaces and '=' padding
pub fn parse_otpauth(uri: &str) -> Result<TotpConfig, TijoriError>; // otpauth://totp/<label>?secret=&algorithm=&digits=&period=
```
`step = floor(now_s / period)`; HMAC(seed, step as u64 BE); dynamic truncation (offset = last byte & 0x0f, 31-bit
value) mod 10^digits, left-padded. Constraints: digits 6..=8, period 1..=300 s, seed 10..=128 bytes, `now_ms >= 0`;
`otpauth://hotp` → `Unsupported`. The code is computed only inside `TotpSink` delivery; the seed never leaves the
vault. Test vectors (RFC 6238 Appendix B, 8 digits; seeds ASCII `12345678901234567890` (SHA-1, base32
`GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ`), `12345678901234567890123456789012` (SHA-256),
`1234567890123456789012345678901234567890123456789012345678901234` (SHA-512); values recomputed locally with a
reference HMAC implementation while writing this spec):

| time (s) | step | SHA-1 | SHA-256 | SHA-512 |
|---|---|---|---|---|
| 59 | 1 | 94287082 | 46119246 | 90693936 |
| 1111111109 | 37037036 | 07081804 | 68084774 | 25091201 |
| 1111111111 | 37037037 | 14050471 | 67062674 | 99943326 |
| 1234567890 | 41152263 | 89005924 | 91819424 | 93441116 |
| 2000000000 | 66666666 | 69279037 | 90698825 | 38618901 |
| 20000000000 | 666666666 | 65353130 | 77737706 | 47863826 |

Six-digit SHA-1 at t = 59 is `287082`. A host that is about to fill a code with less than its own threshold of
validity left waits for the next step; tijori reports `valid_until_ms` and does not wait itself.

## 14. VaultStore trait, MemVaultStore, contract macro

```rust
#[async_trait::async_trait]
pub trait VaultStore: Send + Sync {
    async fn load_vault(&self, vault: VaultId) -> Result<Option<VaultRecord>, StoreError>;
    async fn counter(&self, vault: VaultId) -> Result<Option<u64>, StoreError>;       // cheap; called per use
    async fn create_vault(&self, rec: &VaultRecord, slots: &[KeySlotRecord], ckpt: &CheckpointRecord) -> Result<(), StoreError>; // AlreadyExists
    async fn list_vaults(&self) -> Result<Vec<VaultId>, StoreError>;
    async fn list_slots(&self, vault: VaultId) -> Result<Vec<KeySlotRecord>, StoreError>;   // slot_id order
    async fn list_heads(&self, vault: VaultId) -> Result<Vec<HeadRecord>, StoreError>;      // (scope, handle) order
    async fn get_version(&self, vault: VaultId, scope: ScopeId, handle: &Handle, version: u32) -> Result<Option<VersionRecord>, StoreError>;
    async fn list_versions(&self, vault: VaultId, scope: ScopeId, handle: &Handle) -> Result<Vec<VersionRecord>, StoreError>; // ascending
    /// Atomic: all or nothing. Fails with CounterMismatch{actual} unless the stored counter == expected.
    async fn commit(&self, vault: VaultId, expected_counter: u64, batch: &CommitBatch) -> Result<(), StoreError>;
}
pub struct CommitBatch {
    pub vault: VaultRecord,                         // new counter > expected (normally expected + 1), new digests, new MAC; store rejects counter <= expected as Corrupt
    pub upsert_heads: Vec<HeadRecord>,
    pub insert_versions: Vec<VersionRecord>,        // DuplicateVersion if (scope, handle, version) exists
    pub destroy_versions: Vec<(ScopeId, Handle, u32)>, // NULL the sealed fields, set destroyed_at_ms
    /// Conditional in-place rewrap of an existing, not-destroyed version. It replaces only `dek_nonce` and
    /// `wrapped_dek`. `payload_nonce`, `payload_ct` and all metadata stay byte-identical. It applies only if the
    /// stored `wrapped_dek` equals `expected_wrapped_dek`. A missing row, a destroyed row or a mismatch fails the
    /// whole batch with `Corrupt` and nothing is applied.
    pub rewrap_versions: Vec<RewrapVersion>,
    pub upsert_slots: Vec<KeySlotRecord>,
    pub delete_slots: Vec<SlotId>,
    pub checkpoint: CheckpointRecord,               // informational copy of the checkpoint body + signature
}
pub struct RewrapVersion { pub scope: ScopeId, pub handle: Handle, pub version: u32,
                           pub expected_wrapped_dek: Vec<u8>, pub dek_nonce: [u8; 24], pub wrapped_dek: Vec<u8> }
pub enum StoreError { CounterMismatch { actual: u64 }, AlreadyExists, DuplicateVersion, NotFound, Corrupt(String), Backend(String) }
```
Only `CommitOp::Rekey` without `full` may put entries in `rewrap_versions`. tijori-core never emits them for any
other op. A batch that rewraps and inserts the same (scope, handle, version) is `Corrupt`. The rewrap precondition
compares raw bytes; the store still does not interpret them.

Stores are dumb: they never interpret MACs or ciphertext and never generate ids or timestamps. `StoreError`
strings never contain row bytes. `MemVaultStore` is a `tokio::sync::Mutex<BTreeMap…>` reference implementation
(it implements `rewrap_versions` the same way: check every precondition before applying anything);
it also exposes test-only tamper hooks (`tamper_version`, `tamper_head`, `restore_snapshot`, `snapshot`) used by the
rollback and AAD tests.

`tijori_core::assert_vault_store_contract!(async_factory_expr)` expands to a test module; each test gets a fresh
store from the factory. Tests:

| test | asserts |
|---|---|
| `create_then_load_roundtrip` | records come back byte-identical |
| `create_twice_fails` | `AlreadyExists` |
| `commit_cas_mismatch` | wrong expected counter → `CounterMismatch{actual}` and nothing applied |
| `commit_is_atomic` | a batch with a duplicate version fails as a whole (heads, slots, vault row unchanged) |
| `destroy_nulls_sealed_fields` | sealed = None, destroyed_at set, metadata kept |
| `rewrap_versions_conditional` | a rewrap replaces only dek_nonce and wrapped_dek; a wrong `expected_wrapped_dek`, a destroyed row or a missing row fails the whole batch (heads, slots, vault row and other rewraps unchanged); rewrap and insert of the same (scope, handle, version) in one batch is `Corrupt` |
| `heads_and_slots_ordering` | list orders as documented |
| `versions_ascending` | list_versions ordering |
| `scope_isolation` | same handle in two scopes are independent rows |
| `vault_isolation` | two vaults in one store never see each other's rows |
| `slot_upsert_delete` | slot set changes apply |
| `concurrent_commits_one_wins` | two commits with the same expected counter: exactly one succeeds |
| `counter_matches_vault_row` | `counter()` equals the committed vault counter |
| `large_values` | 64 KiB payload, 16 pins, 200-byte label round-trip |

## 15. tijori-pg

`PgVaultStore::new(pool: sqlx::PgPool)`, `PgVaultStore::migrate(&self)` (runs as the owner role; creates schema
`tijori` and `tijori._migrations`; the daromadar host calls it as `daromadar_owner` at step 4 of spec 13 §3.4).
Runtime `sqlx::query` with binds; no compile-time macros.

Application-role grants: tijori defines no grant routine of its own for the daromadar host. Spec 13 §3.4 step 6
applies spec 13 §4.3's generic engine rule to schema `tijori` (`GRANT USAGE ON SCHEMA tijori`, `SELECT, INSERT,
UPDATE, DELETE` on all its tables, `USAGE, SELECT` on its sequences, then `REVOKE INSERT, UPDATE, DELETE ON
tijori._migrations`); that is exactly what the adapter needs (`commit` updates and deletes rows; no DDL). For
standalone deployments `PgVaultStore::grant_app(&self, role: &str)` issues the same statements for `role` and nothing
else. Migration 0001:

```sql
CREATE SCHEMA IF NOT EXISTS tijori;
CREATE TABLE IF NOT EXISTS tijori._migrations (
  version INT PRIMARY KEY, name TEXT NOT NULL, checksum BYTEA NOT NULL, applied_at_ms BIGINT NOT NULL);

CREATE TABLE tijori.vaults (
  vault_id          UUID PRIMARY KEY,
  format_version    SMALLINT NOT NULL CHECK (format_version = 1),
  counter           BIGINT NOT NULL CHECK (counter >= 1),
  heads_digest      BYTEA NOT NULL CHECK (octet_length(heads_digest) = 32),
  slots_digest      BYTEA NOT NULL CHECK (octet_length(slots_digest) = 32),
  checkpoint_pubkey BYTEA NOT NULL CHECK (octet_length(checkpoint_pubkey) = 32),
  checkpoint_prev_pubkey BYTEA NOT NULL CHECK (octet_length(checkpoint_prev_pubkey) = 32),
  checkpoint_key_since   BIGINT NOT NULL CHECK (checkpoint_key_since >= 1),
  host_root_nonce   BYTEA NOT NULL CHECK (octet_length(host_root_nonce) = 24),
  host_root_ct      BYTEA NOT NULL CHECK (octet_length(host_root_ct) = 48),
  created_at_ms     BIGINT NOT NULL,
  updated_at_ms     BIGINT NOT NULL,
  mac               BYTEA NOT NULL CHECK (octet_length(mac) = 32));

CREATE TABLE tijori.key_slots (
  vault_id      UUID NOT NULL REFERENCES tijori.vaults(vault_id) ON DELETE CASCADE,
  slot_id       UUID NOT NULL,
  kind          SMALLINT NOT NULL CHECK (kind IN (1, 2, 3)),     -- passphrase, keychain, age
  label         TEXT NOT NULL CHECK (length(label) <= 64),
  params        BYTEA NOT NULL,
  wrap_nonce    BYTEA CHECK (wrap_nonce IS NULL OR octet_length(wrap_nonce) = 24),
  wrapped_mk    BYTEA NOT NULL,
  created_at_ms BIGINT NOT NULL,
  PRIMARY KEY (vault_id, slot_id));

CREATE TABLE tijori.secret_heads (
  vault_id        UUID NOT NULL REFERENCES tijori.vaults(vault_id) ON DELETE CASCADE,
  scope_id        UUID NOT NULL,
  handle          TEXT NOT NULL,
  current_version INT NOT NULL CHECK (current_version >= 1),
  min_version     INT NOT NULL CHECK (min_version >= 1),
  tombstoned      BOOLEAN NOT NULL,
  kind            SMALLINT NOT NULL CHECK (kind BETWEEN 1 AND 6),
  updated_counter BIGINT NOT NULL,
  updated_at_ms   BIGINT NOT NULL,
  mac             BYTEA NOT NULL CHECK (octet_length(mac) = 32),
  PRIMARY KEY (vault_id, scope_id, handle));

CREATE TABLE tijori.secret_versions (
  vault_id        UUID NOT NULL REFERENCES tijori.vaults(vault_id) ON DELETE CASCADE,
  scope_id        UUID NOT NULL,
  handle          TEXT NOT NULL,
  version         INT NOT NULL CHECK (version >= 1),
  kind            SMALLINT NOT NULL CHECK (kind BETWEEN 1 AND 6),
  kind_param      TEXT NOT NULL,
  pins            TEXT[] NOT NULL,           -- canonical, sorted; display only, authority is the AAD
  label           TEXT NOT NULL,
  created_at_ms   BIGINT NOT NULL,
  created_counter BIGINT NOT NULL,
  dek_nonce       BYTEA, wrapped_dek BYTEA, payload_nonce BYTEA, payload_ct BYTEA,
  destroyed_at_ms BIGINT,
  CHECK ((destroyed_at_ms IS NULL) = (wrapped_dek IS NOT NULL)),
  CHECK ((dek_nonce IS NULL) = (wrapped_dek IS NULL) AND (payload_nonce IS NULL) = (wrapped_dek IS NULL)
         AND (payload_ct IS NULL) = (wrapped_dek IS NULL)),
  PRIMARY KEY (vault_id, scope_id, handle, version));

CREATE TABLE tijori.checkpoints (
  vault_id      UUID NOT NULL REFERENCES tijori.vaults(vault_id) ON DELETE CASCADE,
  counter       BIGINT NOT NULL,
  body          BYTEA NOT NULL,
  signature     BYTEA NOT NULL CHECK (octet_length(signature) = 64),
  written_at_ms BIGINT NOT NULL,
  PRIMARY KEY (vault_id, counter));
```
`commit`: one transaction; `SELECT counter FROM tijori.vaults WHERE vault_id = $1 FOR UPDATE`; compare; apply
upserts (`INSERT … ON CONFLICT … DO UPDATE`), inserts, destroys (UPDATE … SET the four sealed columns = NULL),
rewraps: `UPDATE tijori.secret_versions SET dek_nonce = $5, wrapped_dek = $6 WHERE vault_id = $1 AND scope_id = $2
AND handle = $3 AND version = $4 AND destroyed_at_ms IS NULL AND wrapped_dek = $7`. Any rewrap affecting other than
exactly 1 row → ROLLBACK and `Corrupt("rewrap precondition")`. Then slot deletes, checkpoint insert, vault row
update; COMMIT. A rewrap of a (scope, handle, version) that the same batch inserts is rejected as `Corrupt` before
any statement runs. `counter()` is a single-row SELECT. Timestamps come from
the records (core clock); the adapter has no lease logic. Dead tuples and WAL may retain destroyed blobs (N9).

## 16. tijori-redb

`RedbVaultStore::open(path)` / `RedbVaultStore::in_memory()` (via `redb::backends::InMemoryBackend` and
`Builder::create_with_backend` [research: deps Q3-redb]). All tables are `TableDefinition<&[u8], &[u8]>`; values are
tijori canon v1 records (`"tijori.rec.<table>.v1"`), so redb's own type encodings (which changed for `Option<&str>`
in redb 5 [research: deps Q3-redb]) are never relied on.

| table | key | value |
|---|---|---|
| `tijori_meta` | `b"schema_version"` | u32 BE (= 1) |
| `tijori_vaults` | vault_id (16) | VaultRecord |
| `tijori_key_slots` | vault_id ‖ slot_id | KeySlotRecord |
| `tijori_secret_heads` | vault_id ‖ scope_id ‖ u16 BE len ‖ handle | HeadRecord |
| `tijori_secret_versions` | vault_id ‖ scope_id ‖ u16 BE len ‖ handle ‖ u32 BE version | VersionRecord |
| `tijori_checkpoints` | vault_id ‖ u64 BE counter | CheckpointRecord |

Key layouts make prefix range scans return the documented orders. `commit` runs in one write transaction that reads
the vault row, compares the counter and applies the batch. For each `rewrap_versions` entry the write transaction
reads the version record, checks not-destroyed and `wrapped_dek == expected_wrapped_dek`, else aborts with
`Corrupt`, then writes the record with the new dek_nonce and wrapped_dek (every other field byte-identical). The
redb `VaultRecord` canon carries `checkpoint_prev_pubkey` and `checkpoint_key_since` like the pg columns (§9.1). **Probe:** redb 5.0 API names (`begin_write`,
`open_table`, `range`, durability defaults) at scaffold.

## 17. age export, import and backup streams (feature `age`)

### 17.1 Export and import

`export(ExportTarget::{Recipient(String), Passphrase(SecretString)}) -> Vec<u8>`: requires Unsealed; produces an
age file whose plaintext is `canon(1 "tijori.export.v1", 2 source vault_id, 3 counter u64, 4 exported_at_ms,
5* entry)`, each entry `canon(1 "tijori.export-entry.v1", 2 scope, 3 handle, 4 kind u8, 5 kind_param, 6 pins,
7 label, 8 material encoding)` for every live current version. Plaintext buffers are `Zeroizing`. The CLI writes
the file with mode 0600 and never to stdout when stdout is a TTY.

`import(bundle, key: ImportKey::{Identity(&AgeIdentity) /* §17.2 */, Passphrase(SecretString)}, ImportPolicy {
on_conflict: Skip | Replace | Fail })`: requires Unsealed; decrypts,
validates every entry (handle, pins re-canonicalised, limits), then applies all entries as ONE commit (new versions in
the target vault; versions are not preserved). An export is a plaintext-equivalent copy of every secret: whoever
holds the age identity or passphrase holds the secrets.

A database backup (pg_dump, copying the redb file) is the normal backup; it stays encrypted. Restoring one is a
rollback (§9.6) and needs `unseal --accept-rollback`.

### 17.2 Backup stream helpers

A host that writes backup files (daromadar: `daromadar backup create`, `backup verify`, `restore`, run offline by
`daromadar_daemon::offline`, spec 10 §10.2–§10.3, resolution B10) encrypts and decrypts each file with these two
functions. They are pure stream transforms over `std::io` traits: tijori-core opens no file, socket or process; the
host supplies the reader and writer (a `pg_dump` stdout pipe, a file it opened, an in-memory buffer in tests).

```rust
/// X25519 recipient (`age1…`, Bech32). Debug and Display print the recipient string (public data).
#[derive(Clone)]
pub struct AgeRecipient(/* age::x25519::Recipient */);
impl AgeRecipient {
    /// Only native X25519 recipients. `age1<plugin>1…` → Age(PluginRecipient); `ssh-ed25519 …` / `ssh-rsa …`
    /// → Age(UnsupportedRecipient); anything else → Age(InvalidRecipient). Surrounding ASCII whitespace is trimmed.
    pub fn parse(s: &str) -> Result<Self, TijoriError>;
    pub fn as_str(&self) -> &str;
}

/// X25519 identity. No Clone, no Serialize; Debug prints `AgeIdentity(<recipient>)` only; the secret key is
/// zeroized on drop (the text copy is a Zeroizing buffer; the parsed key is age's x25519 identity, whose
/// StaticSecret zeroizes on drop — **Probe:** that age 0.12 enables x25519-dalek's `zeroize` feature).
/// Settled `confirmed` 2026-12-03 on age 0.13 (PZ-04-8): age 0.13 depends on x25519-dalek 3 with the features
/// `static_secrets` and `zeroize`, and `StaticSecret`'s `Drop` zeroizes its 32 bytes under `zeroize`.
pub struct AgeIdentity(/* age::x25519::Identity */);
impl AgeIdentity {
    /// Parses the CONTENTS of an age identity file (the host reads the file and checks its mode; spec 10 requires
    /// 0600). Blank lines and lines starting with `#` are ignored; exactly one remaining line, which must be an
    /// `AGE-SECRET-KEY-1…` key (case-insensitive Bech32). `AGE-PLUGIN-…` lines → Age(PluginIdentity); zero or
    /// several keys, or any other line → Age(InvalidIdentity). Errors never echo the input.
    pub fn parse(file_contents: &SecretString) -> Result<Self, TijoriError>;
    pub fn recipient(&self) -> AgeRecipient;   // the public recipient, e.g. for a manifest or a key check
}

/// Encrypts `input` to exactly one X25519 recipient, writing the binary age format (no ASCII armor) to `output`.
/// Streams in age's 64 KiB chunks; memory use is bounded and independent of input size. Calls the age stream
/// writer's `finish()` before returning Ok, so a returned Ok means `output` holds a complete file; it does not
/// flush or sync `output` (the host does). Returns the number of plaintext bytes read from `input`.
pub fn age_encrypt_to(recipient: &AgeRecipient, input: &mut dyn std::io::Read, output: &mut dyn std::io::Write)
    -> Result<u64, TijoriError>;

/// Decrypts a binary age file from `input` with `identity`, writing plaintext to `output`.
/// Returns the number of plaintext bytes written.
pub fn age_decrypt_with(identity: &AgeIdentity, input: &mut dyn std::io::Read, output: &mut dyn std::io::Write)
    -> Result<u64, TijoriError>;
```

| case | result |
|---|---|
| recipient string fails `AgeRecipient::parse` | the parse error; nothing written |
| header has no stanza the identity opens (wrong identity) | `Age(NoMatchingIdentity)`; nothing written to `output` |
| header is a passphrase (scrypt) file, or carries a plugin stanza only | `Age(NoMatchingIdentity)` (only X25519 identities are tried; no plugin is ever run) |
| header malformed or its MAC fails | `Age(Header)`; nothing written |
| a payload chunk fails authentication, or the stream is truncated or has trailing data | `Age(Payload)`; bytes of the chunks that authenticated before it may already be in `output` |
| `input.read` / `output.write` fails | `Age(Io(kind))` with the `std::io::ErrorKind` only (no OS message text) |

Because age authenticates per chunk, `age_decrypt_with` can return `Err` after it wrote plaintext. The host treats
`output` as invalid on any `Err`: it deletes a partial file, and a consumer reading the plaintext from a pipe must be
aborted (daromadar: `restore` stops `pg_restore --single-transaction` into its staging database, which is then
dropped; the live database is untouched, spec 10 §10.3). The helpers are synchronous; an async host runs them on a blocking thread (e.g. `tokio::task::spawn_blocking`)
or a dedicated thread, as with `KdfRunner`. They emit no `VaultEvent` and need no `Vault` (a backup can be restored
on a machine whose vault is still sealed). Hashing (spec 10's `sha256` and `plain_sha256`) is the host's: it wraps `input` or `output` in a hashing adapter.
**Probe:** the age 0.12 calls (`age::x25519::Recipient::from_str`, `age::x25519::Identity::from_str`,
`Encryptor::with_recipients`, `wrap_output` + `finish`, `Decryptor::new` + `decrypt`) and that the error type
distinguishes "no matching keys" from header and payload failures — settled `confirmed` 2026-12-03 on age 0.13
(PZ-04-9, from the crate source and tijori-core's `age_crypt` tests): every call exists with that name;
`with_recipients` takes an iterator of `&dyn Recipient` and returns `Result<_, EncryptError>`, `decrypt` an iterator
of `&dyn Identity`. `DecryptError::NoMatchingKeys` is apart from `InvalidHeader`, `InvalidMac` and `UnknownFormat`;
payload failures come from the stream reader as `std::io::Error`. A passphrase identity whose key does not open the
scrypt stanza returns `DecryptionFailed`, which tijori also maps to `Age(NoMatchingIdentity)` (decision 39).
`x25519::Recipient` is deprecated in 0.13 (PZ-04-4).

```rust
pub enum AgeErrorKind { InvalidRecipient, PluginRecipient, UnsupportedRecipient, InvalidIdentity, PluginIdentity,
                        NoMatchingIdentity, Header, Payload, Io(std::io::ErrorKind) }
```
The age slot (§4.4) and `import` use the same `AgeRecipient` / `AgeIdentity` parsing rules; `UnsealInput::Age`'s
`identity` text is parsed with `AgeIdentity::parse`, and an age-slot decrypt failure is reported as
`UnsealFailReason::AgeDecrypt` / `BadCredential` (§5), not as `Age(_)`.

## 18. tijori-cli

Binary target: the package `tijori-cli` declares `[[bin]] name = "tijori" path = "src/main.rs"` (spec 00 crate map
row 16), so the built binary is `tijori`, not `tijori-cli`, and its integration tests use `CARGO_BIN_EXE_tijori`.
`tijori --version` prints `CARGO_PKG_VERSION` and exits 0. That is the workspace version: `0.0.0` in a local build,
and the version the release job stamps in a release build (spec 11 §8.2 step 3). Spec 11 §3.1 and §8.2 say which
milestone's binary first answers `--version`.

```
tijori [--db <file.redb> | --pg-url <url>] [--vault <uuid>] [--checkpoint-dir <dir>] [--scope <uuid>] [--json] <command>
  env: TIJORI_DB, TIJORI_PG_URL, TIJORI_VAULT, TIJORI_CHECKPOINT_DIR
  unlock (commands needing keys): [--slot <uuid>] [--keychain] [--age-identity <file>] [--passphrase-stdin]
```
Defaults: `--scope` = nil UUID; `--vault` optional when the store holds exactly one vault; checkpoint dir defaults to
`<db>.checkpoints/` for redb and is required for pg. Passphrases come from the TTY (`rpassword`
[research: deps Q7-support-crates]) or, with `--passphrase-stdin`, the first stdin line. Secret values are never
accepted in argv: `put`/`rotate` read from a TTY prompt (twice) or stdin; `--totp-uri-stdin` reads an `otpauth://`
URI. `--keychain` and `slot add-keychain` use the CLI's own `system::OsKeychain` (`keyring`, §1, §4.3), passed to
`VaultDeps.keychain`.

| command | effect |
|---|---|
| `init [--kdf-m-kib N --kdf-t N --kdf-p N]` | create vault with a passphrase slot |
| `status` | state, counter, checkpoint counter and age, slots (works sealed) |
| `slot list` / `slot add-passphrase` / `slot add-keychain` / `slot add-age <recipient>` / `slot remove <id>` / `passwd [--slot <id>]` | §4.5 |
| `put <handle> --kind bearer\|api-key\|basic\|web-login\|oauth2\|opaque [--header <name>] --pin <pin>… [--allow-wildcard] [--insecure-loopback] [--label <text>]` | new secret; `--pin` takes an origin (§10.1) or `env:NAME` |
| `rotate <handle> [--expect-version N]` | new value, same pins |
| `repin <handle> --pin <pin>… [--label <text>] [--expect-version N]` | new version, new pins |
| `delete <handle> [--expect-version N]` | tombstone |
| `list` / `show <handle>` / `history <handle>` | metadata only |
| `verify` | unseal, then check vault MAC, every head MAC, every current version's AAD (DEK and payload), slot digest, checkpoint; non-zero exit on any failure |
| `checkpoint show` / `checkpoint write` | inspect / force a checkpoint |
| `unseal-check [--accept-rollback] [--accept-missing-checkpoint]` | run the unseal comparison and, with flags, re-baseline |
| `rekey [--full] [--rotate-host-root [--accept-host-key-change]]` | §4.6 (prompts for each passphrase slot to keep). The CLI exports no previous host sub-keys, so with `--rotate-host-root` it first prints that every `derive_subkey` output changes and that data a host signed or MAC'd with them stops verifying unless that host performs the rotation itself (daromadar: its control rows and audit checkpoint key, spec 07 §9.5, spec 08 §7.2). It then requires the typed confirmation `rotate host root` at a TTY, or `--accept-host-key-change`. Without either it exits 2 and changes nothing |
| `export --to-recipient <age1…> \| --to-passphrase  --out <file>` / `import <file> [--on-conflict skip\|replace\|fail]` | §17 (feature `age`) |
| `scrub` | stdin → stdout through a `ScrubStream` (unseals first) |
| `exec --env <NAME>=<handle>… -- <program> [args…]` | runs the program with values injected through `EnvVarSink` (requires matching `env:` pins); its stdout/stderr pass through `ScrubStream` |
| `totp <handle>` | prints the current code for a WebLogin secret (TTY only) |
| `reveal <handle>` | prints plaintext (§11.1, feature `reveal`); refuses unless stdin and stdout are TTYs and a passphrase is typed at the TTY for this command and verified against a passphrase slot (never keychain, never an age identity, never `--passphrase-stdin`) |
| `kdf-bench [--m-kib N --t N --p N]` | times Argon2id |

Exit codes: 0 ok; 1 error; 2 usage; 3 sealed / bad credential / throttled; 4 integrity, quarantine or rollback;
5 not found; 6 pin, kind or target refused; 7 version conflict. `--json` prints descriptors (§8.2) and reports; no
command prints secret values except `reveal` and `totp`.

## 19. Host obligations (generic; the daromadar host's versions are in specs 06, 08, 12, 16)

1. Pass the target you are ABOUT to contact. For HTTP: call `use_secret` per request hop; do not follow redirects
   automatically with a credential attached; a redirect is a new target (no credential across redirects).
2. Resolve DNS and enforce IP policy yourself (N10); a pin match is not permission to connect.
3. Browser fills: read frame URL, ancestors, form action, submit override and input type from the live page
   immediately before filling; fill and submit in one step the model cannot observe or act during, and pause
   model page scripting on that page afterwards [research: priorart A1c].
4. Do not record secret-bearing browser sessions: Playwright has no masking for traces or HAR, and DOM snapshots
   store every input value [research: sandbox Q5a, Q5b]; stop tracing, HAR and video before a fill, or fill in a
   context that never records them; mask screenshots (N5).
5. Redact after fills: the Playwright MCP server echoes typed text in its generated-code result unless the text is a
   configured secret name, and its `--secrets` option "is a convenience and not a security feature"
   [research: sandbox Q9c, Q9d]; ARIA snapshots include input values, including password fields
   [research: sandbox Q4c]. Pass every result through `Scrubber` and drop field values of filled inputs. Values
   shorter than 8 bytes (TOTP codes, short passwords) are not in the global set: add the exact typed value to the
   browser session's `ScopedScrubber` inside the sink closure and run that session's results through its
   `ScopedStream` until the fill window closes (§12.7).
6. Pass every model-visible byte stream (tool output, logs, telemetry attributes) through a `ScrubStream` and call
   `finish()` at end of stream. Register every credential you mint and hand to a less-trusted process (per-turn
   bearer tokens, per-container proxy and relay credentials placed in a container's environment or arguments) with
   `register_ephemeral` before that process starts, and `remove_ephemeral` when it ends, so a model that prints
   its environment sees the marker, not the credential.
7. When the vault is Sealed, park work that needs a secret instead of failing it (the daromadar run status
   `waiting_unseal`, spec 12).
8. Disable core dumps for the process holding an unsealed vault (spec 10).
9. Credential swap at the egress boundary, outside the agent's sandbox, is the pattern Meta's Muse Sentinel uses
   [research: priorart A5]; tijori supplies the value, the host's proxy or HTTP client performs the swap.
10. `VaultObserver::on_event` is synchronous and not a durability point. A host that needs a durable record before
    plaintext is used implements `UseGate`. The vault awaits it on every sink and on `leak_matcher`, passing the
    verified version, so the host never looks up the version itself (daromadar: `vault.secret_used` written by
    `before_use`; an Err becomes `vault.use_denied{reason: audit_unavailable}`, spec 08 §4.5).
11. Map events to the host's own audit vocabulary without inventing strings. The daromadar mapping (spec 08 §4.5
    owns every `event_type`):

| `VaultEvent` | daromadar `event_type` |
|---|---|
| `Unsealed` | `vault.unsealed` |
| `UnsealFailed` | `vault.unseal_failed` (`BadCredential` → `bad_passphrase`, `SlotCorrupt` and `AgeDecrypt` → `slot_corrupt`, `KdfParamsOutOfBounds` → `kdf_params_rejected`, `KeychainUnavailable` → `keychain_unavailable`) |
| `Sealed` | `vault.sealed` (the host supplies `reason`) |
| `SecretUsed` | `vault.secret_used` (`sink` = `Sink::NAME` or `leak_scan`, `origin` = `target_origin`, `call_id` = `correlation`) |
| `UseDenied` | `vault.use_denied`; with `AuditUnavailable` → `vault.use_denied{reason: audit_unavailable}` |
| `Committed` with `Put`, `Repin` | `vault.secret_written`; with `Rotate`, `CasReplace`, `OAuth2Refresh` → `vault.secret_rotated`; with `Delete` → `vault.secret_deleted`; `Init`, slot, rekey and import ops → the events requested of spec 08 (Decision 32); `Rebaseline` → covered by `RollbackAccepted` |
| `RollbackDetected` | `vault.rollback_detected` |
| `RollbackAccepted`, `IntegrityAlarm`, `CheckpointWriteFailed` | requested of spec 08 (`vault.rollback_accepted`, `vault.integrity_alarm`, `vault.checkpoint_write_failed`) |
| `CheckpointWritten`, `ScrubberRebuilt` | none (telemetry only) |

12. Host-root rotation: on `rekey` with `rotate_host_root`, list in `RekeyOptions.export_previous` every
    `HostKeyLabel` that keys durable data (signatures, MACs). Before you use the new sub-key, verify each such value
    under the returned previous sub-key, and sign or MAC again under the new sub-key only the values that verify.
    Values that do not verify stay as they are and remain integrity findings: a rotation must never launder a
    forged row. Keep the previous sub-keys only until this is done, then drop them (they are `Zeroizing`).
    daromadar: spec 07 §9.5 "Host-root rotation" (control rows, `ControlStore::remac_rows` of spec 13, audit event
    `control.mac_rekeyed` of spec 08, test SEC-POL-06) and spec 08 §7.2 (checkpoint key endorsement).

## 20. Configuration and limits

```rust
pub struct VaultConfig {
    pub vault_id: Option<VaultId>,          // None: the store's only vault, or a new one at init
    pub kdf_policy: KdfPolicy,              // Standard
    pub require_checkpoint: bool,           // true
    pub extra_shared_suffixes: Vec<String>, // appended to §10.1 list
    pub scrub: ScrubConfig,
    pub unseal_backoff_after: u32,          // 5
}
pub struct VaultDeps { pub store: Arc<dyn VaultStore>, pub checkpoints: Arc<dyn CheckpointStore>,
    pub clock: Arc<dyn Clock>, pub entropy: Arc<dyn EntropySource>, pub ids: Arc<dyn IdGen>,
    pub kdf: Arc<dyn KdfRunner>,
    pub keychain: Option<Arc<dyn KeychainBackend>>, // None: keychain slots → Keychain(Unavailable) (§4.3)
    pub observer: Arc<dyn VaultObserver>,
    pub use_gate: Arc<dyn UseGate> }              // NoGate when the host keeps no durable use record (§3)
```

| limit | value |
|---|---|
| handle | brief §4 regex (≤ 140 bytes) |
| label | 200 bytes |
| pins per version | 1..=16 |
| material encoding | 64 KiB (Opaque bytes ≤ 16 KiB) |
| slots per vault | 16 |
| correlation string | 128 bytes |
| scrub min length (global set) | 8 bytes |
| scrub patterns (global set) | 200,000 |
| scoped pattern length | 4..=1,024 bytes |
| scoped patterns per `ScopedScrubber` | 64 |
| `LeakMatcher::from_value` value length | 4..=65,536 bytes |
| host key label | `^[a-z0-9][a-z0-9._-]{0,63}/v[0-9]{1,4}$` |

Errors (`TijoriError`, `thiserror`): `Uninitialized`, `AlreadyInitialized`, `Sealed`, `Quarantined(QuarantineReason)`,
`BadCredential`, `UnsealThrottled{retry_after_ms}`, `KdfParamsOutOfBounds`, `InvalidHandle`, `InvalidHostKeyLabel`,
`InvalidPin(PinError)`,
`NotFound`, `AlreadyExists`, `Tombstoned`, `KindMismatch{kind, sink}`, `TargetRejected{reason, target_origin}`,
`PinViolation{handle, sink, target_origin}`, `FieldRejected{reason}`, `NoTotp`, `AccessTokenExpired`,
`VersionConflict{current}`, `Integrity(IntegrityWhat)`, `CheckpointLagging`, `AuditUnavailable`, `Limits(LimitWhat)`,
`Unsupported(&'static str)`, `FeatureDisabled(&'static str)`, `Entropy`, `Keychain(KeychainErrorKind)`,
`Age(AgeErrorKind)`, `Store(StoreError)`. `LimitWhat::{ScrubPatterns, Slots, Pins, Label, Material, Correlation,
ScopedLabel, ScopedPatternLength, ScopedPatterns, ScopedPatternExpired, LeakValueLength}`. A unit test enumerates every
variant (including `AuditUnavailable` and every `UseDenyReason`, `AuditUnavailable` among them) and asserts its
`Display` and `Debug` contain none of a set of planted secret strings. `tijori-cli` passes `NoGate`, so it never
sees `AuditUnavailable`.

## Tests

Fast tier (`cargo nextest run -p tijori-core --lib`, `KdfPolicy::TestOnly` with m_kib = 8, `SeededEntropy`,
`FixedClock`, `MemVaultStore`):
- `canon_*`: encoder rules; decoder rejects unknown, missing, out-of-order tags and trailing bytes.
- `aad_vectors_a1_a2_a3`: exact bytes and SHA-256 of §7.3; pin sorting and dedupe.
- `aad_tamper_each_field`: for each of tags 3–10, change the row or requested value → `Integrity(DekWrap)` before
  any payload decrypt; swap wrapped DEKs between two versions and between two handles → `Integrity`.
- `hkdf_vectors`, `head_mac_vector`, `host_subkey_stable_across_rekey`, `host_subkey_changes_on_rotate_host_root`.
- `rekey_exports_previous_subkeys`: `rekey{rotate_host_root, export_previous: [L]}` returns the seed that
  `derive_subkey(L)` gave before the rekey; without `rotate_host_root` the list is empty. With
  `export_previous: [daromadar.audit-checkpoint-sign/v1, daromadar.control-mac/v1]` both previous seeds are returned
  in list order, each differs from the `derive_subkey` output for the same label after the rekey, and a value MAC'd
  with the old control-mac seed verifies under the returned seed and not under the new sub-key.
- `host_key_label_validation`: every row of the §6 label table, including acceptance of
  `daromadar.audit-checkpoint-sign/v1` and `daromadar.control-mac/v1` and rejection of
  `daromadar.audit.checkpoint-sign.v1`; `derive_subkey` while Sealed → `Err(Sealed)`.
- `slot_*`: passphrase wrong/right; params tampered → bad credential; params out of bounds rejected before KDF (a
  counting `KdfRunner` sees zero calls); keychain via `MemKeychain`; `VaultDeps.keychain = None` → keychain unseal
  and `add_slot(Keychain)` return `Keychain(Unavailable)` while a passphrase slot still opens the vault; age slot
  (feature `age`); last-slot removal refused; removed slot re-inserted → `Quarantined(SlotSetChanged)`.
- `list_while_sealed`: `list`, `describe` and `history` while Sealed and while Quarantined return `Ok` with every
  `verified = false` (never `Err(Sealed)`); Uninitialized → `Err(Uninitialized)`; Unsealed → `verified = true`
  except a handle whose wrapped DEK was tampered.
- `state_machine_table`: one test per row of §5, including throttle timings with `FixedClock`.
- `rollback_old_version_row`: rotate v1→v2, restore the v1 row with its original wrapped DEK via
  `MemVaultStore::tamper_version` → use still yields v2; forcing head.current = 1 without a valid MAC →
  `Quarantined(HeadMacInvalid)` on refresh.
- `rollback_old_head_row`: restore a previously valid head (MAC valid) → heads digest mismatch → quarantine.
- `rollback_whole_db`: `snapshot`, two more commits, `restore_snapshot`, re-open and unseal → `RollbackDetected`;
  with `accept_rollback` via passphrase → Unsealed and checkpoint re-baselined; via keychain → refused.
- `rollback_live_process`: restore snapshot while unsealed → next `use_secret` → `Quarantined`.
- `tombstone_undo_detected`, `checkpoint_missing`, `checkpoint_bad_signature`, `checkpoint_lagging_blocks_writes`,
  `checkpoint_never_lowered` (`FileCheckpointStore` in a temp dir, feature `fs`).
- `rekey_plain_rewraps_in_place`: plain rekey with `rotate_host_root = false` and `full = false`. Versions keep
  their numbers and payload_ct. Every wrapped_dek and dek_nonce changes. Old-MK unwrap fails. Use, re-open and
  unseal with the new slot succeed. `derive_subkey` is unchanged. A tampered `expected_wrapped_dek` (concurrent
  `MemVaultStore::tamper_version`) fails the rekey with nothing applied.
- `rekey_crash_before_checkpoint_replace`: inject a `CheckpointStore` whose write fails once, after a plain rekey
  (host-root rotation off) and after a full rekey. Re-open and unseal → Unsealed (not Quarantined), and a catch-up
  checkpoint is signed by the new key. Second case: a checkpoint signed by the previous key with counter ≥
  `checkpoint_key_since` → `Quarantined(CheckpointInvalid)`. Third case: a file signed by a key two rekeys old →
  `CheckpointInvalid`.
- `rekey_refused_while_checkpoint_lagging`: with `require_checkpoint = false` and a failed checkpoint write,
  rekey → `CheckpointLagging` and no change.
- `pin_canonical_vectors`, `pin_creation_rejections`, `pin_match_vectors` (§10.3, all 37 rows),
  `shared_suffix_list`, `wildcard_cc_sld_heuristic`, `wildcard_one_label_only` (`a.example.com` matches,
  `a.b.example.com` and `example.com` do not).
- `pin_check_states`: `Vault::pin_check` agrees with `match_origin` and with the step-6 decision of `use_secret` for
  every §10.3 row; `verified = false` while Sealed; `Err(Uninitialized)` before init; zero AEAD operations.
- `descriptor_flags`: `has_username` for BasicAuth and WebLogin only; `has_totp` follows the WebLogin kind param; a
  payload whose TOTP presence disagrees with the kind param → `Integrity(Payload)`.
- `leak_matcher_forms`: `LeakMatcher::from_value` finds each form of §12.2 for an 8+ byte value and only the raw form
  for a 5-byte value; 3 bytes → `Limits(LeakValueLength)`; `Vault::leak_matcher` while Sealed → `Err(Sealed)`, on a
  rotated handle matches only the current value, and emits `SecretUsed{sink: "leak_scan"}`.
- `browser_fill_checks`: cross-origin child frame, login frame in a foreign top page, foreign form action,
  foreign submit override, `javascript:` action, wrong input type per role, path-prefix mismatch, all-good case
  (top-level, empty `ancestor_urls`).
- `kind_sink_matrix`: every cell of §11.1.
- `use_path_order`: a kind mismatch or pin violation performs zero AEAD operations (instrumented counter) and
  emits `UseDenied`; a tampered row pin that passes the pin check fails at the DEK unwrap with zero payload decrypts.
- `use_gate_receives_delivered_version`: a scripted store rotates v1→v2 between a host-side `list` and
  `use_secret`; the gate records version 2, and the delivered value is v2's.
- `use_gate_failure_releases_nothing`: for each of the six sinks and `leak_matcher`, a failing gate means `f` is
  never invoked, the result is `AuditUnavailable`, `UseDenied{AuditUnavailable}` is emitted, `SecretUsed` is not
  emitted, and no matcher is returned.
- `header_name_parse`: `HeaderName::parse("X-Api-Key").as_str() == "x-api-key"`; every refused name of §8.1, an
  empty name, a 65-byte name and a non-token character → error.
- `oauth2_cas`: two concurrent refresh commits on v3 → one v4, one `VersionConflict{current: 4}`; access token expiry.
- `totp_rfc6238_vectors` (18 values), `totp_six_digits`, `base32_cases`, `otpauth_parse_cases`, `totp_rejects_hotp`.
- `scrub_variants_detected`: every variant of §12.2 found when embedded at offsets 0–5 in random text.
- `scrub_split_exhaustive`: for a corpus of 40 inputs (≤ 96 bytes each, containing secrets in every variant, adjacent
  and overlapping matches, near-misses), every single split point and every pair of split points: stream output ==
  one-shot output; `held() <= L − 1` after every push.
- `scrub_rotation_next_push`, `scrub_superseded_retention_expires`, `scrub_ephemeral_expiry`, `scrub_eof_flush`,
  `scrub_short_values_skipped`, `scrub_long_value_windows`, `scrub_keep_vs_full_seal`.
- `scrub_ephemeral_userinfo_url`: a 43-character base64url token registered as `proxy:<id>` is redacted inside
  `http://<id>:<token>@egress:3128` and in `env`-style `HTTPS_PROXY=…` lines; `remove_ephemeral` stops redaction at
  the next push; an ephemeral value of 7 bytes is skipped and counted.
- `scrub_session_short_pattern_scoped`: a 6-digit code and a 5-byte password added to `scoped("browser:s1")` are
  replaced by `[REDACTED:scoped:browser:s1]` in that set's `scrub` and `stream`, including when split across chunks.
- `global_set_unaffected`: after adds to a scoped set, `Scrubber::scrub` and `Scrubber::stream` leave the same
  values unchanged, `generation()` and the `ScrubberRebuilt` pattern count are unchanged, and a second
  `scoped("browser:s2")` does not redact them; the global `min_len` stays 8.
- `scoped_bounds`: 3-byte value → `Limits(ScopedPatternLength)`, 4 bytes ok, 1,025 bytes rejected, 65th live pattern
  → `Limits(ScopedPatterns)`, bad label → `Limits(ScopedLabel)`, already-expired value → `Limits(ScopedPatternExpired)`.
- `scoped_raw_only`: the base64, percent and JSON forms of a scoped value are not redacted.
- `scoped_expiry_remove_clear`: with `FixedClock`, a pattern stops matching after `expires_at_ms`; `remove` and
  `clear` take effect at the next push; `len()` reflects all three; clones share the set.
- `scoped_split_exhaustive`: the §12.3 corpus plus scoped values of 4–7 bytes adjacent to vault secrets; for every
  single and pair split point, `ScopedStream` output == `ScopedScrubber::scrub`; `held()` bound after every push.
- `scoped_unaffected_by_seal`: `seal(Full)` empties the global stage; the scoped stage still redacts its values.
- `errors_never_contain_secrets`: every `TijoriError` and `VaultEvent` rendered with planted secrets.
- `material_not_clone_debug_redacted` (doc tests with `compile_fail` for `Clone` / `Serialize`; `Debug` of
  `SecretString` / `SecretBytes` is exactly `<redacted len=N>`).
- `reveal_requires_fresh_passphrase` (feature `reveal`): wrong passphrase → `BadCredential`; a vault unsealed by the
  keychain slot still needs the passphrase; without the feature the method does not exist. This is a
  `compile_fail` doctest emitted only under `#[cfg_attr(not(feature = "reveal"), doc = "```compile_fail …```")]`,
  and it runs in `cargo test --workspace --doc --exclude tijori-cli` (spec 11 §7.1), where `reveal` is off. The
  positive feature-on cases run in tijori-core's `#[cfg(all(test, feature = "reveal"))]` unit tests. Every other
  `compile_fail` doctest that asserts a feature-gated item is absent uses the same `cfg_attr(not(feature = …))`
  pattern.
- `assert_vault_store_contract!(MemVaultStore::new)`.
- `export_import_roundtrip` (feature `age`), `import_is_one_commit`.
- Backup streams (feature `age`, in-memory `Cursor`s, a test identity generated once and stored under
  `crates/tijori-core/testdata/age/`): `age_stream_roundtrip` (0 bytes, 1 byte, 64 KiB − 1, 64 KiB, 64 KiB + 1 and
  1 MiB inputs decrypt to the same bytes; both functions return the plaintext length; the output starts with the
  binary age header line `age-encryption.org/v1`); `age_stream_wrong_identity` (a second identity →
  `Age(NoMatchingIdentity)` and an empty output); `age_stream_truncated_or_tampered` (output cut at the last chunk
  boundary, one flipped payload byte, trailing bytes → `Age(Payload)`; a flipped header byte → `Age(Header)` or
  `Age(NoMatchingIdentity)`); `age_recipient_parse` (valid `age1…` ok; a plugin recipient → `PluginRecipient`; an
  `ssh-ed25519` key → `UnsupportedRecipient`; garbage → `InvalidRecipient`); `age_identity_parse` (comments and
  blank lines ignored; `AGE-PLUGIN-…` → `PluginIdentity`; two keys, zero keys → `InvalidIdentity`; `recipient()`
  matches the file's public key comment); `age_stream_io_errors` (a failing reader and a failing writer →
  `Age(Io(kind))`); `age_errors_never_contain_keys` (Display/Debug of every `AgeErrorKind` and of `AgeIdentity`
  contain no secret-key text).

Slow tier (`::slow::` module filter): real Argon2id defaults unseal; passphrase export and import (feature `age`:
age calibrates the scrypt work factor to about one second, for encryption and decryption alike); proptest of §10.2
with 100,000 generated URLs;
proptest of scrubber split equivalence with random secrets, random chunkings and up to 1,000 patterns; scrub set
build benchmark with 10,000 secrets (benchmark target, dev machine); fuzz-style decode of every canon record type
with random bytes (no panics).

Integration tier:
- `tijori-pg/tests/integration/main.rs` (target name `integration`): `assert_vault_store_contract!` against PostgreSQL ≥ 16 (`DAROMADAR_IT_PG_URL`,
  fresh schema per test), migration idempotency, `grant_app` (= spec 13 §4.3's generic rule for schema `tijori`) lets
  the app role commit but not run DDL or write `tijori._migrations`, concurrent commits from two pools.
- `tijori-redb/tests/integration/main.rs` (target name `integration`): contract against a temp-file database and `InMemoryBackend`; reopen after drop.
- `tijori-cli/tests/cli.rs`: init → put (stdin) → list → verify → rotate → exec (env injected, output scrubbed) →
  export/import (feature `age`) → copy the redb file, mutate, restore the copy → `unseal-check` exits 4; run a
  second `tijori` process against the same store while the first holds a vault open → CAS conflict handled;
  `reveal` with piped stdin or stdout, or with `--keychain` / `--age-identity` / `--passphrase-stdin`, exits non-zero
  and prints nothing; `rekey --rotate-host-root` with piped stdin and without `--accept-host-key-change` prints the
  host-key warning, exits 2 and leaves the vault row and every `derive_subkey` output unchanged; with the flag it
  rotates and the sub-keys change.
- Manual, gated by `TIJORI_IT_KEYCHAIN=1`: keychain slot through `tijori-cli`'s `OsKeychain` on macOS and Linux
  Secret Service (also the Probe of §4.3); the daromadar-daemon impl has the same test in its own crate.
- `cargo tree -p tijori-core --all-features -e normal` contains no `keyring`, `zbus` or `security-framework`
  (checked by spec 00's `cargo xtask dag` rules, which run with `--all-features`).
- The resolved features of `tijori-core` in the closures of `daromadar-daemon` and `daromadar-cli` never contain
  `reveal` or `testkit` (spec 00 release check).

## Out of scope for v1

- HOTP, WebAuthn/passkeys, payment cards.
- Hardware-backed keys (Secure Enclave, TPM) and `mlock`.
- Multi-user vaults, sharing, per-secret ACLs inside tijori (authorisation is the host's policy engine).
- Scrubbing of images, hex/base32/compressed forms.
- Garbage collection of destroyed version metadata rows.

## Decisions taken in this spec

1. Engine scope id is `ScopeId` (opaque UUID); AAD field 4 carries the host's workspace id. `ScopeId::DEFAULT` = nil
   UUID for standalone CLI use.
2. tijori canon v1 = `"TJRI"` + 0x01 + `tag:u8 len:u32 BE value` fields in increasing tag order (mirrors the shape of
   daromadar `canon`, own magic); AAD field list and test vectors as in §7.
3. Pins and label are bound into AAD and immutable per version; `repin`/relabel create a new version.
4. HKDF salt = vault id; purpose labels `dek-wrap`, `head-mac`, `checkpoint-sign`, `host/<label>`.
5. Host sub-keys derive from a separate wrapped `host_root` so they survive `rekey`; rotated only on request.
6. Vault checkpoints are Ed25519-signed with a key derived from MK and written after every commit; the pg/redb
   `checkpoints` table is an informational copy.
7. Heads digest is a full recomputation per commit; XOR-incremental digests rejected (linear-combination attack).
8. Every use checks the store counter (one cheap read) to catch live rollback and stale caches.
9. Argon2id defaults m = 64 MiB, t = 3, p = 4 with accepted ranges in §4.2; no passphrase Unicode normalisation.
10. Keychain slot stores a random slot key (not MK); age slot binds vault and slot ids inside the age plaintext.
11. `age`, `fs`, `reveal`, `testkit` are default-off features of `tijori-core` instead of extra crates (`testkit`
    is the engine-wide test-utility feature name, resolution A10). `age` is enabled by `tijori-cli` and by
    `daromadar-daemon`'s feature `age`, which `daromadar-cli` turns on by default (backups, resolution B4/B10;
    spec 00 rows 31–32); its duplicate RustCrypto versions were `[bans]` skips with reasons until decision 39
    moved `age` to 0.13.
    There is no
    `keychain` feature: `tijori-core` holds only the `KeychainBackend` trait (async, `async_trait`) and
    `MemKeychain`; `OsKeychain` (`keyring`) lives in the `system` modules of `tijori-cli` and `daromadar-daemon`,
    matching spec 00's crate map and its `keyring` ban wrapper, because the DAG and deny checks run with
    `--all-features`. No `tijori-keychain` crate is introduced.
12. `SealMode::KeepScrubber` is the default seal; `Full` clears patterns.
13. Sinks: added `OAuth2RefreshSink` (needed for the token-endpoint request); sinks are sealed types delivering owned
    zeroizing values to an `AsyncFnOnce` closure.
14. EnvVar pins (`env:NAME`) are the only way to use `EnvVarSink`; `Opaque` secrets are env-only.
15. `http` pins only for loopback IP literals with `insecure_loopback`; trailing-dot and userinfo targets are
    rejected, not normalised; wildcard pins match exactly one label below the base (resolution B4), never the apex,
    and cannot carry a path prefix.
16. Shared-hosting suffix list and two-letter-ccTLD second-level heuristic built in (no PSL).
17. Scrubber: values > 1,024 bytes use overlapping 256-byte raw windows; superseded values retained in memory for
    24 h; ephemeral host patterns supported; marker text `[REDACTED:<handle>]`.
18. Own small base64/percent/JSON/base32 encoders in `tijori_core::encode` (no extra crates).
19. `tijori reveal` and `tijori totp` exist for the owner, TTY-only; `tijori exec` and `tijori scrub` added as Unix
    tools. `reveal` (resolution B4) is CLI-only, needs an interactive TTY and a passphrase freshly typed and
    re-verified against a passphrase slot (never keychain or age), lives behind the `reveal` feature that only
    `tijori-cli` enables, and is never reachable through the daromadar daemon, API or console.
20. Unseal throttle: exponential after 5 failures, capped at 60 s, in memory.
21. `rotate` destroys the previous DEK immediately (no grace window).
22. Short exposed values are handled by a separate per-session pattern set, `Scrubber::scoped(label) ->
    ScopedScrubber` with `add(value, expires_at_ms)`: 4..=1,024 bytes, raw form only, at most 64 patterns, applied
    only by that set's own `scrub`/`stream` after the global pass, never merged into the global set, matched by
    tijori's own scan over zeroizing buffers (wiped on removal, expiry or last drop), independent of seal. The
    global `min_len` stays 8. The name follows specs 06 and 14 (`ScopedScrubber`); a `Scrubber::session(extra)`
    shape was considered and not used, because a fill adds values one at a time with their own expiry.
23. `list`, `describe` and `history` work while Sealed or Quarantined and return `verified = false` descriptors
    from unverified metadata; they never fail with `Sealed` (hosts such as spec 16 `vault_list_handles` rely on it).
24. `HostKeyLabel::parse` enforces `^[a-z0-9][a-z0-9._-]{0,63}/v[0-9]{1,4}$` with no normalisation; the daromadar
    audit checkpoint seed uses `daromadar.audit-checkpoint-sign/v1` (spec 08 §7.2).
25. Ephemeral (global) patterns keep the 8-byte minimum; `expires_at_ms = i64::MAX` means "until removed"; hosts
    register every credential they place in a less-trusted process's environment (spec 06 proxy credentials).
26. The daromadar control-row MAC key is `derive_subkey("daromadar.control-mac/v1")` (resolution B7); like every
    host sub-key it is unavailable while Sealed or Quarantined.
27. `WebLogin` records TOTP presence in its kind param (`totp`), so `HandleDescriptor.has_totp` comes from
    AAD-bound metadata; `has_username` is derived from the kind. Kind names `bearer`, `api-key`, `basic`,
    `web-login`, `oauth2`, `opaque` and `Sink::NAME` strings (`http_header`, `basic_auth`, `browser_fill`, `totp`,
    `env_var`, `oauth2_refresh`) are fixed; hosts reuse them.
28. The pin matcher is public (`match_origin`, `Vault::pin_check`) so a host's policy input uses the same algorithm
    as the use path; canonical pins always carry an explicit port.
29. `LeakMatcher` (§12.8) serves owner-run leak scans: §12.2 forms, own zeroizing scan, current version only, emits
    `SecretUsed{sink: "leak_scan"}`.
30. `RekeyOptions.export_previous` returns the old host sub-keys on `rotate_host_root` so hosts can endorse new keys
    (spec 08 §7.2) and re-MAC data keyed by them (spec 07 §9.5 "Host-root rotation"); plain `rekey` leaves host
    sub-keys unchanged. tijori keeps no copy of the old host_root after the commit, so the returned seeds are the
    only route to the old sub-keys (§4.6, §19 item 12).
34. The `tijori` CLI exports no previous sub-keys, so `rekey --rotate-host-root` warns that host-signed and
    host-MAC'd data stops verifying and requires the typed confirmation `rotate host root` or
    `--accept-host-key-change` (exit 2 otherwise). tijori cannot tell which host uses a vault (no lateral
    coupling), so it warns every user rather than refusing for daromadar vaults only; a daromadar owner rotates
    through the daemon, which exports `daromadar.control-mac/v1` and `daromadar.audit-checkpoint-sign/v1`.
31. App-role grants for schema `tijori` use spec 13 §4.3's generic engine rule (resolution A14); `grant_app` issues
    the same statements for standalone use.
32. `VaultEvent` carries typed reasons (`UnsealFailReason`, `UseDenyReason`, `CommitOp`) and the §19 table maps them
    to spec 08 §4.5 strings. Events this spec needs that spec 08 does not list yet are requested of spec 08:
    `vault.created`, `vault.rollback_accepted`, `vault.integrity_alarm`, `vault.checkpoint_write_failed`,
    `vault.key_slots_changed`
    (slot add/remove, passphrase change), `vault.rekeyed`, `vault.imported`; plus the `secret_used` sink values
    `oauth2_refresh`, `leak_scan` and the `use_denied` reasons `quarantined`, `kind_mismatch`, `target_rejected`,
    `field_rejected`, `integrity`.
33. Backup encryption (resolution B10) is a pair of synchronous stream functions under feature `age`,
    `age_encrypt_to(&AgeRecipient, &mut dyn Read, &mut dyn Write) -> Result<u64, _>` and
    `age_decrypt_with(&AgeIdentity, &mut dyn Read, &mut dyn Write) -> Result<u64, _>` (§17.2): binary age format,
    exactly one native X25519 recipient, plugin and SSH recipients and plugin identities rejected, no file or
    network I/O in tijori-core, no `Vault` or unsealed state needed. The recipient is a parsed `AgeRecipient`
    rather than the `&str` the requesting specs proposed, so a host validates `backup.age_recipient` once at
    config load with the same parser (spec 10 rejects plugin recipients there). `AgeIdentity` is parsed from the
    identity file's contents (the host reads the file) and zeroizes its key on drop. `AgeErrorKind` is defined
    here (it was named but not listed before).
35. Durable use records go through an injected `UseGate` (`VaultDeps.use_gate`, `async_trait`), not through
    `VaultObserver` or the sink closure: the vault awaits `before_use(UseRecord)` after decrypting and before
    building the delivery (§11.2 step 9) and before building a `LeakMatcher` (§12.8), passing the version it
    verified at step 4, because most `Delivered` types carry no version and a host-side lookup can race a
    rotation. An `Err` (`UseGateError`, no text) zeroizes the plaintext, emits `UseDenied{AuditUnavailable}` and
    returns `TijoriError::AuditUnavailable` without calling `f`. `NoGate` (always Ok) is used by `tijori-cli` and
    tests. daromadar writes `vault.secret_used` in `before_use` (spec 08 §4.5).
36. Plain rekey rewraps DEKs in place through a conditional `rewrap_versions` batch. The vault row keeps the
    previous checkpoint pubkey and the counter at which the key changed, so a crash between the DB commit and the
    checkpoint replacement recovers as a lagging checkpoint, not as quarantine. `checkpoint_prev_pubkey` and
    `checkpoint_key_since` are vault-MAC fields 10 and 11 (§9.1) and columns of `tijori.vaults` in migration 0001;
    rekey refuses with `CheckpointLagging` while the current checkpoint is unwritten, whatever
    `require_checkpoint` says, so only one previous key is ever needed.
37. `HeaderName` is tijori's own validated lowercase newtype (`parse`, `as_str`); tijori-core does not depend on
    the `http` crate, and `HeaderDelivery`'s fields are `pub` so hosts convert with `as_str()` (spec 06 §7.3).
38. `BrowserFillTarget.submit_override` is the formaction of the HTML default button (tree order, form owner,
    including `form=` controls outside the form) and `form_action` comes from the action attribute, never a
    named-property lookup; an empty `ancestor_urls` is accepted only on the host's assertion that the frame is
    top-level (§11.3). tijori cannot observe the page, so these are host duties stated in the contract.

39. `age` moved from 0.12 to 0.13 (agent's choice on the lead's instruction, 2026-12-03, branch `m3-tijori-core`;
    the spec 00 §12 row is the lead's spec 00 decision). age 0.12.1 pulled RUSTSEC-2026-0387 (crypto-bigint 0.5
    timing) and RUSTSEC-2026-0620 (curve25519-dalek 4), which are never ignored; 0.13.0 clears both, sits on the
    workspace's RustCrypto line (so the `[bans]` skips of decision 11 are gone), and leaves only RUSTSEC-2026-0374
    (basic-toml, unmaintained, build time only), ignored in spec 00 §6 with a reason and a review date. age 0.13
    deprecates the classic X25519 recipient in favour of its hybrid post-quantum one (`age1pq1…`); tijori keeps
    native X25519 keys as §4.4 and §17.2 specify: tijori-core enables age's feature `legacy` (PZ-04-4) and allows
    the deprecation lint at one type alias. A post-quantum recipient has the `age1<name>1…` form, so
    `AgeRecipient::parse` refuses it as `PluginRecipient`, and an `AGE-SECRET-KEY-PQ-1…` line is `InvalidIdentity`
    (open question 1). A wrong export passphrase opens no stanza and is `Age(NoMatchingIdentity)`, like a wrong
    identity. A passphrase export uses age's scrypt recipient with the work factor age calibrates to about one second
    on the exporting machine; import accepts up to age's limit (that factor plus four).
40. `Vault::reveal` (feature `reveal`, §11.1) runs the `UseGate` and emits events like a sink use, with the sink name
    `"reveal"` in the `UseRecord`, in `SecretUsed` and in `UseDenied` (agent's choice, the lead, 2026-12-03). The
    name is not a `Sink::NAME`; no daromadar build enables `reveal`, so spec 08 needs no value for it.
41. The store has no multi-row snapshot read (§14), so a load (unseal, refresh, export) reads the vault row, the
    slots, the heads and the current versions in separate calls and counts the read only when the store counter
    after it equals the vault row's counter; a read torn by another process's commit is repeated up to three times,
    then fails with `Store(Backend(_))`, never with a quarantine. Unseal verifies every MAC and digest and compares
    the checkpoint before it decrypts any payload (§5 unseal row). Everything unseal compares comes from one settled
    view, within the same three attempts: the slot it opened from its first slot list must be byte-identical in the
    consistent read, or else (a rekey, passphrase change or slot removal committed in between) it opens a slot again
    from that read's slots; and a failed checkpoint comparison counts only when the store counter, read again after
    the checkpoint file, still equals the read's counter, or else the read is repeated. The file is written only
    after its commit (§9.5), so a checkpoint newer than the read always comes with a higher counter. A MAC or digest
    failure on such a read, and a comparison failure on a settled counter, still quarantine (an accept flag
    re-baselines only such a settled failure); a view that never settles fails with `Store(Backend(_))` and leaves
    the vault as it was. A use whose step 4, 7 or 8 check fails while the counter moved re-runs from step 1 instead
    of marking the handle `Corrupt`. When the reload after a successful commit fails, the committed values enter the
    scrub set at once and the next sync reloads although the counters agree. Sink checks that could fail after the
    `UseGate` (TOTP config, header name, a non-UTF-8 `Opaque` value for `EnvVarSink`) run before it. `list`,
    `describe`, `history` and `pin_check` fall back to unverified rows when the sync inside them fails (decision
    23). (Agent's choice, 2026-12-03, from the M3a review and, for the settled unseal view, its third round; no
    adapter needs a snapshot read.)
42. `FileCheckpointStore::write` takes an exclusive advisory lock (`std::fs::File::lock`, stable since Rust 1.89,
    below the 1.94 MSRV; `flock` on macOS and Linux) on `<dir>/tijori-<vault_id>.lock` and holds it from the
    never-lower check to the rename (§9.5). Without it, two processes that commit one after the other could each
    read the old file, and the slower one could replace checkpoint N+1 with N or rename the other's temp file away.
    The lock file stays in the directory; readers take no lock, because the rename is atomic. (Agent's choice,
    2026-12-04, from the third M3a review round; no new dependency.)

## Changes from the Gemini draft

- "Zero-knowledge" → "LLM-blind"; the daemon holds plaintext while unsealed and the scrubber keeps patterns in
  memory [consult: agy Q9] [consult: codex Part 1 specs/04].
- Passphrase-derived KEK with a separate `age` path (two different keys) → random MK in key slots (passphrase,
  keychain, age) [consult: agy Q9] [consult: codex Q9].
- Canonical-JSON AAD → length-prefixed binary canon with purpose labels, vault id and sorted pins, plus test vectors
  [consult: agy Q9] [consult: codex Q9].
- Unauthenticated `is_active` flag (a DB writer could reactivate a revoked version) → MAC'd heads with
  `current_version`, `min_version`, tombstone; DEKs destroyed on rotation; signed external checkpoint; documented
  rollback limits [consult: agy Part 1 specs/04] [consult: codex Part 1 specs/04].
- Generic `CredentialReceiver` with arbitrary output → sealed, operation-specific sinks [consult: codex Part 1 specs/04].
- `page.url()`-only host check → frame, ancestors, form action, submit override and field type checks
  [consult: agy Q9] [research: priorart A1c].
- `*.githubusercontent.com` example wildcard (matches attacker content) → wildcards opt-in, shared-hosting suffixes
  refused, and a wildcard covers exactly one label below its base [consult: agy Q9].
- Host-only `allowed_domains` → origin pins (scheme + host + port, optional path prefix), IDN via `url`, test-vector
  table; IP-literal pins allowed only as exact pins.
- Scrubber: min length 6 → 8; stateless `scrub_text` → `ScrubStream` with `longest − 1` holdback, EOF flush,
  rebuild via ArcSwap; documented limits [consult: agy Q9] [consult: codex Q9]. The "HMAC/prefix fingerprint table"
  is dropped. Values below 8 bytes (TOTP codes, short passwords typed into a page) are covered only by a per-session
  `ScopedScrubber` (≥ 4 bytes, raw only), so the global set never redacts short strings everywhere
  [consult: codex Q9].
- The keychain slot (new; the Gemini draft had no OS-keychain unseal) is defined by a core trait; the `keyring`
  implementation sits at the composition roots, not in `tijori-core` (spec 00 DAG and ban rules).
- "Traces masked" assumptions removed; host must not record fills (Playwright has no trace/HAR masking)
  [research: sandbox Q5a].
- `CustomField` → `Opaque` (env-only); `ApiKeyHeader` carries its header name in the kind; `SecretMaterial` is a typed
  enum instead of one struct with optional fields.
- RustCrypto line moved to chacha20poly1305 0.11 / argon2 0.6 / hkdf, hmac 0.13 / sha2 0.11; `age` 0.12 optional
  because it duplicates the older line [research: deps Q1-rustcrypto]; `totp-rs` not used.
- Tables renamed into schema `tijori` (`vaults`, `key_slots`, `secret_heads`, `secret_versions`, `checkpoints`);
  `tijori_vault_header` canary removed (the slot AEAD tag verifies the credential).
- Added: threat model, seal state machine, redb layout, `VaultStore` contract macro, CLI, export/import, age
  backup stream helpers for the host's encrypted backups (resolution B10).

## Open questions

The three earlier questions (`tijori reveal`, wildcard depth, `age` duplicates) are settled by resolution B4
(Decisions 11, 15, 19). No pending-owner item (resolution sheet section C) touches this spec.

1. Post-quantum age keys (owner, raised 2026-12-03 with decision 39). age 0.13 recommends its hybrid post-quantum
   recipients (`age1pq1…`, ML-KEM-768 with X25519) for new keys and deprecates X25519 ones. Should age slots,
   exports and the backup helpers accept them, and should new keys be post-quantum by default? Until decided, tijori
   accepts X25519 only (§4.4, §17.2).
2. Cross-process rekey (owner or lead, raised 2026-12-03 by the M3a review). After one process rekeys, another
   process that is still unsealed with the old MK cannot verify the new vault MAC at its next refresh and quarantines
   with `VaultMacInvalid` (fail closed); leaving that quarantine needs a passphrase or age unseal with an accept
   flag, so an unattended keychain-only daemon stays stopped. §5 does not say whether a foreign rekey should seal
   (re-unseal with any slot) or quarantine. Until decided, it quarantines.
3. Export proof and record (owner or lead, raised 2026-12-04 by the third M3a review round). `Vault::export` (§17.1)
   releases a plaintext-equivalent copy of every secret to any recipient or passphrase the caller names. It needs no
   fresh passphrase (decision 19's `reveal` does), passes no `UseGate` and emits no `VaultEvent`, and
   `daromadar-cli` turns the `age` feature on by default (decision 11). Options: (a) require a freshly typed
   passphrase proof and a `UseGate` record with sink name `"export"`; (b) move export and import behind a feature
   that only `tijori-cli` enables, as `reveal` is (spec 00 R8(d)); (c) keep today's API and record the accepted
   risk, with the host recording exports itself. Until decided, export behaves as §17.1 says (no proof, no gate, no
   event).
