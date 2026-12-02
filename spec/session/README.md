# Session conformance

`cases.jsonl` contains separate JSON objects with an `id`, a `snapshot`, and exactly one
of `result` or `errorContains`. `platforms` defaults to `["macos","windows"]`.

Send `snapshot` on stdin to `backstage __session`. The probe uses the same
session resolver as the live CLI and substitutes already verified process identities
for the OS lookups. `env` holds the caller's environment variables. `ancestors` is
ordered nearest first. Each entry has `pid`, `birth` and `name`, and may have
`argv` for an interpreter or `env` for inherited variables. An optional
`console` has `pid` and `birth` for the Windows console owner or macOS terminal
leader. Success prints `{"id":"…","from":"…"}` and exits 0. A refusal uses the
normal JSON error and exit 1.

The platform integration tests exercise the process lookup, parent lifetime checks and
session ownership with live processes. The probe exercises the derivation policy
without needing to control process IDs or their start times.
