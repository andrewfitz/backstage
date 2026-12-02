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
    for surface in SURFACES {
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

    let snapshot: Vec<_> = SURFACES
        .iter()
        .map(|surface| fs::read(f.path(surface.hook())).unwrap())
        .collect();
    let before = fs::read(f.state.join("installed.json")).unwrap();
    f.install(&[], true, false).unwrap();
    for (surface, bytes) in SURFACES.iter().zip(snapshot) {
        assert_eq!(fs::read(f.path(surface.hook())).unwrap(), bytes);
    }
    assert_eq!(fs::read(f.state.join("installed.json")).unwrap(), before);

    f.uninstall(&[]).unwrap();
    for (file, config) in preserved {
        assert_eq!(f.config(file), config);
    }
    for surface in SURFACES {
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
                .add(surface.hook(), hook_config::configuration(surface, binary))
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
