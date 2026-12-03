# tijori: LLM-blind secret vault (developer guide, chapter 6b)

tijori (تجوری, "strongbox") keeps the secrets an AI agent needs (API keys, passwords, OAuth2 tokens, TOTP seeds)
out of the model's view. The model, and every text that reaches it, sees only handles such as
`vault://github/deploy_token`; plaintext is released only to trusted host code, through a typed sink, after the
target has been checked against the secret's pins. It is a standalone library (`MIT OR Apache-2.0`). This chapter is
for two readers:

- **people embedding tijori** in their own project: read [What you get](#1-what-you-get), [The model in five
  minutes](#2-the-model-in-five-minutes), [Getting started](#3-getting-started) and [Pitfalls](#6-pitfalls);
- **contributors** changing tijori itself: read everything, then [spec 04](../../specs/04-TIJORI-VAULT.md) in full
  before touching code.

> **Status:** `tijori-core` is available from milestone M3a. The PostgreSQL and redb stores (`tijori-pg`,
> `tijori-redb`) and the `tijori` command-line tool (`tijori-cli`) are planned for M3b. The `age` feature (age key
> slots, export/import, backup streams) is in `tijori-core`. The [tijori-core README](../../crates/tijori-core/README.md)
> is the API reference and has a complete, runnable example. Spec 04 is the normative text when anything here
> disagrees.

## 1. What you get

| crate | what it is | I/O | status |
|---|---|---|---|
| `tijori-core` | key slots, envelope crypto, MAC'd heads and signed checkpoints, pins, typed sinks, TOTP, the stream scrubber, `VaultStore` + `MemVaultStore`, the contract macro (feature `testkit`) | none (feature `fs`: one checkpoint file per vault) | available (M3a) |
| `tijori-pg` | `PgVaultStore` over schema `tijori` | PostgreSQL | planned (M3b) |
| `tijori-redb` | `RedbVaultStore` in one redb file | file | planned (M3b) |
| `tijori-cli` | the `tijori` binary: `init`, `put`, `list`, `rotate`, `exec`, `scrub`, `verify`, … | yes | planned (M3b) |

What tijori defends (spec 04 §2.2): the model never sees plaintext (handles only, sinks only, errors and events
without values, a scrubber on outputs); a copy of the database reveals nothing (random master key in key slots,
Argon2id, one data key per version, XChaCha20-Poly1305); a database writer cannot change a row, move a ciphertext,
widen a pin or roll a secret back without detection (AAD binding, MAC'd heads and vault row, a signed checkpoint
outside the database); phishing targets are refused before decryption (exact-origin pins).

What it does not defend (spec 04 §2.3): a compromised host process or same-user malware; scripts of a page the host
filled; values shorter than 8 bytes in the global scrubber; encodings other than raw, base64, percent and JSON;
images; a rollback to a state at or after the last checkpoint; an attacker who can rewrite both the database and the
checkpoint directory; DNS and IP policy.

## 2. The model in five minutes

### 2.1 Keys

```text
key slots (any one opens the vault)
  passphrase: KEK = Argon2id(passphrase, salt, stored and bounded params) ─┐
  keychain:   KEK = 32 random bytes in the OS keychain (host-supplied)   ─┴─ XChaCha20-Poly1305(KEK, MK, AAD_slot)
MK (32 random bytes, never stored unwrapped)
  ├─ KWK = HKDF(MK, "dek-wrap")         wraps every data key and the host root
  ├─ HMK = HKDF(MK, "head-mac")         MACs the heads and the vault row
  └─ CSK = HKDF(MK, "checkpoint-sign")  Ed25519 seed for checkpoints
host_root (wrapped by KWK; survives rekey) ── derive_subkey("<label>/vN") for the host's own keys
DEK (one per secret version) ── XChaCha20-Poly1305(DEK, material, AAD_payload)
```

A passphrase change re-wraps 48 bytes; `rekey` replaces the MK and re-wraps every data key in place.

### 2.2 Rows and what binds them

| row | carries | protected by |
|---|---|---|
| version | kind, kind param, pins, label, wrapped data key, ciphertext | the AAD: vault, scope, handle, version, kind, kind param, sorted pins, label |
| head | current and minimum version, tombstone, kind | HMAC under HMK |
| vault | counter, digests over all heads and all slots, checkpoint keys, wrapped host root | HMAC under HMK |
| checkpoint (a file outside the database) | counter and the two digests | Ed25519 signature |

Every mutation is one commit with a compare-and-swap on the counter. At unseal, and whenever the store counter moved,
tijori re-verifies everything; a failure quarantines the vault and drops the keys.

### 2.3 The use path

`use_secret(sink, request, closure)` checks, in this order: state, store counter, head, version row, kind × sink,
target and pins, then unwraps the data key, decrypts, awaits the host's `UseGate`, builds the delivery and runs the
closure. Nothing is decrypted for a wrong kind or a refused target, and a tampered pin fails at the unwrap.

## 3. Getting started

Add the crate and follow the [README example](../../crates/tijori-core/README.md#a-complete-example): build
`VaultDeps` (store, checkpoint store, clock, entropy, ids, KDF runner, optional keychain, observer, use gate),
`Vault::open`, `init` once, then `unseal` in later processes. Production code uses `system::SystemClock`,
`system::OsEntropy`, `system::UuidV7Gen` and, with feature `fs`, `system::FileCheckpointStore` in a directory the
database cannot write or restore. Several processes may share that directory: each checkpoint write holds a lock on
`tijori-<vault_id>.lock` there, so a slower writer never replaces a newer file. Until `tijori-pg` and `tijori-redb`
exist, `MemVaultStore` is the only store (not durable).

## 4. Testing your code

Enable `testkit` in dev-dependencies: `FixedClock`, `SeededEntropy`, `SeqIdGen`, `RecordingObserver` and
`KdfPolicy::TestOnly` (Argon2id from 8 KiB) make vault tests deterministic and fast; `MemVaultStore`'s tamper hooks
let you play the database writer; `assert_vault_store_contract!` checks your own `VaultStore`.

## 5. Contributing

- Tests sit next to the code: `src/vault/tests/` (one file per area), `src/scrub/tests/`, and the SEC-VLT rows of
  spec 14 in `src/vault/tests/redteam/`. `cargo nextest run -p tijori-core --lib` is the fast tier;
  `--profile slow` adds the real Argon2id defaults, 100,000 pin-matcher cases, 2,048 scrubber cases and canon
  fuzzing.
- The fast tier has a 100 ms budget per test. The exhaustive scrubber split tests are one test per corpus input for
  that reason (spec 04 Tests, `scrub_split_exhaustive_*`).
- `tijori-core` is under the `Fast95` coverage gate. Only `src/system.rs` reads the OS clock or random source.
  The `age` crate draws its own randomness (file keys, ephemeral X25519 keys) and times its scrypt calibration
  inside the dependency; tijori's age tests therefore check round trips and errors, not fixed bytes. The age tests
  need `--features age` (or `--all-features`); a passphrase export test sits in the slow tier because age's
  scrypt cost is tuned to about one second.
- The store has no snapshot read, so a load re-reads when another process committed in the middle (spec 04
  decision 41); a store adapter does not need a transaction across its read calls. Unseal compares only a settled
  view: if the slot it opened changed before the row read, it opens the slot again from that read, and a checkpoint
  newer than the read (the store counter moved after it) means "read again", not "rollback".
- Every value that may be secret lives in a zeroizing buffer; plaintext types have no `Clone`, `Display` or
  `Serialize`, and their `Debug` prints `<redacted len=N>`.

## 6. Pitfalls

- **Passing the wrong target.** Pass the URL you are about to contact, once per request hop. Never follow a redirect
  with a credential attached: the redirect target is a new target.
- **Trusting a pin as network policy.** Pins match names, not addresses; resolve DNS and block private ranges in your
  egress code.
- **Skipping the scrubber.** Run every model-visible byte stream through a `ScrubStream` and call `finish()`; register
  credentials you mint (`register_ephemeral`) before a less-trusted process can print them.
- **Sealing with `Full` by habit.** `SealMode::KeepScrubber` keeps scrubbing outputs of sessions that received secrets
  earlier; `Full` is for process exit.
- **Restoring a database backup.** It looks like an attack (`Quarantined(RollbackDetected)`); accept it with
  `accept_rollback` through a passphrase slot, which re-baselines the counter.
