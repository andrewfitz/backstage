# Windows VM changes

| Date | Workstream | Guest | Change |
| --- | --- | --- | --- |
| 2026-12-01 | Setup | ARM64 test clone | The console account received an elevated token from a limited task. Enabled UAC so Windows can issue a filtered administrator token after reboot. |
| 2026-12-01 | Setup | ARM64 test clone | Reserved the guest for a clean shutdown and APFS snapshot before changing Secure Boot or test-signing. The ARM64 sample package built in EWDK with driver code analysis enabled. |
