# Warmpost

Send text and images to connected people's thermal printers from anywhere.

Warmpost has a Svelte composer, a shared Rust renderer running in a browser Web Worker, an Axum server with SQLite, and Rust firmware for an ESP32-S3 SuperMini. The browser uploads the packed monochrome raster after previewing locally. Each receiver fetches its deliveries over Wi-Fi and sends them to a PD01 over Bluetooth. The printer must already be on.

## Accounts and connections

Anyone can create an account through Pocket ID with a verified email address. Sign-in uses Pocket ID’s hosted OIDC flow. Users can choose an email login code under **Other ways to sign in**; passkeys are optional. Each printer belongs to one account. Its owner shares single-use invitation links or QR codes: accepting Bob's invitation lets Alice send to Bob's printer. It grants no management rights or reciprocal access.

Select one or several connected printers, or **All connections**, in the preview. Your own printers are also available for explicit selection. The audience is fixed when you send; retrying a submission cannot add recipients or duplicate deliveries. Offline and paused printers can still receive queued posts.

Printing is allowed at any time by default. Owners can pause, set weekly hours in a named time zone, and optionally limit output per sender or in total over a rolling 24 hours. Output limits are unset initially. Waiting deliveries expire after seven days. Generous burst and queue guards protect against aggressive traffic.

Replace hardware by rotating the printer's device token: connections and settings remain. Delete the printer to end that destination; someone else can then register their hardware afresh. Uncertain attempts are held for inspection and never automatically reprinted.

## Run the web app locally

Install [mise](https://mise.jdx.dev/), Rust 1.98.1, Node 24, the `wasm32-unknown-unknown` target and `wasm-pack` 0.13.1. From the repository root:

```sh
mise install
mise run setup
```

Configure a confidential OIDC client in Pocket ID with callback `http://localhost:8000/api/auth/callback`, scopes `openid profile email`, and access for newly registered users. Follow [Pocket ID setup](docs/coolify.md#pocket-id). Set the values in [.env.example](.env.example) in your shell; the server does not load this file automatically. Generate the session secret with `openssl rand -hex 32`.

```sh
export WARMPOST_ORIGIN=http://localhost:8000
export WARMPOST_DATA=.data-social
export WARMPOST_OIDC_ISSUER=https://id.jobi.is
export WARMPOST_OIDC_CLIENT_ID=your-client-id
export WARMPOST_OIDC_CLIENT_SECRET=your-client-secret
export WARMPOST_SESSION_SECRET=your-64-hexadecimal-characters
mise run serve
```

Open <http://localhost:8000>. Keep the origin exact, including the port; use localhost's secure-context treatment for development cookies. `mise run frontend-dev` runs Vite with an API proxy; change the origin and registered callback together if signing in through its port.

This release starts fresh. Keep the old database separately and choose a new data directory. The server rejects legacy schemas without modifying their contents.

## Printers and receivers

1. Sign in, open **Printers**, enter a name and select **Add printer**.
2. Copy its one-time device token into the receiver's private USB provisioning JSON. Use one receiver per printer. See [receiver setup](receiver/README.md).
3. Share an invitation from the printer's controls, or select your own printer to test printing.

The device token authenticates hardware only. Protocol 2 firmware is required. **Last receiver contact** shows relay connectivity; **Sent to printer** records a completed Bluetooth transfer. Check paper to confirm physical output.

## Deployment and checks

Deploy the app and Pocket ID with [Coolify](docs/coolify.md). Keep their persistent storage and runtime secrets separate.

```sh
mise run check
```

The checks cover the server, receiver state machine, USB provisioning tool, renderer and frontend. Live passkey/email recovery and physical printing require the deployment walkthrough in the Coolify guide.

## Better Auth prototype

Try the isolated email-code signup, sign-in and invitation flow with
`mise run auth-prototype` from this checkout. Open <http://localhost:8788> and use
its local test inbox. No emails are sent and no real printers or accounts are
changed. See the [prototype walkthrough](prototypes/better-auth/README.md).
