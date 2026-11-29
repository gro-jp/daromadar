# Research track: Pure-Rust vector index and local embeddings

Read-only fact-check of the Gemini-drafted specs, run on 2026-11-29 against primary sources.
Each decision-critical finding was then re-checked by an independent skeptic agent;
its verdict and any correction are shown under the finding. Findings are research notes,
not decisions: the decisions are in the specs.

## Summary

Main findings, checked on 2026-11-29 against crates.io, raw source, HF model cards, PyPI, Homebrew and Qdrant/Lucene docs:

(1) The fastembed/ort default the draft relies on does NOT build on the Intel Mac dev machine. The published ort-sys 2.0.0-rc.15 (pinned by fastembed 7.8.0) has no prebuilt binaries for x86_64-apple-darwin; only aarch64-apple-* targets are listed. Upstream ONNX Runtime stopped shipping x86_64 macOS binaries in 1.24 (the last x86_64 macOS wheel is 1.23.2). Homebrew's onnxruntime 1.32.0 has no Intel-mac bottle.

(2) hnsw_rs 0.3.5 (MIT/Apache) has no deletion at all. Filtering is a plain id predicate (FilterT) with no brute-force fallback. There are no i8/f16 distances built in. The level RNG is hard-seeded (397) and cannot be configured; parallel insert order is not deterministic. Reload ties Hnsw<'b> to a borrow of HnswIo, which is awkward inside Arc/ArcSwap. It pulls mmap-rs (nix, sysctl, mach2...) unconditionally.

(3) No maintained, permissive, pure-Rust, in-memory HNSW crate has both deletion and filtering. hannoy is the closest, but it is LMDB (C, OpenLDAP licence). usearch is C++. DiskANN3 (microsoft `diskann` 0.62, MIT, Rust) is new and async/tokio-based. A first-principles HNSW of about 600-900 lines, modelled on Qdrant/Lucene/hannoy filter fallbacks, is the cleaner path.

(4) Pure-Rust embedding is viable. candle 0.11.1 runs BERT-architecture models (bge-small-en-v1.5, all-MiniLM-L6-v2, multilingual-e5-small, arctic-embed-s) on CPU. model2vec-rs 0.5.1 runs static models (potion-*, the new blink-8M) at about 1M texts/s, with much lower retrieval quality.

(5) Since Rust 1.98, f32::algebraic_add/mul are stable. That gives safe autovectorised float dot products under forbid(unsafe_code). std::simd is still nightly-only on stable 1.100.1. wide 1.7.1 (Zlib/Apache/MIT) is a safe alternative but only uses compile-time target features.

| Option | Pure Rust | Intel Mac | Licence | Size | Dim | MTEB retrieval |
|---|---|---|---|---|---|---|
| candle + bge-small-en-v1.5 | yes | yes | MIT / MIT | 133 MB | 384 | 51.68 |
| candle + all-MiniLM-L6-v2 | yes | yes | Apache-2.0 | 91 MB | 384 | 42.92 (potion card) |
| candle + arctic-embed-s | yes | yes | Apache-2.0 | 133 MB | 384 | 51.98 |
| candle + multilingual-e5-small | yes | yes | MIT | 471 MB f32 | 384 | n/a (multilingual) |
| model2vec-rs + potion-retrieval-32M | yes* | yes | MIT | 129 MB | 512 | 35.06 |
| model2vec-rs + blink-8M | yes* | yes | MIT | 31 MB | 256 | 38.86 (MTEB eng v2, not comparable) |
| fastembed default (ORT) + bge-base / me5-base | no (C++) | NO prebuilt | Apache / MIT | 438 MB / 1.1 GB | 768 | 53.25 / n/a |

*Pure Rust only if tokenizers is configured with fancy-regex and without esaxx_fast (see Q4f).

Recommended default: candle + bge-small-en-v1.5, with model2vec-rs + potion-retrieval-32M (or blink-8M) as the fast, small fallback.

## Findings

### Q1-version — hnsw_rs current version and licence

- **Verdict:** confirmed (confidence high)

crates.io: hnsw_rs max_stable_version 0.3.5, published 2026-10-09, license "MIT/Apache-2.0", repository github.com/jean-pierreBoth/hnswlib-rs. Release cadence: 0.3.0 2024-05-13, 0.3.1 2024-12-22, 0.3.2 2025-06-11, 0.3.3 2025-11-19, 0.3.4 2026-02-28, 0.3.5 2026-10-09. Changes.md on master already lists an unreleased "version 0.3.6 - fix request #43 ... Possible deadlock with low *max_nb_connection*". 0.3.5 notes: "fix bug in reverse edges management ... It impacted capacity to retrieve data points stored in Hnsw by method *search*". So it is maintained by essentially one author with a few releases a year, and recall-affecting bugs were fixed as recently as 0.3.5.

**Spec impact proposed:** If hnsw_rs is kept, pin >=0.3.5 (reverse-edge bug fix) and watch for 0.3.6 (deadlock fix).

Sources: https://crates.io/api/v1/crates/hnsw_rs; https://raw.githubusercontent.com/jean-pierreBoth/hnswlib-rs/master/Changes.md

### Q1a — hnsw_rs supports deletion / tombstones

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Grepping src/hnsw.rs (master) for delete|remove|tombstone finds nothing. The public mutating API is insert, insert_slice, parallel_insert, parallel_insert_slice, set_searching_mode, set_keeping_pruned, set_extend_candidates and modify_level_scale. The README and Changes.md never mention removal. Soft delete is only possible by excluding ids through the filter predicate at query time; deleted nodes stay in the graph and are never pruned or compacted.

**Spec impact proposed:** Tombstones must be built in the wrapper (a RoaringBitmap passed as the filter), plus periodic full rebuild for compaction. Or drop hnsw_rs (see Q2-verdict).

Sources: https://raw.githubusercontent.com/jean-pierreBoth/hnswlib-rs/master/src/hnsw.rs; https://github.com/jean-pierreBoth/hnswlib-rs

### Q1b — hnsw_rs filtered search

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

src/filter.rs: `pub trait FilterT { fn hnsw_filter(&self, id: &DataId) -> bool; }` with impls for `Vec<usize>` (binary_search, so it must be sorted) and for any `F: Fn(&DataId) -> bool`. `pub fn search_filter(&self, data: &[T], knbn: usize, ef_arg: usize, filter: Option<&dyn FilterT>) -> Vec<Neighbour>`. The README says "The filtering is done during the search, so it is not a post filter." In code, the filter goes into search_layer at layer 0 and is applied again to the top-ef results. There is no cardinality-based brute-force fallback and no ACORN-style 2-hop expansion. With restrictive filters it can return fewer than k results. A RoaringBitmap can be wrapped via the closure impl.

**Spec impact proposed:** The spec must add its own selectivity planner (exact scan below a threshold) whatever HNSW is used. Do not assume hnsw_rs handles strict filters.

Sources: https://raw.githubusercontent.com/jean-pierreBoth/hnswlib-rs/master/src/filter.rs; https://raw.githubusercontent.com/jean-pierreBoth/hnswlib-rs/master/src/hnsw.rs

### Q1c — hnsw_rs element types other than f32, custom distances

- **Verdict:** partially_correct (confidence high)

Hnsw<'b, T: Clone + Send + Sync, D: Distance<T>> is generic over T, and a custom `Distance<T>` trait impl is allowed (README: "A Trait to enable the user to implement its own distances"). Built-in distances live in anndists 0.1.5. DistL1/DistL2 are implemented by macro for i32, f64, i64, u32, u16, u8, plus a special f32 impl. DistDot and DistCosine cover f32 and some others. There are NO i8 or f16 impls. DistCFFI / DistPtr / DistFn exist for C functions and closures. So the int8 path needs a hand-written Distance<i8> impl; f16 needs a `half::f16` impl.

**Spec impact proposed:** If hnsw_rs is kept, note that i8/f16 distance kernels are the project's own code (in the forbid(unsafe) crate).

Sources: https://crates.io/api/v1/crates/anndists/0.1.5/download (src/dist/distances.rs); https://github.com/jean-pierreBoth/hnswlib-rs

### Q1d — hnsw_rs dump / reload, mmap

- **Verdict:** confirmed (confidence high)

Module hnswio: dump writes two files, graph and data ("It is also possible to reload only the graph and not the data themselves"). `ReloadOptions` has `set_mmap(true)` and `set_mmap_threshold(n)`. mmap applies only to the data file, not the graph ("Possibilty to use mmap on dumped data (not on graph part)"). Doc warning: "As this structure potentially contains the mmap data used in hnsw after reload it must not be dropped before the reloaded hnsw." After inserting into an mmap-reloaded index, a new dump must use a fresh file name. The format is the crate's own (serde/bincode-style). It is file-based only: there is no Write/Read trait adapter, so persistence adapters must go through temp directories.

**Spec impact proposed:** Persistence adapters cannot stream to an arbitrary backend with hnsw_rs; they would need file paths.

Sources: https://raw.githubusercontent.com/jean-pierreBoth/hnswlib-rs/master/src/hnswio.rs; https://raw.githubusercontent.com/jean-pierreBoth/hnswlib-rs/master/Changes.md

### Q1e — hnsw_rs deterministic construction (seedable level generator, parallel insert order)

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

src/hnsw.rs LayerGenerator: `rng: Arc<Mutex<rand::rngs::StdRng>>` built as `StdRng::from_rng(&mut Xoshiro256PlusPlus::seed_from_u64(397))`. The seed is hard-coded to 397 and has no public setter. Levels are deterministic for single-threaded insertion in a fixed order. parallel_insert draws levels under a mutex in whatever order rayon threads arrive and links neighbours concurrently, so the graph is NOT reproducible across runs. Graph construction is "multithreaded with the parking_lot crate".

**Spec impact proposed:** Deterministic unit tests need single-threaded insert. A user-supplied seed is not possible without forking. An in-house implementation should take `seed: u64` in its config.

Sources: https://raw.githubusercontent.com/jean-pierreBoth/hnswlib-rs/master/src/hnsw.rs

### Q1f — hnsw_rs incremental inserts after initial build

- **Verdict:** confirmed (confidence high)

`pub fn insert(&self, datav_with_id: (&[T], usize))` takes &self, so inserts can happen at any time, concurrently with searches, via internal RwLocks. Inserting after an mmap reload is supported, but the next dump must not overwrite the mapped file (Changes.md 0.2).

Sources: https://raw.githubusercontent.com/jean-pierreBoth/hnswlib-rs/master/src/hnsw.rs; https://raw.githubusercontent.com/jean-pierreBoth/hnswlib-rs/master/Changes.md

### Q1-deps — hnsw_rs dependency footprint and licences

- **Verdict:** new_info (confidence high)

hnsw_rs 0.3.5 normal deps: anndists ^0.1, anyhow, cfg-if, cpu-time ^1.0, env_logger ^0.11, hashbrown ^0.15, indexmap, lazy_static, log, mmap-rs ^0.7 (NOT optional), num-traits, num_cpus, parking_lot, rand ^0.10, rayon ^1.12, serde. Features: simdeez_f (anndists/simdeez_f) and stdsimd (nightly `feature(portable_simd)`). mmap-rs 0.7.0 (Apache-2.0 OR MIT) pulls bitflags, combine, libc, mach2, nix, sysctl, widestring, windows. Licences checked: cpu-time MIT/Apache-2.0 (last release 2019-10-27, unmaintained), simdeez Apache-2.0/MIT, env_logger/lazy_static/parking_lot MIT OR Apache-2.0. All are permissive. No non-allowlisted licence found in the direct tree. A full `cargo deny` run is still advised. hnsw_rs's own source has unsafe in hnswio.rs (2), datamap.rs (4) and libext.rs (92, a C API). That is fine as a dependency, but it is not "pure safe".

**Spec impact proposed:** Note that hnsw_rs forces mmap-rs + env_logger + cpu-time on every build. That is a heavy tree for an embeddable library.

Sources: https://crates.io/api/v1/crates/hnsw_rs/0.3.5/dependencies; https://crates.io/api/v1/crates/anndists/0.1.5/dependencies; https://crates.io/api/v1/crates/mmap-rs; https://raw.githubusercontent.com/jean-pierreBoth/hnswlib-rs/master/src/libext.rs

### Q1-lifetime — The lifetime-parameterised Hnsw<'b,...> causes ergonomics problems inside Arc / ArcSwap

- **Verdict:** confirmed (confidence high) — decision-critical
- **Skeptic re-check:** upheld

`pub struct Hnsw<'b, T: Clone + Send + Sync + 'b, D: Distance<T>>`. Fresh `Hnsw::new` can be `Hnsw<'static, ..>`, which is fine in Arc. Reload, however: `pub fn load_hnsw<'b, 'a, T, D>(&'a mut self) -> Result<Hnsw<'b, T, D>> where ... 'a: 'b`. The reloaded Hnsw borrows the HnswIo, even without mmap, so it cannot be 'static unless HnswIo is leaked (Box::leak) or wrapped in a self-referential cell. The docs say: "Hnswio must be defined before Hnsw as drop is done in reverse order of definition, and the function load_hnsw borrows Hnswio." One downstream crate (cqs) uses `self_cell` with "one UnsafeCell access during construction" to hold the HnswIo -> Hnsw pair. That kind of wrapper is awkward under forbid(unsafe_code) and blocks a clean ArcSwap<Index> hot-swap after reload.

**Spec impact proposed:** If hnsw_rs stays: either leak the HnswIo per reload (bounded leak), or rebuild from raw vectors on load instead of using hnswio. Better: an owned, lifetime-free index type (own implementation).

Sources: https://raw.githubusercontent.com/jean-pierreBoth/hnswlib-rs/master/src/hnswio.rs; https://docs.rs/crate/cqs/1.22.0/source/src/hnsw/safety.rs

### Q2-instant-distance — instant-distance as alternative

- **Verdict:** new_info (confidence high)

crates.io: 0.6.1, last release 2023-06-26, "MIT OR Apache-2.0". It is pure Rust (deps: num_cpus, ordered-float, parking_lot, rand 0.8, rayon; optional serde). The API is build-once: `Builder::build(points, values) -> HnswMap` / `build_hnsw(points)`. No insert after build, no delete, no filter. It does have a seedable RNG: `pub fn seed(mut self, seed: u64)` ("If this value is left unset, a seed is generated from entropy"). Dormant for more than 2 years.

**Spec impact proposed:** Not suitable (no incremental updates/deletes). Useful as a readable reference for seeded build and heuristic neighbour selection.

Sources: https://crates.io/api/v1/crates/instant-distance; https://raw.githubusercontent.com/InstantDomain/instant-distance/main/instant-distance/src/lib.rs

### Q2-rustcv-hnsw — hnsw (rust-cv) as alternative

- **Verdict:** new_info (confidence high)

crates.io: hnsw 0.11.0, last release 2021-07-19, licence "MIT". It is pure Rust and supports `new_prng(metric, prng)` (seedable), `insert(&mut self, ..)` and `nearest(..)`. No delete, no filter API. Unmaintained for about 5 years.

**Spec impact proposed:** Not suitable.

Sources: https://crates.io/api/v1/crates/hnsw; https://raw.githubusercontent.com/rust-cv/hnsw/main/src/hnsw/hnsw_const.rs

### Q2-usearch — usearch as alternative

- **Verdict:** new_info (confidence high)

crates.io: usearch 2.26.6 (2026-10-25), Apache-2.0, actively released (several releases a month). The Rust crate is a cxx bridge to the C++ core (deps: cxx, optional numkong; build.rs compiles C++). The API has add_f32/f16/i8/u8/b1x8, filtered_search_f32/f16/i8/..., `remove(key)`, `rename`, `save`/`load`/`view`. So it is feature-complete (deletion + predicate filter + quantised types) but is C++ FFI.

**Spec impact proposed:** Possible optional backend behind the trait (feature-gated), never the default given the no-C++ rule.

Sources: https://crates.io/api/v1/crates/usearch; https://crates.io/api/v1/crates/usearch/2.26.6/download (rust/lib.rs)

### Q2-arroy-hannoy — arroy / hannoy (LMDB-backed, Meilisearch) as alternatives

- **Verdict:** new_info (confidence high)

arroy 0.9.0 (2026-10-22, MIT) is Annoy-style random-projection trees, not HNSW. hannoy 0.3.0 (2026-10-22, MIT): "hannoy is a key-value backed HNSW implementation based on arroy" and "uses LMDB — a memory-mapped KV store". README: "Dynamic document insertions and deletions without full re-indexing". Writer has `add_item`, `del_item`, `clear`, and `builder(&mut rng)`, which takes a caller RNG (seedable). The reader has `.candidates(&RoaringBitmap)` ("Filters out everything else"), `linear_below(threshold)` ("number of candidates below which a linear scan is used instead of the HNSW algorithm ... The default value is 1000") and `linear_below_ratio` ("The default value is 0.01"). Both depend on heed ^0.23 -> lmdb-master-sys (C). README: "By default, hannoy statically links with LMDB, which is licensed under the OpenLDAP license". OpenLDAP Public License is not in the MIT/Apache/BSD/ISC/Zlib allowlist as named. The crates also need unsafe to open an LMDB env (`let env = unsafe { ...`).

**Spec impact proposed:** hannoy is the best design reference (Roaring candidates + linear-scan thresholds: 1000 absolute / 1% ratio). It is not a dependency because of C LMDB + OpenLDAP licence.

Sources: https://crates.io/api/v1/crates/hannoy; https://github.com/nnethercott/hannoy; https://raw.githubusercontent.com/nnethercott/hannoy/main/src/reader.rs; https://raw.githubusercontent.com/nnethercott/hannoy/main/src/writer.rs; https://crates.io/api/v1/crates/hannoy/0.3.0/dependencies

### Q2-diskann — DiskANN-style crates

- **Verdict:** new_info (confidence medium)

microsoft/DiskANN is now a Rust library published as crate `diskann` 0.62.0 (2026-11-12, MIT): "DiskANN3 is a composable library for bringing scalable, accurate and cost-effective vector indexing to multiple databases." README: "In-memory providers, for maximum performance. These are volatile and not intended for use in databases"; "Real-time updates (using logic from IP-DiskANN and Fresh-DiskANN)"; "Hooks to allow attribute filters (predicate) processing along with vector search"; quantizers "PQ, MinMax, Scalar, Spherical" for x86 and aarch64. Deps include tokio, futures-util, half, and own diskann-wide/diskann-vector SIMD crates. Whether it is FFI-free and how much unsafe it uses was not checked. The legacy C++ code "is not actively developed or maintained."

**Spec impact proposed:** Mention as a watch item or possible future backend. Too large and async-centric for a small embeddable engine today.

Sources: https://crates.io/api/v1/crates/diskann; https://github.com/microsoft/DiskANN

### Q2-kiddo — kiddo as alternative

- **Verdict:** refuted (confidence high)

kiddo 6.3.2 (2026-11-25, MIT OR Apache-2.0) is a k-d tree. README: "Kiddo is not intended as a library for high-dimensional vector search or feature matching over hundreds or thousands of dimensions, where plain k-d trees are usually the wrong data structure".

**Spec impact proposed:** Drop kiddo from consideration for 384-768d embeddings.

Sources: https://crates.io/api/v1/crates/kiddo; https://raw.githubusercontent.com/sdd-org/kiddo/master/README.md

### Q2-verdict — Is there a credible maintained permissive pure-Rust HNSW with deletion plus filtering, or is a first-principles implementation cleaner?

- **Verdict:** new_info (confidence medium) — decision-critical
- **Skeptic re-check:** weakened

Of the crates checked, none is all of {pure Rust, in-memory, maintained, permissive, deletion, filtering, seedable}. hnsw_rs: no delete, no seed setter, lifetime and mmap baggage. instant-distance / rust-cv hnsw: dormant, no delete/filter. hannoy: has delete + Roaring filter + seedable builder, but needs C LMDB (OpenLDAP licence). usearch: C++. diskann: new, large, tokio. For a personal-memory workload (roughly 1e3-1e6 vectors) an own implementation is a reasonable choice. It needs: seeded level assignment (mL = 1/ln M), greedy descent on upper layers, ef-bounded beam search on layer 0, the HNSW paper's heuristic neighbour selection, tombstone bitmap, filter-aware search with exact-scan fallback, and periodic rebuild. Effort is the draft's estimate, not measured.

**Spec impact proposed:** Replace "wraps hnsw_rs" with an in-house HNSW (forbid(unsafe), owned data, no lifetimes, `seed: u64` in config). Keep hnsw_rs/usearch/Qdrant only as optional backends behind the trait, and use exact brute-force search as the test oracle.

**Skeptic correction:** Directionally supported, but the evidence column is a placeholder '(see Q1*, Q2-* sources)' with no sources, and the hannoy/diskann statements were not verifiable from it. Verified versions and licences: hannoy 0.3.0 (MIT, 2026-10-22), arroy 0.9.0 (MIT, 2026-10-22), instant-distance 0.6.1 (MIT OR Apache-2.0, last release 2023-06-26), hnsw (rust-cv) 0.11.0 (MIT, last release 2021-07-19), usearch 2.26.6 (Apache-2.0, C++ core). Nothing I found shows a maintained pure-Rust in-memory HNSW with deletion, filtering and a seed setter, so an in-house implementation is plausible. The 600-900 line estimate is unverified. Whether hannoy depends on C LMDB (heed/lmdb-master-sys, OpenLDAP licence) and has delete/Roaring/seedable builder was NOT re-checked by me.

<details><summary>Skeptic evidence</summary>

crates.io API queries for hannoy, arroy, instant-distance, hnsw, usearch. I did not fetch the hannoy source or Cargo.toml, so the 'needs C LMDB' and 'linear_below 1000 / ratio 0.01' claims are unconfirmed. diskann and kiddo were not checked.

</details>

Sources: (see Q1*, Q2-* sources)

### Q2-qdrant-lucene — What Qdrant and Lucene do for filtered HNSW and deletions that a small implementation should copy

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Qdrant indexing docs: `full_scan_threshold: 10000`, "Minimal size threshold (in KiloBytes) below which full-scan is preferred over HNSW search ... When the maximum estimated amount of points that a condition satisfies is smaller than `full_scan_threshold_kb`, the query planner will use full-scan ... Note: 1Kb = 1 vector of size 256". Payload index "is also used to accurately estimate the filter cardinality, which helps the query planning choose a search strategy." Filterable HNSW: "extending the HNSW graph with additional edges based on indexed payload values". ACORN (v1.16.0): "a combination of two or more strict filters might still lead to disconnected graph components. The same can happen when there are a large number of soft-deleted points ... it explores not just direct neighbors (first hop), but also neighbors of neighbors (second hop) when direct neighbors are filtered out." Lucene AbstractKnnVectorQuery: "If the filter cost is less than k, just execute an exact search"; "If the kNN search visits too many vectors without completing, stop and run an exact search" (visitedLimit = cost+1). Deletions are passed as liveDocs inside AcceptDocs. Lucene FilteredHnswGraphSearcher is "inspired by the ACORN-1 algorithm" with EXPANDED_EXPLORATION_LAMBDA = 0.10f. hannoy: linear_below 1000 / ratio 0.01.

**Spec impact proposed:** Spec the search planner as: allowed = filter AND NOT tombstones. If |allowed| <= max(k, linear_below=1000) or the ratio is below about 1%, run an exact scan. Otherwise traverse HNSW with tombstoned/filtered nodes still used for navigation but excluded from results, plus ACORN-1 2-hop expansion when the filtered fraction is high. Add a visited-limit that falls back to exact search (Lucene). Rebuild or compact when tombstones exceed a set percentage. Skip Qdrant's per-payload extra edges (too complex).

Sources: https://qdrant.tech/documentation/concepts/indexing/; https://raw.githubusercontent.com/apache/lucene/main/lucene/core/src/java/org/apache/lucene/search/AbstractKnnVectorQuery.java; https://raw.githubusercontent.com/apache/lucene/main/lucene/core/src/java/org/apache/lucene/util/hnsw/FilteredHnswGraphSearcher.java

### Q3a — Current ONNX Runtime releases still publish x86_64 macOS binaries

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

PyPI onnxruntime JSON: 1.23.0 / 1.23.2 ship `macosx_13_0_x86_64.whl` + arm64. 1.24.1 (2026-02-05) through 1.32.0 (2026-11-13, latest) ship only `macosx_14_0_arm64.whl`. 1.24.1 release notes (mirror of the GitHub release): "x86_64 binaries for macOS/iOS are no longer provided and minimum macOS is raised to 14.0". Homebrew onnxruntime 1.32.0 (MIT) bottles: arm64_golden_gate, arm64_tahoe, arm64_sequoia, arm64_linux, x86_64_linux, with no Intel macOS bottle. github.com/microsoft/onnxruntime returned HTTP 404 to unauthenticated requests on 2026-11-29, so the original GitHub release page could not be quoted directly.

**Spec impact proposed:** Delete any assumption that ORT runs out of the box on the Intel Mac dev machine.

Sources: https://pypi.org/pypi/onnxruntime/json; https://newreleases.io/project/pypi/onnxruntime/release/1.24.1; https://formulae.brew.sh/api/formula/onnxruntime.json

### Q3b — The ort crate still downloads prebuilt binaries for x86_64-apple-darwin

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

ort latest is 2.0.0-rc.15 (2026-10-19; no stable 2.0; MSRV 1.92; default features include download-binaries, tls-native, copy-dylibs, api-31). The published ort-sys-2.0.0-rc.15 crate's build/download/dist.tsv (ORT ms@1.31.0) lists Apple targets aarch64-apple-darwin (coreml; coreml,webgpu), aarch64-apple-ios and aarch64-apple-ios-sim only. There is no x86_64-apple-darwin row. For an unlisted target the build script logs: "no prebuilt binaries available for target {target} note: you may have to compile ONNX Runtime from source and link `ort` to your custom build ... note: alternatively, try a different backend like `ort-tract`". ort-sys has `links = "onnxruntime"`.

**Spec impact proposed:** An ORT-based embedder on Intel Mac would need a self-built ORT dylib plus `load-dynamic`/ORT_DYLIB_PATH. That is C++ and contradicts the project rules.

Sources: https://crates.io/api/v1/crates/ort; https://crates.io/api/v1/crates/ort-sys/2.0.0-rc.15/download (build/download/dist.tsv, build/download/resolve.rs, Cargo.toml)

### Q3c — fastembed builds and runs on x86_64-apple-darwin today

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** weakened

fastembed 7.8.0 (2026-11-22, Apache-2.0, MSRV 1.88) default features = ["onnx", "ort-download-binaries-native-tls", "hf-hub-native-tls", "image-models", "onig"]. It pins `ort =2.0.0-rc.15` with download-binaries, which has no x86_64-apple-darwin artifact (Q3b), so a default build fails on the Intel Mac. A downstream crate (blazen-embed-fastembed) compiles a stub on `#[cfg(all(target_arch = "x86_64", target_os = "macos"))]`, which is consistent with this. No actual build was run, because this research session was read-only.

**Spec impact proposed:** Remove fastembed+ORT as the default embedder. If kept at all, keep it as an opt-in feature for Linux / Apple-silicon users.

**Skeptic correction:** fastembed 7.8.0 (Apache-2.0, MSRV 1.88, 2026-11-22) default features are exactly ['onnx','ort-download-binaries-native-tls','hf-hub-native-tls','image-models','onig'] and it pins ort =2.0.0-rc.15, so a DEFAULT build on x86_64-apple-darwin has no prebuilt ORT to download (see Q3b). The claim that fastembed cannot be used on the Intel Mac is overstated: fastembed has a non-ORT path. Features `bert-text` (candle-core + candle-nn + hf-hub, no ort), `ort-load-dynamic` (user-supplied ORT dylib), `fancy-regex` (tokenizers/fancy-regex, avoids onig), plus `qwen3`, `nomic-v2-moe`, `mkl`, `accelerate`, `metal`. The README says bert-text loads 'Any BERT checkpoint with CLS pooling ... [mxbai-embed-large-v1] is the tested one.' So default-features=false with features ['bert-text','fancy-regex'] should avoid ORT. I did not compile this. No actual build was run by me either. The blazen-embed-fastembed stub claim was not checked.

<details><summary>Skeptic evidence</summary>

crates.io fastembed/7.8.0 features map and dependency list (ort =2.0.0-rc.15, optional, features ndarray/std/api-24; tokenizers ^0.23.2 default-features=false; hf-hub ^0.5.0), fastembed-rs README lines 41-53 and 363-391. Note bge-small is CLS-pooled, but the README names only mxbai as tested, so bge-small on this path is untested by upstream.

</details>

Sources: https://crates.io/api/v1/crates/fastembed/7.8.0; https://docs.rs/crate/blazen-embed-fastembed/0.6.7/source/src/lib.rs

### Q3d — ort offers pure-Rust alternative backends (ort-tract, ort-candle); can fastembed use them?

- **Verdict:** partially_correct (confidence medium)

ort-tract 0.5.0+0.23 (2026-10-12), ort-candle 0.6.0+0.11.1 (2026-11-22) and ort-web 0.5.0+1.30 are all MIT OR Apache-2.0. Usage per ort docs: depend on ort with `default-features = false, features = ["std","ndarray","alternative-backend"]` and call `ort::set_api(ort_tract::api())`. The docs list only partial API support (🔷 for Session/SessionBuilder; "Only Tensor types are supported"). Version trap: published ort-tract 0.5.0 depends on `ort-sys =2.0.0-rc.14`, while fastembed 7.8.0 pins ort =2.0.0-rc.15. Because ort-sys has `links = "onnxruntime"`, both cannot coexist, so fastembed 7.8.0 + ort-tract 0.5.0 should fail to resolve (main branch already bumps it to rc.15, unpublished). ort-candle 0.6.0 pins ort-sys =rc.15, so it is version-compatible. fastembed documents none of this; whether BERT ONNX graphs run fully through candle-onnx/tract via the ort shim is unverified.

**Spec impact proposed:** Do not rely on fastembed + ort alternative backends. If ONNX models are needed in pure Rust, call tract-onnx directly.

Sources: https://crates.io/api/v1/crates/ort-tract/0.5.0+0.23/dependencies; https://crates.io/api/v1/crates/ort-candle; https://ort.pyke.io/backends/tract; https://raw.githubusercontent.com/pykeio/ort/main/backends/tract/Cargo.toml

### Q3e — Intel Mac as a Rust host (context)

- **Verdict:** new_info (confidence high)

Rust blog 2025-08-19: "In Rust 1.90.0, the target `x86_64-apple-darwin` will be demoted to Tier 2 with host tools." Automated tests "are no longer guaranteed to be run", but "The standard library and the compiler will continue to be built and distributed." Reason: GitHub "will no longer provide free macOS x86_64 runners for public repositories." Combined with ORT and Homebrew dropping Intel Mac, CI for x86_64-apple-darwin will be hard to obtain.

**Spec impact proposed:** Spec: Intel Mac is a supported dev host, but CI matrix = Linux x86_64/aarch64 + macOS aarch64; Intel Mac verified locally.

Sources: https://blog.rust-lang.org/2025/08/19/demoting-x86-64-apple-darwin-to-tier-2-with-host-tools

### Q4a — candle for BERT-family embedders on CPU

- **Verdict:** confirmed (confidence high) — decision-critical
- **Skeptic re-check:** upheld

candle-core / candle-transformers 0.11.1 (2026-10-31), MIT OR Apache-2.0. candle-transformers has modules bert, distilbert, jina_bert, modernbert, nomic_bert, xlm_roberta, qwen3, stella_en_v5. The bert example uses `--model-id` (e.g. BGE). README: "Optimized CPU backend with optional MKL support for x86 and Accelerate for macs." candle-core default features = [] (no MKL/Accelerate/CUDA). It uses the pure-Rust `gemm` crate and depends on tokenizers with `default-features=false, features=["fancy-regex"]` (no onig, no esaxx C++). Checked configs: bge-small-en-v1.5 BertModel 384d 12 layers; all-MiniLM-L6-v2 BertModel 384d 6 layers; multilingual-e5-small BertModel 384d vocab 250037; arctic-embed-s BertModel; multilingual-e5-base is XLMRobertaModel 768d. Loads safetensors from local files. No primary-source CPU throughput number was found for Intel x86_64. An unverified estimate for bge-small at about 16 tokens/text is several thousand texts/minute on 16 threads.

**Spec impact proposed:** Make candle (bert module) the default embedding runtime. Add a throughput benchmark acceptance test (target >= 2,000 short texts/min on the dev box).

Sources: https://crates.io/api/v1/crates/candle-core/0.11.1; https://crates.io/api/v1/crates/candle-core/0.11.1/dependencies; https://raw.githubusercontent.com/huggingface/candle/main/README.md; https://raw.githubusercontent.com/huggingface/candle/main/candle-transformers/src/models/mod.rs; https://huggingface.co/BAAI/bge-small-en-v1.5/raw/main/config.json

### Q4b — tract-onnx running ONNX exports

- **Verdict:** confirmed (confidence medium)

tract-onnx 0.23.11 (2026-11-27), MIT OR Apache-2.0, pure Rust (deps: prost, nom, memmap2, tract-hir/nnef/onnx-opl; optional tract-transformers). README: "tract loads ONNX and NNEF models ... on a Linux / macOS / Windows workstation". CPU backend: "CPU (x86, ARMv6/7/8, ARM SVE) ... tract-linalg ... Hand-rolled SIMD micro-kernels." It also runs transformer LLM examples. HF repos ship onnx/model.onnx for bge-small (133 MB), all-MiniLM-L6-v2 (90 MB, plus a 23 MB quantised version) and arctic-embed-s (133 MB / 34 MB quantised). Running those exact exports in tract was not tested; quantised ONNX graphs (QLinear/DynamicQuantize ops) are the most likely to hit unsupported ops.

**Spec impact proposed:** List tract as a secondary pure-Rust runtime for ONNX-only models. Candle stays primary because it loads safetensors directly.

Sources: https://crates.io/api/v1/crates/tract-onnx; https://raw.githubusercontent.com/sonos/tract/main/README.md; https://huggingface.co/api/models/BAAI/bge-small-en-v1.5?blobs=true

### Q4c — model2vec-rs static embeddings (potion-*)

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** weakened

model2vec-rs 0.5.1 (2026-11-24, MSRV 1.88). crates.io shows "non-standard" because it uses license-file; the LICENSE is "MIT License, Copyright (c) 2025 The Minish Lab". It loads safetensors via `StaticModel::from_pretrained`, `from_bytes`, `from_owned/borrowed/shared`. It supports f32/f16/i8 weights and `quantize_int8()` ("cosine similarity above 0.9997"). Models: potion-base-8M 256d (30 MB), potion-base-32M 512d (129 MB), potion-retrieval-32M 512d (129 MB), potion-multilingual-128M 256d, 101 languages (512 MB). New: blink-8M 256d (31 MB, MIT, 2026-11-08) and blink-multilingual-64M (256 MB). Quality (MTEB retrieval, potion card): all-MiniLM-L6-v2 42.92, potion-retrieval-32M 35.06, potion-base-32M 32.67, potion-base-8M 31.11. blink-8M card (MTEB eng v2, 256d): blink-8M 38.86, potion-retrieval-32M 34.64. bge-small: 51.68. Speed (README, M3 Pro): "1.13M texts/second" single thread, "4.93M texts/second" all cores.

**Spec impact proposed:** Add model2vec-rs as the fast/small tier (and a candidate default for low-resource installs). State the retrieval-quality gap of roughly 13-17 MTEB-retrieval points versus bge-small.

**Skeptic correction:** Mostly accurate, but the quality gap is stated too narrowly and mixes benchmarks. Verified: model2vec-rs 0.5.1 (2026-11-24, MSRV 1.88, license 'non-standard' on crates.io, README badge says MIT); from_pretrained/from_bytes/from_owned etc.; f32/f16/i8 weights; quantize_int8 'cosine similarity above 0.9997'; speed '1.13M texts/second' single thread and '4.93M texts/second' (the README benchmark text says blink-8m, 666,808 texts; the 'M3 Pro' hardware detail was not seen in my grep). MTEB retrieval on the potion cards: all-MiniLM-L6-v2 42.92, potion-retrieval-32M 35.06, potion-base-32M 32.67, potion-base-8M 31.11. bge-small-en-v1.5 is 51.68 and bge-base 53.25 (BAAI card, MTEB v1). So the gap to bge-small is about 16.6 (retrieval-32M) to 20.6 (base-8M), not '13-17'. blink-8M's 38.86 (and potion-retrieval-32M 34.64) come from the blink-8M card's MTEB(eng, v2) at 256 dims, a different benchmark, so they must not be compared with bge-small's 51.68. Sizes verified from the HF API: potion-base-8M 30 MB, base-32M 129, retrieval-32M 129, blink-8M 31 MB (created 2026-11-08, MIT), blink-multilingual-64M 256 MB (created 2026-11-17, MIT), potion-multilingual-128M 512 MB (MIT, 256d, 101 languages). The 512d for base-32M and retrieval-32M is confirmed by the blink card.

<details><summary>Skeptic evidence</summary>

model2vec-rs crates.io features map: default ['onig','hf-hub'], and BOTH 'onig' and 'fancy-regex' features include 'tokenizers/esaxx_fast'. Dependencies: tokenizers ^0.21 default-features=false, hf-hub ^0.4 (ureq), safetensors ^0.5. HF model cards fetched live.

</details>

Sources: https://crates.io/api/v1/crates/model2vec-rs/0.5.1; https://raw.githubusercontent.com/MinishLab/model2vec-rs/main/README.md; https://huggingface.co/minishlab/potion-retrieval-32M; https://huggingface.co/minishlab/potion-base-8M; https://huggingface.co/minishlab/blink-8M

### Q4d — fastembed non-ORT options

- **Verdict:** new_info (confidence medium)

fastembed 7.8.0 has candle features: `bert-text` (dep:candle-core, candle-nn, hf-hub), qwen3, nomic-v2-moe, plus metal/cuda/mkl/accelerate. README: "BERT-family encoders are available behind the `bert-text` feature flag (candle backend). Any BERT checkpoint with CLS pooling loads through `BertTextEmbedding` ... mixedbread-ai/mxbai-embed-large-v1 is the tested one." So bge-* (CLS pooling) should work. all-MiniLM and e5 use mean pooling and are not covered by BertTextEmbedding as documented. Using it requires `default-features = false` (otherwise ORT and onig are pulled in) and still pulls hf-hub ^0.5 (ureq). fastembed lists no model2vec/potion models.

**Spec impact proposed:** Optional: `fastembed { default-features=false, features=["bert-text","fancy-regex"] }` is a pure-Rust route for bge. A small direct candle wrapper (about 150 lines, any pooling mode) is simpler and avoids hf-hub.

Sources: https://crates.io/api/v1/crates/fastembed/7.8.0; https://raw.githubusercontent.com/Anush008/fastembed-rs/main/README.md

### Q4e — Newer options (embed_anything, burn-based crates)

- **Verdict:** new_info (confidence medium)

embed_anything 0.7.1 (2026-07-10, Apache-2.0) depends on candle-*, model2vec-rs, hf-hub, reqwest, tokio, pdf2image, image, text-splitter, with optional ort/aws-sdk-s3/intel-mkl. Default features = ["rustls-tls"]. It is a heavy ingestion framework, not a lean embedder. A crates.io search for burn-based embedding crates found no established, maintained text-embedding crate on burn (only unrelated or very new crates).

**Spec impact proposed:** Do not adopt embed_anything or burn for the default embedder.

Sources: https://crates.io/api/v1/crates/embed_anything/0.7.1/dependencies; https://crates.io/api/v1/crates?q=burn%20embedding

### Q4f — tokenizers default C dependency (onig) vs pure-Rust fancy-regex

- **Verdict:** confirmed (confidence high) — decision-critical
- **Skeptic re-check:** weakened

tokenizers 0.23.2 (Apache-2.0) default features = ["progressbar", "onig", "esaxx_fast"]. onig -> onig_sys (C Oniguruma). `esaxx_fast` = ["esaxx-rs/cpp"] compiles C++ via cc; it is used only by the Unigram trainer, which falls back to `esaxx_rs::suffix_rs` when the feature is off. src/utils/mod.rs: `compile_error!("One of the `onig`, or `fancy-regex` features must be enabled")`. So the pure-Rust config is `default-features=false, features=["fancy-regex"]`. Trap: model2vec-rs features `onig` and `fancy-regex` BOTH enable `tokenizers/esaxx_fast` (C++). model2vec-rs pins tokenizers ^0.21, while candle/fastembed use ^0.23, so two tokenizers versions get built. tokenizers 1.0.0-rc.5 (2026-11-20) restructures features (`regex` -> fancy-regex).

**Spec impact proposed:** Require tokenizers with default-features=false + fancy-regex. For model2vec-rs use default-features=false plus a direct tokenizers dep with fancy-regex (feature unification), or vendor its roughly 300-line inference. Add a `cargo deny` / `cargo tree -e build` check banning cc/cmake build deps.

**Skeptic correction:** Confirmed for tokenizers 0.23.2 (Apache-2.0): default = ['progressbar','onig','esaxx_fast']; esaxx_fast = ['esaxx-rs/cpp']; esaxx-rs 0.1.10 has features cpp=['cc'], default=['cpp']; trainer.rs uses esaxx_rs::suffix when esaxx_fast is on and suffix_rs otherwise; utils/mod.rs line 15 `compile_error!("One of the `onig`, or `fancy-regex` features must be enabled")` when neither is on. model2vec-rs pins ^0.21 and both of its regex features enable tokenizers/esaxx_fast. fastembed and candle use ^0.23. But the finding presents 0.23.2 as current. The latest crates.io release is 1.0.0-rc.5 (2026-11-20, Apache-2.0); the highest stable is 0.23.2. 1.0.0-rc.5's default features are ['parallelism','serialize','normalizers','bpe','unigram','wordpiece','wordlevel','unicode-scripts'] with no onig, no esaxx_fast and no progressbar, and a 'regex' feature mapping to fancy-regex. So the 1.0 line removes the C dependency by default. I did not verify the 1.0 crate split (tk-serialize / tk-encode) beyond the feature map.

<details><summary>Skeptic evidence</summary>

crates.io API for tokenizers 0.23.2 and 1.0.0-rc.5; downloaded tokenizers-0.23.2.crate source. hf-hub: latest on crates.io is 1.0.0 (Apache-2.0, features blocking/rustls-tls/socks, default []), while fastembed uses ^0.5.0 and model2vec-rs ^0.4, so the two use older lines. I did not examine the TLS backend of the 0.x lines beyond fastembed's hf-hub-native-tls and hf-hub-rustls-tls feature names.

</details>

Sources: https://crates.io/api/v1/crates/tokenizers/0.23.2; https://crates.io/api/v1/crates/tokenizers/0.23.2/download (src/utils/mod.rs, src/models/unigram/trainer.rs); https://crates.io/api/v1/crates/model2vec-rs/0.5.1/download (Cargo.toml); https://crates.io/api/v1/crates/esaxx-rs

### Q4g — hf-hub for downloads (licence, TLS backend)

- **Verdict:** new_info (confidence high)

hf-hub 1.0.0 (2026-07-10, Apache-2.0) is now async-first: reqwest ^0.13, tokio, hf-xet ^1.5.3, features default=[], blocking, rustls-tls, socks. reqwest 0.13.5 default-tls = rustls with `__rustls-aws-lc-rs` (aws-lc-sys is C). hf-hub 0.5.0 (used by fastembed) and 0.4 (used by model2vec-rs) have default ["default-tls","tokio","ureq"] with default-tls = native-tls (OpenSSL on Linux).

**Spec impact proposed:** Don't depend on hf-hub. Fetch the 2-3 model files (model.safetensors, tokenizer.json, config.json) with the daemon's existing HTTP client from pinned HF revision URLs and verify SHA-256 from a manifest.

Sources: https://crates.io/api/v1/crates/hf-hub/versions; https://crates.io/api/v1/crates/hf-hub/1.0.0/dependencies; https://crates.io/api/v1/crates/reqwest

### Q4-draft-models — Draft bundles BAAI/bge-base-en-v1.5 and multilingual-e5-base, 768 dimensions

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Both are 768d (bge-base table: "768 | 512 | 63.55 | 53.25"; multilingual-e5-base config hidden_size 768, XLMRobertaModel). Sizes from the HF API: bge-base model.safetensors 438 MB; multilingual-e5-base 1112 MB (vocab 250002). Licences: both MIT. bge-small-en-v1.5 gives 51.68 retrieval versus 53.25 for bge-base at 384d and 133 MB.

**Spec impact proposed:** Change the default to bge-small-en-v1.5 (384d). Make dimension a per-collection config, not a hard-coded 768. Do not bundle multilingual-e5-base (1.1 GB).

Sources: https://huggingface.co/BAAI/bge-base-en-v1.5; https://huggingface.co/api/models/intfloat/multilingual-e5-base?blobs=true; https://huggingface.co/intfloat/multilingual-e5-base/raw/main/config.json

### Q5 — Model licences and which are MIT/Apache and <=150 MB

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

From HF API tags and safetensors sizes: bge-small-en-v1.5 MIT 133 MB (OK); bge-base-en-v1.5 MIT 438 MB; all-MiniLM-L6-v2 apache-2.0 91 MB (OK); multilingual-e5-small MIT 471 MB; multilingual-e5-base MIT 1112 MB; e5-small-v2 MIT 133 MB (OK); potion-base-8M MIT 30 MB (OK); potion-base-32M MIT 129 MB (OK); potion-retrieval-32M MIT 129 MB (OK); potion-multilingual-128M MIT 512 MB; blink-8M MIT 31 MB (OK); thenlper/gte-small MIT 67 MB (OK); gte-base-en-v1.5 apache-2.0 547 MB (custom code); nomic-embed-text-v1.5 apache-2.0 547 MB (nomic_bert); snowflake-arctic-embed-s apache-2.0 133 MB (OK); arctic-embed-xs 90 MB, card says "Arctic is licensed under the Apache-2" (no HF licence tag); google/embeddinggemma-300m licence "gemma", gated, 1211 MB (not permissive). No multilingual transformer model fits in 150 MB at f32.

**Spec impact proposed:** Allowlist for defaults: bge-small-en-v1.5, arctic-embed-s, all-MiniLM-L6-v2, potion-*/blink-8M. Exclude embeddinggemma (Gemma licence) from defaults. Multilingual is opt-in (multilingual-e5-small, or potion-multilingual / blink-multilingual-64M).

Sources: https://huggingface.co/api/models/<id>?blobs=true for each model listed; https://huggingface.co/Snowflake/snowflake-arctic-embed-xs

### Q6 — Recommendation for the default local embedder

- **Verdict:** new_info (confidence medium) — decision-critical

First choice: candle 0.11 bert + BAAI/bge-small-en-v1.5. It is pure Rust, works on Intel Mac CPU, MIT, 133 MB, 384d, MTEB retrieval 51.68 (97% of bge-base's 53.25). Trade-off: transformer inference is about 2-3 orders of magnitude slower than static embeddings but still well within thousands of short texts per minute (estimate, not measured). Alternative in the same slot: snowflake-arctic-embed-s (Apache-2.0, 133 MB, retrieval 51.98). Fallback: model2vec-rs + potion-retrieval-32M (MIT, 129 MB, 512d), or blink-8M (MIT, 31 MB, 256d). Trade-off: about 1M texts/s with near-instant load, but retrieval is roughly 35-39 versus 51.7. Multilingual opt-in: multilingual-e5-small via candle (471 MB f32, needs "query: "/"passage: " prefixes) or blink-multilingual-64M (256 MB).

**Spec impact proposed:** Embedder trait with two built-in impls (CandleBert, StaticModel2Vec) plus a deterministic hash-based TestEmbedder for unit tests. Models are downloaded at first run (never in unit tests) and pinned by revision + SHA-256.

Sources: (Q4a, Q4c, Q5 sources)

### Q7a — f16 storage has "less than 0.1% recall delta" (per Qdrant practice)

- **Verdict:** unverifiable (confidence high)

Qdrant docs give no recall figure for float16. The vectors page says float16 "shrinks vector storage to half of its original size, with a small loss of precision per value" and shows deltas around 1.4e-4. It also warns: "float16 keeps the same relative error for every value, so in embeddings where a few very large values dominate the score, their rounding errors don't cancel out. This happens with models like OpenAI's text-embedding-ada-002, CLIP, and Cohere." Qdrant now also offers Turbo16/Turbo8/Turbo4 datatypes ("about 7.5x closer to your original float32 vectors" than float16). The quantization guide does not mention f16.

**Spec impact proposed:** Remove the "<0.1% recall delta" claim or mark it as a target measured by the project's own recall@10 benchmark against exact f32 search.

Sources: https://qdrant.tech/documentation/concepts/vectors/; https://qdrant.tech/documentation/guides/quantization/

### Q7b — int8 scalar quantisation with quantile calibration plus rescoring

- **Verdict:** partially_correct (confidence high)

Qdrant: "Currently, Qdrant supports only `int8`." "The quantile is used to calculate the quantization bounds. For instance, if you specify `0.99` as the quantile, 1% of extreme values will be excluded". Examples use `"quantile": 0.99`. "In our experiments, we found that the error introduced by scalar quantization is usually less than 1%. However, this value depends on the data". Rescoring: "By default, rescoring is only enabled for four quantization methods: binary quantization, TurboQuant 1 Bit, TurboQuant 1.5 Bit, and TurboQuant 2 Bit. Other quantization methods do not rescore by default." So Qdrant does NOT rescore int8 by default. The draft's int8 + quantile + rescore design is valid, but rescoring is optional in Qdrant practice.

**Spec impact proposed:** Spec int8 with quantile=0.99 calibration and the quoted "usually <1%" figure. Make rescore a config flag (default on, since originals are in RAM).

Sources: https://qdrant.tech/documentation/guides/quantization/

### Q7c — Typical oversampling factor

- **Verdict:** new_info (confidence high)

Qdrant: oversampling "Defines how many extra vectors should be pre-selected using quantized index, and then re-scored". Worked example: "if oversampling is 2.4 and limit is 100, then 240 vectors will be pre-selected". Request examples use 2.0. Binary quantisation: "an oversampling factor of 3 as a starting point". Reported: "0.98 recall@100 with 4x oversampling" (ada-002), "0.9966 recall with 3x oversampling and rescoring" (text-embedding-3-large).

**Spec impact proposed:** Default oversampling 2.0 for int8 and 3.0 for any binary/1-bit mode, configurable.

Sources: https://qdrant.tech/documentation/guides/quantization/

### Q8a — std::simd (portable SIMD) on stable Rust, late 2026

- **Verdict:** refuted (confidence high)

doc.rust-lang.org/stable (docs version 1.100.1) std::simd: "🔬 This is a nightly-only experimental API. ( portable_simd #86656 )". hnsw_rs's `stdsimd` feature likewise needs nightly (`#![cfg_attr(feature = "stdsimd", feature(portable_simd))]`).

**Spec impact proposed:** Don't plan on std::simd. Stable Rust only.

Sources: https://doc.rust-lang.org/stable/std/simd/index.html; https://raw.githubusercontent.com/jean-pierreBoth/hnswlib-rs/master/src/lib.rs

### Q8b — wide crate as safe SIMD

- **Verdict:** confirmed (confidence high)

wide 1.7.1 (2026-09-14), "Zlib OR Apache-2.0 OR MIT", MSRV 1.89, no_std, deps bytemuck + safe_arch 1.2.0 (same triple licence). Zero `unsafe` occurrences in src/lib.rs. It provides f32x4/x8/x16 and i8x16/x32/x64, i16x8/16/32, etc. README: "On x86, x86_64, wasm32 and aarch64 neon this is implemented with explicit intrinsic usage (via safe_arch)". Selection is compile-time (`#[cfg(target_feature="avx")]`), so a default x86_64 build uses SSE2 paths unless built with `-C target-feature`/`target-cpu`. Runtime dispatch to AVX2 needs calling a `#[target_feature]` fn, which requires unsafe and is not possible under forbid(unsafe_code).

**Spec impact proposed:** wide is allowed as an optional kernel backend. Document that AVX2 requires building with target-cpu flags (e.g. x86-64-v3) since runtime dispatch is ruled out.

Sources: https://crates.io/api/v1/crates/wide/1.7.1; https://crates.io/api/v1/crates/wide/1.7.1/download (src/lib.rs, src/f32x8_.rs, README.md)

### Q8c — Plain chunked loops autovectorise well enough for dot / L2 on f32 and i8

- **Verdict:** partially_correct (confidence high) — decision-critical

LLVM vectorizer docs: floating-point reductions are vectorised "only when at least the -fassociative-math -fno-signed-zeros -fno-trapping-math subset of -ffast-math is used on most targets". So a naive `sum += a*b` f32 loop does not vectorise its reduction on x86_64. Integer reductions (i8 widened to i32) are associative and do vectorise. New in stable Rust 1.98.0: `f32::algebraic_add/algebraic_mul/...` ("allow the compiler to optimize floating point operations using all the usual algebraic properties ... may unlock vectorization"), safe code. Caveat from the docs: "Algebraic operations are non-deterministic ... may produce different results even within a single program run." Without algebraic ops, the manual approach is 8 or 16 independent accumulators via `chunks_exact`, which is deterministic for a given build.

**Spec impact proposed:** Kernel spec: i8 dot/L2 as plain widening loops. f32 dot/L2 as a fixed-lane-count multi-accumulator loop (deterministic), with an optional `algebraic_*` variant. Tests compare distances with tolerance, never exact bits, and HNSW tie-breaks use id order.

Sources: https://llvm.org/docs/Vectorizers.html; https://doc.rust-lang.org/stable/std/primitive.f32.html#algebraic-operators

## Recommendations from this track

- Replace the fastembed/ORT default with a pure-Rust candle BERT embedder (bge-small-en-v1.5, 384d) and keep an ORT/fastembed embedder as an opt-in feature for Linux / Apple-silicon only. The Intel Mac dev machine cannot use prebuilt ORT (ort-sys rc.15 has no x86_64-apple-darwin; ONNX Runtime has had no Intel-mac binaries since 1.24).
- Make embedding dimension a per-collection parameter recorded in index metadata. Never hard-code 768, and refuse to mix embedder ids or dimensions in one collection.
- Write the HNSW in-house: owned Vec storage, no lifetimes (so Arc/ArcSwap snapshots are trivial), `seed: u64`, single-threaded deterministic build mode for tests, tombstone RoaringBitmap, and a planner. The planner should use exact scan when |filter AND live| <= max(k, 1000) or the ratio is below 1% (hannoy defaults), use ACORN-1 2-hop expansion for selective filters, fall back to exact search past a visited limit (Lucene), and compact on tombstone ratio.
- Use exact brute-force search as the correctness oracle in tests. Measure recall@10 for f16 and int8 (quantile 0.99, oversampling 2.0, rescore on) on a fixed seeded synthetic set and a small real-embedding fixture. Replace the unsourced "<0.1% recall delta" with measured thresholds.
- Enforce dependency rules mechanically: cargo-deny licence allowlist (it will flag OpenLDAP for hannoy/heed and GPL-only options; self_cell is Apache-2.0 OR GPL-2.0-only, so acceptable), plus a CI check that no build-dependency is cc/cmake/bindgen in the default feature set. That catches onig_sys, esaxx-rs/cpp, aws-lc-sys and ort-sys.
- Configure tokenizers as `default-features = false, features = ["fancy-regex"]` everywhere. If model2vec-rs is used, disable its default features and supply fancy-regex through a direct tokenizers dependency, because its own feature flags force the C++ esaxx_fast.
- Avoid hf-hub (1.0 pulls reqwest+aws-lc-rs+hf-xet+tokio; 0.4/0.5 pull native-tls). Download pinned model files over the daemon's own HTTP client with SHA-256 verification, and cache them under the data dir.
- Unit tests must never download models. Use a deterministic hash/feature-hashing TestEmbedder, and keep real-model tests behind an `--ignored` or feature-gated integration suite.
- Distance kernels: plain safe Rust with fixed multi-accumulator loops (deterministic). Optionally use `wide` or `f32::algebraic_*` (stable since 1.98) behind a feature. Document that AVX2 requires `-C target-cpu=x86-64-v3` builds, because runtime dispatch needs unsafe.

## Open questions left by this track

- No primary-source CPU throughput figure was found for candle bge-small-en-v1.5 on Intel x86_64 (16 threads). A local benchmark is needed to confirm 'thousands of short texts per minute' (estimated, not measured).
- Could not quote the official ONNX Runtime 1.24 GitHub release notes directly: github.com/microsoft/onnxruntime returned HTTP 404 to unauthenticated requests on 2026-11-29. The quote comes from a newreleases.io mirror of the 1.24.1 notes and is corroborated by PyPI wheel tags.
- Whether fastembed 7.8.0 compiles with default-features=false + bert-text only (no `onnx`) was not tested by building, because the session was read-only.
- Whether ort-candle or ort-tract can run fastembed's BERT ONNX graphs end to end (op coverage, SessionBuilder options fastembed calls) is unverified. ort-tract 0.5.0's ort-sys =rc.14 pin versus fastembed's rc.15 looks like a resolver conflict (links = "onnxruntime"), inferred from manifests but not reproduced.
- MTEB retrieval numbers come from different benchmark versions (bge card: MTEB v1 15-task retrieval; potion cards: their subset; blink-8M: MTEB eng v2 at 256d), so cross-family comparisons are approximate.
- How much unsafe or FFI the microsoft `diskann` 0.62 Rust crate uses, and its API stability, were not checked.
- Not checked whether Homebrew still supports building onnxruntime from source on Intel macOS 26 (no Intel bottle exists).

## Gaps the skeptic found

- fastembed 7.8.0 has a non-ORT path: feature `bert-text` (candle-core/candle-nn/hf-hub), plus `ort-load-dynamic`, `fancy-regex`, `qwen3`, `nomic-v2-moe`, `mkl`, `accelerate`, `metal`. `onnx` is itself an optional feature. So fastembed with default-features=false is an option on Intel Mac, though upstream tests only mxbai-embed-large-v1 on the bert-text path (CLS pooling).
- The tokenizers crate has moved to 1.0.0-rc.5 (2026-11-20), whose default features no longer include onig or esaxx_fast. The 0.23.2-based guidance (default-features=false + fancy-regex) applies to the 0.x line only. Also hf-hub is now 1.0.0 (Apache-2.0) while fastembed (^0.5) and model2vec-rs (^0.4) use old lines, so several hf-hub and tokenizers versions can coexist.
- Q7 (quantization claims against Qdrant: f16 recall delta, int8 quantile calibration, oversampling factor) and Q8 (std::simd on stable, `wide` crate, autovectorisation) were not covered by the findings. I only confirmed that `wide` is at 1.7.1 (2026-09-14) with licence 'Zlib OR Apache-2.0 OR MIT'. std::simd stable status and the Qdrant quantization documentation were not checked.
- Q1c/d/f were not covered. From the README: hnsw_rs supports standard numeric element types, with Levenshtein on u16 and a generic Distance<T> trait. Dump and reload use Serde, with mmap only on the data part and 'not on graph part'. Direct deps include anndists, mmap-rs ^0.7, cpu-time, rayon ^1.12, parking_lot, hashbrown, rand ^0.10, num_cpus, lazy_static. Their licences were not verified. Incremental insert was not examined.
- Q2 alternatives left unchecked: DiskANN-style crates, kiddo, and whether hannoy/arroy use C LMDB (heed). arroy and hannoy are 0.9.0 and 0.3.0, both MIT, released 2026-10-22. Only crates.io metadata was seen. usearch 2.26.6 is Apache-2.0 with a C++ core. instant-distance (2023-06-26) and rust-cv hnsw (2021-07-19) have not been released for years.
- Whether ort-tract/ort-candle can be used underneath fastembed was not established. ort docs say alternative backends are experimental, and fastembed's own feature list has no such backend, so a fastembed-on-tract path is unproven. ort-tract is MIT OR Apache-2.0 and ort-candle is at 0.6.0+0.11.1.
- Q6, the actual recommendation matrix, is absent from the findings. The primary-source facts above support candle plus bge-small-en-v1.5 as the first choice (133 MB MIT, MTEB retrieval 51.68, no C deps with fancy-regex), with model2vec/potion or blink-8M as the small-and-fast fallback, but CPU throughput on Intel is unmeasured. Optional MKL (intel-mkl-src) is a C/Fortran binary dependency, so it conflicts with the pure-Rust goal.
- Quality gap framing: potion/blink vs bge-small numbers come from different MTEB versions (v1 vs eng v2, 256-dim truncation), and the 13-17 point gap should be corrected to about 16.6 to 20.6 on like-for-like MTEB v1 retrieval. Qdrant's full_scan_threshold is in KB of vector data (1 'Kb' = one 256-dim vector), not a vector count, so a 384-dim collection reaches the threshold at fewer vectors.
