// Portable: c++ -std=c++17 control_identity.cpp -o control_identity
#include "../Control.h"

#include <cassert>

int main()
{
    using backstage::ControlIdentity;
    using backstage::IsInteractiveControlSession;
    using backstage::SameControlIdentity;

    assert(IsInteractiveControlSession(BSD_NO_CONSOLE_SESSION, 2, true));
    assert(IsInteractiveControlSession(2, 2, true));
    assert(!IsInteractiveControlSession(3, 2, true));
    assert(!IsInteractiveControlSession(0, 2, true));
    assert(!IsInteractiveControlSession(0, 0, true));
    assert(!IsInteractiveControlSession(BSD_NO_CONSOLE_SESSION, 0, true));
    assert(!IsInteractiveControlSession(BSD_NO_CONSOLE_SESSION, BSD_NO_CONSOLE_SESSION, true));
    assert(!IsInteractiveControlSession(2, BSD_NO_CONSOLE_SESSION, true));
    assert(!IsInteractiveControlSession(BSD_NO_CONSOLE_SESSION, 2, false));
    assert(!IsInteractiveControlSession(2, 2, false));

    const ControlIdentity owner{
        {1, 1, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0}, 12, 2, 0xbd932f, 4
    };
    assert(SameControlIdentity(owner, owner));

    ControlIdentity other = owner;
    other.sid[8] = 22;
    assert(!SameControlIdentity(owner, other));
    other = owner;
    ++other.sidSize;
    assert(!SameControlIdentity(owner, other));
    other = owner;
    ++other.logonLow;
    assert(!SameControlIdentity(owner, other));
    other = owner;
    ++other.logonHigh;
    assert(!SameControlIdentity(owner, other));
    other = owner;
    ++other.session;
    assert(!SameControlIdentity(owner, other));

    const ControlIdentity unavailable{};
    assert(!SameControlIdentity(owner, unavailable));
    assert(!SameControlIdentity(unavailable, unavailable));
    other = owner;
    other.sidSize = ControlIdentity::MaxSidSize + 1;
    assert(!SameControlIdentity(other, other));
    other = owner;
    other.session = 0;
    assert(!SameControlIdentity(other, other));
    other.session = BSD_NO_CONSOLE_SESSION;
    assert(!SameControlIdentity(other, other));
}
