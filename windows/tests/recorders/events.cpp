#include "common.h"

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

int wmain(int argc, wchar_t** argv) {
    try {
        if (argc != 3) {
            throw std::runtime_error("usage: events SECONDS FIXTURE_PID");
        }
        const auto duration = number(argv[1], 1, 600) * 1000;
        fixturePid = number(argv[2], 1, MAXDWORD);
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
        std::printf("{\"event\":\"ready\",\"fixture_foreground\":%s}\n",
                    pid == fixturePid ? "true" : "false");
        std::fflush(stdout);
        while (elapsed(started) < duration) {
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
            MsgWaitForMultipleObjects(0, nullptr, FALSE, 8, QS_ALLINPUT);
        }
        std::puts("{\"event\":\"done\"}");
        return 0;
    } catch (const std::exception& error) {
        std::fprintf(stderr, "event recorder: %s\n", error.what());
        return 1;
    }
}
