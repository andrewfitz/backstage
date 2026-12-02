#include "common.h"

#include <string_view>

static DWORD fixturePid;

static void CALLBACK observe(HWINEVENTHOOK, DWORD event, HWND window, LONG object,
                             LONG child, DWORD, DWORD eventTime) {
    if (event == EVENT_SYSTEM_FOREGROUND) {
        DWORD pid = 0;
        GetWindowThreadProcessId(window, &pid);
        std::printf("{\"event\":\"foreground\",\"fixture\":%s,\"tick32_ms\":%lu}\n",
                    pid == fixturePid ? "true" : "false", eventTime);
    } else if (object == OBJID_WINDOW && child == CHILDID_SELF && window) {
        // The hook is filtered to the fixture PID by Windows, including for destroy events.
        const char* kind = "window_move";
        if (event == EVENT_OBJECT_CREATE) {
            kind = "window_create";
        } else if (event == EVENT_OBJECT_DESTROY) {
            kind = "window_destroy";
        } else if (event == EVENT_OBJECT_SHOW) {
            kind = "window_show";
        } else if (event == EVENT_OBJECT_HIDE) {
            kind = "window_hide";
        }
        std::printf("{\"event\":\"%s\",\"window\":\"%p\",\"tick32_ms\":%lu}\n",
                    kind, static_cast<void*>(window), eventTime);
    }
    std::fflush(stdout);
}

struct EventHook {
    HWINEVENTHOOK handle;

    EventHook(DWORD first, DWORD last, DWORD pid)
        : handle(SetWinEventHook(first, last, nullptr, observe, pid, 0, WINEVENT_OUTOFCONTEXT)) {
        if (!handle) {
            throw std::runtime_error("SetWinEventHook failed");
        }
    }

    ~EventHook() {
        UnhookWinEvent(handle);
    }
};

struct FixtureProcess {
    HANDLE handle = nullptr;

    ~FixtureProcess() {
        if (handle) {
            CloseHandle(handle);
        }
    }
};

struct ScopedRun {
    FixtureProcess fixture;
    const wchar_t* nonce;
    unsigned long long birth = 0;

    explicit ScopedRun(const wchar_t* runNonce) : nonce(runNonce) {
        if (!nonce) {
            return;
        }
        const std::wstring_view value(nonce);
        if (value.size() != 32 || value.find_first_not_of(L"0123456789abcdef") != value.npos) {
            throw std::runtime_error("RUN_NONCE must be 32 lowercase hexadecimal digits");
        }
        fixture.handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, fixturePid);
        FILETIME creation{}, exit{}, kernel{}, user{};
        if (!fixture.handle || !GetProcessTimes(fixture.handle, &creation, &exit, &kernel, &user)) {
            throw std::runtime_error("could not identify fixture process");
        }
        birth = (static_cast<unsigned long long>(creation.dwHighDateTime) << 32)
              | creation.dwLowDateTime;
    }

    void verify_alive() const {
        if (nonce && WaitForSingleObject(fixture.handle, 0) != WAIT_TIMEOUT) {
            throw std::runtime_error("fixture process exited during recording");
        }
    }

    long long timestamp() const {
        if (!nonce) {
            return 0;
        }
        verify_alive();
        LARGE_INTEGER counter{};
        if (!QueryPerformanceCounter(&counter)) {
            throw std::runtime_error("QueryPerformanceCounter failed");
        }
        return counter.QuadPart;
    }

    void append(long long counter) const {
        if (nonce) {
            std::printf(",\"fixture_pid\":%lu,\"fixture_birth_100ns\":%llu,\"run_nonce\":\"%ls\",\"qpc\":%lld",
                        fixturePid, birth, nonce, counter);
        }
    }
};

int wmain(int argc, wchar_t** argv) {
    try {
        if (argc != 3 && argc != 4) {
            throw std::runtime_error("usage: events SECONDS FIXTURE_PID [RUN_NONCE]");
        }
        const auto duration = number(argv[1], 1, 600) * 1000;
        fixturePid = number(argv[2], 1, MAXDWORD);
        ScopedRun run(argc == 4 ? argv[3] : nullptr);
        EventHook windows(EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE, fixturePid);
        EventHook location(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, fixturePid);
        EventHook foreground(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, 0);

        CURSORINFO previous{};
        previous.cbSize = sizeof(previous);
        if (!GetCursorInfo(&previous)) {
            throw std::runtime_error("GetCursorInfo failed");
        }
        DWORD pid = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), &pid);
        const auto started = GetTickCount64();
        const auto ready = run.timestamp();
        std::printf("{\"event\":\"ready\",\"fixture_foreground\":%s",
                    pid == fixturePid ? "true" : "false");
        run.append(ready);
        std::puts("}");
        std::fflush(stdout);
        for (;;) {
            // Drain the event queue and sample the cursor after the final bound.
            const auto finished = elapsed(started) >= duration;
            const auto observedThrough = finished ? run.timestamp() : 0;
            MSG message{};
            while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            CURSORINFO current{};
            current.cbSize = sizeof(current);
            if (!GetCursorInfo(&current)) {
                throw std::runtime_error("GetCursorInfo failed");
            }
            const bool positionChanged = current.ptScreenPos.x != previous.ptScreenPos.x
                                      || current.ptScreenPos.y != previous.ptScreenPos.y;
            const bool shapeChanged = current.hCursor != previous.hCursor;
            const bool visibilityChanged = current.flags != previous.flags;
            if (positionChanged || shapeChanged || visibilityChanged) {
                std::printf("{\"event\":\"cursor\",\"elapsed_ms\":%llu,\"position_changed\":%s,"
                            "\"shape_changed\":%s,\"visibility_changed\":%s}\n", elapsed(started),
                            positionChanged ? "true" : "false", shapeChanged ? "true" : "false",
                            visibilityChanged ? "true" : "false");
                std::fflush(stdout);
                previous = current;
            }
            if (finished) {
                run.verify_alive();
                std::printf("{\"event\":\"done\"");
                run.append(observedThrough);
                std::puts("}");
                return 0;
            }
            MsgWaitForMultipleObjects(0, nullptr, FALSE, 8, QS_ALLINPUT);
        }
    } catch (const std::exception& error) {
        std::fprintf(stderr, "event recorder: %s\n", error.what());
        return 1;
    }
}
