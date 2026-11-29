import Foundation
import AppKit

// Auto-send rules: apps the user wants backstage whenever they start, always or until a time
// ("start UTM backstage until 6 PM"). However the app is opened (the Dock, Finder, Spotlight, a
// login item, another app), the daemon sends it backstage as Send Front Window Backstage would,
// once it has an ordinary window: it's then one of the user's sent apps (muted, never force-quit,
// back with Show on My Screen). Apps an agent is launching and apps opened with `backstage show`
// are left alone. A rule for a terminal or agent host is confirmed once, when it's created.
//
// By default the app is relaunched hidden: the daemon hides it the moment it starts, notes what
// it was opened with (its arguments, environment and the documents its windows show), quits it
// and launches it again through `backstage launch` in the user's session, so it runs backstage
// like an app an agent launched: no Dock tile, no ⌘-Tab entry, no window on the user's screen.
// A rule with `relaunch: false` (`--as-is`) sends the running app instead, as Send Front Window
// Backstage does: nothing is relaunched, but its Dock tile stays and its first window can show
// for a moment. If the relaunch fails, the app is opened again normally and sent as is.

struct AutoSendRule: Codable, Equatable {
    var bundleID: String
    var name: String
    /// When the rule stops applying (seconds since 1970); nil: always.
    var until: Double?
    /// A terminal, agent host or remote-control tool the user confirmed when creating the rule.
    var confirmed: Bool?
    /// Quit the app as it starts and relaunch it hidden (the default, nil); false: send it as is.
    var relaunch: Bool?

    var relaunches: Bool { relaunch != false }

    func active(at now: Double = Date().timeIntervalSince1970) -> Bool { until.map { $0 > now } ?? true }

    /// "always", "until 6:00 PM", "until Sat 6:00 AM".
    var describedUntil: String {
        guard let until else { return "always" }
        let date = Date(timeIntervalSince1970: until)
        let f = DateFormatter()
        f.dateFormat = Calendar.current.isDateInToday(date) ? "h:mm a" : "EEE h:mm a"
        return "until \(f.string(from: date))"
    }

    func json() -> [String: Any] {
        var out: [String: Any] = ["bundleID": bundleID, "name": name, "active": active(), "until": describedUntil]
        if let until { out["untilEpoch"] = until }
        if confirmed == true { out["confirmed"] = true }
        out["relaunch"] = relaunches
        return out
    }
}

enum AutoSendTime {
    /// 6 AM tomorrow: what "Until Tomorrow" means.
    static func tomorrowMorning(from now: Date = Date()) -> Double {
        let calendar = Calendar.current
        let tomorrow = calendar.date(byAdding: .day, value: 1, to: calendar.startOfDay(for: now))!
        return calendar.date(bySettingHour: 6, minute: 0, second: 0, of: tomorrow)!.timeIntervalSince1970
    }

    /// `--for 90m|2h|1d`, or `--until 18:00|6pm|tomorrow`; nil for neither (always).
    static func parse(for duration: String?, until: String?, now: Date = Date()) throws -> Double? {
        if let duration {
            let units: [Character: Double] = ["s": 1, "m": 60, "h": 3600, "d": 86400]
            guard let unit = duration.last.flatMap({ units[$0] }), let n = Double(duration.dropLast()), n > 0, n.isFinite else {
                throw CLIError("--for takes a duration such as 90m, 2h or 1d")
            }
            return now.timeIntervalSince1970 + n * unit
        }
        guard let until else { return nil }
        let text = until.lowercased().trimmingCharacters(in: .whitespaces)
        if text == "tomorrow" { return tomorrowMorning(from: now) }
        var hour = 0, minute = 0
        let pm = text.hasSuffix("pm"), am = text.hasSuffix("am")
        let digits = (pm || am) ? String(text.dropLast(2)) : text
        let parts = digits.split(separator: ":").map(String.init)
        guard (1...2).contains(parts.count), let h = Int(parts[0]), parts.count == 1 || Int(parts[1]) != nil else {
            throw CLIError("--until takes a time such as 18:00, 6pm or tomorrow")
        }
        hour = h; minute = parts.count == 2 ? Int(parts[1])! : 0
        if pm, hour < 12 { hour += 12 }
        if am, hour == 12 { hour = 0 }
        guard (0...23).contains(hour), (0...59).contains(minute) else { throw CLIError("--until: \(until) isn't a time of day") }
        let calendar = Calendar.current
        var date = calendar.date(bySettingHour: hour, minute: minute, second: 0, of: now)!
        if date <= now { date = calendar.date(byAdding: .day, value: 1, to: date)! }
        return date.timeIntervalSince1970
    }
}

/// `backstage show <app>` opened this app for the user on purpose: auto-send leaves its launch alone.
enum ShowExemptions {
    static var url: URL { Paths.dir.appendingPathComponent("shown-apps.json") }
    static func note(bundleID: String) {
        var all = (readJSON(url, [String: Double].self) ?? [:]).filter { Date().timeIntervalSince1970 - $0.value < 60 }
        all[bundleID] = Date().timeIntervalSince1970
        try? writeJSON(url, all)
    }
    static func exempt(_ bundleID: String) -> Bool {
        guard let at = readJSON(url, [String: Double].self)?[bundleID] else { return false }
        return Date().timeIntervalSince1970 - at < 20
    }
}

/// `backstage settings auto-send add|remove|list`.
func autoSendSettingsChange(_ args: Args) throws -> ((inout Settings) -> Void)? {
    switch args.pos(1) {
    case "list", nil: return nil
    case "add":
        guard let target = args.pos(2) else { throw CLIError("usage: backstage settings auto-send add <app|bundle-id> [--for 2h | --until 18:00|tomorrow] [--as-is] [--confirm]") }
        let url = try resolveApp(target)
        guard let bundle = Bundle(url: url), let id = bundle.bundleIdentifier else { throw CLIError("\(url.path) has no bundle identifier to match") }
        let name = (bundle.infoDictionary?["CFBundleName"] as? String) ?? url.deletingPathExtension().lastPathComponent
        if let why = sendRefusal(bundleID: id, name: name, path: url.path) { throw CLIError("\(name) can't be sent backstage: \(why)") }
        let caution = sendCaution(bundleID: id, name: name)
        if let caution, !args.has("confirm") {
            throw CLIError("\(caution) While it's backstage you won't see it or type into it. Add --confirm to send it backstage automatically anyway.")
        }
        let until = try AutoSendTime.parse(for: args.opt("for"), until: args.opt("until"))
        let rule = AutoSendRule(bundleID: id, name: name, until: until, confirmed: caution != nil ? true : nil,
                                relaunch: args.has("as-is") ? false : nil)
        return { settings in
            var rules = (settings.autoSend ?? []).filter { $0.bundleID != id && $0.active() }
            rules.append(rule)
            settings.autoSend = rules
        }
    case "remove":
        guard let target = args.pos(2) else { throw CLIError("usage: backstage settings auto-send remove <app|bundle-id>") }
        let id = (try? resolveApp(target)).flatMap { Bundle(url: $0)?.bundleIdentifier }
        return { settings in
            settings.autoSend = (settings.autoSend ?? []).filter {
                $0.bundleID != id && $0.bundleID != target && $0.name.lowercased() != target.lowercased() && $0.active()
            }
        }
    default:
        throw CLIError("usage: backstage settings auto-send [list | add <app> [--for 2h | --until 18:00|tomorrow] [--as-is] [--confirm] | remove <app>]")
    }
}

// MARK: - daemon

extension Daemon {
    func activeAutoSendRule(for bundleID: String?) -> AutoSendRule? {
        guard let bundleID else { return nil }
        return settings.autoSend?.first { $0.bundleID == bundleID && $0.active() }
    }

    /// An app started (or a rule was just added for a running app): queue it if a rule applies.
    func considerAutoSend(_ app: NSRunningApplication, reason: String) {
        let pid = app.processIdentifier
        guard let rule = activeAutoSendRule(for: app.bundleIdentifier),
              !managed.contains(pid), autoSendPending[pid] == nil, !app.isTerminated else { return }
        if let id = app.bundleIdentifier, ShowExemptions.exempt(id) {
            log("auto-send: leaving \(rule.name) (pid \(pid)) alone: it was opened with `backstage show`")
            return
        }
        // An agent's launch of the same app registers it itself.
        if let path = app.bundleURL?.resolvingSymlinksInPath().path,
           Launching.records().contains(where: { URL(fileURLWithPath: $0.bundle).resolvingSymlinksInPath().path == path }) { return }
        // Relaunching is for an app that's just starting: one already running (a new rule) holds
        // the user's work, so it's sent as is.
        // The copy the daemon is launching itself is left to that launch.
        if let until = autoRelaunching[rule.bundleID], ProcessInfo.processInfo.systemUptime < until { return }
        if rule.relaunches, reason == "started", !relaunchFallback.contains(rule.bundleID) {
            app.hide()
            autoRelaunchPending[pid] = AutoRelaunch(app: app, rule: rule, seen: ProcessInfo.processInfo.systemUptime)
            log("auto-send: \(rule.name) (pid \(pid)) started; hid it, relaunching it hidden (\(rule.describedUntil))")
            scheduleAutoRelaunch()
            return
        }
        autoSendPending[pid] = ProcessInfo.processInfo.systemUptime + 30
        log("auto-send: \(rule.name) (pid \(pid)) \(reason); sending it backstage once it has a window (\(rule.describedUntil))")
    }

    // MARK: relaunch hidden

    /// Every 50 ms while an app is waiting to be relaunched.
    private func scheduleAutoRelaunch() {
        guard autoRelaunchTimer == nil else { return }
        autoRelaunchTimer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { [weak self] _ in self?.stepAutoRelaunch() }
    }

    /// Keep the app hidden until it has finished starting and opened what it was asked to (its
    /// windows are up, or 1.5 s after it finished launching; 8 s at most), then note what it was
    /// opened with, quit it and launch it again hidden.
    private func stepAutoRelaunch() {
        let now = ProcessInfo.processInfo.systemUptime
        for (pid, pending) in autoRelaunchPending {
            let app = pending.app
            if app.isTerminated { autoRelaunchPending[pid] = nil; continue }
            if !app.isHidden { app.hide() }
            guard pending.quitAt == nil else { continue }
            if app.isFinishedLaunching, autoRelaunchPending[pid]?.finishedAt == nil { autoRelaunchPending[pid]?.finishedAt = now }
            let ax = AXUIElementCreateApplication(pid)
            AXUIElementSetMessagingTimeout(ax, 0.1)
            let windows = app.isFinishedLaunching ? ax.windows : []
            // Documents arrive after the first window can be up: settle once one shows a document,
            // or 0.75 s after the first window.
            if !windows.isEmpty, autoRelaunchPending[pid]?.windowsAt == nil { autoRelaunchPending[pid]?.windowsAt = now }
            let showsDocument = windows.contains { $0.attr("AXDocument") is String }
            let settled = showsDocument
                || (autoRelaunchPending[pid]?.windowsAt.map { now - $0 > 0.75 } ?? false)
                || (autoRelaunchPending[pid]?.finishedAt.map { now - $0 > 1.5 } ?? false)
            guard settled || now - pending.seen > 8 else { continue }
            // What it was opened with.
            var documents: [String] = []
            for window in windows {
                guard let doc = window.attr("AXDocument") as? String, let url = URL(string: doc), !documents.contains(url.absoluteString) else { continue }
                documents.append(url.isFileURL ? url.path : url.absoluteString)
            }
            let process = processArguments(pid)
            autoRelaunchPending[pid]?.documents = documents
            autoRelaunchPending[pid]?.arguments = Array((process?.argv ?? []).dropFirst()).filter { !$0.hasPrefix("-psn_") }
            autoRelaunchPending[pid]?.environment = Self.launchEnvironmentDifferences(process?.env ?? [:])
            autoRelaunchPending[pid]?.quitAt = now
            autoRelaunching[pending.rule.bundleID] = now + 60
            log("auto-send: quitting \(pending.rule.name) (pid \(pid)) to relaunch it hidden"
                + (documents.isEmpty ? "" : " with \(documents.count) document\(documents.count == 1 ? "" : "s")"))
            app.terminate()
            waitForQuitThenRelaunch(pid)
        }
        if autoRelaunchPending.isEmpty { autoRelaunchTimer?.invalidate(); autoRelaunchTimer = nil }
    }

    /// Quit (forced after 5 s: it has only just started), then launch it again.
    private func waitForQuitThenRelaunch(_ pid: pid_t) {
        guard let pending = autoRelaunchPending[pid] else { return }
        let started = ProcessInfo.processInfo.systemUptime
        func check() {
            if !pending.app.isTerminated {
                if ProcessInfo.processInfo.systemUptime - started > 5 { pending.app.forceTerminate() }
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) { check() }
                return
            }
            autoRelaunchPending[pid] = nil
            relaunchHidden(pending)
        }
        check()
    }

    /// `backstage launch` in the user's session, with the original's arguments, environment and
    /// documents. If it fails, the app is opened again normally and sent as is.
    private func relaunchHidden(_ pending: AutoRelaunch) {
        guard let exe = Bundle.main.executablePath, let bundle = pending.app.bundleURL else { return }
        var argv = ["launch", bundle.path]
        for (key, value) in pending.environment.sorted(by: { $0.key < $1.key }) { argv += ["--env", "\(key)=\(value)"] }
        for doc in pending.documents { argv += ["--open", doc] }
        if !pending.arguments.isEmpty { argv += ["--"] + pending.arguments }
        var env = ProcessInfo.processInfo.environment.filter { !$0.key.hasPrefix("BACKSTAGE_") && !$0.key.hasPrefix("DYLD_") }
        env["BACKSTAGE_HOME"] = Paths.dir.path
        env["BACKSTAGE_SESSION"] = Session.user
        env["BACKSTAGE_PROXIED"] = "1"   // runs here, with the daemon's permissions
        env["BACKSTAGE_USER_LAUNCH"] = "1"   // allowed into the user's session: the daemon is its parent
        let rule = pending.rule
        DispatchQueue.global().async { [weak self] in
            let task = Process()
            task.executableURL = URL(fileURLWithPath: exe)
            task.arguments = argv
            task.environment = env
            let out = Pipe()
            task.standardOutput = out
            task.standardError = out
            task.standardInput = FileHandle.nullDevice
            var output = ""
            do {
                try task.run()
                output = String(decoding: out.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
                task.waitUntilExit()
            } catch { output = "\(error)" }
            let ok = task.terminationReason == .exit && task.terminationStatus == 0
            DispatchQueue.main.async {
                guard let self else { return }
                // A little longer, for a launch notification that comes late.
                self.autoRelaunching[rule.bundleID] = ProcessInfo.processInfo.systemUptime + 3
                if ok {
                    let pid = (try? JSONSerialization.jsonObject(with: Data(output.utf8)) as? [String: Any])?["pid"] as? Int
                    self.log("auto-send: relaunched \(rule.name) hidden" + (pid.map { " (pid \($0))" } ?? ""))
                    return
                }
                let why = (try? JSONSerialization.jsonObject(with: Data(output.utf8)) as? [String: Any])?["error"] as? String ?? output
                self.log("auto-send: couldn't relaunch \(rule.name) hidden (\(why.prefix(300))); opening it normally and sending it as is")
                self.relaunchFallback.insert(rule.bundleID)
                let config = NSWorkspace.OpenConfiguration()
                config.arguments = pending.arguments
                config.environment = ProcessInfo.processInfo.environment.merging(pending.environment) { $1 }
                let urls = pending.documents.compactMap { $0.contains("://") ? URL(string: $0) : URL(fileURLWithPath: $0) }
                if urls.isEmpty { NSWorkspace.shared.openApplication(at: bundle, configuration: config) }
                else { NSWorkspace.shared.open(urls, withApplicationAt: bundle, configuration: config) }
            }
        }
    }

    /// The original's environment variables worth passing on: those the daemon's own environment
    /// lacks or has differently, less what macOS sets per process.
    static func launchEnvironmentDifferences(_ original: [String: String]) -> [String: String] {
        let mine = ProcessInfo.processInfo.environment
        let skippedPrefixes = ["__", "XPC_", "DYLD_", "BACKSTAGE_", "MallocNano", "LaunchInstanceID", "SECURITYSESSIONID", "COMMAND_MODE"]
        return original.filter { key, value in
            !skippedPrefixes.contains { key.hasPrefix($0) } && mine[key] != value
        }
    }

    /// Once a second: send one queued app whose window is up, one at a time.
    func processAutoSends(now: Double) {
        for (pid, deadline) in autoSendPending {
            guard let app = NSRunningApplication(processIdentifier: pid), !app.isTerminated else { autoSendPending[pid] = nil; continue }
            if managed.contains(pid) { autoSendPending[pid] = nil; continue }
            if now > deadline {
                autoSendPending[pid] = nil
                log("auto-send: gave up on pid \(pid) (\(app.localizedName ?? "?")): no window it could send within 30 s")
                continue
            }
            guard !sendInFlight, !sendConfirming, let rule = activeAutoSendRule(for: app.bundleIdentifier) else { continue }
            let ax = AXUIElementCreateApplication(pid)
            AXUIElementSetMessagingTimeout(ax, 0.25)
            let windows = ax.windows.filter { ($0.attr(kAXMinimizedAttribute) as? Bool) != true }
            guard !windows.isEmpty, !windows.contains(where: { ($0.attr("AXFullScreen") as? Bool) == true }) else { continue }
            sendFrontWindowBackstage(from: "auto-send", target: app, confirmed: rule.confirmed == true, quiet: true)
            return
        }
    }

    /// The menu: add, change or remove a rule (nil until with `remove` false means always).
    func setAutoSendRule(bundleID: String, name: String, until: Double?, remove: Bool, confirmed: Bool, relaunch: Bool? = nil) {
        do {
            try Settings.update { settings in
                let previous = settings.autoSend?.first { $0.bundleID == bundleID && $0.active() }
                var rules = (settings.autoSend ?? []).filter { $0.bundleID != bundleID && $0.active() }
                if !remove {
                    rules.append(AutoSendRule(bundleID: bundleID, name: name, until: until,
                                              confirmed: (confirmed || previous?.confirmed == true) ? true : nil,
                                              relaunch: relaunch ?? previous?.relaunch))
                }
                settings.autoSend = rules
            }
        } catch { log("couldn't save the auto-send rule: \(error)"); return }
        applySettings()
    }

    /// Rules changed: apps they now cover that are already running go backstage too.
    func autoSendRulesChanged(old: [AutoSendRule]?) {
        let before = Set((old ?? []).filter { $0.active() }.map(\.bundleID))
        for rule in settings.autoSend ?? [] where rule.active() && !before.contains(rule.bundleID) {
            for app in NSRunningApplication.runningApplications(withBundleIdentifier: rule.bundleID) {
                considerAutoSend(app, reason: "is running and has a new rule")
            }
        }
        let summary = (settings.autoSend ?? []).filter { $0.active() }.map { "\($0.name) (\($0.describedUntil))" }
        log("auto-send: " + (summary.isEmpty ? "no rules" : summary.joined(separator: ", ")))
    }
}

/// An app an auto-send rule is relaunching hidden.
struct AutoRelaunch {
    let app: NSRunningApplication
    let rule: AutoSendRule
    let seen: Double
    var finishedAt: Double?
    var windowsAt: Double?
    var quitAt: Double?
    var documents: [String] = []
    var arguments: [String] = []
    var environment: [String: String] = [:]
}
