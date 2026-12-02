#include "Driver.h"
#include "Control.h"
#include "ControlSlot.h"

#include <bcrypt.h>
#include <intrin.h>

#include <atomic>
#include <cstring>

namespace {
constexpr GUID ControlInterface{
    0x75af3b33, 0x656e, 0x4d8b, {0xb7, 0x0a, 0x2b, 0x58, 0xb9, 0x3e, 0xbb, 0x38}
};
using backstage::ControlIdentity;
using backstage::ControlAdmission;
using backstage::ControlSlot;
using backstage::IsInteractiveControlSession;
using backstage::SameControlIdentity;
using backstage::SlotPhase;
static_assert(ControlIdentity::MaxSidSize == SECURITY_MAX_SID_SIZE);

struct FileState {
    bool negotiated;
    bool closed;
    ControlIdentity identity;
};
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(FileState, GetFileState)

struct DepartureContext {
    size_t index;
};
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(DepartureContext, GetDepartureContext)

struct ControlState {
    SRWLOCK lock;
    CONDITION_VARIABLE inlineDrained;
    ControlAdmission admission;
    ControlSlot slots[BSD_MAX_SLOTS];
    WDFWORKITEM departures[BSD_MAX_SLOTS];
    WDFTIMER timer;
};
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(ControlState, GetControlState)

class ControlLock {
public:
    explicit ControlLock(SRWLOCK& lock) : lock_(lock) { Acquire(); }
    ~ControlLock() { Release(); }
    ControlLock(const ControlLock&) = delete;
    ControlLock& operator=(const ControlLock&) = delete;
    void Acquire() { AcquireSRWLockExclusive(&lock_); }
    void Release() { ReleaseSRWLockExclusive(&lock_); }

private:
    SRWLOCK& lock_;
};

class ControlDrainWatchdog {
public:
    explicit ControlDrainWatchdog(WDFDEVICE device) : device_(device)
    {
        timer_ = CreateThreadpoolTimer(OnDeadline, this, nullptr);
        if (!timer_) {
            BsdFailControlDrain(device_, 9);
        }
        constexpr LONGLONG drainTimeoutMs = 10000;
        constexpr DWORD reportGraceMs = 2000;
        // Threadpool timers take relative deadlines in negative 100 ns units.
        constexpr auto relative = static_cast<ULONGLONG>(-10000 * drainTimeoutMs);
        FILETIME due{static_cast<DWORD>(relative), static_cast<DWORD>(relative >> 32)};
        SetThreadpoolTimer(timer_, &due, reportGraceMs, 0);
    }

    ~ControlDrainWatchdog()
    {
        auto expected = State::Draining;
        if (!state_.compare_exchange_strong(expected, State::Complete)) {
            // A deadline callback already owns the critical-error path. Keep
            // the fallback armed while that callback may still be in IddCx.
            WaitForThreadpoolTimerCallbacks(timer_, FALSE);
            __fastfail(FAST_FAIL_FATAL_APP_EXIT);
        }
        SetThreadpoolTimer(timer_, nullptr, 0, 0);
        WaitForThreadpoolTimerCallbacks(timer_, TRUE);
        CloseThreadpoolTimer(timer_);
    }

    ControlDrainWatchdog(const ControlDrainWatchdog&) = delete;
    ControlDrainWatchdog& operator=(const ControlDrainWatchdog&) = delete;

private:
    enum class State { Draining, Reporting, Complete };

    static void CALLBACK OnDeadline(PTP_CALLBACK_INSTANCE instance, void* context, PTP_TIMER)
    {
        auto& watchdog = *static_cast<ControlDrainWatchdog*>(context);
        auto expected = State::Draining;
        if (watchdog.state_.compare_exchange_strong(expected, State::Reporting)) {
            CallbackMayRunLong(instance);
            BsdFailControlDrain(watchdog.device_, 8);
        }
        if (expected == State::Reporting) {
            // A later tick is independent of any lock the report is waiting on.
            __fastfail(FAST_FAIL_FATAL_APP_EXIT);
        }
    }

    const WDFDEVICE device_;
    std::atomic<State> state_{State::Draining};
    PTP_TIMER timer_ = nullptr;
};

template <typename Callback>
NTSTATUS ExecuteInline(ControlLock& lock, ControlState& control, bool& admitted, Callback callback)
{
    uint64_t entered = control.admission.BeginInline();
    lock.Release();
    NTSTATUS status = callback();
    lock.Acquire();
    admitted = control.admission.FinishInline(entered);
    if (control.admission.inlineCount == 0) {
        WakeAllConditionVariable(&control.inlineDrained);
    }
    return status;
}

bool IsInteractive(HANDLE token)
{
    BYTE interactive[SECURITY_MAX_SID_SIZE];
    DWORD sidSize = sizeof(interactive);
    BOOL member = FALSE;
    return CreateWellKnownSid(WinInteractiveSid, nullptr, interactive, &sidSize) &&
        CheckTokenMembership(token, interactive, &member) && member;
}

struct CallerInspection {
    uint32_t processSession;
    ControlIdentity identity;
};

EVT_WDF_REQUEST_IMPERSONATE InspectCaller;
_Use_decl_annotations_
void InspectCaller(WDFREQUEST, void* context)
{
    auto& inspection = *static_cast<CallerInspection*>(context);
    auto& caller = inspection.identity;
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
        IsValidSid(integrity.label.Label.Sid) &&
        IsInteractiveControlSession(inspection.processSession, session, IsInteractive(token))) {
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
                    caller.session = session;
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

ControlIdentity Authenticate(WDFREQUEST request, uint32_t processSession)
{
    if (WdfRequestGetRequestorMode(request) != UserMode || processSession == 0) {
        return {};
    }
    // UMDF can deliver a request without process-side session information.
    // The impersonated token supplies the session and must agree when both are available.
    CallerInspection inspection{processSession, {}};
    NTSTATUS status = WdfRequestImpersonate(request, SecurityIdentification, InspectCaller, &inspection);
    if (!NT_SUCCESS(status)) {
        return {};
    }
    return inspection.identity;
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

void ScheduleExpiredSlots(ControlState& control, uint32_t active, uint64_t now)
{
    for (size_t index = 0; index < BSD_MAX_SLOTS; ++index) {
        auto& slot = control.slots[index];
        slot.ObserveConsole(active, now);
        if (control.admission.running && slot.BeginExpiredDeparture(now)) {
            WdfWorkItemEnqueue(control.departures[index]);
        }
    }
}

void DepartExpiredMonitor(WDFWORKITEM workItem)
{
    auto device = static_cast<WDFDEVICE>(WdfWorkItemGetParentObject(workItem));
    auto& control = *GetControlState(device);
    auto index = GetDepartureContext(workItem)->index;

    {
        ControlLock lock(control.lock);
        if (!control.admission.running) {
            // A suspend raced with the enqueue. A restart can retry this slot.
            control.slots[index].FinishDeparture(false);
            return;
        }
    }

    // The slot was reserved before enqueueing. Other slots and file cleanup
    // can still run while IddCx waits for this monitor's frame callbacks.
    NTSTATUS status = BsdMonitorUnplug(device, static_cast<uint32_t>(index + 1));
    ControlLock lock(control.lock);
    control.slots[index].FinishDeparture(NT_SUCCESS(status) || status == STATUS_NOT_FOUND);
}

BSD_STATE Snapshot(const ControlState& control, WDFFILEOBJECT caller, uint32_t active, uint64_t now)
{
    BSD_STATE state{};
    state.activeConsoleSessionId = active;
    for (size_t index = 0; index < BSD_MAX_SLOTS; ++index) {
        const auto& slot = control.slots[index];
        if (slot.phase != SlotPhase::Free) {
            bool owned = slot.phase == SlotPhase::Present && slot.owner != nullptr;
            state.slots[index] = {
                owned ? 1u : 2u, slot.identity.session, owned && slot.owner == caller ? 1u : 0u,
                slot.mode.width, slot.mode.height, slot.mode.scalePercent,
                slot.CanClaim(now)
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
    case IOCTL_BSD_GET_FRAME_STATE: return {0, sizeof(BSD_FRAME_STATE)};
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

NTSTATUS SlotControl(WDFDEVICE device, ControlLock& lock, ControlState& control, size_t index,
    ULONG code, const void* input, void* output, WDFFILEOBJECT file, const FileState& client,
    uint32_t active, uint64_t now)
{
    auto& slot = control.slots[index];
    const auto& caller = client.identity;
    if ((code == IOCTL_BSD_PLUG || code == IOCTL_BSD_CLAIM) && caller.session != active) {
        return STATUS_ACCESS_DENIED;
    }

    if (code == IOCTL_BSD_PLUG) {
        auto mode = Read<BSD_PLUG>(input);
        if (!ValidMode(mode)) {
            return STATUS_INVALID_PARAMETER;
        }
        if (slot.phase != SlotPhase::Free) {
            return STATUS_DEVICE_BUSY;
        }

        BSD_LEASE lease{};
        NTSTATUS status = NewLease(lease);
        if (!NT_SUCCESS(status)) {
            return status;
        }
        slot.BeginArrival(mode, lease, file, caller);
        bool admitted = false;
        status = ExecuteInline(lock, control, admitted, [&] { return BsdMonitorPlug(device, mode); });

        active = WTSGetActiveConsoleSessionId();
        now = GetTickCount64();
        slot.ObserveConsole(active, now);
        bool publishLease = slot.FinishArrival(NT_SUCCESS(status), admitted, now);
        if (!admitted) {
            ScheduleExpiredSlots(control, active, now);
            return STATUS_DEVICE_NOT_READY;
        }
        if (!NT_SUCCESS(status)) {
            return status;
        }
        if (!publishLease) {
            ScheduleExpiredSlots(control, active, now);
            return client.closed ? STATUS_FILE_CLOSED : STATUS_ACCESS_DENIED;
        }
        std::memcpy(output, &lease, sizeof(lease));
        return STATUS_SUCCESS;
    }

    if (code == IOCTL_BSD_SET_LINGER && Read<BSD_LINGER>(input).seconds > 300) {
        return STATUS_INVALID_PARAMETER;
    }
    if (slot.phase == SlotPhase::Free) {
        return STATUS_NOT_FOUND;
    }
    if (slot.phase != SlotPhase::Present) {
        return STATUS_DEVICE_BUSY;
    }
    if (code == IOCTL_BSD_CLAIM) {
        if (!SameControlIdentity(slot.identity, caller) ||
            !SameLease(slot.lease, Read<BSD_CLAIM>(input).lease)) {
            return STATUS_ACCESS_DENIED;
        }
        if (slot.owner != nullptr) {
            return STATUS_DEVICE_BUSY;
        }
        if (!slot.CanClaim(now)) {
            return STATUS_NOT_FOUND;
        }
        BSD_LEASE lease{};
        NTSTATUS status = NewLease(lease);
        if (NT_SUCCESS(status)) {
            slot.Claim(file, lease);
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

    slot.phase = SlotPhase::Departing;
    bool admitted = false;
    NTSTATUS status = ExecuteInline(lock, control, admitted, [&] {
        return BsdMonitorUnplug(device, static_cast<uint32_t>(index + 1));
    });
    slot.FinishDeparture(NT_SUCCESS(status) || status == STATUS_NOT_FOUND);
    ScheduleExpiredSlots(control, WTSGetActiveConsoleSessionId(), GetTickCount64());
    return admitted ? status : STATUS_DEVICE_NOT_READY;
}

NTSTATUS Dispatch(WDFDEVICE device, ControlLock& lock, ControlState& control, WDFREQUEST request,
    ULONG code, size_t inputLength, size_t outputLength, WDFFILEOBJECT file, FileState& client)
{
    if (client.closed) {
        return STATUS_FILE_CLOSED;
    }
    if (!control.admission.running) {
        return STATUS_DEVICE_NOT_READY;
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

    if (code == IOCTL_BSD_GET_FRAME_STATE) {
        if (!output) {
            return STATUS_INVALID_PARAMETER;
        }
        auto snapshot = BsdFrameState(device);
        std::memcpy(output, &snapshot, sizeof(snapshot));
        return STATUS_SUCCESS;
    }

    uint32_t active = WTSGetActiveConsoleSessionId();
    uint64_t now = GetTickCount64();
    ScheduleExpiredSlots(control, active, now);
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
    return SlotControl(device, lock, control, number - 1, code, input, output, file, client, active, now);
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
        slot.CloseOwner(file, now);
    }
    ScheduleExpiredSlots(control, WTSGetActiveConsoleSessionId(), now);
}

void TimerTick(WDFTIMER timer)
{
    auto device = static_cast<WDFDEVICE>(WdfTimerGetParentObject(timer));
    auto& control = *GetControlState(device);
    ControlLock lock(control.lock);
    ScheduleExpiredSlots(control, WTSGetActiveConsoleSessionId(), GetTickCount64());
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
    InitializeConditionVariable(&control->inlineDrained);

    for (size_t index = 0; index < BSD_MAX_SLOTS; ++index) {
        WDF_WORKITEM_CONFIG workConfig;
        WDF_WORKITEM_CONFIG_INIT(&workConfig, DepartExpiredMonitor);
        workConfig.AutomaticSerialization = FALSE;
        WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attributes, DepartureContext);
        attributes.ParentObject = device;
        status = WdfWorkItemCreate(&workConfig, &attributes, &control->departures[index]);
        if (!NT_SUCCESS(status)) {
            return status;
        }
        GetDepartureContext(control->departures[index])->index = index;
    }

    WDF_TIMER_CONFIG timerConfig;
    WDF_TIMER_CONFIG_INIT_PERIODIC(&timerConfig, TimerTick, 1000);
    timerConfig.AutomaticSerialization = FALSE;
    WDF_OBJECT_ATTRIBUTES_INIT(&attributes);
    attributes.ParentObject = device;
    status = WdfTimerCreate(&timerConfig, &attributes, &control->timer);
    if (!NT_SUCCESS(status)) {
        return status;
    }

    return WdfDeviceCreateDeviceInterface(device, &ControlInterface, nullptr);
}

NTSTATUS BsdControlStart(WDFDEVICE device)
{
    auto& control = *GetControlState(device);
    ControlLock lock(control.lock);
    if (!control.admission.Open()) {
        return control.admission.removed ? STATUS_DEVICE_REMOVED : STATUS_DEVICE_NOT_READY;
    }
    ScheduleExpiredSlots(control, WTSGetActiveConsoleSessionId(), GetTickCount64());
    WdfTimerStart(control.timer, WDF_REL_TIMEOUT_IN_MS(1000));
    return STATUS_SUCCESS;
}

void BsdControlSurpriseRemoval(WDFDEVICE device)
{
    if (auto* control = GetControlState(device)) {
        ControlLock lock(control->lock);
        control->admission.Remove();
    }
}

NTSTATUS BsdControlStop(WDFDEVICE device)
{
    // The suspend callback keeps the device alive until all admitted operations
    // return. The watchdog runs independently of both WDF and the control lock.
    ControlDrainWatchdog watchdog(device);
    auto& control = *GetControlState(device);
    {
        ControlLock lock(control.lock);
        control.admission.Close();
    }

    // Self-managed I/O stops before D0 exit. The WDFDEVICE parents these
    // objects. Stop the timer and drain their callbacks before the class
    // extension finishes shutting down the device. Queued departures that
    // have not started skip IddCx and can be retried after a restart. Keep
    // their real WDF drains even on timeout: returning while a call is live
    // could allow IddCx to destroy the objects it is still using.
    WdfTimerStop(control.timer, TRUE);
    for (auto workItem : control.departures) {
        WdfWorkItemFlush(workItem);
    }
    ControlLock lock(control.lock);
    while (control.admission.inlineCount != 0) {
        // The wait releases the control lock so admitted requests can finish.
        SleepConditionVariableSRW(&control.inlineDrained, &control.lock, INFINITE, 0);
    }
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
void BsdControlDeviceIoControl(WDFDEVICE device, WDFREQUEST request, size_t outputLength,
    size_t inputLength, ULONG code)
{
    auto file = WdfRequestGetFileObject(request);
    auto caller = Authenticate(request, RequestSession(request));
    NTSTATUS status = STATUS_ACCESS_DENIED;
    if (file && caller.Available()) {
        // File cleanup may run while a slot's arrival/departure waits inside
        // IddCx. Pin the file context until dispatch has reacquired the lock.
        WdfObjectReference(file);
        {
            auto& client = *GetFileState(file);
            auto& control = *GetControlState(device);
            ControlLock lock(control.lock);
            if (SameControlIdentity(client.identity, caller)) {
                status = Dispatch(device, lock, control, request, code, inputLength, outputLength, file, client);
            }
        }
        WdfObjectDereference(file);
    }
    size_t written = NT_SUCCESS(status) ? SizesFor(code).output : 0;
    WdfRequestCompleteWithInformation(request, status, written);
}
