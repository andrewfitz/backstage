#pragma once

#include <windows.h>
#include <wudfwdm.h>
#include <wdf.h>
#include <iddcx.h>

#include "Protocol.h"

NTSTATUS BsdControlConfigure(PWDFDEVICE_INIT deviceInit);
NTSTATUS BsdControlInitialize(WDFDEVICE device);
EVT_IDD_CX_DEVICE_IO_CONTROL BsdControlDeviceIoControl;
