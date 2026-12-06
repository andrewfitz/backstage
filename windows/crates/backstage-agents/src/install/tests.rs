use super::*;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) struct Fixture {
    pub(super) root: PathBuf,
    profile: PathBuf,
    state: PathBuf,
    binary: PathBuf,
}

impl Fixture {
    pub(super) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "backstage-agent-{}-{seed}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let profile = root.join("profile");
        fs::create_dir_all(&profile).unwrap();
        Self {
            profile,
            state: root.join("state"),
            binary: root.join("Andy's test install").join("backstage.exe"),
            root,
        }
    }

    fn path(&self, file: FileId) -> PathBuf {
        self.profile.join(file.relative())
    }

    fn put(&self, file: FileId, content: impl AsRef<[u8]>) {
        let path = self.path(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn config(&self, file: FileId) -> Value {
        serde_json::from_slice(&fs::read(self.path(file)).unwrap()).unwrap()
    }

    fn install(&self, agents: &[Agent], hooks: bool, host_rule: bool) -> Result<Value> {
        install(
            &self.profile,
            &self.state,
            &self.binary,
            agents,
            hooks,
            host_rule,
        )
    }

    fn uninstall(&self, agents: &[Agent]) -> Result<Value> {
        uninstall(&self.profile, &self.state, agents)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The agents covered before the Mac's 1.5.2.
const FIRST_FIVE: [Surface; 5] = [
    Surface::Claude,
    Surface::Codex,
    Surface::GrokTerminal,
    Surface::GrokDesktop,
    Surface::OpenCode,
];

/// The seven added with the Mac's 1.5.2.
const NEWER: [Agent; 7] = [
    Agent::Antigravity,
    Agent::Copilot,
    Agent::Kiro,
    Agent::Vibe,
    Agent::Qwen,
    Agent::Kimi,
    Agent::DeepSeek,
];

#[test]
fn installs_both_grok_surfaces_and_all_host_contracts() {
    let f = Fixture::new();
    let claude = json!({"model":"fixture", "hooks":{"Stop":[{"hooks":[{"type":"command", "command":"echo done"}]}]}});
    let codex = json!({"hooks":{"PostToolUse":[{"matcher":"Bash", "hooks":[{"type":"command", "command":"echo done"}]}]}});
    let desktop = json!({"version":1, "hooks":{"afterFileEdit":[{"command":"echo done"}]}});
    let preserved = [
        (FileId::ClaudeHooks, claude),
        (FileId::CodexHooks, codex),
        (FileId::GrokAppHooks, desktop),
    ];
    for (file, config) in &preserved {
        f.put(*file, serde_json::to_vec(config).unwrap());
    }
    let agents = [Agent::Claude, Agent::Codex, Agent::Grok, Agent::OpenCode];
    assert_eq!(
        f.install(&agents, false, false).unwrap()["installed"]
            .as_object()
            .unwrap()
            .len(),
        5
    );
    for surface in FIRST_FIVE {
        assert_eq!(
            fs::read_to_string(f.path(surface.skill())).unwrap(),
            crate::SKILL
        );
    }
    for (file, config) in &preserved {
        assert_eq!(f.config(*file), *config);
    }
    assert!(!f.path(FileId::GrokHooks).exists());
    assert!(!f.path(FileId::OpenCodePlugin).exists());

    f.install(&[], true, false).unwrap();
    let binary = f.binary.to_str().unwrap();
    let claude = f.config(FileId::ClaudeHooks);
    let entry = &claude["hooks"]["PreToolUse"][0];
    assert_eq!(entry["matcher"], "Bash|PowerShell");
    assert_eq!(
        entry["hooks"][0],
        json!({"type":"command", "command":binary, "args":["hook","pre-tool-use","--json","--host","claude"], "timeout":5})
    );
    let codex = f.config(FileId::CodexHooks);
    assert_eq!(codex["hooks"]["PreToolUse"][0]["matcher"], "Bash");
    assert!(
        codex["hooks"]["PreToolUse"][0]["hooks"][0]["commandWindows"]
            .as_str()
            .unwrap()
            .ends_with(" hook pre-tool-use --json --host codex")
    );
    let grok = f.config(FileId::GrokHooks);
    assert_eq!(
        grok["hooks"]["PreToolUse"][0]["hooks"][0]["args"][4],
        "grok"
    );
    assert_eq!(
        grok["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        binary
    );
    let desktop = f.config(FileId::GrokAppHooks);
    let command = desktop["hooks"]["beforeShellExecution"][0]["command"]
        .as_str()
        .unwrap();
    assert!(command.starts_with("& '"));
    assert!(command.contains("Andy''s test install"));
    assert!(command.contains(" --host grok-app"));
    let plugin = fs::read_to_string(f.path(FileId::OpenCodePlugin)).unwrap();
    assert!(plugin.contains("windowsHide: true"));
    assert!(plugin.contains(&serde_json::to_string(binary).unwrap()));
    assert!(!f.path(FileId::CodexRule).exists());

    let snapshot: Vec<_> = FIRST_FIVE
        .iter()
        .map(|surface| fs::read(f.path(surface.hook().unwrap())).unwrap())
        .collect();
    let before = fs::read(f.state.join("installed.json")).unwrap();
    f.install(&[], true, false).unwrap();
    for (surface, bytes) in FIRST_FIVE.iter().zip(snapshot) {
        assert_eq!(fs::read(f.path(surface.hook().unwrap())).unwrap(), bytes);
    }
    assert_eq!(fs::read(f.state.join("installed.json")).unwrap(), before);

    f.uninstall(&[]).unwrap();
    for (file, config) in preserved {
        assert_eq!(f.config(file), config);
    }
    for surface in FIRST_FIVE {
        assert!(!f.path(surface.skill()).exists());
    }
    assert!(!f.path(FileId::GrokHooks).exists());
    assert!(!f.path(FileId::OpenCodePlugin).exists());
    assert!(!f.state.join("installed.json").exists());
    assert_eq!(f.uninstall(&[]).unwrap()["uninstalled"], json!({}));
}

#[test]
fn codex_rule_requires_explicit_opt_in_and_matches_absolute_path() {
    let f = Fixture::new();
    assert!(f.install(&[Agent::Claude], false, true).is_err());
    assert!(!f.path(FileId::CodexRule).exists());
    f.install(&[Agent::Codex], false, true).unwrap();
    let path_literal = serde_json::to_string(f.binary.to_str().unwrap()).unwrap();
    assert_eq!(
        fs::read_to_string(f.path(FileId::CodexRule)).unwrap(),
        format!("prefix_rule(pattern = [{path_literal}], decision = \"allow\")\n")
    );
    assert!(!f.path(FileId::CodexHooks).exists());
    f.uninstall(&[Agent::Claude]).unwrap();
    assert!(f.path(FileId::CodexRule).exists());
    f.uninstall(&[Agent::Codex]).unwrap();
    assert!(!f.path(FileId::CodexRule).exists());
}

#[test]
fn no_ownership_uninstall_creates_no_lock_files() {
    let f = Fixture::new();
    fs::create_dir(&f.state).unwrap();
    assert_eq!(f.uninstall(&[]).unwrap()["uninstalled"], json!({}));
    assert_eq!(fs::read_dir(&f.state).unwrap().count(), 0);
    assert_eq!(fs::read_dir(&f.profile).unwrap().count(), 0);
}

#[test]
fn uninstall_preserves_custom_files_and_sibling_entries() {
    let f = Fixture::new();
    f.install(&[Agent::Claude, Agent::OpenCode], true, false)
        .unwrap();
    let mut config = f.config(FileId::ClaudeHooks);
    let group = &mut config["hooks"]["PreToolUse"][0];
    group["custom"] = json!(true);
    group["hooks"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"command", "command":"user hook"}));
    f.put(FileId::ClaudeHooks, serde_json::to_vec(&config).unwrap());
    f.put(FileId::OpenCodePlugin, "// user modified plugin");
    f.put(
        FileId::ClaudeSkill,
        "---\nname: backstage\n---\nUser changes",
    );
    f.uninstall(&[]).unwrap();
    assert_eq!(
        f.config(FileId::ClaudeHooks)["hooks"]["PreToolUse"][0],
        json!({"matcher":"Bash|PowerShell", "custom":true, "hooks":[{"type":"command", "command":"user hook"}]})
    );
    assert_eq!(
        fs::read_to_string(f.path(FileId::OpenCodePlugin)).unwrap(),
        "// user modified plugin"
    );
    assert!(
        fs::read_to_string(f.path(FileId::ClaudeSkill))
            .unwrap()
            .contains("User changes")
    );
    assert!(!f.path(FileId::OpenCodeSkill).exists());
}

#[test]
fn malformed_or_conflicting_inputs_change_no_agent_configs() {
    let f = Fixture::new();
    let invalid = br#"{"model":"first","model":"second"}"#;
    f.put(FileId::ClaudeHooks, invalid);
    assert!(
        f.install(&[Agent::Claude, Agent::Codex], true, false)
            .unwrap_err()
            .to_string()
            .contains("duplicate")
    );
    assert_eq!(fs::read(f.path(FileId::ClaudeHooks)).unwrap(), invalid);
    assert!(!f.path(FileId::ClaudeSkill).exists());
    assert!(!f.path(FileId::CodexSkill).exists());
    assert!(!f.state.join("installed.json").exists());

    f.put(FileId::OpenCodePlugin, "// someone else's plugin");
    assert!(
        f.install(&[Agent::Codex, Agent::OpenCode], true, false)
            .is_err()
    );
    assert!(!f.path(FileId::CodexHooks).exists());
    assert!(!f.path(FileId::CodexSkill).exists());
    assert!(!f.path(FileId::OpenCodeSkill).exists());
    assert_eq!(
        fs::read_to_string(f.path(FileId::OpenCodePlugin)).unwrap(),
        "// someone else's plugin"
    );
}

#[test]
fn startup_recovers_an_interrupted_transaction_before_new_edits() {
    let f = Fixture::new();
    let before = b"{\"model\":\"before\"}";
    let after = b"{\"model\":\"interrupted\"}";
    let concurrent_edit = br#"{"description":"external change"}"#;
    f.put(FileId::ClaudeHooks, after);
    f.put(FileId::CodexHooks, concurrent_edit);
    fs::create_dir(&f.state).unwrap();
    let pending = f.state.join("agent-install.pending.json");
    let profile = fs::canonicalize(&f.profile).unwrap();
    let claude = fs::canonicalize(f.path(FileId::ClaudeHooks)).unwrap();
    let codex = fs::canonicalize(f.path(FileId::CodexHooks)).unwrap();
    let journal = json!({
        "version": 1, "profile": profile, "created": [], "attempted": 1,
        "changes": [
            {"file": "claude-hooks", "target": claude, "before": before, "after": after},
            {"file": "codex-hooks", "target": codex, "before": before, "after": after},
        ],
    });
    fs::write(&pending, serde_json::to_vec(&journal).unwrap()).unwrap();
    f.uninstall(&[]).unwrap();
    assert_eq!(fs::read(f.path(FileId::ClaudeHooks)).unwrap(), before);
    assert_eq!(
        fs::read(f.path(FileId::CodexHooks)).unwrap(),
        concurrent_edit
    );
    assert!(!pending.exists());
    f.install(&[Agent::Codex], true, false).unwrap();
    f.uninstall(&[Agent::Codex]).unwrap();
    assert_eq!(
        f.config(FileId::CodexHooks),
        json!({"description":"external change"})
    );
}

#[test]
fn failed_commit_only_rolls_back_files_it_attempted() {
    let f = Fixture::new();
    let before = br#"{"description":"before"}"#;
    let concurrent_edit = br#"{"description":"external change"}"#;
    f.put(FileId::ClaudeHooks, before);
    f.put(FileId::CodexHooks, before);
    {
        let (paths, _locks) = Paths::open(&f.profile, &f.state, true).unwrap().unwrap();
        let (mut edits, manifest_bytes) = paths.read_manifest().unwrap();
        let binary = f.binary.to_str().unwrap();
        for surface in [Surface::Claude, Surface::Codex] {
            edits
                .add(
                    surface.hook().unwrap(),
                    hook_config::configuration(surface, binary),
                )
                .unwrap();
        }
        f.put(FileId::CodexHooks, concurrent_edit);
        let error = paths.commit(edits, manifest_bytes).unwrap_err().to_string();
        assert!(error.contains("configuration changed"), "{error}");
        assert!(!error.contains("recovery is pending"), "{error}");
    }
    assert_eq!(fs::read(f.path(FileId::ClaudeHooks)).unwrap(), before);
    assert_eq!(
        fs::read(f.path(FileId::CodexHooks)).unwrap(),
        concurrent_edit
    );
    assert!(!f.state.join("agent-install.pending.json").exists());
    f.install(&[Agent::Claude, Agent::Codex], true, false)
        .unwrap();
    f.uninstall(&[]).unwrap();
    assert_eq!(
        f.config(FileId::CodexHooks),
        json!({"description":"external change"})
    );
}

#[cfg(unix)]
#[test]
fn linked_settings_are_merged_and_standalone_links_preserved() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new();
    let actual = f.root.join("user-settings.json");
    fs::write(&actual, br#"{"model":"fixture"}"#).unwrap();
    let link = f.path(FileId::ClaudeHooks);
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(&actual, &link).unwrap();
    f.install(&[Agent::Claude], true, false).unwrap();
    assert!(link.is_symlink());
    assert_eq!(f.config(FileId::ClaudeHooks)["model"], "fixture");
    f.uninstall(&[Agent::Claude]).unwrap();
    assert!(link.is_symlink());
    assert_eq!(f.config(FileId::ClaudeHooks), json!({"model":"fixture"}));

    let standalone_link = f.path(FileId::OpenCodePlugin);
    fs::create_dir_all(standalone_link.parent().unwrap()).unwrap();
    symlink(&actual, &standalone_link).unwrap();
    assert!(f.install(&[Agent::OpenCode], true, false).is_err());
    f.uninstall(&[Agent::OpenCode]).unwrap();
    assert!(standalone_link.is_symlink());
    assert_eq!(f.config(FileId::ClaudeHooks), json!({"model":"fixture"}));
}

#[cfg(unix)]
#[test]
fn opencode_plugin_passes_argv_and_fails_open_when_missing() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let f = Fixture::new();
    fs::create_dir_all(f.binary.parent().unwrap()).unwrap();
    fs::write(&f.binary, "#!/bin/sh\n[ \"$#:$1:$2\" = '2:hook:pre-tool-use' ] || exit 7\nread -r payload\ncase \"$payload\" in\n  *blocked*) printf '%s' 'backstage launch instead' >&2; exit 2;;\nesac\n").unwrap();
    fs::set_permissions(&f.binary, fs::Permissions::from_mode(0o700)).unwrap();
    f.install(&[Agent::OpenCode], true, false).unwrap();
    let plugin = f.root.join("plugin.mjs");
    fs::copy(f.path(FileId::OpenCodePlugin), &plugin).unwrap();
    let check = r#"
        import assert from 'node:assert/strict'
        import { unlinkSync } from 'node:fs'
        import { pathToFileURL } from 'node:url'
        const plugin = (await import(pathToFileURL(process.argv[1]))).default
        let evaluate
        await plugin.setup({permission:{hook:async (name, callback) => {
          assert.equal(name, 'evaluate')
          evaluate = callback
        }}})
        const decide = (action, resources) => {
          const event = {action, resources, effect:'allow'}
          evaluate(event)
          return event
        }
        assert.equal(decide('shell', ['allowed']).effect, 'allow')
        const denial = decide('shell', ['allowed', 'blocked'])
        assert.equal(denial.effect, 'deny')
        assert.equal(denial.message, 'backstage launch instead')
        assert.equal(decide('read', ['blocked']).effect, 'allow')
        unlinkSync(process.argv[2])
        assert.equal(decide('shell', ['blocked']).effect, 'allow')
    "#;
    let result = Command::new("node")
        .args(["--input-type=module", "-e", check])
        .arg(plugin)
        .arg(&f.binary)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn read_text(f: &Fixture, file: FileId) -> String {
    fs::read_to_string(f.path(file)).unwrap()
}

#[test]
fn installs_the_seven_newer_agents_and_uninstall_restores_their_configs() {
    let f = Fixture::new();
    let antigravity =
        json!({"lint":{"PostToolUse":[{"matcher":"", "hooks":[{"command":"lint"}]}]}});
    let qwen = json!({"model":"qwen3", "hooks":{"Stop":[{"hooks":[{"type":"command", "command":"echo done"}]}]}});
    let vibe = "model = \"x\"\n\n[[hooks]]\nname = \"mine\"\ntype = \"post_tool\"\ncommand = \"echo hi\"\n\n[ui]\ntheme = \"dark\"";
    let kimi = "default_model = \"kimi-k3\"\r\n\r\n[ui]\r\ntheme = \"dark\"\r\n";
    f.put(
        FileId::AntigravityHooks,
        serde_json::to_vec(&antigravity).unwrap(),
    );
    f.put(FileId::QwenHooks, serde_json::to_vec(&qwen).unwrap());
    f.put(FileId::VibeHooks, vibe);
    f.put(FileId::KimiConfig, kimi);

    let skills_only = f.install(&NEWER, false, false).unwrap();
    assert_eq!(skills_only["installed"].as_object().unwrap().len(), 7);
    for agent in NEWER {
        let surface = SURFACES.iter().find(|s| s.agent() == agent).unwrap();
        assert_eq!(read_text(&f, surface.skill()), crate::SKILL);
    }
    assert_eq!(f.config(FileId::AntigravityHooks), antigravity);
    assert_eq!(f.config(FileId::QwenHooks), qwen);
    assert_eq!(read_text(&f, FileId::VibeHooks), vibe);
    assert_eq!(read_text(&f, FileId::KimiConfig), kimi);
    assert!(!f.path(FileId::CopilotHooks).exists());
    assert!(!f.path(FileId::KiroHooks).exists());

    // With no agent named, install finds each one's folder, DeepSeek Harness's `.dsh` included.
    let report = f.install(&[], true, false).unwrap();
    let binary = f.binary.to_str().unwrap();
    let installed = &report["installed"];
    assert_eq!(installed.as_object().unwrap().len(), 7);
    assert_eq!(
        installed["deepseek"],
        json!({"skill": f.profile.join(FileId::DeepSeekSkill.relative()), "hook": "skill only: DeepSeek Harness has no hook of its own"})
    );
    for name in ["antigravity", "copilot", "kiro", "vibe", "qwen", "kimi"] {
        assert_eq!(installed[name]["hook"], "added", "{name}");
    }

    let doc = f.config(FileId::AntigravityHooks);
    assert_eq!(doc["lint"], antigravity["lint"]);
    let group = &doc["backstage"]["PreToolUse"][0];
    assert_eq!(group["matcher"], "^run_command$");
    assert_eq!(group["hooks"][0]["type"], "command");
    assert_eq!(group["hooks"][0]["timeout"], 5);
    let command = group["hooks"][0]["command"].as_str().unwrap();
    assert!(command.starts_with("& '") && command.contains("Andy''s test install"));
    assert!(command.ends_with(" hook pre-tool-use --json --host antigravity"));

    let copilot = f.config(FileId::CopilotHooks);
    assert_eq!(copilot["version"], 1);
    let entry = &copilot["hooks"]["preToolUse"][0];
    assert_eq!(entry["type"], "command");
    assert_eq!(entry["matcher"], "powershell");
    assert_eq!(entry["timeoutSec"], 5);
    let guard = entry["powershell"].as_str().unwrap();
    assert!(
        guard.starts_with("if (-not (Test-Path -LiteralPath '"),
        "{guard}"
    );
    assert!(
        guard.contains("-PathType Leaf)) { exit 0 }; & '"),
        "{guard}"
    );
    assert!(guard.ends_with(" hook pre-tool-use --json --host copilot"));

    let kiro = f.config(FileId::KiroHooks);
    assert_eq!(kiro["version"], "v1");
    let hook = &kiro["hooks"][0];
    assert_eq!(hook["name"], "backstage");
    assert_eq!(hook["trigger"], "PreToolUse");
    assert_eq!(hook["matcher"], "^execute_pwsh$");
    assert_eq!(hook["timeout"], 5);
    assert_eq!(hook["action"]["type"], "command");
    assert!(
        hook["action"]["command"]
            .as_str()
            .unwrap()
            .ends_with(" hook pre-tool-use --json --host kiro")
    );

    let qwen_doc = f.config(FileId::QwenHooks);
    assert_eq!(qwen_doc["model"], "qwen3");
    assert_eq!(qwen_doc["hooks"]["Stop"], qwen["hooks"]["Stop"]);
    let group = &qwen_doc["hooks"]["PreToolUse"][0];
    assert_eq!(group["matcher"], "^run_shell_command$");
    assert_eq!(group["hooks"][0]["timeout"], 5);
    assert!(
        group["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with(" hook pre-tool-use --json --host qwen")
    );

    let toml_command = |host: &str| {
        let command = format!("\"{binary}\" hook pre-tool-use --json --host {host}");
        format!("command = {}", serde_json::to_string(&command).unwrap())
    };
    assert_eq!(
        read_text(&f, FileId::VibeHooks),
        format!(
            "{vibe}\n\n# >>> backstage hook (managed by `backstage install`) >>>\n[[hooks]]\nname = \"backstage\"\ntype = \"pre_tool\"\nmatch = \"re:bash|process_start\"\n{}\ntimeout = 5\n# <<< backstage hook <<<\n",
            toml_command("vibe")
        )
    );
    assert_eq!(
        read_text(&f, FileId::KimiConfig),
        format!(
            "{kimi}\r\n# >>> backstage hook (managed by `backstage install`) >>>\r\n[[hooks]]\r\nevent = \"PreToolUse\"\r\nmatcher = \"^Bash$\"\r\n{}\r\ntimeout = 5\r\n# <<< backstage hook <<<\r\n",
            toml_command("kimi")
        )
    );
    assert!(!f.profile.join(".dsh/hooks").exists());

    let hook_files = [
        FileId::AntigravityHooks,
        FileId::CopilotHooks,
        FileId::KiroHooks,
        FileId::VibeHooks,
        FileId::QwenHooks,
        FileId::KimiConfig,
    ];
    let snapshot: Vec<_> = hook_files
        .iter()
        .map(|file| fs::read(f.path(*file)).unwrap())
        .collect();
    let manifest = fs::read(f.state.join("installed.json")).unwrap();
    let again = f.install(&NEWER, true, false).unwrap();
    assert_eq!(again["installed"]["vibe"]["hook"], "already installed");
    for (file, bytes) in hook_files.iter().zip(snapshot) {
        assert_eq!(fs::read(f.path(*file)).unwrap(), bytes, "{file:?}");
    }
    assert_eq!(fs::read(f.state.join("installed.json")).unwrap(), manifest);

    let removed = f.uninstall(&[]).unwrap();
    assert_eq!(
        removed["uninstalled"]["deepseek"],
        json!({"skill":"removed"})
    );
    assert_eq!(removed["uninstalled"]["kimi"]["hook"], "removed");
    assert_eq!(f.config(FileId::AntigravityHooks), antigravity);
    assert_eq!(f.config(FileId::QwenHooks), qwen);
    assert_eq!(read_text(&f, FileId::VibeHooks), vibe);
    assert_eq!(read_text(&f, FileId::KimiConfig), kimi);
    assert!(!f.path(FileId::CopilotHooks).exists());
    assert!(!f.path(FileId::KiroHooks).exists());
    for root in [".copilot", ".kiro", ".dsh"] {
        assert!(!f.profile.join(root).exists(), "{root}");
    }
    for agent in NEWER {
        let surface = SURFACES.iter().find(|s| s.agent() == agent).unwrap();
        assert!(!f.path(surface.skill()).exists());
    }
    assert!(!f.state.join("installed.json").exists());
}

#[test]
fn newer_agents_created_files_are_removed_with_their_folders() {
    let f = Fixture::new();
    f.install(&NEWER, true, false).unwrap();
    for file in [
        FileId::AntigravityHooks,
        FileId::VibeHooks,
        FileId::QwenHooks,
        FileId::KimiConfig,
    ] {
        assert!(f.path(file).is_file(), "{file:?}");
    }
    assert!(read_text(&f, FileId::VibeHooks).starts_with("# >>> backstage hook"));
    f.uninstall(&NEWER).unwrap();
    for root in [
        ".gemini",
        ".copilot",
        ".kiro",
        ".vibe",
        ".qwen",
        ".kimi-code",
        ".dsh",
    ] {
        assert!(!f.profile.join(root).exists(), "{root}");
    }
    // Only the portable build's profile lock remains.
    let left: Vec<_> = fs::read_dir(&f.profile)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name != ".backstage-agent-install.lock")
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn deepseek_harness_gets_the_skill_only() {
    let f = Fixture::new();
    let report = f.install(&[Agent::DeepSeek], true, false).unwrap();
    assert_eq!(report["installed"].as_object().unwrap().len(), 1);
    assert!(report["installed"]["deepseek"].get("hookFile").is_none());
    assert_eq!(read_text(&f, FileId::DeepSeekSkill), crate::SKILL);
    assert_eq!(fs::read_dir(f.profile.join(".dsh")).unwrap().count(), 1);
    assert_eq!(
        f.uninstall(&[Agent::DeepSeek]).unwrap()["uninstalled"],
        json!({"deepseek": {"skill": "removed"}})
    );
    assert!(!f.profile.join(".dsh").exists());
}

#[test]
fn newer_agents_never_take_over_the_users_entries() {
    let f = Fixture::new();
    let theirs = r#"{"version": 1, "hooks": {}}"#;
    for (agent, file) in [
        (Agent::Copilot, FileId::CopilotHooks),
        (Agent::Kiro, FileId::KiroHooks),
    ] {
        f.put(file, theirs);
        assert!(f.install(&[agent], true, false).is_err(), "{agent:?}");
        f.uninstall(&[agent]).unwrap();
        assert_eq!(read_text(&f, file), theirs);
    }
    let backstage = r#"{"backstage":{"Stop":[]}}"#;
    f.put(FileId::AntigravityHooks, backstage);
    let error = f
        .install(&[Agent::Antigravity], true, false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("\"backstage\" entry"), "{error}");
    assert_eq!(read_text(&f, FileId::AntigravityHooks), backstage);
    for (agent, file, text) in [
        (Agent::Vibe, FileId::VibeHooks, "hooks = []\n"),
        (Agent::Kimi, FileId::KimiConfig, "[hooks]\nenabled = true\n"),
    ] {
        f.put(file, text);
        assert!(f.install(&[agent], true, false).is_err(), "{agent:?}");
        assert_eq!(read_text(&f, file), text);
    }
    // The failed installs' skills were rolled back with them.
    for file in [
        FileId::CopilotSkill,
        FileId::KiroSkill,
        FileId::AntigravitySkill,
        FileId::VibeSkill,
        FileId::KimiSkill,
    ] {
        assert!(!f.path(file).exists(), "{file:?}");
    }
}

#[test]
fn toml_tables_are_found_by_their_command_after_the_owner_rewrites_the_file() {
    let f = Fixture::new();
    let original = "model = \"x\"\n";
    f.put(FileId::VibeHooks, original);
    f.install(&[Agent::Vibe], true, false).unwrap();
    let later = "\n[[hooks]]\nname = \"later\"\ntype = \"post_tool\"\ncommand = \"echo later\"\n";
    f.put(FileId::VibeHooks, read_text(&f, FileId::VibeHooks) + later);
    f.uninstall(&[Agent::Vibe]).unwrap();
    assert_eq!(
        read_text(&f, FileId::VibeHooks),
        format!("{original}{later}")
    );

    // A tool that rewrites its own config drops the marker comments and may change the
    // line endings or the table's other keys (as on the Mac, the command identifies it).
    for (agent, file, name) in [
        (Agent::Vibe, FileId::VibeHooks, "vibe"),
        (Agent::Kimi, FileId::KimiConfig, "kimi"),
    ] {
        f.put(file, original);
        f.install(&[agent], true, false).unwrap();
        let rewritten: String = read_text(&f, file)
            .lines()
            .filter(|line| !line.starts_with("# "))
            .map(|line| line.replace("timeout = 5", "timeout = 9") + "\r\n")
            .collect();
        f.put(file, format!("{rewritten}\r\n[ui]\r\ntheme = \"dark\"\r\n"));
        let again = f.install(&[agent], true, false).unwrap();
        assert_eq!(again["installed"][name]["hook"], "already installed");
        let report = f.uninstall(&[agent]).unwrap();
        assert_eq!(report["uninstalled"][name]["hook"], "removed");
        assert_eq!(
            read_text(&f, file),
            "model = \"x\"\r\n\r\n[ui]\r\ntheme = \"dark\"\r\n"
        );
    }

    // The same command added by hand is the user's: install doesn't add a second one.
    let binary = f.binary.to_str().unwrap();
    let command = format!("\"{binary}\" hook pre-tool-use --json --host vibe");
    let by_hand = format!(
        "[[hooks]]\nname = \"mine\"\ntype = \"pre_tool\"\ncommand = {}\n",
        serde_json::to_string(&command).unwrap()
    );
    f.put(FileId::VibeHooks, &by_hand);
    let error = f
        .install(&[Agent::Vibe], true, false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("equivalent hook"), "{error}");
    assert_eq!(read_text(&f, FileId::VibeHooks), by_hand);
}

#[test]
fn a_new_backstage_path_replaces_the_recorded_entries() {
    let mut f = Fixture::new();
    f.put(FileId::KimiConfig, "default_model = \"kimi-k3\"\n");
    f.install(&[Agent::Kimi, Agent::Antigravity], true, false)
        .unwrap();
    f.binary = f.root.join("moved").join("backstage.exe");
    let report = f
        .install(&[Agent::Kimi, Agent::Antigravity], true, false)
        .unwrap();
    assert_eq!(report["installed"]["kimi"]["hook"], "updated");
    assert_eq!(report["installed"]["antigravity"]["hook"], "updated");
    let kimi = read_text(&f, FileId::KimiConfig);
    assert_eq!(kimi.matches("[[hooks]]").count(), 1);
    assert!(kimi.contains("moved"));
    f.uninstall(&[]).unwrap();
    assert_eq!(
        read_text(&f, FileId::KimiConfig),
        "default_model = \"kimi-k3\"\n"
    );
    assert!(!f.path(FileId::AntigravityHooks).exists());
}
