#include "E5ChildPaintProtocol.h"
#include "E5ViewerCaptureGeometry.h"

#include <cstdlib>
#include <limits>

static_assert(e5_capture::within(1024, 768, {64, 64, 320, 320}));
static_assert(e5_capture::within(4, 4, {0, 0, 4, 4}));
static_assert(!e5_capture::within(7, 7, {4, 4, 4, 4}));
static_assert(!e5_capture::within(1024, 768, {-1, 64, 320, 320}));
static_assert(!e5_capture::within(4096, 768, {0, 0, 2049, 4}));
static_assert(!e5_capture::within(std::numeric_limits<int>::max(), 4,
    {std::numeric_limits<int>::max(), 0, 4, 4}));
static_assert(e5_capture::tile_center(320, 0) == 40);
static_assert(e5_capture::tile_center(320, 3) == 280);
static_assert(e5_capture::tile_center(4, 3) == 3);

int main() {
    using namespace e5_paint;
    constexpr std::string_view nonce = "0123456789abcdef1234567890abcdef";
    const auto first = pattern(nonce, false);
    const auto second = pattern(nonce, true);
    if (first[0].red != 224 || first[0].green != 32 || first[0].blue != 32 || matches(first, second) ||
        matches(first, pattern("f123456789abcdef1234567890abcdef", false)))
        return EXIT_FAILURE;

    Coordinator proof(nonce, 100);
    if (proof.observe(100, 100, first) || proof.next_command(99) || proof.next_command(101) != 'A' ||
        proof.next_command(102) || proof.observe(102, 101, first) || proof.observe(102, 103, first) ||
        proof.observe(103, 102, second) || proof.joined(104, 0))
        return EXIT_FAILURE;

    Samples altered = first;
    altered[0].red = 199;  // One count outside the permitted loss.
    if (proof.observe(104, 103, altered)) return EXIT_FAILURE;
    altered[0].red = 200;
    if (!proof.observe(104, 103, altered) || proof.next_command(102) || proof.next_command(105) != 'B' ||
        proof.observe(107, 104, second) || proof.observe(107, 106, first) ||
        !proof.observe(107, 106, second) || proof.next_command(108) != 'Q' ||
        proof.joined(107, 0) || proof.joined(109, 1) || !proof.joined(109, 0))
        return EXIT_FAILURE;

    Coordinator late(nonce, 100);
    if (late.next_command(101) != 'A' || late.observe(20100, 20099, first) || late.next_command(20100) ||
        proof.joined(20100, 0))
        return EXIT_FAILURE;
    Coordinator invalid("invalid nonce", 0);
    return invalid.next_command(1) ? EXIT_FAILURE : EXIT_SUCCESS;
}
