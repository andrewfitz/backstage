#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <wtsapi32.h>

#include <charconv>
#include <cstdio>
#include <cstdlib>
#include <cwchar>

#include "E5ChildPaintProtocol.h"

namespace {

constexpr wchar_t windowClass[] = L"BackstageE5ChildPaint";
constexpr int origin = 64;
constexpr int extent = 320;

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

}  // namespace

int main(int argc, char** argv) {
    const auto deadline = GetTickCount64() + e5_paint::lifetimeMs;
    if (argc != 4 || !e5_paint::valid_nonce(argv[3])) return EXIT_FAILURE;
    DWORD expectedSession = 0;
    LONGLONG expectedLogon = 0;
    if (!parse_positive(argv[1], expectedSession) || !parse_positive(argv[2], expectedLogon) ||
        !at_child_desktop(expectedSession, expectedLogon))
        return EXIT_FAILURE;
    const HANDLE input = GetStdHandle(STD_INPUT_HANDLE);
    if (GetFileType(input) != FILE_TYPE_PIPE || GetFileType(GetStdHandle(STD_OUTPUT_HANDLE)) != FILE_TYPE_PIPE)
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
