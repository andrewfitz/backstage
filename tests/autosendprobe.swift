// A document app for tests/autosend.sh. Each instance appends JSON lines to $PROBE_LOG (default
// /tmp/backstage-autosend-probe.log): what it was started with (arguments, PROBE_VAR), every
// document it's asked to open, and its activation policy (regular = a Dock tile). It shows one
// window, whose represented URL is the last document (Accessibility's AXDocument).
import AppKit

let logPath = ProcessInfo.processInfo.environment["PROBE_LOG"] ?? "/tmp/backstage-autosend-probe.log"
func record(_ fields: [String: Any]) {
    var line = fields
    line["pid"] = Int(getpid())
    guard let data = try? JSONSerialization.data(withJSONObject: line), let handle = FileHandle(forWritingAtPath: logPath) ?? {
        FileManager.default.createFile(atPath: logPath, contents: nil); return FileHandle(forWritingAtPath: logPath)
    }() else { return }
    handle.seekToEndOfFile()
    handle.write(data + Data("\n".utf8))
    try? handle.close()
}

final class Probe: NSObject, NSApplicationDelegate {
    var window: NSWindow?
    var document: URL?

    func applicationDidFinishLaunching(_ notification: Notification) {
        let window = NSWindow(contentRect: NSRect(x: 200, y: 200, width: 420, height: 260), styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
        window.title = document?.lastPathComponent ?? "Auto-Send Probe"
        window.representedURL = document
        window.makeKeyAndOrderFront(nil)
        self.window = window
        record(["event": "launched", "arguments": Array(CommandLine.arguments.dropFirst()),
                "probeVar": ProcessInfo.processInfo.environment["PROBE_VAR"] ?? NSNull()])
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) {
            let policy: String
            switch NSApp.activationPolicy() {
            case .regular: policy = "regular"
            case .accessory: policy = "accessory"
            default: policy = "prohibited"
            }
            record(["event": "policy", "policy": policy])
        }
    }

    func application(_ application: NSApplication, open urls: [URL]) {
        for url in urls { record(["event": "open", "path": url.path]) }
        // Documents can come before the window exists (when the app is opened with them).
        if let last = urls.last {
            document = last
            window?.representedURL = last
            window?.title = last.lastPathComponent
        }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }
}

let app = NSApplication.shared
let delegate = Probe()
app.delegate = delegate
app.run()
