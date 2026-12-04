#include "E5VisibleProof.h"
#include "E5ProofIo.h"

#include <cstdlib>
#include <string>

namespace {

using e5_proof::Progress;
using e5_proof::Result;
constexpr std::string_view nonce = "0123456789abcdef1234567890abcdef";

class FakeTransport final : public e5_proof::Transport {
public:
    std::uint64_t tick = 100;
    bool startup = true;
    bool capture = true;
    bool wrongSecond = false;
    bool staleFirst = false;
    bool wrongAck = false;
    bool pendingReady = false;
    Progress completion = Progress::verified;
    int closes = 0;
    int samples = 0;
    std::string commands;

    std::uint64_t now() override { return tick; }
    void pause() override { tick += 20; }
    bool startup_verified() override { return startup; }
    bool send(char command) override { commands.push_back(command); return true; }

    Progress acknowledgement(std::string_view expected) override {
        if (expected == "ready" && commands.empty())
            return pendingReady ? Progress::pending : Progress::verified;
        if (wrongAck) return Progress::failed;
        if ((expected == "painted A" && commands == "A") || (expected == "painted B" && commands == "AB"))
            return Progress::verified;
        return Progress::failed;
    }

    bool sample(std::uint64_t& capturedAt, e5_paint::Samples& colors) override {
        if (!capture) return false;
        ++samples;
        capturedAt = staleFirst && samples == 1 ? tick : ++tick;
        colors = e5_paint::pattern(nonce, commands == "AB" && !wrongSecond);
        return true;
    }

    Progress join() override { return commands == "ABQ" ? completion : Progress::failed; }
    void close_commands() override { ++closes; }
};

bool run_case(FakeTransport& transport, Result expected, std::string_view commands) {
    e5_proof::Runner runner;
    if (runner.run(transport, nonce) != expected || transport.commands != commands || transport.closes != 1)
        return false;
    // A second call must not touch this channel or launch another attempt.
    return runner.run(transport, nonce) == Result::refused && transport.commands == commands && transport.closes == 1;
}

bool io_cleanup() {
    using e5_proof::IoSettlement;
    std::string events;
    const auto run = [&](bool completed, bool drained) {
        events.clear();
        return e5_proof::settle_pending([&] { events += 'W'; return completed; },
            [&] { events += 'C'; }, [&] { events += 'D'; return drained; });
    };
    return run(true, false) == IoSettlement::completed && events == "W" &&
        run(false, true) == IoSettlement::cancelled && events == "WCD" &&
        run(false, false) == IoSettlement::outstanding && events == "WCD";
}

}  // namespace

int main() {
    if (!io_cleanup()) return EXIT_FAILURE;
    FakeTransport normal;
    normal.staleFirst = true;
    if (!run_case(normal, Result::captured, "ABQ") || normal.samples != 3) return EXIT_FAILURE;

    FakeTransport startup;
    startup.startup = false;
    if (!run_case(startup, Result::refused, "")) return EXIT_FAILURE;

    FakeTransport invalid;
    if (e5_proof::Runner().run(invalid, "invalid nonce") != Result::refused ||
        !invalid.commands.empty() || invalid.closes != 1)
        return EXIT_FAILURE;

    FakeTransport ack;
    ack.wrongAck = true;
    if (!run_case(ack, Result::transport_failed, "A")) return EXIT_FAILURE;

    FakeTransport pending;
    pending.pendingReady = true;
    if (!run_case(pending, Result::expired, "")) return EXIT_FAILURE;

    FakeTransport badCapture;
    badCapture.capture = false;
    if (!run_case(badCapture, Result::capture_failed, "A")) return EXIT_FAILURE;

    FakeTransport wrongPart;
    wrongPart.wrongSecond = true;
    if (!run_case(wrongPart, Result::expired, "AB")) return EXIT_FAILURE;

    FakeTransport failedJoin;
    failedJoin.completion = Progress::failed;
    if (!run_case(failedJoin, Result::join_failed, "ABQ")) return EXIT_FAILURE;

    FakeTransport hung;
    hung.completion = Progress::pending;
    return run_case(hung, Result::expired, "ABQ") ? EXIT_SUCCESS : EXIT_FAILURE;
}
