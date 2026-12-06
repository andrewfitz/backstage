#!/usr/bin/env python3
"""Run the Backstage contract against a CLI binary."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory, mkdtemp

try:
    from jsonschema import Draft202012Validator
except ImportError:
    sys.exit("Install the conformance dependency with python -m pip install -r conformance/requirements.txt")

ROOT = Path(__file__).resolve().parents[1]
SPEC = ROOT / "spec"
PLATFORMS = ("macos", "windows")
OFFLINE_GROUPS = ("cli", "session", "inventory", "hooks", "profile", "skill")


def check(condition, message):
    if not condition:
        raise AssertionError(message)


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def cases(name, platform):
    path = SPEC / name / "cases.jsonl"
    seen = set()
    for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
        case = json.loads(line)
        check(case["id"] not in seen, f"{path}:{number}: duplicate case {case['id']!r}")
        seen.add(case["id"])
        if platform in case.get("platforms", PLATFORMS):
            yield case


def json_bytes(value):
    return json.dumps(value, ensure_ascii=False).encode("utf-8")


def generated_skill(platform):
    return subprocess.check_output(
        [sys.executable, str(SPEC / "skill" / "generate.py"), "--platform", platform]
    )


class Suite:
    def __init__(self, binary, platform, work, live=False, *, hook_shard=(1, 1),
                 command_timeout=20, progress=False):
        self.binary = binary
        self.platform = platform
        self.work = work
        self.hook_shard = hook_shard
        self.command_timeout = command_timeout
        self.progress = progress
        self.state = work / "state"
        self.profile = work / "profile"
        self.state.mkdir()
        self.profile.mkdir()
        excluded = {
            "CLAUDE_CODE_SESSION_ID", "CLAUDE_PID", "CLAUDE_CONFIG_DIR",
            "CODEX_THREAD_ID", "CODEX_SESSION_ID", "CODEX_HOME", "GROK_SESSION_ID",
            "OPENCODE_SESSION_ID", "OPENCODE_CONFIG", "OPENCODE_CONFIG_DIR",
        }
        self.env = {
            key: value for key, value in os.environ.items()
            if not key.upper().startswith("BACKSTAGE_") and key.upper() not in excluded
        }
        self.env.update({
            "BACKSTAGE_HOME": str(self.state),
            "BACKSTAGE_SESSION": "conformance-a",
            "BACKSTAGE_HOOK": "on",
            "HOME": str(self.profile),
            "USERPROFILE": str(self.profile),
            "XDG_CONFIG_HOME": str(self.profile / ".config"),
            "APPDATA": str(self.profile / "AppData" / "Roaming"),
            "LOCALAPPDATA": str(self.profile / "AppData" / "Local"),
        })
        if self.platform == "macos":
            self.env.update({
                "BACKSTAGE_DISPLAY": "7",
                "BACKSTAGE_EXTRA_DISPLAYS": "8",
                "BACKSTAGE_MENUBAR": "off",
            })
            if not live:
                # An app-bundle CLI would otherwise try to proxy parse errors to its daemon.
                self.env["BACKSTAGE_LOCAL"] = "1"
        self.schema = read_json(SPEC / "results" / "results.schema.json")
        Draft202012Validator.check_schema(self.schema)
        self.validators = {}
        self.passed = 0
        self.failed = 0

    @contextmanager
    def test(self, name):
        if self.progress:
            print(f"RUN {name}", flush=True)
        try:
            yield
        except (AssertionError, KeyError, IndexError, TypeError, ValueError, OSError,
                subprocess.SubprocessError) as error:
            self.failed += 1
            print(f"FAIL {name}: {error}", file=sys.stderr)
        else:
            self.passed += 1
            if self.progress:
                print(f"PASS {name}", flush=True)

    def invoke(self, argv, *, stdin=b"", env=None, timeout=None):
        return subprocess.run(
            [str(self.binary), *argv], input=stdin, capture_output=True,
            check=False, cwd=self.work, env=self.env | (env or {}),
            timeout=self.command_timeout if timeout is None else timeout,
        )

    def response(self, argv, *, stdin=b"", env=None, status=0, timeout=None):
        result = self.invoke(argv, stdin=stdin, env=env, timeout=timeout)
        check(
            result.returncode == status,
            f"{argv!r}: expected exit {status}, got {result.returncode} "
            f"(stdout={result.stdout[:800]!r}, stderr={result.stderr[:800]!r})",
        )
        return result

    def validate(self, name, result):
        if name not in self.validators:
            self.validators[name] = Draft202012Validator({
                **self.schema, "$ref": "#/$defs/" + name,
            })
        error = next(self.validators[name].iter_errors(result), None)
        if error:
            raise AssertionError(f"{name} at {error.json_path}: {error.message}")
        return result

    def json(self, argv, schema, **kwargs):
        result = self.response(argv, **kwargs)
        return self.validate(schema, json.loads(result.stdout))


def check_cli(suite):
    registry = read_json(SPEC / "commands.json")
    commands = registry["commands"]
    options = registry["options"]
    spellings = {}
    with suite.test("command registry"):
        for name, command in commands.items():
            for spelling in [name, *command["aliases"]]:
                check(spelling not in spellings, f"duplicate command spelling {spelling}")
                spellings[spelling] = name
            windows = command.get("windows", {})
            references = set(command["options"])
            references.update(windows.get("addOptions", []))
            references.update(windows.get("removeOptions", []))
            for variant in command.get("variants", []):
                references.update(variant.get("options", []))
                references.update(variant[key] for key in ("flag", "option") if key in variant)
            check(references <= options.keys(), f"{name} has unknown options {references - options.keys()}")

    selected = list(cases("cli", suite.platform))
    with suite.test("command refusal coverage"):
        exercised = {spellings.get(case["argv"][0]) for case in selected}
        expected = {
            name for name, command in commands.items()
            if suite.platform in command.get("platforms", PLATFORMS)
        }
        check(expected <= exercised, f"commands missing refusal fixtures: {sorted(expected - exercised)}")

    for case in selected:
        with suite.test(case["id"]):
            result = suite.json(case["argv"], "error", status=1)
            check(result["error"] == case["error"], f"expected {case['error']!r}, got {result['error']!r}")

    for spelling in ("help", "-h", "--help"):
        with suite.test(f"text help {spelling}"):
            reply = suite.response([spelling]).stdout.decode("utf-8")
            for name, command in commands.items():
                if suite.platform in command.get("platforms", PLATFORMS) and name != "help":
                    check(re.search(rf"(?m)^\s*{re.escape(name)}(?:\s|$)", reply),
                          f"help does not list {name}")
    for spelling in ("version", "--version"):
        with suite.test(f"text version {spelling}"):
            reply = suite.response([spelling]).stdout.decode("utf-8")
            check(re.fullmatch(r"backstage \S+\s*", reply), f"unexpected version {reply!r}")


def check_session(suite):
    for case in cases("session", suite.platform):
        with suite.test(case["id"]):
            stdin = json_bytes(case["snapshot"])
            if expected := case.get("errorContains"):
                error = suite.json(["__session"], "error", stdin=stdin, status=1)["error"]
                check(expected in error, f"expected {expected!r} in {error!r}")
            else:
                result = json.loads(suite.response(["__session"], stdin=stdin).stdout)
                check(result == case["result"], f"expected {case['result']!r}, got {result!r}")


def check_inventory(suite):
    with suite.test("CLI session and empty inventory"):
        status = suite.json(["status"], "status-" + suite.platform)
        check(status["session"] == {"id": "conformance-a", "from": "BACKSTAGE_SESSION"}, status)
        check(Path(status["home"]).resolve() == suite.state.resolve(), status)
        for argv in (["list"], ["list", "--all"], ["ps"]):
            results = suite.json(argv, "list")
            check(results["session"] == "conformance-a" and results["apps"] == [], results)


def hook_payloads(command, platform):
    shell = ["bash", "-lc"] if platform == "macos" else ["pwsh.exe", "-Command"]
    yield "claude", "claude", {"tool_name": "Bash", "tool_input": {"command": command}}
    if platform == "windows":
        yield "claude-powershell", "claude", {
            "tool_name": "PowerShell", "tool_input": {"command": command},
        }
    yield "codex-string", "codex", {"tool_name": "exec_command", "tool_input": {"cmd": command}}
    yield "codex-argv", "codex", {"tool_name": "shell", "tool_input": {"command": [*shell, command]}}
    yield "grok", "grok", {"toolName": "run_terminal_command", "toolInput": {"command": command}}
    yield "grok-desktop-tool", "grok", {
        "hook_event_name": "preToolUse", "tool_name": "Shell", "tool_input": {"command": command},
    }
    yield "grok-desktop-shell", "grok-app", {
        "hook_event_name": "beforeShellExecution", "command": command,
    }
    yield "opencode", "opencode", {"tool_name": "Bash", "tool_input": {"command": command}}
    yield "antigravity", "antigravity", {
        "hookEventName": "PreToolUse", "stepIdx": 3,
        "toolCall": {"id": "toolu_01", "name": "run_command",
                     "args": {"CommandLine": command, "WaitMsBeforeAsync": 5000}},
    }
    yield "copilot", "copilot", {
        "timestamp": 1704614400000, "toolName": "bash", "toolArgs": {"command": command},
    }
    yield "copilot-string", "copilot", {
        "timestamp": 1704614400000, "toolName": "bash", "toolArgs": json.dumps({"command": command}),
    }
    yield "kiro", "kiro", {
        "hook_event_name": "PreToolUse", "session_id": "s", "tool_name": "execute_bash",
        "tool_input": {"command": command},
    }
    yield "vibe", "vibe", {
        "hook_event_name": "pre_tool", "tool_name": "file_system.bash", "tool_call_id": "call_42",
        "tool_input": {"command": command},
    }
    yield "vibe-background", "vibe", {
        "hook_event_name": "pre_tool", "tool_name": "process.start", "tool_call_id": "call_43",
        "tool_input": {"command": command},
    }
    yield "qwen", "qwen", {
        "hook_event_name": "PreToolUse", "tool_name": "run_shell_command",
        "tool_input": {"command": command, "is_background": False},
    }
    yield "kimi", "kimi", {
        "hook_event_name": "PreToolUse", "session_id": "s", "client_type": "kimi_code_cli",
        "tool_name": "Bash", "tool_input": {"command": command}, "tool_call_id": "c1",
    }
    if platform == "windows":
        yield "copilot-powershell", "copilot", {"toolName": "powershell", "toolArgs": {"command": command}}
        yield "kiro-powershell", "kiro", {
            "hook_event_name": "PreToolUse", "tool_name": "execute_pwsh", "tool_input": {"command": command},
        }


# Windows shapes whose tool says the command is PowerShell.
KNOWN_POWERSHELL_SHAPES = ("claude-powershell", "codex-argv", "copilot-powershell", "kiro-powershell")
# On macOS these agents' hook commands name the agent, and the hook answers in JSON on stdout.
MACOS_JSON_AGENTS = ("antigravity", "copilot", "vibe")
WINDOWS_HOOK_HOSTS = (
    "claude", "codex", "grok", "grok-app", "opencode",
    "antigravity", "copilot", "kiro", "vibe", "qwen", "kimi",
)


def hook_decision(host, result):
    if host in ("claude", "codex", "kiro", "qwen", "kimi"):
        return result.get("hookSpecificOutput", {}).get("permissionDecision", "allow")
    if host == "antigravity":
        return result["decision"]
    if host in ("grok", "vibe"):
        return result.get("decision", "allow")
    if host == "copilot":
        return result.get("permissionDecision", "allow")
    return result["permission"]


def check_hook_reply(suite, case, host, stdin, *, expected=None):
    argv = ["hook", "pre-tool-use"]
    env = case.get("env")
    if expected is None:
        expected = case["decision"]
    windows_json = suite.platform == "windows" and host != "opencode"
    macos_json = suite.platform == "macos" and host in MACOS_JSON_AGENTS
    if windows_json:
        argv += ["--json", "--host", host]
    elif macos_json:
        argv.append(host)
    if host == "grok-app" or windows_json or macos_json:
        output = suite.response(argv, stdin=stdin, env=env).stdout
        # Copilot and Vibe on macOS read no output as no objection.
        if macos_json and host != "antigravity" and not output.strip():
            output = b"{}"
        result = suite.validate("hook-" + host, json.loads(output))
        decision = hook_decision(host, result)
        check(decision == expected, f"expected {expected}, got {result}")
    else:
        result = suite.response(argv, stdin=stdin, env=env, status=2 if expected == "deny" else 0)
        if expected == "deny":
            check(b"backstage launch" in result.stderr.lower(), f"missing launch guidance: {result.stderr!r}")


def check_hooks(suite):
    if suite.platform == "macos":
        bundle = suite.work / "Fake Tool.app" / "Contents"
        (bundle / "MacOS").mkdir(parents=True)
        (bundle / "Info.plist").write_bytes(plistlib.dumps({"CFBundleExecutable": "Fake"}))

    index, count = suite.hook_shard
    selected = list(cases("hook", suite.platform))[index - 1::count]
    if not selected:
        raise ValueError(f"No {suite.platform} hook cases in shard {index}/{count}")
    for case in selected:
        name = case["id"]
        if "shell" in case or "executables" in case:
            with suite.test(name):
                snapshot = {key: case[key] for key in ("command", "shell", "executables") if key in case}
                result = suite.response(["__classify"], stdin=json_bytes(snapshot), env=case.get("env"))
                check(json.loads(result.stdout)["decision"] == case["decision"], result.stdout)
        elif "command" in case:
            command = case["command"]
            if case.get("fixture") == "mac-app-bundle":
                command = command.replace("{fixture}", str(bundle.parent))
            for shape, host, payload in hook_payloads(command, suite.platform):
                with suite.test(f"{name}/{shape}"):
                    known_powershell = suite.platform == "windows" and shape in KNOWN_POWERSHELL_SHAPES
                    expected = case.get("powershellDecision") if known_powershell else None
                    check_hook_reply(suite, case, host, json_bytes(payload), expected=expected)
        else:
            payload = case.get("payload")
            stdin = case["stdin"].encode("utf-8") if "stdin" in case else json_bytes(payload)
            desktop = isinstance(payload, dict) and payload.get("hook_event_name") == "beforeShellExecution"
            hosts = ("grok-app",) if desktop else ("claude",)
            if suite.platform == "windows" and not desktop:
                hosts = WINDOWS_HOOK_HOSTS
            for host in hosts:
                with suite.test(f"{name}/{host}"):
                    check_hook_reply(suite, case, host, stdin)


def check_profile(suite):
    with suite.test("isolated install and uninstall"):
        profile = suite.profile
        agents = {
            "claude": profile / ".claude",
            "codex": profile / ".codex",
            "grok": profile / ".grok",
            "grok-app": profile / ".cursor",
            "opencode": profile / ".config" / "opencode",
            "antigravity": profile / ".gemini" / "config",
            "copilot": profile / ".copilot",
            "kiro": profile / ".kiro",
            "vibe": profile / ".vibe",
            "qwen": profile / ".qwen",
            "kimi": profile / ".kimi-code",
            "deepseek": profile / ".dsh",
        }
        for path in agents.values():
            path.mkdir(parents=True)
        # DeepSeek Harness takes the skill only.
        hooks = {
            "claude": agents["claude"] / "settings.json",
            "codex": agents["codex"] / "hooks.json",
            "grok": agents["grok"] / "hooks" / "backstage.json",
            "grok-app": agents["grok-app"] / "hooks.json",
            "opencode": agents["opencode"] / "plugins" / "backstage.js",
            "antigravity": agents["antigravity"] / "hooks.json",
            "copilot": agents["copilot"] / "hooks" / "backstage.json",
            "kiro": agents["kiro"] / "hooks" / "backstage.json",
            "vibe": agents["vibe"] / "hooks.toml",
            "qwen": agents["qwen"] / "settings.json",
            "kimi": agents["kimi"] / "config.toml",
        }
        preserved = {
            "claude": {"model": "fixture", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "echo fixture"}]}]}},
            "codex": {"hooks": {"PostToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "echo fixture"}]}]}},
            "grok-app": {"version": 1, "hooks": {"afterFileEdit": [{"command": "echo fixture"}]}},
            "antigravity": {"lint": {"PostToolUse": [{"matcher": "", "hooks": [{"command": "echo fixture"}]}]}},
            "qwen": {"model": "fixture", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "echo fixture"}]}]}},
        }
        # TOML is compared byte for byte.
        preserved_text = {
            "vibe": b'model = "fixture"\n\n[[hooks]]\nname = "fixture"\ntype = "post_tool"\ncommand = "echo fixture"\n',
            "kimi": b'default_model = "fixture"\n',
        }
        for agent, config in preserved.items():
            hooks[agent].write_bytes(json_bytes(config))
        for agent, text in preserved_text.items():
            hooks[agent].write_bytes(text)

        def unchanged(agent, path):
            if agent in preserved_text:
                return path.read_bytes() == preserved_text[agent]
            return read_json(path) == preserved[agent]

        rules = agents["codex"] / "rules" / "backstage.rules"
        skills = {agent: path / "skills" / "backstage" / "SKILL.md" for agent, path in agents.items()}

        suite.json(["install", "--claude", "--codex", "--grok", "--opencode", "--antigravity", "--copilot",
                    "--kiro", "--vibe", "--qwen", "--kimi", "--deepseek"], "install")
        for agent, path in hooks.items():
            if agent in preserved or agent in preserved_text:
                check(unchanged(agent, path), f"skills-only install changed {path}")
            else:
                check(not path.exists(), f"skills-only install created {path}")
        expected_skill = generated_skill(suite.platform).decode("utf-8")
        if suite.platform == "macos":
            # The Swift CLI adds the final newline when printing its raw string.
            expected_skill = expected_skill.removesuffix("\n")
        for path in skills.values():
            check(path.read_text(encoding="utf-8") == expected_skill, f"incorrect installed skill at {path}")

        suite.json(["install", "--hooks"], "install")
        hook_snapshot = {agent: path.read_bytes() for agent, path in hooks.items()}
        for agent, content in hook_snapshot.items():
            check(b"backstage" in content.lower(), f"{agent} hook does not name Backstage")
        for agent in preserved_text:
            check(b"[[hooks]]" in hook_snapshot[agent].removeprefix(preserved_text[agent]),
                  f"{agent} has no Backstage [[hooks]] table after its own")
        check([path.name for path in agents["deepseek"].iterdir()] == ["skills"],
              "DeepSeek Harness got more than the skill")
        suite.json(["install", "--hooks"], "install")
        for agent, path in hooks.items():
            check(path.read_bytes() == hook_snapshot[agent], f"repeat install changed the {agent} hook")
        check(not rules.exists(), "a default install opted Codex into a host rule")

        suite.json(["uninstall"], "uninstall")
        check(not any(path.exists() for path in skills.values()), "uninstall left a skill installed")
        for agent, path in hooks.items():
            if agent in preserved or agent in preserved_text:
                check(unchanged(agent, path), f"uninstall changed existing {agent} config")
            else:
                check(not path.exists(), f"uninstall left {path}")
        suite.json(["uninstall"], "uninstall")

        if suite.platform == "windows":
            suite.json(["install", "--codex", "--host-rule"], "install")
            check(rules.is_file() and "prefix_rule" in rules.read_text(encoding="utf-8"),
                  "the explicit Codex host rule was not installed")
            suite.json(["uninstall", "--codex"], "uninstall")
            check(not rules.exists(), "uninstall left the Codex host rule")


def check_skill(suite):
    with suite.test("generated skill and CLI skill output"):
        subprocess.run([sys.executable, str(SPEC / "skill" / "generate.py"), "--check"], check=True)
        result = suite.response(["skill"])
        # Windows console builds may translate LF to CRLF.
        actual = result.stdout.replace(b"\r\n", b"\n")
        check(actual == generated_skill(suite.platform), "backstage skill differs from the template")


CHECKS = {
    "cli": check_cli, "session": check_session, "inventory": check_inventory, "hooks": check_hooks,
    "profile": check_profile, "skill": check_skill,
}


def check_live(suite, args, daemon=None):
    target_name = args.fixture_target or str(args.fixture.resolve(strict=True))
    argv = ["launch", target_name]
    windows = suite.platform == "windows"
    if windows:
        argv += ["--mode", args.mode]
        suite.env["BACKSTAGE_MODE"] = args.mode
    elif args.mode != "display":
        raise AssertionError("macOS supports the display live suite")
    if args.fixture_arg:
        argv += ["--", *args.fixture_arg]

    try:
        try:
            launch = suite.response(argv, timeout=60)
        finally:
            if daemon is not None:
                daemon.remember()
        launch = json.loads(launch.stdout)
        suite.validate("launch-" + suite.platform, launch)
        if windows:
            check(launch["mode"] == args.mode, f"launched in {launch['mode']}, requested {args.mode}")
        pid = str(launch["pid"])
        target = ["--pid", pid]
        other = {"BACKSTAGE_SESSION": "conformance-b"}

        owned = suite.json(["list"], "list")
        check(any(str(app["pid"]) == pid for app in owned["apps"]), "fixture is absent from its own session")
        foreign = suite.json(["list"], "list", env=other)
        check(foreign["apps"] == [], "another session listed the fixture")
        refusal = suite.json(["logs", *target], "error", env=other, status=1)
        check("session" in refusal["error"].lower(), refusal)

        def command(verb, *tail, schema=None, timeout=20):
            name = schema or verb
            if f"{name}-{suite.platform}" in suite.schema["$defs"]:
                name = f"{name}-{suite.platform}"
            elif windows and verb in {"press", "set", "focus", "action", "hover", "drag", "scroll", "key", "menu"}:
                name = "input-windows"
            return suite.json([verb, *target, *tail], name, timeout=timeout)

        def find(*selector):
            results = command("find", *selector)
            check(results["elements"], f"no element found for {selector!r}")
            return results["elements"][0]

        command("wait", "--text", args.button, "--timeout", "15", schema="wait-element")
        command("tree", "--json")
        check(command("windows")["windows"], "fixture has no windows")
        button = find("--text", args.button)

        counter = args.counter or ("Counter" if windows else "count")

        def wait_for_text(text, *selector):
            return command("wait", "--text", text, "--timeout", "5", *selector,
                           schema="wait-element")["element"]

        def observe_counter(value):
            text = f"{counter}: {value}"
            element = wait_for_text(text)
            check(text in (element.get("title"), element.get("value")),
                  f"expected counter {text!r}, got {element!r}")

        observe_counter(0)
        command("press", button["ref"])
        observe_counter(1)
        command("action", find("--text", args.button)["ref"], "invoke" if windows else "AXPress")
        observe_counter(2)
        command("click", "--ref", find("--text", args.button)["ref"])
        observe_counter(3)

        path = suite.work / "fixture.png"
        capture = command("screenshot", "-o", str(path))
        check(Path(capture["path"]).resolve() == path, capture)
        with path.open("rb") as image:
            header = image.read(24)
        check(header.startswith(b"\x89PNG\r\n\x1a\n") and header[12:16] == b"IHDR", "capture is not PNG")
        check(struct.unpack(">II", header[16:24]) == (capture["width"], capture["height"]),
              "capture response dimensions differ from PNG")

        frame = find("--text", args.button)["frame"]
        command("click", str(frame["x"] + frame["w"] // 2), str(frame["y"] + frame["h"] // 2))
        observe_counter(4)

        selector = ["--role", "edit" if windows else "textfield"]
        if args.field or windows:
            selector += ["--text", args.field or "Text"]
        field = find(*selector)["ref"]

        def observe_field(value):
            element = wait_for_text(value, "--role", selector[1])
            check(element.get("value") == value,
                  f"expected field value {value!r}, got {element!r}")

        command("set", field, "initial value")
        observe_field("initial value")
        if windows and args.mode == "display":
            # Posted key messages cannot apply the Ctrl modifier state.
            command("set", field, "")
        command("focus", field)
        if not windows or args.mode == "isolated":
            command("key", "ctrl+a" if windows else "cmd+a")
        text = "conformance text"
        check(command("type", text)["chars"] == len(text), "type returned the wrong character count")
        observe_field(text)

        if windows:
            find("--text", "Alpha")

        menu = args.menu or ("Fixture > Open Second Window" if windows else "Actions > Increment")
        command("menu", menu)
        if windows:
            wait_for_text(args.menu_result or "Second Window", "--role", "window")
            command("press", find("--text", "Open Dialog")["ref"])
            wait_for_text("Fixture Dialog")
        else:
            observe_counter(5)

        command("quit", "--force")
        check(suite.json(["list"], "list")["apps"] == [], "fixture is still managed after quit")
    finally:
        if not windows and (suite.state / "daemon.json").is_file():
            with suite.test("cleanup of live test session"):
                suite.json(["stop"], "stop")


def check_windows_live(suite, args):
    # The Windows mechanism runner uses the same exact-home task ownership checks.
    sys.path.insert(0, str(ROOT))
    try:
        from windows.tests.suites.support import DisposableDaemon
    finally:
        sys.path.pop(0)
    daemon = DisposableDaemon(suite.state, suite.binary)

    def status():
        return suite.json(["status"], "status-windows")

    with suite.test("preflight of live Windows test home"):
        daemon.preflight(status)
    if not daemon.verified:
        return False
    cleaned = False
    try:
        with suite.test(f"live {args.mode}"):
            check_live(suite, args, daemon)
    finally:
        try:
            with suite.test("cleanup of live Windows test home"):
                daemon.cleanup(status, lambda: suite.json(["stop", "--all"], "stop", timeout=30))
                cleaned = True
        finally:
            daemon.close()
    return cleaned


def run_checks(suite, args):
    if args.suite == "live":
        with suite.test(f"live {args.mode}"):
            check_live(suite, args)
    else:
        for group in args.group or OFFLINE_GROUPS:
            CHECKS[group](suite)
        with suite.test("offline suite did not start a daemon"):
            check(not (suite.state / "daemon.json").exists(), "offline test started a daemon")


def summary(suite, args):
    print(f"{suite.passed} passed, {suite.failed} failed ({args.platform} {args.suite})")
    return int(suite.failed != 0)


def hook_shard(value):
    match = re.fullmatch(r"([1-9][0-9]*)/([1-9][0-9]*)", value)
    if not match or int(match[1]) > int(match[2]):
        raise argparse.ArgumentTypeError("expected a one-based shard such as 2/8")
    return int(match[1]), int(match[2])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="Backstage CLI executable")
    parser.add_argument("--platform", choices=PLATFORMS,
                        default="windows" if os.name == "nt" else "macos")
    parser.add_argument("--suite", choices=("offline", "live"), default="offline")
    parser.add_argument("--group", choices=OFFLINE_GROUPS, action="append")
    parser.add_argument("--hook-shard", type=hook_shard, metavar="INDEX/COUNT",
                        help="Run one shard of the offline hooks group")
    parser.add_argument("--command-timeout", type=int, default=20, metavar="SECONDS",
                        help="Default timeout for each CLI invocation")
    parser.add_argument("--progress", action="store_true", help="Print case progress as it runs")
    parser.add_argument("--mode", choices=("display", "isolated"), default="display")
    fixture = parser.add_mutually_exclusive_group()
    fixture.add_argument("--fixture", type=Path, help="Live fixture executable or app bundle")
    fixture.add_argument("--fixture-target", help="AppUserModelID of an installed Windows fixture")
    parser.add_argument("--fixture-arg", action="append", help="Repeat to pass arguments to the fixture")
    parser.add_argument("--button", default="Increment", help="Live fixture button label")
    parser.add_argument("--counter", help="Live fixture counter label before the colon")
    parser.add_argument("--field", help="Live fixture text field accessible name")
    parser.add_argument("--menu", help="Live fixture menu path")
    parser.add_argument("--menu-result", help="Windows secondary window title")
    args = parser.parse_args()
    if not args.binary.is_file():
        parser.error(f"no CLI executable at {args.binary}")
    if args.suite == "live" and (not (args.fixture or args.fixture_target) or args.group):
        parser.error("the live suite requires a fixture and does not select offline groups")
    if args.hook_shard and (args.suite != "offline" or args.group != ["hooks"]):
        parser.error("--hook-shard requires --suite offline --group hooks")
    if args.command_timeout <= 0:
        parser.error("--command-timeout must be positive")
    if args.fixture_target and (args.platform, args.mode) != ("windows", "isolated"):
        parser.error("--fixture-target requires Windows isolated mode")

    if args.suite == "live" and args.platform == "windows":
        # Keep the exact home if cleanup cannot prove that its task is absent.
        work = Path(mkdtemp(prefix="backstage-conformance-")).resolve()
        cleaned = False
        try:
            suite = Suite(args.binary.absolute(), args.platform, work, live=True,
                          command_timeout=args.command_timeout, progress=args.progress)
            if check_windows_live(suite, args):
                with suite.test("removal of live Windows test work directory"):
                    shutil.rmtree(work)
                    cleaned = True
            return summary(suite, args)
        finally:
            if not cleaned:
                print(f"Retained Windows live test work directory at {work}", file=sys.stderr)

    with TemporaryDirectory(prefix="backstage-conformance-") as work:
        suite = Suite(args.binary.absolute(), args.platform, Path(work).resolve(), args.suite == "live",
                      hook_shard=args.hook_shard or (1, 1),
                      command_timeout=args.command_timeout, progress=args.progress)
        run_checks(suite, args)
        return summary(suite, args)


if __name__ == "__main__":
    sys.exit(main())
