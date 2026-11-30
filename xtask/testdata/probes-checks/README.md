# Synthetic artifacts for the probe evaluators

Everything in this directory is **synthetic**: written by hand for the unit tests of
`xtask/src/probes/checks*` (spec 11 §3.2, step P). None of it was captured from a vendor CLI, and
none of it is a statement about how `claude` 2.1.332 behaves. Message shapes follow only the field
lists of spec 05 §5.4–§5.6 and the probe server log schema (`xtask/src/probes/server/log.rs`,
spec 16 §13); field names that the probes are meant to discover (rate-limit window names, the
structured-output field, `_meta` keys) are invented placeholders, marked `synthetic` where possible.

- `*.stdout.jsonl`: Claude `--output-format stream-json` lines (one capture's `stdout.jsonl`).
- `*.server.jsonl`: probe server request-log slices (`server.jsonl`).
- `records-*.stdout.jsonl`: the record lines of the turn-less methods (shapes from `run::capture`, read by `checks::records`); `records-self-test.server.jsonl` is the server log slice of the self-test.
- `claude-auth-status.stdout.txt`: a pretty-printed `auth status --json` stand-in.

Ids are fixture placeholders (`00000000-0000-7000-8000-<n>`), paths start with `/DATA`, the only
e-mail address is `user@example.invalid`, and bearer values are already `REDACTED`.
