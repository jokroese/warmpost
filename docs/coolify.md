# Deploy Warmpost with Coolify

Run one Git-backed **Application** with the **Dockerfile** build strategy. The Rust server serves the Svelte frontend on the same HTTPS origin. Each receiver uses its own device token over HTTPS to pick up jobs for its assigned printer.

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

The image runs as UID and GID `10001` and gives that user ownership of the data directory. Docker preserves the ownership when initialising a fresh named volume. Give UID and GID `10001` write access to a restored volume.

## Runtime environment

Set these variables in the application’s Environment Variables settings. Enable runtime availability, disable build-time availability and keep preview deployments disconnected from production credentials and storage. [Coolify environment variables](https://coolify.io/docs/applications/configuration/environment-variables)

| Variable | Value |
| --- | --- |
| `WARMPOST_ORIGIN` | `https://warmpost.jobi.is` (no trailing slash) |
| `WARMPOST_PASSWORD_HASH` | Argon2id hash of the shared sign-in password. Set Interpolation to **Literal** to preserve the dollar signs. |
| `WARMPOST_SESSION_SECRET` | 32 random bytes encoded as 64 hexadecimal characters |
| `WARMPOST_DEVICE_TOKEN` | Set only for the first start when upgrading an existing single-printer installation. Use the current token from that installation. |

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

Run `openssl rand -hex 32` to generate the session secret. Save the secret
as a runtime-only variable in Coolify, then lock the variable.

## Set up a new installation

1. Deploy with a fresh persistent volume and leave `WARMPOST_DEVICE_TOKEN`
   unset.
2. Sign in with the shared password. Open **Printers**, enter a name and
   select **Add printer**.
3. Copy the device token from the one-time notice and use it in the
   receiver’s private USB provisioning JSON. Repeat with a separate
   receiver and token for each physical printer. [Receiver USB setup](../receiver/README.md)

## Upgrade an existing single-printer installation

1. Ask users to pause sending and let active deliveries finish before the
   maintenance window. Keep the previous application image and the
   current runtime settings, including the old device token, available for
   rollback.
2. Stop the application. Take a backup of the whole `warmpost-data` volume.
   Include `/var/lib/warmpost/hosted.sqlite3` and any SQLite sidecar files in
   the snapshot. Keep the backup private.
3. Redeploy the new application with the same persistent volume and the
   current `WARMPOST_DEVICE_TOKEN`. On first start, the server assigns
   submitted jobs to **Default printer** and stores a digest of the current
   token. Keep the existing receiver provisioned with that token.
4. Sign in and confirm that **Default printer** and the existing jobs
   appear. Verify delivery through the original receiver before adding
   another printer.
5. Remove `WARMPOST_DEVICE_TOKEN` from the application’s runtime
   environment after verification. The server uses the stored token digest
   for this printer on subsequent starts and after rotation.

## Verify after deployment

1. Open the public HTTPS URL and verify that `GET /healthz` returns HTTP 200.
   The main page asks for the shared password.
2. With a printer registered and its receiver offline, select that printer
   in the print preview and queue a test post. If another printer is
   registered, leave its receiver online. Verify that the job remains
   queued for the offline printer. Cancel the test job.
3. Redeploy with the same volume. Verify that the printer and the cancelled
   test job still appear.
4. Bring the intended receiver online and check **Last receiver contact** under
   **Printers**. Send a test post to that printer and check the paper
   against the preview. **Sent to printer** records the transfer. The paper
   confirms the physical result.

## Roll back the upgrade

1. Stop the application and disconnect the receivers from the relay.
2. Save a separate snapshot of the upgraded volume before restoring any
   data. Review job outcomes since the pre-upgrade backup, including any
   work that might already have printed.

> [!WARNING]
> Restoring the pre-upgrade volume replaces the queue and job history with
> their state at the time of the backup.

3. Restore the pre-upgrade volume backup and the previous image and runtime
   settings, including `WARMPOST_DEVICE_TOKEN`. Make the restored data
   writable by UID and GID `10001`.
4. Start the previous release with the original receiver still
   disconnected. Review the restored queue and cancel jobs that may have
   already printed. If the original receiver’s token changed after migration,
   provision the receiver with the restored token over USB and preserve the
   delivery journal. [Receiver USB setup](../receiver/README.md)
5. Reconnect the original receiver, send a test post and check the paper.
