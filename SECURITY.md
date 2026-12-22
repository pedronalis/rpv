# Security Policy

## Supported Versions

Only the latest published release receives fixes and security updates:

- Latest release: `v0.4.0` ([releases](https://github.com/pedronalis/rpv/releases/latest))

## Reporting a Vulnerability

Please report security issues privately through GitHub Security Advisories:

https://github.com/pedronalis/rpv/security/advisories/new

Include the rpv version, operating system, GPU driver version, and steps to reproduce. Do not post proof-of-concept exploit files in public issues.

## Verifying Releases

Every release publishes `SHA256SUMS.txt` and its raw 64-byte Ed25519 signature `SHA256SUMS.txt.sig`. Verify them against the pinned public key listed in [README.md](README.md#install) before running downloaded binaries.

Because the Windows installer does not yet carry a paid Authenticode certificate, Windows SmartScreen warns on first launch. Always verify the Ed25519 signature and SHA-256 hash when downloading manually.
