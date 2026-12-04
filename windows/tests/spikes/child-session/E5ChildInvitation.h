#pragma once

#include "E5ChildPaintProtocol.h"

#include <charconv>
#include <limits>

namespace e5_invitation {

constexpr std::uint64_t lifetimeFileTicks = 35000000;
constexpr std::size_t maxWireBytes = 256;
constexpr std::uint64_t awaitBudgetMs = 8000;

struct Invitation {
    std::uint32_t parentPid;
    std::uint64_t parentCreated;
    std::uint32_t childSession;
    std::uint64_t childLogon;
    std::uint64_t issued;
    std::uint64_t expires;
    std::array<char, 32> nonce;
};

enum class ReadResult { missing, verified, refused };

template <typename Now, typename Read, typename Pause>
bool await_record(std::uint64_t deadline, Now now, Read read, Pause pause) {
    while (now() < deadline) {
        const auto result = read();
        if (result != ReadResult::missing) return result == ReadResult::verified && now() < deadline;
        const auto tick = now();
        if (tick >= deadline) return false;
        const auto remaining = deadline - tick;
        pause(remaining < 25 ? remaining : 25);
    }
    return false;
}

template <typename Integer>
bool positive(std::string_view field, Integer& value) {
    if (field.empty() || field.front() < '1' || field.front() > '9') return false;
    const auto end = field.data() + field.size();
    const auto parsed = std::from_chars(field.data(), end, value);
    return parsed.ec == std::errc{} && parsed.ptr == end;
}

inline bool live(const Invitation& invitation, std::uint64_t now) {
    return now >= invitation.issued && now < invitation.expires;
}

inline bool parse(std::string_view wire, std::string_view run, Invitation& invitation) {
    if (wire.size() > maxWireBytes || !e5_paint::valid_nonce(run)) return false;
    std::array<std::string_view, 9> fields{};
    for (auto& field : fields) {
        const auto next = wire.find('\n');
        if (next == std::string_view::npos) return false;
        field = wire.substr(0, next);
        wire.remove_prefix(next + 1);
    }
    Invitation result{};
    if (!wire.empty() || fields[0] != "BackstageE5Child1" || fields[1] != run || !e5_paint::valid_nonce(fields[2]) ||
        !positive(fields[3], result.parentPid) || !positive(fields[4], result.parentCreated) ||
        !positive(fields[5], result.childSession) || !positive(fields[6], result.childLogon) ||
        !positive(fields[7], result.issued) || !positive(fields[8], result.expires) ||
        result.childSession == std::numeric_limits<std::uint32_t>::max() ||
        result.issued < result.parentCreated || result.issued < result.childLogon ||
        result.expires < result.issued || result.expires - result.issued != lifetimeFileTicks ||
        result.expires > static_cast<std::uint64_t>(std::numeric_limits<std::int64_t>::max()))
        return false;
    for (std::size_t i = 0; i < result.nonce.size(); ++i) result.nonce[i] = fields[2][i];
    invitation = result;
    return true;
}

inline bool parse(std::string_view wire, std::string_view run, std::string_view nonce, Invitation& invitation) {
    Invitation result{};
    if (!parse(wire, run, result) || std::string_view(result.nonce.data(), result.nonce.size()) != nonce) return false;
    invitation = result;
    return true;
}

}  // namespace e5_invitation
