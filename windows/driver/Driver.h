#pragma once

#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#include <wudfwdm.h>
#include <wdf.h>
#include <iddcx.h>

#include "Protocol.h"

// The control layer serializes monitor operations on each slot.
NTSTATUS BsdMonitorPlug(WDFDEVICE device, const BSD_PLUG& request);
NTSTATUS BsdMonitorUnplug(WDFDEVICE device, UINT32 slot);

BSD_FRAME_STATE BsdFrameState(WDFDEVICE device);

[[noreturn]] void BsdFailControlDrain(WDFDEVICE device, ULONG reason);
