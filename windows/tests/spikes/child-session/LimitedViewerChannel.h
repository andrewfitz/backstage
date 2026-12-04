#pragma once

#include <windows.h>
#include <charconv>
#include <cstring>
#include <string>
#include <vector>
#ifdef BACKSTAGE_E5_FRAME_HOLD
#include <cstdint>
#endif

namespace limited_viewer {

struct Handle {
    HANDLE value = nullptr;
    Handle() = default;
    ~Handle() { if (value && value != INVALID_HANDLE_VALUE) CloseHandle(value); }
    Handle(const Handle&) = delete;
    Handle& operator=(const Handle&) = delete;
};

inline bool read_token(HANDLE token, TOKEN_INFORMATION_CLASS kind, std::vector<BYTE>& data) {
    DWORD size = 0;
    GetTokenInformation(token, kind, nullptr, 0, &size);
    if (!size || size > 65536) return false;
    data.resize(size);
    return GetTokenInformation(token, kind, data.data(), size, &size) != FALSE;
}

inline bool check_token(HANDLE token, DWORD expectedLevel, bool elevated, std::vector<BYTE>& user) {
    DWORD size = 0;
    TOKEN_ELEVATION elevation{};
    if (!GetTokenInformation(token, TokenElevation, &elevation, sizeof(elevation), &size) ||
        (elevation.TokenIsElevated != 0) != elevated)
        return false;
    std::vector<BYTE> integrity;
    if (!read_token(token, TokenIntegrityLevel, integrity) || !read_token(token, TokenUser, user)) return false;
    PSID label = reinterpret_cast<const TOKEN_MANDATORY_LABEL*>(integrity.data())->Label.Sid;
    if (!IsValidSid(label)) return false;
    BYTE count = *GetSidSubAuthorityCount(label);
    return count && *GetSidSubAuthority(label, count - 1) == expectedLevel;
}

template <typename Integer>
bool parse_number(const char* text, Integer& value) {
    const char* end = text + std::strlen(text);
    const auto parsed = std::from_chars(text, end, value);
    return parsed.ec == std::errc() && parsed.ptr == end && value != 0;
}

class Channel {
public:
    bool open(const std::wstring& runId, const char* pidText, const char* createdText) {
        DWORD expectedPid = 0;
        ULONGLONG expectedStart = 0;
        if (!parse_number(pidText, expectedPid) || !parse_number(createdText, expectedStart)) return false;

        const std::wstring name = L"\\\\.\\pipe\\Backstage.E0.ChildSession." + runId;
        pipe_.value = CreateFileW(name.c_str(), GENERIC_READ | FILE_WRITE_DATA, 0, nullptr, OPEN_EXISTING,
                                  SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, nullptr);
        ULONG serverPid = 0;
        if (pipe_.value == INVALID_HANDLE_VALUE || !GetNamedPipeServerProcessId(pipe_.value, &serverPid) ||
            serverPid != expectedPid)
            return false;

        supervisor_.value = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, serverPid);
        FILETIME creation{}, exit{}, kernel{}, user{};
        if (!supervisor_.value || !GetProcessTimes(supervisor_.value, &creation, &exit, &kernel, &user)) return false;
        const ULONGLONG started = (static_cast<ULONGLONG>(creation.dwHighDateTime) << 32) | creation.dwLowDateTime;
        if (started != expectedStart || !active()) return false;

        DWORD ours = 0, theirs = 0;
        if (!ProcessIdToSessionId(GetCurrentProcessId(), &ours) || !ProcessIdToSessionId(serverPid, &theirs) ||
            ours == 0 || ours != theirs || ours != WTSGetActiveConsoleSessionId() || !matching_executable())
            return false;

        Handle selfToken, serverToken;
        std::vector<BYTE> selfUser, serverUser;
        if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &selfToken.value) ||
            !OpenProcessToken(supervisor_.value, TOKEN_QUERY, &serverToken.value) ||
            !check_token(selfToken.value, SECURITY_MANDATORY_MEDIUM_RID, false, selfUser) ||
            !check_token(serverToken.value, SECURITY_MANDATORY_HIGH_RID, true, serverUser))
            return false;
        return EqualSid(reinterpret_cast<const TOKEN_USER*>(selfUser.data())->User.Sid,
                        reinterpret_cast<const TOKEN_USER*>(serverUser.data())->User.Sid) != FALSE;
    }

    bool active() const { return WaitForSingleObject(supervisor_.value, 0) == WAIT_TIMEOUT; }
    HANDLE pipe() const { return pipe_.value; }

    bool report(char status) const {
        DWORD written = 0;
        return active() && WriteFile(pipe(), &status, 1, &written, nullptr) && written == 1;
    }
#ifdef BACKSTAGE_E5_FRAME_HOLD
    bool report_frame_target(HWND window, DWORD width, DWORD height) const {
        // Type byte, then the HWND, width and height in Windows little-endian order.
        static_assert(sizeof(std::uint64_t) == 8 && sizeof(DWORD) == 4);
        const std::uint64_t hwnd = reinterpret_cast<std::uintptr_t>(window);
        BYTE packet[17]{'W'};
        std::memcpy(packet + 1, &hwnd, sizeof(hwnd));
        std::memcpy(packet + 9, &width, sizeof(width));
        std::memcpy(packet + 13, &height, sizeof(height));
        DWORD written = 0;
        return active() && WriteFile(pipe(), packet, sizeof(packet), &written, nullptr) && written == sizeof(packet);
    }
#endif

private:
    bool matching_executable() const {
        wchar_t worker[MAX_PATH], server[MAX_PATH];
        const DWORD workerLength = GetModuleFileNameW(nullptr, worker, MAX_PATH);
        DWORD serverLength = MAX_PATH;
        if (!workerLength || workerLength >= MAX_PATH ||
            !QueryFullProcessImageNameW(supervisor_.value, 0, server, &serverLength))
            return false;
        std::wstring expected(worker, workerLength);
        const auto separator = expected.find_last_of(L'\\');
        if (separator == std::wstring::npos) return false;
        expected.replace(separator + 1, std::wstring::npos, L"ChildSessionProbe.exe");
        return _wcsicmp(server, expected.c_str()) == 0;
    }

    Handle pipe_;
    Handle supervisor_;
};

} // namespace limited_viewer
