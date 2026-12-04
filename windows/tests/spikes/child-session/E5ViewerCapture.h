#pragma once

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#include <dwmapi.h>

#include "E5ViewerCaptureGeometry.h"

namespace e5_capture {

struct Target {
    HANDLE process;
    DWORD pid;
    std::uint64_t created;
    HWND window;
    int width;
    int height;
    DWORD windowThread = 0;
};

struct Frame {
    std::uint64_t capturedAt;
    e5_paint::Samples samples;
};

inline bool verify_process(const Target& target) {
    FILETIME created{}, exit{}, kernel{}, user{};
    DWORD ownSession = 0, viewerSession = 0;
    if (target.pid == 0 || target.created == 0 || GetProcessId(target.process) != target.pid ||
        WaitForSingleObject(target.process, 0) != WAIT_TIMEOUT ||
        !GetProcessTimes(target.process, &created, &exit, &kernel, &user) ||
        !ProcessIdToSessionId(GetCurrentProcessId(), &ownSession) ||
        !ProcessIdToSessionId(target.pid, &viewerSession) || ownSession == 0 ||
        viewerSession != ownSession || ownSession != WTSGetActiveConsoleSessionId())
        return false;
    return (static_cast<std::uint64_t>(created.dwHighDateTime) << 32 | created.dwLowDateTime) == target.created;
}

enum class VisibleRegionStatus {
    verified, control, root, client_dimensions, client_mapping, monitor_bounds, sample_hit
};

inline VisibleRegionStatus check_visible_region(const Target& target, Region region, RECT& screen, DWORD& thread) {
    DWORD owner = 0;
    thread = GetWindowThreadProcessId(target.window, &owner);
    if (thread == 0 || (target.windowThread != 0 && thread != target.windowThread) ||
        owner != target.pid || !IsWindowVisible(target.window))
        return VisibleRegionStatus::control;
    const HWND root = GetAncestor(target.window, GA_ROOT);
    DWORD rootOwner = 0, cloak = 0;
    if (!root || !GetWindowThreadProcessId(root, &rootOwner) || rootOwner != target.pid || IsIconic(root) ||
        FAILED(DwmGetWindowAttribute(root, DWMWA_CLOAKED, &cloak, sizeof(cloak))) || cloak != 0)
        return VisibleRegionStatus::root;

    RECT client{};
    if (!GetClientRect(target.window, &client) || client.right != target.width || client.bottom != target.height)
        return VisibleRegionStatus::client_dimensions;
    POINT origin{region.left, region.top}, end{region.left + region.width, region.top + region.height};
    if (!ClientToScreen(target.window, &origin) || !ClientToScreen(target.window, &end) ||
        static_cast<std::int64_t>(end.x) - origin.x != region.width ||
        static_cast<std::int64_t>(end.y) - origin.y != region.height)
        return VisibleRegionStatus::client_mapping;
    screen = {origin.x, origin.y, end.x, end.y};
    MONITORINFO monitor{};
    monitor.cbSize = sizeof(monitor);
    const auto display = MonitorFromRect(&screen, MONITOR_DEFAULTTONULL);
    if (!display || !GetMonitorInfoW(display, &monitor) ||
        screen.left < monitor.rcMonitor.left || screen.top < monitor.rcMonitor.top ||
        screen.right > monitor.rcMonitor.right || screen.bottom > monitor.rcMonitor.bottom)
        return VisibleRegionStatus::monitor_bounds;

    for (int y = 0; y < e5_paint::gridSide; ++y) {
        for (int x = 0; x < e5_paint::gridSide; ++x) {
            const HWND hit = WindowFromPoint({origin.x + tile_center(region.width, x),
                                             origin.y + tile_center(region.height, y)});
            DWORD hitPid = 0;
            if (!hit || !GetWindowThreadProcessId(hit, &hitPid) || hitPid != target.pid ||
                (hit != target.window && !IsChild(target.window, hit)))
                return VisibleRegionStatus::sample_hit;
        }
    }
    return VisibleRegionStatus::verified;
}

inline bool visible_region(const Target& target, Region region, RECT& screen, DWORD& thread) {
    return check_visible_region(target, region, screen, thread) == VisibleRegionStatus::verified;
}

inline bool capture_visible(const Target& target, Region region, Frame& frame) {
    RECT before{}, after{};
    DWORD threadBefore = 0, threadAfter = 0;
    if (!AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) ||
        !within(target.width, target.height, region) || !verify_process(target) ||
        !visible_region(target, region, before, threadBefore))
        return false;

    const HDC screen = GetDC(nullptr);
    if (!screen) return false;
    const HDC memory = CreateCompatibleDC(screen);
    BITMAPINFO bitmap{};
    bitmap.bmiHeader.biSize = sizeof(bitmap.bmiHeader);
    bitmap.bmiHeader.biWidth = region.width;
    bitmap.bmiHeader.biHeight = -region.height;
    bitmap.bmiHeader.biPlanes = 1;
    bitmap.bmiHeader.biBitCount = 32;
    bitmap.bmiHeader.biCompression = BI_RGB;
    void* pixels = nullptr;
    const HBITMAP dib = memory ? CreateDIBSection(memory, &bitmap, DIB_RGB_COLORS, &pixels, nullptr, 0) : nullptr;
    const HGDIOBJ previous = dib ? SelectObject(memory, dib) : nullptr;
    Frame sample{};
    sample.capturedAt = GetTickCount64();
    bool captured = previous && previous != HGDI_ERROR && pixels &&
                    BitBlt(memory, 0, 0, region.width, region.height, screen, before.left, before.top,
                           SRCCOPY | CAPTUREBLT | NOMIRRORBITMAP) && GdiFlush();
    if (captured) {
        const auto* bgra = static_cast<const std::uint8_t*>(pixels);
        for (int y = 0; y < e5_paint::gridSide; ++y) {
            for (int x = 0; x < e5_paint::gridSide; ++x) {
                const int index = 4 * (tile_center(region.height, y) * region.width + tile_center(region.width, x));
                sample.samples[static_cast<std::size_t>(y * e5_paint::gridSide + x)] =
                    {bgra[index + 2], bgra[index + 1], bgra[index]};
            }
        }
    }
    if (previous && previous != HGDI_ERROR) captured = SelectObject(memory, previous) == dib && captured;
    if (memory) captured = DeleteDC(memory) && captured;
    if (dib) captured = DeleteObject(dib) && captured;
    captured = ReleaseDC(nullptr, screen) == 1 && captured;
    if (!captured || !verify_process(target) || !visible_region(target, region, after, threadAfter) ||
        threadBefore != threadAfter || !EqualRect(&before, &after))
        return false;
    frame = sample;
    return true;
}

}  // namespace e5_capture
