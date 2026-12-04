#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <windows.h>
#include <dwmapi.h>
#include <initguid.h>
#include <oleacc.h>
#include <mmsystem.h>
#include <objbase.h>
#include <shellapi.h>
#include <uiautomation.h>

#include <array>
#include <cmath>
#include <cstdint>
#include <string>

#include "e11_render_tap.h"

namespace {
constexpr wchar_t mainClass[] = L"BackstageWin32Fixture";
constexpr wchar_t markerClass[] = L"BackstageWin32FixtureMarker";
constexpr wchar_t auxiliaryClass[] = L"BackstageWin32FixtureAuxiliary";
constexpr COLORREF pink = RGB(0xEA, 0x34, 0xB9);
constexpr COLORREF green = RGB(0x24, 0xC7, 0x8F);
constexpr UINT_PTR lateWindowTimer = 1;
constexpr UINT_PTR childExitTimer = 2;
constexpr UINT_PTR refreshTimer = 3;
constexpr RECT refreshTile{376, 18, 400, 42};
constexpr COLORREF refreshBlue = RGB(0x24, 0x5A, 0xDC);
constexpr COLORREF refreshAmber = RGB(0xC5, 0x8F, 0x19);
const std::array accessibleNameProperties{PROPID_ACC_NAME, Name_Property_GUID};

enum Control : int {
    Increment = 101, CounterValue, Text, Password, Items, OpenDialog, OpenSecondWindow,
    PlayTone, CloseDialog
};

struct Options {
    bool earlySplash = false;
    bool singleFrame = false;
    bool lateSecondWindow = false;
    bool childFixture = false;
    bool isChild = false;
    bool captureRefresh = false;
    bool measureAudio = false;
    bool productAudioTap = false;
    std::wstring tapEndpoint;
};

struct MainWindow {
    HWND marker = nullptr;
    HWND counter = nullptr;
    HWND second = nullptr;
    HWND dialog = nullptr;
    std::array<HWND, 3> namedControls{};
    IAccPropServices* accessibility = nullptr;
    unsigned count = 0;
    bool captureRefresh = false;
    bool refreshLit = false;
    bool measureAudio = false;
    bool productAudioTap = false;
    std::wstring tapEndpoint;
    E11RenderTap audioTap;
};

bool ParseOptions(Options& options) {
    int argc = 0;
    auto argv = CommandLineToArgvW(GetCommandLineW(), &argc);
    if (!argv) {
        return false;
    }
    bool valid = true;
    for (int i = 1; i < argc; ++i) {
        std::wstring argument(argv[i]);
        if (argument == L"--early-splash") {
            options.earlySplash = true;
        } else if (argument == L"--one-frame-flash" && argc == 2) {
            options.singleFrame = true;
        } else if (argument == L"--late-second-window") {
            options.lateSecondWindow = true;
        } else if (argument == L"--child-fixture") {
            options.childFixture = true;
        } else if (argument == L"--fixture-child" && argc == 2) {
            options.isChild = true;
        } else if (argument == L"--senses-wgc-refresh" && argc == 2) {
            options.captureRefresh = true;
        } else if (argument == L"--e11-audio" && argc == 2) {
            options.measureAudio = true;
        } else if ((argument == L"--e11-render-tap" || argument == L"--e11-product-render-tap")
                   && argc == 3 && argv[2][0]) {
            options.productAudioTap = argument == L"--e11-product-render-tap";
            options.tapEndpoint = argv[++i];
        } else {
            valid = false;
        }
    }
    LocalFree(argv);
    return valid;
}

bool LaunchChildFixture() {
    std::array<wchar_t, 32768> path{};
    const DWORD length = GetModuleFileNameW(nullptr, path.data(), static_cast<DWORD>(path.size()));
    if (length == 0 || length == path.size()) {
        return false;
    }

    std::wstring command = L"\"" + std::wstring(path.data(), length) + L"\" --fixture-child";
    STARTUPINFOW startup{};
    startup.cb = sizeof(startup);
    PROCESS_INFORMATION child{};
    if (!CreateProcessW(path.data(), command.data(), nullptr, nullptr, FALSE, 0,
                        nullptr, nullptr, &startup, &child)) {
        return false;
    }
    CloseHandle(child.hThread);
    CloseHandle(child.hProcess);
    return true;
}

bool PlayFixtureTone(DWORD playback) {
    constexpr unsigned sampleRate = 16000;
    constexpr unsigned frames = sampleRate / 5;
    constexpr unsigned pcmBytes = frames * 2;
    static const auto wave = [=] {
        std::array<unsigned char, 44 + pcmBytes> bytes{};
        auto write = [&](unsigned offset, unsigned value, unsigned size) {
            for (unsigned i = 0; i < size; ++i) {
                bytes[offset + i] = static_cast<unsigned char>(value >> (i * 8));
            }
        };
        write(0, 0x46464952, 4);  // RIFF
        write(4, 36 + pcmBytes, 4);
        write(8, 0x45564157, 4);  // WAVE
        write(12, 0x20746D66, 4); // fmt
        write(16, 16, 4);
        write(20, 1, 2);         // PCM
        write(22, 1, 2);         // mono
        write(24, sampleRate, 4);
        write(28, sampleRate * 2, 4);
        write(32, 2, 2);
        write(34, 16, 2);
        write(36, 0x61746164, 4); // data
        write(40, pcmBytes, 4);
        for (unsigned i = 0; i < frames; ++i) {
            const double phase = 2 * 3.141592653589793 * 440 * i / sampleRate;
            const auto sample = static_cast<std::int16_t>(3276 * std::sin(phase));
            write(44 + i * 2, static_cast<std::uint16_t>(sample), 2);
        }
        return bytes;
    }();

    return PlaySoundW(reinterpret_cast<LPCWSTR>(wave.data()), nullptr,
                      SND_MEMORY | playback | SND_NODEFAULT) != FALSE;
}

HWND CreateControl(HWND parent, const wchar_t* type, const wchar_t* caption,
                   DWORD style, int x, int y, int width, int height, int id = 0,
                   DWORD extendedStyle = 0) {
    HWND control = CreateWindowExW(extendedStyle, type, caption, WS_CHILD | WS_VISIBLE | style,
                                  x, y, width, height, parent,
                                  reinterpret_cast<HMENU>(static_cast<INT_PTR>(id)),
                                  GetModuleHandleW(nullptr), nullptr);
    if (control) {
        SendMessageW(control, WM_SETFONT, reinterpret_cast<WPARAM>(GetStockObject(DEFAULT_GUI_FONT)),
                     FALSE);
    }
    return control;
}

bool AddMainControls(HWND window, MainWindow& state) {
    state.marker = CreateControl(window, markerClass, L"", 0, 16, 16, 120, 56);
    const auto increment = CreateControl(window, L"BUTTON", L"Increment", WS_TABSTOP,
                                         152, 16, 108, 26, Increment);
    const auto counterLabel = CreateControl(window, L"STATIC", L"Counter", 0, 152, 51, 90, 19);
    state.counter = CreateControl(window, L"STATIC", L"Counter: 0", 0, 250, 51, 160, 19,
                                  CounterValue);
    const auto textLabel = CreateControl(window, L"STATIC", L"Text", 0, 16, 92, 100, 20);
    const auto text = CreateControl(window, L"EDIT", L"", WS_TABSTOP | ES_AUTOHSCROLL,
                                    16, 114, 384, 26, Text, WS_EX_CLIENTEDGE);
    const auto passwordLabel = CreateControl(window, L"STATIC", L"Password", 0, 16, 151, 100, 20);
    const auto password = CreateControl(window, L"EDIT", L"",
                                        WS_TABSTOP | ES_AUTOHSCROLL | ES_PASSWORD,
                                        16, 173, 384, 26, Password, WS_EX_CLIENTEDGE);
    const auto itemsLabel = CreateControl(window, L"STATIC", L"Items", 0, 16, 210, 100, 20);
    const auto items = CreateControl(window, L"LISTBOX", L"", WS_TABSTOP | LBS_NOTIFY,
                                     16, 232, 384, 76, Items, WS_EX_CLIENTEDGE);
    const auto openDialog = CreateControl(window, L"BUTTON", L"Open Dialog", WS_TABSTOP,
                                          16, 318, 104, 28, OpenDialog);
    const auto openSecondWindow = CreateControl(window, L"BUTTON", L"Open Second Window",
                                                WS_TABSTOP, 127, 318, 144, 28, OpenSecondWindow);
    const auto playTone = CreateControl(window, L"BUTTON", L"Play Tone", WS_TABSTOP,
                                        278, 318, 122, 28, PlayTone);
    if (!state.marker || !increment || !counterLabel || !state.counter || !textLabel || !text
        || !passwordLabel || !password || !itemsLabel || !items || !openDialog || !openSecondWindow
        || !playTone) {
        return false;
    }

    for (auto item : {L"Alpha", L"Beta", L"Gamma"}) {
        if (SendMessageW(items, LB_ADDSTRING, 0, reinterpret_cast<LPARAM>(item)) < 0) {
            return false;
        }
    }
    state.namedControls = {text, password, items};
    const std::array labels{L"Text", L"Password", L"Items"};
    for (size_t i = 0; i < labels.size(); ++i) {
        for (const auto& property : accessibleNameProperties) {
            if (FAILED(state.accessibility->SetHwndPropStr(state.namedControls[i], OBJID_CLIENT,
                                                            CHILDID_SELF, property, labels[i]))) {
                return false;
            }
        }
    }
    return true;
}

HMENU CreateFixtureMenu() {
    HMENU bar = CreateMenu();
    HMENU menu = CreatePopupMenu();
    if (!bar || !menu
        || !AppendMenuW(menu, MF_STRING, OpenDialog, L"Open Dialog")
        || !AppendMenuW(menu, MF_STRING, OpenSecondWindow, L"Open Second Window")
        || !AppendMenuW(menu, MF_STRING, PlayTone, L"Play Tone")
        || !AppendMenuW(bar, MF_POPUP, reinterpret_cast<UINT_PTR>(menu), L"Fixture")) {
        if (menu) {
            DestroyMenu(menu);
        }
        if (bar) {
            DestroyMenu(bar);
        }
        return nullptr;
    }
    return bar;
}

LRESULT CALLBACK MarkerProc(HWND window, UINT message, WPARAM wParam, LPARAM lParam) {
    if (message == WM_PAINT) {
        PAINTSTRUCT paint{};
        HDC dc = BeginPaint(window, &paint);
        const COLORREF color = GetWindowLongPtrW(window, GWLP_USERDATA) ? green : pink;
        HBRUSH brush = CreateSolidBrush(color);
        FillRect(dc, &paint.rcPaint, brush);
        DeleteObject(brush);
        EndPaint(window, &paint);
        return 0;
    }
    return DefWindowProcW(window, message, wParam, lParam);
}

LRESULT CALLBACK AuxiliaryProc(HWND window, UINT message, WPARAM wParam, LPARAM lParam) {
    if (message == WM_CREATE) {
        if (!CreateControl(window, markerClass, L"", 0, 16, 16, 120, 56)) {
            return -1;
        }
        const auto create = reinterpret_cast<CREATESTRUCTW*>(lParam);
        if (create->lpCreateParams
            && !CreateControl(window, L"BUTTON", L"OK", WS_TABSTOP | BS_DEFPUSHBUTTON,
                              16, 85, 96, 26, CloseDialog)) {
            return -1;
        }
        return 0;
    }
    if (message == WM_COMMAND && GetDlgItem(window, CloseDialog)) {
        const auto command = LOWORD(wParam);
        if (command == CloseDialog || command == IDOK || command == IDCANCEL) {
            DestroyWindow(window);
            return 0;
        }
    }
    if (message == WM_DESTROY) {
        HWND owner = GetWindow(window, GW_OWNER);
        if (owner && GetDlgItem(window, CloseDialog)) {
            EnableWindow(owner, TRUE);
        }
    }
    return DefWindowProcW(window, message, wParam, lParam);
}

HWND OpenAuxiliaryWindow(HWND existing, const wchar_t* title, HWND owner, bool dialog) {
    if (IsWindow(existing)) {
        return existing;
    }
    RECT origin{};
    if (owner) {
        GetWindowRect(owner, &origin);
    }
    auto window = CreateWindowExW(dialog ? WS_EX_DLGMODALFRAME : 0, auxiliaryClass, title,
                                  WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
                                  owner ? origin.left + 52 : CW_USEDEFAULT,
                                  owner ? origin.top + 52 : CW_USEDEFAULT,
                                  250, 175, owner, nullptr,
                                  GetModuleHandleW(nullptr), dialog ? &dialog : nullptr);
    if (window) {
        if (dialog) {
            EnableWindow(owner, FALSE);
        }
        ShowWindow(window, dialog ? SW_SHOW : SW_SHOWNOACTIVATE);
        if (dialog && GetActiveWindow() == window) {
            SetFocus(GetDlgItem(window, CloseDialog));
        }
        UpdateWindow(window);
    }
    return window;
}

LRESULT CALLBACK MainProc(HWND window, UINT message, WPARAM wParam, LPARAM lParam) {
    if (message == WM_NCCREATE) {
        const auto create = reinterpret_cast<CREATESTRUCTW*>(lParam);
        SetWindowLongPtrW(window, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(create->lpCreateParams));
    }
    auto* state = reinterpret_cast<MainWindow*>(GetWindowLongPtrW(window, GWLP_USERDATA));
    switch (message) {
        case WM_CREATE:
            return AddMainControls(window, *state) ? 0 : -1;
        case WM_COMMAND:
            if (HIWORD(wParam) != BN_CLICKED) {
                break;
            }
            switch (LOWORD(wParam)) {
                case Increment: {
                    ++state->count;
                    const auto label = L"Counter: " + std::to_wstring(state->count);
                    SetWindowTextW(state->counter, label.c_str());
                    SetWindowLongPtrW(state->marker, GWLP_USERDATA, state->count % 2);
                    InvalidateRect(state->marker, nullptr, FALSE);
                    return 0;
                }
                case OpenDialog:
                    state->dialog = OpenAuxiliaryWindow(state->dialog, L"Fixture Dialog", window, true);
                    return 0;
                case OpenSecondWindow:
                    state->second = OpenAuxiliaryWindow(state->second, L"Second Window", window, false);
                    return 0;
                case PlayTone:
                    if (!state->tapEndpoint.empty()) {
                        return state->audioTap.play(state->tapEndpoint.c_str(), state->productAudioTap) ? 1 : 0;
                    }
                    if (state->measureAudio) {
                        return PlayFixtureTone(SND_SYNC) ? 1 : 0;
                    }
                    PlayFixtureTone(SND_ASYNC);
                    return 0;
            }
            break;
        case WM_PAINT:
            if (state && state->captureRefresh) {
                PAINTSTRUCT paint{};
                HDC dc = BeginPaint(window, &paint);
                HBRUSH brush = CreateSolidBrush(state->refreshLit ? refreshAmber : refreshBlue);
                FillRect(dc, &refreshTile, brush);
                DeleteObject(brush);
                EndPaint(window, &paint);
                return 0;
            }
            break;
        case WM_TIMER:
            if (wParam == refreshTimer && state->captureRefresh) {
                state->refreshLit = !state->refreshLit;
                InvalidateRect(window, &refreshTile, FALSE);
                return 0;
            }
            KillTimer(window, wParam);
            if (wParam == lateWindowTimer) {
                SendMessageW(window, WM_COMMAND, MAKEWPARAM(OpenSecondWindow, 0), 0);
            } else if (wParam == childExitTimer) {
                DestroyWindow(window);
            }
            return 0;
        case WM_DESTROY: {
            for (HWND control : state->namedControls) {
                if (control) {
                    state->accessibility->ClearHwndProps(
                        control, OBJID_CLIENT, CHILDID_SELF, accessibleNameProperties.data(),
                        static_cast<int>(accessibleNameProperties.size()));
                }
            }
            PostQuitMessage(0);
            return 0;
        }
    }
    return DefWindowProcW(window, message, wParam, lParam);
}

bool RegisterFixtureClass(HINSTANCE instance, const wchar_t* name, WNDPROC procedure) {
    WNDCLASSW definition{};
    definition.lpfnWndProc = procedure;
    definition.hInstance = instance;
    definition.hCursor = LoadCursorW(nullptr, IDC_ARROW);
    definition.hbrBackground = GetSysColorBrush(COLOR_WINDOW);
    definition.lpszClassName = name;
    return RegisterClassW(&definition) != 0;
}

int RunFixture(HINSTANCE instance, int show, const Options& options, IAccPropServices* accessibility) {
    if (!RegisterFixtureClass(instance, mainClass, MainProc)
        || !RegisterFixtureClass(instance, markerClass, MarkerProc)
        || !RegisterFixtureClass(instance, auxiliaryClass, AuxiliaryProc)) {
        return 1;
    }
    if (options.singleFrame) {
        HWND flash = OpenAuxiliaryWindow(nullptr, L"Fixture Flash", nullptr, false);
        if (!flash) {
            return 1;
        }
        GdiFlush();
        const HRESULT shown = DwmFlush();
        DestroyWindow(flash);
        const HRESULT hidden = DwmFlush();
        return SUCCEEDED(shown) && SUCCEEDED(hidden) ? 0 : 1;
    }
    if (options.earlySplash) {
        HWND splash = OpenAuxiliaryWindow(nullptr, L"Fixture Splash", nullptr, false);
        if (!splash) {
            return 1;
        }
        Sleep(150);
        DestroyWindow(splash);
    }

    MainWindow state{};
    state.accessibility = accessibility;
    state.captureRefresh = options.captureRefresh;
    state.measureAudio = options.measureAudio;
    state.productAudioTap = options.productAudioTap;
    state.tapEndpoint = options.tapEndpoint;
    HMENU menu = CreateFixtureMenu();
    if (!menu) {
        return 1;
    }
    RECT bounds{0, 0, 416, 366};
    constexpr DWORD style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
    AdjustWindowRectEx(&bounds, style, TRUE, 0);
    HWND window = CreateWindowExW(0, mainClass,
                                  options.isChild ? L"Fixture Child" : L"Backstage Win32 Fixture",
                                  style, CW_USEDEFAULT, CW_USEDEFAULT,
                                  bounds.right - bounds.left, bounds.bottom - bounds.top,
                                  nullptr, menu, instance, &state);
    if (!window) {
        if (IsMenu(menu)) {
            DestroyMenu(menu);
        }
        return 1;
    }
    if (!options.isChild && show == SW_SHOWNOACTIVATE) {
        // Cold senses trials must reveal the owned fixture without taking foreground.
        if (!SetWindowPos(window, nullptr, 0, 0, 0, 0,
                          SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW)) {
            DestroyWindow(window);
            return 1;
        }
    } else {
        ShowWindow(window, options.isChild ? SW_SHOWNOACTIVATE : show);
    }
    UpdateWindow(window);
    if ((options.captureRefresh && !SetTimer(window, refreshTimer, 250, nullptr))
        || (options.lateSecondWindow && !SetTimer(window, lateWindowTimer, 800, nullptr))
        || (options.isChild && !SetTimer(window, childExitTimer, 10000, nullptr))
        || (options.childFixture && !LaunchChildFixture())) {
        DestroyWindow(window);
        return 1;
    }

    MSG message{};
    BOOL result;
    while ((result = GetMessageW(&message, nullptr, 0, 0)) > 0) {
        HWND keyboardWindow = IsWindow(state.dialog) ? state.dialog : window;
        if (!IsDialogMessageW(keyboardWindow, &message)) {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    return result == -1 ? 1 : static_cast<int>(message.wParam);
}
} // namespace

int WINAPI wWinMain(HINSTANCE instance, HINSTANCE, PWSTR, int show) {
    Options options{};
    if (!ParseOptions(options)) {
        return 2;
    }
    if (FAILED(CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED))) {
        return 1;
    }
    IAccPropServices* accessibility = nullptr;
    int result = 1;
    if (SUCCEEDED(CoCreateInstance(CLSID_AccPropServices, nullptr, CLSCTX_INPROC_SERVER,
                                   IID_IAccPropServices,
                                   reinterpret_cast<void**>(&accessibility)))) {
        result = RunFixture(instance, show, options, accessibility);
        accessibility->Release();
    }
    CoUninitialize();
    return result;
}
