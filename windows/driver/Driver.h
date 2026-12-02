#pragma once

#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#include <wudfwdm.h>
#include <wdf.h>
#include <iddcx.h>

#include "Protocol.h"

// The control layer serializes both operations, including timer and cleanup calls.
NTSTATUS BsdMonitorPlug(WDFDEVICE device, const BSD_PLUG& request);
NTSTATUS BsdMonitorUnplug(WDFDEVICE device, UINT32 slot);
