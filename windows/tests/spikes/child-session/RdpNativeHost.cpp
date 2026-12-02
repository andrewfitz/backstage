#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <ocidl.h>
#include <olectl.h>
#include <wtsapi32.h>
#ifdef BACKSTAGE_E5_DIAGNOSTIC_CLOAKED
#include <dwmapi.h>
#endif
#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <cwchar>
#include <memory>
#include <new>
#include <string>

#include "LimitedViewerChannel.h"
#include "RdpDispatchDiagnostics.h"
#include "RdpLogonEvent.h"

#if defined(BACKSTAGE_E5_FRAME_HOLD) && defined(BACKSTAGE_E5_DIAGNOSTIC_CLOAKED) && !defined(BACKSTAGE_E5_CLOAK_PROOF)
#error The cloaked frame hold requires the independent WGC proof build.
#endif
#if defined(BACKSTAGE_E5_CLOAK_PROOF) && (!defined(BACKSTAGE_E5_FRAME_HOLD) || !defined(BACKSTAGE_E5_DIAGNOSTIC_CLOAKED))
#error The independent WGC proof requires an app-cloaked frame hold.
#endif

#ifdef __MINGW32__
// MinGW exports these documented Wtsapi32 imports, but its header omits them.
extern "C" DECLSPEC_IMPORT BOOL WINAPI WTSIsChildSessionsEnabled(PBOOL enabled);
extern "C" DECLSPEC_IMPORT BOOL WINAPI WTSGetChildSessionId(PULONG childSessionId);
#endif

namespace {

#ifdef BACKSTAGE_E0_DIAGNOSTIC_RDP_CLASS10
constexpr CLSID clientClass = {0xA0C63C30, 0xF08D, 0x4AB4, {0x90, 0x7C, 0x34, 0x90, 0x5D, 0x77, 0x0C, 0x7D}};
#else
constexpr CLSID clientClass = {0x1DF7C823, 0xB2D4, 0x4B54, {0x97, 0x5A, 0xF2, 0xAC, 0x5D, 0x7C, 0xF8, 0xB8}};
#endif
constexpr IID extendedSettings = {0x302D8188, 0x0052, 0x4807, {0x80, 0x6A, 0x36, 0x2B, 0x62, 0x8F, 0x9A, 0xC5}};
constexpr IID rdpEvents = {0x336D5562, 0xEFA8, 0x482E, {0x8C, 0xB3, 0xC5, 0xC0, 0xFC, 0x7A, 0x7D, 0xB6}};
constexpr UINT runProbe = WM_APP + 1;
constexpr wchar_t windowClass[] = L"BackstageE0NativeRdp";
constexpr wchar_t gateName[] = L"Global\\Backstage.E0.ChildSessionProbe";
constexpr wchar_t scratchPrefix[] = L"BackstageE0Child-";
constexpr wchar_t loopback[] = L"localhost";
constexpr char desktopSizeOption[] = "--desktop-1024x768";
constexpr LONG explicitWidth = 1024;
constexpr LONG explicitHeight = 768;
bool supervised = false;
bool connecting = false;
bool limitedViewer = false;
bool explicitDesktopSize = false;
std::wstring permit, limitedScratch;
limited_viewer::Channel limitedChannel;
int exitCode = EXIT_FAILURE;

std::wstring output_path(const wchar_t* file) {
    return limitedScratch.empty() ? file : limitedScratch + L"\\" + file;
}

bool checkpoint(const char* name, unsigned budget = 20000) {
    std::printf("{\"event\":\"native_host_stage\",\"stage\":\"%s\"}\n", name);
    if (!supervised) return true;
    HANDLE file = CreateFileW(output_path(L"viewer-stage.txt").c_str(), GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE,
                              nullptr, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, nullptr);
    if (file == INVALID_HANDLE_VALUE) return false;
    char data[128];
    const int size = std::snprintf(data, sizeof(data), "%s\n%u\n", name, budget);
    DWORD written = 0;
    const bool ok = size > 0 && static_cast<size_t>(size) < sizeof(data) &&
        WriteFile(file, data, static_cast<DWORD>(size), &written, nullptr) && written == static_cast<DWORD>(size);
    CloseHandle(file);
    return ok;
}

template <typename Action>
HRESULT step(const char* name, Action action, bool cleanup = false) {
    const bool recorded = checkpoint(name);
    if (!recorded && !cleanup) return E_FAIL;
    const HRESULT hr = action();
    std::printf("{\"event\":\"native_host_result\",\"stage\":\"%s\",\"hresult\":\"0x%08lX\"}\n",
                name, static_cast<unsigned long>(hr));
    return recorded || FAILED(hr) ? hr : E_FAIL;
}

using rdp_diagnostics::ComPtr;

#ifdef BACKSTAGE_E5_DIAGNOSTIC_CLOAKED
constexpr bool cloak_verified(DWORD reasons, bool minimized, bool visibleStyle, bool shown) {
    return (reasons & DWM_CLOAKED_APP) != 0 && !minimized && visibleStyle == shown;
}

static_assert(cloak_verified(DWM_CLOAKED_APP, false, true, true));
static_assert(cloak_verified(DWM_CLOAKED_APP, false, false, false));
static_assert(!cloak_verified(DWM_CLOAKED_SHELL, false, true, true));
static_assert(!cloak_verified(DWM_CLOAKED_APP, true, true, true));
static_assert(!cloak_verified(DWM_CLOAKED_APP, false, false, true));

HRESULT verify_cloak(HWND window, bool shown, bool report) {
    DWORD reasons = 0;
    const HRESULT hr = DwmGetWindowAttribute(window, DWMWA_CLOAKED, &reasons, sizeof(reasons));
    if (FAILED(hr)) return hr;
    const bool minimized = IsIconic(window) != FALSE;
    const bool visibleStyle = IsWindowVisible(window) != FALSE;
    if (report)
        std::printf("{\"event\":\"native_cloak_state\",\"reasons\":%lu,\"minimized\":%s,\"visible_style\":%s}\n",
                    static_cast<unsigned long>(reasons), minimized ? "true" : "false", visibleStyle ? "true" : "false");
    return cloak_verified(reasons, minimized, visibleStyle, shown) ? S_OK : E_UNEXPECTED;
}
#endif

// The diagnostic supplies a fixed, windowed OLE site and the user-mode ambient property.
class Site final : public IOleClientSite, public IOleInPlaceSite, public IOleInPlaceFrame, public IDispatch {
public:
    explicit Site(HWND window) : window_(window) {}

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void** result) override {
        if (!result) return E_POINTER;
        *result = nullptr;
        if (iid == IID_IUnknown || iid == IID_IOleClientSite)
            *result = static_cast<IOleClientSite*>(this);
        else if (iid == IID_IOleInPlaceSite || iid == IID_IOleWindow)
            *result = static_cast<IOleInPlaceSite*>(this);
        else if (iid == IID_IOleInPlaceFrame || iid == IID_IOleInPlaceUIWindow)
            *result = static_cast<IOleInPlaceFrame*>(this);
        else if (iid == IID_IDispatch)
            *result = static_cast<IDispatch*>(this);
        else
            return E_NOINTERFACE;
        AddRef();
        return S_OK;
    }
    ULONG STDMETHODCALLTYPE AddRef() override { return static_cast<ULONG>(InterlockedIncrement(&refs_)); }
    ULONG STDMETHODCALLTYPE Release() override {
        const LONG count = InterlockedDecrement(&refs_);
        if (count == 0) delete this;
        return static_cast<ULONG>(count);
    }

    HRESULT STDMETHODCALLTYPE SaveObject() override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE GetMoniker(DWORD, DWORD, IMoniker** value) override {
        if (value) *value = nullptr;
        return E_NOTIMPL;
    }
    HRESULT STDMETHODCALLTYPE GetContainer(IOleContainer** value) override {
        if (value) *value = nullptr;
        return E_NOINTERFACE;
    }
    HRESULT STDMETHODCALLTYPE ShowObject() override { return S_OK; }
    HRESULT STDMETHODCALLTYPE OnShowWindow(BOOL) override { return S_OK; }
    HRESULT STDMETHODCALLTYPE RequestNewObjectLayout() override { return E_NOTIMPL; }

    HRESULT STDMETHODCALLTYPE GetWindow(HWND* value) override {
        if (!value) return E_POINTER;
        *value = window_;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE ContextSensitiveHelp(BOOL) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE CanInPlaceActivate() override { return S_OK; }
    HRESULT STDMETHODCALLTYPE OnInPlaceActivate() override { return S_OK; }
    HRESULT STDMETHODCALLTYPE OnUIActivate() override { return S_OK; }
    HRESULT STDMETHODCALLTYPE GetWindowContext(IOleInPlaceFrame** frame, IOleInPlaceUIWindow** document,
                                               RECT* position, RECT* clip, OLEINPLACEFRAMEINFO* info) override {
        if (!frame || !document || !position || !clip || !info) return E_POINTER;
        if (!GetClientRect(window_, position)) return HRESULT_FROM_WIN32(GetLastError());
        *clip = *position;
        *document = nullptr;
        *frame = this;
        AddRef();
        *info = {sizeof(OLEINPLACEFRAMEINFO), FALSE, window_, nullptr, 0};
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE Scroll(SIZE) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE OnUIDeactivate(BOOL) override { return S_OK; }
    HRESULT STDMETHODCALLTYPE OnInPlaceDeactivate() override { return S_OK; }
    HRESULT STDMETHODCALLTYPE DiscardUndoState() override { return S_OK; }
    HRESULT STDMETHODCALLTYPE DeactivateAndUndo() override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE OnPosRectChange(const RECT*) override { return S_OK; }

    HRESULT STDMETHODCALLTYPE GetBorder(RECT*) override { return INPLACE_E_NOTOOLSPACE; }
    HRESULT STDMETHODCALLTYPE RequestBorderSpace(LPCBORDERWIDTHS) override { return INPLACE_E_NOTOOLSPACE; }
    HRESULT STDMETHODCALLTYPE SetBorderSpace(LPCBORDERWIDTHS) override { return S_OK; }
    HRESULT STDMETHODCALLTYPE SetActiveObject(IOleInPlaceActiveObject*, LPCOLESTR) override { return S_OK; }
    HRESULT STDMETHODCALLTYPE InsertMenus(HMENU, LPOLEMENUGROUPWIDTHS) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE SetMenu(HMENU, HOLEMENU, HWND) override { return S_OK; }
    HRESULT STDMETHODCALLTYPE RemoveMenus(HMENU) override { return S_OK; }
    HRESULT STDMETHODCALLTYPE SetStatusText(LPCOLESTR) override { return S_OK; }
    HRESULT STDMETHODCALLTYPE EnableModeless(BOOL) override { return S_OK; }
    HRESULT STDMETHODCALLTYPE TranslateAccelerator(MSG*, WORD) override { return S_FALSE; }

    HRESULT STDMETHODCALLTYPE GetTypeInfoCount(UINT* count) override {
        if (!count) return E_POINTER;
        *count = 0;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetTypeInfo(UINT, LCID, ITypeInfo** info) override {
        if (info) *info = nullptr;
        return DISP_E_BADINDEX;
    }
    HRESULT STDMETHODCALLTYPE GetIDsOfNames(REFIID, LPOLESTR*, UINT, LCID, DISPID*) override { return DISP_E_UNKNOWNNAME; }
    HRESULT STDMETHODCALLTYPE Invoke(DISPID id, REFIID, LCID, WORD flags, DISPPARAMS*,
                                     VARIANT* result, EXCEPINFO*, UINT*) override {
        if (id != DISPID_AMBIENT_USERMODE || !(flags & DISPATCH_PROPERTYGET) || !result)
            return DISP_E_MEMBERNOTFOUND;
        VariantInit(result);
        result->vt = VT_BOOL;
        result->boolVal = VARIANT_TRUE;
        return S_OK;
    }

private:
    HWND window_;
    LONG refs_ = 1;
};

struct ExtendedSettings : IUnknown {
    virtual HRESULT STDMETHODCALLTYPE PutProperty(BSTR name, VARIANT* value) = 0;
    virtual HRESULT STDMETHODCALLTYPE GetProperty(BSTR name, VARIANT* value) = 0;
};

using rdp_diagnostics::Value;
using rdp_diagnostics::invoke;

HRESULT set_extended(ExtendedSettings* settings, const wchar_t* name, bool verify) {
    rdp_diagnostics::Bstr property;
    property.value = SysAllocString(name);
    if (!property.value) return E_OUTOFMEMORY;
    Value value;
    value.data.vt = VT_BOOL;
    value.data.boolVal = VARIANT_TRUE;
    HRESULT hr = settings->PutProperty(property.value, &value.data);
    if (SUCCEEDED(hr) && verify) {
        Value readback;
        hr = settings->GetProperty(property.value, &readback.data);
        if (SUCCEEDED(hr) && (readback.data.vt != VT_BOOL || readback.data.boolVal != VARIANT_TRUE))
            hr = E_UNEXPECTED;
    }
    return hr;
}

HRESULT verify_server(IDispatch* client) {
    Value server;
    const HRESULT hr = invoke(client, L"Server", DISPATCH_PROPERTYGET, &server.data);
    if (FAILED(hr)) return hr;
    constexpr UINT expectedLength = sizeof(loopback) / sizeof(wchar_t) - 1;
    return server.data.vt == VT_BSTR && server.data.bstrVal && SysStringLen(server.data.bstrVal) == expectedLength &&
        _wcsicmp(server.data.bstrVal, loopback) == 0 ? S_OK : E_UNEXPECTED;
}

HRESULT verify_extended(ExtendedSettings* settings, const wchar_t* name, bool readRequired = true) {
    rdp_diagnostics::Bstr property;
    property.value = SysAllocString(name);
    if (!property.value) return E_OUTOFMEMORY;
    Value current;
    const HRESULT hr = settings->GetProperty(property.value, &current.data);
    if (FAILED(hr)) {
        if (readRequired) return hr;
        std::printf("{\"event\":\"native_optional_property_readback\",\"property\":\"%ls\","
                    "\"hresult\":\"0x%08lX\"}\n", name, static_cast<unsigned long>(hr));
        return S_OK;
    }
    return current.data.vt == VT_BOOL && current.data.boolVal == VARIANT_TRUE ? S_OK : E_UNEXPECTED;
}

HRESULT check_wts_before_connect() {
    BOOL enabled = FALSE;
    if (!WTSIsChildSessionsEnabled(&enabled)) {
        const DWORD error = GetLastError();
        return error ? HRESULT_FROM_WIN32(error) : E_FAIL;
    }
    ULONG child = static_cast<ULONG>(-1);
    if (!WTSGetChildSessionId(&child)) {
        const DWORD error = GetLastError();
        if (error != ERROR_NOT_FOUND) return error ? HRESULT_FROM_WIN32(error) : E_FAIL;
        child = static_cast<ULONG>(-1);
    }
    const bool empty = child == static_cast<ULONG>(-1);
    std::printf("{\"event\":\"native_preconnect_wts\",\"enabled\":%s,\"empty_child\":%s}\n",
                enabled ? "true" : "false", empty ? "true" : "false");
    return enabled && empty ? S_OK : E_UNEXPECTED;
}

HRESULT get_advanced_settings(IDispatch* client, Value& advanced) {
    const HRESULT hr = invoke(client, L"AdvancedSettings9", DISPATCH_PROPERTYGET, &advanced.data);
    if (FAILED(hr)) return hr;
    return advanced.data.vt == VT_DISPATCH && advanced.data.pdispVal ? S_OK : E_NOINTERFACE;
}

HRESULT report_credssp(IDispatch* advanced, bool required) {
    bool enabled = false;
    const HRESULT hr = rdp_diagnostics::read_credssp(advanced, enabled);
    if (FAILED(hr)) return hr;
    std::printf("{\"event\":\"native_control_property\",\"name\":\"EnableCredSspSupport\","
                "\"value\":%s}\n", enabled ? "true" : "false");
    return required && !enabled ? E_UNEXPECTED : S_OK;
}

HRESULT read_integer(IDispatch* object, const wchar_t* name, LONG& number) {
    Value observed;
    const HRESULT hr = invoke(object, name, DISPATCH_PROPERTYGET, &observed.data);
    if (FAILED(hr)) return hr;
    if (observed.data.vt != VT_I4) return DISP_E_TYPEMISMATCH;
    number = observed.data.lVal;
    return S_OK;
}

void report_integer(IDispatch* object, const wchar_t* name, const char* stage) {
    step(stage, [&] {
        LONG number = 0;
        const HRESULT hr = read_integer(object, name, number);
        if (SUCCEEDED(hr))
            std::printf("{\"event\":\"native_control_property\",\"name\":\"%ls\",\"value\":%ld}\n", name, number);
        return hr;
    });
}

void report_client_geometry(HWND host, HWND control, IDispatch* client) {
    step("native_client_geometry", [&] {
        RECT hostArea{}, controlArea{};
        if (!GetClientRect(host, &hostArea) || !GetClientRect(control, &controlArea)) {
            const DWORD error = GetLastError();
            return error ? HRESULT_FROM_WIN32(error) : E_FAIL;
        }
        std::printf("{\"event\":\"native_client_geometry\",\"host_width_px\":%ld,\"host_height_px\":%ld,"
                    "\"control_width_px\":%ld,\"control_height_px\":%ld,\"control_dpi\":%u}\n",
                    hostArea.right - hostArea.left, hostArea.bottom - hostArea.top,
                    controlArea.right - controlArea.left, controlArea.bottom - controlArea.top, GetDpiForWindow(control));
        return S_OK;
    });
    report_integer(client, L"DesktopWidth", "native_read_DesktopWidth");
    report_integer(client, L"DesktopHeight", "native_read_DesktopHeight");
    report_integer(client, L"ColorDepth", "native_read_ColorDepth");
    Value advanced;
    if (SUCCEEDED(step("native_read_AdvancedSettings9", [&] { return get_advanced_settings(client, advanced); })))
        report_integer(advanced.data.pdispVal, L"RDPPort", "native_read_RDPPort");
}

bool set_explicit_desktop_size(IDispatch* client) {
    static_assert(explicitWidth >= 200 && explicitWidth <= 8192 && explicitHeight >= 200 && explicitHeight <= 8192);
    std::printf("{\"event\":\"native_desktop_size_opt_in\",\"width_px\":%ld,\"height_px\":%ld}\n", explicitWidth, explicitHeight);
    const auto set = [&](const wchar_t* name, LONG size) {
        Value value;
        value.data.vt = VT_I4;
        value.data.lVal = size;
        const HRESULT writeHr = invoke(client, name, DISPATCH_PROPERTYPUT, &value.data);
        if (FAILED(writeHr)) return writeHr;
        LONG observed = 0;
        const HRESULT readHr = read_integer(client, name, observed);
        if (FAILED(readHr)) return readHr;
        return observed == size ? S_OK : E_UNEXPECTED;
    };
    return SUCCEEDED(step("native_set_DesktopWidth", [&] { return set(L"DesktopWidth", explicitWidth); })) &&
           SUCCEEDED(step("native_set_DesktopHeight", [&] { return set(L"DesktopHeight", explicitHeight); }));
}

#ifdef BACKSTAGE_E5_NATIVE_X64_DIAGNOSTIC
bool user_object_is_named(HANDLE object, const wchar_t* expected) {
    wchar_t name[64]{};
    DWORD bytes = 0;
    return object && GetUserObjectInformationW(object, UOI_NAME, name, sizeof(name), &bytes) &&
           bytes <= sizeof(name) && name[63] == L'\0' && _wcsicmp(name, expected) == 0;
}

bool verify_x64_trial(IDispatch* client, const char* stage) {
    const HRESULT result = step(stage, [&] {
        USHORT process = 0, native = 0;
        if (!IsWow64Process2(GetCurrentProcess(), &process, &native)) {
            const DWORD error = GetLastError();
            return error ? HRESULT_FROM_WIN32(error) : E_FAIL;
        }
        if (process != IMAGE_FILE_MACHINE_UNKNOWN || native != IMAGE_FILE_MACHINE_AMD64 ||
            !user_object_is_named(GetProcessWindowStation(), L"WinSta0") ||
            !user_object_is_named(GetThreadDesktop(GetCurrentThreadId()), L"Default"))
            return E_UNEXPECTED;
        HDESK input = OpenInputDesktop(0, FALSE, DESKTOP_READOBJECTS);
        if (!input) {
            const DWORD error = GetLastError();
            return error ? HRESULT_FROM_WIN32(error) : E_FAIL;
        }
        const bool unlocked = user_object_is_named(input, L"Default");
        if (!CloseDesktop(input) || !unlocked) return E_UNEXPECTED;
        LONG width = 0, height = 0;
        HRESULT hr = read_integer(client, L"DesktopWidth", width);
        if (SUCCEEDED(hr)) hr = read_integer(client, L"DesktopHeight", height);
        if (FAILED(hr)) return hr;
        if (width != explicitWidth || height != explicitHeight) return E_UNEXPECTED;
        std::printf("{\"event\":\"native_x64_console_verified\",\"stage\":\"%s\",\"process_machine\":\"0x8664\","
                    "\"unlocked\":true,\"width_px\":%ld,\"height_px\":%ld}\n", stage, width, height);
        return S_OK;
    });
    if (FAILED(result))
        std::printf("{\"event\":\"error\",\"stage\":\"%s\",\"hresult\":\"0x%08lX\"}\n", stage, static_cast<unsigned long>(result));
    return SUCCEEDED(result);
}
#endif

bool verify_preconnect(HWND host, HWND control, IDispatch* client) {
    ExtendedSettings* rawSettings = nullptr;
    const HRESULT settingsHr = step("native_preconnect_extended_settings", [&] {
        return client->QueryInterface(extendedSettings, reinterpret_cast<void**>(&rawSettings));
    });
    ComPtr<ExtendedSettings> settings(rawSettings);
    if (FAILED(settingsHr)) return false;
    if (FAILED(step("native_preconnect_Connected", [&] {
            Value state;
            const HRESULT hr = invoke(client, L"Connected", DISPATCH_PROPERTYGET, &state.data);
            if (FAILED(hr)) return hr;
            if (state.data.vt != VT_I2) return E_UNEXPECTED;
            std::printf("{\"event\":\"native_preconnect_control\",\"connected\":%d}\n",
                        static_cast<int>(state.data.iVal));
            return state.data.iVal == 0 ? S_OK : E_UNEXPECTED;
        }))) return false;
    const bool verified = SUCCEEDED(step("native_preconnect_Server", [&] { return verify_server(client); })) &&
           SUCCEEDED(step("native_preconnect_ConnectToChildSession", [&] {
               return verify_extended(settings.get(), L"ConnectToChildSession");
           })) &&
           SUCCEEDED(step("native_preconnect_IgnoreServerGeneratedMouseMoves", [&] {
               // The setter is required. The SDK does not document this specific getter.
               return verify_extended(settings.get(), L"IgnoreServerGeneratedMouseMoves", false);
           }));
    if (!verified) return false;
    report_client_geometry(host, control, client);
    if (FAILED(step("native_preconnect_EnableCredSspSupport", [&] {
            Value advanced;
            const HRESULT hr = get_advanced_settings(client, advanced);
            return FAILED(hr) ? hr : report_credssp(advanced.data.pdispVal, true);
        }))) return false;
#ifdef BACKSTAGE_E5_NATIVE_X64_DIAGNOSTIC
    if (!verify_x64_trial(client, "native_x64_console_before_connect")) return false;
#endif
    return SUCCEEDED(step("native_preconnect_wts", check_wts_before_connect));
}

bool configure(IDispatch* client) {
    ExtendedSettings* rawSettings = nullptr;
    HRESULT hr = step("native_extended_settings", [&] {
        return client->QueryInterface(extendedSettings, reinterpret_cast<void**>(&rawSettings));
    });
    ComPtr<ExtendedSettings> settings(rawSettings);
    if (FAILED(hr) ||
        FAILED(step("native_set_ConnectToChildSession", [&] { return set_extended(settings.get(), L"ConnectToChildSession", true); })) ||
        FAILED(step("native_set_IgnoreServerGeneratedMouseMoves", [&] { return set_extended(settings.get(), L"IgnoreServerGeneratedMouseMoves", false); })))
        return false;

    Value server;
    server.data.vt = VT_BSTR;
    server.data.bstrVal = SysAllocString(loopback);
    if (!server.data.bstrVal ||
        FAILED(step("native_set_Server", [&] { return invoke(client, L"Server", DISPATCH_PROPERTYPUT, &server.data); })))
        return false;
    if (FAILED(step("native_verify_Server", [&] { return verify_server(client); }))) return false;

    Value advanced;
    if (FAILED(step("native_get_AdvancedSettings9", [&] { return get_advanced_settings(client, advanced); }))) return false;
    IDispatch* properties = advanced.data.pdispVal;
    if (FAILED(step("native_initial_EnableCredSspSupport", [&] { return report_credssp(properties, false); })) ||
        FAILED(step("native_set_EnableCredSspSupport", [&] { return rdp_diagnostics::enable_credssp(properties); })) ||
        FAILED(step("native_verify_EnableCredSspSupport", [&] { return report_credssp(properties, true); })))
        return false;

    Value audio;
    audio.data.vt = VT_UI4;
    audio.data.ulVal = 2;
    if (FAILED(step("native_set_AudioRedirectionMode", [&] {
            return invoke(properties, L"AudioRedirectionMode", DISPATCH_PROPERTYPUT, &audio.data);
        }))) return false;
    constexpr struct { const char* stage; const wchar_t* name; } disabled[] = {
        {"native_set_EnableAutoReconnect", L"EnableAutoReconnect"},
        {"native_set_AudioCaptureRedirectionMode", L"AudioCaptureRedirectionMode"},
        {"native_set_RedirectClipboard", L"RedirectClipboard"},
        {"native_set_RedirectDrives", L"RedirectDrives"},
        {"native_set_RedirectPrinters", L"RedirectPrinters"},
        {"native_set_RedirectSmartCards", L"RedirectSmartCards"},
        {"native_set_RedirectPorts", L"RedirectPorts"},
        {"native_set_RedirectPOSDevices", L"RedirectPOSDevices"}
    };
    Value disabledValue;
    disabledValue.data.vt = VT_BOOL;
    disabledValue.data.boolVal = VARIANT_FALSE;
    for (const auto& property : disabled) {
        if (FAILED(step(property.stage, [&] {
                return invoke(properties, property.name, DISPATCH_PROPERTYPUT, &disabledValue.data);
            }))) return false;
    }
    return true;
}

class RdpEvents final : public IDispatch {
public:
    std::atomic_bool loggedOn{false};
    std::atomic_bool failed{false};

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void** result) override {
        if (!result) return E_POINTER;
        *result = nullptr;
        if (iid != IID_IUnknown && iid != IID_IDispatch && iid != rdpEvents) return E_NOINTERFACE;
        *result = static_cast<IDispatch*>(this);
        AddRef();
        return S_OK;
    }
    ULONG STDMETHODCALLTYPE AddRef() override { return static_cast<ULONG>(InterlockedIncrement(&refs_)); }
    ULONG STDMETHODCALLTYPE Release() override {
        const LONG count = InterlockedDecrement(&refs_);
        if (count == 0) delete this;
        return static_cast<ULONG>(count);
    }
    HRESULT STDMETHODCALLTYPE GetTypeInfoCount(UINT* count) override {
        if (!count) return E_POINTER;
        *count = 0;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetTypeInfo(UINT, LCID, ITypeInfo** info) override {
        if (info) *info = nullptr;
        return DISP_E_BADINDEX;
    }
    HRESULT STDMETHODCALLTYPE GetIDsOfNames(REFIID, LPOLESTR*, UINT, LCID, DISPID*) override { return DISP_E_UNKNOWNNAME; }
    HRESULT STDMETHODCALLTYPE Invoke(DISPID id, REFIID, LCID, WORD, DISPPARAMS* args,
                                     VARIANT*, EXCEPINFO*, UINT*) override {
        switch (id) {
        case 1: std::puts("{\"event\":\"rdp_connecting\"}"); break;
        case 2: std::puts("{\"event\":\"rdp_transport_connected\"}"); break;
        case 3:
            loggedOn = true;
            std::puts("{\"event\":\"rdp_login_complete\"}");
            break;
        case 4: report_failure("rdp_disconnected", args); break;
        case 10: report_failure("rdp_fatal_error", args); break;
        case 18: report_failure("rdp_authentication_dialog", args); break;
        case 22: {
            const auto code = event_code(args);
            if (rdp_logon::continues(code))
                std::printf("{\"event\":\"rdp_logon_continuing\",\"code\":%ld}\n", static_cast<long>(*code));
            else
                report_failure("rdp_logon_error", args);
            break;
        }
        }
        return S_OK;
    }
private:
    LONG refs_ = 1;

    static std::optional<std::int32_t> event_code(const DISPPARAMS* args) {
        if (!args || args->cArgs != 1 || !args->rgvarg || args->rgvarg[0].vt != VT_I4)
            return std::nullopt;
        return args->rgvarg[0].lVal;
    }

    void report_failure(const char* name, DISPPARAMS* args) {
        failed = true;
        const auto code = event_code(args);
        if (code)
            std::printf("{\"event\":\"%s\",\"code\":%ld}\n", name, static_cast<long>(*code));
        else
            std::printf("{\"event\":\"%s\"}\n", name);
    }
};

bool mutex_held(const wchar_t* name) {
    HANDLE gate = OpenMutexW(SYNCHRONIZE | MUTEX_MODIFY_STATE, FALSE, name);
    if (!gate) return false;
    const DWORD status = WaitForSingleObject(gate, 0);
    if (status == WAIT_OBJECT_0 || status == WAIT_ABANDONED) ReleaseMutex(gate);
    CloseHandle(gate);
    return status == WAIT_TIMEOUT;
}

bool protected_working_directory() {
    wchar_t module[MAX_PATH], current[MAX_PATH];
    const DWORD moduleLength = GetModuleFileNameW(nullptr, module, MAX_PATH);
    const DWORD currentLength = GetCurrentDirectoryW(MAX_PATH, current);
    if (!moduleLength || moduleLength >= MAX_PATH || !currentLength || currentLength >= MAX_PATH) return false;
    wchar_t* baseName = std::wcsrchr(module, L'\\');
    if (!baseName) return false;
    *baseName = L'\0';
    return _wcsicmp(module, current) == 0;
}

bool supervisor_present() {
    if (limitedViewer) return limitedChannel.active() && protected_working_directory();
    return !permit.empty() && mutex_held(gateName) && mutex_held(permit.c_str()) &&
           GetFileType(GetStdHandle(STD_INPUT_HANDLE)) == FILE_TYPE_PIPE;
}

bool prepare_limited_scratch(const char* id, std::wstring& runId) {
    if (std::strlen(id) != 32 || std::strspn(id, "0123456789abcdef") != 32 || !protected_working_directory())
        return false;
    runId.assign(id, id + 32);
    wchar_t temp[MAX_PATH];
    const DWORD size = GetTempPathW(MAX_PATH, temp);
    if (!size || size >= MAX_PATH) return false;
    limitedScratch = std::wstring(temp, size) + scratchPrefix + runId;
    return CreateDirectoryW(limitedScratch.c_str(), nullptr) != FALSE;
}

bool prepare_scratch() {
    wchar_t directory[MAX_PATH];
    const DWORD count = GetCurrentDirectoryW(MAX_PATH, directory);
    if (count == 0 || count >= MAX_PATH) return false;
    std::wstring name = directory;
    const auto lastSeparator = name.find_last_of(L"\\/");
    if (lastSeparator != std::wstring::npos) name = name.substr(lastSeparator + 1);
    constexpr size_t prefixLength = sizeof(scratchPrefix) / sizeof(wchar_t) - 1;
    if (name.size() != prefixLength + 32 || name.compare(0, prefixLength, scratchPrefix) != 0)
        return false;
    std::wstring id = name.substr(prefixLength);
    if (id.find_first_not_of(L"0123456789abcdef") != std::wstring::npos) return false;
    permit = std::wstring(gateName) + L"." + id;
    return connecting ? supervisor_present() : mutex_held(gateName);
}

int read_command() {
    HANDLE pipe = limitedViewer ? limitedChannel.pipe() : GetStdHandle(STD_INPUT_HANDLE);
    DWORD available = 0;
    if (!PeekNamedPipe(pipe, nullptr, 0, nullptr, &available, nullptr)) return -1;
    if (available == 0) return 0;
    unsigned char byte = 0;
    DWORD read = 0;
    if (!ReadFile(pipe, &byte, 1, &read, nullptr) || read != 1) return -1;
    // The managed Process stream may emit an encoding preamble before the raw command byte.
    if (byte == 0xEF || byte == 0xBB || byte == 0xBF || byte == 0xFF || byte == 0xFE) return 0;
    return byte;
}

bool pump(HWND window) {
    MsgWaitForMultipleObjectsEx(0, nullptr, 50, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    // Bound each batch so posted messages cannot starve the connection timeout.
    MSG message{};
    for (unsigned count = 0; count < 32 && PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE); ++count) {
        if (message.message == WM_QUIT) {
            PostQuitMessage(static_cast<int>(message.wParam));
            return false;
        }
        TranslateMessage(&message);
        DispatchMessageW(&message);
    }
    return IsWindow(window) != FALSE;
}

bool wait_for_grant(HWND window) {
    if (!checkpoint("native_waiting_for_authorization")) return false;
    if (limitedViewer && !limitedChannel.report('R')) return false;
    const auto deadline = GetTickCount64() + 15000;
    while (GetTickCount64() < deadline && pump(window)) {
        const int command = read_command();
        if (command != 0) return command == 'C' && supervisor_present();
    }
    return false;
}

#ifdef BACKSTAGE_E5_FRAME_HOLD
bool send_frame_target(HWND window, HWND child) {
    RECT size{};
    DWORD owner = 0;
    return limitedViewer && supervisor_present() && IsChild(window, child) &&
           GetWindowThreadProcessId(child, &owner) && owner == GetCurrentProcessId() &&
           GetClientRect(child, &size) && size.right > 0 && size.bottom > 0 &&
           limitedChannel.report_frame_target(child, static_cast<DWORD>(size.right), static_cast<DWORD>(size.bottom));
}
#endif

bool wait_for_connection(HWND window, IDispatch* client, const RdpEvents& events
#ifdef BACKSTAGE_E5_FRAME_HOLD
                          , HWND child
#endif
) {
    if (!checkpoint("native_wait_for_child", 35000)) return false;
#ifdef BACKSTAGE_E5_FRAME_HOLD
    auto deadline = GetTickCount64() + 30000;
    bool holding = false;
#else
    const auto deadline = GetTickCount64() + 30000;
#endif
    bool wasConnected = false;
    bool reportedLogin = false;
    while (GetTickCount64() < deadline && pump(window) && !events.failed) {
#ifdef BACKSTAGE_E5_DIAGNOSTIC_CLOAKED
        const HRESULT cloaked = verify_cloak(window, true, false);
        if (FAILED(cloaked)) {
            std::printf("{\"event\":\"error\",\"stage\":\"native_cloak_lost\",\"hresult\":\"0x%08lX\"}\n",
                        static_cast<unsigned long>(cloaked));
            return false;
        }
#endif
        Value connection;
        HRESULT hr = invoke(client, L"Connected", DISPATCH_PROPERTYGET, &connection.data);
        if (FAILED(hr) || connection.data.vt != VT_I2) return false;
        const bool connected = connection.data.iVal == 1;
        if (connected && events.loggedOn && !reportedLogin) {
#ifdef BACKSTAGE_E5_DIAGNOSTIC_CLOAKED
            if (FAILED(step("native_cloak_at_login", [&] { return verify_cloak(window, true, true); }))) return false;
#endif
            if (!checkpoint("native_login_live", 35000) || (limitedViewer && !limitedChannel.report('L'))) return false;
            reportedLogin = true;
        } else if (connected && !wasConnected) {
            if (!checkpoint("native_transport_live", 35000) || (limitedViewer && !limitedChannel.report('T'))) return false;
        }
        if (wasConnected && !connected) return false;
        wasConnected = connected;
        const int command = read_command();
#ifdef BACKSTAGE_E5_FRAME_HOLD
        if (GetTickCount64() >= deadline) return false;
        if (command == 'H' && !holding && connected && reportedLogin) {
            if (!checkpoint("native_frame_hold", 26000) || !send_frame_target(window, child)) return false;
            deadline = GetTickCount64() + 25000;
            holding = true;
            continue;
        }
        if (holding && !supervisor_present()) return false;
        if (holding && command != 0) {
#ifdef BACKSTAGE_E5_CLOAK_PROOF
            if (command == 'F' &&
                FAILED(step("native_cloak_at_frame_release", [&] { return verify_cloak(window, true, true); })))
                return false;
#endif
            return command == 'F' && connected && events.loggedOn && !events.failed;
        }
#endif
#ifdef BACKSTAGE_E5_DIAGNOSTIC_CLOAKED
        if (command == 'D' &&
            FAILED(step("native_cloak_at_owned_child_release", [&] { return verify_cloak(window, true, true); })))
            return false;
#endif
        if (command != 0)
            return command == 'D' && connected && events.loggedOn && !events.failed;
    }
    return false;
}

bool read_or_connect(HWND window, HWND child, IOleObject* control) {
    IDispatch* rawDispatch = nullptr;
    const HRESULT dispatchHr = step("native_query_IDispatch", [&] {
        return control->QueryInterface(IID_IDispatch, reinterpret_cast<void**>(&rawDispatch));
    });
    ComPtr<IDispatch> client(rawDispatch);
    if (FAILED(dispatchHr) || (explicitDesktopSize && !set_explicit_desktop_size(client.get()))) return false;
    if (!connecting) {
        report_client_geometry(window, child, client.get());
        step("native_read_EnableCredSspSupport", [&] {
            Value advanced;
            const HRESULT hr = get_advanced_settings(client.get(), advanced);
            return FAILED(hr) ? hr : report_credssp(advanced.data.pdispVal, false);
        });
        return true;
    }
    if (!configure(client.get())) return false;

    IConnectionPointContainer* rawContainer = nullptr;
    const HRESULT containerHr = step("native_event_container", [&] {
        return control->QueryInterface(IID_IConnectionPointContainer, reinterpret_cast<void**>(&rawContainer));
    });
    ComPtr<IConnectionPointContainer> container(rawContainer);
    if (FAILED(containerHr)) return false;
    IConnectionPoint* rawPoint = nullptr;
    const HRESULT pointHr = step("native_find_rdp_events", [&] {
        return container->FindConnectionPoint(rdpEvents, &rawPoint);
    });
    ComPtr<IConnectionPoint> point(rawPoint);
    if (FAILED(pointHr)) return false;
    ComPtr<RdpEvents> events(new (std::nothrow) RdpEvents);
    if (!events) return false;
    DWORD cookie = 0;
    if (FAILED(step("native_advise_rdp_events", [&] { return point->Advise(events.get(), &cookie); })))
        return false;

    bool passed = false;
    bool ready = true;
#ifdef BACKSTAGE_E5_NATIVE_X64_DIAGNOSTIC
    ready = verify_x64_trial(client.get(), "native_x64_console_before_grant");
#endif
    if (!ready || !wait_for_grant(window)) {
        std::puts("{\"event\":\"error\",\"stage\":\"native_connect_authorization_missing\"}");
#ifdef BACKSTAGE_E5_DIAGNOSTIC_CLOAKED
    } else if (FAILED(step("native_cloak_before_connect", [&] { return verify_cloak(window, true, true); }))) {
        std::puts("{\"event\":\"error\",\"stage\":\"native_cloak_unverified\"}");
#endif
    } else if (!verify_preconnect(window, child, client.get()) || !supervisor_present()) {
        std::puts("{\"event\":\"error\",\"stage\":\"native_connect_readback_unverified\"}");
    } else {
        std::puts("{\"event\":\"connect_requested\"}");
        const HRESULT connected = step("native_connect", [&] {
            return rdp_diagnostics::connect(client.get(), output_path(L"native-com-error.json").c_str());
        });
        if (SUCCEEDED(connected)) {
            std::puts("{\"event\":\"connect_returned\"}");
            passed = wait_for_connection(window, client.get(), *events
#ifdef BACKSTAGE_E5_FRAME_HOLD
                                         , child
#endif
            );
            if (passed) std::puts("{\"event\":\"native_connection_confirmed\"}");
            else std::puts("{\"event\":\"error\",\"stage\":\"native_connection_unverified\"}");
        }
        Value state;
        const HRESULT disconnected = step("native_disconnect", [&] {
            const HRESULT hr = invoke(client.get(), L"Connected", DISPATCH_PROPERTYGET, &state.data);
            if (FAILED(hr)) return hr;
            if (state.data.vt != VT_I2) return E_UNEXPECTED;
            return state.data.iVal == 0 ? S_OK : invoke(client.get(), L"Disconnect", DISPATCH_METHOD);
        }, true);
        passed = passed && SUCCEEDED(disconnected);
    }
    const HRESULT unadvised = step("native_unadvise_rdp_events", [&] { return point->Unadvise(cookie); }, true);
    return passed && SUCCEEDED(unadvised);
}

bool diagnose(HWND window) {
    ComPtr<IOleClientSite> site(new (std::nothrow) Site(window));
    if (!site) {
        std::puts("{\"event\":\"error\",\"stage\":\"allocate_client_site\"}");
        return false;
    }
    IOleObject* rawControl = nullptr;
#ifdef BACKSTAGE_E0_DIAGNOSTIC_RDP_CLASS10
    std::puts("{\"event\":\"native_rdp_control_class\",\"value\":10}");
#elif defined(BACKSTAGE_E5_NATIVE_X64_DIAGNOSTIC)
    std::puts("{\"event\":\"native_rdp_control_class\",\"value\":11}");
#endif
    if (FAILED(step("CoCreateInstance", [&] {
            return CoCreateInstance(clientClass, nullptr, CLSCTX_INPROC_SERVER, IID_IOleObject,
                                    reinterpret_cast<void**>(&rawControl));
        }))) return false;

    ComPtr<IOleObject> control(rawControl);
    DWORD misc = 0;
    if (FAILED(step("GetMiscStatus", [&] { return control->GetMiscStatus(DVASPECT_CONTENT, &misc); })))
        return false;
    const bool siteFirst = (misc & OLEMISC_SETCLIENTSITEFIRST) != 0;
    std::printf("{\"event\":\"native_host_order\",\"site_first\":%s}\n", siteFirst ? "true" : "false");

    bool attached = false;
    const auto setSite = [&] {
        const HRESULT hr = step("SetClientSite", [&] { return control->SetClientSite(site.get()); });
        attached = SUCCEEDED(hr);
        return hr;
    };
    if (siteFirst && FAILED(setSite())) return false;

    IPersistStreamInit* rawPersistence = nullptr;
    const HRESULT persistenceHr = step("QueryInterface_IPersistStreamInit", [&] {
        return control->QueryInterface(IID_IPersistStreamInit, reinterpret_cast<void**>(&rawPersistence));
    });
    ComPtr<IPersistStreamInit> persistence(rawPersistence);
    bool passed = SUCCEEDED(persistenceHr);
    if (passed) {
        const HRESULT initHr = step("PersistInitNew", [&] { return persistence->InitNew(); });
        passed = SUCCEEDED(initHr) || initHr == E_NOTIMPL;
    }
    if (passed && !attached) passed = SUCCEEDED(setSite());

    RECT area{};
    if (passed && GetClientRect(window, &area)) {
        passed = SUCCEEDED(step("DoVerb_Show", [&] {
            return control->DoVerb(OLEIVERB_SHOW, nullptr, site.get(), 0, window, &area);
        }));
    } else {
        passed = false;
    }
    HWND child = nullptr;
    if (passed) {
        IOleInPlaceObject* rawInPlace = nullptr;
        passed = SUCCEEDED(step("QueryInterface_IOleInPlaceObject", [&] {
            return control->QueryInterface(IID_IOleInPlaceObject, reinterpret_cast<void**>(&rawInPlace));
        }));
        ComPtr<IOleInPlaceObject> inPlace(rawInPlace);
        if (passed) {
            passed = SUCCEEDED(step("GetControlWindow", [&] {
                const HRESULT hr = inPlace->GetWindow(&child);
                if (FAILED(hr)) return hr;
                return child && IsChild(window, child) ? S_OK : E_UNEXPECTED;
            }));
        }
    }
    if (passed) std::puts("{\"event\":\"native_host_ready\"}");
    if (passed) passed = read_or_connect(window, child, control.get());
    if (attached) {
        const HRESULT closed = step("Close", [&] { return control->Close(OLECLOSE_NOSAVE); }, true);
        const HRESULT detached = step("DetachClientSite", [&] { return control->SetClientSite(nullptr); }, true);
        passed = passed && SUCCEEDED(closed) && SUCCEEDED(detached);
    }
    return passed;
}

LRESULT CALLBACK window_proc(HWND window, UINT message, WPARAM wParam, LPARAM lParam) {
    switch (message) {
    case runProbe:
        exitCode = diagnose(window) ? EXIT_SUCCESS : EXIT_FAILURE;
        DestroyWindow(window);
        return 0;
    case WM_DESTROY:
        PostQuitMessage(exitCode);
        return 0;
    default:
        return DefWindowProcW(window, message, wParam, lParam);
    }
}

}  // namespace

int main(int argc, char** argv) {
    explicitDesktopSize = argc > 1 && std::strcmp(argv[argc - 1], desktopSizeOption) == 0;
    if (explicitDesktopSize) --argc;
    if (argc == 5 && std::strcmp(argv[1], "--supervised-connect-limited") == 0) {
        supervised = true;
        connecting = true;
        limitedViewer = true;
    } else if (argc == 2 && std::strcmp(argv[1], "--supervised-diagnose") == 0) {
        supervised = true;
    } else if (argc == 2 && std::strcmp(argv[1], "--supervised-connect") == 0) {
        supervised = true;
        connecting = true;
    } else if (argc != 1) {
        return EXIT_FAILURE;
    }
#ifdef BACKSTAGE_E5_NATIVE_X64_DIAGNOSTIC
    if (!limitedViewer || !explicitDesktopSize) return EXIT_FAILURE;
#endif
    std::wstring runId;
    if (supervised) {
        const bool ready = limitedViewer ? prepare_limited_scratch(argv[4], runId) : prepare_scratch();
        if (!ready) {
            std::puts("{\"event\":\"error\",\"stage\":\"viewer_supervisor_required\"}");
            return EXIT_FAILURE;
        }
        FILE* output = nullptr;
        if (_wfreopen_s(&output, output_path(L"viewer.jsonl").c_str(), L"wb", stdout) != 0 || !output) return EXIT_FAILURE;
    }
    std::setvbuf(stdout, nullptr, _IONBF, 0);
    if (limitedViewer && FAILED(step("native_limited_supervisor", [&] {
            return limitedChannel.open(runId, argv[2], argv[3]) ? S_OK : E_FAIL;
        }))) return EXIT_FAILURE;
    DWORD session = 0;
    if (!ProcessIdToSessionId(GetCurrentProcessId(), &session) || session == 0 ||
        session != WTSGetActiveConsoleSessionId()) {
        std::puts("{\"event\":\"error\",\"stage\":\"require_active_console\"}");
        return EXIT_FAILURE;
    }
    if (FAILED(step("OleInitialize", [] { return OleInitialize(nullptr); }))) return EXIT_FAILURE;
    const HINSTANCE module = GetModuleHandleW(nullptr);
    WNDCLASSW cls{};
    cls.lpfnWndProc = window_proc;
    cls.hInstance = module;
    cls.lpszClassName = windowClass;
    HWND window = nullptr;
    if (RegisterClassW(&cls)) {
        window = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, windowClass, L"Backstage E0 RDP host",
                                 WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN,
                                 CW_USEDEFAULT, CW_USEDEFAULT, 660, 520, nullptr, nullptr, module, nullptr);
    }
#ifdef BACKSTAGE_E5_DIAGNOSTIC_CLOAKED
    if (window) {
        if (FAILED(step("native_apply_cloak", [&] {
                const BOOL requested = TRUE;
                const HRESULT hr = DwmSetWindowAttribute(window, DWMWA_CLOAK, &requested, sizeof(requested));
                return FAILED(hr) ? hr : verify_cloak(window, false, true);
            }))) {
            DestroyWindow(window);
            window = nullptr;
        }
    }
#endif
    if (window) {
        ShowWindow(window, SW_SHOWNOACTIVATE);
        if (
#ifdef BACKSTAGE_E5_DIAGNOSTIC_CLOAKED
            SUCCEEDED(step("native_verify_shown_cloak", [&] { return verify_cloak(window, true, true); })) &&
#endif
            checkpoint("message_loop") && PostMessageW(window, runProbe, 0, 0)) {
            MSG message{};
            while (GetMessageW(&message, nullptr, 0, 0) > 0) {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        if (IsWindow(window)) DestroyWindow(window);
    } else {
        std::printf("{\"event\":\"error\",\"stage\":\"create_host_window\",\"win32_error\":%lu}\n", GetLastError());
    }
    const HRESULT uninitialized = step("OleUninitialize", [] { OleUninitialize(); return S_OK; }, true);
    return SUCCEEDED(uninitialized) ? exitCode : EXIT_FAILURE;
}
