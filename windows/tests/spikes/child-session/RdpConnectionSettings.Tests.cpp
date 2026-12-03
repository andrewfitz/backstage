#include "RdpDispatchDiagnostics.h"
#include <cstdlib>
#include <cwchar>

namespace {

class AdvancedSettings final : public IDispatch {
public:
    HRESULT putResult = S_OK;
    HRESULT getResult = S_OK;
    VARTYPE readType = VT_BOOL;
    VARIANT_BOOL readValue = VARIANT_FALSE;
    unsigned writes = 0;

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID, void**) override { return E_NOINTERFACE; }
    ULONG STDMETHODCALLTYPE AddRef() override { return 1; }
    ULONG STDMETHODCALLTYPE Release() override { return 1; }
    HRESULT STDMETHODCALLTYPE GetTypeInfoCount(UINT*) override { return E_NOTIMPL; }
    HRESULT STDMETHODCALLTYPE GetTypeInfo(UINT, LCID, ITypeInfo**) override { return E_NOTIMPL; }

    HRESULT STDMETHODCALLTYPE GetIDsOfNames(REFIID iid, LPOLESTR* names, UINT count, LCID, DISPID* id) override {
        if (iid != IID_NULL || count != 1 || std::wcscmp(names[0], L"EnableCredSspSupport") != 0)
            return DISP_E_UNKNOWNNAME;
        *id = 42;
        return S_OK;
    }

    HRESULT STDMETHODCALLTYPE Invoke(DISPID id, REFIID iid, LCID, WORD flags, DISPPARAMS* args,
                                     VARIANT* result, EXCEPINFO*, UINT*) override {
        if (id != 42 || iid != IID_NULL) return DISP_E_MEMBERNOTFOUND;
        if (flags == DISPATCH_PROPERTYPUT) {
            if (result || args->cArgs != 1 || args->cNamedArgs != 1 ||
                args->rgdispidNamedArgs[0] != DISPID_PROPERTYPUT ||
                args->rgvarg[0].vt != VT_BOOL || args->rgvarg[0].boolVal != VARIANT_TRUE)
                return E_INVALIDARG;
            ++writes;
            return putResult;
        }
        if (flags != DISPATCH_PROPERTYGET || !result || args->cArgs != 0 || args->cNamedArgs != 0)
            return E_INVALIDARG;
        if (FAILED(getResult)) return getResult;
        result->vt = readType;
        if (readType == VT_BOOL) result->boolVal = readValue;
        return S_OK;
    }
};

}  // namespace

int main() {
    AdvancedSettings settings;
    bool enabled = true;
    if (rdp_diagnostics::read_credssp(&settings, enabled) != S_OK || enabled || settings.writes != 0)
        return EXIT_FAILURE;

    if (rdp_diagnostics::enable_credssp(&settings) != S_OK || settings.writes != 1)
        return EXIT_FAILURE;
    // A control can accept a write while reporting false. Only the getter provides evidence.
    if (rdp_diagnostics::read_credssp(&settings, enabled) != S_OK || enabled)
        return EXIT_FAILURE;

    settings.readValue = VARIANT_TRUE;
    if (rdp_diagnostics::read_credssp(&settings, enabled) != S_OK || !enabled)
        return EXIT_FAILURE;

    settings.readValue = 1;
    if (rdp_diagnostics::read_credssp(&settings, enabled) != DISP_E_TYPEMISMATCH)
        return EXIT_FAILURE;

    settings.readType = VT_I4;
    if (rdp_diagnostics::read_credssp(&settings, enabled) != DISP_E_TYPEMISMATCH)
        return EXIT_FAILURE;

    settings.getResult = E_ACCESSDENIED;
    settings.putResult = E_FAIL;
    if (rdp_diagnostics::read_credssp(&settings, enabled) != E_ACCESSDENIED ||
        rdp_diagnostics::enable_credssp(&settings) != E_FAIL)
        return EXIT_FAILURE;

    return EXIT_SUCCESS;
}
