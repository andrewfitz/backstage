// Portions derived from the Microsoft Windows Driver Samples IndirectDisplay driver.
// Copyright (c) Microsoft Corporation. See LICENSE.Microsoft.txt.

#define WIN32_NO_STATUS
#include "Driver.h"
#undef WIN32_NO_STATUS
#include <ntstatus.h>

#include <avrt.h>
#include <d3d11.h>
#include <dxgi1_4.h>
#include <wrl.h>

#include <cstring>
#include <memory>
#include <new>

#include "Control.h"
#include "Edid.h"

extern "C" DRIVER_INITIALIZE DriverEntry;

namespace {

using backstage::Mode;
using Microsoft::WRL::ComPtr;

struct Slot {
    IDDCX_MONITOR monitor;
    backstage::Edid edid;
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

class FrameWorker {
public:
    explicit FrameWorker(const IDARG_IN_SETSWAPCHAIN& assignment) :
        swapChain_(assignment.hSwapChain),
        renderAdapter_(assignment.RenderAdapterLuid),
        frameReady_(assignment.hNextSurfaceAvailable)
    {
    }

    bool Start()
    {
        stop_ = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        if (!stop_) {
            return false;
        }
        thread_ = CreateThread(nullptr, 0, RunThread, this, 0, nullptr);
        return thread_ != nullptr;
    }

    ~FrameWorker()
    {
        if (thread_) {
            SetEvent(stop_);
            WaitForSingleObject(thread_, INFINITE);
            CloseHandle(thread_);
        }
        if (stop_) {
            CloseHandle(stop_);
        }
    }

    FrameWorker(const FrameWorker&) = delete;
    FrameWorker& operator=(const FrameWorker&) = delete;

private:
    static DWORD WINAPI RunThread(void* argument)
    {
        auto& worker = *static_cast<FrameWorker*>(argument);
        DWORD taskIndex = 0;
        HANDLE mmcss = AvSetMmThreadCharacteristicsW(L"Distribution", &taskIndex);
        worker.ConsumeFrames();
        // IddCx can assign a replacement if the render device or swap chain was lost.
        WdfObjectDelete(worker.swapChain_);
        if (mmcss) {
            AvRevertMmThreadCharacteristics(mmcss);
        }
        return 0;
    }

    void ConsumeFrames()
    {
        ComPtr<IDXGIFactory4> factory;
        ComPtr<IDXGIAdapter> adapter;
        ComPtr<ID3D11Device> device;
        ComPtr<IDXGIDevice> dxgiDevice;
        if (FAILED(CreateDXGIFactory2(0, IID_PPV_ARGS(&factory))) ||
            FAILED(factory->EnumAdapterByLuid(renderAdapter_, IID_PPV_ARGS(&adapter))) ||
            FAILED(D3D11CreateDevice(adapter.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, nullptr, 0, D3D11_SDK_VERSION,
                &device, nullptr, nullptr)) || FAILED(device.As(&dxgiDevice))) {
            return;
        }

        IDARG_IN_SWAPCHAINSETDEVICE setDevice{};
        setDevice.pDevice = dxgiDevice.Get();
        if (FAILED(IddCxSwapChainSetDevice(swapChain_, &setDevice))) {
            return;
        }

        const HANDLE events[] = {stop_, frameReady_};
        while (WaitForSingleObject(stop_, 0) == WAIT_TIMEOUT) {
            IDARG_OUT_RELEASEANDACQUIREBUFFER buffer{};
            const HRESULT result = IddCxSwapChainReleaseAndAcquireBuffer(swapChain_, &buffer);
            if (result == E_PENDING) {
                const DWORD wait = WaitForMultipleObjects(ARRAYSIZE(events), events, FALSE, 250);
                // A lost device might never signal another frame.
                if (wait != WAIT_OBJECT_0 + 1 &&
                    (wait != WAIT_TIMEOUT || FAILED(device->GetDeviceRemovedReason()))) {
                    return;
                }
                continue;
            }
            if (FAILED(result)) {
                return;
            }
            // Release the returned COM reference without reading or copying the surface.
            buffer.MetaData.pSurface->Release();
            if (FAILED(IddCxSwapChainFinishedProcessingFrame(swapChain_))) {
                return;
            }
        }
    }

    const IDDCX_SWAPCHAIN swapChain_;
    const LUID renderAdapter_;
    const HANDLE frameReady_;
    HANDLE stop_ = nullptr;
    HANDLE thread_ = nullptr;
};

struct MonitorContext {
    Mode preferred;
    FrameWorker* worker;
};
WDF_DECLARE_CONTEXT_TYPE(MonitorContext);

EVT_WDF_DRIVER_DEVICE_ADD DeviceAdd;
EVT_WDF_DEVICE_D0_ENTRY DeviceD0Entry;
EVT_WDF_OBJECT_CONTEXT_CLEANUP MonitorCleanup;
EVT_IDD_CX_ADAPTER_INIT_FINISHED AdapterInitFinished;
EVT_IDD_CX_ADAPTER_COMMIT_MODES AdapterCommitModes;
EVT_IDD_CX_PARSE_MONITOR_DESCRIPTION ParseMonitorDescription;
EVT_IDD_CX_MONITOR_QUERY_TARGET_MODES QueryTargetModes;
EVT_IDD_CX_MONITOR_ASSIGN_SWAPCHAIN AssignSwapChain;
EVT_IDD_CX_MONITOR_UNASSIGN_SWAPCHAIN UnassignSwapChain;

_Use_decl_annotations_
NTSTATUS DeviceAdd(WDFDRIVER, PWDFDEVICE_INIT deviceInit)
{
    WDF_PNPPOWER_EVENT_CALLBACKS power;
    WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&power);
    power.EvtDeviceD0Entry = DeviceD0Entry;
    WdfDeviceInitSetPnpPowerEventCallbacks(deviceInit, &power);

    IDD_CX_CLIENT_CONFIG idd;
    IDD_CX_CLIENT_CONFIG_INIT(&idd);
    idd.EvtIddCxDeviceIoControl = BsdControlDeviceIoControl;
    idd.EvtIddCxAdapterInitFinished = AdapterInitFinished;
    idd.EvtIddCxAdapterCommitModes = AdapterCommitModes;
    idd.EvtIddCxParseMonitorDescription = ParseMonitorDescription;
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

    const UINT count = EnumerateModes(preferred, [](UINT, Mode) {});
    output->MonitorModeBufferOutputCount = count;
    output->PreferredMonitorModeIdx = 0;
    if (input->MonitorModeBufferInputCount == 0) {
        return STATUS_SUCCESS;
    }
    if (input->MonitorModeBufferInputCount < count) {
        return STATUS_BUFFER_TOO_SMALL;
    }
    EnumerateModes(preferred, [&](UINT index, Mode mode) {
        auto& monitorMode = input->pMonitorModes[index];
        monitorMode = {};
        monitorMode.Size = sizeof(monitorMode);
        monitorMode.Origin = index == 0 ? IDDCX_MONITOR_MODE_ORIGIN_MONITORDESCRIPTOR :
            IDDCX_MONITOR_MODE_ORIGIN_DRIVER;
        FillSignalInfo(monitorMode.MonitorVideoSignalInfo, mode, true);
    });
    return STATUS_SUCCESS;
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

_Use_decl_annotations_
void MonitorCleanup(WDFOBJECT monitor)
{
    auto* context = WdfObjectGet_MonitorContext(monitor);
    delete context->worker;
    context->worker = nullptr;
}

_Use_decl_annotations_
NTSTATUS AssignSwapChain(IDDCX_MONITOR monitor, const IDARG_IN_SETSWAPCHAIN* input)
{
    auto* context = WdfObjectGet_MonitorContext(monitor);
    delete context->worker;
    context->worker = nullptr;
    std::unique_ptr<FrameWorker> worker(new (std::nothrow) FrameWorker(*input));
    if (!worker || !worker->Start()) {
        return STATUS_GRAPHICS_INDIRECT_DISPLAY_ABANDON_SWAPCHAIN;
    }
    context->worker = worker.release();
    return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS UnassignSwapChain(IDDCX_MONITOR monitor)
{
    auto* context = WdfObjectGet_MonitorContext(monitor);
    delete context->worker;
    context->worker = nullptr;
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
    WdfObjectGet_MonitorContext(created.MonitorObject)->preferred = mode;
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
