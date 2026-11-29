// Opens an app the way Finder does (LaunchServices), for tests/autosend.sh: with a document,
// arguments and an environment variable, hidden and in the background so nothing shows on the
// user's screen.  autosend-open <App.app> <document> <PROBE_LOG>
import AppKit

let argv = CommandLine.arguments
guard argv.count == 4 else { FileHandle.standardError.write(Data("usage: autosend-open App.app document log\n".utf8)); exit(2) }
let config = NSWorkspace.OpenConfiguration()
config.activates = false
config.hides = true
config.addsToRecentItems = false
config.createsNewApplicationInstance = true
config.arguments = ["-probeFlag", "value with spaces"]
config.environment = ["PROBE_VAR": "42", "PROBE_LOG": argv[3]]
let done = DispatchSemaphore(value: 0)
var pid: pid_t = 0
var failure: Error?
NSWorkspace.shared.open([URL(fileURLWithPath: argv[2])], withApplicationAt: URL(fileURLWithPath: argv[1]), configuration: config) { app, error in
    pid = app?.processIdentifier ?? 0
    failure = error
    done.signal()
}
while done.wait(timeout: .now() + 0.05) == .timedOut { RunLoop.current.run(until: Date().addingTimeInterval(0.05)) }
if let failure { FileHandle.standardError.write(Data("\(failure)\n".utf8)); exit(1) }
print(pid)
