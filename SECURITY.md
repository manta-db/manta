# Security policy

## Supported versions

Security fixes are released on the latest minor version of Manta.

| Version | Supported |
|---|---|
| `0.1.x` (latest) | yes |
| older releases | no |

## Security boundary

Manta's core security guarantee is that AI coding agents and external MCP clients can only reach your databases through `manta-bridge` and its statement classifier:

- **read/write classification & policy** — every SQL, MongoDB MQL, and Redis command is classified before execution; reads run inside engine-enforced read-only guards, dangerous functions are blocked, and mutations require user approval under `approval-required` (or are rejected under `read-only`).
- **local IPC isolation** — Unix domain sockets (`0600` in a `0700` directory) on Linux/macOS and owner+SYSTEM-restricted Named Pipes (`reject_remote_clients`) on Windows, authenticated with 256-bit tokens.
- **secret handling** — database passwords and credentials live in the OS keyring; session tokens are held in memory; SSH host-key verification protects tunneled connections.
- **update verification** — release manifests (`manifest.json`) are signed with Ed25519 keys and verified alongside `SHA256SUMS.txt`.

Any bypass of statement classification, read-only enforcement, approval gating, token scoping, IPC permissions, secret redaction, or update signature verification is treated as a high-severity security issue.

## Reporting a vulnerability

**Please do not report security vulnerabilities in public GitHub issues or pull requests.**

Report vulnerabilities privately through GitHub Security Advisories:

- <https://github.com/manta-db/manta/security/advisories/new>

Please include:

- A clear description of the vulnerability and its impact.
- Affected Manta version, OS, and database engine (if applicable).
- Minimal reproduction steps or a proof-of-concept statement/payload.

We aim to acknowledge reports within 48 hours and coordinate a fix and disclosure timeline with you.
