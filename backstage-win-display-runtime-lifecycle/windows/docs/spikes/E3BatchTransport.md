# E3 cursor hardware batch transport

The host broker targets the exact disposable ARM recovery clone and its private
QMP Unix socket. The protected guest listener binds only to Windows IPv4
loopback. The host uses a single SSH local forward through the independently
verified private operator wrapper. The wrapper pins the clone's host key and
runs the SSH process without a remote shell or a terminal.

The launcher must independently pin the guest UUID, live lease nonce, run nonce,
phase, origin, bounds, and both owned process identities before calling
`run_phase`. An identity includes the process PID, creation FILETIME, HWND, and
window thread. Start only after the exact protected guest listener is ready.
Use distinct run nonces for baseline and guarded phases. Baseline permits one
to three crossings. Guarded smoke permits two or three, and the full guarded
phase requires exactly 10,000. Each session has a fresh shared transport key and
a different host-only evidence key. Keep the host-only key out of the guest.

A frame is a four-byte big-endian size followed by canonical ASCII JSON. The
shared HMAC binds the version and frame kind. Each trial has one fresh challenge,
one guest arm, one host claim and motion, one receipt, and one independent guest
sample. The only possible input is relative HID motion `[-8,0]` on the pinned
wide `1920×1080` lease. The broker checks the Unix peer and mouse route before
each dispatch. It repeats the complete host process and disk proof every 200
trials. It rejects a changed route.

The baseline moves into the lease and observes the exact guard-disarmed reset
before the next trial. The guard phase requires one native callback and an
unchanged physical cursor and foreground sink. The broker never clicks,
restores the cursor, or sends focus and keyboard input.

Host expiry is conservative. It starts before the offer leaves the broker and
stops short of the two-second guest arm lifetime. The guest holds its exact
lease if an armed exchange disconnects. An uncertain dispatch or receipt
terminates the phase. No transport or QMP connection is reopened during its
run.

The host durably journals each claim before dispatch and each receipt before
sending it. A separate host-only HMAC authenticates the receipt and links the
journal, so possession of the guest credential cannot create host evidence.
Verify the retained journal independently with `verify_journal`. Also retain
the distinct joined Win32 fixture, stimulus, cursor observer, foreground, and
callback records for the E3 verifier. Smoke data and this cursor broker alone
do not qualify E3.
