# Warmpost

Send text and images to connected people's thermal printers from anywhere.

Warmpost has a Svelte composer, a shared Rust renderer running in a browser Web Worker, an Axum server with SQLite, a Better Auth service, and Rust firmware for an ESP32-S3 SuperMini. The browser uploads the packed monochrome raster after previewing locally. Each receiver fetches its deliveries over Wi-Fi and sends them to a PD01 over Bluetooth. The printer must already be on.

## Accounts and connections

Anyone can create an account using an email code, entirely inside Warmpost. Enter an email address, enter the code, and add a name if this is a new account. The same form handles signup and returning sign-in. Better Auth manages verified identities and sessions; Resend delivers the codes. Each printer belongs to one account. Its owner shares single-use invitation links or QR codes: accepting Bob's invitation lets Alice send to Bob's printer. It grants no management rights or reciprocal access.

Select one or several connected printers, or **All connections**, in the preview. Your own printers are also available for explicit selection. The audience is fixed when you send; retrying a submission cannot add recipients or duplicate deliveries. Offline and paused printers can still receive queued posts.

Printing is allowed at any time by default. Owners can pause, set weekly hours in a named time zone, and optionally limit output per sender or in total over a rolling 24 hours. Output limits are unset initially. Waiting deliveries expire after seven days. Generous burst and queue guards protect against aggressive traffic.

Replace hardware by rotating the printer's device token: connections and settings remain. Delete the printer to end that destination; someone else can then register their hardware afresh. Uncertain attempts are held for inspection and never automatically reprinted.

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

This change starts fresh by explicit choice. Use an empty data directory for the new installation. There is no account or printer migration. Accounts and sessions live in `auth.sqlite`; printers, connections and deliveries live in `hosted.sqlite3`. Both belong to the same persistent data directory.

## Printers and receivers

1. Sign in, open **Printers**, enter a name and select **Add printer**.
2. Copy its one-time device token into the receiver's private USB provisioning JSON. Use one receiver per printer. See [receiver setup](receiver/README.md).
3. Share an invitation from the printer's controls, or select your own printer to test printing.

The device token authenticates hardware only. Protocol 2 firmware is required. **Last receiver contact** shows relay connectivity; **Sent to printer** records a completed Bluetooth transfer. Check paper to confirm physical output.

## Deployment and checks

Deploy one [Coolify Dockerfile Application](docs/coolify.md). It contains the authentication service and the private Rust server; Pocket ID is no longer needed by Warmpost.

```sh
mise run check
```

The checks cover the server, receiver state machine, USB provisioning tool, renderer and frontend. Live email delivery and physical printing require the deployment walkthrough in the Coolify guide.

## Better Auth prototype

Try the isolated email-code signup, sign-in and invitation flow with
`mise run auth-prototype` from this checkout. Open <http://localhost:8788> and use
its local test inbox. No emails are sent and no real printers or accounts are
changed. See the [prototype walkthrough](prototypes/better-auth/README.md).
