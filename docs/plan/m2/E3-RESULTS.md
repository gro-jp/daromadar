# E3 results: PZ-07-1, PZ-07-4, PZ-13-6

Date: 2026-12-04. No vendor quota was used. Nothing in `/Volumes/data/wt/m2-decisions` was edited.

Spec text tested: branch `spec/m2-decisions` at `f7ffeca`. The spec writer committed `f524dcf`, `8b8f84a` and
`f7ffeca` while this ran. I re-extracted both test inputs from the new head, and they are byte-identical to what I
tested:

| input | extracted from | SHA-256 |
|---|---|---|
| spec 07 §3 first `cedarschema` block (lines 157–213) | `specs/07-POLICY-APPROVALS-AND-BUDGETS.md` | `405d629f7576c9a5d0ed578a07abd928a9b0411aabc4341e73e12f6f036e2c70` |
| spec 07 §3 `dev_effect` line (line 225) | same | `3619f17c4c82987573e504a455089cad21cd8074a3ac20348bb332f7e6522192` |
| spec 13 §6.8 `memory_lexical_docs` DDL with its 3 indexes (lines 2020–2039 at `f7ffeca`) | `specs/13-CONTROL-PLANE-SCHEMA.md` | `29294482281f071d961eb4061d133832e730a688082010544f4f3c62498a3d72` |

## Summary

| probe | answer | spec change | consumer change |
|---|---|---|---|
| PZ-07-1 | **confirmed** | none | add `M2` |
| PZ-07-4 | **confirmed** | none | add `M2` |
| PZ-13-6 | **confirmed for its first half** (the generated column, on PostgreSQL 18.7 by test and on PostgreSQL 16 from the manual and source). The second half (non-ASCII tokenization) is not settled. It already has its own entry, PZ-15-2, which stays `pending` | recommended: narrow the spec 13 §6.8 marker and the probe question to the first half (text below) | add `M2` |

There is one extra finding, which is an **owner question**. cedar-policy 4.15.0 always pulls in `chrono` 0.4.45. Both
`deny.toml`'s `[bans]` and its `[advisories]` check reject that, so `cargo deny check` will fail as soon as
`daromadar-policy` depends on `cedar-policy`. It must be answered before the policy-engine package starts. See the
last section.

---

## PZ-07-1: does cedar-policy 4.15.0 parse spec 07 §3's schema text?

**Question** (probes.toml): "the cedarschema spelling of the IP extension type (`ipaddr`) and the `entity X = { … }`
attribute form are taken from Cedar's documented grammar but are not covered by the research notes; test S1 parses
this exact text". Marker: spec 07 line 216.

**Method.**
- I built a scratch crate outside every repository, at `/Volumes/data/wt/scratch-e3/e3probe/`.
- It was created with `cargo new` (toolchain 1.100.1), and its only dependency is `cedar-policy = "=4.15.0"`.
- The build command was `CARGO_BUILD_JOBS=2 nice -n 10 cargo +1.100.1 build --offline` (2 min 33 s).
- The schema text was cut out of the spec with `awk` (first `cedarschema` fence), not retyped. The program reads it
  with `include_str!`.
- The program does five things:
  1. Parse the text with `Schema::from_cedarschema_str` and count the warnings.
  2. Parse the dev-tools variant: the `dev_effect` line inserted before the namespace's closing brace, as §3 says.
  3. Parse a negative control with `ipaddr` misspelt as `ipaddress`.
  4. Run strict validation of policies that use the `ipaddr` methods and the entity attribute records, with two
     negative controls.
  5. Build schema-checked entities and a schema-checked request, with `ip` in the context
     (`RestrictedExpression::new_ip`).

**Evidence** (program output, verbatim):

```
== PZ-07-1 ==
[release schema (spec 07 section 3, verbatim)] parse OK; warnings = 0
  actions (16): Daromadar::Action::"artifact_read", Daromadar::Action::"browser_interact", Daromadar::Action::"browser_read", Daromadar::Action::"browser_secret_fill", Daromadar::Action::"egress_connect", Daromadar::Action::"http_get", Daromadar::Action::"http_mutate", Daromadar::Action::"interact", Daromadar::Action::"memory_read", Daromadar::Action::"memory_write", Daromadar::Action::"schedule_manage", Daromadar::Action::"schedule_read", Daromadar::Action::"vault_list", Daromadar::Action::"workspace_exec", Daromadar::Action::"workspace_read", Daromadar::Action::"workspace_write"
  entity types (10): Daromadar::Actor, Daromadar::Binary, Daromadar::Host, Daromadar::MemoryScope, Daromadar::Origin, Daromadar::Path, Daromadar::Run, Daromadar::Schedule, Daromadar::VaultHandle, Daromadar::Workspace
[dev-tools schema (dev_effect line before the closing brace)] parse OK; warnings = 0
  actions (17): ... the 16 above plus Daromadar::Action::"dev_effect"
  entity types (10): (same)
[negative control (ipaddr misspelt as ipaddress)] parse ERROR (Display): failed to resolve type: ipaddress
[positive: ipaddr methods and entity attributes] strict validation passed = true, passed without warnings = true
[negative: string operator on an ipaddr attribute] strict validation passed = false, passed without warnings = false
  error: for policy `policy0`, unexpected type: expected String but saw ipaddr
[negative: unknown entity attribute] strict validation passed = false, passed without warnings = false
  error: for policy `policy0`, attribute `hostname` on entity type `Daromadar::Origin` not found
...
[schema case policies] strict validation passed = true, passed without warnings = true
```

The positive policy set (strict mode) used:
- `context.ip.isInRange(ip("10.0.0.0/8"))`
- `resource.scheme`, `resource.host` and `resource.port` on `Origin`
- `resource.pins.contains(…)` on `VaultHandle`
- `context.pin_match`
- `principal.trigger_origin`
- `!resource.quarantine`
- `principal in Daromadar::Actor::"owner"`

The schema-checked `Entities::from_entities(…, Some(&schema))` and `Request::new(…, Some(&schema))` then accepted:
- Workspace, Actor (`kind`), Run (`trigger_origin`, parents Actor and Workspace), Host, and Origin (`scheme`, `host`,
  `port`, parent Host);
- a context with all ten required `Ctx` attributes plus `origin`, `host`, `port`, `ip`, `source` and
  `operator_allowlisted`.

The 16 actions match spec 07 §2's `PolicyAction` enum: 16 variants plus `DevEffect` under `dev-tools`.

**Answer: confirmed.**
- `ip?: ipaddr` resolves to the `ipaddr` extension type. The negative controls show that the parser checks the name,
  and that the validator treats the attribute as `ipaddr`, not `String`.
- `entity X [in [P]] = { … }` declares real attribute records.
- Test S1's "zero warnings" holds for both the release and the dev-tools text.

**Spec text change:** none.

**probes.toml entry** (proposed):

```toml
status = "confirmed"
consumers = ["M2", "m4-policy"]
result = "2026-12-04, cedar-policy 4.15.0 (newest on crates.io) in a scratch crate outside the workspace: `Schema::from_cedarschema_str` parses spec 07 §3's schema text byte for byte with zero warnings (16 actions, 10 entity types), and with the `dev_effect` line inserted before the closing brace (17 actions, zero warnings). `ip?: ipaddr` resolves to the ipaddr extension type: strict validation accepts `context.ip.isInRange(ip(…))` and rejects `context.ip like …` with `expected String but saw ipaddr`; the misspelling `ipaddress` fails with `failed to resolve type: ipaddress`. The `entity X in [P] = { … }` attribute records reach the validator: `resource.host`, `resource.pins.contains(…)` and `principal.trigger_origin` pass, and `resource.hostname` fails with `attribute hostname on entity type Daromadar::Origin not found`. Schema-checked `Entities::from_entities` and `Request::new` accept the §4.3 entities and a context with `ip`"
```

The consumer list may be just `["M2"]`, which is how PZ-07-2 and PZ-07-3 were written. Keeping `m4-policy` only
records a later user.

---

## PZ-07-4: does `Diagnostics::reason()` list the satisfied forbids on a forbid Deny?

**Question** (probes.toml): "on a Deny caused by a forbid, `Diagnostics::reason()` lists the satisfied forbids; test
E3 pins the behaviour". Marker: spec 07 lines 390–392, used by `DenyReason::Forbidden { rule_ids }` (line 88) and
`Evaluation.determining` (line 104).

**Method.** I read the 4.15.0 source of `cedar-policy` and `cedar-policy-core` (cargo registry,
`~/.cargo/registry/src/index.crates.io-*/`). I then ran six cases in the same scratch crate: five without a schema,
and one with spec 07's schema, schema-checked entities and a schema-checked request.

**Evidence: source.**
- `cedar-policy-4.15.0/src/api.rs:1116-1118`: `Authorizer::is_authorized` calls the core `is_authorized` and converts
  the result with `.into()`.
- `cedar-policy-core-4.15.0/src/authorizer.rs:76-78`: `is_authorized(...) = self.is_authorized_core(q, pset,
  entities).concretize()`.
- Lines 95–150 of the same file sort every policy into true, false, residual or errored permits and forbids.
  - Line 131 records an evaluation error.
  - Line 136 (`ErrorHandling::Skip => false`) files an erroring policy as *not satisfied*.
- `cedar-policy-core-4.15.0/src/authorizer/partial_response.rs:475-487`, verbatim:
  ```rust
  impl From<PartialResponse> for Response {
      fn from(p: PartialResponse) -> Self {
          let decision = if !p.satisfied_permits.is_empty() && p.satisfied_forbids.is_empty() {
              Decision::Allow
          } else {
              Decision::Deny
          };
          Response::new(
              decision,
              p.must_be_determining().map(|p| p.id().clone()).collect(),
              p.errors().collect(),
          )
      }
  }
  ```
- Same file, lines 209–219: `must_be_determining()` returns the satisfied permits if there are no true or residual
  forbids, else "the true forbids" (`definitely_satisfied_forbids()`). A concrete request has no residuals.
- `cedar-policy-4.15.0/src/api.rs:1283-1299`: `Diagnostics { reason: HashSet<PolicyId>, errors: Vec<…> }`.
  Line 1359 has `pub fn reason(&self) -> impl Iterator<Item = &PolicyId>`, documented as "the policies that
  contributed to the decision".

**Evidence: test output** (verbatim). Each id is shown as `PolicyId(@id, effect)`:

```
== PZ-07-4 (no schema) ==
[case 1: two satisfied forbids, one false, one erroring, two satisfied permits] decision = Deny; reason = [policy2(@id=f_x1, Forbid), policy3(@id=f_yz, Forbid)]; errors = 1
  error: error while evaluating policy `policy5`: record does not have the attribute `nope`
[case 2: no permit and no forbid satisfied (NoPermit)] decision = Deny; reason = []; errors = 0
[case 3: one satisfied forbid, no satisfied permit] decision = Deny; reason = [policy1(@id=f_yz, Forbid)]; errors = 0
[case 4: Allow with two satisfied permits] decision = Allow; reason = [policy0(@id=p_all, Permit), policy1(@id=p_x1, Permit)]; errors = 0
[case 5: only an erroring forbid and a permit] decision = Allow; reason = [policy0(@id=p_all, Permit)]; errors = 1
  error: error while evaluating policy `policy1`: record does not have the attribute `nope`
== PZ-07-4 (spec 07 schema, schema-checked entities and request) ==
[case 6: egress_connect to 10.1.2.3] decision = Deny; reason = [policy1(@id=deny_private_v4, Forbid)]; errors = 0
```

**Answer: confirmed.**
- On a forbid Deny, the reason set is exactly every satisfied forbid. It holds no permits, and no forbid that is false
  or that errored.
- On a no-permit Deny, the reason set is empty.
- On Allow, the reason set is every satisfied permit, as spec 07 §5.1 step 4 says.

These facts already match spec 07:
- The set is a `HashSet`, so its order is arbitrary. Spec 07 §2 already sorts `rule_ids` and `determining`.
- An erroring forbid is skipped, and Cedar then returns Allow with one error (case 5). That is the case §5.1 step 3
  turns into `Deny(EvaluationError)` and test E4 pins.
- `@id` does not replace the `PolicyId` (`policy0`, `policy1`, …), so §5.1 step 4's
  `PolicySet::annotation(&id, "id")` is the right way to read rule ids.

**Spec text change:** none.

**probes.toml entry** (proposed):

```toml
status = "confirmed"
consumers = ["M2", "m4-policy"]
result = "2026-12-04, cedar-policy and cedar-policy-core 4.15.0 source plus a scratch test: `Authorizer::is_authorized` converts the core `PartialResponse` with `From<PartialResponse> for Response` (core src/authorizer/partial_response.rs), whose reason set is `must_be_determining()`: every satisfied forbid when at least one forbid is satisfied, else every satisfied permit; an erroring policy counts as not satisfied (`ErrorHandling::Skip`, core src/authorizer.rs). Test: two satisfied forbids, one false forbid, one erroring forbid and two satisfied permits give Deny with reason = exactly the two satisfied forbids (and one error); a satisfied forbid with no satisfied permit gives Deny with that forbid; nothing satisfied gives Deny with an empty reason; Allow lists every satisfied permit; an erroring forbid alone does not deny (Allow with one error), which §5.1 step 3 turns into Deny(EvaluationError). The reason set is a HashSet, so callers sort; `@id` does not replace the PolicyId"
```

---

## PZ-13-6: a `STORED` generated `to_tsvector` column with a constant `regconfig`

**Question** (probes.toml): "a `STORED` generated column using `to_tsvector` with a constant `regconfig` is accepted
as immutable on PostgreSQL 16; and spec 15's `lexical_pg_tokenization_parity` probe for non-ASCII terms". The marker
is spec 13 lines 2087–2088 at `f7ffeca` (§6.8, `0008_memory.sql`).

### First half: the generated column

**Method on PostgreSQL 18.**
- Server: the local integration server at `127.0.0.1:55432` (`DAROMADAR_IT_PG_URL` in `.config/it.env`; the URL
  holds no password).
- Client: the PostgreSQL 18 `psql`, run with `-X` and `LC_ALL=C`.
- Database: a throwaway `e3_probe_pz136` (UTF8, libc, `C`/`C`), dropped afterwards.
- Script: `/Volumes/data/wt/scratch-e3/pg/probe.sql`. Output: `/Volumes/data/wt/scratch-e3/pg/probe.out`.
- The script ran spec 13's DDL verbatim (`awk` extract) after a stand-in parent table. That parent has only the
  referenced key: `daromadar.memory_index_generations (workspace_id uuid, generation_no integer, PRIMARY KEY (…))`.
- It then checked the catalogue, insert and update, a direct write to `tsv`, the query form of spec 15 §12.4 (with
  `EXPLAIN`), and `default_text_search_config` independence. It also tried three variants: spec 15's spelling, the
  one-argument form and a run-time cast. A fourth table, written without `STORED`, shows the PostgreSQL 18 default
  kind.

**Evidence on PostgreSQL 18.7** (from `probe.out`, verbatim excerpts):

```
PostgreSQL 18.7 on x86_64 macOS, 64-bit
 e3_probe_pz136   | UTF8 | c              | C          | C
=== spec 13 DDL verbatim
CREATE TABLE
CREATE INDEX
CREATE INDEX
CREATE INDEX
 attname | attgenerated |                    expr
 tsv     | s            | to_tsvector('simple'::regconfig, analyzed)
 to_tsvector(regconfig,text)  | i
 to_tsvector(text)            | s
 regconfigin(cstring) | s
 note      | alpha beta gamma 42 beta | '42':4 'alpha':1 'beta':2,5 'gamma':3
 fact      | zeta eta                 | 'eta':2 'zeta':1          (after UPDATE of analyzed)
ERROR:  cannot insert a non-DEFAULT value into column "tsv"
DETAIL:  Column "tsv" is a generated column.
 Bitmap Heap Scan on memory_lexical_docs
   Recheck Cond: (tsv @@ '''beta'' | ''zeta'''::tsquery)
   ->  Bitmap Index Scan on memory_lexical_docs_tsv
 fact      |   0.1      (ts_rank_cd)
 note      |   0.2
 the running cats | 'cats':3 'running':2 'the':1 | 'cat':3 'run':2     (default_text_search_config = english does not change tsv)
--- V1 spec 15 section 12.4 spelling: to_tsvector('simple', analyzed)
CREATE TABLE
 to_tsvector('simple'::regconfig, analyzed)
--- V2 one-argument form
ERROR:  generation expression is not immutable
--- V3 'simple'::text::regconfig
ERROR:  generation expression is not immutable
--- V4 no STORED keyword
 daromadar.v4 | tsv     | v
```

**Evidence for PostgreSQL 16.** These come from the PostgreSQL 16 manual and the `REL_16_STABLE` source, fetched
with `curl` into `/Volumes/data/wt/scratch-e3/pg16-src/`. I did not run a live PostgreSQL 16 server.
- Manual 16, §5.3 Generated Columns: "The generation expression can only use immutable functions and cannot use
  subqueries or reference anything other than the current row in any way."
- Manual 16, CREATE TABLE: "Any functions and operators used must be immutable."
- Manual 16, §12.2.2 Creating Indexes, shows exactly this kind of column: `ALTER TABLE pgweb ADD COLUMN
  textsearchable_index_col tsvector GENERATED ALWAYS AS (to_tsvector('english', coalesce(title, '') || ' ' ||
  coalesce(body, ''))) STORED;`. It also says that only the two-argument form is unaffected by
  `default_text_search_config`.
- Manual 16, §4.2.9 Type Casts: "A cast applied to an unadorned string literal represents the initial assignment of a
  type to a literal constant value". So `'simple'::regconfig` is a constant fixed at parse time, while
  `'simple'::text::regconfig` is a run-time conversion through the stable `regconfigin` (variant V3).
- `src/include/catalog/pg_proc.dat` on REL_16_STABLE, line 9714: `{ oid => '3745', descr => 'transform to tsvector',
  proname => 'to_tsvector', … proargtypes => 'regconfig text', prosrc => 'to_tsvector_byid' }`. It names no
  `provolatile`, so the default applies: `src/include/catalog/pg_proc.h:74` `char provolatile BKI_DEFAULT(i);`
  (immutable). The one-argument `to_tsvector(text)` at line 9730 is `provolatile => 's'`, and `regconfigin` at line
  9790 is `'s'`. REL_18_STABLE, line 10099, has the same entry, which matches what the 18.7 catalogue shows.
- PostgreSQL 18 release notes, E.7.3.2: "Allow generated columns to be virtual, and make them the default … The
  write behavior can still be specified via the STORED option."
  - Spec 13 writes `STORED` explicitly, and it is the only generated column in the specs (checked with `grep`).
  - So PostgreSQL 16 and 18 build the same stored column. On 18, omitting `STORED` would give a virtual column
    (V4). A GIN index cannot be built on a virtual column.

**Would PostgreSQL 16 differ?** No, not for the first half: the function volatility, the generated-column rule and the
literal-cast rule are the same in 16 and 18. The manual and source settle it, so the owner route ("install 16, or
another route") is not needed. CI still runs spec 13's `generated_tsvector_column` integration test on
`postgres:16.16-trixie` and `postgres:18.7-trixie` (`.github/workflows/ci.yml` lines 293 and 295). That is the live
check on 16.

**Answer, first half: confirmed** on PostgreSQL 18.7 by test and on PostgreSQL 16 from the manual and source. Both
spellings (`'simple'::regconfig` in spec 13, `'simple'` in spec 15 §12.4) are stored as the same expression.

### Second half: non-ASCII tokenization parity (not settled; it belongs to PZ-15-2)

The same question already has its own entry, **PZ-15-2** (spec 15 §12.4 marker, `pending`, committed consumer
`m4-vault-wiring`). M2 builds migration 0008 but no lexical search, so M2 does not depend on this half. I tested it
on PostgreSQL 18.7 anyway, as input for PZ-15-2.

**Method.**
- Script: `/Volumes/data/wt/scratch-e3/pg/parity.sql`. Output: `/Volumes/data/wt/scratch-e3/pg/parity.out`.
- Terms: 21 single terms written as `U&'…'` escapes, so the code points are exact:
  - scripts: Arabic, Arabic with harakat, Arabic-Indic digits, Urdu, Han, katakana with the long-vowel mark,
    hiragana, Hangul, Devanagari, Thai, Cyrillic, Greek;
  - Latin forms: é in NFC and in NFD, ï, ñ/ú, ß, dotless i, full-width Latin;
  - ASCII: alphanumeric and digits.
- For each term, the script checks that `to_tsvector('simple', term)` holds exactly that term and that
  `to_tsquery('simple', term)` matches it. It also checks the whole space-joined string.
- It ran in four throwaway databases, all dropped afterwards:

| database | provider | LC_COLLATE / LC_CTYPE | result |
|---|---|---|---|
| `e3_probe_pz136` | libc | C / C | 21 of 21 terms exact, 21 lexemes, 0 missing, 0 extra |
| `e3_probe_pz136_bi` | builtin `C.UTF-8` | C / C | 21 of 21, same |
| `e3_probe_pz136_en` | libc | en_US.UTF-8 / en_US.UTF-8 (macOS libc) | 20 of 21: Arabic-Indic digits `١٢٣` parse as `blank,blank,blank` and are dropped (`n_lexemes 20, terms_missing 1`) |
| `e3_probe_pz136_icu` | icu `und` | en_US.UTF-8 / en_US.UTF-8 | same as en_US: the digits are dropped |

**Why the results differ.** The parser decides by the database's LC_CTYPE, not by the collation provider.
- In `src/backend/tsearch/wparser_def.c`, a C or POSIX ctype (`database_ctype_is_c`) makes the parser use its own
  wide string. Then "any non-ASCII symbol is considered an alpha character" (the `p_iswhat(alpha, 1)` table).
- Any other ctype uses libc `iswalpha` and `iswdigit` (`char2wchar` and `isw##type`).
- Lines 296–470 of the REL_16_STABLE file and lines 297–471 of the REL_18_STABLE file are identical (`diff` is
  empty). So 16 and 18 behave the same for a given ctype.

**What is not checked.** CI and spec 10's compose do not use the C ctype:
- They use the Debian images `postgres:16.16-trixie` and `postgres:18.7-trixie`. Spec 10 §4 sets only
  `POSTGRES_INITDB_ARGS: "--auth-host=scram-sha-256 --auth-local=scram-sha-256 --encoding=UTF8"`.
- The images set `ENV LANG en_US.utf8` (docker-library `16/trixie/Dockerfile` and `18/trixie/Dockerfile`, line 74).
  So those databases get glibc's `en_US.utf8` ctype.
- glibc's classes were not tested (no container was started). glibc may classify the Arabic-Indic digits differently
  from macOS libc.
- The local integration server is C/C, so a parity test that passes locally can still fail in CI.

For PZ-15-2, not for M2: the probe should name the ctype it runs under. One fix is to pin it. PostgreSQL 16 can use
`--lc-ctype=C` or `--locale=C`. PostgreSQL 17 and later also allow the builtin `C.UTF-8` provider, with LC_CTYPE C as
tested above. A doctor check `db.ctype` beside `db.encoding` would go with it. This is spec 10/15 work for whoever
settles PZ-15-2. The committed consumer `m4-vault-wiring` on PZ-15-2 looks odd for a memory question; the spec
writer may want to check it.

A parser-free generated column, `array_to_tsvector(string_to_array(analyzed, ' '))`, is accepted (both functions are
`provolatile i`). It is not a drop-in fix:
- it stores no positions, so `ts_rank_cd` returns 0;
- term frequency is lost;
- the query side (`to_tsquery`) still goes through the parser, so a query for `١٢٣` was still ignored with "text-search
  query contains only stop words or doesn't contain lexemes". Output: `/Volumes/data/wt/scratch-e3/pg/alt.out`.

### Recommended changes for PZ-13-6

M2 needs only the first half. So PZ-13-6 should ask only that, and point to PZ-15-2 for the rest. Otherwise
`confirmed` would cover an unsettled question.

**Spec 13 §6.8, marker sentence.** Replace:

```
**Probe:** a `STORED` generated column using `to_tsvector` with a constant `regconfig` is accepted as immutable on
PostgreSQL 16; and spec 15's `lexical_pg_tokenization_parity` probe for non-ASCII terms.
```

with:

```
**Probe:** a `STORED` generated column using `to_tsvector` with a constant `regconfig` is accepted as immutable on
PostgreSQL 16 — settled `confirmed` 2026-12-04 (PZ-13-6). Whether the `simple` parser keeps non-ASCII terms whole
is spec 15 §12.4's own probe.
```

The marker mapping `contains = "a \`STORED\` generated column"` still matches.

**Spec 13 "Decisions taken in this spec"**, new bullet (the list is unnumbered):

```
- The §6.8 probe on the generated `tsv` column is settled `confirmed` (2026-12-04, PZ-13-6): PostgreSQL 18.7 runs
  the DDL as written and refuses the one-argument `to_tsvector` and a run-time `text` → `regconfig` cast with
  "generation expression is not immutable"; PostgreSQL 16 declares `to_tsvector(regconfig, text)` immutable, and its
  manual (§5.3, §12.2.2) shows the same kind of stored column. `STORED` stays explicit, because PostgreSQL 18 makes
  generated columns virtual by default and a virtual column cannot carry the GIN index. The marker no longer carries
  spec 15's tokenization question, which has its own probe (spec 15 §12.4).
```

**probes.toml entry** (proposed):

```toml
question = "a `STORED` generated column using `to_tsvector` with a constant `regconfig` is accepted as immutable on PostgreSQL 16."
status = "confirmed"
consumers = ["M2", "m4-memory"]
result = "2026-12-04, local PostgreSQL 18.7 integration server (throwaway database, dropped) plus the PostgreSQL 16 manual and REL_16_STABLE source: spec 13 §6.8's `memory_lexical_docs` DDL runs verbatim (attgenerated `s`, expression `to_tsvector('simple'::regconfig, analyzed)`), the GIN index serves `tsv @@ to_tsquery('simple', …)`, updates recompute `tsv`, and `default_text_search_config` does not change it; spec 15 §12.4's spelling `to_tsvector('simple', analyzed)` is stored as the same expression; the one-argument form and `'simple'::text::regconfig` fail with `generation expression is not immutable`. PostgreSQL 16 is the same: `to_tsvector(regconfig, text)` takes the default provolatile `i` in REL_16_STABLE pg_proc.dat (pg_proc.h `BKI_DEFAULT(i)`), the 16 manual requires immutable generation functions (§5.3) and shows a STORED `to_tsvector('english', …)` column (§12.2.2), and a cast on a bare literal assigns the type at parse time (§4.2.9). Non-ASCII tokenization is PZ-15-2's question"
```

If the spec writer prefers not to touch spec 13 text, the minimum is the narrowed `question` and the `result` above.
The spec 13 marker would then still name the parity half, so the bullet and marker edit are the cleaner choice.

---

## Text for the decision that records E3

Spec 11 decision 63 recorded the earlier group Z results, so this record also belongs in spec 11. Proposed text
(the number is the next free one; it cites no plan file):

```
<n>. Three more group Z entries settled before M2 code uses them (2026-12-04), from primary sources and with no
    quota: PZ-07-1 and PZ-07-4 from the cedar-policy 4.15.0 source and a scratch crate outside the workspace that
    parses spec 07 §3's schema text byte for byte, and PZ-13-6 on the PostgreSQL 18.7 integration server (a
    throwaway database, dropped afterwards) plus the PostgreSQL 16 manual and source. All three are `confirmed` and
    gain the consumer `M2`, because M2's policy engine and migration `0008_memory.sql` rely on them. PZ-13-6 now asks
    only about the generated column; whether the `simple` parser keeps non-ASCII terms whole stays with PZ-15-2,
    whose answer depends on the database's LC_CTYPE (whole under C, not always under en_US.UTF-8).
```

---

## Extra finding (owner question): cedar-policy 4.15.0 always pulls in `chrono`

Found while building PZ-07-1's scratch crate. It is not one of the three probes. It blocks the policy-engine package
at `cargo deny check`, the third step of `cargo xtask verify`.

**Evidence.**
- `cedar-policy-core-4.15.0/Cargo.toml:52`: `datetime = ["dep:chrono"]`. Line 54 sets
  `default = ["ipaddr", "decimal", "datetime"]`.
- `cedar-policy-4.15.0/Cargo.toml:164-165` and `cedar-policy-formatter-4.15.0/Cargo.toml:47-48` both depend on
  `cedar-policy-core = "=4.15.0"` without `default-features = false`. So core's default `datetime` is always on,
  whatever features `daromadar-policy` picks.
- Checked with `cargo tree` on a second scratch manifest, `cedar-policy = { version = "=4.15.0", default-features =
  false, features = ["ipaddr", "decimal"] }`:
  ```
  chrono v0.4.45
  └── cedar-policy-core v4.15.0
      ├── cedar-policy v4.15.0
      └── cedar-policy-formatter v4.15.0
  cedar-policy-core feature "datetime"
  └── cedar-policy-core feature "default"
      ├── cedar-policy v4.15.0 …
      └── cedar-policy-formatter v4.15.0 …
  ```
- The crates.io sparse index (fetched 2026-12-04) lists 4.15.0 as the newest release of both crates. Its
  `cedar-policy` entry depends on `cedar-policy-core =4.15.0` with `default_features = True`. So no newer release
  avoids chrono.
- cargo-deny 0.22.2 on the scratch crate, using a copy of the repository's `deny.toml` (output in
  `/Volumes/data/wt/scratch-e3/deny-bans.log` and `deny-adv.log`):
  ```
  error[banned]: crate 'chrono = 0.4.45' is explicitly banned
     ┌─ deny.toml:66:14
  66 │   { crate = "chrono",     use-instead = "jiff", reason = "RUSTSEC-2026-0543 unmaintained [research: deps Q6-chrono]" },
     ├ chrono v0.4.45
       └── cedar-policy-core v4.15.0
  error[unmaintained]: chrono is unmaintained
     ├ ID: RUSTSEC-2026-0543
     ├ Solution: No safe upgrade is available!
  ```
  The scratch run also reported `cedar-policy` itself as banned. That is only because the scratch crate is not
  `daromadar-policy`, the wrapper named in `deny.toml` line 97. It does not apply in the workspace.
- `cargo deny` on `main` does not see this yet, because no crate depends on `cedar-policy` so far.
- Spec 00 has three places that assume Cedar does not bring in chrono:
  - line 535: `cedar-policy = { … }   # default features (ipaddr, decimal, datetime)`;
  - line 864: the chrono ban, which has no wrapper;
  - lines 1426–1428: "Not used, with reason: `chrono` …".
- PZ-16-1 checked rmcp "without chrono", so keeping chrono out of the tree has been a deliberate goal.

**Options** (one choice for the owner):
- **A (recommended).** Allow chrono only under `cedar-policy-core`:
  - add `wrappers = ["cedar-policy-core"]` to the chrono ban;
  - add one advisory ignore for RUSTSEC-2026-0543, with a reason and a review date;
  - record this in spec 00 §6, §12 and a decision bullet, and edit `deny.toml` the same way.
  - Reason: Cedar is spec 07's engine, no Cedar release avoids chrono, and the wrapper still bans every other path to
    chrono. The advisory says "unmaintained", not "vulnerable". chrono is MIT OR Apache-2.0 (allowed).
  - Verified: with exactly this change, cargo-deny on the scratch crate reports `advisories ok`. The chrono ban error
    is gone; only the scratch-only `cedar-policy` wrapper line remains (`deny-optionA.log`).
- **B.** Patch `cedar-policy` and `cedar-policy-formatter` through `[patch.crates-io]` with forks that set
  `default-features = false` on core. This needs a git source (`allow-git = []` today), a fork to maintain and a
  spec 00 change. Not recommended.
- **C.** Keep the ban and wait for an upstream release that makes `datetime` optional (no such issue or release was
  checked). This blocks the policy engine for an unknown time.
- **D.** Replace Cedar. This is a spec 07 redesign. Not recommended.

**Exact text for option A**, verified with cargo-deny 0.22.2:
- `deny.toml` line 66 and spec 00 §6 line 864:
  ```
  { crate = "chrono",     use-instead = "jiff", wrappers = ["cedar-policy-core"], reason = "RUSTSEC-2026-0543 unmaintained [research: deps Q6-chrono]; only cedar-policy-core may use it (its default datetime feature, always on in cedar-policy 4.15.0)" },
  ```
- `deny.toml` `[advisories] ignore` and spec 00 §6 lines 923–925, as a new first entry:
  ```
  { id = "RUSTSEC-2026-0543", reason = "chrono (unmaintained) reaches the tree only through cedar-policy-core's default datetime feature, which cedar-policy 4.15.0 always enables; the bans wrapper keeps every other path out; review by 2027-06-01 or when a cedar release makes chrono optional" },
  ```
- Spec 00 line 535 comment: `# default features (ipaddr, decimal, datetime); datetime pulls chrono through
  cedar-policy-core and cannot be turned off in 4.15.0; never partial-eval/tpe/protobufs`. Make the same edit to the
  root `Cargo.toml` line 151.
- Spec 00 line 1426: "Not used, with reason: `chrono` (except inside `cedar-policy-core`, see §6), …".
- Spec 00 "Decisions taken in this spec", new bullet: "cedar-policy 4.15.0 enables cedar-policy-core's default
  `datetime` feature, which pulls in chrono 0.4 (RUSTSEC-2026-0543, unmaintained); no 4.x release avoids it. chrono
  is allowed only as a dependency of `cedar-policy-core` (bans wrapper) and the advisory is ignored with a review
  date; daromadar code never names chrono (2026-12-04, owner answer: "<quoted>")."

**Timing.** The answer is needed before the policy-engine package adds `cedar-policy` to `daromadar-policy`. If the
answer comes before the spec pull request merges, the change can ride in it. Otherwise it needs its own small spec
pull request, which also edits `deny.toml`.

---

## Clean-up

- Scratch crate: `/Volumes/data/wt/scratch-e3/e3probe/` (sources, `Cargo.lock`, the extracted schema text, and the
  copied and edited `deny.toml`). The second manifest `/Volumes/data/wt/scratch-e3/e3nodef/` was only resolved with
  `cargo tree`. Both `target/` directories are deleted.
- PostgreSQL: the four throwaway databases `e3_probe_pz136`, `_en`, `_bi` and `_icu` are dropped. A count of
  `e3_probe%` databases afterwards returns 0. No role was created.
- Downloaded public sources and manual pages are kept for reference in `/Volumes/data/wt/scratch-e3/pg16-src/` and
  `/Volumes/data/wt/scratch-e3/index/`.
- No workspace cargo build or test was run, and nothing in `/Volumes/data/wt/m2-decisions` was changed.
