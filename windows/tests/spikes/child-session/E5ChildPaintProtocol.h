#pragma once

#include <array>
#include <cstddef>
#include <cstdint>
#include <string_view>

namespace e5_paint {

constexpr int gridSide = 4;
constexpr std::uint64_t lifetimeMs = 20000;

struct Rgb {
    std::uint8_t red;
    std::uint8_t green;
    std::uint8_t blue;
};

using Samples = std::array<Rgb, gridSide * gridSide>;

inline bool valid_nonce(std::string_view nonce) {
    return nonce.size() == 32 && nonce.find_first_not_of("0123456789abcdef") == std::string_view::npos;
}

inline unsigned nibble(char value) {
    return static_cast<unsigned>(value <= '9' ? value - '0' : value - 'a' + 10);
}

inline Samples pattern(std::string_view nonce, bool second) {
    Samples result{};
    if (!valid_nonce(nonce)) return result;
    for (std::size_t i = 0; i < result.size(); ++i) {
        const unsigned value = (nibble(nonce[i]) ^ nibble(nonce[i + result.size()]) ^ (second ? 7u : 0u));
        result[i] = {static_cast<std::uint8_t>((value & 1u) ? 224 : 32),
                     static_cast<std::uint8_t>((value & 2u) ? 224 : 32),
                     static_cast<std::uint8_t>((value & 4u) ? 224 : 32)};
    }
    return result;
}

inline bool matches(const Samples& expected, const Samples& observed) {
    static constexpr int tolerance = 24;
    const auto close = [](int want, int got) {
        return -tolerance <= want - got && want - got <= tolerance;
    };
    for (std::size_t i = 0; i < expected.size(); ++i) {
        if (!close(expected[i].red, observed[i].red) || !close(expected[i].green, observed[i].green) ||
            !close(expected[i].blue, observed[i].blue))
            return false;
    }
    return true;
}

// The caller owns the child and the fixture process before starting this exchange.
// Only timestamped samples from independent viewer capture should enter observe().
class Coordinator {
public:
    Coordinator(std::string_view nonce, std::uint64_t startedAt)
        : valid_(valid_nonce(nonce)), first_(pattern(nonce, false)), second_(pattern(nonce, true)),
          startedAt_(startedAt) {}

    char next_command(std::uint64_t now) {
        if (!live(now) || now < transitionAt_) return '\0';
        switch (phase_) {
        case Phase::firstCommand: phase_ = Phase::firstFrame; transitionAt_ = now; return 'A';
        case Phase::secondCommand: phase_ = Phase::secondFrame; transitionAt_ = now; return 'B';
        case Phase::quitCommand: phase_ = Phase::join; transitionAt_ = now; return 'Q';
        default: return '\0';
        }
    }

    bool observe(std::uint64_t now, std::uint64_t capturedAt, const Samples& viewerSamples) {
        if (!live(now) || capturedAt <= transitionAt_ || capturedAt > now) return false;
        if (phase_ == Phase::firstFrame && matches(first_, viewerSamples)) {
            phase_ = Phase::secondCommand;
            transitionAt_ = now;
            return true;
        }
        if (phase_ == Phase::secondFrame && matches(second_, viewerSamples)) {
            phase_ = Phase::quitCommand;
            transitionAt_ = now;
            return true;
        }
        return false;
    }

    bool joined(std::uint64_t now, int exitCode) const {
        return live(now) && phase_ == Phase::join && now >= transitionAt_ && exitCode == 0;
    }

private:
    enum class Phase { firstCommand, firstFrame, secondCommand, secondFrame, quitCommand, join };
    const bool valid_;
    const Samples first_;
    const Samples second_;
    const std::uint64_t startedAt_;
    Phase phase_ = Phase::firstCommand;
    std::uint64_t transitionAt_ = 0;

    bool live(std::uint64_t now) const {
        return valid_ && now >= startedAt_ && now - startedAt_ < lifetimeMs;
    }
};

}  // namespace e5_paint
