# Published tool schemas for PR-16-08

`spec-16-tool-schemas.json` holds the input schema of every tool in spec 16 §5.4 (§5.4.1 to §5.4.31), in spec
order, with the macros of §5.4 (`HANDLE`, `REF`, `WPATH`, `INCLUDE_SNAPSHOT`, `ELEMENT`) expanded. One line per tool:
`{"name": "<tool>", "inputSchema": {…}}`.

The probe server offers these schemas only in PR-16-08's variant, as tools named `probe_schema_<tool>` that do
nothing but return a fixed text (`xtask/src/probes/server/schemas.rs`, spec 11 §3.2 and decision 59). A fast test
reads spec 16 §5.4 and fails when this file no longer equals what the spec publishes, so a schema change in the
spec is a change of this file too.
