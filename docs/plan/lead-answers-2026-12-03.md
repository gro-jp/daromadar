# Lead's answers to the m3-nuqta-core agent (2026-12-03)

The agent reported (while running inside a workflow, so it could not be answered then):
1. Spec conflict: spec 11 §3.5 puts quantized HNSW storage at M8, but the M3a exit test (VS05 of spec 02 §21, and spec 02
   §Tests: Hnsw x {F32, F16, Int8 rescore, Int8 no-rescore} in the fast tier) needs it.
2. Probes that name m3-nuqta-core as consumer are pending: PE-1, PZ-02-9, PZ-02-10, PZ-02-11, PZ-00-2.

Answers for the follow-up agent:
1. Take option (b): implement F16 and Int8 storage with rescoring in nuqta-hnsw now, so VS05 passes as written; the recall
   matrix stays at M8. Record a new numbered decision in spec 11 (next free number; 59 and 60 are used by the probe
   branches), marked "Agent's choice (the lead, 2026-12-03): quantized storage moves from m8-quant to m3-nuqta-core to meet
   VS05; m8-quant keeps the recall matrix", and adjust the m8-quant row and the M3 Exit sentence. Change no spec 02 struct.
   The owner is told in the lead's report (two specs disagreed; the choice moves work earlier and weakens nothing).
2. Spec 11 §3.2: group E is settled before m3-nuqta-core closes, so the branch may run. Settle the probes in this branch:
   - PE-1: run it with nuqta-embed's real Fetcher. Downloading the pinned model files is allowed (no owner gate, no quota):
     into a temp dir under the worktree's target/, never committed, deleted afterwards. Record revisions, SHA-256s, sizes,
     MODEL_ORIGINS, file and tensor names, Model2Vec golden vectors (spec 02 §20.2-§20.3); status and result in
     xtask/probes.toml. The placeholder test must be green at the end.
   - PZ-02-9: read the bge model card (huggingface.co) and record it.
   - PZ-02-10, PZ-02-11: from the candle 0.11.1 source.
   - PZ-00-2: the additive [profile.coverage-o0] in the root Cargo.toml if spec 00 or 11 names it; record the result.
   Refuted or changed answers update spec 02 first, with a decision entry. StaticEmbedder only on verified facts.

# Lead's answer to the m3-tijori-core agent (2026-12-03): age advisories

The agent reported that age 0.12.1 (spec 00 §12 line) brings three advisories that `cargo deny check` fails on:
RUSTSEC-2026-0374 (basic-toml unmaintained, via i18n-embed-fl), RUSTSEC-2026-0387 (crypto-bigint 0.5.5 timing, via p256 0.13 /
hpke), RUSTSEC-2026-0620 (curve25519-dalek 4.1.3, via x25519-dalek 2). It defaulted to committing the age code without deny.toml
changes (option b).
Answer for the follow-up: try age 0.13.0 first (crates.io; MSRV 1.87; RustCrypto 0.11/0.13 line, p256 0.14, curve25519-dalek 5,
so it likely clears 0387 and 0620 and the duplicate RustCrypto line noted in spec 00 §12). If `cargo deny check` then passes, or
only the unmaintained basic-toml advisory remains, update the spec 00 §12 age row to 0.13 (a version change of a listed
dependency, recorded as a spec 00 decision by the lead) and port the code. An `unmaintained` advisory with no fixed version may
be ignored in deny.toml with a reason and review date, listed in spec 00 §6 like RUSTSEC-2024-0436 (paste). A timing or
memory-safety advisory is never ignored: if 0.13 does not clear them, the age feature stays out of the default features and the
owner is asked.
