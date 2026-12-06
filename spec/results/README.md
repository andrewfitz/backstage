# CLI result schemas

Select the definition in `results.schema.json` that matches the canonical
command. Prefer its `-macos` or `-windows` variant when present. For Windows
input actions without a command-specific variant, use `input-windows`.
Use `audio-record` and `wait-sound` for those specific invocations. On
macOS, `wait-element` handles both a matching element and `wait --gone`.

For command refusals use `error`. Some commands return a successful
diagnostic or partial report with `ok: false` and no command error.
Validate those reports against the command definition. In particular,
`status`, `doctor`, and `recover` have an independent diagnostic result.

Help, version, skill, logs, and a tree requested without `--json` return
text. The macOS shell hook uses its exit code and stderr for CLI agent hosts,
except Antigravity, Copilot CLI and Mistral Vibe, which read JSON (an empty reply
from Copilot or Vibe is an allow). For JSON hooks select the `hook-<host>`
definition. OpenCode's plugin uses an exit code and stderr.

Schema objects allow new fields so clients can continue reading the
established result fields. Include the root schema with the selected
`$ref` so its local references can resolve.
