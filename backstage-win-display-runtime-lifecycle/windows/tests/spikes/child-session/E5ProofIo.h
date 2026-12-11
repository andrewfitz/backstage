#pragma once

namespace e5_proof {

enum class IoSettlement { completed, cancelled, outstanding };

// A timed-out operation is never accepted, even if cancellation races with
// successful completion. Outstanding storage must outlive the pending I/O.
template <typename Wait, typename Cancel, typename Drain>
IoSettlement settle_pending(Wait wait, Cancel cancel, Drain drain) {
    if (wait()) return IoSettlement::completed;
    cancel();
    return drain() ? IoSettlement::cancelled : IoSettlement::outstanding;
}

}  // namespace e5_proof
