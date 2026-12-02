#include "common.h"

static ULONGLONG started;
static bool timedOut;

static LRESULT CALLBACK windowProcedure(HWND window, UINT message, WPARAM wparam, LPARAM lparam) {
    switch (message) {
    case WM_PAINT: {
        PAINTSTRUCT paint{};
        const auto dc = BeginPaint(window, &paint);
        RECT area{};
        GetClientRect(window, &area);
        DrawTextW(dc, L"Backstage test key sink\nUse fixture test keys only.", -1, &area,
                  DT_CENTER | DT_WORDBREAK);
        EndPaint(window, &paint);
        return 0;
    }
    case WM_KEYDOWN:
    case WM_SYSKEYDOWN:
    case WM_KEYUP:
    case WM_SYSKEYUP:
        if (GetForegroundWindow() == window && GetFocus() == window) {
            const bool down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
            const auto metadata = static_cast<unsigned long>(lparam);
            std::printf("{\"event\":\"key\",\"elapsed_ms\":%llu,\"down\":%s,"
                        "\"vk\":%u,\"scan\":%lu,\"repeat\":%lu,\"extended\":%s}\n",
                        elapsed(started), down ? "true" : "false", static_cast<unsigned>(wparam),
                        (metadata >> 16) & 0xff, metadata & 0xffff,
                        (metadata & 0x1000000) ? "true" : "false");
            std::fflush(stdout);
        }
        return 0;
    case WM_TIMER:
        timedOut = true;
        DestroyWindow(window);
        return 0;
    case WM_DESTROY:
        PostQuitMessage(0);
        return 0;
    default:
        return DefWindowProcW(window, message, wparam, lparam);
    }
}

int wmain(int argc, wchar_t** argv) {
    try {
        if (argc != 2) {
            throw std::runtime_error("usage: keys SECONDS");
        }
        const auto duration = number(argv[1], 1, 600) * 1000;
        const auto instance = GetModuleHandleW(nullptr);
        WNDCLASSW cls{};
        cls.lpfnWndProc = windowProcedure;
        cls.hInstance = instance;
        cls.hCursor = LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
        cls.hbrBackground = GetSysColorBrush(COLOR_WINDOW);
        cls.lpszClassName = L"BackstageTestKeySink";
        if (!RegisterClassW(&cls)) {
            throw std::runtime_error("RegisterClass failed");
        }
        const auto window = CreateWindowExW(0, cls.lpszClassName, L"Backstage test key sink",
            WS_OVERLAPPEDWINDOW, CW_USEDEFAULT, CW_USEDEFAULT, 400, 170,
            nullptr, nullptr, instance, nullptr);
        if (!window) {
            throw std::runtime_error("CreateWindowEx failed");
        }
        started = GetTickCount64();
        if (!SetTimer(window, 1, duration, nullptr)) {
            DestroyWindow(window);
            throw std::runtime_error("SetTimer failed");
        }
        ShowWindow(window, SW_SHOWNOACTIVATE);
        std::printf("{\"event\":\"ready\",\"window\":\"%p\"}\n", static_cast<void*>(window));
        std::fflush(stdout);

        MSG message{};
        BOOL status;
        while ((status = GetMessageW(&message, nullptr, 0, 0)) > 0) {
            DispatchMessageW(&message);
        }
        if (status < 0 || !timedOut) {
            throw std::runtime_error("key sink closed before the recording interval ended");
        }
        std::puts("{\"event\":\"done\"}");
        return 0;
    } catch (const std::exception& error) {
        std::fprintf(stderr, "key sink: %s\n", error.what());
        return 1;
    }
}
