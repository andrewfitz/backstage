// Portions derived from the Microsoft Windows Driver Samples IndirectDisplay driver.
// Copyright (c) Microsoft Corporation. See LICENSE.Microsoft.txt.

#include "Driver.h"

#include <avrt.h>
#include <bcrypt.h>
#include <d3d11.h>
#include <dxgi1_4.h>
#include <intrin.h>
#include <wrl.h>

#include <atomic>
#include <cstring>
#include <memory>
#include <new>

#include "Control.h"
#include "Edid.h"

extern "C" DRIVER_INITIALIZE DriverEntry;

namespace {

using backstage::Mode;
using Microsoft::WRL::ComPtr;

class FrameWorker;

struct Slot {
    IDDCX_MONITOR monitor;
    backstage::Edid edid;
    // Guards publication and inspection of the monitor-owned worker pointer.
    SRWLOCK frameLock;
    FrameWorker* worker;
};

struct DeviceContext {
    PVOID volatile adapter;
    Slot slots[BSD_MAX_SLOTS];
};
WDF_DECLARE_CONTEXT_TYPE(DeviceContext);

struct AdapterContext {
    volatile LONG initializationFinished;
    NTSTATUS initializationStatus;
};
WDF_DECLARE_CONTEXT_TYPE(AdapterContext);

[[noreturn]] void FailDriver(IDDCX_ADAPTER adapter, ULONG reason)
{
    // An in-flight DDI cannot be cancelled safely. Request restart of the
    // dedicated BackstageDisplayGroup host via the class extension.
    IDARG_IN_REPORTCRITICALERROR error{};
    error.MajorErrorCode = 0xb5;
    error.MinorErrorCode = reason;
    IddCxReportCriticalError(adapter, &error);
    // Reporting returns only on failure. Stop the host before live calls can
    // observe invalidated framework objects.
    __fastfail(FAST_FAIL_FATAL_APP_EXIT);
}

class FrameWorker {
public:
    FrameWorker(IDDCX_ADAPTER adapter, const IDARG_IN_SETSWAPCHAIN& assignment, uint64_t generation) :
        adapter_(adapter),
        swapChain_(assignment.hSwapChain),
        renderAdapter_(assignment.RenderAdapterLuid),
        generation_(generation)
    {
    }

    bool Start(HANDLE frameReady)
    {
        ready_ = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        stop_ = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        callbackDeleteDone_ = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        if (!ready_ || !stop_ || !callbackDeleteDone_ ||
            !DuplicateHandle(GetCurrentProcess(), frameReady, GetCurrentProcess(),
                &frameReady_, SYNCHRONIZE, FALSE, 0) ||
            !GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                reinterpret_cast<LPCWSTR>(&RunThread), &module_)) {
            return false;
        }
        AddRef();
        thread_ = CreateThread(nullptr, 0, RunThread, this, 0, &threadId_);
        if (!thread_) {
            Release();
            return false;
        }
        return true;
    }

    ~FrameWorker()
    {
        if (thread_) {
            CloseHandle(thread_);
        } else if (module_) {
            FreeLibrary(module_);
        }
        if (ready_) {
            CloseHandle(ready_);
        }
        if (stop_) {
            CloseHandle(stop_);
        }
        if (callbackDeleteDone_) {
            CloseHandle(callbackDeleteDone_);
        }
        if (frameReady_) {
            CloseHandle(frameReady_);
        }
    }

    FrameWorker(const FrameWorker&) = delete;
    FrameWorker& operator=(const FrameWorker&) = delete;

    void Publish()
    {
        if (!SetEvent(ready_)) {
            FailQuiesce(1);
        }
    }

    void AddRef()
    {
        refs_.fetch_add(1, std::memory_order_relaxed);
    }

    void Release()
    {
        if (refs_.fetch_sub(1, std::memory_order_acq_rel) == 1) {
            delete this;
        }
    }

    BSD_FRAME_SLOT_STATE Snapshot() const
    {
        const auto completed = completedFrames_.load();
        return generation_ != 0 && !Stopping() ? BSD_FRAME_SLOT_STATE{generation_, completed}
                                                : BSD_FRAME_SLOT_STATE{};
    }

    void Stop(bool releaseSwapChain)
    {
        auto expected = ExitOwner::Processing;
        exitOwner_.compare_exchange_strong(expected, ExitOwner::Stopping);
        if (!SetEvent(stop_)) {
            FailQuiesce(2);
        }
        if (expected == ExitOwner::WorkerDelete && releaseSwapChain) {
            // Work has drained. Deletion may itself have dispatched unassign.
            // SwapChainCleanup is the lifetime barrier for the WDF handle.
            return;
        }
        if (!releaseSwapChain) {
            expected = ExitOwner::Stopping;
            if (!exitOwner_.compare_exchange_strong(expected, ExitOwner::FrameworkDelete)) {
                if (expected == ExitOwner::WorkerDelete && GetCurrentThreadId() == threadId_) {
                    return;
                }
                if (expected == ExitOwner::CallbackDelete) {
                    if (GetCurrentThreadId() != callbackDeleteThreadId_.load()) {
                        WaitForQuiesce(callbackDeleteDone_, 5);
                    }
                    return;
                }
            }
        }
        if (GetCurrentThreadId() == threadId_ &&
            WaitForSingleObject(thread_, 0) != WAIT_OBJECT_0) {
            // Reentry from a frame DDI occurs before that call has unwound.
            // Returning would invalidate the swap chain underneath the call.
            FailQuiesce(7);
        }
        WaitForQuiesce(thread_, 3);
        if (releaseSwapChain) {
            callbackDeleteThreadId_.store(GetCurrentThreadId());
            expected = ExitOwner::Stopping;
            if (exitOwner_.compare_exchange_strong(expected, ExitOwner::CallbackDelete)) {
                WdfObjectDelete(swapChain_);
                if (!SetEvent(callbackDeleteDone_)) {
                    FailQuiesce(6);
                }
            }
        }
    }

private:
    enum class ExitOwner { Processing, Stopping, WorkerDelete, CallbackDelete, FrameworkDelete };

    [[noreturn]] void FailQuiesce(ULONG reason) const
    {
        FailDriver(adapter_, reason);
    }

    void WaitForQuiesce(HANDLE event, ULONG reason) const
    {
        constexpr DWORD quiesceTimeoutMs = 2000;
        if (WaitForSingleObject(event, quiesceTimeoutMs) != WAIT_OBJECT_0) {
            FailQuiesce(reason);
        }
    }

    bool Stopping() const
    {
        return exitOwner_.load() != ExitOwner::Processing;
    }

    static DWORD WINAPI RunThread(void* argument)
    {
        auto* worker = static_cast<FrameWorker*>(argument);
        worker->WaitForQuiesce(worker->ready_, 4);
        DWORD taskIndex = 0;
        HANDLE mmcss = AvSetMmThreadCharacteristicsW(L"Distribution", &taskIndex);
        worker->ConsumeFrames();
        if (mmcss) {
            AvRevertMmThreadCharacteristics(mmcss);
        }
        auto expected = ExitOwner::Processing;
        if (worker->exitOwner_.compare_exchange_strong(expected, ExitOwner::WorkerDelete)) {
            // Request a replacement after rendering fails. A cancellation that
            // wins the race instead leaves deletion to the calling callback.
            WdfObjectDelete(worker->swapChain_);
        }
        const HMODULE module = worker->module_;
        worker->Release();
        // A reentrant callback may have released the monitor's reference.
        FreeLibraryAndExitThread(module, 0);
    }

    bool FinishFrame()
    {
        if (Stopping() || FAILED(IddCxSwapChainFinishedProcessingFrame(swapChain_))) {
            return false;
        }
        ++completedFrames_;
        return true;
    }

    void ConsumeFrames()
    {
        ComPtr<IDXGIFactory4> factory;
        ComPtr<IDXGIAdapter> adapter;
        ComPtr<ID3D11Device> device;
        ComPtr<IDXGIDevice> dxgiDevice;
        if (Stopping() || FAILED(CreateDXGIFactory2(0, IID_PPV_ARGS(&factory))) ||
            Stopping() || FAILED(factory->EnumAdapterByLuid(renderAdapter_, IID_PPV_ARGS(&adapter))) ||
            Stopping() || FAILED(D3D11CreateDevice(adapter.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, nullptr, 0, D3D11_SDK_VERSION,
                &device, nullptr, nullptr)) || FAILED(device.As(&dxgiDevice))) {
            return;
        }

        IDARG_IN_SWAPCHAINSETDEVICE setDevice{};
        setDevice.pDevice = dxgiDevice.Get();
        if (Stopping() || FAILED(IddCxSwapChainSetDevice(swapChain_, &setDevice))) {
            return;
        }

        const HANDLE events[] = {stop_, frameReady_};
        while (!Stopping()) {
            IDARG_OUT_RELEASEANDACQUIREBUFFER buffer{};
            const HRESULT result = IddCxSwapChainReleaseAndAcquireBuffer(swapChain_, &buffer);
            if (result == E_PENDING) {
                if (Stopping()) {
                    return;
                }
                const DWORD wait = WaitForMultipleObjects(ARRAYSIZE(events), events, FALSE, 250);
                // A lost device might never signal another frame.
                if (wait != WAIT_OBJECT_0 + 1 &&
                    (wait != WAIT_TIMEOUT || Stopping() || FAILED(device->GetDeviceRemovedReason()))) {
                    return;
                }
                continue;
            }
            if (FAILED(result)) {
                return;
            }
            // Release the returned COM reference without reading or copying the surface.
            buffer.MetaData.pSurface->Release();
            if (!FinishFrame()) {
                return;
            }
        }
    }

    const IDDCX_ADAPTER adapter_;
    const IDDCX_SWAPCHAIN swapChain_;
    const LUID renderAdapter_;
    const uint64_t generation_;
    std::atomic<uint64_t> completedFrames_{0};
    HANDLE frameReady_ = nullptr;
    std::atomic<unsigned> refs_{1};
    std::atomic<ExitOwner> exitOwner_{ExitOwner::Processing};
    HMODULE module_ = nullptr;
    HANDLE ready_ = nullptr;
    HANDLE stop_ = nullptr;
    HANDLE thread_ = nullptr;
    DWORD threadId_ = 0;
    std::atomic<DWORD> callbackDeleteThreadId_{0};
    HANDLE callbackDeleteDone_ = nullptr;
};

struct MonitorContext {
    Mode preferred;
    IDDCX_ADAPTER adapter;
    Slot* slot;
    FrameWorker* worker; // Guarded by slot->frameLock.
};
WDF_DECLARE_CONTEXT_TYPE(MonitorContext);

struct SwapChainContext {
    FrameWorker* worker;
};
WDF_DECLARE_CONTEXT_TYPE(SwapChainContext);

EVT_WDF_DRIVER_DEVICE_ADD DeviceAdd;
EVT_WDF_DEVICE_D0_ENTRY DeviceD0Entry;
EVT_WDF_OBJECT_CONTEXT_CLEANUP MonitorCleanup;
EVT_WDF_OBJECT_CONTEXT_CLEANUP SwapChainCleanup;
EVT_IDD_CX_ADAPTER_INIT_FINISHED AdapterInitFinished;
EVT_IDD_CX_ADAPTER_COMMIT_MODES AdapterCommitModes;
EVT_IDD_CX_PARSE_MONITOR_DESCRIPTION ParseMonitorDescription;
EVT_IDD_CX_MONITOR_GET_DEFAULT_DESCRIPTION_MODES GetDefaultDescriptionModes;
EVT_IDD_CX_MONITOR_QUERY_TARGET_MODES QueryTargetModes;
EVT_IDD_CX_MONITOR_ASSIGN_SWAPCHAIN AssignSwapChain;
EVT_IDD_CX_MONITOR_UNASSIGN_SWAPCHAIN UnassignSwapChain;

_Use_decl_annotations_
NTSTATUS DeviceAdd(WDFDRIVER, PWDFDEVICE_INIT deviceInit)
{
    WDF_PNPPOWER_EVENT_CALLBACKS power;
    WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&power);
    power.EvtDeviceD0Entry = DeviceD0Entry;
    power.EvtDeviceSelfManagedIoInit = BsdControlStart;
    power.EvtDeviceSelfManagedIoRestart = BsdControlStart;
    power.EvtDeviceSelfManagedIoSuspend = BsdControlStop;
    power.EvtDeviceSurpriseRemoval = BsdControlSurpriseRemoval;
    WdfDeviceInitSetPnpPowerEventCallbacks(deviceInit, &power);

    IDD_CX_CLIENT_CONFIG idd;
    IDD_CX_CLIENT_CONFIG_INIT(&idd);
    idd.EvtIddCxDeviceIoControl = BsdControlDeviceIoControl;
    idd.EvtIddCxAdapterInitFinished = AdapterInitFinished;
    idd.EvtIddCxAdapterCommitModes = AdapterCommitModes;
    idd.EvtIddCxParseMonitorDescription = ParseMonitorDescription;
    idd.EvtIddCxMonitorGetDefaultDescriptionModes = GetDefaultDescriptionModes;
    idd.EvtIddCxMonitorQueryTargetModes = QueryTargetModes;
    idd.EvtIddCxMonitorAssignSwapChain = AssignSwapChain;
    idd.EvtIddCxMonitorUnassignSwapChain = UnassignSwapChain;

    NTSTATUS status = BsdControlConfigure(deviceInit);
    if (!NT_SUCCESS(status)) {
        return status;
    }
    status = IddCxDeviceInitConfig(deviceInit, &idd);
    if (!NT_SUCCESS(status)) {
        return status;
    }

    WDF_OBJECT_ATTRIBUTES attributes;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attributes, DeviceContext);
    attributes.SynchronizationScope = WdfSynchronizationScopeNone;
    WDFDEVICE device = nullptr;
    status = WdfDeviceCreate(&deviceInit, &attributes, &device);
    if (!NT_SUCCESS(status)) {
        return status;
    }
    auto* context = WdfObjectGet_DeviceContext(device);
    for (auto& slot : context->slots) {
        InitializeSRWLock(&slot.frameLock);
    }
    status = IddCxDeviceInitialize(device);
    if (!NT_SUCCESS(status)) {
        return status;
    }
    return BsdControlInitialize(device);
}

_Use_decl_annotations_
NTSTATUS DeviceD0Entry(WDFDEVICE device, WDF_POWER_DEVICE_STATE)
{
    auto* context = WdfObjectGet_DeviceContext(device);
    // The adapter is a child of this WDF device and survives subsequent D0 entries.
    if (InterlockedCompareExchangePointer(&context->adapter, nullptr, nullptr)) {
        return STATUS_SUCCESS;
    }

    IDDCX_ENDPOINT_VERSION version{};
    version.Size = sizeof(version);
    version.MajorVer = 1;

    IDDCX_ADAPTER_CAPS caps{};
    caps.Size = sizeof(caps);
    caps.MaxMonitorsSupported = BSD_MAX_SLOTS;
    caps.EndPointDiagnostics.Size = sizeof(caps.EndPointDiagnostics);
    caps.EndPointDiagnostics.GammaSupport = IDDCX_FEATURE_IMPLEMENTATION_NONE;
    caps.EndPointDiagnostics.TransmissionType = IDDCX_TRANSMISSION_TYPE_WIRED_OTHER;
    caps.EndPointDiagnostics.pEndPointFriendlyName = L"Backstage";
    caps.EndPointDiagnostics.pEndPointManufacturerName = L"Backstage";
    caps.EndPointDiagnostics.pEndPointModelName = L"Backstage Display Adapter";
    caps.EndPointDiagnostics.pHardwareVersion = &version;
    caps.EndPointDiagnostics.pFirmwareVersion = &version;

    WDF_OBJECT_ATTRIBUTES attributes;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attributes, AdapterContext);
    IDARG_IN_ADAPTER_INIT init{};
    init.WdfDevice = device;
    init.pCaps = &caps;
    init.ObjectAttributes = &attributes;
    IDARG_OUT_ADAPTER_INIT output{};
    const NTSTATUS status = IddCxAdapterInitAsync(&init, &output);
    if (NT_SUCCESS(status)) {
        InterlockedExchangePointer(&context->adapter, output.AdapterObject);
    }
    return status;
}

_Use_decl_annotations_
NTSTATUS AdapterInitFinished(IDDCX_ADAPTER adapter, const IDARG_IN_ADAPTER_INIT_FINISHED* input)
{
    auto* context = WdfObjectGet_AdapterContext(adapter);
    context->initializationStatus = input->AdapterInitStatus;
    InterlockedExchange(&context->initializationFinished, 1);
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS AdapterCommitModes(IDDCX_ADAPTER, const IDARG_IN_COMMITMODES*)
{
    // The virtual monitor has no physical timing generator to program.
    return STATUS_SUCCESS;
}

void FillSignalInfo(DISPLAYCONFIG_VIDEO_SIGNAL_INFO& signal, Mode mode, bool monitorMode)
{
    signal.activeSize.cx = mode.width;
    signal.activeSize.cy = mode.height;
    signal.totalSize.cx = backstage::HorizontalTotal(mode);
    signal.totalSize.cy = backstage::VerticalTotal(mode);
    signal.AdditionalSignalInfo.vSyncFreqDivider = monitorMode ? 0 : 1;
    signal.AdditionalSignalInfo.videoStandard = 255;
    signal.vSyncFreq = {backstage::RefreshHz, 1};
    signal.hSyncFreq = {backstage::RefreshHz * signal.totalSize.cy, 1};
    signal.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
    signal.pixelRate = UINT64{signal.totalSize.cx} * signal.totalSize.cy * backstage::RefreshHz;
}

// Put the requested mode first, including custom sizes, and omit duplicate stock modes.
template <typename Emit>
UINT EnumerateModes(Mode preferred, Emit emit)
{
    UINT index = 0;
    emit(index++, preferred);
    for (const Mode mode : backstage::SdrModes) {
        if (!backstage::SameMode(mode, preferred)) {
            emit(index++, mode);
        }
    }
    return index;
}

NTSTATUS FillMonitorModes(Mode preferred, IDDCX_MONITOR_MODE_ORIGIN preferredOrigin,
    UINT capacity, IDDCX_MONITOR_MODE* modes, UINT& count)
{
    count = EnumerateModes(preferred, [](UINT, Mode) {});
    if (capacity == 0 || !modes) {
        return STATUS_SUCCESS;
    }
    if (capacity < count) {
        return STATUS_BUFFER_TOO_SMALL;
    }
    EnumerateModes(preferred, [&](UINT index, Mode mode) {
        auto& monitorMode = modes[index];
        monitorMode = {};
        monitorMode.Size = sizeof(monitorMode);
        monitorMode.Origin = index == 0 ? preferredOrigin : IDDCX_MONITOR_MODE_ORIGIN_DRIVER;
        FillSignalInfo(monitorMode.MonitorVideoSignalInfo, mode, true);
    });
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS GetDefaultDescriptionModes(IDDCX_MONITOR monitor,
    const IDARG_IN_GETDEFAULTDESCRIPTIONMODES* input, IDARG_OUT_GETDEFAULTDESCRIPTIONMODES* output)
{
    const auto* context = WdfObjectGet_MonitorContext(monitor);
    const Mode preferred = context && backstage::ValidMode(context->preferred)
        ? context->preferred : backstage::SdrModes[0];
    output->PreferredMonitorModeIdx = 0;
    return FillMonitorModes(preferred, IDDCX_MONITOR_MODE_ORIGIN_DRIVER,
        input->DefaultMonitorModeBufferInputCount, input->pDefaultMonitorModes,
        output->DefaultMonitorModeBufferOutputCount);
}

_Use_decl_annotations_
NTSTATUS ParseMonitorDescription(const IDARG_IN_PARSEMONITORDESCRIPTION* input,
    IDARG_OUT_PARSEMONITORDESCRIPTION* output)
{
    const auto& description = input->MonitorDescription;
    if (description.Type != IDDCX_MONITOR_DESCRIPTION_TYPE_EDID ||
        description.DataSize != sizeof(backstage::Edid) || !description.pData) {
        return STATUS_INVALID_PARAMETER;
    }
    const auto* edid = static_cast<const uint8_t*>(description.pData);
    const UINT32 slot = edid[10];
    const Mode preferred = backstage::ReadPreferredMode(edid);
    if (slot < 1 || slot > BSD_MAX_SLOTS || !backstage::ValidMode(preferred) ||
        (std::memcmp(backstage::BuildEdid(slot, preferred, 100).data(), edid, sizeof(backstage::Edid)) != 0 &&
         std::memcmp(backstage::BuildEdid(slot, preferred, 200).data(), edid, sizeof(backstage::Edid)) != 0)) {
        return STATUS_INVALID_PARAMETER;
    }

    output->PreferredMonitorModeIdx = 0;
    return FillMonitorModes(preferred, IDDCX_MONITOR_MODE_ORIGIN_MONITORDESCRIPTOR,
        input->MonitorModeBufferInputCount, input->pMonitorModes,
        output->MonitorModeBufferOutputCount);
}

_Use_decl_annotations_
NTSTATUS QueryTargetModes(IDDCX_MONITOR monitor, const IDARG_IN_QUERYTARGETMODES* input,
    IDARG_OUT_QUERYTARGETMODES* output)
{
    const Mode preferred = WdfObjectGet_MonitorContext(monitor)->preferred;
    const UINT count = EnumerateModes(preferred, [](UINT, Mode) {});
    output->TargetModeBufferOutputCount = count;
    if (input->TargetModeBufferInputCount == 0) {
        return STATUS_SUCCESS;
    }
    if (input->TargetModeBufferInputCount < count) {
        return STATUS_BUFFER_TOO_SMALL;
    }
    EnumerateModes(preferred, [&](UINT index, Mode mode) {
        auto& target = input->pTargetModes[index];
        target = {};
        target.Size = sizeof(target);
        FillSignalInfo(target.TargetVideoSignalInfo.targetVideoSignalInfo, mode, false);
    });
    return STATUS_SUCCESS;
}

void StopMonitorWorker(MonitorContext* context, bool releaseSwapChain)
{
    if (!context->slot) {
        return;
    }
    auto& slot = *context->slot;
    AcquireSRWLockExclusive(&slot.frameLock);
    // Unpublish before stopping the worker, since deletion can reenter callbacks.
    auto* worker = context->worker;
    context->worker = nullptr;
    if (worker && slot.worker == worker) {
        slot.worker = nullptr;
    }
    ReleaseSRWLockExclusive(&slot.frameLock);
    if (worker) {
        worker->Stop(releaseSwapChain);
        worker->Release();
    }
}

_Use_decl_annotations_
void MonitorCleanup(WDFOBJECT monitor)
{
    StopMonitorWorker(WdfObjectGet_MonitorContext(monitor), false);
}

_Use_decl_annotations_
void SwapChainCleanup(WDFOBJECT swapChain)
{
    auto* context = WdfObjectGet_SwapChainContext(swapChain);
    if (context->worker) {
        context->worker->Stop(false);
        context->worker->Release();
    }
}

_Use_decl_annotations_
NTSTATUS AssignSwapChain(IDDCX_MONITOR monitor, const IDARG_IN_SETSWAPCHAIN* input)
{
    auto* context = WdfObjectGet_MonitorContext(monitor);
    StopMonitorWorker(context, true);
    WDF_OBJECT_ATTRIBUTES attributes;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attributes, SwapChainContext);
    attributes.EvtCleanupCallback = SwapChainCleanup;
    void* allocatedContext = nullptr;
    if (WdfObjectAllocateContext(input->hSwapChain, &attributes, &allocatedContext) != STATUS_SUCCESS) {
        return STATUS_GRAPHICS_INDIRECT_DISPLAY_ABANDON_SWAPCHAIN;
    }
    uint64_t generation{};
    if (!NT_SUCCESS(BCryptGenRandom(nullptr, reinterpret_cast<PUCHAR>(&generation),
        static_cast<ULONG>(sizeof(generation)), BCRYPT_USE_SYSTEM_PREFERRED_RNG))) {
        // Telemetry is optional and must not keep the monitor from rendering.
        generation = 0;
    }
    std::unique_ptr<FrameWorker> worker(new (std::nothrow) FrameWorker(context->adapter, *input, generation));
    if (!worker || !worker->Start(input->hNextSurfaceAvailable)) {
        return STATUS_GRAPHICS_INDIRECT_DISPLAY_ABANDON_SWAPCHAIN;
    }
    worker->AddRef();
    static_cast<SwapChainContext*>(allocatedContext)->worker = worker.get();
    auto* published = worker.release();
    auto& slot = *context->slot;
    AcquireSRWLockExclusive(&slot.frameLock);
    context->worker = published;
    slot.worker = published;
    published->Publish();
    ReleaseSRWLockExclusive(&slot.frameLock);
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS UnassignSwapChain(IDDCX_MONITOR monitor)
{
    StopMonitorWorker(WdfObjectGet_MonitorContext(monitor), true);
    return STATUS_SUCCESS;
}

} // namespace

extern "C" BOOL WINAPI DllMain(HINSTANCE, DWORD, LPVOID)
{
    return TRUE;
}

_Use_decl_annotations_
extern "C" NTSTATUS DriverEntry(PDRIVER_OBJECT driver, PUNICODE_STRING registryPath)
{
    WDF_DRIVER_CONFIG config;
    WDF_DRIVER_CONFIG_INIT(&config, DeviceAdd);
    return WdfDriverCreate(driver, registryPath, WDF_NO_OBJECT_ATTRIBUTES, &config, WDF_NO_HANDLE);
}

BSD_FRAME_STATE BsdFrameState(WDFDEVICE device)
{
    auto* context = WdfObjectGet_DeviceContext(device);
    BSD_FRAME_STATE state{};
    for (size_t index = 0; index < BSD_MAX_SLOTS; ++index) {
        auto& slot = context->slots[index];
        AcquireSRWLockShared(&slot.frameLock);
        if (slot.worker) {
            state.slots[index] = slot.worker->Snapshot();
        }
        ReleaseSRWLockShared(&slot.frameLock);
    }
    return state;
}

[[noreturn]] void BsdFailControlDrain(WDFDEVICE device, ULONG reason)
{
    auto* context = WdfObjectGet_DeviceContext(device);
    auto adapter = static_cast<IDDCX_ADAPTER>(
        InterlockedCompareExchangePointer(&context->adapter, nullptr, nullptr));
    FailDriver(adapter, reason);
}

NTSTATUS BsdMonitorPlug(WDFDEVICE device, const BSD_PLUG& request)
{
    const Mode mode{request.width, request.height};
    if (request.slot < 1 || request.slot > BSD_MAX_SLOTS || !backstage::ValidMode(mode) ||
        (request.scalePercent != 100 && request.scalePercent != 200)) {
        return STATUS_INVALID_PARAMETER;
    }

    auto* deviceContext = WdfObjectGet_DeviceContext(device);
    const auto adapter = static_cast<IDDCX_ADAPTER>(
        InterlockedCompareExchangePointer(&deviceContext->adapter, nullptr, nullptr));
    if (!adapter) {
        return STATUS_DEVICE_NOT_READY;
    }
    auto* adapterContext = WdfObjectGet_AdapterContext(adapter);
    if (InterlockedCompareExchange(&adapterContext->initializationFinished, 0, 0) == 0) {
        return STATUS_DEVICE_NOT_READY;
    }
    if (!NT_SUCCESS(adapterContext->initializationStatus)) {
        return adapterContext->initializationStatus;
    }

    const UINT32 connector = request.slot - 1;
    auto& slot = deviceContext->slots[connector];
    if (slot.monitor) {
        return STATUS_DEVICE_BUSY;
    }
    slot.edid = backstage::BuildEdid(request.slot, mode, request.scalePercent);

    IDDCX_MONITOR_INFO monitor{};
    monitor.Size = sizeof(monitor);
    monitor.MonitorType = DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI;
    monitor.ConnectorIndex = connector;
    monitor.MonitorDescription.Size = sizeof(monitor.MonitorDescription);
    monitor.MonitorDescription.Type = IDDCX_MONITOR_DESCRIPTION_TYPE_EDID;
    monitor.MonitorDescription.DataSize = static_cast<UINT>(slot.edid.size());
    monitor.MonitorDescription.pData = slot.edid.data();
    monitor.MonitorContainerId = {0xe11301e1, 0x5400, 0x419e,
        {0x99, 0x77, 0xc8, 0x09, 0xa2, 0x0d, 0x79, static_cast<BYTE>(request.slot)}};

    WDF_OBJECT_ATTRIBUTES attributes;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attributes, MonitorContext);
    attributes.EvtCleanupCallback = MonitorCleanup;
    IDARG_IN_MONITORCREATE create{};
    create.pMonitorInfo = &monitor;
    create.ObjectAttributes = &attributes;
    IDARG_OUT_MONITORCREATE created{};
    NTSTATUS status = IddCxMonitorCreate(adapter, &create, &created);
    if (!NT_SUCCESS(status)) {
        return status;
    }
    auto* monitorContext = WdfObjectGet_MonitorContext(created.MonitorObject);
    monitorContext->preferred = mode;
    monitorContext->adapter = adapter;
    monitorContext->slot = &slot;
    IDARG_OUT_MONITORARRIVAL arrival{};
    status = IddCxMonitorArrival(created.MonitorObject, &arrival);
    if (!NT_SUCCESS(status)) {
        WdfObjectDelete(created.MonitorObject);
        return status;
    }
    slot.monitor = created.MonitorObject;
    return STATUS_SUCCESS;
}

NTSTATUS BsdMonitorUnplug(WDFDEVICE device, UINT32 slot)
{
    if (slot < 1 || slot > BSD_MAX_SLOTS) {
        return STATUS_INVALID_PARAMETER;
    }
    auto& monitor = WdfObjectGet_DeviceContext(device)->slots[slot - 1].monitor;
    if (!monitor) {
        return STATUS_NOT_FOUND;
    }
    const NTSTATUS status = IddCxMonitorDeparture(monitor);
    if (NT_SUCCESS(status)) {
        monitor = nullptr;
    }
    return status;
}
