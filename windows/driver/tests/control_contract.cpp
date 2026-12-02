// Portable: c++ -std=c++17 control_contract.cpp -o control_contract
// Windows: cl /EHsc /std:c++17 control_contract.cpp
// Windows needs the device interface path and a free slot 8 in the active console.
#include "../Protocol.h"

#ifdef _WIN32
#include <windows.h>
#include <winioctl.h>
#endif

#include <array>
#include <cstdio>
#include <cstdlib>
#include <cstring>

constexpr uint32_t BufferedIoctl(uint32_t function, uint32_t access)
{
    return (0x22u << 16) | (access << 14) | (function << 2);
}

static_assert(IOCTL_BSD_GET_VERSION == BufferedIoctl(0x800, 1));
static_assert(IOCTL_BSD_GET_STATE == BufferedIoctl(0x801, 1));
static_assert(IOCTL_BSD_PLUG == BufferedIoctl(0x802, 2));
static_assert(IOCTL_BSD_UNPLUG == BufferedIoctl(0x803, 2));
static_assert(IOCTL_BSD_CLAIM == BufferedIoctl(0x804, 2));
static_assert(IOCTL_BSD_SET_LINGER == BufferedIoctl(0x805, 2));
static_assert(IOCTL_BSD_GET_FRAME_STATE == BufferedIoctl(0x806, 1));

#ifdef _WIN32
namespace {
constexpr uint32_t Slot = BSD_MAX_SLOTS;

void Require(bool condition, const char* description)
{
    if (!condition) {
        std::fprintf(stderr, "%s failed (Win32 error %lu)\n", description, GetLastError());
        std::exit(1);
    }
}

HANDLE Open(const wchar_t* path, DWORD access = GENERIC_READ | GENERIC_WRITE)
{
    HANDLE file = CreateFileW(path, access, FILE_SHARE_READ | FILE_SHARE_WRITE,
        nullptr, OPEN_EXISTING, SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, nullptr);
    Require(file != INVALID_HANDLE_VALUE, "open control interface");
    return file;
}

void Call(HANDLE file, DWORD code, void* input, DWORD inputSize, void* output, DWORD outputSize,
    bool expected, const char* description)
{
    DWORD outputBytes = 0;
    BOOL result = DeviceIoControl(file, code, input, inputSize, output, outputSize, &outputBytes, nullptr);
    Require((result != FALSE) == expected && outputBytes == (expected ? outputSize : 0), description);
}

void Hello(HANDLE file)
{
    BSD_VERSION version{};
    BSD_HELLO hello{BSD_INTERFACE_VERSION + 1};
    Call(file, IOCTL_BSD_GET_VERSION, &hello, sizeof(hello), &version, sizeof(version), false, "wrong version");
    hello.interfaceVersion = BSD_INTERFACE_VERSION;
    std::array<uint8_t, sizeof(version) + 1> oversized{};
    Call(file, IOCTL_BSD_GET_VERSION, &hello, sizeof(hello), oversized.data(),
        static_cast<DWORD>(oversized.size()), false, "oversized version output");
    Call(file, IOCTL_BSD_GET_VERSION, &hello, sizeof(hello), &version, sizeof(version), true, "handshake");
    Require(version.interfaceVersion == BSD_INTERFACE_VERSION &&
        version.driverVersion == BSD_DRIVER_VERSION && version.maxSlots == BSD_MAX_SLOTS, "version fields");
}

BSD_SLOT_STATE State(HANDLE file)
{
    BSD_STATE state{};
    Call(file, IOCTL_BSD_GET_STATE, nullptr, 0, &state, sizeof(state), true, "snapshot");
    return state.slots[Slot - 1];
}
}

int wmain(int argc, wchar_t** argv)
{
    if (argc != 2) {
        std::fputs("usage: control_contract.exe <device-interface-path>\n", stderr);
        return 2;
    }
    HANDLE owner = Open(argv[1]);
    HANDLE successor = Open(argv[1]);
    HANDLE observer = Open(argv[1], GENERIC_READ);
    BSD_FRAME_STATE frames{};
    Call(observer, IOCTL_BSD_GET_FRAME_STATE, nullptr, 0, &frames, sizeof(frames), false,
        "frame state requires negotiation");
    Hello(observer);
    Call(observer, IOCTL_BSD_GET_FRAME_STATE, nullptr, 0, &frames, sizeof(frames) - 1, false,
        "frame state rejects short output");
    Call(observer, IOCTL_BSD_GET_FRAME_STATE, nullptr, 0, &frames, sizeof(frames), true,
        "frame state on read-only handle");
    Require(frames.slots[Slot - 1].generation == 0 && frames.slots[Slot - 1].completedFrames == 0,
        "free slot has no frame assignment");
    BSD_STATE state{};
    Call(owner, IOCTL_BSD_GET_STATE, nullptr, 0, &state, sizeof(state), false, "request before handshake");
    Hello(owner);
    Call(successor, IOCTL_BSD_GET_STATE, nullptr, 0, &state, sizeof(state), false, "per-handle handshake");
    Hello(successor);
    Require(State(owner).state == 0, "slot 8 free for test");

    BSD_PLUG plug{Slot, 800, 600, 100};
    BSD_LEASE lease{};
    Call(owner, IOCTL_BSD_PLUG, &plug, sizeof(plug), &lease, sizeof(lease) - 1, false, "short plug output");
    Require(State(owner).state == 0, "short plug left slot free");
    Call(owner, IOCTL_BSD_PLUG, &plug, sizeof(plug), &lease, sizeof(lease), true, "plug");
    Require(State(owner).ownedByCaller == 1 && State(successor).ownedByCaller == 0, "handle ownership");

    BSD_SLOT number{Slot};
    Call(successor, IOCTL_BSD_UNPLUG, &number, sizeof(number), nullptr, 0, false, "non-owner unplug");
    BSD_LINGER linger{Slot, 15};
    Call(owner, IOCTL_BSD_SET_LINGER, &linger, sizeof(linger), nullptr, 0, true, "set linger");
    CloseHandle(owner);

    auto lingering = State(successor);
    Require(lingering.state == 2 && lingering.ownedByCaller == 0 && lingering.lingerRemainingMs != 0,
        "slot lingers after cleanup");

    BSD_CLAIM claim{Slot, lease};
    claim.lease.bytes[0] ^= 1;
    BSD_LEASE renewed{};
    Call(successor, IOCTL_BSD_CLAIM, &claim, sizeof(claim), &renewed, sizeof(renewed), false, "wrong lease");
    claim.lease = lease;
    Call(successor, IOCTL_BSD_CLAIM, &claim, sizeof(claim), &renewed, sizeof(renewed), true, "claim");
    Require(std::memcmp(lease.bytes, renewed.bytes, sizeof(lease.bytes)) != 0 &&
        State(successor).ownedByCaller == 1, "claim rotates lease and transfers ownership");
    Call(successor, IOCTL_BSD_UNPLUG, &number, sizeof(number), nullptr, 0, true, "unplug");
    Require(State(successor).state == 0, "slot free after unplug");
    CloseHandle(observer);
    CloseHandle(successor);
}
#else
int main()
{
    std::puts("Appendix A IOCTL codes and wire sizes match");
}
#endif
