# ESP32-S3 receiver experiment

## Phone setup

Pre-flashed receivers support a protected Wi-Fi hotspot and a local setup page.
Join the receiver's Wi-Fi using its setup card or QR code and open
`http://192.168.4.1`. Choose home Wi-Fi and a nearby supported printer. After the
receiver connects, switch the phone back to home Wi-Fi and tap **Continue in
Warmpost**. Sign in, name the printer, link it to the account and confirm a test
print. No setup key needs to be copied or entered.

The ESP32-S3 supports 2.4 GHz Wi-Fi only. The setup page labels this limitation,
scans up to 48 access points with a longer dwell time and offers manual entry
for hidden network names. Networks sharing an SSID are listed once.

For an already configured receiver, press and release RESET, then hold BOOT for
2 seconds within the first 5 seconds. Do not hold BOOT while pressing RESET.
Failed setup retains the active configuration; use **Change details** to correct
Wi-Fi credentials or **Retry saved setup** after an internet interruption.

See [hotspot setup](../docs/receiver-hotspot-setup.md) for the linking protocol,
recovery behaviour, setup-card preparation and verification status.
The USB instructions below are for firmware installation and development.



This receiver waits for work from one provisioned Warmpost relay and transmits accepted
384-dot raster v1 deliveries to one configured PD01 or Crafts & Co 4777 over BLE. Use one receiver
per printer. The firmware uses `no_std` Rust, esp-hal, esp-radio, Embassy,
Trouble and the portable Mbed TLS library. The ESP-IDF application descriptor and bootloader use Espressif's
flash image format. The application runs without the ESP-IDF runtime.

## Crafts & Co 4777

Switch the printer on, load continuous paper, close the lid and disconnect other
printer apps. Select `CRAFTS&CO|4777_BLE` during setup. The receiver saves the
Bluetooth address as usual and identifies the protocol when connecting. Existing
PD01 receivers keep their settings.

The reference is one battery-powered 4777 tested in thermal-lab. Only model
`D1_LJ20C_KS` with firmware `V3.1.10` is accepted. Printing while charging and
availability after long idle periods remain unverified. The ESP32 integration
still needs a physical trial.

The receiver checks the model, firmware and idle status before asking the relay
for permission to print. It writes commands to FF02 on service FF00 and handles
FF01 replies separately from FF03 notifications. The raster uses the same
384-dot rows as the preview. The receiver declares and sends one additional
blank row to protect the final content row. The 1,600-row post limit stays
unchanged. At 20 bytes per write and 20 ms between writes, a full strip takes
at least 77 seconds including the extra row and control commands.

A successful transfer requires a raster acknowledgement and a final idle
status. The reference printer did not send a separate ending acknowledgement.
Inspect the paper before deciding what to do with an uncertain delivery.

### Physical release checks

1. Pair the 4777 through the hotspot. Send two consecutive posts without
   restarting the receiver. Send the same text and image to an already paired
   PD01. Check orientation, final lines, feed and the absence of duplicates.
2. Send a 384 × 1,600 dot raster with a visible mark on the last row. Verify the
   declared height of 1,601 rows in the stream, inspect the mark on paper and
   record elapsed time and final status. Investigate any loss before release.
3. With the printer off, confirm no attempt is authorised. Interrupt Bluetooth
   after printing begins on a separate test. Confirm the delivery becomes
   uncertain and restarting the receiver does not print it again.

## Build and inspect

Use an ESP Xtensa Rust toolchain installed with espup, espflash 4.5, CMake and
the ESP clang/libclang included by espup. Activate the exported environment
before building. Keep the Xtensa GCC tools on `PATH` and point `LIBCLANG_PATH` to the
matching ESP clang `lib` directory if espup leaves either unset.

```sh
. "$HOME/export-esp.sh"
cargo +esp build --locked --release -Z build-std=core,alloc \
  --target xtensa-esp32s3-none-elf --features device
espflash save-image --chip esp32s3 --flash-size 4mb \
  --partition-table partitions.csv --target-app-partition factory \
  target/xtensa-esp32s3-none-elf/release/warmpost-receiver \
  target/warmpost-receiver.bin
cargo +stable test --locked --lib
```

The target is the ESP32-S3 SuperMini with 4 MiB SPI flash and nominal 2 MiB
PSRAM. On every boot the receiver logs the mapped PSRAM capacity before any
network or print operation and reserves 75 KiB of it for the raster. The
partition table reserves two 1.5 MiB application slots and a separate 16 KiB
non-volatile storage partition. The factory application starts in `ota_0`; OTA
updates write the other slot and use ESP-IDF rollback metadata. See
[receiver OTA updates](../docs/receiver-ota.md) for the candidate build,
rollback-enabled bootloader, local signing and staged publication flow.

## Flash and provision over USB

Use the dedicated USB serial port for the S3. Replace `PORT` with the current
device path. Back up a board before its first install; its flash can contain
credentials from earlier experiments. The backup directory is ignored by Git.

> [!WARNING]
> The partition-table write and journal erase below are for the first install
> after backup. The erase clears credentials and delivery evidence from
> `wp_store`.

```sh
espflash board-info --port PORT
mkdir -m 700 -p target/private
espflash read-flash --chip esp32s3 --port PORT 0x0 0x400000 \
  target/private/supermini-before-warmpost.bin
espflash flash --chip esp32s3 --port PORT --flash-size 4mb \
  --partition-table partitions.csv --target-app-partition factory \
  --before usb-reset --after watchdog-reset \
  target/xtensa-esp32s3-none-elf/release/warmpost-receiver
espflash partition-table --to-binary partitions.csv \
  --output target/partitions.bin
espflash write-bin --chip esp32s3 --port PORT --before usb-reset \
  --after no-reset 0x8000 target/partitions.bin
espflash erase-region --chip esp32s3 --port PORT --before no-reset \
  --after watchdog-reset 0x3e0000 0x4000
cargo +stable run --locked --features host-cli --bin warmpost-provision -- PORT --scan
```

On this SuperMini, the first install needed an explicit partition-table write
after `espflash flash`. For routine upgrades, flash only the app and preserve
the partition table and `wp_store`. Use a watchdog reset after flashing so the S3 resamples its
boot strap pins. A core-only USB serial reset can leave it in download mode.
If a manual BOOT/RST recovery was needed, release BOOT before unplugging and
reconnecting USB to start the app.

In scan mode the receiver inspects advertisements for 12 seconds. It has no
Wi-Fi or BLE connection in this mode. Identify the printer by comparing scans
with the printer switched off and on, and record the printed address and
`public` or `random` address type. Switch the printer on, close other printer
clients and leave loaded continuous paper in place. The receiver never
selects the printer by name or signal strength.

Sign in to your Warmpost account. Open **Printers**, enter
a name for the printer and select **Add printer**. Copy the one-time device
token for the receiver assigned to that printer.

Create an ignored `provisioning.json` file with the following fields and
paste the device token into `token`. The provisioning tool derives the
initial TLS date lower bound from the host's clock. A firmware build does not
contain credentials. For multiple receivers, keep each JSON in a separate
private directory under `target/private/` and use its path with `--config`.

```json
{
  "wifi_ssid": "your-2.4GHz-network",
  "wifi_password": "your-WPA2-password",
  "host": "your-warmpost-relay.example",
  "token": "your-device-bearer-token",
  "printer_mac": "00:11:22:33:44:55",
  "printer_address_type": "public"
}
```

```sh
chmod 600 provisioning.json
cargo +stable run --locked --features host-cli --bin warmpost-provision -- PORT --config provisioning.json
espflash monitor --port PORT
```

If the board has already booted, press RESET while the provisioning tool waits. A
configured board accepts USB setup commands during the first five seconds
after boot. The tool never echoes the credential line. The flash stores
Wi-Fi and device credentials in plaintext, so treat a provisioned board as
holding those credentials.

In **Printers**, check **Last receiver contact** for the matching printer.
Select that printer’s **test my printer** option in the preview, send a post and check the paper. Under **Receive posts**, choose it as **My receiving printer**. Share invitations from this account-level section; your friends send to you and never need to choose your hardware.

## Rotate a device token

Wait for any active print job to finish if the receiver is still reachable. Rotation also supports replacement hardware: your person-level connections and the printer’s settings survive, safe waiting work remains queued, and already authorised or uncertain work is held rather than repeated. The old credential stops working immediately.

> [!WARNING]
> Token rotation invalidates the current token immediately. The receiver needs
> the replacement token to resume polling and report delivery outcomes.

1. Open **Printers** and select **Replace receiver credential** for the printer.
2. Copy the replacement token from the one-time notice into the `token`
   field of that receiver’s existing provisioning JSON.
3. Connect the same receiver over USB and run
   `cargo +stable run --locked --features host-cli --bin warmpost-provision -- PORT --config provisioning.json`. Press RESET if
   the script is waiting for the receiver. USB provisioning writes the
   configuration without erasing the delivery journal.
4. Check **Last receiver contact** in **Printers** and send a test post to the
   printer.

## Power use and idle notifications

The CPU runs at 160 MHz. While idle, Wi-Fi uses minimum modem power saving, allowing
it to sleep between DTIM beacons while remaining associated with the access
point. After an empty claim, the receiver opens an authenticated HTTPS SSE
connection to `/api/device/events`. The server checks for eligible work when
it connects and every five seconds afterwards, including changes to allowed
hours, pause and rate limits. It sends `event: work` with `data: available`
when a claim could return work, and a comment heartbeat every 20 seconds
while idle. Notifications are hints, never printing authorisation.

The receiver closes the stream on a work event, then uses the existing claim,
verification, authorisation and reporting flow. Only one TLS session is open
at a time. Once the queue is empty, it subscribes again. It also reconciles
with a claim every five minutes even if no notification arrives. Idle TLS
handshakes therefore occur roughly twice per five minutes (claim and stream),
rather than once every five seconds. **Last receiver contact** records incoming
requests, so it can be about five minutes old during healthy idle streaming.
Active delivery reports and BLE print pacing retain their existing timing.

A stream that closes, fails validation or goes silent for 45 seconds is
abandoned. After a 30-second delay the receiver checks for work and attempts
to subscribe again. This also permits firmware to be upgraded before the
server exposes the SSE endpoint. The server rechecks device credentials while
streaming and closes the stream when the credential is revoked.

Bluetooth is initialised only for discovery or a print attempt and deinitialised
afterwards. The ESP32-S3 driver currently disables Bluetooth modem sleep, so
keeping its controller alive would consume power even with no BLE connection.
The Wi-Fi task acknowledges switching modem sleep off before Bluetooth starts,
and restores minimum modem power saving after Bluetooth shuts down. This avoids
using modem sleep during Wi-Fi/BLE coexistence while retaining idle savings.
Wi-Fi remains connected to receive notifications while Bluetooth is off. A print
attempt logs `BLE: active for print` and then `BLE: off` after controller
teardown. Verify two consecutive deliveries without rebooting to exercise
controller reinitialisation. Stale controller events are drained before the next
host starts. A preparation failure may reconnect once, only before the final
authorisation callback has been invoked and while the delivery is unexpired.
The PD01 gets 500 ms after connection establishment before MTU negotiation.
Authorisation and transfer failures are never retried by this recovery path.

The receiver does not enter whole-chip light or deep sleep. Wi-Fi transmit
power remains unchanged to preserve connectivity. Actual power savings depend
on the access point and Wi-Fi/BLE coexistence, and need measurement on hardware.
After upgrading, compare idle current and chip temperature with the previous
firmware using the same supply and placement. Also verify delivery after an
idle period, multi-post printing, reconnection after restarting the access
point, and queued work becoming eligible when allowed hours begin. Do not erase
provisioning or the delivery journal for this upgrade.

### Repeated Bluetooth lifecycle check

Build with `--features ble-lifecycle-test` instead of `--features device` to
exercise eight Bluetooth start/connect/discover/disconnect/stop cycles with
Wi-Fi connected. The configured printer must be on. This diagnostic never
claims a delivery or authorises a print; each cycle should log `ready=true`
and `outcome=Err(Deferred)`. Each cycle must also log `BLE: disconnect confirmed`
and `BLE: off`; a disconnect timeout fails the check. It then waits indefinitely.
Flash the normal `device` build afterwards to restore printing. Preserve the
provisioning and delivery journal when flashing either build.

## Delivery behaviour

This release requires protocol 2 on every claim, report, status and event-stream request. Old firmware receives HTTP 426 and cannot print from this server. A final `attempting` acknowledgement is the printing authorisation: 204 with `X-Warmpost-Decision: authorised` permits output once; 409 with `X-Warmpost-Decision: deferred` defers it; 410 with `X-Warmpost-Decision: cancelled` closes it. Untagged acknowledgements, errors and lost responses never permit output. An authenticated, tagged `unrelated` status closes a journal entry belonging to a previous printer registration.

The receiver reconciles durable local records with authenticated delivery status before resuming. Deferred and closed journal records preserve evidence without retrying stale work. Weekly hours, pause, limits, expiry and permissions are checked again immediately before authorisation. Changes cannot recall a print already authorised.

The receiver gets DHCP and makes a bounded SNTP request for its initial TLS
clock. It checks the reply source, nonce and provisioning date floor. SNTP is
unauthenticated. Mbed TLS verifies the provisioned DNS hostname, certificate
validity period and a trust chain to the bundled ISRG Root X1 or GTS Root R4 before sending
any token. A successful claim contributes authenticated server time, which
can advance the TLS clock. The receiver checks delivery expiry against the
server time from the claim and its own monotonic clock, including immediately
before the BLE stream.

The relay serves a row-major packed raster, one means black and the left-most
dot is the most significant bit. The receiver validates the metadata and
computes SHA-256 across the exact bytes. It saves `received` in flash before
reporting receipt. Following BLE connection, discovery and notification
subscription, it saves `attempting` and obtains a relay acknowledgement
before it transmits any of the printer stream.

The journal alternates between two flash sectors with generation numbers and
SHA-256-protected records. A boot with a pending `attempting` record persists
`uncertain` and reports it without reconnecting to the printer. A server claim
in `attempting` also yields `uncertain`, even if the local journal was lost.
Terminal reports are retried idempotently. A journal with an ambiguous
generation or no intact record after corruption requires inspection.

The PD01 client discovers the GATT service containing both AE01 and AE02.
It subscribes to AE02, writes the Thermal Lab reference stream to AE01 without
response, paces writes by at least 20 ms, checks fragmented notifications
and obeys AE flow control. It records `sent` only after receiving AE 00 and
observing a quiet final window. `sent` records device transmission evidence.
Observe paper separately to establish physical output.

The stream follows Thermal Lab’s verified PD01 sender, which reproduces the
pinned [rbaron catprinter encoder](https://github.com/rbaron/catprinter/blob/20fe5b7a9f8ee4e42874a06a09f9fc3e8dc1969f/catprinter/cmds.py). See the [MIT notice](third-party/rbaron-LICENSE.txt).
The trust roots are from the [Let's Encrypt certificate hierarchy](https://letsencrypt.org/certificates/) and the [Google Trust Services repository](https://pki.goog/repository/). GTS Root R4 supports the Cloudflare certificate currently served for `warmpost.jobi.is`.
