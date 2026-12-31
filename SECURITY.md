# Security

Please report a vulnerability in private: [Security → Report a vulnerability](https://github.com/zudl/PaperShot/security/advisories/new). Do not open an issue for it.

Say which version, app or server, and how to reproduce it. You get an answer within a week; the fix is published before the details.

Only the latest release is supported.

Most interesting: redacted content that can be recovered from a copied, saved, dragged or uploaded file; an upload that goes anywhere but to the server set; a sign-in by somebody who is not on the list of the server; files of others read, changed or deleted without their link or account.

Updates require a newer version and a signature from the key built into the app. A compromised update server can withhold releases. Verify release archives with `gh attestation verify <file> --repo zudl/PaperShot`, the macOS app, signed after the GitHub build, with `gh release verify-asset <tag> <file> --repo zudl/PaperShot`.

Known and intended: whoever has a link can open the file until it expires, unless the server says `PAPERSHOT_LINKS=signed-in`.
