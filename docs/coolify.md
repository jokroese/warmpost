# Deploy Warmpost with Coolify

Use one Git-backed **Dockerfile Application**. The image contains a Node service
for Better Auth and a private Rust server for Warmpost. Accounts are open;
person-level invitations control sending access. Signup and sign-in stay inside
Warmpost and use the same emailed code flow.

## Application settings

| Coolify setting | Value |
| --- | --- |
| Source | This repository and the intended release branch |
| Build strategy | Dockerfile |
| Base Directory | `/` |
| Dockerfile Location | `/Dockerfile` |
| Ports Exposes | `8000` |
| Domain | Your HTTPS origin, for example `https://warmpost.jobi.is` |
| Port Mappings | Empty |
| Persistent Storage | Existing volume mounted at `/var/lib/warmpost` |
| Healthcheck | Image probe at `http://127.0.0.1:8000/healthz` |

Use one instance and **Consistent name (no rolling updates)**. If unavailable,
stop the old application before redeploying. Both services run as UID/GID 10001;
restored storage must be writable by that user. The Node process supervises Rust,
checks its readiness, and shuts it down with the application. Rust listens only
on loopback; do not expose its internal port.
[Dockerfile applications](https://coolify.io/docs/applications/builds/dockerfile)

## Runtime variables

Set these in Coolify with **Available at Runtime** enabled and **Available at
Buildtime** disabled. Do not put secrets in the repository or the frontend.

| Variable | Value |
| --- | --- |
| `WARMPOST_ORIGIN` | Exact public HTTPS origin, without a trailing slash |
| `WARMPOST_SESSION_SECRET` | 64 hexadecimal characters from `openssl rand -hex 32`; the existing value can be retained |
| `WARMPOST_AUTH_SECRET` | A separate value from `openssl rand -hex 32`; retain it across redeployments |
| `RESEND_API_KEY` | Resend API key with permission to send from your verified domain |
| `WARMPOST_EMAIL_FROM` | For example `Warmpost <post@your-verified-domain.example>` |
| `WARMPOST_DATA` | `/var/lib/warmpost/email-accounts-v1` for the fresh email-account installation |

The Dockerfile supplies the public bind address and static directory. Leave
`WARMPOST_BACKEND_URL`, `WARMPOST_BACKEND_BINARY`, `WARMPOST_BIND` and
`WARMPOST_AUTH_URL` unset in Coolify; the entry point manages its internal processes.

### Resend

Use the sending domain already verified with Resend. The API key previously used
as Pocket ID’s SMTP password can be reused if its permissions include this domain,
or create a dedicated sending key. `WARMPOST_EMAIL_FROM` must use that verified
domain. Warmpost sends six-digit codes through the Resend HTTPS API; no SMTP port
or Pocket ID email settings are involved. A delivery API failure becomes a retry
message, not a successful “code sent” screen. Resend accepting a message does not
prove it reached the inbox; check delivery using a real address after deployment.
[Resend email API](https://resend.com/docs/api-reference/emails/send-email)

### Proxy-aware rate limits

`WARMPOST_TRUSTED_PROXIES` optionally lists trusted proxy IPs or CIDRs, separated
by commas. Only configure actual ingress proxies; do not use a blanket wildcard.
The service walks `X-Forwarded-For` from the trusted socket peer towards the first
untrusted address. It replaces its internal client-IP header itself.

When unset, authentication limits use the direct socket peer. Behind Coolify,
users can therefore share the proxy’s quota. The defaults allow 20 code emails
and 45 code verification requests per minute per resolved address. Each code has
its own three-guess limit. Set the trusted proxies when opening the installation
to more users, and ensure the app is reachable only through those proxies. For
Cloudflare in front of Coolify, include both proxy layers in the trusted chain
only if that reflects the server’s actual routing.

## Upgrade an existing email-account installation

The service migrates existing email-account schemas on startup. Back up the persistent data directory before deployment. Both `auth.sqlite` and `hosted.sqlite3` are required. Migrations preserve accounts, sessions, device credentials, delivery evidence and invitation tokens. Permissions are person-level; a block on any live printer wins when permissions are combined. Unattempted deliveries covered by such a block are cancelled.

An account with exactly one enabled printer receives there automatically. Accounts with several enabled printers choose one under **Settings → Receive posts → My receiving printer**. Changing it affects only future posts. Do not reset the email-account data directory for this upgrade.

## Move from Pocket ID: start fresh

This installation deliberately starts fresh, as agreed. Existing accounts,
printers, connections and queued jobs are not migrated.

1. Keep the existing volume mounted at `/var/lib/warmpost`. Set
   `WARMPOST_DATA=/var/lib/warmpost/email-accounts-v1`. This uses a new directory
   **inside** that volume; renaming or deleting the volume is unnecessary.
   No migration or backup of the disposable test installation is required.
2. Add the authentication and Resend runtime variables above. Remove obsolete
   `WARMPOST_OIDC_ISSUER`, `WARMPOST_OIDC_CLIENT_ID` and
   `WARMPOST_OIDC_CLIENT_SECRET` from Warmpost’s application variables.
3. Deploy the Better Auth revision and verify the image healthcheck.
4. Open Warmpost, enter an email, enter the received code and add your name.
5. Set up each printer in Settings using its receiver setup card, or use advanced USB provisioning when needed. Old
   printer credentials and invitation links belong to the previous installation
   and cannot be reused. See [receiver setup](../receiver/README.md).
6. Create a fresh invitation and test it with a second email address. Signing in
   must preserve the invitation; only **Connect and write a post** grants sending access.

Warmpost no longer depends on `id.jobi.is`. You can stop its separate Pocket ID
service after verifying the new sign-in flow, or use it for other applications.
Do not redirect its authentication URLs into Warmpost.

## Sessions and storage

Better Auth stores verified identities, encrypted OTPs and sessions in `auth.sqlite`.
The Rust service stores account mappings, printers, connections and deliveries in
`hosted.sqlite3`. They share the selected persistent data directory but remain
separate databases. Both are required when restoring the application.

The browser receives an HttpOnly authentication cookie. The Rust service checks
Better Auth’s database-backed session on each authenticated request and maps the
stable user ID to the Warmpost account. The email address is not an account key.
Mutations require Warmpost’s same-origin and session-bound CSRF checks. Sign-out
revokes the Better Auth session; there is no separate Pocket ID session to end.
If authentication is unavailable, protected requests fail closed.

Codes expire five minutes after the latest send request and cannot be reused after sign-in. Resending an unused, valid code sends the same code again, so a delayed email or failed resend does not invalidate the code already received. New users are created only
when a valid sign-in code is consumed. The name step completes their profile.
There is no password, passkey requirement, separate verification link, or
cross-site sign-in page.

## Deployment acceptance checks

1. Verify public HTTPS, health, signup, returning sign-in, email delivery, expired
   and incorrect codes, reload during code entry, and sign-out. Verify an
   invitation survives signup and still requires explicit acceptance.
2. Use two ordinary accounts. Confirm only the owner can manage a printer, invite
   acceptance grants one-way sending, and neither account can read the other’s
   private preview or other recipients.
3. Send to several connections with one receiver offline. Verify independent
   outcomes and an unchanged audience when retrying the same submission. Add
   another connection afterwards; it must not receive that earlier post.
4. Pause a printer and set allowed hours. Queue work, resume during allowed hours
   and verify paper. Revoke a sender before authorisation and confirm waiting work
   is cancelled. Output already authorised cannot be recalled.
5. Replace a hardware credential. Confirm old credentials fail, connections and
   settings remain, and uncertain work is held for inspection. Delete a printer
   and check that its token fails while person-level invitations and connections remain. Choose another receiving printer and confirm new posts arrive there.
6. Redeploy with the same data directory and check accounts, sessions, connections
   and settings persist. Verify expired waiting deliveries do not print.

**Sent to printer** records a Bluetooth transfer, not visual proof of paper.
Physical output, real email delivery and Coolify routing must be checked on the
actual deployment. The isolated prototype’s local test inbox is excluded from
the production image and is never exposed by the production authentication service.

## Receiver notification streaming

`GET /api/device/events` is an authenticated SSE endpoint for receivers. Keep
response buffering and caching disabled on this route through every proxy.
The application sends `Cache-Control: no-cache, no-store, no-transform` and
`X-Accel-Buffering: no`, an initial comment to flush headers, and idle comment
heartbeats every 20 seconds. The Node proxy streams the response and retains
its 30-second upstream inactivity timeout; ingress timeouts must leave room
for those heartbeats. Verify the complete public HTTPS path after deployment,
including Cloudflare if enabled: headers and the initial comment must arrive
promptly, and subsequent comments must arrive incrementally.

Deploy the server before flashing receivers where practical. Existing
protocol-2 receivers can continue using the claim endpoint. New firmware
falls back to timed claim retries when streaming is unavailable, and performs
five-minute reconciliation even on a healthy stream. No database migration or
additional broker is required. Check a post sent during an idle connection,
server restart, credential rotation and a queued post becoming eligible at
its allowed printing time.

## Backups and rollback

Stop writes before taking a complete SQLite volume snapshot, including sidecar
files. Back up the data directory and both runtime secrets privately. Restore the
authentication and application databases together. Do not replace a live queue
with an old snapshot while receivers are connected: it can resurrect previously
printed work. Disconnect receivers, review outcomes and cancel any restored work
that may already have printed before reconnecting.
