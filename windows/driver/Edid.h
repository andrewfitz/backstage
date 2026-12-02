#pragma once

#include <array>
#include <cstddef>
#include <cstdint>

namespace backstage {

struct Mode {
    uint32_t width;
    uint32_t height;
};

inline constexpr uint32_t RefreshHz = 60;
inline constexpr Mode SdrModes[] = {
    {800, 600}, {1024, 768}, {1280, 720}, {1280, 800}, {1366, 768},
    {1440, 900}, {1600, 900}, {1680, 1050}, {1920, 1080}, {1920, 1200},
    {2048, 1152}, {2560, 1440}, {2560, 1600}, {3440, 1440}, {3840, 2160},
};

constexpr bool ValidMode(Mode mode)
{
    return mode.width >= 800 && mode.width <= 3840 &&
           mode.height >= 600 && mode.height <= 2160;
}

constexpr bool SameMode(Mode left, Mode right)
{
    return left.width == right.width && left.height == right.height;
}

// Virtual timings use a horizontal total divisible by 500 so the EDID's
// 10 kHz clock units represent exactly 60 Hz at every supported resolution.
constexpr uint32_t HorizontalTotal(Mode mode)
{
    return ((mode.width + 80 + 499) / 500) * 500;
}

constexpr uint32_t VerticalTotal(Mode mode)
{
    return mode.height + 55;
}

using Edid = std::array<uint8_t, 128>;
inline constexpr size_t PreferredTimingOffset = 54;
inline constexpr uint32_t SerialBase = 0x42534400;
inline constexpr uint16_t ProductBase = 0xb500;
inline constexpr uint16_t ManufacturerCid = (3u << 10) | (9u << 5) | 4u;

constexpr Edid BuildEdid(uint32_t slot, Mode mode, uint32_t scalePercent)
{
    Edid edid = {
        0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00,
        ManufacturerCid >> 8, ManufacturerCid & 0xff, 0, 0, 0, 0, 0, 0,
        0, 36, 1, 4, 0xa0, 0, 0, 120, 0x06, // Digital 8 bpc, sRGB, preferred timing
        0xee, 0x91, 0xa3, 0x54, 0x4c, 0x99, 0x26, 0x0f, 0x50, 0x54,
    };
    const uint32_t product = ProductBase + slot;
    const uint32_t serial = SerialBase + slot;
    edid[10] = static_cast<uint8_t>(product);
    edid[11] = static_cast<uint8_t>(product >> 8);
    for (size_t byte = 0; byte < 4; ++byte) {
        edid[12 + byte] = static_cast<uint8_t>(serial >> (8 * byte));
    }

    // Model a panel with approximately 96 logical pixels per inch at the requested scale.
    const uint32_t widthMm = (mode.width * 2540 + 480 * scalePercent) / (960 * scalePercent);
    const uint32_t heightMm = (mode.height * 2540 + 480 * scalePercent) / (960 * scalePercent);
    edid[21] = static_cast<uint8_t>((widthMm + 5) / 10);
    edid[22] = static_cast<uint8_t>((heightMm + 5) / 10);
    for (size_t byte = 38; byte < PreferredTimingOffset; ++byte) {
        edid[byte] = 0x01; // Unused standard timing entries
    }

    const uint32_t hBlank = HorizontalTotal(mode) - mode.width;
    const uint32_t vBlank = VerticalTotal(mode) - mode.height;
    const uint32_t clock = HorizontalTotal(mode) * VerticalTotal(mode) * RefreshHz / 10000;
    auto* timing = edid.data() + PreferredTimingOffset;
    timing[0] = static_cast<uint8_t>(clock);
    timing[1] = static_cast<uint8_t>(clock >> 8);
    timing[2] = static_cast<uint8_t>(mode.width);
    timing[3] = static_cast<uint8_t>(hBlank);
    timing[4] = static_cast<uint8_t>(((mode.width >> 8) << 4) | (hBlank >> 8));
    timing[5] = static_cast<uint8_t>(mode.height);
    timing[6] = static_cast<uint8_t>(vBlank);
    timing[7] = static_cast<uint8_t>(((mode.height >> 8) << 4) | (vBlank >> 8));
    timing[8] = 24;             // Horizontal front porch
    timing[9] = 32;             // Horizontal sync width
    timing[10] = 0x35;          // Vertical front porch and sync width
    timing[12] = static_cast<uint8_t>(widthMm);
    timing[13] = static_cast<uint8_t>(heightMm);
    timing[14] = static_cast<uint8_t>(((widthMm >> 8) << 4) | (heightMm >> 8));
    timing[17] = 0x1e;          // Progressive, positive separate sync

    constexpr uint8_t name[] = {0, 0, 0, 0xfc, 0, 'B', 'a', 'c', 'k', 's', 't', 'a', 'g', 'e', '\n', ' ', ' ', ' '};
    for (size_t byte = 0; byte < sizeof(name); ++byte) {
        edid[72 + byte] = name[byte];
    }
    edid[93] = 0x10;            // Dummy descriptor
    edid[111] = 0x10;           // Dummy descriptor
    uint8_t checksum = 0;
    for (const uint8_t byte : edid) {
        checksum = static_cast<uint8_t>(checksum - byte);
    }
    edid.back() = checksum;
    return edid;
}

constexpr Mode ReadPreferredMode(const uint8_t* edid)
{
    const auto* timing = edid + PreferredTimingOffset;
    return {
        static_cast<uint32_t>(timing[2] | ((timing[4] & 0xf0) << 4)),
        static_cast<uint32_t>(timing[5] | ((timing[7] & 0xf0) << 4)),
    };
}

} // namespace backstage
