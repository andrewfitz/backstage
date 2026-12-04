#include <windows.h>
#include <delayimp.h>
#include <node_api.h>

#include <cstring>
#include <string>

#include "../foreground_delegation.h"

namespace {

const wchar_t* ExpectedProbe() {
  wchar_t image[1024]{};
  const DWORD length = GetModuleFileNameW(nullptr, image, 1024);
  if (!length || length == 1024) return nullptr;
  if (_wcsicmp(image, LR"(C:\Program Files\BackstageSensesElectronDelegate\fixtures\electron\electron.exe)") == 0) {
    return LR"(C:\Program Files\BackstageSensesElectronDelegate\senses-probe.exe)";
  }
  if (_wcsicmp(image, LR"(C:\Program Files\BackstageSensesElectronDelegateV2\fixtures\electron\electron.exe)") == 0) {
    return LR"(C:\Program Files\BackstageSensesElectronDelegateV2\senses-probe.exe)";
  }
  if (_wcsicmp(image, LR"(C:\Program Files\BackstageSensesElectronDelegateV3\fixtures\electron\electron.exe)") == 0) {
    return LR"(C:\Program Files\BackstageSensesElectronDelegateV3\senses-probe.exe)";
  }
  return nullptr;
}

FARPROC WINAPI LoadElectron(unsigned notification, PDelayLoadInfo info) {
  if (notification == dliNotePreLoadLibrary && _stricmp(info->szDll, "node.exe") == 0) {
    return reinterpret_cast<FARPROC>(GetModuleHandleW(nullptr));
  }
  return nullptr;
}

napi_value Delegate(napi_env env, napi_callback_info info) {
  bool granted = false;
  size_t argc = 2, handle_size = 0, length = 0;
  void* handle = nullptr;
  napi_value args[2]{};
  char request[384]{};
  if (napi_get_cb_info(env, info, &argc, args, nullptr, nullptr) == napi_ok &&
      argc == 2 && napi_get_buffer_info(env, args[0], &handle, &handle_size) == napi_ok &&
      handle_size == sizeof(HWND) &&
      napi_get_value_string_utf8(env, args[1], request, sizeof request, &length) == napi_ok &&
      length > 0 && length < sizeof request - 1) {
    HWND fixture{};
    std::memcpy(&fixture, handle, sizeof fixture);
    if (const auto* probe = ExpectedProbe()) {
      granted = backstage_fixture::DelegateForeground(fixture, std::string(request, length), probe);
    }
  }
  napi_value result{};
  napi_get_boolean(env, granted, &result);
  return result;
}

}  // namespace

extern "C" const PfnDliHook __pfnDliNotifyHook2 = LoadElectron;

NAPI_MODULE_INIT() {
  napi_value delegate{};
  if (napi_create_function(env, "delegate", NAPI_AUTO_LENGTH, Delegate, nullptr, &delegate) != napi_ok ||
      napi_set_named_property(env, exports, "delegate", delegate) != napi_ok) return nullptr;
  return exports;
}
