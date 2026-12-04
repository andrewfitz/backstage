#include "E5ViewerCapture.h"
#include "E5VisibleProof.h"
#include "E5ProofIo.h"

#include <wtsapi32.h>
#include <charconv>
#include <cstdio>
#include <cstdlib>
#include <cwchar>
#include <memory>
#include <new>

#ifdef BACKSTAGE_E5_CLOAK_PROOF
struct WgcRequest {
    std::uintptr_t process, control;
    std::uint64_t birth;
    std::uint32_t pid, thread;
    int clientWidth, clientHeight, left, top, width, height;
};
static_assert(sizeof(WgcRequest) == 56);
extern "C" std::uint32_t backstage_e5_wgc_target_ready(const WgcRequest* request);
extern "C" std::uint32_t backstage_e5_wgc_sample(const WgcRequest* request, std::array<std::uint8_t, 48>* samples);
#endif

namespace {

// Stable stage codes carried by the held process exit alongside startup_refused.
enum class StartupExit : int {
    verified = 0, challenge = 60, transport = 61, pipe_type = 62, fixture = 63, region = 64,
    viewer_process = 65, control = 66, root = 67, client_dimensions = 68, client_mapping = 69,
    monitor_bounds = 70, sample_hit = 71, wgc_target = 72, arguments = 73, dpi_context = 74,
    fixture_image = 75, child_logon = 76
};

struct Fixture {
    HANDLE process;
    DWORD pid;
    std::uint64_t created;
    DWORD session;
    LONGLONG logon;
};

bool exact_child(const Fixture& fixture) {
    const DWORD console = WTSGetActiveConsoleSessionId();
    if (console == 0 || console == static_cast<DWORD>(-1) || fixture.session == 0 || fixture.session == console ||
        fixture.logon <= 0)
        return false;
    LPWSTR data = nullptr;
    DWORD bytes = 0;
    if (!WTSQuerySessionInformationW(WTS_CURRENT_SERVER_HANDLE, fixture.session, WTSSessionInfo, &data, &bytes))
        return false;
    const auto* info = reinterpret_cast<const WTSINFOW*>(data);
    const bool exact = info && bytes >= sizeof(*info) && info->SessionId == fixture.session &&
                       info->State == WTSActive && info->LogonTime.QuadPart == fixture.logon;
    WTSFreeMemory(data);
    return exact;
}

StartupExit check_fixture(const Fixture& fixture) {
    DWORD session = 0;
    FILETIME created{}, exit{}, kernel{}, user{};
    if (fixture.pid == 0 || fixture.created == 0 || GetProcessId(fixture.process) != fixture.pid ||
        WaitForSingleObject(fixture.process, 0) != WAIT_TIMEOUT ||
        !GetProcessTimes(fixture.process, &created, &exit, &kernel, &user) ||
        !ProcessIdToSessionId(fixture.pid, &session) || session != fixture.session)
        return StartupExit::fixture;
    const auto start = (static_cast<std::uint64_t>(created.dwHighDateTime) << 32) | created.dwLowDateTime;
    if (start != fixture.created) return StartupExit::fixture;

    wchar_t expected[32768]{}, observed[32768]{};
    constexpr wchar_t fixtureName[] = L"E5ChildPaintFixture.exe";
    const DWORD ownLength = GetModuleFileNameW(nullptr, expected, static_cast<DWORD>(std::size(expected)));
    if (ownLength == 0 || ownLength >= std::size(expected)) return StartupExit::fixture_image;
    wchar_t* basename = std::wcsrchr(expected, L'\\');
    if (!basename || static_cast<std::size_t>(basename + 1 - expected) + std::size(fixtureName) > std::size(expected))
        return StartupExit::fixture_image;
    std::wmemcpy(basename + 1, fixtureName, std::size(fixtureName));
    DWORD observedLength = static_cast<DWORD>(std::size(observed));
    if (!QueryFullProcessImageNameW(fixture.process, 0, observed, &observedLength) ||
        _wcsicmp(expected, observed) != 0)
        return StartupExit::fixture_image;
    return exact_child(fixture) ? StartupExit::verified : StartupExit::child_logon;
}


struct ByteOperation {
    OVERLAPPED request{};
    HANDLE completed = nullptr;
    char value = 0;
    ~ByteOperation() { if (completed) CloseHandle(completed); }
};

bool duplex_byte(HANDLE pipe, HANDLE fixture, char& value, bool writing, ULONGLONG deadline) {
    if (GetTickCount64() >= deadline) return false;
    std::unique_ptr<ByteOperation> operation(new (std::nothrow) ByteOperation);
    if (!operation) return false;
    operation->completed = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    if (!operation->completed) return false;

    // The parent's overlapped pipe can still be associated with its I/O
    // completion port. The low bit selects our event and suppresses that port.
    operation->request.hEvent = reinterpret_cast<HANDLE>(reinterpret_cast<ULONG_PTR>(operation->completed) | 1u);
    if (writing) operation->value = value;
    const BOOL immediate = writing ? WriteFile(pipe, &operation->value, 1, nullptr, &operation->request)
                                   : ReadFile(pipe, &operation->value, 1, nullptr, &operation->request);
    if (!immediate) {
        if (GetLastError() != ERROR_IO_PENDING) return false;
        const HANDLE waitFor[]{operation->completed, fixture};
        constexpr DWORD ioWaitMs = 100;
        const auto now = GetTickCount64();
        const auto remaining = now < deadline ? deadline - now : 0;
        const DWORD waitMs = remaining < ioWaitMs ? static_cast<DWORD>(remaining) : ioWaitMs;
        const auto status = e5_proof::settle_pending(
            [&] { return WaitForMultipleObjects(2, waitFor, FALSE, waitMs) == WAIT_OBJECT_0; },
            [&] { CancelIoEx(pipe, &operation->request); },
            [&] { return WaitForSingleObject(operation->completed, ioWaitMs) == WAIT_OBJECT_0; });
        // The runner will exit on error. Until then, keep the buffer and event
        // valid if Windows has not confirmed that cancellation completed.
        if (status == e5_proof::IoSettlement::outstanding) operation.release();
        if (status != e5_proof::IoSettlement::completed) return false;
    }
    DWORD count = 0;
    if (!GetOverlappedResult(pipe, &operation->request, &count, FALSE) || count != 1 || GetTickCount64() >= deadline)
        return false;
    if (!writing) value = operation->value;
    return true;
}

class ViewerTransport final : public e5_proof::Transport {
public:
    ViewerTransport(e5_capture::Target target, e5_capture::Region region, Fixture fixture, HANDLE commands, HANDLE replies,
                    bool verifiedDuplex)
        : target_(target), region_(region), fixture_(fixture), commands_(commands), replies_(replies), duplex_(verifiedDuplex) {}

    std::uint64_t now() override { return GetTickCount64(); }
    void pause() override { Sleep(20); }

    bool startup_verified() override {
        startupExit_ = check_startup();
        return startupExit_ == StartupExit::verified;
    }

    StartupExit startup_exit() const { return startupExit_; }


    bool send(char command) override {
        DWORD written = 0;
        return check_fixture(fixture_) == StartupExit::verified && (duplex_ ? duplex_peer() && duplex_byte(commands_, fixture_.process, command, true, deadline_)
            : WriteFile(commands_, &command, 1, &written, nullptr) && written == 1);
    }

    e5_proof::Progress acknowledgement(std::string_view expected) override {
        DWORD available = 0;
        if ((duplex_ && !duplex_peer()) || !PeekNamedPipe(replies_, nullptr, 0, nullptr, &available, nullptr) ||
            WaitForSingleObject(fixture_.process, 0) != WAIT_TIMEOUT)
            return e5_proof::Progress::failed;
        while (available != 0) {
            --available;
            char value = 0;
            DWORD count = 0;
            const bool received = duplex_ ? duplex_byte(replies_, fixture_.process, value, false, deadline_)
                                          : ReadFile(replies_, &value, 1, &count, nullptr) && count == 1;
            if (!received)
                return e5_proof::Progress::failed;
            if (value == '\n') {
                const auto length = used_ != 0 && line_[used_ - 1] == '\r' ? used_ - 1 : used_;
                const bool correct = available == 0 && std::string_view(line_.data(), length) == expected;
                used_ = 0;
                return correct ? e5_proof::Progress::verified : e5_proof::Progress::failed;
            }
            if (used_ == line_.size()) return e5_proof::Progress::failed;
            line_[used_++] = value;
        }
        return e5_proof::Progress::pending;
    }

    bool sample(std::uint64_t& capturedAt, e5_paint::Samples& colors) override {
#ifdef BACKSTAGE_E5_CLOAK_PROOF
        if (!duplex_peer() || WaitForSingleObject(fixture_.process, 0) != WAIT_TIMEOUT)
            return false;
        const auto request = wgc_request();
        std::array<std::uint8_t, 48> samples{};
        capturedAt = GetTickCount64();
        wgcResult_ = backstage_e5_wgc_sample(&request, &samples);
        if (wgcResult_ != 1) return false;
        for (std::size_t i = 0; i < colors.size(); ++i)
            colors[i] = {samples[i * 3], samples[i * 3 + 1], samples[i * 3 + 2]};
        return true;
#else
        e5_capture::Frame frame{};
        if (WaitForSingleObject(fixture_.process, 0) != WAIT_TIMEOUT ||
            !e5_capture::capture_visible(target_, region_, frame))
            return false;
        capturedAt = frame.capturedAt;
        colors = frame.samples;
        return true;
#endif
    }

    e5_proof::Progress join() override {
        const DWORD status = WaitForSingleObject(fixture_.process, 0);
        if (status == WAIT_TIMEOUT) return e5_proof::Progress::pending;
        DWORD exitCode = 0, unread = 0;
        const BOOL replyOpen = PeekNamedPipe(replies_, nullptr, 0, nullptr, &unread, nullptr);
        const DWORD pipeError = replyOpen ? ERROR_SUCCESS : GetLastError();
        const bool replyClean = replyOpen ? unread == 0 :
            pipeError == ERROR_BROKEN_PIPE || (duplex_ && pipeError == ERROR_PIPE_NOT_CONNECTED);
        return status == WAIT_OBJECT_0 && GetExitCodeProcess(fixture_.process, &exitCode) &&
               exitCode == 0 && replyClean && exact_child(fixture_)
            ? e5_proof::Progress::verified : e5_proof::Progress::failed;
    }

    void close_commands() override { CloseHandle(commands_); }

#ifdef BACKSTAGE_E5_CLOAK_PROOF
    const char* wgc_error() const {
        switch (wgcResult_) {
        case 2: return "cloaked_wgc_target_unverified";
        case 3: return "cloaked_wgc_unavailable";
        case 4: return "cloaked_wgc_pixels_unverified";
        case 5: return "cloaked_wgc_no_readable_pixels";
        default: return "capture_unverified";
        }
    }
#endif

private:
    StartupExit startupExit_ = StartupExit::challenge;

    StartupExit check_startup() const {
        if (duplex_ ? !duplex_peer() : commands_ == replies_) return StartupExit::transport;
        if (GetFileType(commands_) != FILE_TYPE_PIPE || GetFileType(replies_) != FILE_TYPE_PIPE)
            return StartupExit::pipe_type;
        const auto fixtureStatus = check_fixture(fixture_);
        if (fixtureStatus != StartupExit::verified) return fixtureStatus;
#ifdef BACKSTAGE_E5_CLOAK_PROOF
        const auto request = wgc_request();
        return duplex_ && backstage_e5_wgc_target_ready(&request) == 1
            ? StartupExit::verified : StartupExit::wgc_target;
#else
        if (!e5_capture::within(target_.width, target_.height, region_)) return StartupExit::region;
        if (!e5_capture::verify_process(target_)) return StartupExit::viewer_process;
        RECT bounds{};
        DWORD thread = 0;
        using Status = e5_capture::VisibleRegionStatus;
        switch (e5_capture::check_visible_region(target_, region_, bounds, thread)) {
        case Status::verified: return StartupExit::verified;
        case Status::control: return StartupExit::control;
        case Status::root: return StartupExit::root;
        case Status::client_dimensions: return StartupExit::client_dimensions;
        case Status::client_mapping: return StartupExit::client_mapping;
        case Status::monitor_bounds: return StartupExit::monitor_bounds;
        case Status::sample_hit: return StartupExit::sample_hit;
        }
        return StartupExit::viewer_process;
#endif
    }
#ifdef BACKSTAGE_E5_CLOAK_PROOF
    std::uint32_t wgcResult_ = 0;
    WgcRequest wgc_request() const {
        return {reinterpret_cast<std::uintptr_t>(target_.process), reinterpret_cast<std::uintptr_t>(target_.window),
                target_.created, target_.pid, target_.windowThread, target_.width, target_.height,
                region_.left, region_.top, region_.width, region_.height};
    }
#endif
    bool duplex_peer() const {
        ULONG pid = 0, session = 0;
        return commands_ == replies_ && GetNamedPipeClientProcessId(commands_, &pid) && pid == fixture_.pid &&
               GetNamedPipeClientSessionId(commands_, &session) && session == fixture_.session;
    }

    const e5_capture::Target target_;
    const e5_capture::Region region_;
    const Fixture fixture_;
    const HANDLE commands_, replies_;
    const bool duplex_;
    const ULONGLONG deadline_ = GetTickCount64() + e5_paint::lifetimeMs;
    std::array<char, 10> line_{};
    std::size_t used_ = 0;
};

template <typename Integer>
bool parse(std::string_view text, Integer& out) {
    const char* end = text.data() + text.size();
    const auto parsed = std::from_chars(text.data(), end, out);
    return parsed.ec == std::errc{} && parsed.ptr == end;
}

const char* result_name(e5_proof::Result result) {
    switch (result) {
    case e5_proof::Result::captured: return "captured";
    case e5_proof::Result::refused: return "startup_refused";
    case e5_proof::Result::transport_failed: return "transport_failed";
    case e5_proof::Result::capture_failed: return "capture_unverified";
    case e5_proof::Result::expired: return "expired";
    case e5_proof::Result::join_failed: return "fixture_join_unverified";
    }
    return "unknown";
}

void report_result(const char* result) {
#ifdef BACKSTAGE_E5_CLOAK_PROOF
    constexpr char event[] = "cloaked_frame_proof";
#else
    constexpr char event[] = "visible_frame_proof";
#endif
    std::printf("{\"event\":\"%s\",\"result\":\"%s\"}\n", event, result);
}

int report_startup_refusal(StartupExit stage) {
    report_result(result_name(e5_proof::Result::refused));
    return static_cast<int>(stage);
}

} // namespace

int main(int argc, char** argv) {
    e5_capture::Target target{};
    e5_capture::Region region{};
    Fixture fixture{};
    std::uintptr_t viewerProcess = 0, viewerWindow = 0, fixtureProcess = 0, commands = 0, replies = 0;
#ifdef BACKSTAGE_E5_CLOAK_PROOF
    if (argc != 20 || std::string_view(argv[18]) != "--verified-duplex-cloaked")
        return report_startup_refusal(StartupExit::arguments);
    const bool duplex = true;
#else
    const bool duplex = argc == 20 && std::string_view(argv[18]) == "--verified-duplex";
#endif
    if (argc != 20 || !parse(argv[1], viewerProcess) || !parse(argv[2], target.pid) ||
        !parse(argv[3], target.created) || !parse(argv[4], viewerWindow) || !parse(argv[5], target.windowThread) ||
        !parse(argv[6], target.width) || !parse(argv[7], target.height) ||
        !parse(argv[8], region.left) || !parse(argv[9], region.top) ||
        !parse(argv[10], region.width) || !parse(argv[11], region.height) ||
        !parse(argv[12], fixtureProcess) || !parse(argv[13], fixture.pid) || !parse(argv[14], fixture.created) ||
        !parse(argv[15], fixture.session) || !parse(argv[16], fixture.logon) ||
        !parse(argv[17], commands) || (!duplex && !parse(argv[18], replies)) ||
        viewerProcess == 0 || viewerWindow == 0 || target.windowThread == 0 || fixtureProcess == 0 ||
        commands == 0 || (!duplex && replies == 0))
        return report_startup_refusal(StartupExit::arguments);
    if (!SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2))
        return report_startup_refusal(StartupExit::dpi_context);
    target.process = reinterpret_cast<HANDLE>(viewerProcess);
    target.window = reinterpret_cast<HWND>(viewerWindow);
    fixture.process = reinterpret_cast<HANDLE>(fixtureProcess);
    ViewerTransport transport(target, region, fixture, reinterpret_cast<HANDLE>(commands),
                              reinterpret_cast<HANDLE>(duplex ? commands : replies), duplex);
    e5_proof::Runner runner;
    const auto result = runner.run(transport, argv[19]);
    if (result == e5_proof::Result::refused) return report_startup_refusal(transport.startup_exit());
#ifdef BACKSTAGE_E5_CLOAK_PROOF
    report_result(result == e5_proof::Result::capture_failed ? transport.wgc_error() : result_name(result));
#else
    report_result(result_name(result));
#endif
    return result == e5_proof::Result::captured ? EXIT_SUCCESS : EXIT_FAILURE;
}
