#pragma once

#include <windows.h>
#include <cerrno>
#include <cstdio>
#include <cwchar>
#include <stdexcept>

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
