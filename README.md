# Warmpost

Send text and images to connected people's thermal printers from anywhere.

Warmpost has a Svelte composer, a shared Rust renderer running in a browser Web Worker, an Axum server with SQLite, a Better Auth service, and Rust firmware for an ESP32-S3 SuperMini. The browser uploads the packed monochrome raster after previewing locally. Each receiver fetches its deliveries over Wi-Fi and sends them over Bluetooth to a PD01 or a [Crafts & Co 4777](receiver/README.md#crafts--co-4777). The printer must already be on.

## Accounts and connections

Anyone can create an account using an email code, entirely inside Warmpost. Enter an email address, enter the code, and add a name if this is a new account. The same form handles signup and returning sign-in. Better Auth manages verified identities and sessions; Resend delivers the codes. Each printer belongs to one account. People share single-use invitation links or QR codes from **Receive posts**: accepting Bob's invitation lets Alice send to Bob. Bob chooses his receiving printer; their connection survives printer changes and deletion. It grants no management rights or reciprocal access.

Home is the everyday writing page. Select **Myself** to print to your chosen receiving printer, select one or several people, or select **All connections**. You can include yourself with other recipients. Write with an editable “From” name that starts with your account name. The print preview updates automatically in the browser. Accepting an invitation selects that person for your first post. Printer test prints and setup live in Settings. The audience and each person’s receiving printer are fixed when you send; retrying a submission cannot add recipients, change printers or duplicate deliveries. Offline, disabled and paused printers can still receive queued posts. People with no receiving printer stay connected but cannot receive new posts; **All connections** leaves them out.

Printing is allowed at any time by default. Owners can pause, set weekly hours in a named time zone, and optionally limit output per sender or in total over a rolling 24 hours. Output limits are unset initially. Waiting deliveries expire after seven days. Generous burst and queue guards protect against aggressive traffic.

Service guards also cap previews at 60 per account per minute and receiver pairing requests at 30 per client address per minute, alongside global caps. Sign-in emails are limited to five per recipient and 100 across the service per hour; the counts survive a service restart.

Choose a different receiving printer under **Settings → Receive posts** to route new posts there. Earlier posts stay on their original printer. Replace hardware by rotating a printer's device token to preserve its settings and queue. Deleting a printer cancels its waiting posts and clears its receiving selection, while your invitations and connections remain. Uncertain attempts are held for inspection and never automatically reprinted. Automatic paper-out recovery awaits a [physical printer trial](docs/paper-out-investigation.md).

Account deletion is under Settings. It cancels waiting posts to and from the account, removes that account's printable message content and revokes its receivers and sign-in identity. Paper already printed cannot be recalled. A recently verified sign-in is required to delete an account.
Content-free delivery history involving the deleted account is removed after 30 days. Warmpost keeps a digest of the former sign-in identifier to prevent an incomplete identity deletion from recreating the account.

## Run the web app locally

Install [mise](https://mise.jdx.dev/), Rust 1.98.1, Node 24, the `wasm32-unknown-unknown` target and `wasm-pack` 0.13.1. From the repository root:

```sh
mise install
mise run setup
```

Set the values in [.env.example](.env.example) in your shell; the server does not load this file automatically. Generate separate authentication and CSRF secrets with `openssl rand -hex 32`. Use a Resend API key and a sender on a domain you have verified with Resend.

```sh
export WARMPOST_ORIGIN=http://localhost:8000
export WARMPOST_DATA=.data-email-accounts-v1
export WARMPOST_SESSION_SECRET=your-first-64-hexadecimal-characters
export WARMPOST_AUTH_SECRET=your-second-64-hexadecimal-characters
export RESEND_API_KEY=your-private-resend-key
export WARMPOST_EMAIL_FROM='Warmpost <post@your-verified-domain.example>'
mise run serve
```

Open <http://localhost:8000>. The Node service owns authentication and starts the Rust server on a private loopback port. Both use the same public origin; the browser never leaves Warmpost. The launch command uses the built frontend. For a no-email UX trial, use the isolated prototype below instead.

Existing email-account installations upgrade automatically from database schema 3 through 6. Invitations and permissions move to their owners; a block on any live printer takes precedence when permissions are combined. Accounts with exactly one enabled printer receive there automatically; other existing accounts must choose a receiving printer. Migration preserves accounts, hardware credentials and delivery evidence. Older installations from before email accounts still require a fresh data directory. Accounts and sessions live in `auth.sqlite`; printers, connections and deliveries live in `hosted.sqlite3`. Both belong to the same persistent data directory.

## Printers and receivers

1. Start in **Settings → Set up a printer** or scan your pre-flashed receiver's setup card. Join the receiver's Wi-Fi and open `http://192.168.4.1` on your phone.
2. Choose home Wi-Fi and a nearby printer. Once connected, switch your phone back to home Wi-Fi and select **Continue in Warmpost**, or return to the account tab. Sign in, name the printer and link it to your account. No setup key needs to be copied. See [receiver setup](docs/receiver-hotspot-setup.md).
3. Select **Send test print** and confirm the paper. Use one receiver per printer.
4. Under **Settings → Receive posts**, choose **My receiving printer**, then **Create invitation**. Your first printer is selected automatically. Adding further printers never changes your selection, including a deliberate choice not to receive.
5. Share the link or QR privately. Your friend signs in, explicitly connects and writes their first post to you. They do not need a printer.

The device token authenticates hardware only. Protocol 2 firmware is required. **Last receiver contact** shows relay connectivity; **Sent to printer** records a completed Bluetooth transfer. Check paper to confirm physical output.

## Deployment and checks

Deploy one [Coolify Dockerfile Application](docs/coolify.md). It contains the authentication service and the private Rust server; Pocket ID is no longer needed by Warmpost.

```sh
mise run check
```

The checks cover the server, receiver state machine, USB provisioning tool, renderer and frontend. Live email delivery and physical printing require the deployment walkthrough in the Coolify guide. The [compatibility inventory](docs/compatibility-inventory.md) records older routes kept for deployed clients.

## Isolated authentication prototype

For development experiments, try the isolated email-code signup, sign-in and invitation flow with
`mise run auth-prototype` from this checkout. Open <http://localhost:8788> and use
its local test inbox. No emails are sent and no real printers or accounts are
changed. See the [prototype walkthrough](prototypes/better-auth/README.md).
