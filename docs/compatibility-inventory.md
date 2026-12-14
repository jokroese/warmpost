# Compatibility inventory

This inventory records source consumers as of the Home and Settings work. It is not an inventory of deployed receivers or saved browser links. Removal requires that operational check.

| Surface | Current source consumer | Decision |
| --- | --- | --- |
| Receiver pairing (`/api/device/pair`, claim link) | Current receiver firmware and account UI | Supported setup path. |
| v5 receiver setup (`/api/receiver-setups`, `/api/device/setup`) | Backend tests and possible older deployed firmware; no current browser consumer found | Retain until installed firmware versions and upgrade path are verified. |
| Legacy `/api/auth/login`, `/signup`, `/email`, `/account`, `/callback` redirects | Backend and proxy tests; possible old bookmarks or clients | Retain until access logs or a bounded deprecation period establish their use. |
| USB provisioning and printer credential rotation | Receiver provisioning command, advanced account UI and recovery documentation | Retain for receiver replacement, including loss of the old receiver. |
| `prototypes/better-auth` | Local demonstration command and README | Keep as an isolated development example; remove its production-facing promotion when current account documentation is updated. |

The candidate firmware workflow already builds on changes to receiver sources, the OTA build tooling and its workflow file. It reads `WARMPOST_FIRMWARE_PUBLIC_KEY` when set, otherwise the checked-in `receiver/firmware-public-key.hex`. The repository currently lists no Actions variables, so the checked-in key is the observed path. The latest main-branch candidate workflow completed successfully on 14 December 2026. A new receiver change needs its own passing candidate run before release.

The receiver service host is compiled into firmware. A self-hosted operator must build with `WARMPOST_SETUP_HOST` set to their HTTPS host and use a matching web service. Changing the host after a receiver is provisioned requires a firmware update or reprovisioning; this remains a deployment constraint rather than a browser setting.
