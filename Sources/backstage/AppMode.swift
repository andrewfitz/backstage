import Foundation
import AppKit

// Backstage.app. When the CLI is the binary inside Backstage.app (run directly, or through a
// symlink such as the one Homebrew's cask puts in PATH), the daemon runs as the app: started by
// LaunchServices, so macOS holds Backstage.app responsible for it and its permissions
// (Accessibility, Screen Recording, System Audio Recording) are granted to Backstage, once.
//
// Commands then run in the daemon's process tree too, so they use the same grants instead of the
// terminal's or agent host's: the CLI sends its arguments to the daemon over a private socket
// (`exec.sock` in the home), and the daemon runs them as its own child process (`ExecServer`),
// streaming the output and exit status back. Measured: a child of an app launched by
// LaunchServices is credited with that app's Accessibility, event posting and Screen Recording
// grants. The CLI resolves what depends on its own process ancestry first (the session, the agent
// that ran it) and passes it along.
//
// Everything else (Homebrew's formula, a build directory, the test suites) runs as before.

enum AppMode {
    /// The Backstage.app holding this binary, if any.
    static let bundleURL: URL? = {
        guard let exe = Bundle.main.executableURL?.resolvingSymlinksInPath() ?? URL(string: "file://" + (Bundle.main.executablePath ?? "")) else { return nil }
        let macOS = exe.deletingLastPathComponent()
        let contents = macOS.deletingLastPathComponent()
        let bundle = contents.deletingLastPathComponent()
        guard macOS.lastPathComponent == "MacOS", contents.lastPathComponent == "Contents", bundle.pathExtension == "app" else { return nil }
        return bundle
    }()

    /// This process was started by the daemon (a command it runs, or one of its helpers): it runs
    /// the command itself.
    static var proxied: Bool { ProcessInfo.processInfo.environment["BACKSTAGE_PROXIED"] == "1" }

    /// Commands go to the app's daemon: the binary is in an app, and isn't the daemon's own child.
    /// BACKSTAGE_LOCAL=1 runs them here anyway (diagnostics).
    static var enabled: Bool { bundleURL != nil && !proxied && ProcessInfo.processInfo.environment["BACKSTAGE_LOCAL"] != "1" }

    static var socketPath: String { Paths.dir.appendingPathComponent("exec.sock").path }

    /// Commands that never go to the daemon: they need no permissions, start or stop it, or are
    /// the daemon's own internals.
    static func runsLocally(_ command: String) -> Bool {
        command.hasPrefix("__") || ["help", "--help", "-h", "version", "--version", "skill", "install", "uninstall", "hook",
                                    "settings", "start", "stop"].contains(command)
    }

    /// Launched from Finder, the Dock, a login item or `open`: no command, and launchd as the parent.
    static var launchedAsApp: Bool { bundleURL != nil && CommandLine.arguments.count == 1 && getppid() == 1 }

    /// Start the daemon by opening the app through LaunchServices, with this home's settings.
    static func openDaemon() throws {
        guard let bundle = bundleURL else { throw CLIError("not running from Backstage.app") }
        let config = NSWorkspace.OpenConfiguration()
        config.activates = false
        config.addsToRecentItems = false
        config.createsNewApplicationInstance = true
        config.arguments = ["__daemon"]
        config.environment = ProcessInfo.processInfo.environment.filter { $0.key.hasPrefix("BACKSTAGE_") && $0.key != "BACKSTAGE_PROXIED" }
        var failure: Error?
        let done = DispatchSemaphore(value: 0)
        NSWorkspace.shared.openApplication(at: bundle, configuration: config) { _, error in
            failure = error
            done.signal()
        }
        while done.wait(timeout: .now() + 0.05) == .timedOut { RunLoop.current.run(until: Date().addingTimeInterval(0.05)) }
        if let failure { throw CLIError("couldn't open \(bundle.path): \(failure.localizedDescription)") }
    }
}

// MARK: - client

enum ExecClient {
    /// Send this command to the daemon and relay its output and exit status. Starts the daemon
    /// (the app) if it isn't running.
    static func run(_ arguments: [String]) -> Never {
        do {
            _ = try ensureDaemon()
            let session = try Session.current()
            var env = ProcessInfo.processInfo.environment.filter { $0.key.hasPrefix("BACKSTAGE_") }
            env["BACKSTAGE_SESSION"] = session.id
            env["BACKSTAGE_SESSION_SOURCE"] = session.source
            if let agent = launchingAgent() { env["BACKSTAGE_PROXY_AGENT"] = "\(agent.name)\t\(agent.pid)" }
            let request: [String: Any] = ["argv": arguments, "env": env, "cwd": FileManager.default.currentDirectoryPath]
            let fd = try connect()
            defer { close(fd) }
            try ExecWire.send(fd, type: UInt8(ascii: "r"), payload: try JSONSerialization.data(withJSONObject: request))
            while let (type, payload) = try ExecWire.receive(fd) {
                switch type {
                case UInt8(ascii: "o"): FileHandle.standardOutput.write(payload)
                case UInt8(ascii: "e"): FileHandle.standardError.write(payload)
                case UInt8(ascii: "x"):
                    let status = payload.count >= 4 ? payload.withUnsafeBytes { $0.loadUnaligned(as: Int32.self) } : 1
                    exit(Int32(bigEndian: status))
                default: break
                }
            }
            throw CLIError("the backstage daemon closed the connection before the command finished; see \(Paths.log.path)")
        } catch {
            emit(["ok": false, "error": "\(error)"])
            exit(1)
        }
    }

    private static func connect() throws -> Int32 {
        let deadline = ProcessInfo.processInfo.systemUptime + 10
        while true {
            let fd = socket(AF_UNIX, SOCK_STREAM, 0)
            guard fd >= 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
            var address = sockaddr_un()
            address.sun_family = sa_family_t(AF_UNIX)
            let path = AppMode.socketPath
            guard path.utf8.count < MemoryLayout.size(ofValue: address.sun_path) else { close(fd); throw CLIError("socket path too long: \(path)") }
            withUnsafeMutableBytes(of: &address.sun_path) { buffer in
                path.utf8CString.withUnsafeBytes { buffer.copyMemory(from: UnsafeRawBufferPointer(rebasing: $0.prefix(buffer.count))) }
            }
            let ok = withUnsafePointer(to: &address) {
                $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { Darwin.connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) }
            }
            if ok == 0 { return fd }
            close(fd)
            guard ProcessInfo.processInfo.systemUptime < deadline else {
                throw CLIError("the backstage daemon isn't accepting commands (\(path)); see \(Paths.log.path)")
            }
            pump(0.1)
        }
    }
}

// MARK: - wire format: [type: 1 byte][length: 4 bytes, big-endian][payload]

enum ExecWire {
    static func send(_ fd: Int32, type: UInt8, payload: Data) throws {
        var header = Data([type])
        var length = UInt32(payload.count).bigEndian
        header.append(Data(bytes: &length, count: 4))
        try writeAll(fd, header + payload)
    }

    static func receive(_ fd: Int32) throws -> (UInt8, Data)? {
        guard let header = try readExactly(fd, 5) else { return nil }
        let length = header.dropFirst().withUnsafeBytes { UInt32(bigEndian: $0.loadUnaligned(as: UInt32.self)) }
        guard length <= 64 << 20 else { throw CLIError("oversized message from backstage (\(length) bytes)") }
        guard let payload = try readExactly(fd, Int(length)) else { return nil }
        return (header[header.startIndex], payload)
    }

    private static func writeAll(_ fd: Int32, _ data: Data) throws {
        try data.withUnsafeBytes { buffer in
            var offset = 0
            while offset < buffer.count {
                let n = write(fd, buffer.baseAddress! + offset, buffer.count - offset)
                if n < 0 { if errno == EINTR { continue }; throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
                offset += n
            }
        }
    }

    private static func readExactly(_ fd: Int32, _ count: Int) throws -> Data? {
        var data = Data(count: count)
        var offset = 0
        while offset < count {
            let n = data.withUnsafeMutableBytes { read(fd, $0.baseAddress! + offset, count - offset) }
            if n == 0 {
                if offset == 0 { return nil }
                throw CLIError("truncated message from backstage")
            }
            if n < 0 { if errno == EINTR { continue }; throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
            offset += n
        }
        return data
    }
}

// MARK: - server (in the daemon)

final class ExecServer {
    private let listener: Int32
    private let log: (String) -> Void

    /// Listen on the home's socket: only this user may connect (the socket has no group or other access, and each
    /// peer's user is checked).
    init(log: @escaping (String) -> Void) throws {
        self.log = log
        let path = AppMode.socketPath
        unlink(path)
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        guard path.utf8.count < MemoryLayout.size(ofValue: address.sun_path) else { close(fd); throw CLIError("socket path too long: \(path)") }
        withUnsafeMutableBytes(of: &address.sun_path) { buffer in
            path.utf8CString.withUnsafeBytes { buffer.copyMemory(from: UnsafeRawBufferPointer(rebasing: $0.prefix(buffer.count))) }
        }
        let old = umask(0o077)
        let bound = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) }
        }
        umask(old)
        guard bound == 0, listen(fd, 64) == 0 else {
            let e = errno
            close(fd)
            throw CLIError("couldn't listen on \(path): \(String(cString: strerror(e)))")
        }
        listener = fd
        let thread = Thread { [weak self] in self?.acceptLoop() }
        thread.name = "backstage exec server"
        thread.start()
    }

    func stop() {
        close(listener)
        unlink(AppMode.socketPath)
    }

    private func acceptLoop() {
        while true {
            let client = accept(listener, nil, nil)
            if client < 0 {
                if errno == EINTR || errno == ECONNABORTED { continue }
                return   // closed
            }
            var uid: uid_t = 0, gid: gid_t = 0
            guard getpeereid(client, &uid, &gid) == 0, uid == getuid() else { close(client); continue }
            let thread = Thread { [weak self] in self?.serve(client) }
            thread.name = "backstage exec"
            thread.start()
        }
    }

    /// Run one command as a child of the daemon, relaying its output; if the client goes away
    /// (a tool timeout, Ctrl-C), the command is ended too.
    private func serve(_ client: Int32) {
        defer { close(client) }
        guard let (type, payload) = try? ExecWire.receive(client), type == UInt8(ascii: "r"),
              let request = (try? JSONSerialization.jsonObject(with: payload)) as? [String: Any],
              let argv = request["argv"] as? [String], let first = argv.first, !AppMode.runsLocally(first),
              let clientEnv = request["env"] as? [String: String] else { return }
        let cwd = request["cwd"] as? String ?? NSHomeDirectory()
        guard let exe = Bundle.main.executablePath else { return }
        var env = ProcessInfo.processInfo.environment.filter { !$0.key.hasPrefix("BACKSTAGE_") && !$0.key.hasPrefix("DYLD_") }
        for (key, value) in clientEnv where key.hasPrefix("BACKSTAGE_") { env[key] = value }
        env["BACKSTAGE_PROXIED"] = "1"
        env["BACKSTAGE_HOME"] = Paths.dir.path   // the daemon's home, whatever the client said

        var outPipe: [Int32] = [0, 0], errPipe: [Int32] = [0, 0]
        guard pipe(&outPipe) == 0, pipe(&errPipe) == 0 else { return }
        var fa: posix_spawn_file_actions_t?
        posix_spawn_file_actions_init(&fa)
        defer { posix_spawn_file_actions_destroy(&fa) }
        posix_spawn_file_actions_addopen(&fa, 0, "/dev/null", O_RDONLY, 0)
        posix_spawn_file_actions_adddup2(&fa, outPipe[1], 1)
        posix_spawn_file_actions_adddup2(&fa, errPipe[1], 2)
        posix_spawn_file_actions_addchdir_np(&fa, FileManager.default.fileExists(atPath: cwd) ? cwd : NSHomeDirectory())
        var attr: posix_spawnattr_t?
        posix_spawnattr_init(&attr)
        defer { posix_spawnattr_destroy(&attr) }
        posix_spawnattr_setflags(&attr, Int16(POSIX_SPAWN_CLOEXEC_DEFAULT))
        let args: [UnsafeMutablePointer<CChar>?] = ([exe] + argv).map { strdup($0) } + [nil]
        let envp: [UnsafeMutablePointer<CChar>?] = env.map { strdup("\($0.key)=\($0.value)") } + [nil]
        defer { args.forEach { free($0) }; envp.forEach { free($0) } }
        var pid: pid_t = 0
        let spawned = posix_spawn(&pid, exe, &fa, &attr, args, envp)
        close(outPipe[1]); close(errPipe[1])
        guard spawned == 0 else {
            close(outPipe[0]); close(errPipe[0])
            try? ExecWire.send(client, type: UInt8(ascii: "e"), payload: Data("backstage: couldn't run the command: \(String(cString: strerror(spawned)))\n".utf8))
            var status = Int32(1).bigEndian
            try? ExecWire.send(client, type: UInt8(ascii: "x"), payload: Data(bytes: &status, count: 4))
            return
        }
        log("command: \(first) (pid \(pid))")
        // Relay both streams, and watch the client: it hanging up ends the command.
        let sendLock = NSLock()
        let group = DispatchGroup()
        for (fd, type) in [(outPipe[0], UInt8(ascii: "o")), (errPipe[0], UInt8(ascii: "e"))] {
            group.enter()
            Thread {
                var buffer = [UInt8](repeating: 0, count: 65536)
                while true {
                    let n = read(fd, &buffer, buffer.count)
                    if n < 0 && errno == EINTR { continue }
                    if n <= 0 { break }
                    sendLock.lock()
                    try? ExecWire.send(client, type: type, payload: Data(buffer[0..<n]))
                    sendLock.unlock()
                }
                close(fd)
                group.leave()
            }.start()
        }
        let watcher = Thread {
            var poller = pollfd(fd: client, events: Int16(POLLIN | POLLHUP), revents: 0)
            while true {
                let ready = poll(&poller, 1, 250)
                if processBirth(pid) == nil { return }
                if ready > 0, poller.revents & Int16(POLLHUP | POLLERR | POLLIN) != 0 {
                    var byte: UInt8 = 0
                    if recv(client, &byte, 1, MSG_PEEK | MSG_DONTWAIT) == 0 || poller.revents & Int16(POLLHUP | POLLERR) != 0 {
                        kill(pid, SIGTERM)
                        Thread.sleep(forTimeInterval: 3)
                        if processBirth(pid) != nil { kill(pid, SIGKILL) }
                        return
                    }
                }
            }
        }
        watcher.start()
        var status: Int32 = 0
        while waitpid(pid, &status, 0) < 0 && errno == EINTR {}
        group.wait()
        let code: Int32 = (status & 0x7f) == 0 ? (status >> 8) & 0xff : 128 + (status & 0x7f)
        var wire = code.bigEndian
        sendLock.lock()
        try? ExecWire.send(client, type: UInt8(ascii: "x"), payload: Data(bytes: &wire, count: 4))
        sendLock.unlock()
    }
}
