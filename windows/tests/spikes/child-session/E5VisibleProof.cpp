#include "E5ViewerCapture.h"
#include "E5VisibleProof.h"

#include <wtsapi32.h>
#include <charconv>
#include <cstdio>
#include <cstdlib>
#include <cwchar>

namespace {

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

bool exact_fixture_process(const Fixture& fixture) {
    DWORD session = 0;
    FILETIME created{}, exit{}, kernel{}, user{};
    if (fixture.pid == 0 || fixture.created == 0 || GetProcessId(fixture.process) != fixture.pid ||
        WaitForSingleObject(fixture.process, 0) != WAIT_TIMEOUT ||
        !GetProcessTimes(fixture.process, &created, &exit, &kernel, &user) ||
        !ProcessIdToSessionId(fixture.pid, &session) || session != fixture.session)
        return false;
    const auto start = (static_cast<std::uint64_t>(created.dwHighDateTime) << 32) | created.dwLowDateTime;
    if (start != fixture.created) return false;

    wchar_t expected[32768]{}, observed[32768]{};
    constexpr wchar_t fixtureName[] = L"E5ChildPaintFixture.exe";
    const DWORD ownLength = GetModuleFileNameW(nullptr, expected, static_cast<DWORD>(std::size(expected)));
    if (ownLength == 0 || ownLength >= std::size(expected)) return false;
    wchar_t* basename = std::wcsrchr(expected, L'\\');
    if (!basename || static_cast<std::size_t>(basename + 1 - expected) + std::size(fixtureName) > std::size(expected))
        return false;
    std::wmemcpy(basename + 1, fixtureName, std::size(fixtureName));
    DWORD observedLength = static_cast<DWORD>(std::size(observed));
    return QueryFullProcessImageNameW(fixture.process, 0, observed, &observedLength) &&
           _wcsicmp(expected, observed) == 0 && exact_child(fixture);
}

class ViewerTransport final : public e5_proof::Transport {
public:
    ViewerTransport(e5_capture::Target target, e5_capture::Region region, Fixture fixture, HANDLE commands, HANDLE replies)
        : target_(target), region_(region), fixture_(fixture), commands_(commands), replies_(replies) {}

    std::uint64_t now() override { return GetTickCount64(); }
    void pause() override { Sleep(20); }

    bool startup_verified() override {
        RECT bounds{};
        DWORD thread = 0;
        return commands_ != replies_ && GetFileType(commands_) == FILE_TYPE_PIPE &&
               GetFileType(replies_) == FILE_TYPE_PIPE && exact_fixture_process(fixture_) &&
               e5_capture::within(target_.width, target_.height, region_) &&
               e5_capture::verify_process(target_) &&
               e5_capture::visible_region(target_, region_, bounds, thread);
    }

    bool send(char command) override {
        DWORD written = 0;
        return exact_fixture_process(fixture_) && WriteFile(commands_, &command, 1, &written, nullptr) && written == 1;
    }

    e5_proof::Progress acknowledgement(std::string_view expected) override {
        DWORD available = 0;
        if (!PeekNamedPipe(replies_, nullptr, 0, nullptr, &available, nullptr) ||
            WaitForSingleObject(fixture_.process, 0) != WAIT_TIMEOUT)
            return e5_proof::Progress::failed;
        while (available != 0) {
            --available;
            char value = 0;
            DWORD count = 0;
            if (!ReadFile(replies_, &value, 1, &count, nullptr) || count != 1)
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
        e5_capture::Frame frame{};
        if (WaitForSingleObject(fixture_.process, 0) != WAIT_TIMEOUT ||
            !e5_capture::capture_visible(target_, region_, frame))
            return false;
        capturedAt = frame.capturedAt;
        colors = frame.samples;
        return true;
    }

    e5_proof::Progress join() override {
        const DWORD status = WaitForSingleObject(fixture_.process, 0);
        if (status == WAIT_TIMEOUT) return e5_proof::Progress::pending;
        DWORD exitCode = 0, unread = 0;
        const BOOL replyOpen = PeekNamedPipe(replies_, nullptr, 0, nullptr, &unread, nullptr);
        const bool replyClean = replyOpen ? unread == 0 : GetLastError() == ERROR_BROKEN_PIPE;
        return status == WAIT_OBJECT_0 && GetExitCodeProcess(fixture_.process, &exitCode) &&
               exitCode == 0 && replyClean && exact_child(fixture_)
            ? e5_proof::Progress::verified : e5_proof::Progress::failed;
    }

    void close_commands() override { CloseHandle(commands_); }

private:
    const e5_capture::Target target_;
    const e5_capture::Region region_;
    const Fixture fixture_;
    const HANDLE commands_, replies_;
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

} // namespace

int main(int argc, char** argv) {
    e5_capture::Target target{};
    e5_capture::Region region{};
    Fixture fixture{};
    std::uintptr_t viewerProcess = 0, viewerWindow = 0, fixtureProcess = 0, commands = 0, replies = 0;
    if (argc != 20 || !parse(argv[1], viewerProcess) || !parse(argv[2], target.pid) ||
        !parse(argv[3], target.created) || !parse(argv[4], viewerWindow) || !parse(argv[5], target.windowThread) ||
        !parse(argv[6], target.width) || !parse(argv[7], target.height) ||
        !parse(argv[8], region.left) || !parse(argv[9], region.top) ||
        !parse(argv[10], region.width) || !parse(argv[11], region.height) ||
        !parse(argv[12], fixtureProcess) || !parse(argv[13], fixture.pid) || !parse(argv[14], fixture.created) ||
        !parse(argv[15], fixture.session) || !parse(argv[16], fixture.logon) ||
        !parse(argv[17], commands) || !parse(argv[18], replies) ||
        viewerProcess == 0 || viewerWindow == 0 || target.windowThread == 0 || fixtureProcess == 0 ||
        commands == 0 || replies == 0 || !SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2))
        return EXIT_FAILURE;
    target.process = reinterpret_cast<HANDLE>(viewerProcess);
    target.window = reinterpret_cast<HWND>(viewerWindow);
    fixture.process = reinterpret_cast<HANDLE>(fixtureProcess);
    ViewerTransport transport(target, region, fixture, reinterpret_cast<HANDLE>(commands), reinterpret_cast<HANDLE>(replies));
    e5_proof::Runner runner;
    const auto result = runner.run(transport, argv[19]);
    std::printf("{\"event\":\"visible_frame_proof\",\"result\":\"%s\"}\n", result_name(result));
    return result == e5_proof::Result::captured ? EXIT_SUCCESS : EXIT_FAILURE;
}
