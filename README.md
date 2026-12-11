# Warmpost

Send text and images to your thermal printers from anywhere.

Warmpost has a Svelte composer, a shared Rust renderer running in a browser Web Worker, a Rust web server with a SQLite inbox, and Rust firmware for an ESP32-S3 SuperMini. The browser renders previews locally and uploads only the packed monochrome raster when a post is queued. The receiver fetches queued posts over Wi-Fi and sends the prepared raster to a PD01 printer over Bluetooth. The printer must already be on.

## Run the web app locally

Install [mise](https://mise.jdx.dev/), Rust 1.98.1, Node 24, the `wasm32-unknown-unknown` Rust target and `wasm-pack` 0.13.1. Then run from the repository root:

```sh
mise install
mise run setup
```

Set the values described in [.env.example](.env.example) in your shell or a private environment file. Generate an Argon2id password hash with `cargo run --locked --manifest-path backend/Cargo.toml -- hash-password`; it reads the password from standard input. For example, `python3 -c 'from getpass import getpass; print(getpass())' | cargo run --locked --manifest-path backend/Cargo.toml -- hash-password` prompts without placing the password in the command line. Generate the session secret with `openssl rand -hex 32`.

```sh
export WARMPOST_ORIGIN=http://127.0.0.1:8000
export WARMPOST_PASSWORD_HASH='your Argon2id hash'
export WARMPOST_SESSION_SECRET='64 hexadecimal characters'
mise run serve
```

Open <http://127.0.0.1:8000>. The server stores the inbox in `.data/hosted.sqlite3` by default. `mise run frontend-dev` starts Vite for interface development and proxies API calls to the Rust server. Its source and local queue are separate from the earlier Python prototype in `backend/warmpost/`.

Before upgrading a local single-printer installation, stop the server and back up its data directory. Keep the existing `WARMPOST_DEVICE_TOKEN` for the first start of the new release. [Migration and rollback](docs/coolify.md#upgrade-an-existing-single-printer-installation)

## Printers and receivers

Everyone with the shared web password can send to any enabled printer and manage printers. Use one ESP32-S3 receiver per PD01. Each receiver uses its own device token to fetch jobs for its assigned printer. Power the ESP32-S3 SuperMini over USB and switch the PD01 on manually.

1. Sign in and open **Printers**. Enter a name and select **Add printer**.
2. Copy the one-time device token into the `token` field of the receiver’s private USB provisioning JSON. [Receiver build and USB setup](receiver/README.md)
3. Select the destination under **Printer** in the print preview before you queue the post. Check the printer name in **Recent jobs** to confirm the destination.

An enabled printer can accept posts while its receiver is offline. The last receiver contact in **Printers** reports when the receiver reached the relay. Disabling a printer stops new sends and new claims. Already claimed jobs can finish. Unclaimed jobs stay assigned to their original printer and expire 24 hours after they were queued.

## Deployment

Deploy the single-container app through Coolify. Mount `/var/lib/warmpost` persistently, configure an HTTPS domain and supply runtime secrets. The Python printer worker remains a local reference. [Coolify deployment and migration](docs/coolify.md)

## Check

```sh
mise run check
```

This command runs the Rust server tests and the frontend checks. **Sent to printer** records a completed Bluetooth transfer. Check the paper to confirm physical printing. The older Python prototype remains available for renderer comparison through `mise run legacy-check`.
