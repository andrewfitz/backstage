"""Exercise the registered default-mode callback without loading the driver."""

import os
from pathlib import Path
import subprocess
import tempfile


driver = Path(__file__).resolve().parents[1]
source = (driver / "Driver.cpp").read_text(encoding="utf-8")
assert "idd.EvtIddCxMonitorGetDefaultDescriptionModes = GetDefaultDescriptionModes;" in source
start = source.index("void FillSignalInfo(")
end = source.index("_Use_decl_annotations_\nNTSTATUS ParseMonitorDescription(", start)

fixture = r"""
#include "Edid.h"
#include <cassert>
#include <iterator>

using backstage::Mode;
using UINT = unsigned int;
using UINT64 = std::uint64_t;
using NTSTATUS = std::int32_t;
constexpr NTSTATUS STATUS_SUCCESS = 0;
constexpr NTSTATUS STATUS_BUFFER_TOO_SMALL = static_cast<NTSTATUS>(0xc0000023);
constexpr UINT DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE = 1;
#define _Use_decl_annotations_

struct DISPLAYCONFIG_VIDEO_SIGNAL_INFO {
    struct { UINT cx, cy; } activeSize, totalSize;
    struct { UINT vSyncFreqDivider, videoStandard; } AdditionalSignalInfo;
    struct { UINT Numerator, Denominator; } vSyncFreq, hSyncFreq;
    UINT scanLineOrdering;
    UINT64 pixelRate;
};
enum IDDCX_MONITOR_MODE_ORIGIN {
    IDDCX_MONITOR_MODE_ORIGIN_MONITORDESCRIPTOR,
    IDDCX_MONITOR_MODE_ORIGIN_DRIVER,
};
struct IDDCX_MONITOR_MODE {
    UINT Size;
    IDDCX_MONITOR_MODE_ORIGIN Origin;
    DISPLAYCONFIG_VIDEO_SIGNAL_INFO MonitorVideoSignalInfo;
};
struct MonitorContext { Mode preferred; };
using IDDCX_MONITOR = MonitorContext*;
MonitorContext* WdfObjectGet_MonitorContext(IDDCX_MONITOR monitor) { return monitor; }
struct IDARG_IN_GETDEFAULTDESCRIPTIONMODES {
    UINT DefaultMonitorModeBufferInputCount;
    IDDCX_MONITOR_MODE* pDefaultMonitorModes;
};
struct IDARG_OUT_GETDEFAULTDESCRIPTIONMODES {
    UINT DefaultMonitorModeBufferOutputCount;
    UINT PreferredMonitorModeIdx;
};
"""

checks = r"""
int main()
{
    constexpr UINT stockCount = std::size(backstage::SdrModes);
    MonitorContext absentPreferred{};
    MonitorContext custom{{1234, 789}};
    IDARG_OUT_GETDEFAULTDESCRIPTIONMODES output{};
    IDARG_IN_GETDEFAULTDESCRIPTIONMODES input{0, nullptr};
    assert(GetDefaultDescriptionModes(&absentPreferred, &input, &output) == STATUS_SUCCESS);
    assert(output.DefaultMonitorModeBufferOutputCount == stockCount);
    assert(output.PreferredMonitorModeIdx == 0);

    input.DefaultMonitorModeBufferInputCount = 1;
    assert(GetDefaultDescriptionModes(&custom, &input, &output) == STATUS_SUCCESS);
    assert(output.DefaultMonitorModeBufferOutputCount == stockCount + 1);

    IDDCX_MONITOR_MODE modes[stockCount + 2]{};
    modes[0].Size = 42;
    input.pDefaultMonitorModes = modes;
    assert(GetDefaultDescriptionModes(&custom, &input, &output) == STATUS_BUFFER_TOO_SMALL);
    assert(output.DefaultMonitorModeBufferOutputCount == stockCount + 1);
    assert(modes[0].Size == 42);
    input.DefaultMonitorModeBufferInputCount = stockCount + 2;
    assert(GetDefaultDescriptionModes(&custom, &input, &output) == STATUS_SUCCESS);
    assert(output.PreferredMonitorModeIdx == 0);
    assert(modes[0].MonitorVideoSignalInfo.activeSize.cx == 1234);
    assert(modes[0].MonitorVideoSignalInfo.activeSize.cy == 789);
    assert(modes[stockCount + 1].Size == 0);
    for (UINT i = 0; i < stockCount + 1; ++i) {
        const auto& mode = modes[i];
        const auto& signal = mode.MonitorVideoSignalInfo;
        assert(mode.Size == sizeof(mode));
        assert(mode.Origin == IDDCX_MONITOR_MODE_ORIGIN_DRIVER);
        assert(signal.vSyncFreq.Numerator == backstage::RefreshHz);
        assert(signal.vSyncFreq.Denominator == 1);
        assert(signal.AdditionalSignalInfo.vSyncFreqDivider == 0);
        assert(signal.pixelRate == UINT64{signal.totalSize.cx} * signal.totalSize.cy * backstage::RefreshHz);
        for (UINT j = 0; j < i; ++j) {
            auto previous = modes[j].MonitorVideoSignalInfo.activeSize;
            assert(previous.cx != signal.activeSize.cx || previous.cy != signal.activeSize.cy);
        }
    }

    MonitorContext stockPreferred{backstage::SdrModes[3]};
    assert(GetDefaultDescriptionModes(&stockPreferred, &input, &output) == STATUS_SUCCESS);
    assert(output.DefaultMonitorModeBufferOutputCount == stockCount);
    assert(modes[0].MonitorVideoSignalInfo.activeSize.cy == stockPreferred.preferred.height);
    assert(GetDefaultDescriptionModes(nullptr, &input, &output) == STATUS_SUCCESS);
    assert(modes[0].MonitorVideoSignalInfo.activeSize.cx == backstage::SdrModes[0].width);

    UINT count = 0;
    assert(FillMonitorModes(custom.preferred, IDDCX_MONITOR_MODE_ORIGIN_MONITORDESCRIPTOR,
        stockCount + 2, modes, count) == STATUS_SUCCESS);
    assert(modes[0].Origin == IDDCX_MONITOR_MODE_ORIGIN_MONITORDESCRIPTOR);
    assert(modes[1].Origin == IDDCX_MONITOR_MODE_ORIGIN_DRIVER);
}
"""

with tempfile.TemporaryDirectory(prefix="backstage-default-modes-") as temporary:
    directory = Path(temporary)
    harness = directory / "default_modes.cpp"
    executable = directory / "default_modes"
    harness.write_text(fixture + source[start:end] + checks, encoding="utf-8")
    subprocess.run(
        [os.environ.get("CXX", "c++"), "-std=c++17", "-Wall", "-Wextra", "-Werror",
         "-I", str(driver), str(harness), "-o", str(executable)],
        check=True,
    )
    subprocess.run([str(executable)], check=True, timeout=10)
