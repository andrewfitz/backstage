#include "RdpLogonEvent.h"

static_assert(rdp_logon::continues(-2));
static_assert(!rdp_logon::continues(std::nullopt));
static_assert(!rdp_logon::continues(-3));
static_assert(!rdp_logon::continues(-1));
static_assert(!rdp_logon::continues(0));
static_assert(!rdp_logon::continues(1));
static_assert(!rdp_logon::continues(3));

int main() {}
