# Security

Dev Hub runs coding agents on your machine. With `"lan": true` its page listens on your local network,
and the passcode is the only thing guarding it, so a bypass there is serious. So is anything that lets a
page read files outside a registered project (`/api/text`, `/api/file`) or reach the desktop-only
loopback key.

**Please do not open a public issue for a vulnerability.** Report it privately through
[GitHub security advisories](https://github.com/TyronNA/devhub-app/security/advisories/new).
Include the Dev Hub version, the steps to reproduce, and what an attacker gains.

Only the latest release is supported.
