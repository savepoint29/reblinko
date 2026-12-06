# Security Policy

## Reporting a Vulnerability

If you discover a security vulnerability in **Reblinko**, please **do not** open a public GitHub issue.

Instead, report it privately via [GitHub Security Advisories](https://github.com/savepoint29/reblinko/security/advisories/new) on this repository. Include:

- A clear description of the issue and affected component(s) or endpoints
- Minimal reproduction steps or proof-of-concept request/payload
- Potential impact and any suggested remediation

We aim to acknowledge reports within 72 hours and coordinate a fix before public disclosure.

---

## Security Architecture & Deployment Hardening

Reblinko includes the following built-in protections; operators should follow the deployment guidance below when exposing an instance to the internet:

1. **First-Run Setup Lock**
   - `POST /api/v2/setup/initialize` creates the initial superadmin account and is permanently disabled as soon as any account exists.
   - `compose.yaml` and `compose.sqlite.yaml` bind to `127.0.0.1:3000` by default. Complete setup before exposing the service behind a reverse proxy (`BLINKO_HOST=0.0.0.0`).
2. **Authentication & Two-Factor Authentication (2FA)**
   - Local passwords use PBKDF2-HMAC-SHA256 with per-account salts; session tokens are bound to `authVersion` so password resets and 2FA changes immediately invalidate older sessions.
   - TOTP 2FA implements RFC 6238 SHA-1 with 5-minute single-use login challenges, max 5 attempts per challenge, monotonic `twoFactorLastStep` anti-replay across login and disable flows, and per-IP rate limiting (60 requests / 5 minutes).
   - **Reverse Proxy Guidance**: By default, `X-Forwarded-For` and `X-Real-IP` headers are ignored and the direct TCP peer IP is used for 2FA rate limiting. If deployed behind a reverse proxy (Nginx, Caddy, Traefik, Cloudflare Tunnel), explicitly configure `BLINKO_TRUSTED_PROXIES` with the proxy IP(s) or CIDR(s) so client IPs are parsed right-to-left from `X-Forwarded-For` without trusting client-spoofed headers.
3. **Attachment & Active-Content Isolation**
   - Attachment endpoints (`/api/v2/resources/*/content`, public share attachments, and legacy `/api/file/*`) send `X-Content-Type-Options: nosniff`, `Content-Security-Policy: sandbox`, and force `Content-Disposition: attachment` for active MIME types (`text/html`, `image/svg+xml`, XML, JavaScript, Flash, MHTML, `*+xml`), including on `304 Not Modified` revalidation responses.
   - Mermaid diagrams render with `securityLevel: 'strict'` and `startOnLoad: false`.
4. **Plugin System & Themes**
   - Plugin System v1 executes only audited built-in extensions with explicit declared permissions (`PluginHost`). Arbitrary remote JavaScript loading (`SystemJS`) has been removed.
   - Custom themes are strictly declarative JSON mappings over an allowlisted set of CSS custom properties; `url()`, `@import`, raw CSS blocks, and malformed color functions are rejected.
5. **External Integrations (AI, OAuth, MCP, S3)**
   - Remote MCP server origins are denied by default unless explicitly listed in `BLINKO_MCP_ALLOWED_ORIGINS`.
   - OAuth/OIDC requires an explicit `BLINKO_PUBLIC_URL` (never inferred from `Host` or forwarded headers) and blocks private-network issuer resolution unless explicitly listed in `BLINKO_OAUTH_PRIVATE_ISSUERS`.
   - Always terminate TLS at your reverse proxy or edge load balancer in production.
