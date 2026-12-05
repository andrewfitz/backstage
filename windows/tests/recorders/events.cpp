#include "common.h"
#include "finish_input.h"
#include <optional>

static DWORD fixturePid;
static DWORD sinkPid;
static HWND sinkWindow;
static const wchar_t* runNonce;
static bool timestampFailed;
static HANDLE watchedFixture;
static HANDLE watchedSink;
static unsigned long long scopedFixtureBirth;
static unsigned long long scopedSinkBirth;

static void append_scoped_foreground(HWND window) {
    DWORD pid = 0;
    const auto thread = GetWindowThreadProcessId(window, &pid);
    const auto birth = pid == fixturePid ? scopedFixtureBirth : pid == sinkPid ? scopedSinkBirth : 0;
    std::printf(",\"foreground_window\":\"%p\",\"foreground_pid\":%lu,"
                "\"foreground_thread\":%lu,\"foreground_birth_100ns\":%llu",
                static_cast<void*>(window), pid, thread, birth);
}

// E7 uses a bound fixture and nonce without the E8 key sink.
static bool input_trial() {
    return runNonce && !sinkPid;
}

static void append_input_foreground(HWND window) {
    DWORD pid = 0;
    GetWindowThreadProcessId(window, &pid);
    std::printf(",\"foreground_window\":\"%p\",\"foreground_pid\":%lu",
                static_cast<void*>(window), pid);
}

static bool processes_alive() {
    return WaitForSingleObject(watchedFixture, 0) == WAIT_TIMEOUT &&
           WaitForSingleObject(watchedSink, 0) == WAIT_TIMEOUT;
}

static bool is_sink_window(HWND window, DWORD pid) {
    wchar_t name[sizeof(keySinkClass) / sizeof(wchar_t) + 1]{};
    return pid == sinkPid && window &&
           GetClassNameW(window, name, static_cast<int>(sizeof(name) / sizeof(wchar_t))) &&
           std::wcscmp(name, keySinkClass) == 0;
}

struct SinkSearch {
    HWND match = nullptr;
    bool ambiguous = false;
};

static BOOL CALLBACK find_sink(HWND window, LPARAM context) {
    auto& search = *reinterpret_cast<SinkSearch*>(context);
    DWORD pid = 0;
    GetWindowThreadProcessId(window, &pid);
    if (is_sink_window(window, pid)) {
        if (search.match) {
            search.ambiguous = true;
        }
        search.match = window;
    }
    return TRUE;
}

struct Foreground {
    bool fixture;
    bool sink;
};

static Foreground classify(HWND window) {
    DWORD pid = 0;
    GetWindowThreadProcessId(window, &pid);
    return {pid == fixturePid, sinkPid && pid == sinkPid && window == sinkWindow};
}

static void CALLBACK observe(HWINEVENTHOOK, DWORD event, HWND window, LONG object,
                             LONG child, DWORD eventThread, DWORD eventTime) {
    if (sinkPid && !processes_alive()) {
        return;
    }
    if (event == EVENT_SYSTEM_FOREGROUND) {
        const auto callbackQpc = input_trial() ? query_qpc() : 0;
        const auto callbackTick = input_trial() ? GetTickCount64() : 0;
        const auto age = static_cast<DWORD>(callbackTick) - eventTime;
        if (input_trial() && age > callbackTick) {
            timestampFailed = true;
            return;
        }
        const auto counter = sinkPid ? query_qpc() : 0;
        timestampFailed |= counter < 0 || callbackQpc < 0;
        const auto state = classify(window);
        if (sinkPid && !processes_alive()) {
            return;
        }
        std::printf("{\"event\":\"foreground\",\"fixture\":%s,\"tick32_ms\":%lu",
                    state.fixture ? "true" : "false", eventTime);
        if (sinkPid) {
            std::printf(",\"sink\":%s,\"qpc\":%lld,\"run_nonce\":\"%ls\"",
                        state.sink ? "true" : "false", counter, runNonce);
            append_scoped_foreground(window);
            if (state.fixture) {
                std::printf(",\"fixture_window\":\"%p\"", static_cast<void*>(window));
            }
        }
        if (input_trial()) {
            append_input_foreground(window);
            std::printf(",\"qpc\":%lld,\"callback_tick64_ms\":%llu,\"event_tick64_ms\":%llu,"
                        "\"event_thread_id\":%lu,\"run_nonce\":\"%ls\"",
                        callbackQpc, callbackTick, callbackTick - age, eventThread, runNonce);
        }
        std::puts("}");
        if (sinkPid) {
            std::fflush(stdout);
        }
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
        std::printf("{\"event\":\"%s\",\"window\":\"%p\",\"tick32_ms\":%lu",
                    kind, static_cast<void*>(window), eventTime);
        if (sinkPid) {
            std::printf(",\"run_nonce\":\"%ls\"", runNonce);
        }
        std::puts("}");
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

struct ProcessHandle {
    HANDLE handle = nullptr;

    ~ProcessHandle() {
        if (handle) {
            CloseHandle(handle);
        }
    }
};

struct ScopedRun {
    ProcessHandle fixture;
    ProcessHandle sink;
    const wchar_t* nonce;
    unsigned long long birth = 0;
    unsigned long long sinkBirth = 0;

    explicit ScopedRun(const wchar_t* runNonce) : nonce(runNonce) {
        if (!nonce) {
            return;
        }
        validate_nonce(nonce);
        fixture.handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, fixturePid);
        birth = process_birth(fixture.handle, "could not identify fixture process");
        if (sinkPid) {
            sink.handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, sinkPid);
            sinkBirth = process_birth(sink.handle, "could not identify key sink process");
            SinkSearch search;
            if (!EnumWindows(find_sink, reinterpret_cast<LPARAM>(&search)) || search.ambiguous || !search.match) {
                throw std::runtime_error("expected exactly one BackstageTestKeySink window for SINK_PID");
            }
            sinkWindow = search.match;
            watchedFixture = fixture.handle;
            watchedSink = sink.handle;
            scopedFixtureBirth = birth;
            scopedSinkBirth = sinkBirth;
        }
    }

    void verify_alive() const {
        if (nonce && WaitForSingleObject(fixture.handle, 0) != WAIT_TIMEOUT) {
            throw std::runtime_error("fixture process exited during recording");
        }
        if (sinkPid) {
            DWORD pid = 0;
            GetWindowThreadProcessId(sinkWindow, &pid);
            if (WaitForSingleObject(sink.handle, 0) != WAIT_TIMEOUT || !is_sink_window(sinkWindow, pid)) {
                throw std::runtime_error("key sink process or window exited during recording");
            }
        }
    }

    long long timestamp() const {
        if (!nonce) {
            return 0;
        }
        verify_alive();
        return ::timestamp();
    }

    void append(long long counter) const {
        if (nonce) {
            std::printf(",\"fixture_pid\":%lu,\"fixture_birth_100ns\":%llu,\"run_nonce\":\"%ls\",\"qpc\":%lld",
                        fixturePid, birth, nonce, counter);
        }
    }

    void append_sink(Foreground state) const {
        std::printf(",\"sink_pid\":%lu,\"sink_birth_100ns\":%llu,\"sink_window\":\"%p\",\"sink_foreground\":%s",
                    sinkPid, sinkBirth, static_cast<void*>(sinkWindow), state.sink ? "true" : "false");
    }
};

int wmain(int argc, wchar_t** argv) {
    try {
        const bool privateFinish = argc == 6 && std::wstring_view(argv[5]) == L"--finish-stdin";
        if (argc < 3 || (argc > 5 && !privateFinish)) {
            throw std::runtime_error("usage: events SECONDS FIXTURE_PID [RUN_NONCE [SINK_PID [--finish-stdin]]]");
        }
        const auto duration = number(argv[1], 1, privateFinish ? finishMaximumSeconds : 600) * 1000;
        fixturePid = number(argv[2], 1, MAXDWORD);
        runNonce = argc >= 4 ? argv[3] : nullptr;
        if (argc >= 5) {
            sinkPid = number(argv[4], 1, MAXDWORD);
            if (sinkPid == fixturePid) {
                throw std::runtime_error("fixture and key sink must be different processes");
            }
        }
        ScopedRun run(runNonce);
        std::optional<FinishInput> finish;
        if (privateFinish) {
            finish.emplace(runNonce);
        }
        EventHook windows(EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE, fixturePid);
        EventHook location(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, fixturePid);
        EventHook foreground(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, 0);

        CURSORINFO previous{};
        previous.cbSize = sizeof(previous);
        if (!GetCursorInfo(&previous)) {
            throw std::runtime_error("GetCursorInfo failed");
        }
        const auto initialWindow = GetForegroundWindow();
        const auto initialForeground = classify(initialWindow);
        const auto started = GetTickCount64();
        const auto ready = run.timestamp();
        std::printf("{\"event\":\"ready\",\"fixture_foreground\":%s",
                    initialForeground.fixture ? "true" : "false");
        run.append(ready);
        if (input_trial()) {
            std::printf(",\"tick64_ms\":%llu", started);
            append_input_foreground(initialWindow);
        }
        if (sinkPid) {
            run.append_sink(initialForeground);
            append_scoped_foreground(initialWindow);
        }
        std::puts("}");
        std::fflush(stdout);
        bool finishRequested = false;
        for (;;) {
            if (sinkPid) {
                run.verify_alive();
            }
            if (finish) {
                check_finish_deadline(started, duration);
                finishRequested |= finish->poll();
            }
            // Preserve the timer profile's established pre-drain bound.
            bool finished = !finish && elapsed(started) >= duration;
            auto observedThrough = finished ? run.timestamp() : 0;
            MSG message{};
            while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) {
                if (finish) {
                    check_finish_deadline(started, duration);
                    if (message.message == WM_QUIT) {
                        throw std::runtime_error("event recorder quit before private finish");
                    }
                }
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            if (finishRequested && finish_queue_idle(finishQuietMs)) {
                check_finish_deadline(started, duration);
                if (!PeekMessageW(&message, nullptr, 0, 0, PM_NOREMOVE)) {
                    // Every delivered callback above precedes the private done boundary.
                    finish->poll();
                    observedThrough = run.timestamp();
                    finished = true;
                }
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
                const auto finalWindow = GetForegroundWindow();
                const auto finalForeground = sinkPid ? classify(finalWindow) : Foreground{};
                run.verify_alive();
                if (timestampFailed) {
                    throw std::runtime_error("invalid foreground callback timestamp");
                }
                std::printf("{\"event\":\"done\"");
                run.append(observedThrough);
                if (input_trial()) {
                    std::printf(",\"tick64_ms\":%llu", GetTickCount64());
                    append_input_foreground(finalWindow);
                }
                if (sinkPid) {
                    std::printf(",\"fixture_foreground\":%s", finalForeground.fixture ? "true" : "false");
                    run.append_sink(finalForeground);
                    append_scoped_foreground(finalWindow);
                }
                std::puts("}");
                std::fflush(stdout);
                return 0;
            }
            if (finish) {
                if (!finishRequested) {
                    finish_queue_idle(finishPollMs);
                }
            } else {
                MsgWaitForMultipleObjects(0, nullptr, FALSE, 8, QS_ALLINPUT);
            }
        }
    } catch (const std::exception& error) {
        std::fprintf(stderr, "event recorder: %s\n", error.what());
        return 1;
    }
}
