#pragma once

#ifdef _WIN32
#include <windows.h>
#include <wudfwdm.h>
#include <wdf.h>
#include <iddcx.h>
#endif

#include "Protocol.h"

#include <cstddef>
#include <cstring>

namespace backstage {

inline bool IsInteractiveControlSession(uint32_t processSession, uint32_t tokenSession, bool interactive)
{
    return interactive && tokenSession != 0 && tokenSession != BSD_NO_CONSOLE_SESSION &&
        (processSession == BSD_NO_CONSOLE_SESSION || processSession == tokenSession);
}

struct ControlIdentity {
    // Windows SIDs hold an 8-byte header and at most fifteen 32-bit subauthorities.
    static constexpr std::size_t MaxSidSize = 68;
    alignas(uint32_t) uint8_t sid[MaxSidSize];
    uint32_t sidSize;
    uint32_t session;
    uint32_t logonLow;
    int32_t logonHigh;

    bool Available() const
    {
        return sidSize >= 8 && sidSize <= MaxSidSize &&
            session != 0 && session != BSD_NO_CONSOLE_SESSION;
    }
};

inline bool SameControlIdentity(const ControlIdentity& first, const ControlIdentity& second)
{
    return first.Available() && second.Available() &&
        first.session == second.session && first.logonLow == second.logonLow &&
        first.logonHigh == second.logonHigh && first.sidSize == second.sidSize &&
        std::memcmp(first.sid, second.sid, first.sidSize) == 0;
}

} // namespace backstage

#ifdef _WIN32
NTSTATUS BsdControlConfigure(PWDFDEVICE_INIT deviceInit);
NTSTATUS BsdControlInitialize(WDFDEVICE device);
NTSTATUS BsdControlStart(WDFDEVICE device);
NTSTATUS BsdControlStop(WDFDEVICE device);
void BsdControlSurpriseRemoval(WDFDEVICE device);
EVT_IDD_CX_DEVICE_IO_CONTROL BsdControlDeviceIoControl;
#endif
