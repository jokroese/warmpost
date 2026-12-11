# Warmpost

Send text and images to a thermal printer from anywhere.

Warmpost has a Svelte composer, a shared Rust renderer running in a browser Web Worker, a Rust web server with a SQLite inbox, and Rust firmware for an ESP32-S3 SuperMini. The browser renders previews locally and uploads only the packed monochrome raster when a post is queued. The receiver fetches queued posts over Wi-Fi and sends the prepared raster to a PD01 printer over Bluetooth. The printer must already be on.

## Run the web app locally

Install [mise](https://mise.jdx.dev/), Rust 1.98.1, Node 24, the `wasm32-unknown-unknown` Rust target and `wasm-pack` 0.13.1. Then run from the repository root:

```sh
mise install
mise run setup
```

Set the values described in [.env.example](.env.example) in your shell or a private environment file. Generate an Argon2id password hash with `cargo run --locked --manifest-path backend/Cargo.toml -- hash-password`; it reads the password from standard input. The following command prompts without displaying the password or placing it in the command line. Generate the independent session secret and device token with `openssl rand -hex 32`.

```sh
bash -c 'read -r -s -p "Shared password: " password; printf "\n" >&2; printf "%s" "$password"' \
  | cargo run --quiet --locked --manifest-path backend/Cargo.toml -- hash-password
```

```sh
export WARMPOST_ORIGIN=http://127.0.0.1:8000
export WARMPOST_PASSWORD_HASH='your Argon2id hash'
export WARMPOST_SESSION_SECRET='64 hexadecimal characters'
export WARMPOST_DEVICE_TOKEN='a separate random token of at least 32 characters'
mise run serve
```

Open <http://127.0.0.1:8000>. The server stores the inbox in `.data/` by default. `mise run frontend-dev` starts Vite for interface development and proxies API calls to the Rust server.

## Receiver and deployment

See the [receiver instructions](receiver/README.md) for building, flashing and private provisioning. The ESP32-S3 SuperMini target has 4 MB flash. USB power is external, and the PD01 must be switched on manually.

Deploy the single-container app through [Coolify](docs/coolify.md). Mount `/var/lib/warmpost` persistently, configure an HTTPS domain and supply the secrets as runtime variables.

## Check

```sh
mise run check
```

This runs the Rust server and receiver tests, the provisioning tool's simulated USB checks, and the frontend checks. Physical printing still needs a paper observation; a server status of “Sent to printer” only confirms that the BLE operation completed.
