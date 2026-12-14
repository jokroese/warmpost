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
- Panic recovery and the server-restart test: pending observation.

`mise run check` passed after the test changes. Both test variants and the
ordinary Xtensa release build passed. The acceptance result remains pending
until the hardware observations below are complete.
