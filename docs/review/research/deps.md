# Research track: Rust dependency versions and licenses

Read-only fact-check of the Gemini-drafted specs, run on 2026-11-29 against primary sources.
Each decision-critical finding was then re-checked by an independent skeptic agent;
its verdict and any correction are shown under the finding. Findings are research notes,
not decisions: the decisions are in the specs.

## Summary

Checked live on 2026-11-29 through the crates.io API (license read from the max_stable_version record), rustsec.org, project CHANGELOGs/READMEs on raw.githubusercontent.com, and docs.rs. Most pins are behind. These breaking changes matter:
- sqlx 0.9 (MSRV 1.94) removed the combined "runtime-tokio-rustls" feature.
- reqwest 0.13 renamed "rustls-tls" to "rustls" and now uses aws-lc-rs by default.
- OpenTelemetry moved from 0.28 to 0.33, with tracing-opentelemetry at 0.34.
- RustCrypto moved to a new line: chacha20poly1305 0.11, argon2 0.6, sha2 0.11, hkdf/hmac 0.13, rand 0.10, getrandom 0.4.
- redb 5 is out (an Option<&str> encoding change, and the chrono feature was dropped).
- chrono was declared unmaintained by RUSTSEC-2026-0543 (issued 2026-11-17).
- fred is MIT, not BSD-3. BSD-3-Clause is the license of the `redis` crate. fred has had no release or commit since 2025-02-27.
- rust-version 1.85 is too low. Current releases need: sqlx 1.94, roaring/redb 1.90, uuid/cedar 1.89, sha2 0.11.2, totp-rs 6, proptest 1.12 and fastembed 1.88.
- License failures against the allowlist: webpki-roots / webpki-root-certs are CDLA-Permissive-2.0 (no longer MPL-2.0), and option-ext is MPL-2.0. Optional or feature-gated risks: dot-parser is GPL-2.0-or-later (petgraph dot_parser feature) and aws-lc-fips-sys is OpenSSL (fips feature).
TABLE crate | spec | latest | license:
tokio | 1.44 | 1.54.1 | MIT
async-trait | 0.1 | 0.1.92 | MIT OR Apache-2.0
futures | 0.3 | 0.3.34 | MIT OR Apache-2.0
serde | 1.0 | 1.0.229 | MIT OR Apache-2.0
serde_json | 1.0 | 1.0.154 | MIT OR Apache-2.0
toml | 0.8 | 1.2.3+spec-1.1.0 (MAJOR) | MIT OR Apache-2.0
thiserror | 2.0 | 2.0.21 | MIT OR Apache-2.0
bytes | 1.10 | 1.12.2 | MIT
uuid | 1.15 | 1.29.3 (msrv 1.89) | Apache-2.0 OR MIT
chrono | 0.4 | 0.4.45 UNMAINTAINED | MIT OR Apache-2.0
arc-swap | 1.7 | 1.9.5 | MIT OR Apache-2.0
slotmap | 1.0 | 1.1.1 | Zlib
roaring | 0.10 | 0.12.0 (breaking, msrv 1.90) | MIT OR Apache-2.0
half | 2.4 | 2.7.1 | MIT OR Apache-2.0
sqlx | 0.8 | 0.9.1 (breaking, msrv 1.94) | MIT OR Apache-2.0
fred | 10.0 | 10.1.0 (last release 2025-02-27) | MIT
redb | 2.4 | 5.0.0 (MAJOR x3) | MIT OR Apache-2.0
petgraph | 0.7 | 0.8.3 (breaking) | MIT OR Apache-2.0
hnsw_rs | 0.3 | 0.3.5 | MIT/Apache-2.0
fastembed | 4 | 7.8.0 (MAJOR x3, msrv 1.88) | Apache-2.0
qdrant-client | 1.13 | 1.20.0 | Apache-2.0
chacha20poly1305 | 0.10 | 0.11.0 (breaking) | Apache-2.0 OR MIT
argon2 | 0.5 | 0.6.0 (breaking) | MIT OR Apache-2.0
age | 0.11 | 0.12.1 (breaking) | MIT OR Apache-2.0
zeroize | 1.8 | 1.9.2 | Apache-2.0 OR MIT
totp-rs | 5.6 | 6.0.0 (MAJOR, msrv 1.88) | MIT
aho-corasick | 1.1 | 1.1.5 | Unlicense OR MIT
sha2 | 0.10 | 0.11.2 (breaking, msrv 1.88) | MIT OR Apache-2.0
hkdf | 0.12 | 0.13.0 (breaking) | MIT OR Apache-2.0
rand_core | 0.6 | 0.10.1 (breaking) | MIT OR Apache-2.0
cedar-policy | 4.4 / "4.14.1" | 4.15.0 (msrv 1.89) | Apache-2.0
bollard | 0.18 | 0.21.1 (breaking) | Apache-2.0
axum | 0.8 | 0.8.9 | MIT
tower | 0.5 | 0.5.3 | MIT
tower-http | 0.6 | 0.7.1 (0.6.11 latest 0.6) | MIT
maud | 0.27 | 0.27.0 | MIT OR Apache-2.0
hyper | 1.6 | 1.13.0 | MIT
reqwest | 0.12 | 0.13.5 (breaking) | MIT OR Apache-2.0
tracing | 0.1 | 0.1.44 | MIT
tracing-subscriber | 0.3 | 0.3.23 | MIT
opentelemetry | 0.28 | 0.33.1 (breaking) | Apache-2.0
opentelemetry_sdk | 0.28 | 0.33.1 | Apache-2.0
opentelemetry-otlp | 0.28 | 0.33.1 | Apache-2.0
opentelemetry-semantic-conventions | - | 0.33.1 | Apache-2.0
tracing-opentelemetry | 0.29 | 0.34.0 | MIT
clap | 4.5 | 4.6.10 (msrv 1.85) | MIT OR Apache-2.0
proptest | 1.6 | 1.12.0 (msrv 1.88) | MIT OR Apache-2.0
tokio-test | 0.4 | 0.4.6 | MIT
insta | 1.42 | 1.49.0 | Apache-2.0
hmac | - | 0.13.0 | MIT OR Apache-2.0
rand | - | 0.10.4 | MIT OR Apache-2.0
getrandom | - | 0.4.3 | MIT OR Apache-2.0
croner | - | 5.0.1 | MIT
cron | - | 0.17.0 | MIT OR Apache-2.0
saffron | - | 0.1.0 (2021) | "non-standard"
chrono-tz | - | 0.10.4 | MIT OR Apache-2.0
jiff | - | 1.0.3 | Unlicense OR MIT
url | - | 2.5.9 | MIT OR Apache-2.0
idna | - | 1.1.0 | MIT OR Apache-2.0
keyring | - | 4.2.0 | MIT OR Apache-2.0
rpassword | - | 7.5.5 | Apache-2.0
rcgen | - | 0.14.10 | MIT OR Apache-2.0
cargo_metadata | - | 0.23.1 | MIT
cargo-deny | - | 0.22.2 (msrv 1.95) | MIT OR Apache-2.0
cargo-llvm-cov | - | 0.9.2 | Apache-2.0 OR MIT
cargo-nextest | - | 0.9.152 | Apache-2.0 OR MIT

## Findings

### Q0-msrv — rust-version 1.85 with edition 2024 works with the pinned dependency set

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** weakened

Edition 2024 needs 1.85, which is fine. But the rust_version field on current crates.io releases is: sqlx 0.9.1 "1.94.0"; roaring 0.12.0 "1.90.0"; redb 5.0.0 "1.90"; uuid 1.29.3 "1.89.0"; cedar-policy 4.15.0 "1.89"; fastembed 7.8.0 "1.88"; sha2 0.11.2 "1.88"; totp-rs 6.0.0 "1.88"; proptest 1.12.0 "1.88"; keyring 4.2.0 "1.88.0"; rcgen 0.14.10 "1.88"; cargo_metadata 0.23.1 "1.86.0". The sqlx CHANGELOG for 0.9.0 says: "the supported Rust version for this release cycle is 1.94.0". The local toolchain is `rustc 1.100.1 (20ddd0171 2026-11-25)`, read from ~/.cargo/bin/rustc. It is not on PATH in this shell. The only rustup components installed are cargo, rust-std and rustc: no clippy, rustfmt or llvm-tools.

**Spec impact proposed:** Set rust-version = "1.94" or higher, since sqlx 0.9 is the highest-MSRV dependency. Alternatively, pin an MSRV-compatible older line for each crate. Add a setup step: rustup component add clippy rustfmt llvm-tools-preview.

**Skeptic correction:** The MSRV numbers are correct (sqlx 0.9.1 1.94.0, roaring 0.12.0 1.90.0, redb 5.0.0 1.90, uuid 1.29.3 1.89.0, cedar-policy 4.15.0 1.89, fastembed 7.8.0 1.88, sha2 0.11.2 1.88, totp-rs 6.0.0 1.88, proptest 1.12.0 1.88, keyring 4.2.0 1.88.0, rcgen 0.14.10 1.88, cargo_metadata 0.23.1 1.86.0). But rust-version 1.85 is only in conflict if the pins are moved to the current releases. The older pins in the draft, such as sqlx 0.8 (whose 0.8.6 release carries no rust_version), are not shown to fail on 1.85. 'Refuted' overstates this. The point is that rust-version must be raised to at least 1.94 if the spec adopts sqlx 0.9, or to 1.90 without sqlx 0.9 but with redb 5 or roaring 0.12. The local toolchain is rustc 1.100.1 (20ddd0171 2026-11-25).

<details><summary>Skeptic evidence</summary>

I re-queried the crates.io API for every MSRV figure and they match, apart from the sqlx CHANGELOG quote below. sqlx 0.9.1 reports rust_version 1.94.0, and 0.8.6 reports none. The sqlx CHANGELOG (main) line 192 says: 'the supported Rust version for this release cycle is 1.94.0'. ~/.cargo/bin/rustc --version gives 'rustc 1.100.1 (20ddd0171 2026-11-25)'. 'which rustc' found nothing. The rustup toolchain stable-x86_64-apple-darwin lists the components cargo, rust-std and rustc. I did not check clippy, rustfmt and llvm-tools individually, and none appear in that list. I did not test whether the old pins build on 1.85.

</details>

Sources: https://crates.io/api/v1/crates/sqlx; https://raw.githubusercontent.com/launchbadge/sqlx/main/CHANGELOG.md; local: ~/.cargo/bin/rustc --version; rustup component list --installed

### Q1-sqlx — sqlx 0.8 with features runtime-tokio-rustls, postgres, uuid, chrono, json, macros, migrate

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

The latest release is 0.9.1 (2026-11-18); the last 0.8.x is 0.8.6. The 0.9 CHANGELOG says: "Deleted deprecated combination runtime+TLS features (e.g. `runtime-tokio-native-tls`)". The 0.9.1 feature list has no runtime-tokio-rustls. It has runtime-tokio, tls-rustls (= tls-rustls-ring = tls-rustls-ring-webpki), tls-rustls-ring-native-roots, tls-rustls-aws-lc-rs, tls-rustls-aws-lc-rs-native-roots, tls-native-tls and tls-none. The README says "runtime-tokio: Use the tokio runtime without enabling a TLS backend". sqlx-core's _tls-rustls-ring-webpki pulls webpki-roots ^1, which is CDLA-Permissive-2.0. Default features: ["any","macros","migrate","json"]. "macros" enables sqlx-core/offline. Offline compile-time macros work: "Invoking `prepare` saves query metadata to `.sqlx`"; use "cargo sqlx prepare --workspace" and "cargo sqlx prepare --check" in CI. sqlx-cli README: "set the `SQLX_OFFLINE` environment variable to `true`". 0.9 adds an optional sqlx.toml (feature "sqlx-toml"). There is no jiff feature; the time crates supported are chrono and time.

**Spec impact proposed:** Use sqlx = { version = "0.9", default-features = false, features = ["runtime-tokio", "tls-rustls-ring-native-roots", "postgres", "uuid", "json", "macros", "migrate", "time" (or "chrono")] }. native-roots avoids webpki-roots. Commit the .sqlx directory and set SQLX_OFFLINE=true in CI.

Sources: https://crates.io/api/v1/crates/sqlx/0.9.1; https://raw.githubusercontent.com/launchbadge/sqlx/main/CHANGELOG.md; https://raw.githubusercontent.com/launchbadge/sqlx/main/README.md; https://raw.githubusercontent.com/launchbadge/sqlx/main/sqlx-cli/README.md

### Q1-otel — opentelemetry / opentelemetry_sdk / opentelemetry-otlp 0.28 with tracing-opentelemetry 0.29

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Latest: opentelemetry, opentelemetry_sdk, opentelemetry-otlp and opentelemetry-semantic-conventions are all 0.33.1 (2026-10-09, Apache-2.0, msrv 1.75). tracing-opentelemetry is 0.34.0 (MIT) and depends on `opentelemetry ^0.33.0`. So the compatible set is otel 0.33.x with tracing-opentelemetry 0.34.x. The otlp CHANGELOG lists many **Breaking** items between 0.28 and 0.33. Examples: "Removed `ExportConfig`, `HasExportConfig`, `with_export_config()`..." (0.32); "Removed `reqwest-rustls-webpki-roots` feature"; "Removed the deprecated `tls` feature alias". otlp 0.33.1 default features: ["http-proto","reqwest-blocking-client","trace","metrics","logs","internal-logs"]. TLS options: "reqwest-rustls" (enables reqwest/rustls, which means aws-lc-rs), or "grpc-tonic" + "tls-ring" / "tls-roots". opentelemetry_sdk has an "rt-tokio" feature.

**Spec impact proposed:** Pin opentelemetry = opentelemetry_sdk = opentelemetry-otlp = opentelemetry-semantic-conventions = "0.33" and tracing-opentelemetry = "0.34". Use default-features = false on otlp and choose http-proto + reqwest-client or grpc-tonic explicitly. Upgrade the whole family together.

Sources: https://crates.io/api/v1/crates/tracing-opentelemetry/0.34.0/dependencies; https://crates.io/api/v1/crates/opentelemetry-otlp/0.33.1; https://raw.githubusercontent.com/open-telemetry/opentelemetry-rust/main/opentelemetry-otlp/CHANGELOG.md

### Q1-http — axum 0.8, tower 0.5, tower-http 0.6, hyper 1.6, maud 0.27 (axum), reqwest 0.12 (rustls-tls)

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

axum 0.8.9 (MIT) needs axum-core ^0.5.5 and tower ^0.5.2, with optional tower-http ^0.6.8. maud 0.27.0 (2025-02-02) has its axum feature on `axum-core ^0.5`, so it works with axum 0.8. tower is 0.5.3. hyper is 1.13.0. tower-http latest is 0.7.1, but reqwest 0.13.5 hard-depends on `tower-http ^0.6.8` and axum on ^0.6.8; the latest 0.6 is 0.6.11. reqwest is 0.13.5. Its CHANGELOG v0.13.0 says: "`rustls` is now the default TLS backend"; "`rustls` crypto provider defaults to aws-lc instead of _ring_. (`rustls-no-provider` exists...)"; "`rustls-tls` has been renamed to `rustls`"; "rustls roots features removed, `rustls-platform-verifier` is used by default"; "`query` and `form` are now crate features". So the feature reqwest/rustls-tls no longer exists in 0.13.

**Spec impact proposed:** Compatible set: axum 0.8.9, tower 0.5.3, tower-http 0.6.11 (stay on 0.6 to avoid a duplicate until reqwest/axum move to 0.7), hyper 1.13, maud 0.27 { features=["axum"] }, reqwest 0.13 { default-features=false, features=["rustls" | "rustls-no-provider", "http2", "json", ...] }. To use ring, choose rustls-no-provider and install the ring CryptoProvider.

Sources: https://crates.io/api/v1/crates/axum/0.8.9/dependencies; https://crates.io/api/v1/crates/maud/0.27.0/dependencies; https://crates.io/api/v1/crates/reqwest/0.13.5; https://raw.githubusercontent.com/seanmonstar/reqwest/master/CHANGELOG.md

### Q1-rustcrypto — chacha20poly1305 0.10, argon2 0.5, sha2 0.10, hkdf 0.12, rand_core 0.6 are current

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

New RustCrypto line: chacha20poly1305 0.11.0 (aead ^0.6, cipher ^0.5); argon2 0.6.0 (password-hash ^0.6 → rand_core ^0.10, getrandom ^0.4); sha2 0.11.2 (digest ^0.11); hkdf 0.13.0 and hmac 0.13.0 (digest ^0.11.2); rand 0.10.4 (rand_core ^0.10, getrandom ^0.4); getrandom 0.4.3. All are MSRV 1.85, except sha2 0.11.2 at 1.88. Coupling conflict: age 0.12.1 and age-core 0.12.0 still require chacha20poly1305 ^0.10, hkdf ^0.12, hmac ^0.12, sha2 ^0.10 and rand ^0.8. Meanwhile sqlx-postgres 0.9.1 requires hkdf ^0.13, hmac ^0.13, sha2 ^0.11 and rand ^0.10, and totp-rs 6.0.0 requires hmac ^0.13 and sha2 ^0.11. So duplicate RustCrypto lines are unavoidable if age is used.

**Spec impact proposed:** Pin chacha20poly1305 0.11, argon2 0.6, sha2 0.11, hkdf 0.13, hmac 0.13, rand 0.10 (rand_core 0.10, getrandom 0.4). In deny.toml allow the age-driven duplicates through [bans] skip entries (sha2 0.10, hkdf 0.12, hmac 0.12, chacha20poly1305 0.10, rand 0.8 and so on) instead of multiple-versions=deny. Or drop age from the vault.

Sources: https://crates.io/api/v1/crates/chacha20poly1305/0.11.0/dependencies; https://crates.io/api/v1/crates/age/0.12.1/dependencies; https://crates.io/api/v1/crates/sqlx-postgres/0.9.1/dependencies; https://crates.io/api/v1/crates/totp-rs/6.0.0/dependencies

### Q1-other-majors — Other pins (toml 0.8, redb 2.4, petgraph 0.7, fastembed 4, roaring 0.10, bollard 0.18, totp-rs 5.6, age 0.11) are current

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

toml is 1.2.3+spec-1.1.0. 0.9.0 broke serde into a default `serde` feature and changed ordering; 1.0.0 was released 2026-02-11. redb is 5.0.0 (see Q3). petgraph is 0.8.3. fastembed is 7.8.0; its default features are ["onnx","ort-download-binaries-native-tls","hf-hub-native-tls","image-models","onig"] and it pins `ort =2.0.0-rc.15`, still a pre-release. roaring is 0.12.0. bollard is 0.21.1, with default features ["http","pipe"] and no TLS; feature "ssl" = rustls/ring and "aws-lc-rs" is separate. totp-rs is 6.0.0. age is 0.12.1. qdrant-client is 1.20.0; it needs tonic ^0.14.6 and prost ^0.14.3 and has no build-dependencies, so protoc is not needed.

**Spec impact proposed:** Update the pins: toml 1, redb 5, petgraph 0.8, fastembed 7 (default-features=false, features=["onnx","ort-download-binaries-rustls-tls","hf-hub-rustls-tls"]), roaring 0.12, bollard 0.21, totp-rs 6, age 0.12, qdrant-client 1.20, uuid 1.29 (features v7, serde).

Sources: https://crates.io/api/v1/crates/fastembed/7.8.0; https://crates.io/api/v1/crates/qdrant-client/1.20.0/dependencies; https://raw.githubusercontent.com/toml-rs/toml/main/crates/toml/CHANGELOG.md; https://crates.io/api/v1/crates/bollard/0.21.1

### Q2-fred-license — fred is a "BSD-3" Valkey/Redis client

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

crates.io fred 10.1.0 license: "MIT". The repository Cargo.toml has `license = "MIT"` and the repo contains LICENSE-MIT. The BSD-3-Clause license belongs to the `redis` crate: redis 1.8.3, license "BSD-3-Clause", updated 2026-11-23. fred's last release is 10.1.0 (2025-02-27), and the newest commit timestamp in the GitHub commits atom feed is also 2025-02-27T14:50:53Z. That is about 21 months with no activity. It still has 3,626,920 recent downloads. fred depends on rand ^0.8, and its "enable-rustls" feature uses aws_lc_rs; "enable-rustls-ring" uses ring.

**Spec impact proposed:** Correct the fred license to MIT. Add a maintenance-risk note, and consider redis 1.8 (BSD-3-Clause, active) as the alternative. With fred, use features ["enable-rustls-ring"] or enable-rustls, never enable-native-tls or vendored-openssl.

Sources: https://crates.io/api/v1/crates/fred; https://raw.githubusercontent.com/aembke/fred.rs/main/Cargo.toml; https://github.com/aembke/fred.rs/commits/main.atom; https://crates.io/api/v1/crates/redis

### Q2-webpki — MPL-2.0 is needed only for webpki-roots

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

webpki-roots 0.26.0 was "MPL-2.0". webpki-roots 0.26.11 and 1.0.12 are "CDLA-Permissive-2.0", and webpki-root-certs 1.0.12 is also "CDLA-Permissive-2.0". CDLA-Permissive-2.0 is not in the allowlist, so `cargo deny check licenses` fails wherever it appears. Pulled in by: sqlx tls-rustls / tls-rustls-ring-webpki / tls-rustls-aws-lc-rs (webpki-roots ^1); tonic tls-webpki-roots (webpki-roots ^1.0.10); bollard "webpki". rustls-platform-verifier 0.7.1 (reqwest 0.13 default) depends on webpki-root-certs ^1 only for cfg(target_arch = "wasm32"). cargo-deny docs: "By default, cargo-deny will consider every single crate that is resolved by cargo, including target specific dependencies", so it is flagged unless [graph] targets is set. Separately, option-ext 0.2.0 really is "MPL-2.0". It arrives via dirs-sys 0.5 ← dirs 6 ← hf-hub 0.5 ← fastembed (hf-hub features).

**Spec impact proposed:** Replace the MPL-2.0 note with [[licenses.exceptions]] { name = "webpki-roots" / "webpki-root-certs", allow = ["CDLA-Permissive-2.0"] } (or avoid them with native-roots features) and { name = "option-ext", allow = ["MPL-2.0"] }. Set [graph] targets to the real platforms (x86_64/aarch64 linux and darwin).

Sources: https://crates.io/api/v1/crates/webpki-roots; https://crates.io/api/v1/crates/webpki-roots/0.26.0; https://crates.io/api/v1/crates/rustls-platform-verifier/0.7.1/dependencies; https://crates.io/api/v1/crates/dirs-sys/0.5.0/dependencies; https://embarkstudios.github.io/cargo-deny/checks/cfg.html

### Q2-license-sweep — License strings of well-known transitive deps

- **Verdict:** new_info (confidence high)

These PASS with the allowlist: ring 0.17.14 "Apache-2.0 AND ISC"; aws-lc-rs 1.19.0 "ISC AND (Apache-2.0 OR ISC)"; aws-lc-sys 0.39+ (current 0.47.0) "ISC AND (Apache-2.0 OR ISC) AND Apache-2.0 AND MIT AND BSD-3-Clause AND (Apache-2.0 OR ISC OR MIT) AND (Apache-2.0 OR ISC OR MIT-0)"; rustls "Apache-2.0 OR ISC OR MIT"; unicode-ident "(MIT OR Apache-2.0) AND Unicode-3.0"; encoding_rs "(Apache-2.0 OR MIT) AND BSD-3-Clause" (reqwest charset); ryu "Apache-2.0 OR BSL-1.0"; zerocopy "BSD-2-Clause OR Apache-2.0 OR MIT"; foldhash "Zlib"; r-efi "MIT OR Apache-2.0 OR LGPL-2.1-or-later"; tinyvec "Zlib OR Apache-2.0 OR MIT"; subtle, x25519-dalek, curve25519-dalek, sha1_smol and bindgen "BSD-3-Clause"; matchit 0.8.4 (axum) "MIT AND BSD-3-Clause"; self_cell "Apache-2.0 OR GPL-2.0-only" (fluent); tiny-keccak "CC0-1.0" (lalrpop build dep of cedar-policy-core); ar_archive_writer "Apache-2.0 WITH LLVM-exception"; ICU4X crates "Unicode-3.0"; libloading "ISC"; jiff, memchr and aho-corasick "Unlicense OR MIT"; whoami and wasite (sqlx-postgres) "Apache-2.0 OR BSL-1.0 OR MIT". These FAIL or are risky: xxhash-rust "BSL-1.0" (not found in the examined trees); dot-parser "GPL-2.0-or-later" (only with petgraph feature dot_parser, which is not default); aws-lc-sys ≤0.38 and aws-lc-fips-sys "... AND OpenSSL" (only with old lockfiles or a fips feature); saffron "non-standard". The deprecated "MIT/Apache-2.0" slash form appears in hnsw_rs, anndists, cpu-time, hpke, type-map, unicode-security, rawpointer and others.

**Spec impact proposed:** Allowlist is fine as written except for the CDLA-Permissive-2.0 and MPL-2.0 exceptions. Never enable petgraph/dot_parser or rcgen/fips. Add [bans] deny = [{ crate = "openssl-sys" }, { crate = "aws-lc-fips-sys" }, { crate = "native-tls" }].

Sources: https://crates.io/api/v1/crates/aws-lc-sys; https://crates.io/api/v1/crates/matchit/0.8.4; https://crates.io/api/v1/crates/dot-parser/0.5.1; https://crates.io/api/v1/crates/xxhash-rust; https://crates.io/api/v1/crates/cedar-policy-core/4.15.0/dependencies

### Q2-openssl-paths — Pure rustls with openssl-sys banned is achievable with the listed crates

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

It is achievable only with non-default features: (1) fastembed defaults include "ort-download-binaries-native-tls" (ort/tls-native → ureq native-tls) and "hf-hub-native-tls". ort-sys offers "tls-rustls". (2) fred: "enable-native-tls" and "vendored-openssl". (3) sqlx: "tls-native-tls". (4) reqwest: "native-tls*" (no longer default in 0.13). The default rustls provider is aws-lc-rs in reqwest 0.13 ("rustls" = "__rustls-aws-lc-rs"), fred enable-rustls, and rcgen aws_lc_rs (rcgen default = ["crypto","pem","ring"]). Using both ring and aws-lc-rs works but doubles crypto C code, and aws-lc-sys needs a C toolchain (cmake not verified). tokenizers' default "onig" builds the C library onig_sys (MIT).

**Spec impact proposed:** Pick ONE rustls provider for the workspace. ring: reqwest rustls-no-provider, sqlx tls-rustls-ring-native-roots, fred enable-rustls-ring, bollard ssl, otlp tls-ring. Spell out default-features=false for fastembed, reqwest and otlp. Use the cargo-deny bans wrappers field if a crate must keep aws-lc-rs.

Sources: https://crates.io/api/v1/crates/fastembed/7.8.0; https://crates.io/api/v1/crates/ort-sys/2.0.0-rc.15; https://crates.io/api/v1/crates/fred/10.1.0; https://crates.io/api/v1/crates/reqwest/0.13.5

### Q3-redb — redb 2.4 (elsewhere "redb v5")

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Current redb is 5.0.0 (2026-11-18), license "MIT OR Apache-2.0", msrv 1.90, dependencies just libc plus optional log and uuid. The README says: "Stable and maintained. The file format is stable, and a reasonable effort will be made to provide an upgrade path". Upgrade history: 2.0.0 had a "Major file format change ... not backwards compatible with 1.x". 2.6 added `Database::upgrade()` for the v3 format, and 3.0.0 "Removes support for file format v2. Use `Database::upgrade()`, in redb 2.6, to migrate". In 4.0.0 the "Legacy" type was removed. 5.0.0 says "The encoding of `Option<&str>`, `Option<String>`, `Option<bool>`, and `Option<char>` has been changed ... will fail to open with `TableTypeMismatch`" (use `Option<Legacy<T>>`). It also says "Remove the `chrono_v0_4` feature, because the `chrono` crate is no longer maintained", plus file locking changes and many API breaks (KeyRange, compact(CompactionMode), FileBackend::new). An in-memory backend exists: docs.rs redb 5.0.0 backends module lists `InMemoryBackend` and `FileBackend`.

**Spec impact proposed:** Pin redb = "5" everywhere and remove "2.4". Use redb::backends::InMemoryBackend with Builder::create_with_backend for tests. Avoid Option<&str>-style Value encodings in hand-written Value impls, or version TypeNames. Document that a redb major bump may need a copy-migration.

Sources: https://raw.githubusercontent.com/cberner/redb/master/CHANGELOG.md; https://raw.githubusercontent.com/cberner/redb/master/README.md; https://docs.rs/redb/5.0.0/redb/backends/index.html

### Q4-cedar — cedar-policy 4.4 / "v4.14.1"; API for schema parse, validation, annotations, partial eval

- **Verdict:** partially_correct (confidence high)

Current is 4.15.0 (2026-11-16), Apache-2.0, rust_version "1.89". Signatures from docs.rs 4.15.0: (a) `Schema::from_cedarschema_str(src: &str) -> Result<(Self, impl Iterator<Item = SchemaWarning>), CedarSchemaError>` (also from_cedarschema_file and from_json_str); PolicySet implements FromStr, plus `from_str_with_depth_limit`. (b) `Validator::new(schema: Schema)` and `validate(&self, pset: &PolicySet, mode: ValidationMode) -> ValidationResult`. ValidationMode has Strict, plus Permissive (feature permissive-validate) and Partial (feature partial-validate, "experimental"). (c) `Authorizer::is_authorized(&self, r: &Request, p: &PolicySet, e: &Entities) -> Response`; `Response::diagnostics() -> &Diagnostics`; `Diagnostics::reason() -> impl Iterator<Item = &PolicyId>` ("policies that contributed to the decision"); then `PolicySet::policy(&id) -> Option<&Policy>` and `Policy::annotation(key) -> Option<&str>` / `annotations()`, or directly `PolicySet::annotation(&id, key)`. (d) `is_authorized_partial(...) -> PartialResponse` is "Available on crate feature partial-eval only", and the docs say "partial-eval — ... You should prefer tpe above". tpe means "Type-aware partial evaluation / batched authorization". Both are experimental: "unstable and subject to breaking changes in any release, including patch releases". Default features: ipaddr, decimal, datetime. The protobufs feature adds prost-build, which needs protoc.

**Spec impact proposed:** Pin cedar-policy = "4.15" (one version everywhere). Implement @ask lookup as response.diagnostics().reason() → policy_set.annotation(id, "ask"). Treat partial evaluation as experimental (pin the exact version if used, and prefer tpe). Do not depend on @id: whether @id overrides PolicyId is unverified.

Sources: https://docs.rs/cedar-policy/4.15.0/cedar_policy/struct.Schema.html; https://docs.rs/cedar-policy/4.15.0/cedar_policy/struct.Validator.html; https://docs.rs/cedar-policy/4.15.0/cedar_policy/struct.Diagnostics.html; https://docs.rs/cedar-policy/4.15.0/cedar_policy/struct.PolicySet.html; https://docs.rs/cedar-policy/4.15.0/cedar_policy/index.html; https://crates.io/api/v1/crates/cedar-policy/4.15.0

### Q5-cargo-deny — cargo-deny config schema ([licenses] version, [bans] wrappers, sources, advisories, exceptions)

- **Verdict:** new_info (confidence high)

cargo-deny 0.22.2 (2026-11-27), msrv 1.95; not installed locally. Licenses docs: "The version field is (at the time of this writing) no longer used ... deny - Removed, all licenses are denied unless explicitly allowed". `[[licenses.exceptions]] allow = [...] name = "..." version = "..."` uses PackageSpecs. Also available: confidence-threshold, unused-allowed-license, [[licenses.clarify]]. Bans: `deny = [{ crate = "crate-you-don't-want:<=0.7.0", wrappers = ["this-can-use-it"] }]`; wrappers "allows specific crates to have a direct dependency on the banned crate but denies all transitive dependencies on it". deny entries also take reason, use-instead and deny-multiple-versions, and there are skip / skip-tree. Sources: unknown-registry, unknown-git, allow-git, allow-registry, required-git-spec. Advisories: "The version field ... no longer used" (vulnerability, unsound and notice now always error). unmaintained / unsound take scopes; 0.22.0 changelog: "changing `advisories.unmaintained` to default to `workspace` scope instead of `all`". 0.21.0 added ignore-expiry, ignore.expiry and ignore.allow. 0.22.1 added `advisories.patched`.

**Spec impact proposed:** Remove version=2 lines (or keep them knowing they are ignored). Use deny = [{ crate = "openssl-sys", reason = "pure rustls" }, { crate = "aws-lc-sys", wrappers = ["aws-lc-rs"] } if needed]. Set [graph] targets. Set unmaintained = "all" explicitly if transitive unmaintained crates (chrono, paste, humantime) should be flagged.

Sources: https://embarkstudios.github.io/cargo-deny/checks/bans/cfg.html; https://embarkstudios.github.io/cargo-deny/checks/licenses/cfg.html; https://embarkstudios.github.io/cargo-deny/checks/advisories/cfg.html; https://raw.githubusercontent.com/EmbarkStudios/cargo-deny/main/CHANGELOG.md

### Q5-llvm-cov-nextest — cargo-llvm-cov flags and nextest

- **Verdict:** confirmed (confidence high)

cargo-llvm-cov 0.9.2 (2026-11-20, Apache-2.0 OR MIT, msrv 1.87). README flags: `--workspace`, `--lib`, `--fail-under-lines <MIN>`, `--fail-uncovered-lines <MAX>`, `--ignore-filename-regex <PATTERN>`, `--exclude <SPEC>` ("Exclude packages from both the test and report"), `--exclude-from-test`, `--exclude-from-report`. Subcommand `cargo llvm-cov nextest` ("internally calls `cargo nextest run`"). Env `CARGO_LLVM_COV_SETUP` controls behavior "if `llvm-tools-preview` component is not installed". cfg(coverage) is always set, so add a [lints.rust] check-cfg entry. cargo-nextest 0.9.152 (2026-11-13, msrv 1.91). llvm-tools-preview is not installed in the local toolchain.

**Spec impact proposed:** CI: rustup component add llvm-tools-preview; cargo llvm-cov nextest --workspace --exclude <bin-crate> --fail-under-lines N --ignore-filename-regex '...'. Add [lints.rust] unexpected_cfgs = { level = "warn", check-cfg = ['cfg(coverage)','cfg(coverage_nightly)'] }.

Sources: https://raw.githubusercontent.com/taiki-e/cargo-llvm-cov/main/README.md; https://crates.io/api/v1/crates/cargo-llvm-cov; https://crates.io/api/v1/crates/cargo-nextest

### Q6-chrono — chrono 0.4 is a sound choice

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

RUSTSEC-2026-0543 "chrono: chrono is unmaintained", reported September 14, 2026 and issued November 17, 2026: "The chrono crate is unmaintained; all versions are affected. Recommended alternatives: jiff time". Follow-on: RUSTSEC-2026-0542 "humantime is unmaintained" ("Because chrono is now unmaintained and humantime wraps chrono"). redb 5.0 removed its chrono feature for the same reason. The latest chrono is 0.4.45 (2026-06-04). sqlx 0.9 supports `time` but has no jiff feature. croner 5 supports both chrono and jiff.

**Spec impact proposed:** Replace chrono with jiff 1.x for domain and bi-temporal time ("Unlicense OR MIT"; jiff-tzdb is bundled). Use sqlx feature "time" at the DB boundary, or store i64 epoch micros and convert. Drop chrono-tz. Use croner with features ["jiff"] and default-features=false.

Sources: https://rustsec.org/advisories/RUSTSEC-2026-0543.html; https://rustsec.org/advisories/RUSTSEC-2026-0542.html; https://crates.io/api/v1/crates/sqlx/0.9.1

### Q6-advisories — Advisory status of age, hnsw_rs, fastembed, totp-rs, bollard, fred, redb, maud, async-trait, chrono, proptest, insta, tokio-test (and others)

- **Verdict:** new_info (confidence medium) — decision-critical
- **Skeptic re-check:** weakened

rustsec.org returns 404 (no advisories) for hnsw_rs, fastembed, bollard, fred, redb, maud, async-trait, proptest, insta, tokio-test, cedar-policy, petgraph, qdrant-client, reqwest, ort, tokenizers, mmap-rs and anndists. Crates with advisories: age RUSTSEC-2024-0433 (plugin binary execution; patched ">=0.11.1" for the 0.11 line; 0.12 unaffected). totp-rs RUSTSEC-2022-0018 (timing, patched >=1.1.0). chrono RUSTSEC-2026-0543 (unmaintained). sqlx RUSTSEC-2024-0363 (patched >=0.8.1). tokio RUSTSEC-2026-0384 (Interval race on 1.54.0, patched >=1.54.1) and RUSTSEC-2026-0386 (AsyncFd I/O safety, patched >=1.53.3). url RUSTSEC-2026-0592 (Url::origin stack overflow, patched >=2.5.9, issued 2026-11-22). rand RUSTSEC-2026-0097 (patched >=0.10.1, >=0.9.3, >=0.8.6). ring RUSTSEC-2025-0009 (patched >=0.17.12). paste RUSTSEC-2024-0436 is unmaintained; tokenizers pulls it in per memory, unverified. No crate in the list is yanked at max_stable.

**Spec impact proposed:** Set minimum versions: tokio >=1.54.1, url >=2.5.9, age 0.12, rand 0.8.6+ (via age) and rand 0.10.1+, sqlx >=0.8.1 (0.9 recommended). Run cargo deny check advisories in CI.

**Skeptic correction:** The advisories are as listed, but the tokio advisory RUSTSEC-2026-0384 affects only tokio 1.54.0 ('Unaffected <1.54.0', patched >=1.54.1), so it does not hit the draft's tokio 1.44 pin. It is only a concern for someone who pins exactly 1.54.0. The tokio floor that matters for older lines is RUSTSEC-2026-0386 (patched >=1.51.6 <1.52.0, or >=1.53.3). tokio 1.54.1 (MIT, msrv 1.85) is the latest.

<details><summary>Skeptic evidence</summary>

rustsec.org confirms: RUSTSEC-2024-0433 (age plugin binary execution; patched list ends '>=0.11.1', applies to 0.6 to 0.11 lines); RUSTSEC-2022-0018 (totp-rs, patched >=1.1.0); RUSTSEC-2024-0363 (sqlx, patched >=0.8.1); RUSTSEC-2026-0386 (tokio AsyncFd, INFO unsound); RUSTSEC-2026-0592 (url, issued 2026-11-22, patched >=2.5.9, and url 2.5.9 is current); RUSTSEC-2026-0097 (rand, INFO unsound, patched >=0.10.1, >=0.9.3, >=0.8.6; applies when the log and thread_rng features are enabled with a custom logger). rustsec.org/packages/<crate>.html returns 404 for hnsw_rs, fastembed, bollard, fred, redb, maud, async-trait, proptest, insta, tokio-test, cedar-policy, petgraph and qdrant-client, and 200 for age, totp-rs, chrono and sqlx. I read the 404 as 'no advisory page', not as proof of no advisory, and I did not check the other crates in the list (reqwest, ort, tokenizers, mmap-rs, anndists) at all. The ring RUSTSEC-2025-0009 and paste RUSTSEC-2024-0436 claims were not checked. I did not check yanked status for every crate, only max_stable.

</details>

Sources: https://rustsec.org/advisories/RUSTSEC-2024-0433.html; https://rustsec.org/advisories/RUSTSEC-2026-0384.html; https://rustsec.org/advisories/RUSTSEC-2026-0386.html; https://rustsec.org/advisories/RUSTSEC-2026-0592.html; https://rustsec.org/advisories/RUSTSEC-2026-0097.html

### Q7-support-crates — Supporting crates: cron parser, tz lib, url/idna, keyring, rpassword, rcgen, cargo_metadata

- **Verdict:** new_info (confidence high)

croner 5.0.1 (MIT, msrv 1.85): features {"chrono","jiff","serde","std"}, default ["std","chrono"]. cron 0.17.0 (MIT OR Apache-2.0): chrono is a hard dependency. saffron 0.1.0 (2021-02-01): license field "non-standard", depends on chrono and nom 5, so avoid it. chrono-tz 0.10.4 (MIT OR Apache-2.0) is chrono-bound. jiff 1.0.3 ("Unlicense OR MIT"). url 2.5.9 (MIT OR Apache-2.0; 2.5.9 is the RUSTSEC-2026-0592 fix). idna 1.1.0 (MIT OR Apache-2.0; its ICU4X deps are "Unicode-3.0"). keyring 4.2.0 (MIT OR Apache-2.0, msrv 1.88): a new major split into keyring-core plus per-platform stores; default "v1" = apple keychain + windows + zbus secret-service (zbus 6.5.0 MIT). rpassword 7.5.5 (Apache-2.0; deps libc, rtoolbox, windows-sys). rcgen 0.14.10 (MIT OR Apache-2.0), default ["crypto","pem","ring"]. cargo_metadata 0.23.1 (MIT, msrv 1.86).

**Spec impact proposed:** Add croner = { version = "5", default-features = false, features = ["std","jiff"] }, jiff = "1", url = ">=2.5.9", keyring = "4", rpassword = "7.5", rcgen = "0.14" (ring default matches a ring-only provider policy), cargo_metadata = "0.23".

Sources: https://crates.io/api/v1/crates/croner/5.0.1; https://crates.io/api/v1/crates/saffron; https://crates.io/api/v1/crates/keyring/4.2.0; https://crates.io/api/v1/crates/rcgen/0.14.10; https://crates.io/api/v1/crates/jiff

## Recommendations from this track

- Re-baseline every workspace pin to the table in summary, and raise rust-version to at least 1.94 (sqlx 0.9). Commit Cargo.lock and run `cargo deny check` in CI. The local toolchain 1.100.1 is fine, but it lacks the clippy, rustfmt and llvm-tools-preview components.
- Choose a single rustls crypto provider (ring is simplest with rcgen, sqlx and bollard defaults) and make it explicit everywhere: reqwest rustls-no-provider plus installing a ring CryptoProvider, sqlx tls-rustls-ring-native-roots, fred enable-rustls-ring, otlp tls-ring, fastembed ort/hf-hub rustls features. Ban openssl-sys, native-tls and aws-lc-fips-sys in [bans].
- Add license exceptions for CDLA-Permissive-2.0 (webpki-roots, webpki-root-certs) and MPL-2.0 (option-ext via hf-hub/dirs). Set [graph] targets so wasm/android-only edges such as webpki-root-certs do not trigger failures.
- Move off chrono because it is unmaintained (RUSTSEC-2026-0543). Use jiff for domain time, `time` for sqlx columns (sqlx has no jiff feature), and croner with the jiff feature.
- Expect duplicate RustCrypto lines because age 0.12 is still on chacha20poly1305 0.10, sha2 0.10, hkdf 0.12 and rand 0.8. Either list them in [bans] skip, or build the vault on raw chacha20poly1305 0.11 + argon2 0.6 and drop age.
- Re-evaluate fred: MIT licensed, but no release or commit since 2025-02-27. The actively maintained alternative is redis 1.8.3 (BSD-3-Clause). The draft's "BSD-3" label belongs to redis, not fred.
- fastembed 7.8 pins ort =2.0.0-rc.15 (a pre-release), and its default features use native-tls and download ONNX Runtime binaries at build time. Isolate it behind a cargo feature in the vector-index engine.

## Open questions left by this track

- Whether cargo-deny's SPDX parsing accepts the deprecated slash form "MIT/Apache-2.0" (hnsw_rs, anndists, hpke, type-map and others) without a clarify entry. Unverified; check by running cargo deny on a real lockfile.
- Whether any crate in the final resolved graph pulls xxhash-rust (BSL-1.0) or paste (unmaintained). This needs a real Cargo.lock and `cargo tree -i`; it could not be resolved from the registry API alone.
- Whether a Cedar `@id("...")` annotation overrides the PolicyId that PolicySet::from_str assigns. Not verified in the docs; read the annotation value explicitly rather than relying on PolicyId.
- Whether aws-lc-sys 0.47 still needs cmake or NASM on any target platform (not verified).
- The GitHub API was rate-limited, so advisory checks used rustsec.org package pages. A page with no advisories returns 404, which was read as 'no advisories'.

## Gaps the skeptic found

- jiff is licensed 'Unlicense OR MIT'. The OR makes it allowlist-compatible only because MIT is permitted, so deny.toml must evaluate the OR expression and need not list Unlicense.
- The draft's uuid 1.15, hnsw_rs 0.3 (latest 0.3.5, 2026-10-09), cedar-policy 4.4 (latest 4.15.0, Apache-2.0, msrv 1.89) and keyring 4.2.0 (msrv 1.88.0) were confirmed or re-queried here, but the findings never cover most of the remaining brief crates: async-trait, futures, serde, serde_json, thiserror, bytes, arc-swap, slotmap, half, zeroize, aho-corasick, clap, proptest-adjacent tooling, insta, tokio-test, hyper-util and tracing. There is no per-crate version/license table, which the brief required.
- The findings do not answer Q4 (the cedar-policy API for schema parsing, policy validation, annotations on determining policies, partial evaluation), Q5 (cargo-deny config schema including 'wrappers', cargo-llvm-cov flags, cargo-nextest) or Q7 (croner, cron, saffron, chrono-tz, url/idna, rpassword, rcgen licenses). Q7 is only touched indirectly: I confirmed keyring 4.2.0, rcgen 0.14.10, cargo_metadata 0.23.1 (MIT), croner 5.0.1 (MIT), jiff 1.0.3 and url 2.5.9 versions and licenses, but not idna, rpassword, cron, saffron or chrono-tz.
- The Q2 license pitfalls list is incomplete. It does not check ring, aws-lc-sys/aws-lc-rs (the OpenSSL / ISC / Apache-2.0 combination), unicode-ident, encoding_rs, ryu, zerocopy, foldhash, r-efi, tinyvec, subtle, xxhash-rust (BSL-1.0), the trees of cedar-policy, age (i18n-embed, fluent), tokenizers, onig, hf-hub, tonic or mmap-rs, or any 0BSD / MIT-0 / Unicode-DFS-2016 / NCSA hits. Only webpki-roots, webpki-root-certs and option-ext were tied to the non-allowlisted CDLA-Permissive-2.0 and MPL-2.0 identifiers.
- The rcgen default features are [crypto, pem, ring], so rcgen defaults to ring, not aws-lc-rs. Mixing it with reqwest 0.13's default aws-lc-rs provider yields two crypto C libraries in the tree.
- tower-http 0.7.1 is the newest release, but axum 0.8.9 and reqwest 0.13.5 both require ^0.6.8, so a workspace that depends directly on tower-http 0.7 would carry two versions of it. The finding states the 0.6 recommendation, but the draft's 'tower-http 0.6' pin is actually fine.
