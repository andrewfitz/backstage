#!/bin/bash
set -eu
python3 - "${1:-.build/release/backstage}" <<'PY'
import json, os, shlex, subprocess, sys, tempfile
from pathlib import Path

with tempfile.TemporaryDirectory(prefix="backstage agent's home ") as temp:
    home = Path(temp)
    cli = home / "backstage\twith\nspaces"
    cli.symlink_to(Path(sys.argv[1]).resolve())
    state = home / "state"
    state.mkdir()
    env = dict(os.environ, HOME=temp, BACKSTAGE_HOME=str(state), BACKSTAGE_HOOK="on")

    def run(*args, success=True):
        p = subprocess.run([cli, *args], env=env, capture_output=True)
        assert p.returncode == (0 if success else 1), (args, p)

    for agent, filename in [("claude", "settings.json"), ("codex", "hooks.json"), ("qwen", "settings.json")]:
        root = home / ("." + agent)
        root.mkdir()
        config = root / filename
        config.write_text('{"hooks":false}')
        run("install", "--" + agent, "--hooks", success=False)
        assert config.read_text() == '{"hooks":false}'
        unrelated = {"type": "command", "command": "echo backstage hook pre-tool-use"}
        original = {"other": 1, "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [unrelated]}]}}
        config.write_text(json.dumps(original))
        run("install", "--" + agent, "--hooks")
        skill = root / "skills/backstage/SKILL.md"
        os.utime(skill, (1000000000, 1000000000))
        os.utime(config, (1000000000, 1000000000))
        run("install", "--" + agent, "--hooks")
        assert skill.stat().st_mtime == 1000000000
        assert config.stat().st_mtime == 1000000000
        doc = json.loads(config.read_text())
        groups = doc["hooks"]["PreToolUse"]
        assert len(groups) == 2
        command = groups.pop()["hooks"][0]
        assert shlex.split(command["command"], comments=True) == [str(cli), "hook", "pre-tool-use"]
        groups[0]["hooks"].append(command)
        config.write_text(json.dumps(doc))
        extra = skill.with_name("user.txt")
        extra.write_text("user file")
        run("uninstall", "--" + agent)
        assert not skill.exists() and extra.exists()
        assert json.loads(config.read_text()) == original
        skill.write_text("custom skill")
        run("install", "--" + agent, "--hooks", success=False)
        run("uninstall", "--" + agent)
        assert skill.read_text() == "custom skill"
        old_skill = b"---\r\nname: backstage\r\n---\r\nOld skill\r\n"
        skill.write_bytes(old_skill)
        run("install", "--" + agent)
        backup = skill.with_suffix(".md.backstage-bak")
        assert backup.read_bytes() == old_skill
        newer_skill = old_skill.replace(b"Old skill", b"Edited skill")
        skill.write_bytes(newer_skill)
        run("install", "--" + agent)
        assert backup.read_bytes() == old_skill
        assert [p.read_bytes() for p in backup.parent.glob(backup.name + ".*")] == [newer_skill]

        target = config.with_suffix(".shared.json")
        config.rename(target)
        config.symlink_to(target)
        workers = [subprocess.Popen([cli, "install", "--" + agent, "--hooks"],
                                    env=env, stdout=subprocess.DEVNULL) for _ in range(4)]
        assert [p.wait() for p in workers] == [0] * len(workers)
        assert config.is_symlink()
        assert len(json.loads(target.read_text())["hooks"]["PreToolUse"]) == 2
        run("uninstall", "--" + agent)
        assert config.is_symlink() and json.loads(target.read_text()) == original
        target.unlink()
        run("install", "--" + agent, "--hooks", success=False)
        assert config.is_symlink() and not target.exists()

    # Grok Build's terminal agent: the hook is a file of our own in ~/.grok/hooks.
    hook_file = home / ".grok/hooks/backstage.json"
    run("install", "--grok", "--hooks")
    installed = hook_file.read_bytes()
    run("install", "--grok", "--hooks")
    assert hook_file.read_bytes() == installed
    pre = json.loads(installed)["hooks"]["PreToolUse"]
    assert len(pre) == 1 and pre[0]["matcher"] == "Bash|run_terminal_command|run_terminal_cmd"
    assert shlex.split(pre[0]["hooks"][0]["command"], comments=True) == [str(cli), "hook", "pre-tool-use"]
    assert not (home / ".grok/config.toml").exists()
    # A hook of the user's own added to that file survives uninstall; ours goes.
    data = json.loads(hook_file.read_text())
    data["hooks"]["PreToolUse"].append({"matcher": "Bash", "hooks": [{"type": "command", "command": "mine"}]})
    hook_file.write_text(json.dumps(data))
    run("uninstall", "--grok")
    assert [h["command"] for g in json.loads(hook_file.read_text())["hooks"]["PreToolUse"] for h in g["hooks"]] == ["mine"]
    hook_file.unlink()
    run("install", "--grok", "--hooks")
    run("uninstall", "--grok")
    assert not hook_file.exists()

    def words(command):
        return shlex.split(command, comments=True)

    # Antigravity: our own "backstage" entry in ~/.gemini/config/hooks.json; the reply is JSON.
    hooks = home / ".gemini/config/hooks.json"
    hooks.parent.mkdir(parents=True)
    theirs = {"lint": {"PostToolUse": [{"matcher": "", "hooks": [{"command": "lint"}]}]}}
    hooks.write_text(json.dumps(theirs))
    run("install", "--antigravity", "--hooks")
    installed = hooks.read_bytes()
    run("install", "--antigravity", "--hooks")
    assert hooks.read_bytes() == installed
    doc = json.loads(installed)
    assert doc["lint"] == theirs["lint"]
    pre = doc["backstage"]["PreToolUse"]
    assert pre[0]["matcher"] == "^run_command$" and pre[0]["hooks"][0]["timeout"] == 5
    assert words(pre[0]["hooks"][0]["command"]) == [str(cli), "hook", "pre-tool-use", "antigravity"]
    assert (home / ".gemini/config/skills/backstage/SKILL.md").exists()
    run("uninstall", "--antigravity")
    assert json.loads(hooks.read_text()) == theirs
    hooks.write_text(json.dumps({"backstage": {"Stop": []}}))
    run("install", "--antigravity", "--hooks", success=False)
    run("uninstall", "--antigravity")
    assert json.loads(hooks.read_text()) == {"backstage": {"Stop": []}}

    # Copilot and Kiro: a hooks file of our own.
    for agent, check in [
        ("copilot", lambda d: (d["version"] == 1 and d["hooks"]["preToolUse"][0]["matcher"] == "bash"
                               and d["hooks"]["preToolUse"][0]["timeoutSec"] == 5
                               and d["hooks"]["preToolUse"][0]["bash"].startswith("[ -x ")
                               and words(d["hooks"]["preToolUse"][0]["bash"])[-4:] == [str(cli), "hook", "pre-tool-use", "copilot"])),
        ("kiro", lambda d: (d["version"] == "v1" and d["hooks"][0]["trigger"] == "PreToolUse"
                            and d["hooks"][0]["matcher"] == "^execute_bash$" and d["hooks"][0]["timeout"] == 5
                            and words(d["hooks"][0]["action"]["command"]) == [str(cli), "hook", "pre-tool-use"])),
    ]:
        own = home / ("." + agent) / "hooks/backstage.json"
        run("install", "--" + agent, "--hooks")
        installed = own.read_bytes()
        assert check(json.loads(installed)), installed
        run("install", "--" + agent, "--hooks")
        assert own.read_bytes() == installed
        assert (home / ("." + agent) / "skills/backstage/SKILL.md").exists()
        if agent == "copilot":
            # Copilot denies the call when a hook fails: with backstage gone, the hook steps aside.
            command = json.loads(installed)["hooks"]["preToolUse"][0]["bash"]
            payload = b'{"toolName":"bash","toolArgs":{"command":"open -a Safari"}}'
            denied = subprocess.run(["/bin/sh", "-c", command], input=payload, capture_output=True)
            assert denied.returncode == 0 and json.loads(denied.stdout)["permissionDecision"] == "deny", denied
            moved = cli.with_name("moved")
            cli.rename(moved)
            gone = subprocess.run(["/bin/sh", "-c", command], input=payload, capture_output=True)
            moved.rename(cli)
            assert gone.returncode == 0 and gone.stdout == b"", gone
        run("uninstall", "--" + agent)
        assert not own.exists()
        own.write_text('{"version": 1, "hooks": {}}')
        run("install", "--" + agent, "--hooks", success=False)
        run("uninstall", "--" + agent)
        assert own.read_text() == '{"version": 1, "hooks": {}}'

    # Vibe (~/.vibe/hooks.toml) and Kimi Code (~/.kimi-code/config.toml): a [[hooks]] table.
    import tomllib
    for agent, folder, filename, table in [
        ("vibe", ".vibe", "hooks.toml", {"name": "backstage", "type": "pre_tool", "match": "re:bash|process_start", "timeout": 5}),
        ("kimi", ".kimi-code", "config.toml", {"event": "PreToolUse", "matcher": "^Bash$", "timeout": 5}),
    ]:
        config = home / folder / filename
        config.parent.mkdir()
        original = 'model = "x"\n\n[[hooks]]\nname = "mine"\nevent = "Stop"\ncommand = "echo hi"\n\n[ui]\ntheme = "dark"'
        config.write_text(original)
        run("install", "--" + agent, "--hooks")
        installed = config.read_bytes()
        run("install", "--" + agent, "--hooks")
        assert config.read_bytes() == installed
        doc = tomllib.loads(installed.decode())
        assert doc["model"] == "x" and doc["ui"] == {"theme": "dark"}
        ours = doc["hooks"][-1]
        expected = [str(cli), "hook", "pre-tool-use"] + (["vibe"] if agent == "vibe" else [])
        assert words(ours.pop("command")) == expected and ours == table, ours
        assert doc["hooks"][0]["command"] == "echo hi"
        run("uninstall", "--" + agent)
        assert config.read_text() == original + "\n", config.read_text()
        # A tool that rewrites its own config drops our marker comments: the table is still found.
        run("install", "--" + agent, "--hooks")
        config.write_text("\n".join(l for l in config.read_text().splitlines() if not l.startswith("# ")) + "\n")
        run("uninstall", "--" + agent)
        assert tomllib.loads(config.read_text())["hooks"] == [{"name": "mine", "event": "Stop", "command": "echo hi"}]
        config.write_text("hooks = []\n")
        run("install", "--" + agent, "--hooks", success=False)
        assert config.read_text() == "hooks = []\n"
        config.unlink()
        run("install", "--" + agent, "--hooks")
        run("uninstall", "--" + agent)
        assert config.exists() == (agent == "kimi")

    settings = state / "settings.json"
    settings.write_text("{this is malformed")
    run("settings", "hotkey", "off", success=False)
    assert settings.read_text() == "{this is malformed"
    shared = state / "shared.json"
    settings.unlink()
    shared.write_text('{"future": {"enabled": true}}')
    settings.symlink_to(shared)
    workers = [
        subprocess.Popen([cli, "settings", key, value], env=env, stdout=subprocess.DEVNULL)
        for key, value in [("keep-in-menu-bar", "on"), ("hotkey", "off")]
    ]
    assert [p.wait() for p in workers] == [0, 0]
    assert settings.is_symlink()
    assert json.loads(shared.read_text()) == {
        "future": {"enabled": True}, "keepInMenuBar": True, "hotkey": "off"
    }
print("Agent install and uninstall checks passed")
PY
