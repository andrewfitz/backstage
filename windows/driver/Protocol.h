#pragma once

#include <stdint.h>

#define BSD_INTERFACE_VERSION 1u
#define BSD_DRIVER_VERSION 1u
#define BSD_MAX_SLOTS 8u
#define BSD_NO_CONSOLE_SESSION UINT32_MAX

// CTL_CODE(FILE_DEVICE_UNKNOWN, function, METHOD_BUFFERED, access).
#define IOCTL_BSD_GET_VERSION 0x00226000u
#define IOCTL_BSD_GET_STATE   0x00226004u
#define IOCTL_BSD_PLUG        0x0022a008u
#define IOCTL_BSD_UNPLUG      0x0022a00cu
#define IOCTL_BSD_CLAIM       0x0022a010u
#define IOCTL_BSD_SET_LINGER  0x0022a014u
#define IOCTL_BSD_GET_FRAME_STATE 0x00226018u

typedef struct { uint32_t interfaceVersion; } BSD_HELLO;
typedef struct { uint32_t interfaceVersion, driverVersion, maxSlots; } BSD_VERSION;
typedef struct { uint8_t bytes[16]; } BSD_LEASE;
typedef struct { uint32_t slot, width, height, scalePercent; } BSD_PLUG;
typedef struct { uint32_t slot; } BSD_SLOT;
typedef struct { uint32_t slot; BSD_LEASE lease; } BSD_CLAIM;
typedef struct { uint32_t slot, seconds; } BSD_LINGER;
typedef struct {
    uint32_t state, ownerSessionId, ownedByCaller;
    uint32_t width, height, scalePercent, lingerRemainingMs;
} BSD_SLOT_STATE;
typedef struct {
    uint32_t activeConsoleSessionId;
    BSD_SLOT_STATE slots[BSD_MAX_SLOTS];
} BSD_STATE;

// A zero generation and count mean no observable assignment. The generation
// is opaque and changes when IddCx assigns a new swap chain to the slot.
typedef struct { uint64_t generation, completedFrames; } BSD_FRAME_SLOT_STATE;
typedef struct { BSD_FRAME_SLOT_STATE slots[BSD_MAX_SLOTS]; } BSD_FRAME_STATE;

#ifdef __cplusplus
static_assert(sizeof(BSD_HELLO) == 4 && sizeof(BSD_VERSION) == 12);
static_assert(sizeof(BSD_LEASE) == 16 && sizeof(BSD_PLUG) == 16);
static_assert(sizeof(BSD_SLOT) == 4 && sizeof(BSD_CLAIM) == 20);
static_assert(sizeof(BSD_LINGER) == 8 && sizeof(BSD_SLOT_STATE) == 28);
static_assert(sizeof(BSD_STATE) == 228);
static_assert(sizeof(BSD_FRAME_SLOT_STATE) == 16 && sizeof(BSD_FRAME_STATE) == 128);
#endif
