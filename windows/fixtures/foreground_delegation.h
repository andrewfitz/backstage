#pragma once

#include <windows.h>

#include <charconv>
#include <regex>
#include <string>

namespace backstage_fixture {

inline bool DelegateForeground(HWND fixture, const std::string& request,
                               const wchar_t* expected_probe_path) {
  const std::regex shape(
      R"json(\{"hwnd":"([0-9]{1,20})","nonce":"[a-f0-9]{32}","pid":([0-9]{1,10}),"probeBirth":"([0-9]{1,20})","probeHwnd":"([0-9]{1,20})","probePid":([0-9]{1,10})\})json");
  std::smatch fields;
  if (!std::regex_match(request, fields, shape)) return false;
  auto decimal = [&](size_t field, auto& value) {
    const auto text = fields[field].str();
    const auto result = std::from_chars(text.data(), text.data() + text.size(), value);
    return result.ec == std::errc() && result.ptr == text.data() + text.size();
  };
  UINT_PTR fixture_id = 0, probe_id = 0;
  DWORD fixture_pid = 0, probe_pid = 0;
  ULONGLONG birth = 0;
  if (!decimal(1, fixture_id) || !decimal(2, fixture_pid) || !decimal(3, birth) ||
      !decimal(4, probe_id) || !decimal(5, probe_pid) || probe_pid == 0 ||
      probe_pid == ASFW_ANY || fixture_pid != GetCurrentProcessId() ||
      reinterpret_cast<UINT_PTR>(fixture) != fixture_id || GetForegroundWindow() != fixture) {
    return false;
  }
  HWND control = reinterpret_cast<HWND>(probe_id);
  DWORD fixture_owner = 0, control_owner = 0, fixture_session = 0, probe_session = 0;
  wchar_t window_class[64]{}, window_title[64]{};
  if (!GetWindowThreadProcessId(fixture, &fixture_owner) || fixture_owner != fixture_pid ||
      !GetWindowThreadProcessId(control, &control_owner) || control_owner != probe_pid ||
      !IsWindowVisible(control) ||
      !GetClassNameW(control, window_class, 64) ||
      !GetWindowTextW(control, window_title, 64) ||
      std::wstring(window_class) != L"BackstageSensesTestWindow" ||
      std::wstring(window_title) != L"Senses foreground control" ||
      !ProcessIdToSessionId(fixture_pid, &fixture_session) ||
      !ProcessIdToSessionId(probe_pid, &probe_session) || fixture_session != probe_session) {
    return false;
  }
  HANDLE probe = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, probe_pid);
  if (!probe) return false;
  FILETIME created{}, exited{}, kernel{}, user{};
  wchar_t image[1024]{};
  DWORD length = 1024;
  const bool verified =
      GetProcessTimes(probe, &created, &exited, &kernel, &user) &&
      (static_cast<ULONGLONG>(created.dwHighDateTime) << 32 | created.dwLowDateTime) == birth &&
      QueryFullProcessImageNameW(probe, 0, image, &length) &&
      _wcsicmp(image, expected_probe_path) == 0 &&
      WaitForSingleObject(probe, 0) == WAIT_TIMEOUT &&
      GetWindowThreadProcessId(control, &control_owner) && control_owner == probe_pid &&
      GetForegroundWindow() == fixture;
  const bool granted = verified && AllowSetForegroundWindow(probe_pid);
  CloseHandle(probe);
  return granted;
}

}  // namespace backstage_fixture
