#pragma once

#include <windows.h>
#include <oleauto.h>
#include <cstdio>
#include <memory>

namespace rdp_diagnostics {

struct ReleaseCom {
    void operator()(IUnknown* value) const { value->Release(); }
};
template <typename Interface> using ComPtr = std::unique_ptr<Interface, ReleaseCom>;

struct Bstr {
    BSTR value = nullptr;
    ~Bstr() { SysFreeString(value); }
    Bstr() = default;
    Bstr(const Bstr&) = delete;
    Bstr& operator=(const Bstr&) = delete;
};

struct Value {
    VARIANT data;
    Value() { VariantInit(&data); }
    ~Value() { VariantClear(&data); }
    Value(const Value&) = delete;
    Value& operator=(const Value&) = delete;
};

inline HRESULT invoke(IDispatch* object, const wchar_t* name, WORD flags, VARIANT* value = nullptr) {
    LPOLESTR member = const_cast<LPOLESTR>(name);
    DISPID id = DISPID_UNKNOWN;
    HRESULT hr = object->GetIDsOfNames(IID_NULL, &member, 1, LOCALE_USER_DEFAULT, &id);
    if (FAILED(hr)) return hr;
    const bool put = flags == DISPATCH_PROPERTYPUT;
    DISPID propertyPut = DISPID_PROPERTYPUT;
    DISPPARAMS args = {put ? value : nullptr, put ? &propertyPut : nullptr, put ? 1u : 0u, put ? 1u : 0u};
    return object->Invoke(id, IID_NULL, LOCALE_USER_DEFAULT, flags, &args, put ? nullptr : value, nullptr, nullptr);
}

inline constexpr wchar_t credSspSupport[] = L"EnableCredSspSupport";

inline HRESULT read_credssp(IDispatch* advanced, bool& enabled) {
    Value current;
    const HRESULT hr = invoke(advanced, credSspSupport, DISPATCH_PROPERTYGET, &current.data);
    if (FAILED(hr)) return hr;
    if (current.data.vt != VT_BOOL) return DISP_E_TYPEMISMATCH;
    if (current.data.boolVal != VARIANT_FALSE && current.data.boolVal != VARIANT_TRUE)
        return DISP_E_TYPEMISMATCH;
    enabled = current.data.boolVal == VARIANT_TRUE;
    return S_OK;
}

inline HRESULT enable_credssp(IDispatch* advanced) {
    Value value;
    value.data.vt = VT_BOOL;
    value.data.boolVal = VARIANT_TRUE;
    return invoke(advanced, credSspSupport, DISPATCH_PROPERTYPUT, &value.data);
}

struct ExceptionInfo {
    EXCEPINFO value{};
    ~ExceptionInfo() {
        SysFreeString(value.bstrSource);
        SysFreeString(value.bstrDescription);
        SysFreeString(value.bstrHelpFile);
    }
    ExceptionInfo() = default;
    ExceptionInfo(const ExceptionInfo&) = delete;
    ExceptionInfo& operator=(const ExceptionInfo&) = delete;
};

inline void write_bstr(FILE* file, BSTR value) {
    if (!value) {
        std::fputs("null", file);
        return;
    }

    std::fputc('"', file);
    const UINT length = SysStringLen(value);
    for (UINT i = 0; i < length; ++i) {
        const unsigned ch = static_cast<unsigned>(value[i]);
        if (ch == '"' || ch == '\\') {
            std::fputc('\\', file);
            std::fputc(static_cast<int>(ch), file);
        } else if (ch < 0x20 || ch > 0x7E) {
            // Preserve the UTF-16 code units, including embedded NULs and surrogate pairs.
            std::fprintf(file, "\\u%04X", ch);
        } else {
            std::fputc(static_cast<int>(ch), file);
        }
    }
    std::fputc('"', file);
}

inline void write_guid(FILE* file, REFGUID guid, HRESULT hr) {
    wchar_t text[39]{};
    if (SUCCEEDED(hr) && StringFromGUID2(guid, text, static_cast<int>(sizeof(text) / sizeof(text[0]))))
        std::fprintf(file, "\"%ls\"", text);
    else
        std::fputs("null", file);
}

struct ErrorDetails {
    const bool present;
    GUID guid{};
    Bstr source, description, helpFile;
    DWORD helpContext = 0;
    HRESULT guidHr = E_NOINTERFACE;
    HRESULT sourceHr = E_NOINTERFACE;
    HRESULT descriptionHr = E_NOINTERFACE;
    HRESULT fileHr = E_NOINTERFACE;
    HRESULT contextHr = E_NOINTERFACE;

    explicit ErrorDetails(IErrorInfo* error) : present(error != nullptr) {
        if (!error) return;
        guidHr = error->GetGUID(&guid);
        sourceHr = error->GetSource(&source.value);
        descriptionHr = error->GetDescription(&description.value);
        fileHr = error->GetHelpFile(&helpFile.value);
        contextHr = error->GetHelpContext(&helpContext);
    }
};

inline void write_error_info(FILE* file, const ErrorDetails& error) {
    if (!error.present) {
        std::fputs("null", file);
        return;
    }
    std::fputs("{\"guid\":", file);
    write_guid(file, error.guid, error.guidHr);
    std::fputs(",\"source\":", file);
    write_bstr(file, error.source.value);
    std::fputs(",\"description\":", file);
    write_bstr(file, error.description.value);
    std::fputs(",\"help_file\":", file);
    write_bstr(file, error.helpFile.value);
    std::fprintf(file, ",\"help_context\":%lu,\"guid_hresult\":\"0x%08lX\",\"source_hresult\":\"0x%08lX\","
                       "\"description_hresult\":\"0x%08lX\",\"help_file_hresult\":\"0x%08lX\","
                       "\"help_context_hresult\":\"0x%08lX\"}",
                 error.helpContext, static_cast<unsigned long>(error.guidHr), static_cast<unsigned long>(error.sourceHr),
                 static_cast<unsigned long>(error.descriptionHr), static_cast<unsigned long>(error.fileHr),
                 static_cast<unsigned long>(error.contextHr));
}

inline void write_support_info(FILE* file, IDispatch* client) {
    constexpr IID mstscAx = {0x8C11EFAE, 0x92C3, 0x11D1, {0xBC, 0x1E, 0x00, 0xC0, 0x4F, 0xA3, 0x14, 0x89}};
    ISupportErrorInfo* rawSupport = nullptr;
    const HRESULT supportHr = client->QueryInterface(IID_ISupportErrorInfo, reinterpret_cast<void**>(&rawSupport));
    ComPtr<ISupportErrorInfo> support(rawSupport);
    std::fprintf(file, "{\"query_hresult\":\"0x%08lX\"", static_cast<unsigned long>(supportHr));
    if (support) {
        ITypeInfo* rawType = nullptr;
        const HRESULT typeHr = client->GetTypeInfo(0, LOCALE_USER_DEFAULT, &rawType);
        ComPtr<ITypeInfo> type(rawType);
        GUID dispatchType{};
        HRESULT attrHr = E_NOINTERFACE;
        bool hasDispatchType = false;
        if (type) {
            TYPEATTR* attributes = nullptr;
            attrHr = type->GetTypeAttr(&attributes);
            if (SUCCEEDED(attrHr) && attributes) {
                dispatchType = attributes->guid;
                hasDispatchType = true;
                type->ReleaseTypeAttr(attributes);
            }
        }
        const HRESULT dispatchHr = support->InterfaceSupportsErrorInfo(IID_IDispatch);
        const HRESULT mstscHr = support->InterfaceSupportsErrorInfo(mstscAx);
        std::fprintf(file, ",\"idispatch_hresult\":\"0x%08lX\",\"imstscax_hresult\":\"0x%08lX\","
                           "\"type_info_hresult\":\"0x%08lX\",\"type_attr_hresult\":\"0x%08lX\",\"dispatch_type\":",
                     static_cast<unsigned long>(dispatchHr), static_cast<unsigned long>(mstscHr),
                     static_cast<unsigned long>(typeHr), static_cast<unsigned long>(attrHr));
        write_guid(file, dispatchType, hasDispatchType ? S_OK : E_NOINTERFACE);
        if (hasDispatchType) {
            const HRESULT declaredHr = support->InterfaceSupportsErrorInfo(dispatchType);
            std::fprintf(file, ",\"declared_interface_hresult\":\"0x%08lX\"", static_cast<unsigned long>(declaredHr));
        }
    }
    std::fputc('}', file);
}

inline HRESULT connect(IDispatch* client, const wchar_t* reportPath) {
    wchar_t name[] = L"Connect";
    LPOLESTR member = name;
    DISPID id = DISPID_UNKNOWN;
    HRESULT hr = client->GetIDsOfNames(IID_NULL, &member, 1, LOCALE_USER_DEFAULT, &id);
    if (FAILED(hr)) return hr;

    ExceptionInfo exception;
    UINT argumentError = static_cast<UINT>(-1);
    DISPPARAMS arguments{};
    const HRESULT clearHr = SetErrorInfo(0, nullptr);
    hr = client->Invoke(id, IID_NULL, LOCALE_USER_DEFAULT, DISPATCH_METHOD, &arguments, nullptr,
                        &exception.value, &argumentError);
    if (SUCCEEDED(hr)) return hr;

    // Take ownership of the thread's error object before any other COM call.
    IErrorInfo* rawError = nullptr;
    const HRESULT errorHr = GetErrorInfo(0, &rawError);
    ComPtr<IErrorInfo> error(rawError);
    std::printf("{\"event\":\"native_connect_dispatch_failure\",\"hresult\":\"0x%08lX\","
                "\"thread_error_hresult\":\"0x%08lX\"}\n",
                static_cast<unsigned long>(hr), static_cast<unsigned long>(errorHr));
    const ErrorDetails errorDetails(error.get());
    auto& detail = exception.value;
    const bool deferred = hr == DISP_E_EXCEPTION && detail.pfnDeferredFillIn != nullptr;
    const HRESULT fillHr = deferred ? detail.pfnDeferredFillIn(&detail) : S_FALSE;

    // The public trace contains numeric fields only. ActiveX-provided text stays in the private report.
    std::printf("{\"event\":\"native_connect_com_error\",\"hresult\":\"0x%08lX\","
                "\"exception_scode\":\"0x%08lX\",\"exception_wcode\":%u,\"thread_error_hresult\":\"0x%08lX\"}\n",
                static_cast<unsigned long>(hr), static_cast<unsigned long>(detail.scode),
                static_cast<unsigned>(detail.wCode), static_cast<unsigned long>(errorHr));
    FILE* file = nullptr;
    if (_wfopen_s(&file, reportPath, L"wb") == 0 && file) {
        std::fprintf(file, "{\"invoke_hresult\":\"0x%08lX\",\"clear_error_hresult\":\"0x%08lX\",\"argument_error\":",
                     static_cast<unsigned long>(hr), static_cast<unsigned long>(clearHr));
        if (argumentError == static_cast<UINT>(-1)) std::fputs("null", file);
        else std::fprintf(file, "%u", argumentError);
        std::fprintf(file, ",\"excepinfo\":{\"wcode\":%u,\"scode\":\"0x%08lX\",\"help_context\":%lu,"
                           "\"deferred\":%s,\"deferred_hresult\":\"0x%08lX\",\"source\":",
                     static_cast<unsigned>(detail.wCode), static_cast<unsigned long>(detail.scode), detail.dwHelpContext,
                     deferred ? "true" : "false", static_cast<unsigned long>(fillHr));
        write_bstr(file, detail.bstrSource);
        std::fputs(",\"description\":", file);
        write_bstr(file, detail.bstrDescription);
        std::fputs(",\"help_file\":", file);
        write_bstr(file, detail.bstrHelpFile);
        std::fprintf(file, "},\"get_error_info_hresult\":\"0x%08lX\",\"error_info\":", static_cast<unsigned long>(errorHr));
        write_error_info(file, errorDetails);
        std::fputs(",\"support_error_info\":", file);
        std::fflush(file); // Preserve immediate details if a support query hits the watchdog.
        write_support_info(file, client);
        std::fputs("}\n", file);
        const bool writeFailed = std::ferror(file) != 0;
        if (std::fclose(file) != 0 || writeFailed)
            std::puts("{\"event\":\"error\",\"stage\":\"native_com_report_write_failed\"}");
    } else {
        std::puts("{\"event\":\"error\",\"stage\":\"native_com_report_write_failed\"}");
    }
    return hr;
}

} // namespace rdp_diagnostics
