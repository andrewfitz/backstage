import Foundation
import AppKit
import ApplicationServices

// MARK: - PreToolUse hook

/// Shell tools across agents: Claude `Bash`, Codex `exec_command`/`shell`/`local_shell`,
/// Grok `Bash`/`run_terminal_command`, Cursor `Shell`.
let shellToolNames: Set<String> = ["Bash", "exec_command", "shell", "local_shell", "run_terminal_command", "run_terminal_cmd", "Shell"]

/// Pull the shell command out of a hook payload (snake_case or camelCase; string or argv array).
func hookCommand(_ payload: [String: Any]) -> String? {
    // Cursor's beforeShellExecution: `{"hook_event_name": "beforeShellExecution", "command": …}`.
    if isCursorShellHook(payload) { return payload["command"] as? String }
    let tool = (payload["tool_name"] ?? payload["toolName"]) as? String ?? ""
    guard shellToolNames.contains(tool), let input = (payload["tool_input"] ?? payload["toolInput"]) as? [String: Any] else { return nil }
    for key in ["command", "cmd"] {
        if let s = input[key] as? String { return s }
        if let a = input[key] as? [String] {
            // ["bash", "-lc", "<script>"] → the script; otherwise the joined argv.
            if a.count >= 3, ["bash", "sh", "zsh", "/bin/bash", "/bin/sh", "/bin/zsh"].contains(a[0]), a[1].hasSuffix("c") { return a[2] }
            return a.map { $0.contains(" ") ? "'\($0)'" : $0 }.joined(separator: " ")
        }
    }
    return nil
}

func isCursorShellHook(_ payload: [String: Any]) -> Bool {
    payload["hook_event_name"] as? String == "beforeShellExecution"
}

/// Split a shell string into simple-command word lists. Handles quotes, escapes and the
/// usual separators. It isn't a full shell parser, but it doesn't need to be.
/// A here-document's body is text unless it's fed to a shell (`bash <<EOF`, `cat <<EOF | sh`),
/// when it's parsed as commands; otherwise only the `$(…)` and backtick substitutions in an
/// unquoted one (`<<EOF`) run, so those are all that's kept. A body fed to `osascript` is kept as
/// its script. `$((…))` and `((…))` are parsed apart, so a shift (`<<`) in them isn't a here-document.
func shellSegments(_ s: String) -> [[String]] {
    var segments: [[String]] = [], words: [String] = [], cur = "", inWord = false
    var quote: Character? = nil
    var heredocs: [(delimiter: String, stripTabs: Bool, literal: Bool)] = []
    var lineStart = 0   // index in `segments` of the current line's first command
    let it = Array(s)
    var i = 0
    func endWord() { if inWord { words.append(cur); cur = ""; inWord = false } }
    func endSeg() { endWord(); if !words.isEmpty { segments.append(words); words = [] } }
    while i < it.count {
        let c = it[i]
        if let q = quote {
            if c == q { quote = nil }
            else if c == "\\" && q == "\"" && i + 1 < it.count { i += 1; cur.append(it[i]) }
            else { cur.append(c) }
        } else if c == "$", i + 1 < it.count, let close = arithmeticClose(it, i + 1) {
            segments += shellSegments(String(it[(i + 3)..<(close - 1)]))
            cur.append("0"); inWord = true
            i = close + 1
            continue
        } else if c == "(", words.isEmpty, !inWord, let close = arithmeticClose(it, i) {
            // Bash runs `((…))` that isn't arithmetic as nested subshells, so its text is checked too.
            segments += shellSegments(String(it[(i + 2)..<(close - 1)]))
            i = close + 1
            continue
        } else if c == "<", let start = heredocWordStart(it, i) {
            // `<<WORD` / `<<-WORD`: the body starts on the next line.
            endWord()
            i = start
            let stripTabs = it[i] == "-"
            if stripTabs { i += 1 }
            while i < it.count, it[i] == " " || it[i] == "\t" { i += 1 }
            var delimiter = "", literal = false, q: Character? = nil
            while i < it.count {
                let d = it[i]
                if let open = q { if d == open { q = nil } else { delimiter.append(d) } }
                else if d == "'" || d == "\"" { q = d; literal = true }
                else if d == "\\" && i + 1 < it.count { literal = true; i += 1; delimiter.append(it[i]) }
                else if " \t\n;&|<>()".contains(d) { break }
                else { delimiter.append(d) }
                i += 1
            }
            if !delimiter.isEmpty { heredocs.append((delimiter, stripTabs, literal)) }
            continue
        } else if c == "\n" && !heredocs.isEmpty {
            endSeg()
            let programs = Set(segments[lineStart...].compactMap(segmentProgram))
            for doc in heredocs {
                var body = ""
                while i < it.count {
                    let start = i + 1
                    var end = start
                    while end < it.count, it[end] != "\n" { end += 1 }
                    i = end
                    guard start < it.count else { break }
                    let line = String(it[start..<end])
                    if (doc.stripTabs ? String(line.drop(while: { $0 == "\t" })) : line) == doc.delimiter { break }
                    body += line + "\n"
                }
                if !programs.isDisjoint(with: ["sh", "bash", "zsh", "dash", "ksh"]) { segments += shellSegments(body) }
                else if programs.contains("osascript") { segments.append(["osascript", "-e", body]) }
                else if !doc.literal { for command in commandSubstitutions(body) { segments += shellSegments(command) } }
            }
            heredocs = []
            lineStart = segments.count
        } else if c == "'" || c == "\"" { quote = c; inWord = true }
        else if c == "\\" && i + 1 < it.count { i += 1; if it[i] != "\n" { cur.append(it[i]); inWord = true } }
        else if c == " " || c == "\t" { endWord() }
        else if c == "\n" { endSeg(); lineStart = segments.count }
        else if ";&|(){}`".contains(c) { endSeg() }
        else if c == "$" && i + 1 < it.count && it[i + 1] == "(" { endSeg(); i += 1 }
        else { cur.append(c); inWord = true }
        i += 1
    }
    endSeg()
    return segments
}

/// The program a simple command runs, past variable assignments and prefixes such as `sudo`.
func segmentProgram(_ words: [String]) -> String? {
    var w = words[...]
    while let f = w.first, f.contains("="), !f.hasPrefix("=") { w.removeFirst() }
    while let f = w.first, ["sudo", "env", "exec", "nohup", "command", "time", "caffeinate"].contains(f) {
        w.removeFirst()
        while let g = w.first, g.hasPrefix("-") || g.contains("=") { w.removeFirst() }
    }
    return w.first.map { ($0 as NSString).lastPathComponent }
}

/// If `it[open]` starts `((…))` (arithmetic: the inner `(` closes right before the outer `)`),
/// the index of the final `)`. Not `((cmd) | other)`, a subshell inside a subshell.
func arithmeticClose(_ it: [Character], _ open: Int) -> Int? {
    guard open + 1 < it.count, it[open] == "(", it[open + 1] == "(" else { return nil }
    var depth = 0, k = open + 1
    while k < it.count {
        if it[k] == "(" { depth += 1 } else if it[k] == ")" { depth -= 1; if depth == 0 { break } }
        k += 1
    }
    guard k + 1 < it.count, depth == 0, it[k + 1] == ")" else { return nil }
    return k + 1
}

/// If `it[i]` starts a here-document operator (`<<WORD`, `<<-WORD`, `<< 'WORD'`), the index after
/// the `<<`. Not `<<<` (a here-string), and not a word that starts with a digit or `=`, which is
/// more likely a shift (`x <<= 2`) than a delimiter.
func heredocWordStart(_ it: [Character], _ i: Int) -> Int? {
    guard i + 2 < it.count, it[i] == "<", it[i + 1] == "<", it[i + 2] != "<" else { return nil }
    var j = i + 2
    if it[j] == "-" { j += 1 }
    while j < it.count, it[j] == " " || it[j] == "\t" { j += 1 }
    guard j < it.count, it[j].isLetter || "_'\"\\".contains(it[j]) else { return nil }
    return i + 2
}


/// The commands in `$(…)` and backtick substitutions in text such as an unquoted here-document.
func commandSubstitutions(_ text: String) -> [String] {
    var out: [String] = []
    let it = Array(text)
    var i = 0
    while i < it.count {
        if it[i] == "\\" { i += 2; continue }
        if it[i] == "$" && i + 1 < it.count && it[i + 1] == "(" {
            var depth = 1, j = i + 2
            while j < it.count && depth > 0 {
                if it[j] == "(" { depth += 1 } else if it[j] == ")" { depth -= 1 }
                j += 1
            }
            out.append(String(it[(i + 2)..<(depth == 0 ? j - 1 : j)]))
            i = j
        } else if it[i] == "`" {
            var j = i + 1
            while j < it.count && it[j] != "`" { j += 1 }
            out.append(String(it[(i + 1)..<j]))
            i = j + 1
        } else { i += 1 }
    }
    return out
}

/// Why a command would put something on the user's screen, or nil if it's fine.
func screenIntrusion(_ command: String, depth: Int = 0) -> String? {
    for var w in shellSegments(command) {
        // Explicit, deliberate escape hatch: `BACKSTAGE_SHOW=1 open …`
        var showOK = false
        while let f = w.first, f.contains("="), !f.hasPrefix("="), f.first!.isLetter || f.first == "_" {
            if f == "BACKSTAGE_SHOW=1" { showOK = true }
            w.removeFirst()
        }
        while let f = w.first, ["sudo", "env", "exec", "nohup", "command", "time", "caffeinate"].contains(f) {
            w.removeFirst()
            while let g = w.first, g.hasPrefix("-") || g.contains("=") { if g == "BACKSTAGE_SHOW=1" { showOK = true }; w.removeFirst() }
        }
        guard let exe = w.first else { continue }
        let name = (exe as NSString).lastPathComponent
        let args = Array(w.dropFirst())
        if showOK { continue }
        if ["bash", "sh", "zsh"].contains(name), let i = args.firstIndex(where: { $0.hasPrefix("-") && $0.hasSuffix("c") }), i + 1 < args.count, depth < 3,
           let r = screenIntrusion(args[i + 1], depth: depth + 1) { return r }
        if name == "open" {
            if args.isEmpty || args.contains(where: { ["-h", "--help"].contains($0) }) { continue }
            return "`open` brings an app, file or URL to the front of the user's screen"
        }
        // Backstage.app's own CLI lives in its bundle: running it is backstage, not an app's window.
        if exe.contains(".app/Contents/MacOS/"), name != "backstage" {
            return "running an app bundle's executable directly opens its windows on the user's screen"
        }
        if name == "osascript" {
            let script = args.joined(separator: " ").lowercased()
            if script.contains("activate") || script.contains(" launch") || script.contains("open ") || script.contains("reopen") {
                return "this AppleScript activates or opens an app on the user's screen"
            }
        }
    }
    return nil
}

/// The agent runs inside a desktop app that offers computer-use tools: the Claude desktop app
/// (its Code and local agent sessions set CLAUDE_CODE_ENTRYPOINT) or the Codex desktop app (sets
/// CODEX_INTERNAL_ORIGINATOR_OVERRIDE for its codex processes). Only reorders the deny message's
/// advice: terminal Codex sessions can have computer use too, so this is no reason to allow anything.
func desktopComputerUseHost(_ env: [String: String] = ProcessInfo.processInfo.environment) -> Bool {
    if let e = env["CLAUDE_CODE_ENTRYPOINT"], ["claude-desktop", "claude-desktop-3p", "local-agent", "local_agent"].contains(e) { return true }
    return !(env["CODEX_INTERNAL_ORIGINATOR_OVERRIDE"] ?? "").isEmpty
}

func hookDenyMessage(_ why: String, _ command: String, env: [String: String] = ProcessInfo.processInfo.environment) -> String {
    let own = "• Checking your own work (build/test/verify/debug/screenshot/explore)? Run it hidden: `backstage launch <app|bundle-id|path>` (`--display new` for a hidden display of your own), then screenshot/tree/click (see the backstage skill or `backstage help`)."
    let user = "• Did the user explicitly ask to see it on their screen? Use `backstage show <app|file|url>`, or `backstage show --pid P` to hand over an app you launched hidden."
    let computerUse = "• Going to drive it with computer-use tools that work on the user's screen (screenshots of their display, the real mouse and keyboard)? "
        + "They can't see backstage's hidden display: put the app on the user's screen with `backstage show <app>` (`backstage show --pid P` if you launched it hidden), "
        + "or use your computer-use tool's own open-application action."
    let advice = desktopComputerUseHost(env) ? [computerUse, own, user] : [own, user, computerUse]
    return "backstage: blocked, because \(why). Command: \(command.count > 160 ? String(command.prefix(160)) + "…" : command)\n"
        + advice.joined(separator: "\n")
}

/// `backstage hook pre-tool-use`: read the agent's hook payload on stdin, and exit 2 with a
/// reason on stderr to deny. Exit 2 + stderr means "deny" in Claude Code, Codex and Grok alike.
/// Fails open: unparseable input or other tools are allowed.
/// Cursor's beforeShellExecution instead reads a JSON decision from stdout, for allow as well as
/// deny (it treats output that isn't valid JSON as a block).
func runPreToolUseHook() -> Never {
    let data = FileHandle.standardInput.readDataToEndOfFile()
    let payload = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
    let cursor = payload.map(isCursorShellHook) ?? false
    func allow() -> Never {
        if cursor { emitCompact(["permission": "allow"]) }
        exit(0)
    }
    if ProcessInfo.processInfo.environment["BACKSTAGE_HOOK"] == "off" { allow() }
    guard let payload, let command = hookCommand(payload), let why = screenIntrusion(command) else { allow() }
    let message = hookDenyMessage(why, command)
    if cursor {
        emitCompact(["permission": "deny", "user_message": "backstage blocked this: \(why)", "agent_message": message])
        exit(0)
    }
    FileHandle.standardError.write(message.data(using: .utf8)!)
    exit(2)
}

private func emitCompact(_ object: [String: Any]) {
    if let d = try? JSONSerialization.data(withJSONObject: object, options: [.withoutEscapingSlashes]) {
        FileHandle.standardOutput.write(d + Data("\n".utf8))
    }
}

// MARK: - show (deliberately put something on the user's screen)

func cmdShow(_ args: Args) throws -> [String: Any] {
    if let target = args.pos(0) {
        if args.opt("pid") != nil || args.opt("app") != nil { throw CLIError("give either a target or --pid/--app, not both") }
        var openArgs: [String] = []
        // The app that will open the target, to keep LaunchServices from handing it to a
        // hidden instance that backstage manages (possibly for another session).
        var handler: URL?
        var isApp = false
        if let u = URL(string: target), let s = u.scheme, s.count > 1, !target.hasPrefix("/") {
            openArgs = [target]
            handler = NSWorkspace.shared.urlForApplication(toOpen: u)
        } else {
            let path = (target as NSString).expandingTildeInPath
            if FileManager.default.fileExists(atPath: path) {
                var isDir: ObjCBool = false
                FileManager.default.fileExists(atPath: path, isDirectory: &isDir)
                if !isDir.boolValue, FileManager.default.isExecutableFile(atPath: path), !path.hasSuffix(".app") {
                    // Bare GUI binary: its own wrapper, never the one `launch` runs hidden.
                    openArgs = [try wrapExecutable(URL(fileURLWithPath: path), shown: true).path]
                } else {
                    let url = URL(fileURLWithPath: path).standardizedFileURL
                    openArgs = [url.path]
                    isApp = Bundle(url: url)?.bundleIdentifier != nil && url.pathExtension == "app"
                    handler = isApp ? url : NSWorkspace.shared.urlForApplication(toOpen: url)
                    if let id = handler.flatMap({ Bundle(url: $0)?.bundleIdentifier }) { ShowExemptions.note(bundleID: id) }
                }
            } else {
                let url = try resolveApp(target)
                openArgs = [url.path]
                isApp = true
                handler = url
                if let id = Bundle(url: url)?.bundleIdentifier { ShowExemptions.note(bundleID: id) }
            }
        }
        if let handler, managedInstanceRunning(of: handler) {
            // -n: a new instance for the user, rather than activating the hidden one.
            openArgs = isApp ? ["-n"] + openArgs : ["-n", "-a", handler.path] + openArgs
        }
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/open")
        p.arguments = openArgs
        try p.run(); p.waitUntilExit()
        guard p.terminationStatus == 0 else { throw CLIError("open failed for \(target)") }
        logShown("open \(openArgs.joined(separator: " "))")
        return ["ok": true, "shown": openArgs.last!]
    }

    // Hand a managed (hidden) app over to the user: stop managing it, move it, bring it forward.
    let app = try managedApp(args)
    let (unmuted, dock) = try handOver(app)
    if app.audioMode == .inaudible {
        // The app silenced itself from inside at launch; removing the tap can't undo that.
        return ["ok": true, "pid": app.pid, "audio": "inaudible", "dock": dock,
                "note": "app is now on the user's screen and no longer managed by backstage; it was launched inaudible, so the user "
                    + "still can't hear it (relaunch it with `show <app>`, or `launch --audio` then `show --pid`, for sound)"]
    }
    return ["ok": true, "pid": app.pid, "audio": unmuted ? "unmuted" : "unknown", "dock": dock,
            "note": "app is now on the user's screen and no longer managed by backstage; "
                + (unmuted ? "its audio is no longer muted, so the user hears it" : "backstage couldn't confirm its audio tap was removed")]
}

/// A live managed (hidden) instance of this app exists, in any session.
private func managedInstanceRunning(of app: URL) -> Bool {
    let resolved = app.resolvingSymlinksInPath().standardizedFileURL
    let bundleID = Bundle(url: app)?.bundleIdentifier
    return AppStore.load().contains {
        URL(fileURLWithPath: $0.path).resolvingSymlinksInPath().standardizedFileURL == resolved
            || (bundleID != nil && $0.bundleID == bundleID)
    }
}

/// Move a managed app onto the user's screen and stop managing it (used by `show` and the menu bar).
/// `wait: false` (the daemon's menu) never blocks the daemon's main thread on a CLI that holds a lock.
/// Callers check ownership (the CLI goes through `managedApp`) and pass the record they checked;
/// this locks its owning session and hands over only that same process (PID, start time, owner),
/// so a reused PID can't hand over another session's app.
/// Returns `unmuted` true once the daemon has removed the app's audio tap (it's audible again);
/// `wait: false` doesn't wait for that. `dock` says whether the app got back the Dock tile and
/// ⌘-Tab entry `launch` hid (see `restoreDock`).
@discardableResult
func handOver(_ record: ManagedApp, wait: Bool = true) throws -> (unmuted: Bool, dock: String) {
    let pid = record.pid
    let lifecycle = try StateLock("lifecycle.lock", nonblocking: !wait, shared: true)
    defer { lifecycle.release() }
    let owner = try Locks.session(record.owner, nonblocking: !wait)
    defer { owner.release() }
    let input = try Locks.app(record, nonblocking: !wait)
    defer { input.release() }
    try rejectIncompatibleDaemon()
    func same(_ a: ManagedApp) -> Bool {
        a.pid == pid && a.processStart == record.processStart && Session.sameID(a.owner, record.owner)
    }
    guard AppStore.load().contains(where: same) else { throw CLIError("pid \(pid) is not a live managed app") }
    guard let target = userDisplayBounds().first else { throw CLIError("no user display available for handoff") }
    guard let birth = record.liveProcessBirth,
          let app = NSRunningApplication(processIdentifier: pid) else { throw CLIError("app \(pid) is gone") }
    func checkProcess() throws {
        guard processBirth(pid) == birth else { throw CLIError("app \(pid) exited during handoff") }
    }
    try checkProcess()
    try AppStore.update { $0.removeAll(where: same) }
    Placement.set(record, slot: nil)   // before its windows move: the app's own hook mustn't pull new ones back
    pump(0.2) // the daemon re-reads the app list on change; give it a beat so it stops pulling windows back
    // The daemon sees the handover and destroys the app's tap: from then on the user hears it.
    let status = record.processStart.map { AudioFiles.status(pid, $0) }
    let unmuted = !wait || status == nil
        || waitFor(timeout: 2, { FileManager.default.fileExists(atPath: status!.path) ? nil : true }) != nil
    try checkProcess()
    for (i, w) in axApp(pid).windows.enumerated() {
        let size = w.size ?? CGSize(width: 600, height: 400)
        let x = target.midX - size.width / 2 + CGFloat(i * 30), y = max(target.minY + 60, target.midY - size.height / 2 + CGFloat(i * 30))
        try checkProcess()
        w.setPosition(CGPoint(x: x, y: y))
    }
    try checkProcess()
    // A regular app again (Dock tile, ⌘-Tab) before it's activated for the user.
    let dock = restoreDock(pid)
    try checkProcess()
    // Activation: AX first (works regardless of cooperative-activation rules), then AppKit.
    AXUIElementSetAttributeValue(axApp(pid), kAXFrontmostAttribute as CFString, kCFBooleanTrue)
    if !app.isActive { app.activate() }
    pump(0.3)
    logShown("handed over pid \(pid) (\(app.localizedName ?? "?")), dock: \(dock)")
    return (unmuted, dock)
}

private func logShown(_ s: String) {
    try? Paths.ensure()
    let line = "\(ISO8601DateFormatter().string(from: Date())) \(s)\n"
    let url = Paths.dir.appendingPathComponent("shown.log")
    appendLogLine(line, to: url)
}

// MARK: - install / uninstall into agents

func homeDir() -> URL {
    if let h = ProcessInfo.processInfo.environment["HOME"], !h.isEmpty { return URL(fileURLWithPath: h) }
    return FileManager.default.homeDirectoryForCurrentUser
}

enum Agent: String, CaseIterable {
    case claude, codex, grok, cursor, opencode
    var root: URL {
        self == .opencode ? homeDir().appendingPathComponent(".config/opencode") : homeDir().appendingPathComponent("." + rawValue)
    }
    /// Every agent reads skills from `<root>/skills/<name>/SKILL.md` (Cursor: ~/.cursor/skills;
    /// OpenCode: ~/.config/opencode/skills).
    var skillDir: URL { root.appendingPathComponent("skills/backstage") }
    var hookMatcher: String {
        switch self {
        case .claude: return "Bash"
        case .codex: return "Bash|exec_command|shell|local_shell"
        case .grok: return "Bash|run_terminal_command|run_terminal_cmd"
        case .cursor, .opencode: return ""   // a shell-only event (Cursor) or a plugin (OpenCode)
        }
    }
    var hookFile: URL {
        switch self {
        case .claude: return root.appendingPathComponent("settings.json")
        case .codex: return root.appendingPathComponent("hooks.json")
        case .grok: return root.appendingPathComponent("config.toml")
        case .cursor: return root.appendingPathComponent("hooks.json")
        case .opencode: return root.appendingPathComponent("plugins/backstage.js")
        }
    }
}

/// Stable path to this binary for hook configs: the PATH entry (e.g. a Homebrew symlink) when we
/// were invoked through one, so rebuilding or relocating the build dir doesn't break hooks.
func selfCommandPath() -> String {
    let a0 = CommandLine.arguments[0]
    if a0.contains("/") { return URL(fileURLWithPath: a0).standardizedFileURL.path }
    for dir in (ProcessInfo.processInfo.environment["PATH"] ?? "").split(separator: ":") {
        let p = "\(dir)/\(a0)"
        if FileManager.default.isExecutableFile(atPath: p) { return URL(fileURLWithPath: p).standardizedFileURL.path }
    }
    return Bundle.main.executablePath ?? a0
}

private let hookSuffix = " hook pre-tool-use"
private let ownershipComment = " # backstage-managed-hook"

private func ownedHook(_ hook: [String: Any]) -> Bool {
    guard hook["type"] as? String == "command", let cmd = hook["command"] as? String else { return false }
    if cmd.hasSuffix(hookSuffix + ownershipComment) { return true }
    // The original installer emitted an absolute, unquoted path with this exact suffix.
    guard cmd.hasSuffix(hookSuffix) else { return false }
    let path = String(cmd.dropLast(hookSuffix.count))
    return path.hasPrefix("/") && path.hasSuffix("/backstage") &&
        path.rangeOfCharacter(from: .whitespacesAndNewlines) == nil &&
        path.rangeOfCharacter(from: CharacterSet(charactersIn: ";&|<>`$()#\n\r")) == nil
}
let tomlBegin = "# >>> backstage hook (managed by `backstage install`) >>>"
let tomlEnd = "# <<< backstage hook <<<"
private let tomlBeginAfterMissingNewline = tomlBegin + " (added separator)"

/// Atomic replacement must target the file behind a user-managed symlink.
func configurationTarget(_ url: URL) throws -> URL {
    var metadata = stat()
    if lstat(url.path, &metadata) != 0 {
        if errno == ENOENT { return url }
        throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
    }
    let target = url.resolvingSymlinksInPath()
    guard stat(target.path, &metadata) == 0, metadata.st_mode & S_IFMT == S_IFREG else {
        throw CLIError("expected a regular configuration file at \(url.path)")
    }
    return target
}

func configurationData(_ url: URL) throws -> Data? {
    do { return try Data(contentsOf: url) }
    catch CocoaError.fileReadNoSuchFile { return nil }
}

private func backup(_ url: URL) throws {
    let bak = url.appendingPathExtension("backstage-bak")
    do { try FileManager.default.copyItem(at: url, to: bak) }
    catch CocoaError.fileWriteFileExists { }
}

/// Install and uninstall for one agent share the directory lock, regardless of BACKSTAGE_HOME.
private func withAgentLock<T>(_ agent: Agent, create: Bool, _ body: () throws -> T) throws -> T? {
    if create { try FileManager.default.createDirectory(at: agent.root, withIntermediateDirectories: true) }
    let fd = open(agent.root.path, O_RDONLY | O_DIRECTORY | O_CLOEXEC)
    if fd < 0 {
        if !create && errno == ENOENT { return nil }
        throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
    }
    defer { close(fd) }
    while flock(fd, LOCK_EX) != 0 {
        if errno != EINTR { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
    }
    return try body()
}

/// Add/remove our PreToolUse entry in a Claude-style JSON hooks file, leaving everything else intact.
private func editJSONHooks(_ url: URL, matcher: String, command: String?) throws -> String {
    let target = try configurationTarget(url)
    var root: [String: Any] = [:]
    let source = try configurationData(target)
    if let d = source {
        guard let obj = try JSONSerialization.jsonObject(with: d) as? [String: Any] else { throw CLIError("\(url.path) is not a JSON object; not touching it") }
        root = obj
    }
    guard var hooks = (root["hooks"] ?? [String: Any]()) as? [String: Any],
          var pre = (hooks["PreToolUse"] ?? [[String: Any]]()) as? [[String: Any]] else {
        throw CLIError("invalid hooks or PreToolUse in \(url.path)")
    }
    let previous = pre
    var removed = false
    pre = try pre.compactMap { group in
        guard let entries = group["hooks"] as? [[String: Any]] else {
            throw CLIError("invalid PreToolUse group in \(url.path)")
        }
        let kept = entries.filter { !ownedHook($0) }
        guard kept.count != entries.count else { return group }
        removed = true
        guard !kept.isEmpty else { return nil }
        var updated = group
        updated["hooks"] = kept
        return updated
    }
    if let command {
        pre.append(["matcher": matcher, "hooks": [["type": "command", "command": command, "timeout": 5]]])
        if NSArray(array: pre).isEqual(to: previous) { return "hook already installed" }
    } else if !removed {
        return "no backstage hook present"
    }
    hooks["PreToolUse"] = pre.isEmpty ? nil : pre
    root["hooks"] = hooks.isEmpty ? nil : hooks
    if source != nil { try backup(target) }
    let out = try JSONSerialization.data(withJSONObject: root, options: [.prettyPrinted, .withoutEscapingSlashes])
    try out.write(to: target, options: .atomic)
    return command == nil ? "removed hook" : (removed ? "updated hook" : "added hook")
}

/// Cursor's hooks.json: `{"version": 1, "hooks": {"beforeShellExecution": [{"command": …}]}}`.
private func editCursorHooks(_ url: URL, command: String?) throws -> String {
    let target = try configurationTarget(url)
    var root: [String: Any] = [:]
    let source = try configurationData(target)
    if let d = source {
        guard let obj = try JSONSerialization.jsonObject(with: d) as? [String: Any] else { throw CLIError("\(url.path) is not a JSON object; not touching it") }
        root = obj
    }
    guard var hooks = (root["hooks"] ?? [String: Any]()) as? [String: Any],
          let previous = (hooks["beforeShellExecution"] ?? [[String: Any]]()) as? [[String: Any]] else {
        throw CLIError("invalid hooks or beforeShellExecution in \(url.path)")
    }
    var entries = previous.filter { entry in
        guard let cmd = entry["command"] as? String, (entry["type"] as? String ?? "command") == "command" else { return true }
        return !ownedHook(["type": "command", "command": cmd])
    }
    let removed = entries.count != previous.count
    if let command {
        entries.append(["command": command, "timeout": 5])
        if NSArray(array: entries).isEqual(to: previous) { return "hook already installed" }
    } else if !removed {
        return "no backstage hook present"
    }
    hooks["beforeShellExecution"] = entries.isEmpty ? nil : entries
    root["hooks"] = hooks.isEmpty ? nil : hooks
    if root["hooks"] != nil, root["version"] == nil { root["version"] = 1 }
    if source != nil { try backup(target) }
    let out = try JSONSerialization.data(withJSONObject: root, options: [.prettyPrinted, .withoutEscapingSlashes])
    try out.write(to: target, options: .atomic)
    return command == nil ? "removed hook" : (removed ? "updated hook" : "added hook")
}

/// Cursor's command, without the trailing shell comment the others carry, in case Cursor runs it
/// without a shell: a plain absolute path is recognised as ours by `ownedHook` anyway.
private func cursorHookCommand(_ binary: String) -> String {
    let plain = binary.hasPrefix("/") && binary.rangeOfCharacter(from: .whitespacesAndNewlines) == nil
        && binary.rangeOfCharacter(from: CharacterSet(charactersIn: ";&|<>`$()#'\"\n\r")) == nil
    return plain ? binary + hookSuffix : "'\(binary.replacingOccurrences(of: "'", with: "'\\''"))'" + hookSuffix + ownershipComment
}

let openCodePluginMarker = "// backstage-managed-plugin"

/// OpenCode's hook is a plugin file of ours: its permission hook asks `backstage hook pre-tool-use`
/// about every shell command and denies the ones that would put something on the user's screen.
/// (A plain `{ id, setup }` default export: OpenCode needs no package for it.)
func openCodePlugin(binary: String) -> String {
    let encoder = JSONEncoder()
    encoder.outputFormatting = .withoutEscapingSlashes
    let path = String(decoding: (try? encoder.encode(binary)) ?? Data("\"backstage\"".utf8), as: UTF8.self)
    return """
    \(openCodePluginMarker): written by `backstage install --hooks`, removed by `backstage uninstall`.
    // Keeps the agent from opening apps on the user's screen: every shell command is checked by
    // `backstage hook pre-tool-use`, which denies `open`, app executables and activating AppleScript
    // (the agent should use `backstage launch` instead). If backstage is missing, nothing is blocked.
    import { spawnSync } from "node:child_process"

    const BACKSTAGE = \(path)

    function check(command) {
      const r = spawnSync(BACKSTAGE, ["hook", "pre-tool-use"], {
        input: JSON.stringify({ tool_name: "Bash", tool_input: { command } }),
        encoding: "utf8",
        timeout: 5000,
      })
      return r.status === 2 ? r.stderr || "backstage blocked this command" : null
    }

    export default {
      id: "backstage-hook",
      async setup(ctx) {
        await ctx.permission.hook("evaluate", (event) => {
          if (event.action !== "shell") return
          for (const command of event.resources ?? []) {
            const why = typeof command === "string" ? check(command) : null
            if (why) {
              event.effect = "deny"
              event.message = why
              return
            }
          }
        })
      },
    }

    """
}

private func editOpenCodePlugin(_ url: URL, binary: String?) throws -> String {
    let source = try configurationData(url)
    if let source, !(String(data: source, encoding: .utf8) ?? "").hasPrefix(openCodePluginMarker) {
        if binary == nil { return "preserved a different plugin at \(url.path)" }
        throw CLIError("found a different plugin at \(url.path); move it before installing")
    }
    guard let binary else {
        guard source != nil else { return "no backstage hook present" }
        try FileManager.default.removeItem(at: url)
        return "removed hook"
    }
    let output = Data(openCodePlugin(binary: binary).utf8)
    if output == source { return "hook already installed" }
    try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
    try output.write(to: url, options: .atomic)
    return source == nil ? "added hook" : "updated hook"
}

/// Adds (`command` non-nil) or removes the agent's hook.
private func editHook(_ agent: Agent, command: String?, binary: String) throws -> String {
    switch agent {
    case .grok: return try editTOMLHooks(agent.hookFile, matcher: agent.hookMatcher, command: command)
    case .cursor: return try editCursorHooks(agent.hookFile, command: command.map { _ in cursorHookCommand(binary) })
    case .opencode: return try editOpenCodePlugin(agent.hookFile, binary: command == nil ? nil : binary)
    case .claude, .codex: return try editJSONHooks(agent.hookFile, matcher: agent.hookMatcher, command: command)
    }
}

/// Same for Grok's config.toml, using a marked block so it can be removed cleanly.
private func editTOMLHooks(_ url: URL, matcher: String, command: String?) throws -> String {
    let target = try configurationTarget(url)
    let source = try configurationData(target)
    guard var text = String(data: source ?? Data(), encoding: .utf8) else {
        throw CLIError("invalid UTF-8 in \(url.path)")
    }
    var removed = false
    let lines = text.components(separatedBy: "\n")
    let markers = lines.map { $0.hasSuffix("\r") ? String($0.dropLast()) : $0 }
    let starts = markers.indices.filter { markers[$0] == tomlBegin || markers[$0] == tomlBeginAfterMissingNewline }
    let ends = markers.indices.filter { markers[$0] == tomlEnd }
    if !starts.isEmpty || !ends.isEmpty {
        guard starts.count == 1, ends.count == 1, starts[0] < ends[0] else {
            throw CLIError("incomplete or duplicate backstage hook markers in \(url.path)")
        }
        var kept = lines
        kept.removeSubrange(starts[0]...ends[0])
        if starts[0] > 0, kept.count == starts[0] || (kept.count == starts[0] + 1 && kept.last == "") {
            // The block is at EOF. Restore the original ending, even if an editor removed
            // the newline after the closing marker.
            if markers[starts[0]] == tomlBeginAfterMissingNewline {
                if kept.count > starts[0] { kept.removeLast() }
                if let last = kept.indices.last, kept[last].hasSuffix("\r") { kept[last].removeLast() }
            } else if kept.count == starts[0] {
                kept.append("")
            }
        }
        text = kept.joined(separator: "\n")
        removed = true
    }
    if let command {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .withoutEscapingSlashes
        func q(_ s: String) throws -> String {
            String(decoding: try encoder.encode(s), as: UTF8.self).replacingOccurrences(of: "\u{7f}", with: "\\u007f")
        }
        let newline = text.contains("\r\n") ? "\r\n" : "\n"
        let needsSeparator = !text.isEmpty && text.utf8.last != 0x0a
        if needsSeparator { text += newline }
        let block = """
        \(needsSeparator ? tomlBeginAfterMissingNewline : tomlBegin)
        [[hooks.PreToolUse]]
        matcher = \(try q(matcher))
          [[hooks.PreToolUse.hooks]]
          type = "command"
          command = \(try q(command))
          timeout = 5
        \(tomlEnd)

        """
        text += block.replacingOccurrences(of: "\n", with: newline)
    } else if !removed {
        return "no backstage hook present"
    }
    let output = Data(text.utf8)
    if output == source { return "hook already installed" }
    if source != nil { try backup(target) }
    try output.write(to: target, options: .atomic)
    return command == nil ? "removed hook" : (removed ? "updated hook" : "added hook")
}

func selectedAgents(_ args: Args) -> [Agent] {
    let picked = Agent.allCases.filter { args.has($0.rawValue) }
    if !picked.isEmpty { return picked }
    // Default: every agent that's set up on this machine.
    return Agent.allCases.filter { FileManager.default.fileExists(atPath: $0.root.path) }
}

/// Any version of backstage's own skill (its frontmatter names it), as opposed to a user's
/// unrelated skill that happens to live in the same folder.
func isBackstageSkill(_ text: String) -> Bool {
    let lines = text.split(maxSplits: 2, omittingEmptySubsequences: false, whereSeparator: \.isNewline)
    return lines.count > 1 && lines[0] == "---" && lines[1].trimmingCharacters(in: .whitespaces) == "name: backstage"
}

func cmdInstall(_ args: Args) throws -> [String: Any] {
    let agents = selectedAgents(args)
    guard !agents.isEmpty else {
        throw CLIError("no agent config dirs found (~/.claude, ~/.codex, ~/.grok, ~/.cursor, ~/.config/opencode); pass --claude/--codex/--grok/--cursor/--opencode")
    }
    let binary = selfCommandPath()
    let path = binary.replacingOccurrences(of: "'", with: "'\\''")
    let command = "'\(path)'" + hookSuffix + ownershipComment
    var report: [String: Any] = [:]
    for a in agents {
        report[a.rawValue] = try withAgentLock(a, create: true) {
            var r: [String: Any] = [:]
            let skill = a.skillDir.appendingPathComponent("SKILL.md")
            let target = try configurationTarget(skill)
            let previous = try configurationData(target)
            let output = Data(skillMarkdown.utf8)
            if let previous {
                guard let existing = String(data: previous, encoding: .utf8), isBackstageSkill(existing) else {
                    throw CLIError("found a different skill at \(skill.path); move it before installing")
                }
                var metadata = stat()
                if previous != output, lstat(skill.path, &metadata) == 0, metadata.st_mode & S_IFMT == S_IFLNK {
                    throw CLIError("found a linked skill at \(skill.path); update its target before installing")
                }
            }
            if args.has("hooks") {
                r["hook"] = try editHook(a, command: command, binary: binary)
                r["hookFile"] = a.hookFile.path
            }
            if previous != output {
                if previous != nil {
                    // Keep the previous copy without replacing any existing backup.
                    let bak = skill.appendingPathExtension("backstage-bak")
                    do {
                        try FileManager.default.copyItem(at: target, to: bak)
                        r["previousSkill"] = bak.path
                    } catch CocoaError.fileWriteFileExists {
                        let next = bak.appendingPathExtension(UUID().uuidString)
                        try FileManager.default.copyItem(at: target, to: next)
                        r["previousSkill"] = next.path
                    }
                }
                try FileManager.default.createDirectory(at: a.skillDir, withIntermediateDirectories: true)
                try output.write(to: target, options: .atomic)
            }
            r["skill"] = skill.path
            return r
        }
    }
    var out: [String: Any] = ["ok": true, "installed": report]
    if args.has("hooks") {
        out["hookCommand"] = command
        out["note"] = "Restart running agent sessions to pick up hooks. Codex runs a new or changed hook only after you trust it (its next session asks). "
            + "Grok only runs hooks it trusts: run /hooks-list in Grok to check. "
            + "OpenCode loads its plugin when it starts."
    } else {
        out["note"] = "Skills only. Add --hooks to also block agents from opening apps on your screen directly."
    }
    return out
}

func cmdUninstall(_ args: Args) throws -> [String: Any] {
    var report: [String: Any] = [:]
    for a in selectedAgents(args) {
        report[a.rawValue] = try withAgentLock(a, create: false) {
            var r: [String: Any] = [:]
            let skill = a.skillDir.appendingPathComponent("SKILL.md")
            r["hook"] = try editHook(a, command: nil, binary: selfCommandPath())
            var metadata = stat()
            if lstat(skill.path, &metadata) == 0 {
                // A custom link may expose a shared skill. It remains under the user's control.
                if metadata.st_mode & S_IFMT == S_IFREG,
                   let existing = try? String(contentsOf: skill, encoding: .utf8), isBackstageSkill(existing) {
                    try FileManager.default.removeItem(at: skill)
                    // rmdir removes only an empty directory, even if another writer adds a file.
                    _ = rmdir(a.skillDir.path)
                    r["skill"] = "removed"
                } else {
                    r["skill"] = "preserved different skill"
                }
            }
            return r
        } ?? [:]
    }
    return ["ok": true, "uninstalled": report]
}
