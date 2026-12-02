#pragma once

#include "Control.h"

namespace backstage {

enum class SlotPhase { Free, Arriving, Present, Departing };

// The caller serializes these transitions. Only the operation that reserves
// Arriving or Departing can finish it.
struct ControlSlot {
    BSD_PLUG mode;
    BSD_LEASE lease;
    const void* owner;
    ControlIdentity identity;
    uint32_t lingerSeconds;
    uint64_t deadline;
    SlotPhase phase;

    void BeginArrival(const BSD_PLUG& newMode, const BSD_LEASE& newLease,
        const void* file, const ControlIdentity& ownerIdentity)
    {
        *this = {newMode, newLease, file, ownerIdentity, 0, 0, SlotPhase::Arriving};
    }

    bool FinishArrival(bool arrived)
    {
        if (!arrived) {
            *this = {};
            return false;
        }
        phase = SlotPhase::Present;
        return owner != nullptr;
    }

    void ObserveConsole(uint32_t active, uint64_t now)
    {
        if (phase != SlotPhase::Free && identity.session != active) {
            owner = nullptr;
            deadline = now;
        }
    }

    void CloseOwner(const void* file, uint64_t now)
    {
        if (owner == file) {
            owner = nullptr;
            deadline = phase == SlotPhase::Present ? now + 1000ull * lingerSeconds : now;
        }
    }

    bool BeginExpiredDeparture(uint64_t now)
    {
        if (phase != SlotPhase::Present || owner || now < deadline) {
            return false;
        }
        phase = SlotPhase::Departing;
        return true;
    }

    void FinishDeparture(bool departed)
    {
        if (departed) {
            *this = {};
        } else {
            phase = SlotPhase::Present;
        }
    }

    bool CanClaim(uint64_t now) const
    {
        return phase == SlotPhase::Present && owner == nullptr && now < deadline;
    }

    void Claim(const void* file, const BSD_LEASE& newLease)
    {
        owner = file;
        lease = newLease;
        lingerSeconds = 0;
        deadline = 0;
    }
};

} // namespace backstage
