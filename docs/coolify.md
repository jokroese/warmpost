# Deploy Warmpost with Coolify

Run one Git-backed **Application** with the **Dockerfile** build strategy. The Rust server serves the Svelte frontend on the same HTTPS origin. The receiver contacts the server over HTTPS to pick up jobs.

## Application settings

| Coolify setting | Value |
| --- | --- |
| Repository and branch | `jokroese/warmpost`, branch `main` |
| Base Directory | `/` |
| Dockerfile Location | `/Dockerfile` |
| Ports Exposes | `8000` |
| Domains | `https://warmpost.jobi.is` |
| Port Mappings | Leave empty |
| Persistent Storage | Volume Mount named `warmpost-data` with destination `/var/lib/warmpost` |
| Healthcheck | Use the image probe, which requests `http://127.0.0.1:8000/healthz` from inside the container |

Select **Consistent name (no rolling updates)** under container naming so the old and new server cannot overlap. If your Coolify version lacks that setting, stop the application before redeploying. Allow for a short service interruption while the replacement starts. Keep the existing volume attached to every release. [Coolify Dockerfile applications](https://coolify.io/docs/applications/builds/dockerfile) · [Persistent storage](https://coolify.io/docs/applications/configuration/persistent-storage) · [Rolling updates](https://coolify.io/docs/applications/deployments/rolling-updates)

Disable the dashboard Healthcheck to use the image probe. If you configure an HTTP probe in Coolify, use port `8000`, path `/healthz` and HTTP from inside the container. [Coolify health checks](https://coolify.io/docs/applications/configuration/health-checks)

The image runs as UID and GID `10001`. It creates the data directory with that ownership, which Docker preserves when initialising a fresh named volume. A restored volume must also be writable by that user.

## Runtime environment

Set these variables in the application’s Environment Variables settings. Enable runtime availability, disable build-time availability and keep preview deployments disconnected from production credentials and storage. [Coolify environment variables](https://coolify.io/docs/applications/configuration/environment-variables)

| Variable | Value |
| --- | --- |
| `WARMPOST_ORIGIN` | `https://warmpost.jobi.is` (no trailing slash) |
| `WARMPOST_PASSWORD_HASH` | Argon2id hash of the shared sign-in password. Set Interpolation to **Literal** to preserve the dollar signs. |
| `WARMPOST_SESSION_SECRET` | 32 random bytes encoded as 64 hexadecimal characters |
| `WARMPOST_DEVICE_TOKEN` | An independent random secret of 32 to 128 printable ASCII characters without spaces. Use the same token in the receiver’s configuration. |

This is a Git-backed **Dockerfile Application**. The `SERVICE_URL_*` and
`SERVICE_PASSWORD_*` magic variables belong to Compose stacks; they do not
generate credentials for this application. Coolify provides `COOLIFY_URL`, but
the server requires one exact browser origin, so set `WARMPOST_ORIGIN` to the
chosen domain explicitly. The Dockerfile already sets its bind address and
data path. [Coolify application variables](https://coolify.io/docs/applications/configuration/environment-variables) · [Compose generated values](https://coolify.io/docs/applications/builds/docker-compose)

Generate the password hash from the repository root. This prompts for the
shared password without putting it in the command line, then prints an
Argon2id PHC string. Copy the entire output, including its `$` separators,
into `WARMPOST_PASSWORD_HASH` in Coolify's **Normal** variable view. Set
Interpolation to **Literal**, Build time to **Not available during build**,
and Runtime to **Available in the container**.

```sh
bash -c 'read -r -s -p "Shared password: " password; printf "\n" >&2; printf "%s" "$password"' \
  | cargo run --quiet --locked --manifest-path backend/Cargo.toml -- hash-password
```

Run `openssl rand -hex 32` twice to generate separate values for the session
secret and the device token. Set them as runtime-only variables; lock the
secrets in Coolify after saving them. Keep the device token for USB
provisioning and do not place it in the repository or browser assets.

## Verify after deployment

1. Open the public HTTPS URL and verify that `GET /healthz` returns HTTP 200. The main page should ask for the shared password.
2. Leave the receiver offline. Sign in, preview a test post and queue it. Verify that the job remains queued and can be cancelled.
3. Redeploy with the same volume and verify that the cancelled test job still appears.
4. With the intended receiver connected, send one test post and check the paper against the preview. A job marked **Sent to printer** records the transfer, and the paper confirms the physical result.
