# Account-first receiver setup

The setup card now includes a private HTTPS QR link containing the receiver claim
secret in the URL fragment. Generate it using receiver/tools/setup-label.mjs after
installing frontend dependencies. Keep the card private. The device token stays
on the receiver and is never included in the QR.

1. Scan the card while online, sign in, name the printer and continue.
2. Keep the account tab open. Join the receiver hotspot and open its local page.
3. Enter home Wi-Fi and choose a printer. The receiver registers its pairing.
4. After successful registration and saving pending configuration, the receiver
   closes the hotspot and restarts. Failed connections keep setup available.
5. The phone can reconnect to its normal network. Return to the account tab.
   It claims the registered receiver automatically and shows the test print step.
6. The receiver waits for authenticated account confirmation before activating
   the configuration and collecting jobs.

Phone reconnection and returning to the account tab are OS-controlled. Provide
manual Wi-Fi instructions as a fallback. Never depend on automatic browser
navigation from the captive portal.

Receiver identity is persisted before printing the setup card. Existing pending
pairing credentials are preserved during migration. A card authorises possession
of that receiver; keep it private. Transferring ownership or recovering deleted
server credentials requires a separate reset/re-enrolment design.

## Verification

The frontend typecheck and production build pass. The ESP32 release build passes.
An isolated browser test verified name → waiting → automatic claim → test screen
when a simulated receiver registers. Real phone reconnection remains a hardware
acceptance check.

## Setup recovery and scanning

The account's setup screen links directly to `http://192.168.4.1` after joining
receiver Wi-Fi; a setup card is not required by that screen. The local page caches
its private Warmpost continuation link on first load and displays it only after
Wi-Fi and registration succeed. Open that link after reconnecting the phone to
the internet. An interrupted connection is not treated as successful setup.

The local page scans automatically on first use. **Refresh networks and printers**
is above the network selector and preserves the chosen network, manually entered
SSID, password and printer identity, even if a new scan misses a previous choice.
After successful registration, the page can show confirmation during the eight
seconds before the hotspot closes. A failed connection keeps setup available;
correct the password in the retained form, or use **Change details** after
reopening setup, then connect again. Passwords are cleared from the form only
after success.

The account tab bounds pairing requests to 15 seconds and checks immediately
when it regains connectivity, focus or visibility. An unregistered receiver now
produces a visible recovery message rather than a silent response to **Check
connection**. A disconnected phone is told to reconnect to home Wi-Fi.

Verification: isolated browser checks cover initial scanning, refresh preservation,
form submission, missing registration, offline recovery and automatic progression
to the test-print screen. On 14 December 2026, the user reported completing the
full setup flow with this receiver firmware and the existing deployed web app.
The account-page changes still require deployment verification; the browser
checks do not independently establish physical paper output.

## Previous protocol implementation notes

# Receiver hotspot setup

## User flow

The intended user has a pre-flashed receiver and a phone. Success means a test post has printed and the person has confirmed the paper output.

1. Turn on the printer and receiver.
2. Scan the receiver’s Wi-Fi QR code, or join its `Warmpost-…` network using the supplied setup card. Stay connected despite the no-internet warning.
3. Open `http://192.168.4.1`. Choose home Wi-Fi and a nearby printer, then choose **Connect to home Wi-Fi**.
4. Once connected, switch the phone back to home Wi-Fi. Return to the page and choose **Continue in Warmpost**.
5. Sign in if necessary, name the printer and choose **Link to my account**.
6. Send a test print and confirm the paper.

There is no manual setup key. The return link carries the receiver’s temporary claim capability automatically. This replaces the initial prototype, which required starting in the account app and copying a long key into the local page.

The receiving person and their invitations remain independent of hardware setup. A second printer does not silently replace their receiving printer.

## Wi-Fi and printer discovery

The ESP32-S3 supports 2.4 GHz only. The local list cannot include 5 GHz-only networks. It scans up to 48 access points with an active dwell of 100–300 ms per channel, rather than the library default of 10–20 ms. It lists each network name once. Radio sensitivity and the scan timing also affect the list; seven is not a hard limit. Hidden networks can be entered manually.

Bluetooth discovery offers the supported PD01/AF30/AE00 family. Address suffixes distinguish nearby printers. Switching off other printers is the practical identification fallback when names are identical.

## Linking protocol

The receiver generates independent 256-bit random device and claim secrets. It saves them with the proposed configuration before making any enrolment request. The device credential never enters the browser.

| Request | Authentication | Result |
| --- | --- | --- |
| `POST /api/device/pair` with `{ "claim": "…" }` | Device token in Authorization, protocol 2 | Registers a pending pairing; `204` |
| `POST /api/device/pair/status` | Device token, protocol 2 | `202` while waiting; `200` once claimed |
| `POST /api/receiver-pairings/claim` with `{ "claim": "…", "name": "Kitchen" }` | Account session, same origin and CSRF token | Creates and returns the owned printer |

Both secrets are stored as SHA-256 digests by the server. Pending links expire after 30 minutes; only the matching device credential can renew them. Registration is rate-limited and the pending table is bounded. Repeated registration and account confirmation are idempotent. A second account cannot claim a used link. Deleted printers and rotated credentials cannot be resurrected through a previous pairing.

The receiver returns `https://<service>/#receiver=<claim-secret>`. The fragment avoids sending the capability in page requests or referrers. The app keeps it in the current tab’s session storage through sign-in, then clears it from storage and the address bar after claiming. Claiming sends the secret in the JSON body, not an API URL.

No printer row exists until an authenticated person claims the receiver. The first-ever printer follows the existing receiving-selection rule. Existing choices remain intact for additional hardware.

Schema v6 adds `receiver_pairings`; migration paths preserve prior account, device and delivery data. The v5 account-initiated setup endpoints remain compatible with the earlier prototype firmware, but the new UI does not use them.

## Receiver lifecycle and recovery

The hotspot uses WPA2, permits one client and serves bounded DHCP, DNS and HTTP responses. Captive portal detection redirects to the local address; the printed manual address remains the fallback. Local API mutations require a boot-specific nonce and reject foreign browser origins.

An unconfigured receiver opens setup automatically. On a configured receiver, press and release RESET, then hold BOOT for 2 seconds during the first 5 seconds. The serial `hotspot` command is a development alternative during that window. Holding BOOT during reset enters the chip’s firmware loader instead.

The fourth `wp_store` sector stores the hotspot identity and pending setup; the two delivery-journal sectors remain untouched. The active configuration stays in the third sector until Wi-Fi and HTTPS enrolment work **and the account confirms ownership**. Editing Wi-Fi details reuses the pending device token. Retry does not create another printer.

After network enrolment, the local page displays the continuation link while the receiver polls for account confirmation. Confirmation saves the active configuration and restarts normal receiving. If power is lost after network enrolment, the receiver reconnects with the pending configuration and waits for account confirmation before enabling delivery. The previous active configuration remains stored until that confirmation.

Leaving setup preserves the last active configuration. An unconfigured device reopens setup after reboot. An expired claim requires reopening receiver setup and retrying the saved connection.

Firmware uses `warmpost.jobi.is` by default. `WARMPOST_SETUP_HOST` is a build-time override for isolated tests; never ship a build tied to a temporary tunnel. Deploy the matching web app before installing the new flow on a user’s receiver.

## Setup cards

New receivers generate a random passphrase of four short words and four digits, rather than opaque hexadecimal text. Supply the unique credentials with each pre-flashed receiver. Existing hotspot credentials are retained across setup boots.

During preparation, capture the private first-boot serial line, then generate a private card:

```sh
node tools/setup-label.mjs target/private/first-boot.log target/private/setup-card.html
```

Print the card and supply it with that specific receiver. Keep logs and cards out of source control. End users do not need serial access. The physical trial also has a locally generated, decoded-and-verified Wi-Fi QR image; production packaging should include that QR to avoid typing passwords.

## Design and verification

The chosen direction is one guided flow with a necessary phone Wi-Fi transition, rather than copying account credentials between disconnected pages. The local screen is self-contained: system fonts, a single column, labelled controls and visible keyboard focus. It has no remote scripts, fonts or analytics. Manual SSID entry is revealed only when needed.

Independent source review prompted readable setup credentials, saved-attempt recovery, editable Wi-Fi details and preservation of the active configuration. User testing then rejected the manual setup key; the receiver-initiated link above replaces it.

Evidence:

- Initial full repository checks passed with 37 backend and 18 receiver tests. Readable-password coverage brought receiver tests to 19.
- New pairing backend tests pass: 40 tests, including unauthenticated claim rejection, CSRF, expiry, competing claims, idempotency and revoked credentials.
- New ESP32-S3 release build and frontend type checks pass.
- Browser: inspected local-page layout at 390 × 844 CSS pixels. Verified the direct return link opens a focused account-confirmation screen; naming and claiming leads to the test-print action, which successfully queues a test post. This browser run used a disposable simulated receiver, not the physical printer.
- Hardware: earlier hotspot firmware is installed. The user connected from a phone, opened the local page and saw Wi-Fi results. The Mac received `192.168.4.2` but could not reach local HTTP, so phone testing is the appropriate path while the Mac keeps the temporary server online.
- The new key-free flow still needs matching web deployment, a board update and a physical end-to-end print test. No successful physical print is claimed for this hotspot flow yet.
