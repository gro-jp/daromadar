# Research track: ClickStack, ClickHouse and OpenTelemetry

Read-only fact-check of the Gemini-drafted specs, run on 2026-11-29 against primary sources.
Each decision-critical finding was then re-checked by an independent skeptic agent;
its verdict and any correction are shown under the finding. Findings are research notes,
not decisions: the decisions are in the specs.

## Summary

The draft's main license claim is wrong. Every official ClickStack image except the embedded-in-ClickHouse UI runs MongoDB. That includes clickhouse/clickstack-local. Its build target is "all-in-one-noauth", it installs Alpine 3.9's mongodb 4.0.5 and runs `mongod --dbpath /data/db`. Under MongoDB's own FAQ, 4.0.5 (released after 2018-10-16) is SSPL. The image "clickhouse/clickstack-app" does not exist (Docker Hub 404). The app image is clickhouse/clickstack. The only zero-MongoDB option ClickHouse documents is the UI embedded in ClickHouse 26.2+. It has no saved dashboards or searches and no alerting. FerretDB in place of MongoDB is shown only in a FerretDB-written blog post (July 2025, HyperDX v2 branch). ClickHouse docs do not mention it. GenAI semantic conventions moved out of the core semconv repo into open-telemetry/semantic-conventions-genai (v0.1.0, 2026-11-21, still Development status). Attribute names changed: `gen_ai.usage.cache_creation.input_tokens` became `gen_ai.usage.cache_write.input_tokens`, and `gen_ai.system` became `gen_ai.provider.name`. The Rust semconv crate 0.33.1 still has the old names behind feature "semconv_experimental" and marks them deprecated.

| Item | Draft | Verified (2026-11-29) |
|---|---|---|
| clickstack-local | ClickHouse+collector+UI, zero MongoDB | ClickHouse 26.10.3.7 + collector (otelcol 0.165.0) + UI + MongoDB 4.0.5 (SSPL); auth off; tags 2.47.0 / 2 / latest / 2-nightly |
| clickstack-all-in-one | bundles MongoDB | Confirmed; auth on; volumes /data/db, /var/lib/clickhouse, /var/log/clickhouse-server |
| Multi-container | clickstack-app + FerretDB, "100% SSPL-free" | App is clickhouse/clickstack:2.47.0; reference compose uses mongo:5.0.32-focal; FerretDB not documented by ClickHouse |
| Embedded UI | 26.2+ | Confirmed (blog: "With ClickHouse 26.2..."); no persistence or alerting |
| HyperDX license | MIT | Confirmed (LICENSE "MIT License, Copyright (c) 2023 DeploySentinel, Inc."; image labels MIT) |
| ClickHouse | Apache-2.0 | Confirmed |
| FerretDB | Apache-2.0 | Confirmed; latest 2.7.0; needs PostgreSQL with DocumentDB extension (MIT), image ghcr.io/ferretdb/postgres-documentdb:17-0.107.0-ferretdb-2.7.0 |
| Rust OTel | n/a | opentelemetry / _sdk / -otlp / -semantic-conventions 0.33.1; tracing-opentelemetry 0.34.0 (needs ^0.33.0) |
| Valkey | BSD-3 | 9.2.1, BSD-3-Clause; image valkey/valkey:9.2.1; brew valkey 9.2.1 |
| Redis | n/a | 8.x is RSALv2 / SSPLv1 / AGPLv3 (your choice); 7.2 and earlier BSD-3 |
| PostgreSQL | 17/18 | 19.0 released 2026-11-19; images postgres:19.0, 18.7, 17.12 |
| Intel Mac native | n/a | ClickHouse ships x86_64 macOS builds (brew cask clickhouse 26.11.5.8 Intel variants; curl installer DIR="macos"); otelcol-contrib darwin_amd64 assets exist; full HyperDX app natively still needs MongoDB or a compatible store |

## Findings

### C1 — Docker image clickhouse/clickstack-local:latest runs ClickHouse (Apache-2.0), OTel Collector (Apache-2.0) and ClickStack UI (MIT) in local mode with zero MongoDB, exposing 8080/4317/4318/8123, data in /var/lib/clickhouse.

- **Verdict:** refuted (confidence high) — decision-critical
- **Skeptic re-check:** upheld

The image exists. Docker Hub tags: 2.47.0 (2026-11-23), 2, latest, 2-nightly, with -amd64/-arm64 variants. The docs page says it bundles "ClickHouse", "ClickStack UI", "OpenTelemetry (OTel) collector (exposing OTLP on ports 4317 and 4318)" and "MongoDB (for persistent application state)", and "user authentication is disabled". The documented run command maps only 8080: `docker run -p 8080:8080 clickhouse/clickstack-local:latest`. Source code confirms MongoDB. release.yml builds `target: all-in-one-noauth` for NEXT_LOCAL_IMAGE_NAME_DOCKERHUB=clickhouse/clickstack-local. The Dockerfile runs `apk add --no-cache mongodb` from Alpine v3.9 (mongodb-4.0.5-r0), and entry.local.base.sh runs `mongod --quiet --dbpath /data/db`. The image EXPOSEs `8080 4317 4318 13133 8123 9000 8125/udp`. Compressed size is about 564 MB amd64, almost the same as all-in-one (564 MB). Base is ClickHouse 26.10.3.7-alpine; collector is otelcol 0.165.0.

**Spec impact proposed:** Remove "zero MongoDB". State that clickstack-local bundles MongoDB 4.0.5 (SSPL) with auth disabled. Pin clickhouse/clickstack-local:2.47.0, not latest. Add /data/db to the volumes. Ports 8123 and 9000 are only reachable if you publish them yourself.

Sources: https://clickhouse.com/docs/clickstack/deployment/local-mode-only.md; https://raw.githubusercontent.com/hyperdxio/hyperdx/main/docker/hyperdx/Dockerfile; https://raw.githubusercontent.com/hyperdxio/hyperdx/main/docker/hyperdx/entry.local.base.sh; https://raw.githubusercontent.com/hyperdxio/hyperdx/main/.github/workflows/release.yml; https://hub.docker.com/v2/repositories/clickhouse/clickstack-local/tags; http://dl-cdn.alpinelinux.org/alpine/v3.9/community/x86_64/

### C1b — Local mode: authentication, persistence, and where dashboards, saved searches and sources are stored (browser local storage?).

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Two different things are both called "local mode". (a) The clickstack-local Docker image: the app runs with IS_LOCAL_APP_MODE="DANGEROUSLY_is_local_app_mode💀", meaning no login. The frontend is built with NEXT_PUBLIC_IS_LOCAL_MODE=false. State goes to MongoDB (MONGO_URI mongodb://db:27017/hyperdx, dbpath /data/db). It survives restarts only if you mount /data/db and /var/lib/clickhouse. (b) The browser-only frontend build (NEXT_PUBLIC_IS_LOCAL_MODE=true, used by the embedded ClickHouse UI and the play demo). The deployment overview table describes it as "Runs in the browser with local storage" with limits "No auth, no persistence, no alerting, single-user only". Embedded-mode docs: "dashboards and saved searches are not retained across sessions". The overview table and the local-mode-only page contradict each other. Source code shows the Docker image uses MongoDB.

**Spec impact proposed:** Define "local mode" precisely in the spec. Treat the clickstack-local image as all-in-one without auth, not as a browser-storage mode.

Sources: https://clickhouse.com/docs/use-cases/observability/clickstack/deployment; https://raw.githubusercontent.com/hyperdxio/hyperdx/main/docker/hyperdx/entry.local.noauth.sh; https://raw.githubusercontent.com/hyperdxio/hyperdx/main/packages/app/src/config.ts; https://clickhouse.com/docs/clickstack/deployment/clickhouse-embedded.md

### C2 — clickhouse/clickstack-all-in-one bundles MongoDB (SSPL) for UI state.

- **Verdict:** confirmed (confidence high)

Docs: the all-in-one image includes ClickHouse, the ClickStack UI, the OTel collector and "MongoDB (for persistent application state)". "This option includes authentication". To persist data, "mount the paths /data/db, /var/lib/clickhouse and /var/log/clickhouse-server". Run: `docker run -p 8080:8080 -p 4317:4317 -p 4318:4318 clickhouse/clickstack-all-in-one:latest`. Current tags: 2.47.0 / 2 / latest (2026-11-23). The bundled MongoDB is Alpine 3.9's 4.0.5. MongoDB FAQ: "All versions of MongoDB's Community Server released on or after October 16, 2018, including patch fixes for prior versions, will be licensed under the SSPL." Alpine's APKBUILD still labels it 'AGPL3', but the upstream statement controls. ClickHouse documents no CPU or RAM numbers. It only warns that "components may compete for CPU and memory".

**Spec impact proposed:** Keep this, and pin clickhouse/clickstack-all-in-one:2.47.0. Note that the bundled MongoDB 4.0.5 is from 2018, EOL and unpatched. That is a security point as well as a license one.

Sources: https://clickhouse.com/docs/clickstack/deployment/all-in-one.md; https://raw.githubusercontent.com/hyperdxio/hyperdx/main/docker/hyperdx/Dockerfile; https://www.mongodb.com/legal/licensing/server-side-public-license/faq; https://git.alpinelinux.org/aports/plain/community/mongodb/APKBUILD?h=3.9-stable

### C3 — Multi-user: clickhouse/clickhouse-server + clickhouse/clickstack-otel-collector + clickhouse/clickstack-app with MONGO_URI pointed at FerretDB 2.x on PostgreSQL is "100% SSPL-free".

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Image names: clickhouse/clickstack-app does not exist (Docker Hub 404). The app image is clickhouse/clickstack (tags 2.47.0 / 2 / latest), pulled in the reference compose as docker.clickhouse.com/clickhouse/clickstack:2. The collector is clickhouse/clickstack-otel-collector:2.47.0. The reference compose pins clickhouse/clickhouse-server:26.10.3.7-alpine and db: mongo:5.0.32-focal, and sets the app's MONGO_URI: 'mongodb://db:27017/hyperdx'. ClickHouse's UI-only docs say "you must provide a MongoDB instance". ClickHouse docs never mention FerretDB. The only evidence that FerretDB works is a FerretDB-authored blog post (July 15 2025, HyperDX v2 branch, ghcr.io/ferretdb/ferretdb-eval:2, MONGO_URI mongodb://<user>:<pass>@ferretdb:27017/hyperdx). It lists no incompatibilities, and nobody has tested it against 2.47. FerretDB is Apache-2.0, latest 2.7.0 (2025-11-10). It needs PostgreSQL with the DocumentDB extension (MIT), e.g. ghcr.io/ferretdb/postgres-documentdb:17-0.107.0-ferretdb-2.7.0. If FerretDB works, that stack is SSPL-free, but neither ClickHouse nor HyperDX supports it.

**Spec impact proposed:** Rename clickstack-app to clickhouse/clickstack:2.47.0. Mark FerretDB as "community-demonstrated, not officially supported; must be validated by integration test". Pin ferretdb 2.7.0 and postgres-documentdb 17-0.107.0-ferretdb-2.7.0. Do not write "100% SSPL-free" without a caveat.

Sources: https://raw.githubusercontent.com/hyperdxio/hyperdx/main/docker-compose.yml; https://raw.githubusercontent.com/hyperdxio/hyperdx/main/.env; https://hub.docker.com/v2/repositories/clickhouse/clickstack-app/; https://clickhouse.com/docs/clickstack/deployment/hyperdx-only.md; https://ferretdb-blog-dev.pages.dev/full-stack-observability-hyperdx-ferretdb; https://raw.githubusercontent.com/FerretDB/FerretDB/main/README.md; https://raw.githubusercontent.com/FerretDB/FerretDB/main/CHANGELOG.md; https://raw.githubusercontent.com/documentdb/documentdb/main/LICENSE

### C4 — ClickHouse 26.2+ has an embedded ClickStack UI.

- **Verdict:** confirmed (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Blog: "With ClickHouse 26.2, the ClickStack observability UI is embedded directly in the binary. Install ClickHouse, open localhost:8123...". The extra footprint is "under 4.1 MB". Docs: "ClickStack is bundled directly into the ClickHouse server binary". Limitations: "not designed for production use"; no Alerting; "dashboards and saved searches are not retained across sessions"; no customizable query settings; no event patterns. No MongoDB and no collector are included. Ingest needs a separate OTel collector. Current ClickHouse: stable 26.11.5.8; LTS 26.8.50.9 and 26.3.74.3 images exist.

**Spec impact proposed:** This is the only zero-MongoDB ClickStack UI ClickHouse documents. Offer it as the SSPL-free option: ClickHouse 26.8 LTS or 26.11 plus a standalone collector. State that it has no saved dashboards or searches and no alerting, or keep dashboards as code.

Sources: https://clickhouse.com/blog/clickstack-embedded-clickhouse.md; https://clickhouse.com/docs/clickstack/deployment/clickhouse-embedded.md; https://hub.docker.com/v2/repositories/clickhouse/clickhouse-server/tags

### C5 — The ClickStack / HyperDX UI is MIT-licensed.

- **Verdict:** confirmed (confidence high)

hyperdxio/hyperdx LICENSE: "MIT License / Copyright (c) 2023 DeploySentinel, Inc.". The README links "MIT". Image labels: org.opencontainers.image.licenses="MIT" on all-in-one and on the collector Dockerfile. ClickHouse server LICENSE: "Copyright 2016-2026 ClickHouse, Inc. Apache License". The ClickStack collector is an OCB build from upstream otel/opentelemetry-collector-builder, which is Apache-2.0. HyperDX's packaging of it is labeled MIT. MongoDB is SSPL for versions on or after 2018-10-16. FerretDB is Apache-2.0. DocumentDB is MIT. Dockerfile labels point at github.com/ClickHouse/ClickStack as the source.

**Spec impact proposed:** none (add a per-component license table: HyperDX MIT, ClickHouse Apache-2.0, collector MIT packaging with Apache-2.0 components, MongoDB SSPL, FerretDB Apache-2.0, DocumentDB MIT)

Sources: https://raw.githubusercontent.com/hyperdxio/hyperdx/main/LICENSE; https://raw.githubusercontent.com/hyperdxio/hyperdx/main/docker/otel-collector/Dockerfile; https://raw.githubusercontent.com/ClickHouse/ClickHouse/master/LICENSE; https://raw.githubusercontent.com/FerretDB/FerretDB/main/LICENSE

### Q2a — ClickHouse schema written by the ClickStack collector: tables and column types, especially attribute storage.

- **Verdict:** confirmed (confidence high)

The tables are created in database `default`, which HYPERDX_OTEL_EXPORTER_CLICKHOUSE_DATABASE overrides. Tables: otel_logs, otel_traces, otel_metrics_gauge, otel_metrics_sum, otel_metrics_histogram, otel_metrics_exponential_histogram, otel_metrics_summary, hyperdx_sessions. The UI also references the rollups otel_logs_kv_rollup_15m and otel_traces_kv_rollup_15m. otel_traces columns: Timestamp DateTime64(9), TraceId String, SpanId String, ParentSpanId String, TraceState String, SpanName LowCardinality(String), SpanKind LowCardinality(String), ServiceName LowCardinality(String), ResourceAttributes Map(LowCardinality(String), String), ScopeName, ScopeVersion, SpanAttributes Map(LowCardinality(String), String), Duration UInt64 (ns), StatusCode LowCardinality(String), StatusMessage, Events.Timestamp/Name/Attributes (Array(Map(...))), Links.*. Also a MATERIALIZED column SampleRate. Table settings: ENGINE MergeTree, PARTITION BY toDate(Timestamp), ORDER BY (ServiceName, SpanName, toDateTime(Timestamp)), TTL toDate(Timestamp) + ${TRACES_TTL}. Docs: "ClickStack stores attributes as Map(LowCardinality(String), String) columns by default". A JSON schema is "beta" and "not recommended". The reference compose sets HYPERDX_OTEL_EXPORTER_CREATE_LEGACY_SCHEMA: 'true' with comment "TODO: use new schema", so the live DDL may differ from the docs.

**Spec impact proposed:** Spec MVs should read SpanAttributes['gen_ai.usage.input_tokens'] and cast with toUInt64OrZero. All map values are Strings. Alternatively add MATERIALIZED columns the way __hdx_materialized_* does. Check the DDL with SHOW CREATE TABLE on the pinned version.

Sources: https://clickhouse.com/docs/clickstack/ingesting-data/schemas.md; https://clickhouse.com/docs/clickstack/deployment/local-mode-only.md; https://raw.githubusercontent.com/hyperdxio/hyperdx/main/docker-compose.yml

### Q2b — Does the collector require an API key or authorization header for OTLP ingestion in each mode?

- **Verdict:** partially_correct (confidence medium) — decision-critical
- **Skeptic re-check:** weakened

Docs: "the OTLP endpoint is secured using an auto-generated ingestion API key... All telemetry data sent to the collector must include this API key", sent as header `authorization: <YOUR_INGESTION_API_KEY>`, found under Team Settings → API Keys. Since 2.x the collector also accepts a `Bearer ` prefix (changelog 808b3453). The collector must be given OPAMP_SERVER_URL pointing at the UI, which pushes the config. Source code (opampController.ts) adds the bearertokenauth extension only `if (collectorAuthenticationEnforced)`. The Team model defaults `collectorAuthenticationEnforced: { type: Boolean, default: false }`. The otlp/hyperdx receiver is attached only when at least one API key exists. So by default, after first setup, the receiver may accept requests without auth despite the docs. INGESTION_API_KEY is honored for all-in-one, local, or dev images, or when ENABLE_INGESTION_API_KEY is set. I have not confirmed this at runtime.

**Spec impact proposed:** Daemon always sends `authorization: <key>` (OTEL_EXPORTER_OTLP_HEADERS). Never rely on collector auth for security: bind 4317/4318 to localhost. With the embedded UI and upstream otelcol-contrib there is no API key unless you configure bearertokenauth yourself.

**Skeptic correction:** For the normal multi-user deployment, collector auth IS enforced by default. The finding's suggestion that the receiver may accept unauthenticated requests after first setup is wrong for registered teams. The routers/api/root.ts registration handler calls createTeam({collectorAuthenticationEnforced: true}), and the createTeam helper in controllers/team.ts also defaults the parameter to true; the false default in the Mongoose schema is a legacy default only. Auth is NOT enforced in local/noauth mode: LOCAL_APP_TEAM (used when IS_LOCAL_APP_MODE) hard-codes collectorAuthenticationEnforced:false, so the clickstack-local image accepts OTLP without a key. The embedded ClickHouse UI and upstream otelcol-contrib have no collector auth unless you configure it. Docs say the key goes in the header `authorization: <YOUR_INGESTION_API_KEY>` (Team Settings → API Keys), and since changelog 808b3453 the collector also accepts `Bearer`, `bearer` and `BEARER` prefixed forms.

<details><summary>Skeptic evidence</summary>

opampController.ts: `collectorAuthenticationEnforced = teams[0]?.collectorAuthenticationEnforced ?? (teams.length === 0 && config.ENABLE_INGESTION_API_KEY)`, and bearertokenauth/hyperdx is added to the otlp/hyperdx receiver's grpc and http protocols only if enforced. The `otlp/hyperdx` receiver is attached only when apiKeys.length > 0. INGESTION_API_KEY is honored only for all-in-one, local-app, dev, or when ENABLE_INGESTION_API_KEY is set. Docs (collector.md): "All telemetry data sent to the collector must include this API key for authentication." The same page says the collector "creates tables that store attributes as `Map(LowCardinality(String), String)` columns by default", with a beta JSON schema. Not verified at runtime.

</details>

Sources: https://clickhouse.com/docs/clickstack/ingesting-data/collector.md; https://clickhouse.com/docs/clickstack/getting-started/oss.md; https://raw.githubusercontent.com/hyperdxio/hyperdx/main/packages/api/src/opamp/controllers/opampController.ts; https://raw.githubusercontent.com/hyperdxio/hyperdx/main/packages/api/src/models/team.ts; https://raw.githubusercontent.com/hyperdxio/hyperdx/main/packages/api/CHANGELOG.md

### Q3a — OpenTelemetry GenAI semantic conventions: location and stability status as of late 2026.

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

Core semconv (v1.45.0) and opentelemetry.io/docs/specs/semconv/gen-ai/ now say: "GenAI semantic conventions have moved to the OpenTelemetry GenAI semantic conventions repository... no longer maintained in this repository." New repo: open-telemetry/semantic-conventions-genai. First release v0.1.0 (2026-11-21), "Lists changes since semantic-conventions v1.41.0... Depends on semantic-conventions v1.45.0". Every GenAI doc and attribute is "Status: Development". Breaking changes in v0.1.0 include: `gen_ai.usage.cache_creation.input_tokens` renamed to `gen_ai.usage.cache_write.input_tokens`; `gen_ai.workflow.name` replaced by `gen_ai.agent.name`; registry span types renamed to gen_ai.client.invoke_agent and gen_ai.execute_tool; "Require structured values for JSON-schema-defined attributes on spans and events, removing the JSON-string fallback for spans."

**Spec impact proposed:** Cite semantic-conventions-genai v0.1.0 and mark it Development, unstable. Pin the version in the spec. Keep the attribute names in one Rust module so renames are a single edit.

Sources: https://opentelemetry.io/docs/specs/semconv/gen-ai/; https://raw.githubusercontent.com/open-telemetry/semantic-conventions/main/docs/gen-ai/README.md; https://github.com/open-telemetry/semantic-conventions-genai; https://raw.githubusercontent.com/open-telemetry/semantic-conventions-genai/main/CHANGELOG.md

### Q3b — Exact GenAI attribute names (provider, models, operation, tokens incl. cache/reasoning, tools, agents, conversation).

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

From the genai registry: gen_ai.provider.name (replaces deprecated gen_ai.system); gen_ai.operation.name (values include `chat`, `generate_content`, `execute_tool`, `invoke_agent`, `create_agent`, `invoke_workflow`); gen_ai.request.model; gen_ai.response.model; gen_ai.response.id; gen_ai.response.finish_reasons; gen_ai.usage.input_tokens; gen_ai.usage.output_tokens; gen_ai.usage.cache_read.input_tokens; gen_ai.usage.cache_write.input_tokens; gen_ai.usage.reasoning.output_tokens; gen_ai.request.reasoning.level; gen_ai.conversation.id; gen_ai.agent.id/name/description/version; gen_ai.tool.name/type/description/call.id/call.arguments/call.result/definitions; gen_ai.input.messages, gen_ai.output.messages, gen_ai.system_instructions (all Opt-In). Note: "gen_ai.usage.cache_read.input_tokens: The value SHOULD be included in gen_ai.usage.input_tokens" and the same holds for cache_write. Reasoning tokens SHOULD be included in output_tokens. Span names: inference `{gen_ai.operation.name} {gen_ai.request.model}` (kind CLIENT); tool `execute_tool {gen_ai.tool.name}` (INTERNAL); agent `{gen_ai.operation.name} {gen_ai.agent.name}` (INTERNAL for invoke_agent internal); `create_agent {gen_ai.agent.name}` (CLIENT).

**Spec impact proposed:** Use cache_write, not cache_creation, and provider.name, not system. Document that input_tokens already includes the cached tokens, so a cost MV must not add cache_read and cache_write to input_tokens a second time.

Sources: https://raw.githubusercontent.com/open-telemetry/semantic-conventions-genai/main/docs/registry/attributes/gen-ai.md; https://raw.githubusercontent.com/open-telemetry/semantic-conventions-genai/main/docs/gen-ai/client-inference.md; https://raw.githubusercontent.com/open-telemetry/semantic-conventions-genai/main/docs/gen-ai/execute-tool.md; https://raw.githubusercontent.com/open-telemetry/semantic-conventions-genai/main/docs/gen-ai/gen-ai-agent-spans.md

### Q3c — Event/log conventions for prompt and completion content.

- **Verdict:** new_info (confidence high)

gen-ai-events.md (Development): "GenAI instrumentations MAY capture user inputs sent to the model and responses received from it as events." Content capture is controlled by env var `OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT` with values `NO_CONTENT` (Default), `SPAN_ONLY`, `EVENT_ONLY`, `SPAN_AND_EVENT`. Inference events: `gen_ai.client.inference.operation.details` and `gen_ai.client.inference.exception`. Evaluation: `gen_ai.evaluation.result`. Content attributes: gen_ai.input.messages, gen_ai.output.messages, gen_ai.system_instructions, gen_ai.tool.definitions, plus `*_ref` variants for externally stored content. The old per-message events (gen_ai.user.message, etc.) are not in the current registry. They were superseded before the move; I could not verify exactly when.

**Spec impact proposed:** Default to NO_CONTENT. Emit prompt and completion content only on gen_ai.client.inference.operation.details events (lands in otel_logs) when opted in, or store it in the audit store and reference it via *_ref attributes.

Sources: https://raw.githubusercontent.com/open-telemetry/semantic-conventions-genai/main/docs/gen-ai/gen-ai-events.md; https://raw.githubusercontent.com/open-telemetry/semantic-conventions-genai/main/docs/gen-ai/gen-ai-spans.md; https://raw.githubusercontent.com/open-telemetry/semantic-conventions-genai/main/docs/gen-ai/client-inference.md

### Q4a — Current mutually compatible Rust OTel crate versions.

- **Verdict:** new_info (confidence high)

crates.io max_stable_version: opentelemetry 0.33.1, opentelemetry_sdk 0.33.1, opentelemetry-otlp 0.33.1, opentelemetry-proto 0.33.1, opentelemetry-semantic-conventions 0.33.1, opentelemetry-appender-tracing 0.33.1 (all 2026-10-09). tracing-opentelemetry 0.34.0 (2026-09-23) depends on opentelemetry ^0.33.0 and opentelemetry_sdk ^0.33.0. Compatible set: opentelemetry/_sdk/-otlp 0.33 + tracing-opentelemetry 0.34.

**Spec impact proposed:** Pin opentelemetry = "0.33", opentelemetry_sdk = "0.33", opentelemetry-otlp = "0.33", tracing-opentelemetry = "0.34".

Sources: https://crates.io/api/v1/crates/opentelemetry; https://crates.io/api/v1/crates/opentelemetry-otlp; https://crates.io/api/v1/crates/tracing-opentelemetry/0.34.0/dependencies

### Q4b — opentelemetry-otlp features: grpc-tonic vs http-proto/reqwest; which avoids protoc/tonic.

- **Verdict:** new_info (confidence high)

Features (0.33.1): default = ["http-proto","reqwest-blocking-client","trace","metrics","logs","internal-logs"]. grpc-tonic = ["tonic","tonic-types","prost","http","tokio","opentelemetry-proto/gen-tonic"]. http-proto uses opentelemetry-proto/gen-tonic-messages = ["prost"], so no tonic. opentelemetry-proto has no build.rs and ships pre-generated code (README: "auto-generated Protobuf types"), so neither path needs protoc. Crate docs: default batch processors "run exports on SDK-owned background threads, so OTLP/HTTP should use the default reqwest-blocking-client". Async clients (`reqwest-client`, `hyper-client`) should not be used with them. gRPC: "the tonic client requires a Tokio runtime", and without #[tokio::main] the exporter must be built inside rt.block_on and the runtime must stay alive.

**Spec impact proposed:** Use default-features=false with features ["http-proto","reqwest-blocking-client","trace","logs","metrics"] (+ "reqwest-rustls" if TLS). Send to :4318. No tonic, no protoc.

Sources: https://crates.io/api/v1/crates/opentelemetry-otlp/0.33.1; https://raw.githubusercontent.com/open-telemetry/opentelemetry-rust/main/opentelemetry-otlp/Cargo.toml; https://raw.githubusercontent.com/open-telemetry/opentelemetry-rust/main/opentelemetry-otlp/src/lib.rs; https://raw.githubusercontent.com/open-telemetry/opentelemetry-rust/main/opentelemetry-proto/Cargo.toml

### Q4c — opentelemetry-semantic-conventions exposes gen_ai attributes?

- **Verdict:** partially_correct (confidence high) — decision-critical
- **Skeptic re-check:** weakened

Yes, but only behind feature `semconv_experimental` (default = []). The crate tracks core semconv v1.42.0 (0.32.1 changelog: "Update to v1.42.0"). The constants are marked deprecated with "Moved to the OpenTelemetry GenAI semantic conventions repository". It still has the old names GEN_AI_USAGE_CACHE_CREATION_INPUT_TOKENS = "gen_ai.usage.cache_creation.input_tokens" and GEN_AI_SYSTEM (deprecated: "Replaced by gen_ai.provider.name"). It has no GEN_AI_USAGE_CACHE_WRITE_INPUT_TOKENS and no GEN_AI_REQUEST_REASONING_LEVEL.

**Spec impact proposed:** Do not depend on the crate for gen_ai keys. Define your own `const` strings matching semantic-conventions-genai v0.1.0.

**Skeptic correction:** The crate exposes gen_ai constants only behind feature `semconv_experimental` (default = []), all marked #[deprecated] with note "Moved to the OpenTelemetry GenAI semantic conventions repository". The current crate on crates.io is 0.33.1 (published 2026-10-09), not 0.32.1; src/lib.rs on main still has SCHEMA_URL = "https://opentelemetry.io/schemas/1.42.0". It has GEN_AI_PROVIDER_NAME, GEN_AI_SYSTEM, GEN_AI_USAGE_CACHE_CREATION_INPUT_TOKENS, GEN_AI_USAGE_CACHE_READ_INPUT_TOKENS and GEN_AI_USAGE_REASONING_OUTPUT_TOKENS. There is no cache_write constant and no reasoning.level constant (grep count 0 each).

<details><summary>Skeptic evidence</summary>

The core claim is right, but the finding names the 0.32.1 changelog as the version tracked. The Cargo.toml and CHANGELOG on main say 0.33.1 (released 2026-Oct-08), 0.33.0 (2026-Sep-18). The 0.32.1 entry is the one that says "Update to v1.42.0". The deprecation text and GEN_AI_PROVIDER_NAME being deprecated as well was not mentioned in the finding. The recommendation (define your own consts) is sound.

</details>

Sources: https://raw.githubusercontent.com/open-telemetry/opentelemetry-rust/main/opentelemetry-semantic-conventions/src/attribute.rs; https://raw.githubusercontent.com/open-telemetry/opentelemetry-rust/main/opentelemetry-semantic-conventions/Cargo.toml; https://raw.githubusercontent.com/open-telemetry/opentelemetry-rust/main/opentelemetry-semantic-conventions/CHANGELOG.md

### Q4d — Gotchas for batch export shutdown/flush on tokio.

- **Verdict:** new_info (confidence medium)

The SDK changelog shows recent fixes. "Fixed a race in BatchSpanProcessor and BatchLogProcessor where a span/log enqueued just before force_flush() or shutdown() could be missed... and dropped at shutdown (#3453)". "Fixed BatchSpanProcessor and BatchLogProcessor shutdown reporting success when exporting the final queued telemetry failed (#3793)" is in vNext, so it is not yet released after 0.33.1. Global shutdown was removed: "opentelemetry::global::shutdown_tracer_provider() removed... use tracer_provider.shutdown()", so you must keep the provider handle. vNext: processors may shut down if the last provider reference is dropped. The SDK test feature dropped tokio deps, so batch processors are thread-based. Calling a blocking shutdown() from inside a tokio async context with the blocking reqwest client can block a runtime worker. That is my inference, not quoted; use spawn_blocking.

**Spec impact proposed:** Daemon keeps SdkTracerProvider/SdkLoggerProvider/SdkMeterProvider handles and on SIGTERM calls force_flush() then shutdown_with_timeout() inside tokio::task::spawn_blocking. Treat audit events as must-not-lose and write them to the durable store, not only to OTel.

Sources: https://raw.githubusercontent.com/open-telemetry/opentelemetry-rust/main/opentelemetry-sdk/CHANGELOG.md; https://raw.githubusercontent.com/open-telemetry/opentelemetry-rust/main/opentelemetry-otlp/src/lib.rs

### Q5 — Running without Docker on an Intel Mac (x86_64, macOS 26).

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

ClickHouse: the curl installer (`curl https://clickhouse.com/ | sh`) maps Darwin x86_64 to DIR="macos". https://builds.clickhouse.com/master/macos/clickhouse returns 200 (about 188 MB, modified 2026-11-29). Homebrew cask `clickhouse` 26.11.5.8-stable has Intel variants (tahoe, sequoia, ...) using clickhouse-macos.zip (release asset returns 200). Since 26.2 that binary includes the ClickStack UI (open localhost:8123 → ClickStack), so UI plus storage run natively without Docker or MongoDB. Collector: otelcol-contrib_0.166.0_darwin_amd64.tar.gz and 0.165.0 exist on the GitHub releases page (200). The ClickStack-specific collector is only shipped as a Docker image; natively you would use upstream otelcol-contrib with clickhouseexporter, or OCB with HyperDX's builder config. The full HyperDX app (Node, needs MongoDB) has no native distribution. Running it natively would mean building the repo and providing MongoDB or FerretDB, which is not documented.

**Spec impact proposed:** Add an Intel-Mac dev profile without Docker: native clickhouse 26.11 (cask or curl), embedded UI, upstream otelcol-contrib darwin_amd64 → ClickHouse. Docker or Podman is needed only for the full HyperDX app with persistence and alerting.

Sources: https://clickhouse.com/; https://builds.clickhouse.com/master/macos/clickhouse; https://formulae.brew.sh/api/cask/clickhouse.json; https://clickhouse.com/docs/clickstack/deployment/clickhouse-embedded.md; https://github.com/open-telemetry/opentelemetry-collector-releases/releases/tag/v0.166.0

### Q6a — Valkey stable version, license, image tag, Homebrew; Redis license.

- **Verdict:** confirmed (confidence high)

Valkey COPYING: "BSD 3-Clause License, Copyright (c) 2024-present, Valkey contributors". Docker Hub valkey/valkey tags: 9.2.1, 9.2, 9, latest, 9.2.1-alpine, 9.2.1-trixie. Homebrew formula `valkey` stable 9.2.1. Its license field is "BSD-3-Clause AND BSD-2-Clause AND BSL-1.0 AND MIT ...". There BSL-1.0 is the Boost Software License, not the Business Source License. Redis LICENSE.txt: "Starting with Redis 8, Redis Open Source is moving to a tri-licensing model... (a) RSALv2; or (b) SSPLv1; or (c) AGPLv3. Redis Open Source 7.2 and prior releases remain subject to the BSDv3 clause license". Homebrew redis 8.12.0 is listed with "AGPL-3.0-only AND ...".

**Spec impact proposed:** Pin valkey/valkey:9.2.1. README: "Redis 8+ is RSALv2/SSPLv1/AGPLv3 (OSI-approved option: AGPLv3); Valkey is BSD-3-Clause". Add a footnote that the BSL-1.0 in Valkey's Homebrew metadata is the Boost license.

Sources: https://raw.githubusercontent.com/valkey-io/valkey/unstable/COPYING; https://hub.docker.com/v2/repositories/valkey/valkey/tags; https://formulae.brew.sh/api/formula/valkey.json; https://raw.githubusercontent.com/redis/redis/unstable/LICENSE.txt; https://formulae.brew.sh/api/formula/redis.json

### Q6b — PostgreSQL current major (17/18) and image tags.

- **Verdict:** refuted (confidence high)

postgresql.org versioning: 19, current minor 19.0, first release November 19, 2026, EOL November 19, 2031. 18 is at 18.7 and 17 at 17.12 (EOL November 8, 2029). Docker Hub library/postgres tags: 19.0, 19, 19-trixie, 19.0-bookworm, latest, 18.7, 18-trixie, 17.12, 17-trixie, 16.16, 15.20.

**Spec impact proposed:** Say "PostgreSQL 18 (18.7) recommended; 19.0 GA 2026-11-19". Pin postgres:18.7-trixie, or 19.0 after extension compatibility is checked. FerretDB's DocumentDB images only exist for PG 15/16/17.

Sources: https://www.postgresql.org/support/versioning/; https://hub.docker.com/v2/repositories/library/postgres/tags

### Q6c — PostgreSQL LISTEN/NOTIFY caveats for use as a wake-up signal.

- **Verdict:** new_info (confidence high)

PG docs (19): payload "In the default configuration it must be shorter than 8000 bytes". "if a NOTIFY is executed inside a transaction, the notify events are not delivered until and unless the transaction is committed". "notification events are only delivered between transactions". "If the same channel name is signaled multiple times with identical payload strings within the same transaction, only one instance of the notification event is delivered". Queue "8GB in a standard installation": "If this queue becomes full, transactions calling NOTIFY will fail at commit", and a long-running transaction in a listening session blocks cleanup. "A transaction that has executed NOTIFY cannot be prepared for two-phase commit." Not quoted but follows from the protocol: notifications are not persisted, so sessions not LISTENing at commit time miss them.

**Spec impact proposed:** NOTIFY works as a hint-only wake-up: send just a key, keep the authoritative queue in a table, re-poll on reconnect or startup, and use a dedicated non-pooled connection for LISTEN. This lets you drop Valkey pub/sub.

Sources: https://www.postgresql.org/docs/current/sql-notify.html

### Q7 — Lighter permissive OTLP backends with trace UI (comparison only).

- **Verdict:** new_info (confidence medium)

Jaeger v2: latest v2.23.0. License: "Apache License Version 2.0". Docker jaegertracing/jaeger:2.23.0. Built on the OTel Collector, it accepts OTLP 4317/4318. The changelog shows active ClickHouse storage work ("Feat(clickhouse): require an explicit table engine when creating the schema", #9813). Jaeger UI covers traces only; it has no log or metric search. Because Jaeger's ClickHouse schema differs from ClickStack's otel_* tables, you cannot share the same tables without checking.

**Spec impact proposed:** Optional mention only: Jaeger v2 (Apache-2.0) as a fallback trace viewer. Keep ClickStack.

Sources: https://github.com/jaegertracing/jaeger/releases/tag/v2.23.0; https://raw.githubusercontent.com/jaegertracing/jaeger/main/LICENSE; https://raw.githubusercontent.com/jaegertracing/jaeger/main/CHANGELOG.md; https://hub.docker.com/v2/repositories/jaegertracing/jaeger/tags

## Recommendations from this track

- Rewrite the deployment section as three tiers. (1) SSPL-free, officially documented: ClickHouse 26.8 LTS or 26.11 with the embedded ClickStack UI, plus upstream otelcol-contrib or clickhouse/clickstack-otel-collector:2.47.0. (2) Full features with MongoDB (SSPL): clickhouse/clickstack-all-in-one:2.47.0, or compose with clickhouse/clickstack:2.47.0 + mongo. (3) Experimental SSPL-free full features: clickhouse/clickstack:2.47.0 + FerretDB 2.7.0 on postgres-documentdb, gated by an integration test.
- Never use :latest. Pin ClickStack 2.47.0 (image tags 2.47.0, rolling 2), clickhouse-server 26.10.3.7-alpine (what upstream compose pins) or 26.8 LTS, and otelcol 0.165.0 (what ClickStack builds against).
- Let the audit trail's durability come from ClickHouse tables you own, or from Postgres, not from UI state. ClickStack UI metadata (dashboards, saved searches) can be rebuilt; keep dashboards as code via the v2 REST API (/api/v2/dashboards).
- Write materialized views from otel_traces to typed audit tables. Read SpanAttributes['gen_ai.usage.input_tokens'] with toUInt64OrZero, because all Map values are String. Do not double-count cache tokens: input_tokens already includes them.
- Keep the GenAI attribute names in one Rust constants module pinned to semantic-conventions-genai v0.1.0. Don't use opentelemetry-semantic-conventions for gen_ai, because it has the old pre-move names (cache_creation, gen_ai.system).
- Bind collector ports to 127.0.0.1 and always send the authorization header. ClickStack's OpAMP-managed auth is enforced only if the team flag collectorAuthenticationEnforced is true, and it defaults to false in code.

## Open questions left by this track

- Does the HyperDX 2.47 API run fully against FerretDB 2.7 (sessions, alerts, team/API-key collections, indexes)? The only evidence is a FerretDB blog from July 2025 using the HyperDX v2 branch. Needs a hands-on test.
- Is OTLP ingestion actually unauthenticated by default in clickstack-local / all-in-one 2.47.0? The code suggests it is (collectorAuthenticationEnforced defaults to false) and the docs say it isn't. Not verified at runtime.
- With HYPERDX_OTEL_EXPORTER_CREATE_LEGACY_SCHEMA='true' in the reference compose, what DDL is actually created? Verify with SHOW CREATE TABLE on the pinned version.
- There are no official CPU/RAM figures for any ClickStack mode. Only compressed image sizes are known: about 564 MB for local or all-in-one, 141 MB for clickstack, 103 MB for the collector (amd64).
- Can the ClickStack collector distribution run without OPAMP_SERVER_URL (no UI), for example with the embedded UI? The docs say the variable must be provided; I did not test standalone mode.
- I did not verify whether Homebrew still fully supports Intel macOS 26 for the next releases. The clickhouse cask has Intel variants for 26.11.5.8 today.

## Gaps the skeptic found

- Rust crate versions were not covered by any finding apart from semconv. Current crates.io (checked 2026-11-29): opentelemetry 0.33.1, opentelemetry_sdk 0.33.1, opentelemetry-otlp 0.33.1, opentelemetry-http 0.33.1, opentelemetry-semantic-conventions 0.33.1 (all published 2026-10-09), tracing-opentelemetry 0.34.0 (2026-09-23). The grpc-tonic versus http-proto/reqwest feature choice, the protoc question and the batch-exporter shutdown/flush gotchas on tokio (Q4) were not researched, so the spec cannot be corrected on them from this track.
- GenAI v0.1.0 replaced the gen_ai.client.token.usage histogram and gen_ai.token.type with gen_ai.client.inference.operation.input_tokens / output_tokens histograms, and moved operation duration to per-operation metrics (gen_ai.client.inference.duration, gen_ai.execute_tool.duration, gen_ai.client.invoke_agent.duration). Also changed: gen_ai.agent.id removed from internal agent spans, gen_ai.agent.version removed from the invoke_agent internal span, gen_ai.provider.name value mistral_ai renamed to mistral, and the cache token attributes removed from internal invoke_agent spans (read them from inference spans). Any metrics or cost materialized views should target these names.
- Q2 schema detail is mostly uncovered. The DEFAULT_SOURCES in entry.local.base.sh confirm the table and column names: otel_logs (Timestamp, ServiceName, SeverityText, Body, LogAttributes, ResourceAttributes, TraceId, SpanId), otel_traces (Timestamp, ServiceName, SpanName, SpanKind, Duration in ns, StatusCode, StatusMessage, SpanAttributes, ResourceAttributes, Events, Links, ParentSpanId), otel_metrics_gauge/sum/histogram/summary/exponential_histogram, hyperdx_sessions, and kv rollup tables otel_traces_kv_rollup_15m and otel_logs_kv_rollup_15m. Docs say attributes are Map(LowCardinality(String), String) by default, with a beta JSON schema (BETA_CH_OTEL_JSON_SCHEMA_ENABLED). Exact column DDL types for materialized-view design were not fetched.
- The HyperDX source (Dockerfile, release.yml) still ships the all-in-one image under clickhouse/clickstack-all-in-one. C2 (that it bundles MongoDB) is implied by the shared all-in-one-base stage but no finding addressed it directly. The same base also bundles MongoDB 4.0.5 from Alpine v3.9 for both auth and noauth variants.
- Q6 (Valkey, Redis licence, PostgreSQL image tags, LISTEN/NOTIFY caveats) and Q7 (Jaeger v2 etc.) were not covered by any finding in this set.
- The finding set did not note that ClickHouse's own docs call all-in-one and local images 'not recommended for production', or that the docs' overview table describes Local Mode Only as a browser-only mode with no backend, a separate build that the shipped clickstack-local Docker image is not.
