# Warmpost user flow

```mermaid
flowchart TD
    Account["Create an account or sign in<br/>Passkey; verified-email recovery"]
    Account --> Setup["Register and provision your printer"]
    Setup --> Ready["Ready to receive automatically<br/>Any time; seven-day expiry; optional limits unset"]
    Ready --> Settings["Receiving settings<br/>Printing times, per-person and total rate limits,<br/>receiving permissions and printer settings"]

    subgraph Connections["Connect"]
        Invite["Share an invitation link or QR code"]
        Invite --> Accept["Other person signs in and explicitly accepts"]
        Accept --> Connected["Allow that account to send to this printer"]
    end

    subgraph Sending["Send a post"]
        Compose["Write, add images or draw"]
        Compose --> Audience{"Choose audience"}
        Audience --> Selected["Selected connections"]
        Audience --> All["All connections"]
        Selected --> Preview["Preview and send"]
        All --> Preview
    end

    Preview --> Waiting["Post waits in recipient's queue"]
    Waiting --> Conditions["When authorised, printer ready,<br/>permitted time and within rate limits"]
    Settings --> Conditions
    Conditions --> Print["Print automatically"]
    Print --> Paper["Paper arrives"]
```
