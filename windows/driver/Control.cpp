#include "Driver.h"
#include "Control.h"

#include <bcrypt.h>
#include <cstring>

namespace {
constexpr GUID ControlInterface{
    0x75af3b33, 0x656e, 0x4d8b, {0xb7, 0x0a, 0x2b, 0x58, 0xb9, 0x3e, 0xbb, 0x38}
};
using backstage::ControlIdentity;
using backstage::SameControlIdentity;
static_assert(ControlIdentity::MaxSidSize == SECURITY_MAX_SID_SIZE);

struct FileState {
    bool negotiated;
    bool closed;
    ControlIdentity identity;
};
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(FileState, GetFileState)

struct Slot {
    BSD_PLUG mode;
    BSD_LEASE lease;
    WDFFILEOBJECT owner;
    ControlIdentity identity;
    uint32_t lingerSeconds;
    uint64_t deadline;
};

// IddCx swap-chain callbacks never enter the control dispatcher. The
// control lock can therefore span monitor arrival/departure while keeping
// cleanup, timer expiry and request dispatch in a single ordering.
struct ControlState {
    SRWLOCK lock;
    Slot slots[BSD_MAX_SLOTS];
};
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(ControlState, GetControlState)

class ControlLock {
public:
    explicit ControlLock(SRWLOCK& lock) : lock_(lock) { AcquireSRWLockExclusive(&lock_); }
    ~ControlLock() { ReleaseSRWLockExclusive(&lock_); }
    ControlLock(const ControlLock&) = delete;
    ControlLock& operator=(const ControlLock&) = delete;

private:
    SRWLOCK& lock_;
};

bool IsInteractive(HANDLE token)
{
    BYTE interactive[SECURITY_MAX_SID_SIZE];
    DWORD sidSize = sizeof(interactive);
    BOOL member = FALSE;
    return CreateWellKnownSid(WinInteractiveSid, nullptr, interactive, &sidSize) &&
        CheckTokenMembership(token, interactive, &member) && member;
}

EVT_WDF_REQUEST_IMPERSONATE InspectCaller;
_Use_decl_annotations_
void InspectCaller(WDFREQUEST, void* context)
{
    auto& caller = *static_cast<ControlIdentity*>(context);
    HANDLE token = nullptr;
    if (!OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, TRUE, &token)) {
        return;
    }

    struct {
        TOKEN_MANDATORY_LABEL label;
        BYTE sid[SECURITY_MAX_SID_SIZE];
    } integrity{};
    DWORD length = 0;
    DWORD session = BSD_NO_CONSOLE_SESSION;
    if (GetTokenInformation(token, TokenIntegrityLevel, &integrity, sizeof(integrity), &length) &&
        GetTokenInformation(token, TokenSessionId, &session, sizeof(session), &length) &&
        session == caller.session && IsValidSid(integrity.label.Label.Sid) &&
        IsInteractive(token)) {
        auto sid = integrity.label.Label.Sid;
        BYTE count = *GetSidSubAuthorityCount(sid);
        SID_IDENTIFIER_AUTHORITY authority = SECURITY_MANDATORY_LABEL_AUTHORITY;
        bool mediumOrHigher = count == 1 &&
            std::memcmp(GetSidIdentifierAuthority(sid), &authority, sizeof(authority)) == 0 &&
            *GetSidSubAuthority(sid, 0) >= SECURITY_MANDATORY_MEDIUM_RID;
        if (mediumOrHigher) {
            struct {
                TOKEN_USER user;
                BYTE sid[SECURITY_MAX_SID_SIZE];
            } principal{};
            TOKEN_STATISTICS statistics{};
            if (GetTokenInformation(token, TokenUser, &principal, sizeof(principal), &length) &&
                IsValidSid(principal.user.User.Sid) &&
                GetTokenInformation(token, TokenStatistics, &statistics, sizeof(statistics), &length)) {
                DWORD sidSize = GetLengthSid(principal.user.User.Sid);
                if (sidSize <= sizeof(caller.sid) &&
                    CopySid(static_cast<DWORD>(sizeof(caller.sid)), caller.sid, principal.user.User.Sid)) {
                    caller.logonLow = statistics.AuthenticationId.LowPart;
                    caller.logonHigh = statistics.AuthenticationId.HighPart;
                    caller.sidSize = sidSize;
                }
            }
        }
    }
    CloseHandle(token);
}

uint32_t RequestSession(WDFREQUEST request)
{
    DWORD session = BSD_NO_CONSOLE_SESSION;
    ULONG processId = WdfRequestGetRequestorProcessId(request);
    if (processId != 0 && ProcessIdToSessionId(processId, &session)) {
        return session;
    }
    return BSD_NO_CONSOLE_SESSION;
}

ControlIdentity Authenticate(WDFREQUEST request, uint32_t session)
{
    ControlIdentity caller{};
    if (WdfRequestGetRequestorMode(request) != UserMode) {
        return caller;
    }
    if (session != 0 && session != BSD_NO_CONSOLE_SESSION) {
        caller.session = session;
        NTSTATUS status = WdfRequestImpersonate(request, SecurityIdentification, InspectCaller, &caller);
        if (!NT_SUCCESS(status)) {
            return {};
        }
    }
    return caller;
}

bool SameLease(const BSD_LEASE& first, const BSD_LEASE& second)
{
    // Examine every byte, including when the first byte differs.
    volatile unsigned difference = 0;
    for (size_t index = 0; index < sizeof(first.bytes); ++index) {
        difference = difference | (first.bytes[index] ^ second.bytes[index]);
    }
    return difference == 0;
}

NTSTATUS NewLease(BSD_LEASE& lease)
{
    return BCryptGenRandom(nullptr, lease.bytes, sizeof(lease.bytes), BCRYPT_USE_SYSTEM_PREFERRED_RNG);
}

void ExpireSlots(WDFDEVICE device, ControlState& control, uint32_t active, uint64_t now)
{
    for (auto& slot : control.slots) {
        if (slot.mode.slot == 0) {
            continue;
        }
        if (slot.identity.session != active) {
            slot.owner = nullptr;
            slot.deadline = now;
        }
        if (slot.owner == nullptr && now >= slot.deadline) {
            // Keep the slot reserved, but unclaimable, while a failed departure is retried.
            NTSTATUS status = BsdMonitorUnplug(device, slot.mode.slot);
            if (NT_SUCCESS(status) || status == STATUS_NOT_FOUND) {
                slot = {};
            }
        }
    }
}

BSD_STATE Snapshot(const ControlState& control, WDFFILEOBJECT caller, uint32_t active, uint64_t now)
{
    BSD_STATE state{};
    state.activeConsoleSessionId = active;
    for (size_t index = 0; index < BSD_MAX_SLOTS; ++index) {
        const auto& slot = control.slots[index];
        if (slot.mode.slot != 0) {
            state.slots[index] = {
                slot.owner ? 1u : 2u, slot.identity.session, slot.owner == caller ? 1u : 0u,
                slot.mode.width, slot.mode.height, slot.mode.scalePercent,
                slot.owner == nullptr && slot.deadline > now
                    ? static_cast<uint32_t>(slot.deadline - now) : 0u
            };
        }
    }
    return state;
}

struct ControlSizes {
    size_t input;
    size_t output;
};

ControlSizes SizesFor(ULONG code)
{
    switch (code) {
    case IOCTL_BSD_GET_VERSION: return {sizeof(BSD_HELLO), sizeof(BSD_VERSION)};
    case IOCTL_BSD_GET_STATE:   return {0, sizeof(BSD_STATE)};
    case IOCTL_BSD_PLUG:        return {sizeof(BSD_PLUG), sizeof(BSD_LEASE)};
    case IOCTL_BSD_UNPLUG:      return {sizeof(BSD_SLOT), 0};
    case IOCTL_BSD_CLAIM:       return {sizeof(BSD_CLAIM), sizeof(BSD_LEASE)};
    case IOCTL_BSD_SET_LINGER:  return {sizeof(BSD_LINGER), 0};
    default:                  return {};
    }
}

template <typename T>
T Read(const void* input)
{
    T value{};
    std::memcpy(&value, input, sizeof(value));
    return value;
}

bool ValidMode(const BSD_PLUG& mode)
{
    return mode.width >= 800 && mode.width <= 3840 &&
        mode.height >= 600 && mode.height <= 2160 &&
        (mode.scalePercent == 100 || mode.scalePercent == 200);
}

NTSTATUS SlotControl(WDFDEVICE device, Slot& slot, ULONG code, const void* input, void* output,
    WDFFILEOBJECT file, const ControlIdentity& caller, uint32_t active, uint64_t now)
{
    if ((code == IOCTL_BSD_PLUG || code == IOCTL_BSD_CLAIM) && caller.session != active) {
        return STATUS_ACCESS_DENIED;
    }

    if (code == IOCTL_BSD_PLUG) {
        auto mode = Read<BSD_PLUG>(input);
        if (!ValidMode(mode)) {
            return STATUS_INVALID_PARAMETER;
        }
        if (slot.mode.slot != 0) {
            return STATUS_DEVICE_BUSY;
        }

        BSD_LEASE lease{};
        NTSTATUS status = NewLease(lease);
        if (NT_SUCCESS(status)) {
            status = BsdMonitorPlug(device, mode);
        }
        if (NT_SUCCESS(status)) {
            slot = {mode, lease, file, caller, 0, 0};
            std::memcpy(output, &lease, sizeof(lease));
        }
        return status;
    }

    if (code == IOCTL_BSD_SET_LINGER && Read<BSD_LINGER>(input).seconds > 300) {
        return STATUS_INVALID_PARAMETER;
    }
    if (slot.mode.slot == 0) {
        return STATUS_NOT_FOUND;
    }
    if (code == IOCTL_BSD_CLAIM) {
        if (!SameControlIdentity(slot.identity, caller) ||
            !SameLease(slot.lease, Read<BSD_CLAIM>(input).lease)) {
            return STATUS_ACCESS_DENIED;
        }
        if (slot.owner != nullptr) {
            return STATUS_DEVICE_BUSY;
        }
        if (now >= slot.deadline) {
            return STATUS_NOT_FOUND;
        }
        BSD_LEASE lease{};
        NTSTATUS status = NewLease(lease);
        if (NT_SUCCESS(status)) {
            slot.owner = file;
            slot.lease = lease;
            slot.lingerSeconds = 0;
            slot.deadline = 0;
            std::memcpy(output, &lease, sizeof(lease));
        }
        return status;
    }

    if (slot.owner != file) {
        return STATUS_ACCESS_DENIED;
    }
    if (code == IOCTL_BSD_SET_LINGER) {
        slot.lingerSeconds = Read<BSD_LINGER>(input).seconds;
        return STATUS_SUCCESS;
    }

    NTSTATUS status = BsdMonitorUnplug(device, slot.mode.slot);
    if (NT_SUCCESS(status)) {
        slot = {};
    }
    return status;
}

NTSTATUS Dispatch(WDFDEVICE device, WDFREQUEST request, ULONG code, size_t inputLength,
    size_t outputLength, WDFFILEOBJECT file, FileState& client)
{
    if (client.closed) {
        return STATUS_FILE_CLOSED;
    }
    if (code == IOCTL_BSD_GET_VERSION) {
        client.negotiated = false;
    } else if (!client.negotiated) {
        return STATUS_REVISION_MISMATCH;
    }

    auto sizes = SizesFor(code);
    if (sizes.input == 0 && sizes.output == 0) {
        return STATUS_INVALID_DEVICE_REQUEST;
    }
    if (inputLength != sizes.input || outputLength != sizes.output) {
        return STATUS_INVALID_PARAMETER;
    }
    void* input = nullptr;
    void* output = nullptr;
    if ((sizes.input && !NT_SUCCESS(WdfRequestRetrieveInputBuffer(request, sizes.input, &input, nullptr))) ||
        (sizes.output && !NT_SUCCESS(WdfRequestRetrieveOutputBuffer(request, sizes.output, &output, nullptr)))) {
        return STATUS_INVALID_PARAMETER;
    }

    if (code == IOCTL_BSD_GET_VERSION) {
        if (!input || !output) {
            return STATUS_INVALID_PARAMETER;
        }
        if (Read<BSD_HELLO>(input).interfaceVersion != BSD_INTERFACE_VERSION) {
            return STATUS_REVISION_MISMATCH;
        }
        const BSD_VERSION version{BSD_INTERFACE_VERSION, BSD_DRIVER_VERSION, BSD_MAX_SLOTS};
        std::memcpy(output, &version, sizeof(version));
        client.negotiated = true;
        return STATUS_SUCCESS;
    }

    auto& control = *GetControlState(device);
    uint32_t active = WTSGetActiveConsoleSessionId();
    uint64_t now = GetTickCount64();
    ExpireSlots(device, control, active, now);
    if (code == IOCTL_BSD_GET_STATE) {
        if (!output) {
            return STATUS_INVALID_PARAMETER;
        }
        auto snapshot = Snapshot(control, file, active, now);
        std::memcpy(output, &snapshot, sizeof(snapshot));
        return STATUS_SUCCESS;
    }

    auto number = Read<BSD_SLOT>(input).slot;
    if (number == 0 || number > BSD_MAX_SLOTS) {
        return STATUS_INVALID_PARAMETER;
    }
    return SlotControl(device, control.slots[number - 1], code, input, output,
        file, client.identity, active, now);
}

void FileCreate(WDFDEVICE, WDFREQUEST request, WDFFILEOBJECT file)
{
    // Let lower-level stack clients open the device without enrolling their file
    // in the vendor protocol. IddCx handles its own creates before this callback.
    uint32_t session = RequestSession(request);
    if (WdfRequestGetRequestorMode(request) == KernelMode || session == 0) {
        WdfRequestComplete(request, STATUS_SUCCESS);
        return;
    }

    auto caller = Authenticate(request, session);
    if (caller.Available() && file) {
        GetFileState(file)->identity = caller;
        WdfRequestComplete(request, STATUS_SUCCESS);
        return;
    }
    WdfRequestComplete(request, STATUS_ACCESS_DENIED);
}

void FileCleanup(WDFFILEOBJECT file)
{
    auto& client = *GetFileState(file);
    if (!client.identity.Available()) {
        return;
    }
    auto device = WdfFileObjectGetDevice(file);
    auto& control = *GetControlState(device);
    ControlLock lock(control.lock);
    client.closed = true;
    uint64_t now = GetTickCount64();
    for (auto& slot : control.slots) {
        if (slot.owner == file) {
            slot.owner = nullptr;
            slot.deadline = now + 1000ull * slot.lingerSeconds;
        }
    }
    ExpireSlots(device, control, WTSGetActiveConsoleSessionId(), now);
}

void TimerTick(WDFTIMER timer)
{
    auto device = static_cast<WDFDEVICE>(WdfTimerGetParentObject(timer));
    auto& control = *GetControlState(device);
    ControlLock lock(control.lock);
    ExpireSlots(device, control, WTSGetActiveConsoleSessionId(), GetTickCount64());
}
} // namespace

NTSTATUS BsdControlConfigure(PWDFDEVICE_INIT deviceInit)
{
    WDF_FILEOBJECT_CONFIG config;
    WDF_FILEOBJECT_CONFIG_INIT(&config, FileCreate, WDF_NO_EVENT_CALLBACK, FileCleanup);
    // This function driver completes its creates locally. Keep the matching
    // cleanup and close requests off the lower PDO as well.
    config.AutoForwardCleanupClose = WdfFalse;
    WDF_OBJECT_ATTRIBUTES attributes;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attributes, FileState);
    WdfDeviceInitSetFileObjectConfig(deviceInit, &config, &attributes);
    return STATUS_SUCCESS;
}

NTSTATUS BsdControlInitialize(WDFDEVICE device)
{
    WDF_OBJECT_ATTRIBUTES attributes;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attributes, ControlState);
    ControlState* control = nullptr;
    NTSTATUS status = WdfObjectAllocateContext(device, &attributes, reinterpret_cast<void**>(&control));
    if (!NT_SUCCESS(status)) {
        return status;
    }
    InitializeSRWLock(&control->lock);

    WDF_TIMER_CONFIG timerConfig;
    WDF_TIMER_CONFIG_INIT_PERIODIC(&timerConfig, TimerTick, 1000);
    timerConfig.AutomaticSerialization = FALSE;
    WDF_OBJECT_ATTRIBUTES_INIT(&attributes);
    attributes.ParentObject = device;
    WDFTIMER timer = nullptr;
    status = WdfTimerCreate(&timerConfig, &attributes, &timer);
    if (!NT_SUCCESS(status)) {
        return status;
    }

    status = WdfDeviceCreateDeviceInterface(device, &ControlInterface, nullptr);
    if (NT_SUCCESS(status)) {
        WdfTimerStart(timer, WDF_REL_TIMEOUT_IN_MS(1000));
    }
    return status;
}

_Use_decl_annotations_
void BsdControlDeviceIoControl(WDFDEVICE device, WDFREQUEST request, size_t outputLength,
    size_t inputLength, ULONG code)
{
    auto file = WdfRequestGetFileObject(request);
    auto caller = Authenticate(request, RequestSession(request));
    NTSTATUS status = STATUS_ACCESS_DENIED;
    if (file && caller.Available()) {
        auto& client = *GetFileState(file);
        auto& control = *GetControlState(device);
        ControlLock lock(control.lock);
        if (SameControlIdentity(client.identity, caller)) {
            status = Dispatch(device, request, code, inputLength, outputLength, file, client);
        }
    }
    size_t written = NT_SUCCESS(status) ? SizesFor(code).output : 0;
    WdfRequestCompleteWithInformation(request, status, written);
}
