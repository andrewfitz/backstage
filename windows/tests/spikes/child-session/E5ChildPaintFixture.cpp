#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <wtsapi32.h>

#include <charconv>
#include <cstdio>
#include <cstdlib>
#include <cwchar>

#include "E5ChildPaintProtocol.h"
#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
#include <iterator>
#include "E5ChildInvitation.h"
#include "LimitedViewerChannel.h"
#endif

namespace {

constexpr wchar_t windowClass[] = L"BackstageE5ChildPaint";
constexpr int origin = 64;
constexpr int extent = 320;
#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
HANDLE rendezvousOutput = nullptr;
#endif

struct Paint {
    e5_paint::Samples colors{};
    bool succeeded = false;
};

template <typename Integer>
bool parse_positive(std::string_view text, Integer& number) {
    const char* const end = text.data() + text.size();
    const auto parsed = std::from_chars(text.data(), end, number);
    return parsed.ec == std::errc{} && parsed.ptr == end && number > 0;
}

bool at_child_desktop(DWORD expectedSession, LONGLONG expectedLogon) {
    DWORD actualSession = 0;
    const DWORD console = WTSGetActiveConsoleSessionId();
    if (!ProcessIdToSessionId(GetCurrentProcessId(), &actualSession) || actualSession != expectedSession ||
        console == 0 || console == static_cast<DWORD>(-1) || actualSession == 0 || actualSession == console)
        return false;

    wchar_t station[32], desktop[32];
    if (!GetUserObjectInformationW(GetProcessWindowStation(), UOI_NAME, station, sizeof(station), nullptr) ||
        !GetUserObjectInformationW(GetThreadDesktop(GetCurrentThreadId()), UOI_NAME, desktop, sizeof(desktop), nullptr) ||
        _wcsicmp(station, L"WinSta0") != 0 || _wcsicmp(desktop, L"Default") != 0)
        return false;

    LPWSTR buffer = nullptr;
    DWORD bytes = 0;
    if (!WTSQuerySessionInformationW(WTS_CURRENT_SERVER_HANDLE, actualSession, WTSSessionInfo, &buffer, &bytes))
        return false;
    const auto* info = reinterpret_cast<const WTSINFOW*>(buffer);
    const bool matches = bytes >= sizeof(*info) && info && info->SessionId == actualSession &&
                         info->State == WTSActive && info->LogonTime.QuadPart == expectedLogon;
    WTSFreeMemory(buffer);
    return matches;
}

LRESULT CALLBACK window_proc(HWND window, UINT message, WPARAM wParam, LPARAM lParam) {
    if (message == WM_NCCREATE) {
        const auto* creation = reinterpret_cast<const CREATESTRUCTW*>(lParam);
        SetWindowLongPtrW(window, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(creation->lpCreateParams));
    }
    if (message == WM_PAINT) {
        auto* paint = reinterpret_cast<Paint*>(GetWindowLongPtrW(window, GWLP_USERDATA));
        PAINTSTRUCT request{};
        const HDC dc = BeginPaint(window, &request);
        RECT client{};
        bool succeeded = paint && dc && GetClientRect(window, &client) &&
                         client.right == extent && client.bottom == extent;
        constexpr int tile = extent / e5_paint::gridSide;
        if (succeeded) {
            for (int y = 0; y < e5_paint::gridSide; ++y) {
                for (int x = 0; x < e5_paint::gridSide; ++x) {
                    const auto color = paint->colors[static_cast<size_t>(y * e5_paint::gridSide + x)];
                    const RECT rect{x * tile, y * tile, (x + 1) * tile, (y + 1) * tile};
                    const HBRUSH brush = CreateSolidBrush(RGB(color.red, color.green, color.blue));
                    if (!brush || !FillRect(dc, &rect, brush)) succeeded = false;
                    if (brush) DeleteObject(brush);
                }
            }
        }
        EndPaint(window, &request);
        if (paint) paint->succeeded = succeeded && GdiFlush();
        return 0;
    }
    return DefWindowProcW(window, message, wParam, lParam);
}

bool report(const char* marker) {
#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
    if (rendezvousOutput) {
        const auto length = static_cast<DWORD>(std::strlen(marker));
        DWORD written = 0;
        return WriteFile(rendezvousOutput, marker, length, &written, nullptr) && written == length;
    }
#endif
    return std::fputs(marker, stdout) >= 0 && std::fflush(stdout) == 0;
}

bool receive(HANDLE input, ULONGLONG deadline, char expected) {
    while (GetTickCount64() < deadline) {
        MSG message{};
        for (int count = 0; count < 16 && PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE); ++count) {
            if (message.message == WM_QUIT) return false;
            DispatchMessageW(&message);
        }
        DWORD available = 0;
        if (!PeekNamedPipe(input, nullptr, 0, nullptr, &available, nullptr)) return false;
        if (available != 0) {
            char received = 0;
            DWORD count = 0;
            return ReadFile(input, &received, 1, &count, nullptr) && count == 1 && received == expected &&
                   GetTickCount64() < deadline;
        }
        MsgWaitForMultipleObjectsEx(0, nullptr, 25, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    }
    return false;
}


#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
std::uint64_t file_time(const FILETIME& time) {
    return (static_cast<std::uint64_t>(time.dwHighDateTime) << 32) | time.dwLowDateTime;
}

std::uint64_t utc_ticks() {
    FILETIME value{};
    GetSystemTimeAsFileTime(&value);
    return file_time(value);
}

bool authenticated_parent(HANDLE pipe, HANDLE parent, const std::wstring& kit, const e5_invitation::Invitation& record) {
    ULONG serverPid = 0, serverSession = 0;
    const DWORD console = WTSGetActiveConsoleSessionId();
    if (console == 0 || console == static_cast<DWORD>(-1) || console == record.childSession ||
        !GetNamedPipeServerProcessId(pipe, &serverPid) || serverPid != record.parentPid ||
        !GetNamedPipeServerSessionId(pipe, &serverSession) || serverSession != console ||
        GetProcessId(parent) != serverPid || WaitForSingleObject(parent, 0) != WAIT_TIMEOUT)
        return false;

    FILETIME created{}, exit{}, kernel{}, user{};
    if (!GetProcessTimes(parent, &created, &exit, &kernel, &user) || file_time(created) != record.parentCreated)
        return false;
    wchar_t image[MAX_PATH]{};
    DWORD length = static_cast<DWORD>(std::size(image));
    if (!QueryFullProcessImageNameW(parent, 0, image, &length) ||
        _wcsicmp(image, (kit + L"\\ChildSessionProbe.exe").c_str()) != 0)
        return false;

    limited_viewer::Handle selfToken, parentToken;
    std::vector<BYTE> selfUser, parentUser;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &selfToken.value) ||
        !OpenProcessToken(parent, TOKEN_QUERY, &parentToken.value) ||
        !limited_viewer::check_token(selfToken.value, SECURITY_MANDATORY_MEDIUM_RID, false, selfUser) ||
        !limited_viewer::check_token(parentToken.value, SECURITY_MANDATORY_HIGH_RID, true, parentUser))
        return false;
    return EqualSid(reinterpret_cast<const TOKEN_USER*>(selfUser.data())->User.Sid,
                    reinterpret_cast<const TOKEN_USER*>(parentUser.data())->User.Sid) != FALSE;
}

bool accept_invitation(const char* runId, const char* nonce, limited_viewer::Handle& pipe,
                       DWORD& session, LONGLONG& logon) {
    if (!e5_paint::valid_nonce(runId) || !e5_paint::valid_nonce(nonce)) return false;
    wchar_t self[MAX_PATH]{};
    const DWORD length = GetModuleFileNameW(nullptr, self, static_cast<DWORD>(std::size(self)));
    if (length == 0 || length >= std::size(self)) return false;
    wchar_t* basename = std::wcsrchr(self, L'\\');
    if (!basename || _wcsicmp(basename + 1, L"E5ChildPaintFixture.exe") != 0) return false;
    const std::wstring kit(self, basename);
    const std::wstring run(runId, runId + 32);
    const std::wstring challenge(nonce, nonce + 32);
    const std::wstring path = kit + L"\\Recovery\\" + run + L"\\paint-pending.txt";
    e5_invitation::Invitation record{};
    {
        limited_viewer::Handle file;
        file.value = CreateFileW(path.c_str(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_DELETE, nullptr,
                                 OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
        LARGE_INTEGER size{};
        BY_HANDLE_FILE_INFORMATION info{};
        char bytes[e5_invitation::maxWireBytes];
        DWORD read = 0;
        if (file.value == INVALID_HANDLE_VALUE || !GetFileInformationByHandle(file.value, &info) ||
            (info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)) != 0 ||
            !GetFileSizeEx(file.value, &size) || size.QuadPart <= 0 ||
            size.QuadPart > static_cast<LONGLONG>(sizeof(bytes)) ||
            !ReadFile(file.value, bytes, static_cast<DWORD>(size.QuadPart), &read, nullptr) ||
            read != static_cast<DWORD>(size.QuadPart) ||
            !e5_invitation::parse(std::string_view(bytes, read), runId, nonce, record))
            return false;
    }
    session = record.childSession;
    logon = static_cast<LONGLONG>(record.childLogon);
    const auto now = utc_ticks();
    if (!e5_invitation::live(record, now) || !at_child_desktop(session, logon)) return false;
    const auto deadline = GetTickCount64() + (record.expires - now) / 10000;
    const std::wstring pipeName = L"\\\\.\\pipe\\Backstage.E5.ChildPaint." + run + L"." + challenge;
    pipe.value = CreateFileW(pipeName.c_str(), GENERIC_READ | FILE_WRITE_DATA, 0, nullptr, OPEN_EXISTING,
                             SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, nullptr);
    if (pipe.value == INVALID_HANDLE_VALUE) return false;
    limited_viewer::Handle parent;
    parent.value = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, record.parentPid);
    if (!parent.value || !authenticated_parent(pipe.value, parent.value, kit, record) ||
        !receive(pipe.value, deadline, 'G'))
        return false;
    return at_child_desktop(session, logon) && authenticated_parent(pipe.value, parent.value, kit, record) &&
           GetTickCount64() < deadline && e5_invitation::live(record, utc_ticks());
}
#endif

}  // namespace

int main(int argc, char** argv) {
    const auto deadline = GetTickCount64() + e5_paint::lifetimeMs;
    if (argc != 4 || !e5_paint::valid_nonce(argv[3])) return EXIT_FAILURE;
    DWORD expectedSession = 0;
    LONGLONG expectedLogon = 0;
#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
    limited_viewer::Handle rendezvous;
    const bool enrolled = std::strcmp(argv[1], "--rendezvous") == 0;
    if (enrolled) {
        if (!accept_invitation(argv[2], argv[3], rendezvous, expectedSession, expectedLogon)) return EXIT_FAILURE;
        rendezvousOutput = rendezvous.value;
    } else
#endif
    if (!parse_positive(argv[1], expectedSession) || !parse_positive(argv[2], expectedLogon) ||
        !at_child_desktop(expectedSession, expectedLogon))
        return EXIT_FAILURE;
    const HANDLE input =
#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
        enrolled ? rendezvous.value :
#endif
        GetStdHandle(STD_INPUT_HANDLE);
#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
    const HANDLE output = enrolled ? rendezvous.value : GetStdHandle(STD_OUTPUT_HANDLE);
    if (GetFileType(input) != FILE_TYPE_PIPE || GetFileType(output) != FILE_TYPE_PIPE)
#else
    if (GetFileType(input) != FILE_TYPE_PIPE || GetFileType(GetStdHandle(STD_OUTPUT_HANDLE)) != FILE_TYPE_PIPE)
#endif
        return EXIT_FAILURE;

    const HINSTANCE instance = GetModuleHandleW(nullptr);
    WNDCLASSW windowType{};
    windowType.lpfnWndProc = window_proc;
    windowType.hInstance = instance;
    windowType.lpszClassName = windowClass;
    if (!RegisterClassW(&windowType) || !report("ready\n") || !receive(input, deadline, 'A') ||
        !at_child_desktop(expectedSession, expectedLogon))
        return EXIT_FAILURE;

    Paint paint{e5_paint::pattern(argv[3], false), false};
    const HWND window = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        windowClass, L"Backstage child paint fixture", WS_POPUP, origin, origin, extent, extent,
        nullptr, nullptr, instance, &paint);
    if (!window) return EXIT_FAILURE;

    const auto repaint = [&] {
        paint.succeeded = false;
        return RedrawWindow(window, nullptr, nullptr, RDW_INVALIDATE | RDW_UPDATENOW) && paint.succeeded;
    };
    ShowWindow(window, SW_SHOWNOACTIVATE);
    bool completed = repaint() && report("painted A\n") && receive(input, deadline, 'B') &&
                     at_child_desktop(expectedSession, expectedLogon);
    if (completed) {
        paint.colors = e5_paint::pattern(argv[3], true);
        completed = repaint() && report("painted B\n") && receive(input, deadline, 'Q') &&
                    at_child_desktop(expectedSession, expectedLogon);
    }
    completed = DestroyWindow(window) && completed;
    return completed && GetTickCount64() < deadline ? EXIT_SUCCESS : EXIT_FAILURE;
}
