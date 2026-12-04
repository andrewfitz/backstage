#include "E5ViewerCapture.h"

#include <charconv>
#include <cstdio>
#include <cstdlib>

namespace {

template <typename Integer>
bool parse(std::string_view text, Integer& number) {
    const char* const end = text.data() + text.size();
    const auto result = std::from_chars(text.data(), end, number);
    return result.ec == std::errc{} && result.ptr == end;
}

}  // namespace

int main(int argc, char** argv) {
    std::uintptr_t process = 0, window = 0;
    e5_capture::Target target{};
    e5_capture::Region region{};
    if (argc != 13 || !parse(argv[1], process) || !parse(argv[2], target.pid) ||
        !parse(argv[3], target.created) || !parse(argv[4], window) ||
        !parse(argv[5], target.width) || !parse(argv[6], target.height) ||
        !parse(argv[7], region.left) || !parse(argv[8], region.top) ||
        !parse(argv[9], region.width) || !parse(argv[10], region.height) ||
        !e5_paint::valid_nonce(argv[11]) || (std::string_view(argv[12]) != "A" && std::string_view(argv[12]) != "B"))
        return EXIT_FAILURE;

    target.process = reinterpret_cast<HANDLE>(process);
    target.window = reinterpret_cast<HWND>(window);
    if (!target.process || !target.window ||
        !SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2))
        return EXIT_FAILURE;

    e5_capture::Frame frame{};
    if (!e5_capture::capture_visible(target, region, frame)) {
        std::puts("{\"event\":\"viewer_capture_unverified\"}");
        return EXIT_FAILURE;
    }
    const auto expected = e5_paint::pattern(argv[11], argv[12][0] == 'B');
    const bool matches = e5_paint::matches(expected, frame.samples);
    std::printf("{\"event\":\"viewer_sample\",\"phase\":\"%c\",\"captured_at_ms\":%llu,\"matches\":%s}\n",
                argv[12][0], static_cast<unsigned long long>(frame.capturedAt), matches ? "true" : "false");
    return matches ? EXIT_SUCCESS : 2;
}
