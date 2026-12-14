# Receiver firmware updates

Receiver updates use a signed ESP32-S3 application image and the rollback
partitions in [the receiver partition table](../receiver/partitions.csv). A
device verifies the Ed25519 signature and image SHA-256 before writing the
inactive slot. It boots the new slot as a trial and marks it valid only after
its application checks complete. Firmware releases are staged first and made
available to devices only by a separate activation command.

## Build a candidate

The CI workflow builds an unsigned candidate, first-install files and the
rollback-enabled bootloader. It keeps those files on the CI runner and does not
publish them. For a local build, install ESP Xtensa Rust toolchain 1.97.0.0 and
espflash 4.5.0 as described in [receiver development](../receiver/README.md),
plus ESP-IDF v5.3.1 for the bootloader project. Then run:

```sh
. "$HOME/export-esp.sh"
. "$HOME/esp-idf/export.sh"
WARMPOST_FIRMWARE_VERSION=0.4.2 \
  bash receiver/tools/build-candidate.sh
```

The build script uses the current Git commit as the build ID and reads the
lowercase 64-character Ed25519 public key from
`receiver/firmware-public-key.hex`. A maintainer can override that value with
`WARMPOST_FIRMWARE_PUBLIC_KEY`. It writes the OTA app image and the first-install
bundle under the ignored `receiver/target/candidate/` directory:

- `firmware.bin`: app image for an OTA release.
- `bootloader.bin`, `partitions.bin`, and `initial-app.bin`: initial USB install
  bundle. The bootloader comes from ESP-IDF v5.3.1 with
  `CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE=y`.

For the first install, back up the complete 4 MiB flash before writing anything. On the current pre-release board, the backup is `receiver/target/private/supermini-before-ota.bin`.
Write the bootloader at `0x0`, the partition table at `0x8000`, and
`initial-app.bin` at `0x10000`. Use a watchdog reset after flashing. This first
install replaces the bootloader and partition table; routine OTA upgrades write
only an app to the inactive OTA slot and preserve `wp_store`.

## Create the signing key

The private key belongs on the release operator's machine and must not be
committed or copied into CI. To create one locally, use a private ignored
directory and restrict its permissions:

```sh
umask 077
mkdir -p receiver/target/private
openssl genpkey -algorithm ED25519 \
  -out receiver/target/private/ota-ed25519.pem
chmod 600 receiver/target/private/ota-ed25519.pem
openssl pkey -in receiver/target/private/ota-ed25519.pem \
  -pubout -outform DER | tail -c 32 | od -An -v -tx1 | tr -d ' \n' \
  > receiver/firmware-public-key.hex
```

Keep the private PEM in the ignored private directory and back it up securely.
The public key file is build input and should be committed once the release key
has been provisioned. Replacing the key requires a firmware migration or a
separate device recovery path because devices trust the embedded key.

## Sign, stage and activate

Install the Python `cryptography` package on the signing workstation. Choose a
new monotonically increasing sequence and use a version of at most 31 ASCII
letters, digits, `.`, `_`, `+` or `-`:

```sh
python3 -m pip install cryptography
python3 receiver/tools/ota-release.py sign \
  --image receiver/target/candidate/firmware.bin \
  --sequence 1 --version 0.4.2 --build "$(git rev-parse HEAD)" \
  --private-key receiver/target/private/ota-ed25519.pem \
  --public-key receiver/firmware-public-key.hex \
  --output receiver/target/private/release-1
```

Signing produces `manifest.json` and `firmware.bin` in the private output
directory. The manifest bytes are compact ASCII JSON with these sorted fields:

```json
{"build":"<40 lowercase git hex>","kind":"esp-app","schema":1,"sequence":1,"sha256":"<64 lowercase hex>","size":1234567,"target":"esp32s3","url":"/api/device/firmware/images/<sha256>","version":"0.4.2"}
```

The envelope is compact JSON with the exact manifest bytes encoded as unpadded
base64url in `manifest` and a 64-byte Ed25519 signature encoded as 128 lowercase
hex characters in `signature`. The signature covers the decoded manifest bytes
exactly. The image must be 304–1,572,864 bytes and its digest and size must
match the signed values.

Configure the server with `WARMPOST_FIRMWARE_PUBLIC_KEY` set to the 64-character value in `receiver/firmware-public-key.hex`, and set `WARMPOST_OTA_OPERATOR_TOKEN` to a separately generated `wp_ota_` token. Both are server environment variables; the operator token is also needed locally by the publication command. Keep that token private. Then stage
the candidate. Uploading does not activate it:

```sh
python3 receiver/tools/ota-release.py upload \
  --base-url https://your-warmpost-relay.example \
  --manifest receiver/target/private/release-1/manifest.json \
  --image receiver/target/private/release-1/firmware.bin
```

After reviewing the candidate and its sequence, activate it explicitly:

```sh
python3 receiver/tools/ota-release.py activate \
  --base-url https://your-warmpost-relay.example --sequence 1
```

To stop offering the active release to devices, withdraw it:

```sh
python3 receiver/tools/ota-release.py withdraw \
  --base-url https://your-warmpost-relay.example
```

The service accepts an upload as a 4-byte big-endian envelope length, followed
by the exact envelope bytes and raw image bytes in one `PUT` to
`/api/operator/firmware/releases`. The authenticated operator endpoints use the
`WARMPOST_OTA_OPERATOR_TOKEN` bearer credential. Keep it out of shell history
and logs. Device manifest and image endpoints are read-only and authenticated
with each receiver's device credential.

## First-device trial

First install and check the OTA baseline over USB. Then upload and activate one
signed release; activation is what makes the candidate visible to the device.
Observe its download, boot trial and confirmation before publishing another
release. Keep a USB recovery
path and the full flash backup for the board. If a trial fails before the app
marks itself valid, the ESP-IDF bootloader returns to the previous slot. A
failed trial does not restore the device if the bootloader itself or the OTA
metadata was overwritten; OTA writes must never touch the bootloader,
partition-table or `wp_store` regions.

## Stalled receiver recovery

After a confirmed boot, the receiver keeps a ten-minute hardware watchdog
running. The normal idle stream waits at most five minutes, and printing and
image downloads have shorter deadlines. The main delivery loop feeds the
watchdog when it starts another iteration. If progress stops, the watchdog
restarts the receiver, which checks the active release again after reconnecting.

The last main-loop stage is kept in RTC fast RAM across a watchdog reset. On
the next successful Warmpost contact, the receiver reports that stage with a
unique watchdog event ID. The server counts each ID once and keeps the latest
watchdog warning in the owner's Printers screen even after later ordinary
firmware reports. This makes a recovered stall visible for investigation.
RTC RAM does not survive power removal: if power is cut before the receiver
can report the event, its stage may be lost. The server's record is durable
once the report is accepted.

## Recovery acceptance test

Capture logs with `python3 receiver/tools/monitor.py PORT --log LOGFILE`
(requires pyserial). It opens the port with DTR and RTS deasserted and sends
no serial commands. Attach before starting the experiment: OS drivers can
still change control lines when a port opens. The reader stops on disconnect
rather than reopening during recovery. A USB reset during an acceptance test
invalidates that test; require the hardware watchdog reset reason in its log.
Do not use `espflash monitor --no-reset` as a passive
observer: espflash 4.5.0 still enters its initial flasher connection using the
default `--before default-reset`; `--no-reset` only controls a later monitor
reset. That can stop the application and invalidate a recovery experiment.

Run this on the pre-release board with no active print. Build a version containing
`-test` with `WARMPOST_RECOVERY_TEST=stall` or `WARMPOST_RECOVERY_TEST=panic`.
The first stops the main task; the second executes an illegal instruction through
the actual exception handler. Both inject only after trial confirmation and use
the normal ten-minute watchdog. A watchdog reboot skips injection and resumes
normal operation. A power or software reset rearms the test.

Publish the stall test, observe confirmation and injection, then activate the
panic test while the board is stalled. Verify a hardware watchdog reset,
authenticated contact, a retained warning, and automatic installation of the
panic test. While that test is halted, activate an ordinary build and verify
the same recovery and installation. Neither transition may require a USB reset.
Repeat an ordinary update across a server restart or connection interruption.
Record release sequences, image hashes, serial logs and observed timings; do
not describe recovery as verified until these checks pass on hardware.

The build saves `firmware.elf` and `build.txt` beside the candidate image. Archive
these with each signed release before building another candidate, so crash
addresses can be decoded using the exact executable that was installed.
The unexplained original fault remains tracked in
[issue #9](https://github.com/jokroese/warmpost/issues/9) even if recovery passes.
See the [hardware validation record](receiver-recovery-validation.md) for the
measured results and the correction to the earlier ROM panic diagnosis.
