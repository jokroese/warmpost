# Receiver recovery validation, 14 December 2026

Test device: the single pre-release ESP32-S3 SuperMini, revision 0.2,
4 MiB flash and 2 MiB PSRAM. Times below are UTC.

## Monitoring correction

The earlier ROM panic was incorrectly attributed to the running application's
GPIO interrupt handler. Rebuilding 0.1.0 reproduced the signed image exactly,
but matching an address to that ELF did not establish that those application
instructions were executing at the time.

The ROM ELF identifies caller `0x40043cad` as ROM `main`, calling the pointer
at `user_code_start` (`0x3fcedf14`). It is not the application's GPIO interrupt
dispatcher. The later `LoadProhibited` dump contains nested ROM exception and
UART printing frames, ending in the same ROM startup path.

The ESP32-S3 loader embedded in the installed espflash 4.5.0 binary occupies
`0x40378000..0x4037962c`, with entry `0x40378c94`. Both suspicious application
addresses fall within this loader. Its instruction at `0x40378ed2` is a
`callx8`, matching the later ROM delay/exception path; its bytes at
`0x40378f4c` differ from the application's `rsr.prid`. The application ELF
therefore cannot identify code executing there while the flasher loader is
resident.

[espflash 4.5.0's serial-monitor implementation](https://github.com/esp-rs/espflash/blob/v4.5.0/espflash/src/cli/mod.rs)
calls `connect` before applying the monitor's `--no-reset` option. Its independent
`--before` option defaults to `default-reset`, and the connection can enter the
ROM loader. Therefore `espflash monitor --non-interactive --no-reset` was not a
passive observer. Using it interrupted this experiment and invalidated the
assumption that the captured ROM panic demonstrated an application crash.

One deliberate full reset restored the receiver before the acceptance test.
A serial reader was then attached and kept open. The baseline log includes a
USB reset at attachment; all acceptance intervals start after that baseline.
The reader sends no serial commands. Only hardware watchdog resets and the
receiver's own software resets may occur during the acceptance intervals.

This does not establish the cause of the original silent stall, whose prior
state was not captured. Issue #9 remains open. The watchdog and persistent
Printers warning remain useful safeguards, but the GPIO attribution is withdrawn.

## Signed release chain

| Sequence | Version | Build | Purpose |
| --- | --- | --- | --- |
| 4 | 0.1.2-test-stall | 1eb442c | Stop main task after healthy confirmation |
| 5 | 0.1.2-test-panic | c0f4aaa | Execute illegal instruction after healthy confirmation |
| 6 | 0.1.2 | c0f4aaa | Ordinary firmware after panic recovery |
| 7 | 0.1.2 | c0f4aaa | Repeat ordinary publication across server restart |

Each release's signed image, manifest, exact ELF and build metadata are archived
under the ignored `receiver/target/private/release-N/` directory. The ordinary
image SHA-256 is `40a53cc45bc6a1cf12aba36e7daa12cc615e86ba067243a15247fa390d5e324a`.
The timestamped serial evidence is `receiver/target/private/recovery-passive.log`.
The earlier invalidated monitoring session is `recovery-acceptance.log` there.

## Acceptance observations

- 10:53:55: release 4 confirmed after authenticated Warmpost contact.
- 10:53:56: main task deliberately stopped with the normal 600 s watchdog armed.
- Release 5 activated while the main task remained stopped.
- 11:03:56.600: `TG0WDT_SYS_RST`, 600.005 s after injection. No monitor reconnect.
- 11:04:17: authenticated status reported the retained `idle_wait` stage.
- 11:04:22: release 5 download began automatically.
- 11:04:54.836: release 5 confirmed, 58.236 s after watchdog reset.
- 11:04:56.230: deliberate illegal instruction entered the application exception
  handler. Exception PC `0x42072602` maps to `ill` in release 5's archived ELF.
- Release 6 activated while the exception handler remained halted.
- Warmpost recorded one watchdog recovery; Printers displayed the retained
  warning alongside the successful release 5 report.
- 11:14:56.237: `TG0WDT_SYS_RST`, 600.007 s after the illegal instruction.
  No monitor reconnect or USB reset occurred.
- 11:15:24: authenticated status reported the second retained recovery.
- 11:15:29: release 6 download began automatically.
- 11:16:14.631: ordinary 0.1.2 confirmed, 78.394 s after watchdog reset.
- 11:16:45: server database verified release 6 succeeded, two retained watchdog
  recoveries, and zero active print attempts.
- 11:17:09: the Warmpost container restarted; the receiver logged
  `EVENTS: Connect; retrying with a claim`. The public health endpoint briefly
  returned 503, then recovered. Release 7 was activated after server recovery.
- 11:21:24.817: release 7 download began on the receiver's normal polling
  schedule, without a watchdog or USB reset after the server restart.
- 11:22:09.329: release 7 confirmed. The installed version is ordinary 0.1.2,
  built with only the `device` feature; neither fault-injection hook is enabled.
- 11:22:40: server database verified release 7 succeeded and the retained
  watchdog count remained two. There were no active print attempts.

`mise run check` passed after the test changes. Both test variants and the
ordinary Xtensa release build passed. The hardware acceptance tests passed:
main-task stall to automatic update, application illegal-instruction exception
to automatic update, and ordinary automatic update after a server restart.
No USB intervention occurred during these acceptance intervals. The one reset
used to recover the earlier monitoring mistake was before the intervals began.
