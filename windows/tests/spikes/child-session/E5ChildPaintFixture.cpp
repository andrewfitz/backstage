#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <wtsapi32.h>

#include <charconv>
#include <cstdio>
#include <cstdlib>
#include <cwchar>

#include "E5ChildPaintProtocol.h"
#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
#include <aclapi.h>
#include <shlobj.h>
#include <iterator>
#include "E5ChildInvitation.h"
#include "LimitedViewerChannel.h"
#endif

namespace {

constexpr wchar_t windowClass[] = L"BackstageE5ChildPaint";
constexpr int origin = 64;
constexpr int extent = 320;
#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
HANDLE rendezvousOutput = nullptr;
#endif

struct Paint {
    e5_paint::Samples colors{};
    bool succeeded = false;
};

template <typename Integer>
bool parse_positive(std::string_view text, Integer& number) {
    const char* const end = text.data() + text.size();
    const auto parsed = std::from_chars(text.data(), end, number);
    return parsed.ec == std::errc{} && parsed.ptr == end && number > 0;
}

bool at_child_desktop(DWORD expectedSession, LONGLONG expectedLogon) {
    DWORD actualSession = 0;
    const DWORD console = WTSGetActiveConsoleSessionId();
    if (!ProcessIdToSessionId(GetCurrentProcessId(), &actualSession) || actualSession != expectedSession ||
        console == 0 || console == static_cast<DWORD>(-1) || actualSession == 0 || actualSession == console)
        return false;

    wchar_t station[32], desktop[32];
    if (!GetUserObjectInformationW(GetProcessWindowStation(), UOI_NAME, station, sizeof(station), nullptr) ||
        !GetUserObjectInformationW(GetThreadDesktop(GetCurrentThreadId()), UOI_NAME, desktop, sizeof(desktop), nullptr) ||
        _wcsicmp(station, L"WinSta0") != 0 || _wcsicmp(desktop, L"Default") != 0)
        return false;

    LPWSTR buffer = nullptr;
    DWORD bytes = 0;
    if (!WTSQuerySessionInformationW(WTS_CURRENT_SERVER_HANDLE, actualSession, WTSSessionInfo, &buffer, &bytes))
        return false;
    const auto* info = reinterpret_cast<const WTSINFOW*>(buffer);
    const bool matches = bytes >= sizeof(*info) && info && info->SessionId == actualSession &&
                         info->State == WTSActive && info->LogonTime.QuadPart == expectedLogon;
    WTSFreeMemory(buffer);
    return matches;
}

LRESULT CALLBACK window_proc(HWND window, UINT message, WPARAM wParam, LPARAM lParam) {
    if (message == WM_NCCREATE) {
        const auto* creation = reinterpret_cast<const CREATESTRUCTW*>(lParam);
        SetWindowLongPtrW(window, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(creation->lpCreateParams));
    }
    if (message == WM_PAINT) {
        auto* paint = reinterpret_cast<Paint*>(GetWindowLongPtrW(window, GWLP_USERDATA));
        PAINTSTRUCT request{};
        const HDC dc = BeginPaint(window, &request);
        RECT client{};
        bool succeeded = paint && dc && GetClientRect(window, &client) &&
                         client.right == extent && client.bottom == extent;
        constexpr int tile = extent / e5_paint::gridSide;
        if (succeeded) {
            for (int y = 0; y < e5_paint::gridSide; ++y) {
                for (int x = 0; x < e5_paint::gridSide; ++x) {
                    const auto color = paint->colors[static_cast<size_t>(y * e5_paint::gridSide + x)];
                    const RECT rect{x * tile, y * tile, (x + 1) * tile, (y + 1) * tile};
                    const HBRUSH brush = CreateSolidBrush(RGB(color.red, color.green, color.blue));
                    if (!brush || !FillRect(dc, &rect, brush)) succeeded = false;
                    if (brush) DeleteObject(brush);
                }
            }
        }
        EndPaint(window, &request);
        if (paint) paint->succeeded = succeeded && GdiFlush();
        return 0;
    }
    return DefWindowProcW(window, message, wParam, lParam);
}

bool report(const char* marker) {
#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
    if (rendezvousOutput) {
        const auto length = static_cast<DWORD>(std::strlen(marker));
        DWORD written = 0;
        return WriteFile(rendezvousOutput, marker, length, &written, nullptr) && written == length;
    }
#endif
    return std::fputs(marker, stdout) >= 0 && std::fflush(stdout) == 0;
}

bool receive(HANDLE input, ULONGLONG deadline, char expected) {
    while (GetTickCount64() < deadline) {
        MSG message{};
        for (int count = 0; count < 16 && PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE); ++count) {
            if (message.message == WM_QUIT) return false;
            DispatchMessageW(&message);
        }
        DWORD available = 0;
        if (!PeekNamedPipe(input, nullptr, 0, nullptr, &available, nullptr)) return false;
        if (available != 0) {
            char received = 0;
            DWORD count = 0;
            return ReadFile(input, &received, 1, &count, nullptr) && count == 1 && received == expected &&
                   GetTickCount64() < deadline;
        }
        MsgWaitForMultipleObjectsEx(0, nullptr, 25, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    }
    return false;
}


#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
std::uint64_t file_time(const FILETIME& time) {
    return (static_cast<std::uint64_t>(time.dwHighDateTime) << 32) | time.dwLowDateTime;
}

std::uint64_t utc_ticks() {
    FILETIME value{};
    GetSystemTimeAsFileTime(&value);
    return file_time(value);
}

// Task Scheduler preserves these fixed exit codes on the protected task.
enum class InvitationExit : int {
    granted = 0, outside_child = 20, invalid_arguments, image, protected_directory,
    pending_record, expired, child_desktop, pipe_open, parent_open,
    grant_missing = 30, grant_recheck, parent_console, parent_pipe_pid, parent_pipe_session,
    parent_process_pid, parent_process_ended, parent_birth_query, parent_birth_mismatch,
    parent_image_query, parent_image_mismatch, self_token_open, parent_token_open,
    self_token_identity, parent_token_identity, parent_user_mismatch,
    paint_pipe_type = 50, paint_class, paint_ready, paint_start_command, paint_child_recheck
};

InvitationExit win32_exit(InvitationExit fallback, unsigned category, DWORD error) {
    return error > 0 && error <= 0xffff
        ? static_cast<InvitationExit>(0x20000000u | (category << 16) | error)
        : fallback;
}

InvitationExit authenticated_parent(HANDLE pipe, HANDLE parent, const std::wstring& kit,
                                    const e5_invitation::Invitation& record) {
    ULONG serverPid = 0, serverSession = 0;
    const DWORD console = WTSGetActiveConsoleSessionId();
    if (console == 0 || console == static_cast<DWORD>(-1) || console == record.childSession)
        return InvitationExit::parent_console;
    if (!GetNamedPipeServerProcessId(pipe, &serverPid) || serverPid != record.parentPid)
        return InvitationExit::parent_pipe_pid;
    if (!GetNamedPipeServerSessionId(pipe, &serverSession) || serverSession != console)
        return InvitationExit::parent_pipe_session;
    if (GetProcessId(parent) != serverPid) return InvitationExit::parent_process_pid;
    if (WaitForSingleObject(parent, 0) != WAIT_TIMEOUT) return InvitationExit::parent_process_ended;

    FILETIME created{}, exit{}, kernel{}, user{};
    if (!GetProcessTimes(parent, &created, &exit, &kernel, &user)) return InvitationExit::parent_birth_query;
    if (file_time(created) != record.parentCreated) return InvitationExit::parent_birth_mismatch;
    wchar_t image[MAX_PATH]{};
    DWORD length = static_cast<DWORD>(std::size(image));
    if (!QueryFullProcessImageNameW(parent, 0, image, &length)) return InvitationExit::parent_image_query;
    if (_wcsicmp(image, (kit + L"\\ChildSessionProbe.exe").c_str()) != 0)
        return InvitationExit::parent_image_mismatch;

    limited_viewer::Handle selfToken, parentToken;
    std::vector<BYTE> selfUser, parentUser;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &selfToken.value)) return InvitationExit::self_token_open;
    if (!OpenProcessToken(parent, TOKEN_QUERY, &parentToken.value))
        return win32_exit(InvitationExit::parent_token_open, 2, GetLastError());
    if (!limited_viewer::check_token(selfToken.value, SECURITY_MANDATORY_MEDIUM_RID, false, selfUser))
        return InvitationExit::self_token_identity;
    if (!limited_viewer::check_token(parentToken.value, SECURITY_MANDATORY_HIGH_RID, true, parentUser))
        return InvitationExit::parent_token_identity;
    return EqualSid(reinterpret_cast<const TOKEN_USER*>(selfUser.data())->User.Sid,
                    reinterpret_cast<const TOKEN_USER*>(parentUser.data())->User.Sid)
        ? InvitationExit::granted : InvitationExit::parent_user_mismatch;
}

bool non_console() {
    DWORD session = 0;
    const DWORD console = WTSGetActiveConsoleSessionId();
    return console != 0 && console != static_cast<DWORD>(-1) &&
           ProcessIdToSessionId(GetCurrentProcessId(), &session) && session != 0 && session != console;
}

bool protected_record(HANDLE file, const std::wstring& path) {
    const std::wstring absolute = L"\\\\?\\" + path;
    wchar_t actual[MAX_PATH]{};
    const DWORD length = GetFinalPathNameByHandleW(file, actual, static_cast<DWORD>(std::size(actual)),
                                                    FILE_NAME_NORMALIZED | VOLUME_NAME_DOS);
    if (length == 0 || length >= std::size(actual) || _wcsicmp(actual, absolute.c_str()) != 0)
        return false;

    PSID owner = nullptr;
    PACL dacl = nullptr;
    PSECURITY_DESCRIPTOR descriptor = nullptr;
    const DWORD status = GetSecurityInfo(file, SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                                         &owner, nullptr, &dacl, nullptr, &descriptor);
    const auto trusted = [](PSID sid) {
        return IsWellKnownSid(sid, WinBuiltinAdministratorsSid) || IsWellKnownSid(sid, WinLocalSystemSid);
    };
    bool verified = status == ERROR_SUCCESS && owner && dacl && trusted(owner);
    constexpr DWORD writes = FILE_WRITE_DATA | FILE_APPEND_DATA | FILE_WRITE_EA | FILE_WRITE_ATTRIBUTES |
                             DELETE | WRITE_DAC | WRITE_OWNER | GENERIC_WRITE | GENERIC_ALL;
    if (verified) {
        for (DWORD i = 0; i < dacl->AceCount; ++i) {
            void* raw = nullptr;
            if (!GetAce(dacl, i, &raw)) { verified = false; break; }
            const auto* header = static_cast<const ACE_HEADER*>(raw);
            if (header->AceType != ACCESS_ALLOWED_ACE_TYPE) { verified = false; break; }
            const auto* allowed = static_cast<const ACCESS_ALLOWED_ACE*>(raw);
            PSID sid = const_cast<DWORD*>(&allowed->SidStart);
            if (!IsValidSid(sid) || ((allowed->Mask & writes) != 0 && !trusted(sid))) {
                verified = false;
                break;
            }
        }
    }
    if (descriptor) LocalFree(descriptor);
    return verified;
}

e5_invitation::ReadResult open_failure() {
    const DWORD error = GetLastError();
    return error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND
        ? e5_invitation::ReadResult::missing : e5_invitation::ReadResult::refused;
}

e5_invitation::ReadResult read_invitation(const std::array<std::wstring, 5>& directories, const char* runId, const char* nonce,
                                          e5_invitation::Invitation& record) {
    using e5_invitation::ReadResult;
    std::array<limited_viewer::Handle, 5> parents;
    for (std::size_t i = 0; i < directories.size(); ++i) {
        parents[i].value = CreateFileW(directories[i].c_str(), FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE,
                                       nullptr, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
        if (parents[i].value == INVALID_HANDLE_VALUE) return open_failure();
        BY_HANDLE_FILE_INFORMATION info{};
        if (!GetFileInformationByHandle(parents[i].value, &info) ||
            (info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)) != FILE_ATTRIBUTE_DIRECTORY)
            return ReadResult::refused;
    }
    const std::wstring path = directories.back() + L"\\paint-pending.txt";
    limited_viewer::Handle file;
    file.value = CreateFileW(path.c_str(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_DELETE, nullptr,
                             OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
    if (file.value == INVALID_HANDLE_VALUE) return open_failure();
    LARGE_INTEGER size{};
    BY_HANDLE_FILE_INFORMATION info{};
    char bytes[e5_invitation::maxWireBytes];
    DWORD read = 0;
    if (!GetFileInformationByHandle(file.value, &info) ||
        (info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)) != 0 ||
        !protected_record(file.value, path) || !GetFileSizeEx(file.value, &size) || size.QuadPart <= 0 ||
        size.QuadPart > static_cast<LONGLONG>(sizeof(bytes)) ||
        !ReadFile(file.value, bytes, static_cast<DWORD>(size.QuadPart), &read, nullptr) ||
        read != static_cast<DWORD>(size.QuadPart))
        return ReadResult::refused;
    const std::string_view wire(bytes, read);
    const bool parsed = nonce ? e5_invitation::parse(wire, runId, nonce, record)
                              : e5_invitation::parse(wire, runId, record);
    return parsed ? ReadResult::verified : ReadResult::refused;
}

InvitationExit accept_invitation(const char* runId, const char* nonce, limited_viewer::Handle& pipe,
                       DWORD& session, LONGLONG& logon, std::string& challengeText) {
    if (!non_console()) return InvitationExit::outside_child;
    if (!e5_paint::valid_nonce(runId) || (nonce && !e5_paint::valid_nonce(nonce)))
        return InvitationExit::invalid_arguments;
    wchar_t self[MAX_PATH]{};
    const DWORD length = GetModuleFileNameW(nullptr, self, static_cast<DWORD>(std::size(self)));
    if (length == 0 || length >= std::size(self)) return InvitationExit::image;
    wchar_t* basename = std::wcsrchr(self, L'\\');
    if (!basename || _wcsicmp(basename + 1, L"E5ChildPaintFixture.exe") != 0) return InvitationExit::image;
    const std::wstring kit(self, basename);
    PWSTR folder = nullptr;
    if (FAILED(SHGetKnownFolderPath(FOLDERID_ProgramFiles, 0, nullptr, &folder)) || !folder) {
        CoTaskMemFree(folder);
        return InvitationExit::protected_directory;
    }
    const std::wstring program(folder);
    CoTaskMemFree(folder);
    if (program.size() < 3 || program[1] != L':' || program[2] != L'\\' ||
        GetDriveTypeW(program.substr(0, 3).c_str()) != DRIVE_FIXED)
        return InvitationExit::protected_directory;
    const std::wstring testsRoot = program + L"\\BackstageTests";
    const std::wstring expectedKit = testsRoot + L"\\E0ChildSession";
    if (_wcsicmp(kit.c_str(), expectedKit.c_str()) != 0) return InvitationExit::image;
    const std::wstring run(runId, runId + 32);
    const std::wstring recovery = expectedKit + L"\\Recovery";
    const std::array<std::wstring, 5> directories{program, testsRoot, expectedKit, recovery, recovery + L"\\" + run};
    e5_invitation::Invitation record{};
    const auto startupDeadline = GetTickCount64() + e5_invitation::awaitBudgetMs;
    if (nonce) {
        if (read_invitation(directories, runId, nonce, record) != e5_invitation::ReadResult::verified) return InvitationExit::pending_record;
    } else if (!e5_invitation::await_record(startupDeadline, GetTickCount64,
        [&] { return non_console() ? read_invitation(directories, runId, nullptr, record) : e5_invitation::ReadResult::refused; },
        [](std::uint64_t milliseconds) { Sleep(static_cast<DWORD>(milliseconds)); })) return InvitationExit::pending_record;

    const std::wstring challenge(record.nonce.begin(), record.nonce.end());
    session = record.childSession;
    logon = static_cast<LONGLONG>(record.childLogon);
    const auto now = utc_ticks();
    if (!e5_invitation::live(record, now)) return InvitationExit::expired;
    if (!at_child_desktop(session, logon)) return InvitationExit::child_desktop;
    const auto recordDeadline = GetTickCount64() + (record.expires - now) / 10000;
    const auto deadline = startupDeadline < recordDeadline ? startupDeadline : recordDeadline;
    const std::wstring pipeName = L"\\\\.\\pipe\\Backstage.E5.ChildPaint." + run + L"." + challenge;
    pipe.value = CreateFileW(pipeName.c_str(), GENERIC_READ | FILE_WRITE_DATA, 0, nullptr, OPEN_EXISTING,
                             SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, nullptr);
    if (pipe.value == INVALID_HANDLE_VALUE) return InvitationExit::pipe_open;
    limited_viewer::Handle parent;
    parent.value = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, record.parentPid);
    if (!parent.value) return win32_exit(InvitationExit::parent_open, 1, GetLastError());
    auto parentStatus = authenticated_parent(pipe.value, parent.value, kit, record);
    if (parentStatus != InvitationExit::granted) return parentStatus;
    if (!receive(pipe.value, deadline, 'G')) return InvitationExit::grant_missing;
    if (!at_child_desktop(session, logon) || GetTickCount64() >= deadline ||
        !e5_invitation::live(record, utc_ticks())) return InvitationExit::grant_recheck;
    parentStatus = authenticated_parent(pipe.value, parent.value, kit, record);
    if (parentStatus != InvitationExit::granted) return parentStatus;
    challengeText.assign(record.nonce.begin(), record.nonce.end());
    return InvitationExit::granted;
}
#endif

}  // namespace

int main(int argc, char** argv) {
#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
    auto deadline = GetTickCount64() + e5_paint::lifetimeMs;
    const bool awaiting = argc == 3 && std::strcmp(argv[1], "--await-rendezvous") == 0;
    if (!awaiting && (argc != 4 || !e5_paint::valid_nonce(argv[3]))) return EXIT_FAILURE;
#else
    const auto deadline = GetTickCount64() + e5_paint::lifetimeMs;
    if (argc != 4 || !e5_paint::valid_nonce(argv[3])) return EXIT_FAILURE;
#endif
    DWORD expectedSession = 0;
    LONGLONG expectedLogon = 0;
#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
    limited_viewer::Handle rendezvous;
    std::string challenge;
    const bool enrolled = awaiting || std::strcmp(argv[1], "--rendezvous") == 0;
    if (enrolled) {
        const auto result = accept_invitation(argv[2], awaiting ? nullptr : argv[3], rendezvous,
                                              expectedSession, expectedLogon, challenge);
        if (result != InvitationExit::granted) return static_cast<int>(result);
        rendezvousOutput = rendezvous.value;
        if (awaiting) deadline = GetTickCount64() + e5_paint::lifetimeMs;
    } else
#endif
    if (!parse_positive(argv[1], expectedSession) || !parse_positive(argv[2], expectedLogon) ||
        !at_child_desktop(expectedSession, expectedLogon))
        return EXIT_FAILURE;
    const HANDLE input =
#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
        enrolled ? rendezvous.value :
#endif
        GetStdHandle(STD_INPUT_HANDLE);
    const HANDLE output =
#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
        enrolled ? rendezvous.value :
#endif
        GetStdHandle(STD_OUTPUT_HANDLE);
#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
    const auto startupExit = [enrolled](InvitationExit reason) {
        return enrolled ? static_cast<int>(reason) : EXIT_FAILURE;
    };
#else
    enum class InvitationExit { paint_pipe_type, paint_class, paint_ready, paint_start_command, paint_child_recheck };
    const auto startupExit = [](InvitationExit) { return EXIT_FAILURE; };
#endif
    if (GetFileType(input) != FILE_TYPE_PIPE || GetFileType(output) != FILE_TYPE_PIPE)
        return startupExit(InvitationExit::paint_pipe_type);

    const HINSTANCE instance = GetModuleHandleW(nullptr);
    WNDCLASSW windowType{};
    windowType.lpfnWndProc = window_proc;
    windowType.hInstance = instance;
    windowType.lpszClassName = windowClass;
    if (!RegisterClassW(&windowType)) return startupExit(InvitationExit::paint_class);
    if (!report("ready\n")) return startupExit(InvitationExit::paint_ready);
    if (!receive(input, deadline, 'A')) return startupExit(InvitationExit::paint_start_command);
    if (!at_child_desktop(expectedSession, expectedLogon)) return startupExit(InvitationExit::paint_child_recheck);

    const std::string_view paintNonce =
#ifdef BACKSTAGE_E5_CHILD_RENDEZVOUS
        enrolled ? std::string_view(challenge) :
#endif
        std::string_view(argv[3]);
    Paint paint{e5_paint::pattern(paintNonce, false), false};
    const HWND window = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        windowClass, L"Backstage child paint fixture", WS_POPUP, origin, origin, extent, extent,
        nullptr, nullptr, instance, &paint);
    if (!window) return EXIT_FAILURE;

    const auto repaint = [&] {
        paint.succeeded = false;
        return RedrawWindow(window, nullptr, nullptr, RDW_INVALIDATE | RDW_UPDATENOW) && paint.succeeded;
    };
    ShowWindow(window, SW_SHOWNOACTIVATE);
    bool completed = repaint() && report("painted A\n") && receive(input, deadline, 'B') &&
                     at_child_desktop(expectedSession, expectedLogon);
    if (completed) {
        paint.colors = e5_paint::pattern(paintNonce, true);
        completed = repaint() && report("painted B\n") && receive(input, deadline, 'Q') &&
                    at_child_desktop(expectedSession, expectedLogon);
    }
    completed = DestroyWindow(window) && completed;
    return completed && GetTickCount64() < deadline ? EXIT_SUCCESS : EXIT_FAILURE;
}
