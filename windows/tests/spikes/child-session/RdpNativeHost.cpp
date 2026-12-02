#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <ocidl.h>
#include <olectl.h>
#include <cstdio>
#include <cstdlib>
#include <memory>
#include <new>

namespace {

constexpr CLSID client11 = {0x1DF7C823, 0xB2D4, 0x4B54, {0x97, 0x5A, 0xF2, 0xAC, 0x5D, 0x7C, 0xF8, 0xB8}};
constexpr UINT runProbe = WM_APP + 1;
constexpr wchar_t windowClass[] = L"BackstageE0NativeRdp";
int exitCode = EXIT_FAILURE;

template <typename Action>
HRESULT step(const char* name, Action action) {
    std::printf("{\"event\":\"native_host_stage\",\"stage\":\"%s\"}\n", name);
    const HRESULT hr = action();
    std::printf("{\"event\":\"native_host_result\",\"stage\":\"%s\",\"hresult\":\"0x%08lX\"}\n",
                name, static_cast<unsigned long>(hr));
    return hr;
}

struct ReleaseCom {
    void operator()(IUnknown* value) const { value->Release(); }
};
template <typename Interface> using ComPtr = std::unique_ptr<Interface, ReleaseCom>;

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

bool diagnose(HWND window) {
    ComPtr<IOleClientSite> site(new (std::nothrow) Site(window));
    if (!site) {
        std::puts("{\"event\":\"error\",\"stage\":\"allocate_client_site\"}");
        return false;
    }
    IOleObject* rawControl = nullptr;
    if (FAILED(step("CoCreateInstance", [&] {
            return CoCreateInstance(client11, nullptr, CLSCTX_INPROC_SERVER, IID_IOleObject,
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
    if (passed) {
        IOleInPlaceObject* rawInPlace = nullptr;
        passed = SUCCEEDED(step("QueryInterface_IOleInPlaceObject", [&] {
            return control->QueryInterface(IID_IOleInPlaceObject, reinterpret_cast<void**>(&rawInPlace));
        }));
        ComPtr<IOleInPlaceObject> inPlace(rawInPlace);
        if (passed) {
            HWND child = nullptr;
            passed = SUCCEEDED(step("GetControlWindow", [&] { return inPlace->GetWindow(&child); })) &&
                     child != nullptr && IsChild(window, child);
        }
    }
    if (passed) std::puts("{\"event\":\"native_host_ready\"}");
    if (attached) {
        const HRESULT closed = step("Close", [&] { return control->Close(OLECLOSE_NOSAVE); });
        const HRESULT detached = step("DetachClientSite", [&] { return control->SetClientSite(nullptr); });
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

int main() {
    std::setvbuf(stdout, nullptr, _IONBF, 0);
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
    if (window) {
        ShowWindow(window, SW_SHOWNOACTIVATE);
        std::puts("{\"event\":\"native_host_stage\",\"stage\":\"message_loop\"}");
        if (PostMessageW(window, runProbe, 0, 0)) {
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
    step("OleUninitialize", [] { OleUninitialize(); return S_OK; });
    return exitCode;
}
