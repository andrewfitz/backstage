#pragma once

#include <cstdint>
#include <optional>

namespace rdp_logon {

constexpr std::int32_t arbitrationContinueLogon = -2;

constexpr bool continues(std::optional<std::int32_t> code) {
    return code == arbitrationContinueLogon;
}

}  // namespace rdp_logon
