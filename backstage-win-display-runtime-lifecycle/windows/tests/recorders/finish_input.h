#pragma once

#include <stdexcept>
#include <string>
#include <string_view>

class FinishLine {
    std::string lf;
    std::string crlf;
    std::string received;

public:
    explicit FinishLine(std::string_view nonce)
        : lf("finish " + std::string(nonce) + "\n"),
          crlf("finish " + std::string(nonce) + "\r\n") {}

    bool append(std::string_view bytes) {
        received.append(bytes);
        if (!lf.starts_with(received) && !crlf.starts_with(received)) {
            throw std::runtime_error("invalid private recorder finish signal");
        }
        return received == lf || received == crlf;
    }
};

#ifdef _WIN32
#include <windows.h>

inline constexpr DWORD finishPollMs = 8;
inline constexpr DWORD finishQuietMs = 32;
inline constexpr unsigned long finishMaximumSeconds = 1800;

class FinishInput {
    HANDLE pipe = GetStdHandle(STD_INPUT_HANDLE);
    FinishLine line;

    static std::string ascii_nonce(const wchar_t* nonce) {
        std::string value;
        for (size_t index = 0; index < 32; ++index) {
            value.push_back(static_cast<char>(nonce[index]));
        }
        return value;
    }

public:
    // Nonce syntax has already been validated by the recorder.
    explicit FinishInput(const wchar_t* nonce)
        : line(ascii_nonce(nonce)) {
        if (pipe == INVALID_HANDLE_VALUE || !pipe || GetFileType(pipe) != FILE_TYPE_PIPE) {
            throw std::runtime_error("private recorder finish requires an inherited stdin pipe");
        }
    }

    bool poll() {
        char bytes[41]; // "finish " + 32 hex digits + optional CR + LF
        DWORD pending = 0;
        if (!PeekNamedPipe(pipe, nullptr, 0, nullptr, &pending, nullptr)) {
            throw std::runtime_error("private recorder finish pipe closed or failed");
        }
        if (!pending) {
            return false;
        }
        if (pending > sizeof bytes) {
            throw std::runtime_error("oversized private recorder finish signal");
        }
        DWORD read = 0;
        if (!ReadFile(pipe, bytes, pending, &read, nullptr) || read != pending) {
            throw std::runtime_error("could not read private recorder finish signal");
        }
        return line.append({bytes, read});
    }
};

inline void check_finish_deadline(ULONGLONG started, unsigned long duration) {
    if (GetTickCount64() - started >= duration) {
        throw std::runtime_error("private recorder finish deadline elapsed");
    }
}

inline bool finish_queue_idle(DWORD wait) {
    switch (MsgWaitForMultipleObjects(0, nullptr, FALSE, wait, QS_ALLINPUT)) {
    case WAIT_OBJECT_0:
        return false;
    case WAIT_TIMEOUT:
        return true;
    default:
        throw std::runtime_error("private recorder message wait failed");
    }
}
#endif
