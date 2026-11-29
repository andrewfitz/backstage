import Foundation
import AppKit

// Auto-send rules: apps the user wants backstage whenever they start, always or until a time
// ("start UTM backstage until 6 PM"). However the app is opened (the Dock, Finder, Spotlight, a
// login item, another app), the daemon sends it backstage as Send Front Window Backstage would,
// once it has an ordinary window: it's then one of the user's sent apps (muted, never force-quit,
// back with Show on My Screen). Apps an agent is launching and apps opened with `backstage show`
// are left alone. A rule for a terminal or agent host is confirmed once, when it's created.
//
// An app the user opens isn't started hidden, so its first window can show for a moment before
// it moves; it also keeps its Dock tile (it was opened normally), as apps sent by hand do.

struct AutoSendRule: Codable, Equatable {
    var bundleID: String
    var name: String
    /// When the rule stops applying (seconds since 1970); nil: always.
    var until: Double?
    /// A terminal, agent host or remote-control tool the user confirmed when creating the rule.
    var confirmed: Bool?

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
        guard let target = args.pos(2) else { throw CLIError("usage: backstage settings auto-send add <app|bundle-id> [--for 2h | --until 18:00|tomorrow] [--confirm]") }
        let url = try resolveApp(target)
        guard let bundle = Bundle(url: url), let id = bundle.bundleIdentifier else { throw CLIError("\(url.path) has no bundle identifier to match") }
        let name = (bundle.infoDictionary?["CFBundleName"] as? String) ?? url.deletingPathExtension().lastPathComponent
        if let why = sendRefusal(bundleID: id, name: name, path: url.path) { throw CLIError("\(name) can't be sent backstage: \(why)") }
        let caution = sendCaution(bundleID: id, name: name)
        if let caution, !args.has("confirm") {
            throw CLIError("\(caution) While it's backstage you won't see it or type into it. Add --confirm to send it backstage automatically anyway.")
        }
        let until = try AutoSendTime.parse(for: args.opt("for"), until: args.opt("until"))
        let rule = AutoSendRule(bundleID: id, name: name, until: until, confirmed: caution != nil ? true : nil)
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
        throw CLIError("usage: backstage settings auto-send [list | add <app> [--for 2h | --until 18:00|tomorrow] [--confirm] | remove <app>]")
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
        autoSendPending[pid] = ProcessInfo.processInfo.systemUptime + 30
        log("auto-send: \(rule.name) (pid \(pid)) \(reason); sending it backstage once it has a window (\(rule.describedUntil))")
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
    func setAutoSendRule(bundleID: String, name: String, until: Double?, remove: Bool, confirmed: Bool) {
        do {
            try Settings.update { settings in
                var rules = (settings.autoSend ?? []).filter { $0.bundleID != bundleID && $0.active() }
                if !remove { rules.append(AutoSendRule(bundleID: bundleID, name: name, until: until, confirmed: confirmed ? true : nil)) }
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
