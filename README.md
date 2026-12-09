# Warmpost

If fax met social media. Send images and text to your friends, family and lovers to be printed by their thermal printers.

## Run locally

Install [uv](https://docs.astral.sh/uv/) and [mise](https://mise.jdx.dev/), then run from the repository root:

```sh
mise install
mise run setup
mise run serve
```

Open <http://127.0.0.1:8000>. Without a printer, preview and queueing work, but queued posts stay queued. Cancel test posts before enabling printing. The server binds to localhost and has no authentication; keep it local.

## Connect a printer

Warmpost calls the CLI in an existing Thermal Lab checkout. Set `WARMPOST_LAB_ROOT` to that checkout and `WARMPOST_PRINTER` to a printer already registered there. No driver code is copied into this repository.

```sh
export WARMPOST_LAB_ROOT=/absolute/path/to/thermal-lab
export WARMPOST_PRINTER=cat-pd01-01
mise run serve
```

You can instead copy `.env.example` to `.env` and run `uv run --locked --env-file .env python -m warmpost`. Keep the Mac awake, stop other printer receivers and run only one backend process. An interrupted attempt is marked uncertain and is never retried automatically: check the paper before composing another post. Printer attempts are separated by a five minute cooldown by default (`WARMPOST_COOLDOWN`, in seconds).

## Develop and check

For live frontend changes, run `mise run frontend-dev` in another terminal. Vite proxies `/api` to the backend on port 8000.

```sh
mise run check
```

The commands behind these tasks are in [mise.toml](mise.toml). Run `uv run --locked pre-commit install` for local Ruff and Biome hooks. CI runs all checks. Backend tests use a fake printer; physical printing still needs an observed hardware trial.
