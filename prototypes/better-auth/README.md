# Better Auth sign-in prototype

An isolated trial of Warmpost’s email-code journey. This uses Better Auth 1.7.30,
its official Svelte client and its Email OTP plugin. Codes, verified identities,
sessions and sign-out are real. The printer and invitations are test fixtures;
there is no printing and no connection to the deployed Warmpost database.

## Run

From the `social-behaviour` worktree:

```sh
mise run auth-prototype
```

Open <http://localhost:8788>. Use `localhost`, not `127.0.0.1`: the server checks
its exact origin. Node 24.15 or later in the Node 24 line is required for its
built-in SQLite adapter. The repository’s mise configuration selects Node 24.

## Try the three journeys

1. **Signup:** enter a test address such as `alex@example.test`, then choose
   **Open test inbox** and copy the newest code. Enter it in Warmpost, then add
   your name. There is no separate signup form or email-verification step.
2. **Returning sign-in:** sign out and enter the same email address. Request a
   fresh code. You should arrive at your connections without entering your name
   again. Reloading while signed in should retain your session.
3. **Printer invitation:** sign out, then choose **Try a new printer invitation**
   in the prototype controls. Sign in with an existing or new test address.
   Bob’s invitation should stay visible through the code and name steps. Choose
   **Accept invitation** explicitly to add the kitchen printer. Opening a link or
   signing in must not accept it. You can generate another test invitation to
   repeat this journey.

Also try an incorrect code, reloading the code screen, changing the email
address, and resending a code. Codes expire after five minutes. Better Auth
limits repeated requests; wait for its cooldown before retrying.

## Local test inbox

No mail is sent and no Resend credentials are needed. The inbox at
<http://localhost:8788/inbox> shows recent codes for this prototype. It is an
intentional local testing tool, not a feature to deploy. The server binds only
to the loopback interface and rejects mismatched hosts and cross-origin requests.
Do not publish it through a proxy or tunnel. Use invented email addresses.

The local inbox is held in memory; restarting clears messages. Accounts,
connections, invitations and the signing secret live in the ignored `.data/`
directory beside the server. Outstanding invitations expire after seven days.
Each invitation is single-use, with repeat acceptance by the same account
remaining harmless. **Try a new printer invitation** creates a fresh link.

## Checks

```sh
mise exec -- pnpm --dir prototypes/better-auth test
mise exec -- pnpm --dir prototypes/better-auth run check
mise exec -- pnpm --dir prototypes/better-auth run build
```

The integration tests exercise the real Better Auth HTTP handlers, including
wrong and consumed codes, returning identities, session revocation, explicit
invitation acceptance, account isolation, origin checks and rate limiting.

## Boundaries of this trial

This does not replace Pocket ID, migrate accounts, or prove the eventual Rust
integration. After the flow is accepted, the next stage is connecting real email
delivery, validating sessions from Axum through a supported Better Auth interface,
and preserving existing account/printer ownership during migration. The existing
Warmpost deployment and its credentials are untouched.

The prototype runs Better Auth’s schema migrations at startup against its own
SQLite database. Production upgrades need an explicit migration and backup process.

References: [Email OTP](https://better-auth.com/docs/plugins/email-otp),
[Svelte client](https://better-auth.com/docs/concepts/client),
[SQLite](https://better-auth.com/docs/adapters/sqlite),
[session management](https://better-auth.com/docs/concepts/session-management).
