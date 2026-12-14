# Warmpost user flow

The lasting recipient is a person. Owning a printer is optional for sending and connecting.

```mermaid
flowchart TD
    Account["Create an account or sign in<br/>Verified email code; new users add a name"]
    Account --> Compose["Home: write a post to visible recipients<br/>Automatic local print preview"]
    Setup["Join receiver Wi-Fi<br/>Choose home Wi-Fi and printer"] --> Continue["Reconnect phone to home Wi-Fi<br/>Continue in Warmpost"]
    Continue --> Account
    Account --> Link["Settings: name and link the receiver"]
    Link --> Test["Send a test to your own printer<br/>Check the paper"]
    Test --> Receiving["Choose your receiving printer"]
    Account --> Invite["Settings: share a private invitation link or QR"]
    Invite --> Accept["Friend signs in and explicitly connects"]
    Accept --> Selected["Composer with you selected as recipient"]
    Selected --> Compose
    Compose --> Audience["Select people or All connections"]
    Audience --> Send["Send: freeze people and their receiving printers"]
    Receiving --> Send
    Send --> Queue["Independent deliveries wait for printing conditions"]
    Queue --> Paper["Paper arrives"]
    Receiving --> Switch["Change receiving printer for future posts"]
    Switch --> Preserve["Connections remain; earlier posts keep their original printer"]
```

Invitations grant one-way sending permission, expire after seven days and can be accepted once. They grant no management access. Each person can block or allow senders from **Receive posts**.

Without a receiving printer, a person remains connected but cannot receive new posts. **All connections** excludes them. Offline, disabled or paused printers still accept queued deliveries, which expire after seven days. Home keeps the editable message, recipients, image and “From” name while moving to Settings and back. Full delivery logs and printer problems are in Settings.

Changing the receiving printer does not move existing deliveries. Deleting a printer cancels its unattempted deliveries and clears its receiving selection, while invitations and connections remain. Authorised and uncertain attempts retain their existing recovery rules.

Deleting an account cancels its waiting outgoing posts and removes their content, stops new deliveries to its printers, and revokes its sign-in identity. Already authorised physical output cannot be recalled. Paper-out retry remains disabled until the [physical investigation](paper-out-investigation.md) establishes a reliable printer signal.
