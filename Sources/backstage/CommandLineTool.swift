import Foundation
import AppKit

// `backstage` in PATH for Backstage.app: a link to the app's binary, so agents and terminals find
// it and app updates keep it current. The Homebrew cask makes the link itself; otherwise the daemon
// makes it at startup where it can without asking (a Homebrew bin folder the user owns), and the
// menu's Install Command-Line Tool… does it with the administrator prompt elsewhere.
enum CommandLineTool {
    static let candidates = ["/opt/homebrew/bin/backstage", "/usr/local/bin/backstage"]

    static var appBinary: String? { AppMode.bundleURL?.appendingPathComponent("Contents/MacOS/backstage").path }

    /// Where `backstage` in PATH already leads to this app's binary, if anywhere.
    static func installedLink() -> String? {
        guard let exe = appBinary.map({ URL(fileURLWithPath: $0).resolvingSymlinksInPath().path }) else { return nil }
        return candidates.first { URL(fileURLWithPath: $0).resolvingSymlinksInPath().path == exe }
    }

    /// Only a missing file, or a link into a Backstage.app (an older or moved copy), is replaced:
    /// never a Homebrew formula's link or anything else.
    static func replaceable(_ path: String) -> Bool {
        let fm = FileManager.default
        guard let type = try? fm.attributesOfItem(atPath: path)[.type] as? FileAttributeType else { return true }
        guard type == .typeSymbolicLink, let target = try? fm.destinationOfSymbolicLink(atPath: path) else { return false }
        return target.hasSuffix(".app/Contents/" + "MacOS/backstage")
    }

    /// Link without asking, into the first candidate whose folder this user can write. Returns the
    /// link made, or nil (already installed, another `backstage` is there, or no writable folder).
    @discardableResult
    static func installQuietly(log: (String) -> Void) -> String? {
        guard let exe = appBinary, installedLink() == nil else { return nil }
        let fm = FileManager.default
        for path in candidates {
            let dir = (path as NSString).deletingLastPathComponent
            guard fm.isWritableFile(atPath: dir) else { continue }
            guard replaceable(path) else {
                log("command-line tool: \(path) is another backstage (such as the Homebrew formula); left alone")
                return nil
            }
            try? fm.removeItem(atPath: path)
            do {
                try fm.createSymbolicLink(atPath: path, withDestinationPath: exe)
                log("command-line tool: linked \(path)")
                return path
            } catch {
                log("command-line tool: couldn't link \(path): \(error.localizedDescription)")
                return nil
            }
        }
        return nil
    }

    /// The menu's Install Command-Line Tool…: quietly where possible, else /usr/local/bin with
    /// macOS's administrator prompt. Returns what to tell the user.
    static func installInteractively(log: (String) -> Void) -> String {
        guard let exe = appBinary else { return "Not running from Backstage.app." }
        if let path = installQuietly(log: log) ?? installedLink() { return "`backstage` is now in \((path as NSString).deletingLastPathComponent)." }
        let path = "/usr/local/bin/backstage"
        guard candidates.allSatisfy(replaceable) else {
            return "Another `backstage` is installed (/opt/homebrew/bin or /usr/local/bin), such as the Homebrew formula. "
                + "Remove it first (`brew uninstall backstage`), or install the app with `brew install --cask backstage`."
        }
        let quoted = exe.replacingOccurrences(of: "'", with: "'\\''")
        let script = "do shell script \"mkdir -p /usr/local/bin && ln -sfn '\(quoted)' \(path)\" with administrator privileges"
        var error: NSDictionary?
        NSApp.activate(ignoringOtherApps: true)
        NSAppleScript(source: script)?.executeAndReturnError(&error)
        let message = error == nil ? "`backstage` is now in /usr/local/bin." : "The command-line tool wasn't installed."
        log("command-line tool: \(message)")
        return message
    }
}
