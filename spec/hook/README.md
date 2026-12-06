# Hook conformance fixtures

Each line of `cases.jsonl` is a standalone JSON object. The commands are inputs to the
classifier. A test runner passes them over stdin as data and must never execute them.

| Field | Meaning |
|---|---|
| `id` | Stable, unique test identifier |
| `platforms` | Platforms where the expected decision applies, `macos` or `windows` |
| `decision` | `allow` or `deny` |
| `powershellDecision` | Optional Windows override for a PowerShell tool call or Codex PowerShell argv |
| `command` | Shell command text to interpolate into each applicable payload shape |
| `payload` | Literal JSON input, including null or a non-object value |
| `stdin` | Literal text to encode as UTF-8 and send on stdin |
| `env` | Optional environment overrides for the hook process |
| `shell` | Optional known shell for the Windows classifier, `cmd`, `powershell` or `posix`. Omit to exercise unknown-shell classification |
| `executables` | Optional case-insensitive Windows resolution map, from an executable name or path to `console`, `gui` or `installed-backstage`. Match extensionless names to their .exe and preserve relative paths |
| `fixture` | `mac-app-bundle` creates a throwaway bundle and substitutes its absolute path for `{fixture}` |

Exactly one of `command`, `payload` and `stdin` is present. Cases with `shell` or
`executables` can run directly against the Windows classifier with an injected resolver
and explicit shell selection. For a CLI test of executable subsystem, supply equivalent
throwaway PE fixtures and set the working directory and PATH to find them. For the
installed Backstage exemption, use an injected resolver to mark the program as installed.
For `mac-app-bundle`, create `Contents/MacOS/` with an `Info.plist` under `Contents/`
whose `CFBundleExecutable` is `Fake`. An actual executable file is unnecessary.

## Payloads and replies

C below denotes the exact fixture command string. Send a JSON object on stdin for these
shapes. Preserve command text, including within a shell argv array.

| Shape | Request | Windows host |
|---|---|---|
| Claude Code | `{"tool_name":"Bash","tool_input":{"command":C}}` | `claude` |
| Claude Code PowerShell | `{"tool_name":"PowerShell","tool_input":{"command":C}}` | `claude` |
| Codex string | `{"tool_name":"exec_command","tool_input":{"cmd":C}}` | `codex` |
| Codex argv | `{"tool_name":"shell","tool_input":{"command":["bash","-lc",C]}}` on macOS and a matching shell wrapper on Windows | `codex` |
| Grok terminal | `{"toolName":"run_terminal_command","toolInput":{"command":C}}` | `grok` |
| Grok desktop tool | `{"hook_event_name":"preToolUse","tool_name":"Shell","tool_input":{"command":C}}` | `grok` |
| Grok desktop shell | `{"hook_event_name":"beforeShellExecution","command":C}` | `grok-app` |
| OpenCode plugin | `{"tool_name":"Bash","tool_input":{"command":C}}` | Direct process exit |
| Antigravity | `{"hookEventName":"PreToolUse","toolCall":{"name":"run_command","args":{"CommandLine":C}}}` | `antigravity` |
| Copilot CLI | `{"toolName":"bash","toolArgs":{"command":C}}`, with `toolArgs` also sent as a JSON string | `copilot` |
| Copilot CLI PowerShell (Windows) | `{"toolName":"powershell","toolArgs":{"command":C}}` | `copilot` |
| Kiro CLI | `{"hook_event_name":"PreToolUse","tool_name":"execute_bash","tool_input":{"command":C}}` | `kiro` |
| Kiro CLI PowerShell (Windows) | `{"hook_event_name":"PreToolUse","tool_name":"execute_pwsh","tool_input":{"command":C}}` | `kiro` |
| Mistral Vibe | `{"hook_event_name":"pre_tool","tool_name":"file_system.bash","tool_input":{"command":C}}`, and `process.start` for a background command | `vibe` |
| Qwen Code | `{"hook_event_name":"PreToolUse","tool_name":"run_shell_command","tool_input":{"command":C}}` | `qwen` |
| Kimi Code | `{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":C}}` | `kimi` |

DeepSeek Harness takes the skill only and has no hook. Gemini CLI is not a hook host.

Mac Swift accepts these shapes except the PowerShell ones. It uses exit 0 on allow or
exit 2 with guidance on stderr on deny, except Grok desktop shell, which exits 0 with the
JSON reply described below, and the agents that read a JSON decision. Their installed
command names the agent as a second argument, `backstage hook pre-tool-use AGENT`, and
the hook then exits 0 with the JSON reply: `antigravity` and `vibe` deny with
`decision: "deny"` and `reason`, `copilot` with `permissionDecision: "deny"` and
`permissionDecisionReason`. Antigravity always gets a decision (`decision: "allow"` on
allow); Copilot and Vibe get no output on allow. Kiro CLI, Qwen Code and Kimi Code use exit
2 with stderr. The OpenCode plugin uses the direct executable form.

Windows uses `backstage hook pre-tool-use --json --host HOST` for the JSON host forms,
including Kiro CLI, Qwen Code and Kimi Code: a PowerShell wrapper reports a native exit 2 as 1,
so on Windows every agent but OpenCode reads a JSON reply with exit 0. The direct form
(exit 2 and stderr) accepts all the shapes above too. The OpenCode plugin uses
`backstage hook pre-tool-use`, checks exit 2 and reads stderr on deny. The Windows hook
implementation infers PowerShell from a PowerShell tool call (`PowerShell`, `powershell`,
`execute_pwsh`) or a PowerShell argv wrapper. Use `powershellDecision` when this context
changes what the command string does.

| JSON host | Reply |
|---|---|
| `claude`, `codex`, `kiro`, `qwen` and `kimi` | Exit 0. Deny contains `hookSpecificOutput` with `hookEventName: "PreToolUse"`, `permissionDecision: "deny"` and nonempty `permissionDecisionReason` |
| `grok` and `vibe` | Exit 0. Deny contains `decision: "deny"` and nonempty `reason` |
| `antigravity` | Exit 0. JSON contains `decision: "allow"` or `decision: "deny"`. Deny also has nonempty `reason` |
| `copilot` | Exit 0. Deny contains `permissionDecision: "deny"` and nonempty `permissionDecisionReason` |
| `grok-app` | Exit 0. JSON contains `permission: "allow"` or `permission: "deny"`. Deny also has nonempty `user_message` and `agent_message` |

Other JSON hosts allow with `{}`. For malformed or unrelated input, the expected decision
remains allow.
