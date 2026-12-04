#pragma once

#include <windows.h>
#include <shellapi.h>

#include <regex>
#include <string>

#include "foreground_delegation.h"

namespace backstage_fixture {

constexpr UINT_PTR kYieldTimer = 0x42594c44;
inline std::wstring yield_request;
inline ULONGLONG yield_deadline;
inline bool delegate_foreground;
inline unsigned delegate_version = 1;

inline void ArmYield(HWND hwnd) {
  int count = 0;
  auto args = CommandLineToArgvW(GetCommandLineW(), &count);
  if (!args) return;
  const std::wstring prefix = L"--backstage-yield-request=";
  const std::wstring delegate_prefix = L"--backstage-delegate-request=";
  const std::wregex path(
      LR"(C:\\BackstageE0\\senses-framework-flutter-yield-results\\run-[a-f0-9]{32}\\flutter-(uia-invoke|posted-click)\\fixture-yield\.json)",
      std::regex::icase);
  const std::wregex delegate_path(
      LR"(C:\\BackstageE0\\senses-flutter-delegate(?:-v([23]))?-results\\run-[a-f0-9]{32}\\flutter-(uia-invoke|posted-click)\\fixture-delegate\.json)",
      std::regex::icase);
  for (int index = 1; index < count; ++index) {
    const std::wstring argument(args[index]);
    if (argument.compare(0, delegate_prefix.size(), delegate_prefix) == 0) {
      const auto candidate = argument.substr(delegate_prefix.size());
      std::wsmatch scope;
      if (std::regex_match(candidate, scope, delegate_path)) {
        yield_request = candidate;
        delegate_foreground = true;
        delegate_version = scope[1].matched ? static_cast<unsigned>(*scope[1].first - L'0') : 1;
      }
    } else if (argument.compare(0, prefix.size(), prefix) == 0) {
      const auto candidate = argument.substr(prefix.size());
      if (std::regex_match(candidate, path)) {
        yield_request = candidate;
        delegate_foreground = false;
      }
    }
  }
  LocalFree(args);
  if (!yield_request.empty()) {
    yield_deadline = GetTickCount64() + 20000;
    SetTimer(hwnd, kYieldTimer, 25, nullptr);
  }
}

inline bool HandleYield(HWND hwnd, UINT message, WPARAM timer) {
  if (message != WM_TIMER || timer != kYieldTimer || yield_request.empty()) {
    return false;
  }
  if (GetTickCount64() >= yield_deadline) {
    KillTimer(hwnd, kYieldTimer);
    yield_request.clear();
    return true;
  }
  HANDLE file = CreateFileW(yield_request.c_str(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE,
                           nullptr, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, nullptr);
  if (file == INVALID_HANDLE_VALUE) return true;
  char buffer[256]{};
  DWORD count = 0;
  const bool read = ReadFile(file, buffer, sizeof buffer, &count, nullptr) != 0;
  CloseHandle(file);
  if (!read || count == 0 || count == sizeof buffer || buffer[count - 1] != '}') {
    return true;
  }
  KillTimer(hwnd, kYieldTimer);
  const auto acknowledgement = yield_request + L".ack";
  yield_request.clear();
  const std::string proof(buffer, count);
  const std::regex expected("\\{\"hwnd\":\"" + std::to_string(reinterpret_cast<UINT_PTR>(hwnd)) +
                            "\",\"nonce\":\"[a-f0-9]{32}\",\"pid\":" +
                            std::to_string(GetCurrentProcessId()) + "\\}");
  if (delegate_foreground) {
    constexpr const wchar_t* probes[] = {
        LR"(C:\Program Files\BackstageSensesFlutterDelegate\senses-probe.exe)",
        LR"(C:\Program Files\BackstageSensesFlutterDelegateV2\senses-probe.exe)",
        LR"(C:\Program Files\BackstageSensesFlutterDelegateV3\senses-probe.exe)",
    };
    const auto* probe = probes[delegate_version - 1];
    if (!DelegateForeground(hwnd, proof, probe)) return true;
  } else {
    if (!std::regex_match(proof, expected) || GetForegroundWindow() != hwnd) return true;
    ShowWindow(hwnd, SW_HIDE);
    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
  }
  file = CreateFileW(acknowledgement.c_str(), GENERIC_WRITE, FILE_SHARE_READ, nullptr,
                     CREATE_NEW, FILE_ATTRIBUTE_NORMAL, nullptr);
  if (file != INVALID_HANDLE_VALUE) {
    DWORD written = 0;
    WriteFile(file, buffer, count, &written, nullptr);
    CloseHandle(file);
  }
  return true;
}

}  // namespace backstage_fixture
