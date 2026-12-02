#include "../Edid.h"

#include <cassert>
#include <cmath>
#include <numeric>

using namespace backstage;

namespace {

void CheckEdid(uint32_t slot, Mode mode, uint32_t scale)
{
    const Edid edid = BuildEdid(slot, mode, scale);
    constexpr std::array<uint8_t, 8> header{0, 255, 255, 255, 255, 255, 255, 0};
    for (size_t byte = 0; byte < header.size(); ++byte) {
        assert(edid[byte] == header[byte]);
    }
    assert(((edid[8] << 8) | edid[9]) == 0x0d24); // CID
    assert((uint32_t{edid[10]} | (uint32_t{edid[11]} << 8)) == 0xb500 + slot);
    const uint32_t serial = uint32_t{edid[12]} | (uint32_t{edid[13]} << 8) |
        (uint32_t{edid[14]} << 16) | (uint32_t{edid[15]} << 24);
    assert(serial == 0x42534400 + slot);
    assert(edid[126] == 0);
    assert(std::accumulate(edid.begin(), edid.end(), 0u) % 256 == 0);
    assert(SameMode(ReadPreferredMode(edid.data()), mode));

    const auto* timing = edid.data() + 54;
    const uint32_t pixelRate = (uint32_t{timing[0]} | (uint32_t{timing[1]} << 8)) * 10000;
    const uint32_t hBlank = timing[3] | ((timing[4] & 15u) << 8);
    const uint32_t vBlank = timing[6] | ((timing[7] & 15u) << 8);
    assert(mode.width + hBlank == HorizontalTotal(mode));
    assert(mode.height + vBlank == VerticalTotal(mode));
    assert(pixelRate == 60 * (mode.width + hBlank) * (mode.height + vBlank));
    assert(hBlank > uint32_t{timing[8]} + timing[9]);
    assert(vBlank > (uint32_t{timing[10]} >> 4) + (timing[10] & 15u));

    const uint32_t widthMm = timing[12] | ((timing[14] & 0xf0u) << 4);
    const uint32_t heightMm = timing[13] | ((timing[14] & 0x0fu) << 8);
    const double physicalPpi = 96.0 * (scale / 100.0);
    assert(std::abs(widthMm - (mode.width / physicalPpi) * 25.4) <= 0.500001);
    assert(std::abs(heightMm - (mode.height / physicalPpi) * 25.4) <= 0.500001);
    if (mode.width == 1920 && mode.height == 1080) {
        assert(widthMm == (scale == 100 ? 508u : 254u));
        assert(heightMm == (scale == 100 ? 286u : 143u));
    }
    assert(edid[21] == (widthMm + 5) / 10);
    assert(edid[22] == (heightMm + 5) / 10);
}

} // namespace

int main()
{
    static_assert(ValidMode({800, 600}));
    static_assert(ValidMode({3840, 2160}));
    static_assert(!ValidMode({799, 600}));
    static_assert(!ValidMode({800, 599}));
    static_assert(!ValidMode({3841, 2160}));
    static_assert(!ValidMode({3840, 2161}));
    constexpr Mode customSizes[] = {{801, 601}, {920, 623}, {921, 624}, {3839, 2159}};
    for (uint32_t slot = 1; slot <= 8; ++slot) {
        for (const uint32_t scale : {100u, 200u}) {
            for (const Mode mode : SdrModes) {
                CheckEdid(slot, mode, scale);
            }
            for (const Mode mode : customSizes) {
                CheckEdid(slot, mode, scale);
            }
        }
    }
}
