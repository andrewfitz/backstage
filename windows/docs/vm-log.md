# Windows VM changes

| Date | Workstream | Guest | Change |
| --- | --- | --- | --- |
| 2026-12-01 | Setup | ARM64 test clone | The console account received an elevated token from a limited task. Enabled UAC so Windows can issue a filtered administrator token after reboot. |
| 2026-12-01 | Setup | ARM64 test clone | Reserved the guest for a clean shutdown and APFS snapshot before changing Secure Boot or test-signing. The ARM64 sample package built in EWDK with driver code analysis enabled. |
| 2026-12-01 | Setup | ARM64 test clone | Took the powered-off snapshot and verified a limited-token fixture walk. Saved the change to Attempt Secure Boot in the clone's firmware. Reserved the next guest reboot for enabling test-signing after Windows confirms Secure Boot is off. |
| 2026-12-01 | Setup | ARM64 test clone | Reserved the signed-in console for the Microsoft sample driver trial after reboot into test-signing. The elevated trial checks the running integrity state and exact guest identity, then records its display and cleanup evidence. |
| 2026-12-01 | Setup | ARM64 test clone | Reserved the signed-in console for a second test-signed Microsoft sample trial to distinguish API loading, synchronous software-device creation and callback errors. The first trial removed the staged package and left no sample device. The child-session probe completed its teardown and restored the disabled setting before this reservation. |
| 2026-12-01 | Setup | ARM64 test clone | Reserved the signed-in console for the opt-in SetupAPI comparison after the software-device trial removed its package. The root trial uses a new instance ID, installs only its staged sample INF, verifies binding and removes its exact instance. |
| 2026-12-01 | Setup | ARM64 test clone | Reserved the console for a root-enumeration trial that paints two unique frame patterns on one sample output and leaves display settings alone. The previous root trial removed its package, and the intervening child-session trial restored its WTS setting and removed its task. |
| 2026-12-01 | Setup | ARM64 test clone | Reserved the console for the two-phase sample trial with the native JPEG XR decoder. The previous frame trial returned to its baseline topology and removed its package. The medium-token Rust and conformance payload finished, and its disposable scheduled task was removed. |
