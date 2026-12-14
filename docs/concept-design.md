# Warmpost concept design

Warmpost lets connected people send text and images that print automatically. Each post goes to selected connections or all eligible connections.

## Accounts and printer ownership

Accounts are open; invitations establish who may send to each person. Better Auth manages email-code signup and sign-in inside Warmpost. Verifying a code confirms the email address and starts a session; new users then add their name. Warmpost identifies accounts by the authentication service’s stable user ID, never by email address.

The lasting recipient is a person, identified by their account. A printer belongs to one account. Each person may choose one receiving printer, or none. Changing this selection routes new posts without changing connections; earlier deliveries remain fixed to their original printer. Deleting a printer revokes its device credential, cancels unattempted work and clears its receiving selection, but preserves the person’s invitations and connections. Rotating a credential replaces hardware while preserving the printer’s settings and safe queue.

## 1. Connection

### Purpose

Establish which accounts may send to a particular person through an invitation.

### Operational principle

A person shares an invitation through another channel. Another person signs in and explicitly accepts. That account may then send to the inviting person. The recipient controls who may send to them.

### State

- Pending invitations, including expiry and acceptance.
- Established connections.
- Directional receiving permissions.

### Actions

Create invitation, accept, cancel invitation, stop receiving, allow receiving again, inspect connections.

### Rules

- Accepting an invitation grants only the accepting account permission to send to the inviting person.
- A reciprocal connection requires a separate invitation to the other person.
- A person may stop receiving from an account and later allow it again. Accepting an old invitation cannot restore revoked permission.
- Knowing someone’s identity does not grant sending permission.
- Connections originate through shared links or QR codes. Neither person needs to own a printer to connect.
- A person with no receiving printer stays connected but cannot receive new posts.
- Invitations are single-use and expire after seven days.

## 2. Sending

### Purpose

Deliver an authored post to an explicitly chosen audience.

### Operational principle

An author composes a post and selects recipients on Home. A local print preview updates automatically; Send uses the current rendered raster. Each recipient gets an independent delivery, including when temporarily unavailable.

### Parameters

Author, recipient and content.

### State

- Composed content.
- Submitted posts and their recipient sets.
- Pending deliveries and delivery outcomes.

### Actions

Compose, select audience, render preview, send, accept delivery, expire undelivered content.

### Rules

- A post contains text, images or drawings.
- "Selected connections" and "All connections" use the same sending operation.
- “All connections” selects everyone currently permitting posts from the author who has a receiving printer.
- The eligible audience and each recipient’s receiving printer are resolved atomically and fixed when Send is pressed. Later connections and printer changes do not affect earlier posts.
- Each person receives one delivery, even if they own several printers. Explicit hardware selection is reserved for the author’s own test prints.
- An offline, disabled or paused receiving printer can still queue posts. A missing receiving printer cannot.
- Recipients receive separate copies and cannot see the other recipients.
- Selecting several people creates no persistent group.
- Delivery outcomes are independent for each recipient.
- Successful submission does not imply immediate or completed printing.
- A post cannot be recalled from paper.
- An unresolved submission is retried with the same audience and idempotency key; a new draft cannot silently replace it.

There is no broadcast classification. Selecting everyone individually has the same meaning as choosing "All connections".

## 3. Automatic Printing

### Purpose

Turn received content into physical copies without requiring routine attention.

### Operational principle

Content arrives and waits. When the printer is ready and receiving conditions permit it, it prints automatically. Temporary unavailability does not require the recipient to approve individual posts.

### Parameters

Content, source and device.

### State

- Pending print jobs and their expiry.
- Printer availability, attempts and outcomes.
- Printing schedule.
- Per-source and total rate limits, with usage.
- Pause state and unresolved problems.

### Actions

Queue, configure, pause, resume, attempt printing, record outcome, cancel, expire, resolve a problem.

### Rules

- Defaults apply immediately: printing at any time, seven-day delivery expiry and no per-sender or total output limits.
- Optional limits count authorised attempts over a rolling 24 hours. Weekly hours use the printer’s named time zone, including daylight-saving changes.
- Pending prints remain subject to current permission, schedule and rate limits.
- Pausing printing preserves connections and receiving permissions.
- Rate limits govern automatic output and are distinct from running out of paper.
- Waiting posts have bounded lifetimes. Expired posts are removed from pending work.
- An ineligible post does not block unrelated eligible posts. Preserve order within each sender’s queued posts.
- Uncertain print attempts are not automatically repeated.
- Current printer problems remain visible and actionable without creating a browsable post archive.
- Minimal internal records support queuing, recovery and duplicate prevention.
- A recognised paper-out state may become retryable after a physical validation trial. An ambiguous post-authorisation error remains uncertain.

## Account departure

Deleting an account stops its future activity, cancels waiting deliveries to its printers and waiting posts it authored, removes its printable content, and revokes its invitations, permissions and receiver credentials. A durable identity tombstone prevents a partly completed deletion from recreating the application account. Content-free delivery outcomes may remain temporarily for device reconciliation; physical output already authorised cannot be recalled.

## Composition

Warmpost coordinates the concepts without making them intrinsic dependencies of one another.

| Event                        | Application behaviour                                                                                |
| ---------------------------- | ---------------------------------------------------------------------------------------------------- |
| Invitation accepted          | Grant the accepting account permission to send to the inviting person.                            |
| Audience picker opened       | Offer connections currently permitting posts from the author.                                        |
| Send pressed                 | Resolve and freeze the eligible people and their receiving printers; create independent deliveries.                        |
| Delivery accepted            | Queue content for automatic printing with an expiry.                                                 |
| Printing conditions change   | Reconsider pending jobs against permission, schedule, readiness and rate limits.                     |
| A job becomes eligible       | Attempt printing without requiring recipient approval.                                               |
| Receiving permission revoked | Stop new deliveries and cancel affected pending prints before the final printing authorisation. |
| Receiver reconnects          | Refresh permissions before resuming queued printing.                                                 |
| A job expires                | Remove it from pending work.                                                                         |
| Print outcome is uncertain   | Hold it from automatic retry and expose a current problem.                                           |
| Settings changed             | Apply the new rules to pending and future printing.                                                  |

Permission belongs to Connection. Scheduling, rate limits and device readiness belong to Automatic Printing. Their composition determines whether a queued post may print.
