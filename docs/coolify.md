# Deploy Warmpost with Coolify

Deploy Pocket ID as a separate **Service** and Warmpost as a Git-backed **Dockerfile Application**. Use separate HTTPS origins and persistent storage. Accounts are open; printer invitations control sending access.

## Pocket ID

The existing identity service is `https://id.jobi.is`. Its public discovery advertises the required S256 PKCE, signed identity tokens, email claims and authenticated introspection. Reuse this deployment; the Compose file is for a fresh installation. Confirm its open signup and verified-email recovery settings, then create the Warmpost client in step 5. Public discovery cannot confirm those account settings.

1. Create a **Docker Compose Empty** Service and paste [deploy/pocket-id.compose.yaml](../deploy/pocket-id.compose.yaml). This pins Pocket ID v3.0.0. Set its component domain to your permanent HTTPS identity hostname, for example `id.example.com`, and set the internal target port to `1411`. Browsers use `https://id.jobi.is` through the proxy. Leave host port mappings empty. [Coolify domain routing](https://coolify.io/docs/core/networking/domains)
2. Set `POCKET_ID_ORIGIN=https://id.jobi.is`, `POCKET_ID_ENCRYPTION_KEY` from `openssl rand -base64 32`, and your SMTP host, port, sender, username, password and TLS mode. Keep secrets private. The origin must match the browser; changing it later affects passkeys. The stack persists `/app/data` and `/app/cache`. [Pocket ID installation](https://pocket-id.org/docs/setup/installation)
3. Verify Coolify's parsed volumes and domain, deploy, and create the administrator account. Register a second administrator passkey and store its recovery information separately.
4. Verify that a new ordinary user can register without an invitation, confirm their email and add a passkey. The stack requires verified email and enables email login codes for ordinary users. Test delivery of a recovery code before inviting people. [Pocket ID email configuration](https://pocket-id.org/docs/configuration/email)
5. Create a confidential OIDC client for Warmpost. Register exactly `https://warmpost.jobi.is/api/auth/callback`, replacing the origin with yours. Allow access for all users, including new registrations, and enable PKCE in the Security card. Warmpost requests `openid`, `profile` and `email` and requires verified email. Turn on Skip consent screen for this first-party client, or ensure users grant the email scope. Save the client ID and secret in Warmpost's runtime variables. [Pocket ID client settings](https://pocket-id.org/docs/guides/clients)

The Service trusts forwarded proxy headers and has no published host port: keep it accessible through Coolify's proxy only. Existing Service definitions do not automatically follow changes to this repository; update saved Source Compose deliberately. Back up Pocket ID's data and encryption key together. [Coolify Services](https://coolify.io/docs/services/)

## Account onboarding

For a Warmpost-only identity service, set Pocket ID’s application name to **Warmpost**, enable open signup, require email verification and enable email login codes. These are provider settings; deploying Warmpost does not change them. Pocket ID v3 excludes administrators from emailed login codes unless **Include admins** is enabled.

Warmpost’s primary **Sign in with email** action opens Pocket ID’s `/login/alternative/email` page in a new tab. After entering a code, users return to Warmpost and choose **Continue to Warmpost**, which starts the normal browser-bound OIDC flow using the provider session. Already-signed-in users can continue immediately. This two-step path avoids Pocket ID v3’s passkey-first OIDC screen without relying on unsupported authentication-method parameters. Passkey sign-in remains available under **Need help signing in?**.

The separate **Create an account** action is for new users. Account creation opens Pocket ID’s `/signup` page in a new tab, keeping Warmpost and any printer invitation available. Pocket ID v3 finishes passkey setup at `/settings/account`; users can skip adding a passkey and return to the original tab to choose **Continue to Warmpost**. Do not append an app return URL to signup: Pocket ID v3 does not support resuming an OIDC request from that page.

Failed sign-ins return to Warmpost with retry or email-verification guidance. The original tab retains its invitation for retries in session storage for up to 24 hours, when storage is available. A successful OIDC callback carries the invitation through the server’s browser-bound transaction. Account creation and sign-in never accept a printer invitation automatically.

## Warmpost application

| Coolify setting | Value |
| --- | --- |
| Source | This repository and the intended release branch |
| Build strategy | Dockerfile |
| Base Directory | `/` |
| Dockerfile Location | `/Dockerfile` |
| Ports Exposes | `8000` |
| Domain | Your HTTPS origin, for example `https://warmpost.jobi.is` |
| Port Mappings | Empty |
| Persistent Storage | A fresh volume mounted at `/var/lib/warmpost` |
| Healthcheck | Image probe at `http://127.0.0.1:8000/healthz` |

Use one instance and **Consistent name (no rolling updates)**. If unavailable, stop the old application before redeploying. The image runs as UID/GID 10001; restored storage must be writable by that user. Disable the dashboard Healthcheck to use the image probe. [Dockerfile applications](https://coolify.io/docs/applications/builds/dockerfile)

Set these runtime-only variables, unavailable during builds:

| Variable | Value |
| --- | --- |
| `WARMPOST_ORIGIN` | Exact public HTTPS origin without trailing slash |
| `WARMPOST_SESSION_SECRET` | Output of `openssl rand -hex 32` |
| `WARMPOST_OIDC_ISSUER` | Exact `APP_URL` from Pocket ID, matching its advertised issuer |
| `WARMPOST_OIDC_CLIENT_ID` | Confidential client ID |
| `WARMPOST_OIDC_CLIENT_SECRET` | Confidential client secret |

The Dockerfile sets the bind address, static files and data directory. Warmpost needs HTTPS access to Pocket ID at startup for discovery and signing keys. Leave Pocket ID’s `INTERNAL_APP_URL` unset, or set it to an HTTPS endpoint reachable from Warmpost. If you enable reverse-proxy access logging, exclude authentication and invitation URLs or redact their token-bearing path and query values. [Pocket ID OIDC endpoints](https://pocket-id.org/docs/reference/oidc)

Warmpost sets an opaque browser session cookie and keeps provider access tokens server-side. Sessions expire at the earlier of the provider token expiry and 12 hours. Warmpost checks the token with Pocket ID on the next authenticated request at least 60 seconds after the last successful check. An inactive token ends the session. During a provider outage, existing sessions keep their fixed expiry and new sign-ins fail. Logging out of Warmpost ends its local session. To end your Pocket ID session, sign out in Pocket ID as well. Warmpost reloads provider signing keys when a sign-in presents a key it does not recognise.

## Start fresh

This release deliberately does not migrate the shared-account installation. Stop the old application and receivers, retain a private backup of their database and image, and give this release a new volume. A legacy database causes a clear startup failure; it is not erased. Do not reconnect old receivers until protocol 2 firmware and new per-printer credentials are provisioned. Preserve receiver journals during firmware upgrades.

Sign in, add a printer, and provision its one-time token over USB. Repeat for each physical printer. Hardware replacement uses token rotation and preserves that destination's settings and connections. Deleting and re-registering creates a new destination. See [receiver setup](../receiver/README.md).

## Deployment acceptance checks

1. Verify public HTTPS, health, open signup, email verification, passkey sign-in, email recovery and sign-out. Test an invitation across a sign-in redirect: opening it must not grant access; explicit acceptance must.
2. Use two ordinary accounts. Confirm only the owner can manage a printer, invite acceptance grants one-way sending, and neither account can read the other's private preview or other recipients.
3. Send to several connections with one receiver offline. Verify independent outcomes and an unchanged audience when retrying the same submission. Add another connection afterwards; it must not receive that earlier post.
4. Pause a printer and set allowed hours. Queue work, resume during allowed hours and verify paper. Revoke a sender before authorisation and confirm waiting work is cancelled. Output already authorised cannot be recalled.
5. Replace a hardware credential. Confirm old credentials fail, connections/settings remain, and uncertain work is held for inspection. Delete a printer and check that its token and invitations fail.
6. Redeploy with the same new volume and check accounts, settings and connections persist. Verify expired waiting deliveries do not print. Test a lost acknowledgement/reboot with the receiver harness before physical tests.

**Sent to printer** records a Bluetooth transfer, not visual proof of paper. Physical output, live email recovery and Coolify routing must be checked on the actual deployment.

## Backups and rollback

Stop writes before taking a complete SQLite volume snapshot, including sidecar files. Keep Warmpost and Pocket ID backups private. Keep credentials and the identity issuer stable when restoring accounts. Do not replace a live queue with an old snapshot while receivers are connected: it can resurrect previously printed work. Disconnect receivers, review outcomes and cancel any restored work that may already have printed before reconnecting. Rolling back to the shared-account release requires its separate old volume, configuration and compatible firmware; never point it at this schema.
