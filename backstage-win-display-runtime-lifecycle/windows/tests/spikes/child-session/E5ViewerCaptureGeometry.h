#pragma once

#include "E5ChildPaintProtocol.h"

namespace e5_capture {

struct Region {
    int left;
    int top;
    int width;
    int height;
};

constexpr bool within(int clientWidth, int clientHeight, Region region) {
    constexpr int maxSpan = 2048;
    return clientWidth > 0 && clientHeight > 0 &&
           region.left >= 0 && region.top >= 0 &&
           region.width >= e5_paint::gridSide && region.width <= maxSpan &&
           region.height >= e5_paint::gridSide && region.height <= maxSpan &&
           region.left <= clientWidth - region.width && region.top <= clientHeight - region.height;
}

constexpr int tile_center(int length, int tile) {
    return (2 * tile + 1) * length / (2 * e5_paint::gridSide);
}

}  // namespace e5_capture
