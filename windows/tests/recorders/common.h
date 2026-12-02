#pragma once

#include <windows.h>
#include <cerrno>
#include <cstdio>
#include <cwchar>
#include <stdexcept>
#include <string_view>

inline constexpr wchar_t keySinkClass[] = L"BackstageTestKeySink";

inline void validate_nonce(const wchar_t* nonce) {
    const std::wstring_view value(nonce);
    if (value.size() != 32 || value.find_first_not_of(L"0123456789abcdef") != value.npos) {
        throw std::runtime_error("RUN_NONCE must be 32 lowercase hexadecimal digits");
    }
}

inline long long query_qpc() noexcept {
    LARGE_INTEGER counter{};
    return QueryPerformanceCounter(&counter) ? counter.QuadPart : -1;
}

inline long long timestamp() {
    const auto counter = query_qpc();
    if (counter < 0) {
        throw std::runtime_error("QueryPerformanceCounter failed");
    }
    return counter;
}

inline unsigned long long process_birth(HANDLE process, const char* error) {
    FILETIME creation{}, exit{}, kernel{}, user{};
    if (!process || !GetProcessTimes(process, &creation, &exit, &kernel, &user)) {
        throw std::runtime_error(error);
    }
    return (static_cast<unsigned long long>(creation.dwHighDateTime) << 32)
         | creation.dwLowDateTime;
}

inline void check(HRESULT result, const char* operation) {
    if (FAILED(result)) {
        std::fprintf(stderr, "%s failed (0x%08lx)\n", operation,
                     static_cast<unsigned long>(result));
        throw std::runtime_error(operation);
    }
}

inline unsigned long number(const wchar_t* text, unsigned long minimum,
                            unsigned long maximum) {
    wchar_t* end = nullptr;
    errno = 0;
    const auto value = std::wcstoul(text, &end, 10);
    if (*text < L'0' || *text > L'9' || errno || *end || value < minimum || value > maximum) {
        throw std::runtime_error("numeric argument out of range");
    }
    return value;
}

inline unsigned long long elapsed(ULONGLONG start) {
    return GetTickCount64() - start;
}
