#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <ocidl.h>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>

namespace {

struct RdpClass {
    const char* number;
    CLSID id;
};

constexpr RdpClass classes[] = {
    {"12", {0x3F859AA3, 0xC2D4, 0x4FAA, {0xB0, 0xE4, 0xFD, 0x0C, 0x9C, 0x4E, 0x5E, 0x3A}}},
    {"11", {0x1DF7C823, 0xB2D4, 0x4B54, {0x97, 0x5A, 0xF2, 0xAC, 0x5D, 0x7C, 0xF8, 0xB8}}},
    {"10", {0xA0C63C30, 0xF08D, 0x4AB4, {0x90, 0x7C, 0x34, 0x90, 0x5D, 0x77, 0x0C, 0x7D}}},
};
constexpr IID extendedSettings = {0x302D8188, 0x0052, 0x4807, {0x80, 0x6A, 0x36, 0x2B, 0x62, 0x8F, 0x9A, 0xC5}};
constexpr IID rdpEvents = {0x336D5562, 0xEFA8, 0x482E, {0x8C, 0xB3, 0xC5, 0xC0, 0xFC, 0x7A, 0x7D, 0xB6}};
static_assert(CLSCTX_INPROC_SERVER == 1);

const char* json_bool(bool value) { return value ? "true" : "false"; }

void report_hr(const char* operation, HRESULT hr) {
    std::printf("{\"event\":\"com_result\",\"operation\":\"%s\",\"hresult\":\"0x%08lX\"}\n",
                operation, static_cast<unsigned long>(hr));
}

const char* threading_model(const wchar_t* value) {
    if (_wcsicmp(value, L"Apartment") == 0) return "Apartment";
    if (_wcsicmp(value, L"Both") == 0) return "Both";
    if (_wcsicmp(value, L"Free") == 0) return "Free";
    if (_wcsicmp(value, L"Neutral") == 0) return "Neutral";
    return "unspecified";
}

void report_registration(HKEY root, const wchar_t* path, REGSAM view, const char* hive, const char* viewName) {
    HKEY key = nullptr;
    const LSTATUS opened = RegOpenKeyExW(root, path, 0, KEY_QUERY_VALUE | view, &key);
    LSTATUS serverStatus = opened;
    wchar_t server[MAX_PATH] = {};
    wchar_t threading[16] = {};
    if (opened == ERROR_SUCCESS) {
        DWORD bytes = sizeof(server);
        serverStatus = RegGetValueW(key, nullptr, nullptr,
                                    RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_ZEROONFAILURE, nullptr, server, &bytes);
        bytes = sizeof(threading);
        RegGetValueW(key, nullptr, L"ThreadingModel", RRF_RT_REG_SZ | RRF_ZEROONFAILURE, nullptr, threading, &bytes);
        RegCloseKey(key);
    }
    std::wstring value = server;
    if (value.size() >= 2 && value.front() == L'"' && value.back() == L'"')
        value = value.substr(1, value.size() - 2);
    const auto lastSeparator = value.find_last_of(L"\\/");
    const auto filename = lastSeparator == std::wstring::npos ? value : value.substr(lastSeparator + 1);
    std::printf("{\"event\":\"registry\",\"hive\":\"%s\",\"view\":\"%s\","
                "\"open_status\":%ld,\"server_status\":%ld,\"uses_mstscax\":%s,\"threading_model\":\"%s\"}\n",
                hive, viewName, opened, serverStatus,
                json_bool(serverStatus == ERROR_SUCCESS && _wcsicmp(filename.c_str(), L"mstscax.dll") == 0),
                threading_model(threading));
}

void report_registrations(REFCLSID clsid) {
    wchar_t guid[39];
    StringFromGUID2(clsid, guid, static_cast<int>(sizeof(guid) / sizeof(guid[0])));
    const std::wstring clsidPath = std::wstring(L"CLSID\\") + guid + L"\\InprocServer32";
    const std::wstring classesPath = L"SOFTWARE\\Classes\\" + clsidPath;
    constexpr struct { const char* name; REGSAM flag; } views[] = {
        {"process", 0}, {"64", KEY_WOW64_64KEY}, {"32", KEY_WOW64_32KEY},
    };
    for (const auto& view : views) {
        report_registration(HKEY_CLASSES_ROOT, clsidPath.c_str(), view.flag, "merged", view.name);
        report_registration(HKEY_LOCAL_MACHINE, classesPath.c_str(), view.flag, "machine", view.name);
        report_registration(HKEY_CURRENT_USER, classesPath.c_str(), view.flag, "user", view.name);
    }
}

void report_elevation() {
    HANDLE token = nullptr;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token))
        return;
    TOKEN_ELEVATION_TYPE type{};
    DWORD bytes = 0;
    if (GetTokenInformation(token, TokenElevationType, &type, sizeof(type), &bytes))
        std::printf("{\"event\":\"process_token\",\"elevation_type\":%u}\n", static_cast<unsigned>(type));
    CloseHandle(token);
}

void report_interfaces(IUnknown* control) {
    void* settings = nullptr;
    HRESULT hr = control->QueryInterface(extendedSettings, &settings);
    report_hr("QueryInterface_IMsRdpExtendedSettings", hr);
    if (SUCCEEDED(hr)) static_cast<IUnknown*>(settings)->Release();

    IDispatch* dispatch = nullptr;
    hr = control->QueryInterface(IID_IDispatch, reinterpret_cast<void**>(&dispatch));
    report_hr("QueryInterface_IDispatch", hr);
    if (SUCCEEDED(hr)) {
        wchar_t name[] = L"AdvancedSettings9";
        LPOLESTR names[] = {name};
        DISPID id = DISPID_UNKNOWN;
        report_hr("GetIDsOfNames_AdvancedSettings9", dispatch->GetIDsOfNames(IID_NULL, names, 1, LOCALE_USER_DEFAULT, &id));
        dispatch->Release();
    }

    IConnectionPointContainer* events = nullptr;
    hr = control->QueryInterface(IID_IConnectionPointContainer, reinterpret_cast<void**>(&events));
    report_hr("QueryInterface_IConnectionPointContainer", hr);
    if (SUCCEEDED(hr)) {
        IConnectionPoint* source = nullptr;
        hr = events->FindConnectionPoint(rdpEvents, &source);
        report_hr("FindConnectionPoint_IMsTscAxEvents", hr);
        if (SUCCEEDED(hr)) source->Release();
        events->Release();
    }
}

void test_factory(REFCLSID clsid) {
    IClassFactory* factory = nullptr;
    std::puts("{\"event\":\"com_start\",\"operation\":\"CoGetClassObject_IClassFactory\"}");
    HRESULT hr = CoGetClassObject(clsid, CLSCTX_INPROC_SERVER, nullptr, IID_IClassFactory,
                                 reinterpret_cast<void**>(&factory));
    report_hr("CoGetClassObject_IClassFactory", hr);
    if (SUCCEEDED(hr)) factory->Release();

    IClassFactory2* licensedFactory = nullptr;
    std::puts("{\"event\":\"com_start\",\"operation\":\"CoGetClassObject_IClassFactory2\"}");
    hr = CoGetClassObject(clsid, CLSCTX_INPROC_SERVER, nullptr, IID_IClassFactory2,
                          reinterpret_cast<void**>(&licensedFactory));
    report_hr("CoGetClassObject_IClassFactory2", hr);
    if (SUCCEEDED(hr)) {
        LICINFO license = {sizeof(LICINFO), FALSE, FALSE};
        hr = licensedFactory->GetLicInfo(&license);
        report_hr("IClassFactory2_GetLicInfo", hr);
        if (SUCCEEDED(hr)) {
            std::printf("{\"event\":\"license\",\"machine_licensed\":%s,\"runtime_key_available\":%s}\n",
                        json_bool(license.fLicVerified != FALSE), json_bool(license.fRuntimeKeyAvail != FALSE));
        }
        licensedFactory->Release();
    }

    IUnknown* control = nullptr;
    std::puts("{\"event\":\"com_start\",\"operation\":\"CoCreateInstance_IUnknown\"}");
    hr = CoCreateInstance(clsid, nullptr, CLSCTX_INPROC_SERVER, IID_IUnknown,
                          reinterpret_cast<void**>(&control));
    report_hr("CoCreateInstance_IUnknown", hr);
    std::printf("{\"event\":\"loaded_module\",\"mstscax_loaded\":%s}\n",
                json_bool(GetModuleHandleW(L"mstscax.dll") != nullptr));
    if (SUCCEEDED(hr)) {
        report_interfaces(control);
        control->Release();
    }
}

}  // namespace

int main(int argc, char** argv) {
    std::setvbuf(stdout, nullptr, _IONBF, 0);
    const RdpClass* selected = nullptr;
    if (argc == 2) {
        for (const auto& entry : classes) {
            if (std::strcmp(argv[1], entry.number) == 0)
                selected = &entry;
        }
    }
    if (!selected) {
        std::puts("{\"event\":\"error\",\"stage\":\"expected_client_class_12_11_or_10\"}");
        return EXIT_FAILURE;
    }

    DWORD session = 0;
    USHORT processMachine = 0;
    USHORT nativeMachine = 0;
    if (!ProcessIdToSessionId(GetCurrentProcessId(), &session) || session == 0 ||
        session != WTSGetActiveConsoleSessionId() ||
        !IsWow64Process2(GetCurrentProcess(), &processMachine, &nativeMachine)) {
        std::puts("{\"event\":\"error\",\"stage\":\"require_active_console\"}");
        return EXIT_FAILURE;
    }
    std::printf("{\"event\":\"preflight\",\"client_class\":%s,\"clsctx\":%u,\"session_id\":%lu,"
                "\"process_machine\":\"0x%04X\",\"native_machine\":\"0x%04X\"}\n",
                selected->number, static_cast<unsigned>(CLSCTX_INPROC_SERVER), session,
                static_cast<unsigned>(processMachine == 0 ? nativeMachine : processMachine),
                static_cast<unsigned>(nativeMachine));

    report_elevation();
    report_registrations(selected->id);
    const HRESULT hr = OleInitialize(nullptr);
    report_hr("OleInitialize", hr);
    if (FAILED(hr)) return EXIT_FAILURE;
    test_factory(selected->id);
    OleUninitialize();
    std::puts("{\"event\":\"complete\"}");
    return EXIT_SUCCESS;
}
