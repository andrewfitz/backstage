#include "E5ChildInvitation.h"

#include <cstdlib>
#include <string>

int main() {
    constexpr std::string_view run = "1234567890abcdef1234567890abcdef";
    constexpr std::string_view nonce = "abcdef1234567890abcdef1234567890";
    const std::string text = "BackstageE5Child1\n" + std::string(run) + "\n" + std::string(nonce) +
                             "\n123\n900\n3\n920\n1000\n35001000\n";
    e5_invitation::Invitation record{};
    if (!e5_invitation::parse(text, run, nonce, record) ||
        record.parentPid != 123 || record.parentCreated != 900 || record.childSession != 3 || record.childLogon != 920 ||
        e5_invitation::live(record, 999) || !e5_invitation::live(record, 1000) ||
        !e5_invitation::live(record, 35000999) || e5_invitation::live(record, 35001000))
        return EXIT_FAILURE;
    if (e5_invitation::parse(text, nonce, nonce, record) || e5_invitation::parse(text, run, run, record) ||
        e5_invitation::parse(text + "trailing\n", run, nonce, record) ||
        e5_invitation::parse(std::string(257, '0'), run, nonce, record))
        return EXIT_FAILURE;
    for (const auto bad : {"-1", "0", "03", "4294967295", "4294967296", "3\r"}) {
        std::string changed = text;
        changed.replace(changed.find("\n3\n") + 1, 1, bad);
        if (e5_invitation::parse(changed, run, nonce, record)) return EXIT_FAILURE;
    }
    std::string extended = text;
    extended.replace(extended.rfind("35001000"), 8, "35001001");
    return e5_invitation::parse(extended, run, nonce, record) ? EXIT_FAILURE : EXIT_SUCCESS;
}
