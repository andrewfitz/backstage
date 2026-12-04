#include "common.h"
#include "finish_input.h"
#include <optional>

static ULONGLONG started;
static bool timedOut;
static const wchar_t* runNonce;
static long long ended;
static bool timestampFailed;
static bool invalidStream;

static bool is_e8_key(WPARAM key) {
    switch (key) {
    case 'A':
    case 'S':
    case 'D':
    case 'F':
    case 'J':
    case 'K':
    case 'L':
        return true;
    default:
        return false;
    }
}

static void boundary(const char* event, HWND window, unsigned long long birth, long long counter) {
    std::printf("{\"event\":\"%s\",\"window\":\"%p\",\"run_nonce\":\"%ls\",\"qpc\":%lld,"
                "\"sink_pid\":%lu,\"sink_birth_100ns\":%llu}\n",
                event, static_cast<void*>(window), runNonce, counter, GetCurrentProcessId(), birth);
}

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
            if (runNonce && !is_e8_key(wparam)) {
                invalidStream = true;
                DestroyWindow(window);
                return 0;
            }
            const auto counter = runNonce ? query_qpc() : 0;
            timestampFailed |= counter < 0;
            const bool down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
            const auto metadata = static_cast<unsigned long>(lparam);
            std::printf("{\"event\":\"key\",\"elapsed_ms\":%llu,\"down\":%s,"
                        "\"vk\":%u,\"scan\":%lu,\"repeat\":%lu,\"extended\":%s,\"run_nonce\":\"%ls\"",
                        elapsed(started), down ? "true" : "false", static_cast<unsigned>(wparam),
                        (metadata >> 16) & 0xff, metadata & 0xffff,
                        (metadata & 0x1000000) ? "true" : "false", runNonce ? runNonce : L"");
            if (runNonce) {
                std::printf(",\"qpc\":%lld", counter);
            }
            std::puts("}");
            std::fflush(stdout);
        }
        return 0;
    case WM_TIMER:
        if (runNonce) {
            if (wparam != 1) {
                return 0;
            }
            ended = query_qpc();
            timestampFailed |= ended < 0;
        }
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

static void run_private_finish(FinishInput& finish, HWND window, unsigned long duration) {
    bool requested = false;
    for (;;) {
        check_finish_deadline(started, duration);
        requested |= finish.poll();
        MSG message{};
        while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) {
            check_finish_deadline(started, duration);
            if (message.message == WM_QUIT) {
                throw std::runtime_error("key sink quit before private finish");
            }
            DispatchMessageW(&message);
        }
        if (requested && finish_queue_idle(finishQuietMs)) {
            check_finish_deadline(started, duration);
            if (!PeekMessageW(&message, nullptr, 0, 0, PM_NOREMOVE)) {
                finish.poll();
                ended = timestamp();
                if (!DestroyWindow(window)) {
                    throw std::runtime_error("could not close the owned key sink after finish");
                }
                return;
            }
        } else if (!requested) {
            finish_queue_idle(finishPollMs);
        }
    }
}

int wmain(int argc, wchar_t** argv) {
    try {
        const bool privateFinish = argc == 4 && std::wstring_view(argv[3]) == L"--finish-stdin";
        if (argc != 2 && argc != 3 && !privateFinish) {
            throw std::runtime_error("usage: keys SECONDS [RUN_NONCE [--finish-stdin]]");
        }
        const auto duration = number(argv[1], 1, privateFinish ? finishMaximumSeconds : 600) * 1000;
        unsigned long long birth = 0;
        std::optional<FinishInput> finish;
        if (argc >= 3) {
            runNonce = argv[2];
            validate_nonce(runNonce);
            birth = process_birth(GetCurrentProcess(), "could not identify key sink process");
            if (privateFinish) {
                finish.emplace(runNonce);
            }
        }
        const auto instance = GetModuleHandleW(nullptr);
        WNDCLASSW cls{};
        cls.lpfnWndProc = windowProcedure;
        cls.hInstance = instance;
        cls.hCursor = LoadCursorW(nullptr, MAKEINTRESOURCEW(32512));
        cls.hbrBackground = GetSysColorBrush(COLOR_WINDOW);
        cls.lpszClassName = keySinkClass;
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
        if (!finish && !SetTimer(window, 1, duration, nullptr)) {
            DestroyWindow(window);
            throw std::runtime_error("SetTimer failed");
        }
        ShowWindow(window, SW_SHOWNOACTIVATE);
        if (runNonce) {
            boundary("ready", window, birth, timestamp());
        } else {
            std::printf("{\"event\":\"ready\",\"window\":\"%p\"}\n", static_cast<void*>(window));
        }
        std::fflush(stdout);

        if (finish) {
            run_private_finish(*finish, window, duration);
        } else {
            MSG message{};
            BOOL status;
            while ((status = GetMessageW(&message, nullptr, 0, 0)) > 0) {
                DispatchMessageW(&message);
            }
            if (!invalidStream && (status < 0 || !timedOut)) {
                throw std::runtime_error("key sink closed before the recording interval ended");
            }
        }
        if (invalidStream) {
            throw std::runtime_error("invalid key stream");
        }
        if (timestampFailed) {
            throw std::runtime_error("QueryPerformanceCounter failed");
        }
        if (runNonce) {
            boundary("done", window, birth, ended);
        } else {
            std::puts("{\"event\":\"done\"}");
        }
        return 0;
    } catch (const std::exception& error) {
        std::fprintf(stderr, "key sink: %s\n", error.what());
        return 1;
    }
}
