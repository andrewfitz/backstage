// Portable: c++ -std=c++17 control_slots.cpp -o control_slots
#include "../ControlSlot.h"

#include <cassert>

namespace {
using backstage::ControlIdentity;
using backstage::ControlAdmission;
using backstage::ControlSlot;
using backstage::SlotPhase;

constexpr uint32_t Session = 7;
constexpr ControlIdentity Identity{{1, 1, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0}, 12, Session, 11, 0};
constexpr BSD_PLUG Mode{1, 800, 600, 100};
constexpr BSD_LEASE InitialLease{{1}};
constexpr BSD_LEASE RenewedLease{{2}};
int owner;
int successor;

void CloseDuringArrival()
{
    ControlSlot slot{};
    slot.BeginArrival(Mode, InitialLease, &owner, Identity);
    assert(slot.phase == SlotPhase::Arriving);
    slot.CloseOwner(&owner, 100);
    assert(!slot.BeginExpiredDeparture(100));
    assert(!slot.CanClaim(100));
    assert(!slot.FinishArrival(true, true, 99));
    assert(slot.BeginExpiredDeparture(100));
    assert(!slot.BeginExpiredDeparture(100));
    slot.FinishDeparture(true);
    assert(slot.phase == SlotPhase::Free);

    slot.BeginArrival(Mode, InitialLease, &owner, Identity);
    slot.CloseOwner(&owner, 101);
    assert(!slot.FinishArrival(false, true, 99));
    assert(slot.phase == SlotPhase::Free);
}

void ConsoleChangesDuringArrival()
{
    ControlSlot slot{};
    slot.BeginArrival(Mode, InitialLease, &owner, Identity);
    slot.ObserveConsole(Session + 1, 100);
    slot.ObserveConsole(Session, 101);
    assert(!slot.FinishArrival(true, true, 99));
    assert(slot.BeginExpiredDeparture(101));
}

void ClaimAndCleanup()
{
    ControlSlot slot{};
    slot.BeginArrival(Mode, InitialLease, &owner, Identity);
    assert(slot.FinishArrival(true, true, 99));
    slot.lingerSeconds = 15;
    slot.CloseOwner(&owner, 100);
    assert(slot.CanClaim(101));
    slot.Claim(&successor, RenewedLease);
    slot.CloseOwner(&owner, 102);
    assert(slot.owner == &successor);
    assert(slot.lease.bytes[0] == RenewedLease.bytes[0]);
    assert(!slot.BeginExpiredDeparture(102));

    // A freshly claimed lease defaults to zero linger.
    slot.CloseOwner(&successor, 103);
    assert(!slot.CanClaim(103));
    assert(slot.BeginExpiredDeparture(103));
}

void ExpiryWinsClaim()
{
    ControlSlot slot{};
    slot.BeginArrival(Mode, InitialLease, &owner, Identity);
    assert(slot.FinishArrival(true, true, 99));
    slot.lingerSeconds = 1;
    slot.CloseOwner(&owner, 100);
    assert(!slot.BeginExpiredDeparture(1099));
    assert(slot.CanClaim(1099));
    assert(!slot.CanClaim(1100));
    assert(slot.BeginExpiredDeparture(1100));
    slot.FinishDeparture(false);
    assert(!slot.CanClaim(1101));
    assert(slot.BeginExpiredDeparture(1101));
    slot.FinishDeparture(true);
    assert(slot.phase == SlotPhase::Free);
}

void RestartRetriesSkippedDeparture()
{
    ControlSlot slot{};
    slot.BeginArrival(Mode, InitialLease, &owner, Identity);
    assert(slot.FinishArrival(true, true, 99));
    slot.CloseOwner(&owner, 100);
    assert(slot.BeginExpiredDeparture(100));
    // The queued callback encounters a suspended device before calling IddCx.
    slot.FinishDeparture(false);
    assert(slot.phase == SlotPhase::Present);
    assert(!slot.CanClaim(200));
    assert(slot.BeginExpiredDeparture(200));
}

void SurpriseRemovalDuringArrival()
{
    ControlAdmission admission{};
    ControlSlot slot{};
    assert(admission.Open());
    auto arrivedIn = admission.BeginInline();
    slot.BeginArrival(Mode, InitialLease, &owner, Identity);

    admission.Remove();
    assert(admission.inlineCount == 1);
    assert(admission.generation > arrivedIn);
    assert(!admission.Open());
    assert(!slot.BeginExpiredDeparture(100));

    bool admitted = admission.FinishInline(arrivedIn);
    assert(admission.inlineCount == 0);
    assert(!slot.FinishArrival(true, admitted, 101));
    assert(!slot.CanClaim(101));
    assert(!admission.Open());
}

void SuspendDuringArrivalThenRestart()
{
    ControlAdmission admission{};
    ControlSlot slot{};
    assert(admission.Open());
    auto arrivedIn = admission.BeginInline();
    slot.BeginArrival(Mode, InitialLease, &owner, Identity);
    auto departedIn = admission.BeginInline();

    admission.Close();
    assert(!admission.Open());
    bool admitted = admission.FinishInline(arrivedIn);
    assert(!slot.FinishArrival(true, admitted, 100));
    assert(!admission.Open());
    assert(!admission.FinishInline(departedIn));
    assert(admission.Open());
    assert(admission.generation > arrivedIn);

    // Restart retires the old arrival before this slot can host another plug.
    assert(slot.phase == SlotPhase::Present);
    assert(!slot.CanClaim(101));
    assert(slot.BeginExpiredDeparture(101));
    slot.FinishDeparture(true);
    assert(slot.phase == SlotPhase::Free);
}

void CloseDuringExplicitDeparture()
{
    ControlSlot first{};
    first.BeginArrival(Mode, InitialLease, &owner, Identity);
    assert(first.FinishArrival(true, true, 99));
    first.lingerSeconds = 15;
    first.phase = SlotPhase::Departing;
    first.CloseOwner(&owner, 100);
    assert(!first.BeginExpiredDeparture(100));

    ControlSlot second{};
    second.BeginArrival({2, 800, 600, 100}, InitialLease, &successor, Identity);
    assert(second.FinishArrival(true, true, 99));
    second.CloseOwner(&successor, 101);
    assert(second.BeginExpiredDeparture(101));
    second.FinishDeparture(true);
    assert(second.phase == SlotPhase::Free);

    first.FinishDeparture(false);
    assert(!first.CanClaim(102));
    assert(first.BeginExpiredDeparture(102));
    first.FinishDeparture(true);
    assert(first.phase == SlotPhase::Free);
}
} // namespace

int main()
{
    CloseDuringArrival();
    ConsoleChangesDuringArrival();
    ClaimAndCleanup();
    ExpiryWinsClaim();
    RestartRetriesSkippedDeparture();
    SurpriseRemovalDuringArrival();
    SuspendDuringArrivalThenRestart();
    CloseDuringExplicitDeparture();
}
