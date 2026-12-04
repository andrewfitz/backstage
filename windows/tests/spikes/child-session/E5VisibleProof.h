#pragma once

#include "E5ChildPaintProtocol.h"

namespace e5_proof {

enum class Progress { pending, verified, failed };
enum class Result { captured, refused, transport_failed, capture_failed, expired, join_failed };

class Transport {
public:
    virtual ~Transport() = default;
    virtual std::uint64_t now() = 0;
    virtual void pause() = 0;
    virtual bool startup_verified() = 0;
    virtual bool send(char command) = 0;
    virtual Progress acknowledgement(std::string_view expected) = 0;
    virtual bool sample(std::uint64_t& capturedAt, e5_paint::Samples& colors) = 0;
    virtual Progress join() = 0;
    virtual void close_commands() = 0;
};

class Runner {
public:
    Result run(Transport& transport, std::string_view nonce) {
        if (used_) return Result::refused;
        used_ = true;
        const auto started = transport.now();
        // In failure cases, a closed command pipe lets the exact fixture exit.
        // The launcher still owns and joins (or terminates) its fixture job.
        struct CloseCommands {
            Transport& transport;
            ~CloseCommands() { transport.close_commands(); }
        } close{transport};
        if (!e5_paint::valid_nonce(nonce) || !transport.startup_verified()) return Result::refused;

        auto live = [&] {
            const auto now = transport.now();
            return now >= started && now - started < e5_paint::lifetimeMs;
        };
        const auto wait_for = [&](std::string_view acknowledgement) {
            while (live()) {
                const auto status = transport.acknowledgement(acknowledgement);
                if (status != Progress::pending) return status;
                transport.pause();
            }
            return Progress::pending;
        };
        const auto ready = wait_for("ready");
        if (ready != Progress::verified)
            return ready == Progress::pending ? Result::expired : Result::transport_failed;

        e5_paint::Coordinator proof(nonce, started);
        for (const char phase : {'A', 'B'}) {
            if (!live()) return Result::expired;
            if (proof.next_command(transport.now()) != phase || !transport.send(phase))
                return Result::transport_failed;
            const auto painted = wait_for(phase == 'A' ? "painted A" : "painted B");
            if (painted != Progress::verified)
                return painted == Progress::pending ? Result::expired : Result::transport_failed;
            bool matched = false;
            while (live()) {
                std::uint64_t capturedAt = 0;
                e5_paint::Samples colors{};
                if (!transport.sample(capturedAt, colors)) return Result::capture_failed;
                if (proof.observe(transport.now(), capturedAt, colors)) {
                    matched = true;
                    break;
                }
                transport.pause();
            }
            if (!matched) return Result::expired;
        }

        if (!live()) return Result::expired;
        if (proof.next_command(transport.now()) != 'Q' || !transport.send('Q')) return Result::transport_failed;
        while (live()) {
            const auto joined = transport.join();
            if (joined == Progress::failed) return Result::join_failed;
            if (joined == Progress::verified)
                return proof.joined(transport.now(), 0) ? Result::captured : Result::expired;
            transport.pause();
        }
        return Result::expired;
    }

private:
    bool used_ = false;
};

}  // namespace e5_proof
