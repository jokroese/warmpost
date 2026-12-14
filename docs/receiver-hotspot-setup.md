# Set up a receiver

A receiver connects a Bluetooth printer to Warmpost. A pre-flashed receiver and its private setup card are required. Keep the card private: its HTTPS link contains a receiver claim secret in the URL fragment. The device credential stays on the receiver.

You can begin from **Settings → Set up a printer** while signed in, or from the receiver's setup card. Both paths join the same flow:

1. Turn on the printer and receiver. Join the receiver's `Warmpost-…` Wi-Fi network with the card's QR code or passphrase. Stay connected if the phone warns that this network has no internet.
2. Open `http://192.168.4.1` if the local setup page does not appear automatically. Choose the 2.4 GHz home Wi-Fi network and nearby Bluetooth printer, then select **Connect to home Wi-Fi**.
3. After the receiver connects, switch the phone back to its normal network. Open **Continue in Warmpost** from the local page, or return to the account tab you kept open. Sign in if needed, name the printer and link it to the account. The account page can detect a pending pairing when it regains focus or connectivity.
4. Send a test print and confirm the paper output. A successful Bluetooth transfer alone does not establish that paper emerged.

The phone's Wi-Fi switch is controlled by its operating system. If a continuation link cannot open while connected to the receiver hotspot, reconnect to home Wi-Fi first and then return to the account tab. An interrupted home Wi-Fi connection is not successful setup. Reopen the local page to correct details; it retains the Wi-Fi and printer choices until connection succeeds. If discovery misses a network or printer, use **Refresh networks and printers**; hidden Wi-Fi networks can be entered manually.

The first printer is selected as your receiving printer automatically. Adding another printer does not change an existing choice. You can select the receiving printer and invite friends from Settings. A friend does not need a printer to send to you.

## Setup and recovery details

- The ESP32-S3 uses 2.4 GHz Wi-Fi. A 5 GHz-only network cannot appear in its scan.
- An unconfigured receiver opens setup automatically. On a configured receiver, press and release RESET, then hold BOOT for 2 seconds during the first 5 seconds. Holding BOOT during reset enters the chip's firmware loader instead.
- A failed connection keeps setup available. Use **Change details** to retry. An expired claim requires reopening receiver setup and registering again. Retry preserves the pending device credential and does not create another printer.
- The receiver activates the new configuration only after the account confirms ownership. Loss of power while waiting preserves its last active configuration.
- A definitely failed, cancelled or expired test can start a new test. An uncertain attempt requires inspection and is never retried automatically.
- Existing USB provisioning and credential rotation remain available in advanced printer settings. Receiver replacement still requires that path.

## Protocol and deployment

The receiver generates independent random device and claim secrets. It sends them to the service over HTTPS, which stores their digests; the device credential never enters the browser. The claim secret is carried in a URL fragment, kept through sign-in in the current tab, then cleared after claiming. Pending claims expire after 30 minutes. The receiver waits for authenticated account confirmation before collecting deliveries.

Protocol 2 firmware and the matching web service are required. Firmware currently defaults to `warmpost.jobi.is`; `WARMPOST_SETUP_HOST` overrides the host at build time for a self-hosted deployment. Do not ship firmware tied to a temporary tunnel. Older v5 account-initiated setup endpoints remain while supported firmware is inventoried; the current browser uses receiver pairing. Real phone reconnection and observed paper output are release checks for a new setup build.

Generate a private card from each receiver's first-boot serial log with `node receiver/tools/setup-label.mjs <log> <card.html>`. Keep the log and card out of source control.
