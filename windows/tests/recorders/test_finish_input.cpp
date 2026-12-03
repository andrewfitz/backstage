#include "finish_input.h"
#include <cassert>

int main() {
    const std::string nonce = "0123456789abcdef0123456789abcdef";
    const std::string command = "finish " + nonce;
    for (const std::string ending : {"\n", "\r\n"}) {
        const auto message = command + ending;
        for (size_t split = 0; split < message.size(); ++split) {
            FinishLine line(nonce);
            assert(!line.append(std::string_view(message).substr(0, split)));
            assert(line.append(std::string_view(message).substr(split)));
        }
    }

    FinishLine partial(nonce);
    assert(!partial.append(command)); // A truncated line never signals completion.
    assert(!partial.append("\r"));

    const std::string rejected[] = {
        "close " + nonce + "\n",
        command + "\r\nextra",
        command + "\n" + command + "\n",
        command + " \n",
        "finish 1123456789abcdef0123456789abcdef\n",
        std::string("finish \0", 8),
    };
    for (const auto& message : rejected) {
        FinishLine line(nonce);
        try {
            line.append(message);
            assert(false);
        } catch (const std::runtime_error&) {
        }
    }
}
