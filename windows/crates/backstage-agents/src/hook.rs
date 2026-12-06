use crate::classifier::{Executable, Shell, classify, classify_argv};
use crate::resolution::Resolver;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::str::FromStr;

const MAX_INPUT: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    Claude,
    Codex,
    Grok,
    GrokApp,
    Antigravity,
    Copilot,
    Kiro,
    Vibe,
    Qwen,
    Kimi,
}

impl FromStr for Host {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "grok" => Ok(Self::Grok),
            "grok-app" => Ok(Self::GrokApp),
            "antigravity" => Ok(Self::Antigravity),
            "copilot" => Ok(Self::Copilot),
            "kiro" => Ok(Self::Kiro),
            "vibe" => Ok(Self::Vibe),
            "qwen" => Ok(Self::Qwen),
            "kimi" => Ok(Self::Kimi),
            _ => Err(
                "expected hook host claude, codex, grok, grok-app, antigravity, copilot, kiro, vibe, qwen, or kimi",
            ),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct HookReply {
    pub status: i32,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
}

pub fn read_hook_input(stdin: impl Read) -> Vec<u8> {
    let mut input = Vec::new();
    if stdin
        .take(MAX_INPUT as u64 + 1)
        .read_to_end(&mut input)
        .is_err()
        || input.len() > MAX_INPUT
    {
        input.clear();
    }
    input
}

pub fn run_hook(input: &[u8], host: Option<Host>) -> HookReply {
    let disabled = std::env::var_os("BACKSTAGE_HOOK").is_some_and(|value| value == "off");
    let desktop_host = std::env::var("CLAUDE_CODE_ENTRYPOINT").is_ok_and(|value| {
        matches!(
            value.as_str(),
            "claude-desktop" | "claude-desktop-3p" | "local-agent" | "local_agent"
        )
    }) || std::env::var_os("CODEX_INTERNAL_ORIGINATOR_OVERRIDE")
        .is_some_and(|value| !value.is_empty());
    evaluate(
        input,
        host,
        disabled,
        desktop_host,
        |program, shell, cwd, resolve| {
            classify_program(program, shell, |word, shell| {
                resolve.resolve(word, shell, cwd)
            })
        },
    )
}

enum Program<'a> {
    Text(&'a str),
    Argv(Vec<&'a str>),
}

fn classify_program(
    program: &Program<'_>,
    shell: Option<Shell>,
    resolve: impl Fn(&str, Shell) -> Option<Executable>,
) -> Option<String> {
    match program {
        Program::Text(text) => classify(text, shell, &resolve),
        Program::Argv(argv) => classify_argv(argv, &resolve),
    }
}

struct Request<'a> {
    program: Program<'a>,
    shell: Option<Shell>,
    cwd: Option<&'a Path>,
}

fn text_field<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| value.get(key)?.as_str())
}

fn shell_hint(value: &Value) -> Option<Shell> {
    let program = value
        .get("shell")?
        .as_str()?
        .rsplit(['/', '\\'])
        .next()?
        .to_ascii_lowercase();
    match program.strip_suffix(".exe").unwrap_or(&program) {
        "cmd" => Some(Shell::Cmd),
        "powershell" | "pwsh" => Some(Shell::PowerShell),
        "posix" | "sh" | "bash" | "zsh" => Some(Shell::Posix),
        _ => None,
    }
}

fn parse_request(payload: &Value, host: Option<Host>) -> Option<Request<'_>> {
    const EVENT_FIELDS: &[&str] = &["hook_event_name", "hookEventName"];
    const TOOL_FIELDS: &[&str] = &["tool_name", "toolName"];
    let event = text_field(payload, EVENT_FIELDS);
    if event.is_none() && EVENT_FIELDS.iter().any(|key| payload.get(key).is_some()) {
        return None;
    }
    let payload_cwd = || text_field(payload, &["cwd", "working_directory"]).map(Path::new);
    if event == Some("beforeShellExecution")
        || (host == Some(Host::GrokApp)
            && event.is_none()
            && TOOL_FIELDS.iter().all(|key| payload.get(key).is_none())
            && payload.get("toolCall").is_none())
    {
        return Some(Request {
            program: Program::Text(payload.get("command")?.as_str()?),
            shell: shell_hint(payload),
            cwd: payload_cwd(),
        });
    }
    // Mistral Vibe calls its event `pre_tool`.
    if event.is_some_and(|value| !value.eq_ignore_ascii_case("PreToolUse") && value != "pre_tool") {
        return None;
    }

    // Antigravity: `{"toolCall": {"name": "run_command", "args": {"CommandLine": …}}}`.
    // Copilot: `{"toolName": "powershell", "toolArgs": {"command": …}}`.
    let (tool, input) = match payload.get("toolCall") {
        Some(call) => (call.get("name")?.as_str()?, call.get("args")?),
        None => (
            text_field(payload, TOOL_FIELDS)?,
            ["tool_input", "toolInput", "toolArgs"]
                .iter()
                .find_map(|key| payload.get(key))?,
        ),
    };
    let shell = shell_tool(tool)?;
    let program = ["command", "cmd", "CommandLine"].iter().find_map(|field| {
        let value = input.get(field)?;
        if let Some(command) = value.as_str() {
            return Some(Program::Text(command));
        }
        let words = value
            .as_array()?
            .iter()
            .map(Value::as_str)
            .collect::<Option<Vec<_>>>()?;
        (!words.is_empty()).then_some(Program::Argv(words))
    })?;
    Some(Request {
        program,
        shell: shell
            .or_else(|| shell_hint(input))
            .or_else(|| shell_hint(payload)),
        cwd: text_field(input, &["workdir", "working_directory", "cwd", "Cwd"])
            .map(Path::new)
            .or_else(payload_cwd),
    })
}

/// For a tool that runs shell commands, the shell it's known to use, if any. The names are
/// the Mac's (`shellToolNames`) plus the Windows tools: Claude Code's `PowerShell`, Copilot's
/// `powershell` and Kiro's `execute_pwsh`.
fn shell_tool(name: &str) -> Option<Option<Shell>> {
    // Vibe qualifies its tool names (`file_system.bash`); its background tool is `process.start`.
    let name = match name {
        "process.start" => "process_start",
        name => name.rsplit('.').next().unwrap_or(name),
    };
    match name {
        "PowerShell" | "powershell" | "execute_pwsh" => Some(Some(Shell::PowerShell)),
        "Bash"
        | "exec_command"
        | "shell"
        | "local_shell"
        | "run_terminal_command"
        | "run_terminal_cmd"
        | "Shell"
        | "run_command"
        | "bash"
        | "execute_bash"
        | "process_start"
        | "run_shell_command" => Some(None),
        _ => None,
    }
}

/// Copilot may send its tool's arguments as a JSON string.
fn normalize(mut payload: Value) -> Value {
    for key in ["tool_input", "toolInput", "toolArgs"] {
        if let Some(input) = payload.get_mut(key)
            && let Some(text) = input.as_str()
            && let Ok(parsed) = serde_json::from_str::<Value>(text)
        {
            *input = parsed;
        }
    }
    payload
}

fn parse_input(input: &[u8]) -> Option<Value> {
    if input.len() > MAX_INPUT {
        return None;
    }
    let input = input.strip_prefix(b"\xef\xbb\xbf").unwrap_or(input);
    serde_json::from_slice(input).ok().map(normalize)
}

fn evaluate(
    input: &[u8],
    host: Option<Host>,
    disabled: bool,
    desktop_host: bool,
    check: impl FnOnce(&Program<'_>, Option<Shell>, Option<&Path>, &Resolver) -> Option<String>,
) -> HookReply {
    let payload = parse_input(input);
    let host = host.or_else(|| {
        (text_field(payload.as_ref()?, &["hook_event_name", "hookEventName"])?
            == "beforeShellExecution")
            .then_some(Host::GrokApp)
    });
    let reason = if disabled {
        None
    } else {
        payload.as_ref().and_then(|payload| {
            let Request {
                program,
                shell,
                cwd,
            } = parse_request(payload, host)?;
            check(&program, shell, cwd, &Resolver::new())
        })
    };
    reply(host, reason.as_deref(), desktop_host)
}

fn deny_message(reason: &str, desktop_host: bool) -> String {
    let hidden = "Checking your own work? Use `backstage launch <app.exe>` to keep it hidden, then use backstage screenshot, tree, click, or key.";
    let user = "If the user asked to see it, use `backstage show <app|file|url>` or `backstage show --pid P` to hand over a running app.";
    let computer = "To drive the app with computer-use tools that work on the user's screen, use `backstage show` or open the isolated desktop in the Backstage viewer.";
    let advice = if desktop_host {
        [computer, hidden, user]
    } else {
        [hidden, user, computer]
    };
    format!(
        "backstage: blocked, because {reason}\n{}",
        advice.join("\n")
    )
}

fn reply(host: Option<Host>, reason: Option<&str>, desktop_host: bool) -> HookReply {
    let message = reason.map(|reason| deny_message(reason, desktop_host));
    let Some(host) = host else {
        return HookReply {
            status: if message.is_some() { 2 } else { 0 },
            stdout: None,
            stderr: message.map(|message| format!("{message}\n")),
        };
    };
    let response = match (reason, message) {
        (Some(reason), Some(message)) => match host {
            Host::Claude | Host::Codex | Host::Kiro | Host::Qwen | Host::Kimi => json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": message,
                }
            }),
            Host::Grok | Host::Antigravity | Host::Vibe => {
                json!({"decision": "deny", "reason": message})
            }
            Host::Copilot => {
                json!({"permissionDecision": "deny", "permissionDecisionReason": message})
            }
            Host::GrokApp => json!({
                "permission": "deny",
                "user_message": format!("Backstage blocked this because {reason}"),
                "agent_message": message,
            }),
        },
        _ => match host {
            Host::GrokApp => json!({"permission": "allow"}),
            // Antigravity requires a decision. "allow" hands the call on to its own
            // permission rules; it doesn't approve it.
            Host::Antigravity => json!({"decision": "allow"}),
            Host::Claude
            | Host::Codex
            | Host::Grok
            | Host::Copilot
            | Host::Kiro
            | Host::Vibe
            | Host::Qwen
            | Host::Kimi => json!({}),
        },
    };
    HookReply {
        status: 0,
        stdout: Some(format!("{response}\n")),
        stderr: None,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum FixtureExecutable {
    Console,
    Gui,
    InstalledBackstage,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum FixtureShell {
    Cmd,
    PowerShell,
    Posix,
}

#[derive(Deserialize)]
struct Fixture {
    command: String,
    shell: Option<FixtureShell>,
    #[serde(default)]
    executables: HashMap<String, FixtureExecutable>,
}

pub fn read_classifier_fixture(input: &[u8]) -> Result<Value, serde_json::Error> {
    let fixture: Fixture = serde_json::from_slice(input)?;
    let shell = fixture.shell.map(|shell| match shell {
        FixtureShell::Cmd => Shell::Cmd,
        FixtureShell::PowerShell => Shell::PowerShell,
        FixtureShell::Posix => Shell::Posix,
    });
    let executables: HashMap<_, _> = fixture
        .executables
        .into_iter()
        .map(|(path, exe)| {
            let exe = match exe {
                FixtureExecutable::Console => Executable::Console,
                FixtureExecutable::Gui => Executable::Gui,
                FixtureExecutable::InstalledBackstage => Executable::InstalledBackstage,
            };
            (path.to_ascii_lowercase().replace('/', "\\"), exe)
        })
        .collect();
    let reason = classify(&fixture.command, shell, &|word, _| {
        let word = word.to_ascii_lowercase().replace('/', "\\");
        if let Some(executable) = executables.get(&word) {
            return Some(*executable);
        }
        if word.rsplit('\\').next()?.contains('.') {
            return None;
        }
        executables.get(&format!("{word}.exe")).copied()
    });
    Ok(json!({"decision": if reason.is_some() { "deny" } else { "allow" }}))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CASES: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../spec/hook/cases.jsonl"
    ));
    const JSON_HOSTS: &[Host] = &[
        Host::Claude,
        Host::Codex,
        Host::Grok,
        Host::GrokApp,
        Host::Antigravity,
        Host::Copilot,
        Host::Kiro,
        Host::Vibe,
        Host::Qwen,
        Host::Kimi,
    ];

    fn windows_cases() -> impl Iterator<Item = Value> {
        CASES
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|case| {
                case["platforms"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|platform| platform == "windows")
            })
    }

    #[test]
    fn shared_classifier_fixtures() {
        let mut failures = Vec::new();
        let mut tested = 0;
        for case in windows_cases() {
            if case.get("command").is_none() || case.get("env").is_some() {
                continue;
            }
            let actual = read_classifier_fixture(case.to_string().as_bytes()).unwrap();
            if actual["decision"] != case["decision"] {
                failures.push(format!(
                    "{}: expected {}, found {}",
                    case["id"], case["decision"], actual["decision"]
                ));
            }
            tested += 1;
        }
        assert!(tested > 150);
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    fn test_evaluate(input: &[u8], host: Option<Host>, disabled: bool) -> HookReply {
        evaluate(input, host, disabled, false, |program, shell, _, _| {
            classify_program(program, shell, |_, _| None)
        })
    }

    fn check_reply(reply: HookReply, host: Option<Host>, deny: bool) -> Result<(), String> {
        if let Some(host) = host {
            if reply.status != 0 || reply.stderr.is_some() {
                return Err(format!("expected JSON-only output, received {reply:?}"));
            }
            let document: Value = serde_json::from_str(reply.stdout.as_deref().unwrap_or_default())
                .map_err(|error| error.to_string())?;
            let reason = match (host, deny) {
                (Host::Claude | Host::Codex | Host::Kiro | Host::Qwen | Host::Kimi, true)
                    if document["hookSpecificOutput"]["hookEventName"] == "PreToolUse"
                        && document["hookSpecificOutput"]["permissionDecision"] == "deny" =>
                {
                    document["hookSpecificOutput"]["permissionDecisionReason"].as_str()
                }
                (Host::Grok | Host::Antigravity | Host::Vibe, true)
                    if document["decision"] == "deny" =>
                {
                    document["reason"].as_str()
                }
                (Host::Copilot, true) if document["permissionDecision"] == "deny" => {
                    document["permissionDecisionReason"].as_str()
                }
                (Host::Antigravity, false) if document == json!({"decision":"allow"}) => {
                    return Ok(());
                }
                (Host::Antigravity, false) => None,
                (Host::GrokApp, true)
                    if document["permission"] == "deny"
                        && document["user_message"]
                            .as_str()
                            .is_some_and(|message| !message.is_empty()) =>
                {
                    document["agent_message"].as_str()
                }
                (Host::GrokApp, false) if document == json!({"permission":"allow"}) => {
                    return Ok(());
                }
                (_, false) if document == json!({}) => return Ok(()),
                _ => None,
            };
            if reason.is_some_and(|reason| reason.contains("backstage launch")) {
                return Ok(());
            }
            return Err(format!("unexpected JSON reply {document}"));
        }
        let direct_matches = if deny {
            reply.status == 2
                && reply
                    .stderr
                    .as_deref()
                    .is_some_and(|reason| reason.contains("backstage launch"))
        } else {
            reply.status == 0 && reply.stderr.is_none()
        };
        if direct_matches && reply.stdout.is_none() {
            Ok(())
        } else {
            Err(format!("unexpected direct reply {reply:?}"))
        }
    }

    #[test]
    fn shared_hook_payloads_and_replies() {
        let mut failures = Vec::new();
        let mut tested = 0;
        for case in windows_cases() {
            if case.get("shell").is_some() || case.get("executables").is_some() {
                continue;
            }
            let deny = case["decision"] == "deny";
            let powershell_deny = case["powershellDecision"]
                .as_str()
                .map_or(deny, |value| value == "deny");
            let disabled = case["env"]["BACKSTAGE_HOOK"] == "off";
            let mut check = |payload: &str, host: Option<Host>, shape: &str, expected: bool| {
                let reply = test_evaluate(payload.as_bytes(), host, disabled);
                if let Err(error) = check_reply(reply, host, expected) {
                    failures.push(format!("{} {shape}: {error}", case["id"]));
                }
                tested += 1;
            };
            if let Some(command) = case["command"].as_str() {
                for (host, shape, payload) in [
                    (
                        Some(Host::Claude),
                        "Claude Bash",
                        json!({"tool_name":"Bash", "tool_input":{"command":command}}),
                    ),
                    (
                        Some(Host::Codex),
                        "Codex string",
                        json!({"tool_name":"exec_command", "tool_input":{"cmd":command}}),
                    ),
                    (
                        Some(Host::Grok),
                        "Grok terminal",
                        json!({"toolName":"run_terminal_command", "toolInput":{"command":command}}),
                    ),
                    (
                        Some(Host::Grok),
                        "Grok desktop tool",
                        json!({"hook_event_name":"preToolUse", "tool_name":"Shell", "tool_input":{"command":command}}),
                    ),
                    (
                        Some(Host::GrokApp),
                        "Grok desktop shell",
                        json!({"hook_event_name":"beforeShellExecution", "command":command}),
                    ),
                    (
                        None,
                        "OpenCode",
                        json!({"tool_name":"Bash", "tool_input":{"command":command}}),
                    ),
                    (
                        Some(Host::Antigravity),
                        "Antigravity",
                        json!({"hookEventName":"PreToolUse", "stepIdx":3, "toolCall":{"id":"toolu_01", "name":"run_command", "args":{"CommandLine":command, "WaitMsBeforeAsync":5000}}}),
                    ),
                    (
                        Some(Host::Copilot),
                        "Copilot",
                        json!({"timestamp":1704614400000_u64, "toolName":"bash", "toolArgs":{"command":command}}),
                    ),
                    (
                        Some(Host::Copilot),
                        "Copilot string arguments",
                        json!({"timestamp":1704614400000_u64, "toolName":"bash", "toolArgs":json!({"command":command}).to_string()}),
                    ),
                    (
                        Some(Host::Kiro),
                        "Kiro",
                        json!({"hook_event_name":"PreToolUse", "session_id":"s", "tool_name":"execute_bash", "tool_input":{"command":command}}),
                    ),
                    (
                        None,
                        "Kiro direct",
                        json!({"hook_event_name":"PreToolUse", "session_id":"s", "tool_name":"execute_bash", "tool_input":{"command":command}}),
                    ),
                    (
                        Some(Host::Vibe),
                        "Vibe",
                        json!({"hook_event_name":"pre_tool", "tool_name":"file_system.bash", "tool_call_id":"call_42", "tool_input":{"command":command}}),
                    ),
                    (
                        Some(Host::Vibe),
                        "Vibe background",
                        json!({"hook_event_name":"pre_tool", "tool_name":"process.start", "tool_call_id":"call_43", "tool_input":{"command":command}}),
                    ),
                    (
                        Some(Host::Qwen),
                        "Qwen Code",
                        json!({"hook_event_name":"PreToolUse", "tool_name":"run_shell_command", "tool_input":{"command":command, "is_background":false}}),
                    ),
                    (
                        None,
                        "Qwen Code direct",
                        json!({"hook_event_name":"PreToolUse", "tool_name":"run_shell_command", "tool_input":{"command":command, "is_background":false}}),
                    ),
                    (
                        Some(Host::Kimi),
                        "Kimi Code",
                        json!({"hook_event_name":"PreToolUse", "session_id":"s", "client_type":"kimi_code_cli", "tool_name":"Bash", "tool_input":{"command":command}, "tool_call_id":"c1"}),
                    ),
                ] {
                    check(&payload.to_string(), host, shape, deny);
                }
                for (host, shape, payload) in [
                    (
                        Some(Host::Copilot),
                        "Copilot PowerShell",
                        json!({"toolName":"powershell", "toolArgs":{"command":command}}),
                    ),
                    (
                        Some(Host::Kiro),
                        "Kiro PowerShell",
                        json!({"hook_event_name":"PreToolUse", "tool_name":"execute_pwsh", "tool_input":{"command":command}}),
                    ),
                ] {
                    check(&payload.to_string(), host, shape, powershell_deny);
                }
                check(
                    &json!({"tool_name":"PowerShell", "tool_input":{"command":command}})
                        .to_string(),
                    Some(Host::Claude),
                    "Claude PowerShell",
                    powershell_deny,
                );
                check(&json!({"tool_name":"shell", "tool_input":{"command":["pwsh.exe", "-Command", command]}}).to_string(), Some(Host::Codex), "Codex argv", powershell_deny);
            } else {
                let literal = case["stdin"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| case["payload"].to_string());
                for &host in JSON_HOSTS {
                    check(&literal, Some(host), "literal", deny);
                }
                if case["payload"]["hook_event_name"] != "beforeShellExecution" {
                    check(&literal, None, "literal direct", deny);
                }
            }
        }
        assert!(tested > 700);
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn each_newer_agent_reads_its_own_reply_form() {
        let deny = |payload: Value, host: Option<Host>| {
            test_evaluate(payload.to_string().as_bytes(), host, false)
        };
        let json_reply = |reply: HookReply| -> Value {
            assert_eq!((reply.status, reply.stderr.as_deref()), (0, None));
            serde_json::from_str(reply.stdout.as_deref().unwrap()).unwrap()
        };
        let bash =
            json!({"tool_name":"run_shell_command", "tool_input":{"command":"explorer fixture"}});
        for host in [Host::Kiro, Host::Qwen, Host::Kimi] {
            let reply = json_reply(deny(bash.clone(), Some(host)));
            let output = &reply["hookSpecificOutput"];
            assert_eq!(output["hookEventName"], "PreToolUse");
            assert_eq!(output["permissionDecision"], "deny");
            assert!(output["permissionDecisionReason"].is_string());
        }
        // Without --json the same payload is denied with exit 2 and the reason on stderr.
        let direct = deny(bash, None);
        assert_eq!((direct.status, direct.stdout.as_deref()), (2, None));
        assert!(direct.stderr.unwrap().contains("backstage launch"));

        let antigravity = json!({"hookEventName":"PreToolUse", "toolCall":{"name":"run_command", "args":{"CommandLine":"explorer fixture", "Cwd":"C:\\Fixture"}}});
        let reply = json_reply(deny(antigravity, Some(Host::Antigravity)));
        assert_eq!(reply["decision"], "deny");
        assert!(
            reply["reason"]
                .as_str()
                .unwrap()
                .contains("backstage launch")
        );
        let vibe = json!({"hook_event_name":"pre_tool", "tool_name":"process.start", "tool_input":{"command":"explorer fixture"}});
        let reply = json_reply(deny(vibe, Some(Host::Vibe)));
        assert_eq!(reply["decision"], "deny");
        let copilot =
            json!({"toolName":"powershell", "toolArgs":"{\"command\":\"Start-Process notepad\"}"});
        let reply = json_reply(deny(copilot, Some(Host::Copilot)));
        assert_eq!(reply["permissionDecision"], "deny");
        assert!(reply["permissionDecisionReason"].is_string());

        // Antigravity needs a decision on every allow, including unreadable input and
        // BACKSTAGE_HOOK=off. Copilot and Vibe read an empty object as no objection.
        let allowed =
            json!({"toolCall":{"name":"run_command", "args":{"CommandLine":"git status"}}});
        for (input, disabled) in [
            (allowed.to_string(), false),
            ("not JSON".to_owned(), false),
            (
                json!({"toolCall":{"name":"run_command", "args":{"CommandLine":"explorer fixture"}}})
                    .to_string(),
                true,
            ),
        ] {
            let reply = test_evaluate(input.as_bytes(), Some(Host::Antigravity), disabled);
            assert_eq!(json_reply(reply), json!({"decision":"allow"}));
        }
        for host in [
            Host::Copilot,
            Host::Vibe,
            Host::Kiro,
            Host::Qwen,
            Host::Kimi,
        ] {
            let reply = test_evaluate(allowed.to_string().as_bytes(), Some(host), false);
            assert_eq!(json_reply(reply), json!({}));
        }
        // Unrelated tools and Vibe's other events pass.
        for payload in [
            json!({"toolCall":{"name":"view_file", "args":{"CommandLine":"explorer fixture"}}}),
            json!({"hook_event_name":"post_tool", "tool_name":"bash", "tool_input":{"command":"explorer fixture"}}),
            json!({"toolName":"edit", "toolArgs":{"command":"explorer fixture"}}),
        ] {
            let reply = test_evaluate(payload.to_string().as_bytes(), None, false);
            assert_eq!((reply.status, reply.stderr), (0, None), "{payload}");
        }
    }

    #[test]
    fn caps_stdin_and_accepts_utf8_bom() {
        let over_limit = vec![b' '; MAX_INPUT + 1];
        assert!(read_hook_input(&over_limit[..]).is_empty());
        let with_bom = b"\xef\xbb\xbf{\"command\":\"explorer fixture\",\"cwd\":\"C:\\\\Fixture\"}";
        let reply = test_evaluate(with_bom, Some(Host::GrokApp), false);
        assert!(check_reply(reply, Some(Host::GrokApp), true).is_ok());
    }

    #[test]
    fn respects_events_and_uses_tool_workdir() {
        let post = b"{\"hook_event_name\":\"PostToolUse\",\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"explorer fixture\"}}";
        assert!(
            check_reply(
                test_evaluate(post, Some(Host::Claude), false),
                Some(Host::Claude),
                false
            )
            .is_ok()
        );
        let malformed = b"{\"hook_event_name\":123,\"command\":\"explorer fixture\"}";
        assert!(
            check_reply(
                test_evaluate(malformed, Some(Host::GrokApp), false),
                Some(Host::GrokApp),
                false
            )
            .is_ok()
        );
        let payload = json!({"tool_name":"exec_command", "cwd": "C:\\Parent", "tool_input":{"cmd":"app.exe", "workdir":"C:\\App"}});
        let reply = evaluate(
            payload.to_string().as_bytes(),
            Some(Host::Codex),
            false,
            false,
            |program, shell, cwd, _| {
                assert_eq!(cwd, Some(Path::new("C:\\App")));
                classify_program(program, shell, |word, _| {
                    (word == "app.exe").then_some(Executable::Gui)
                })
            },
        );
        assert!(check_reply(reply, Some(Host::Codex), true).is_ok());
    }

    #[test]
    fn uses_an_explicit_shell_without_treating_text_as_a_launch() {
        let payload = json!({"tool_name":"exec_command", "tool_input":{"cmd":"report.pdf", "shell":"C:\\Git\\bin\\bash.exe"}});
        let reply = test_evaluate(payload.to_string().as_bytes(), Some(Host::Codex), false);
        assert!(check_reply(reply, Some(Host::Codex), false).is_ok());

        for (command, deny) in [
            (r#""C:\Windows\explorer.exe""#, false),
            (r#"& "C:\Windows\explorer.exe""#, true),
        ] {
            let payload = json!({"tool_name":"PowerShell", "tool_input":{"command":command}});
            let reply = test_evaluate(payload.to_string().as_bytes(), Some(Host::Claude), false);
            assert!(check_reply(reply, Some(Host::Claude), deny).is_ok());
        }
    }
}
