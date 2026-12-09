# Security Policy

## Trust Model

`linkedin-live-broadcaster` is designed strictly as a **single-user local loopback tool** (`127.0.0.1:8765`).

- Never expose port `8765` to a LAN, reverse proxy, or public network.
- Never commit `.linkedin_client_id`, `.linkedin_client_secret`, `.linkedin_tokens.json`, or `.env` files.
- Treat the active RTMPS stream key as a live broadcast credential—do not share screenshots, screen recordings, or logs containing it.

## Built-in Safeguards

- Loopback-only TCP listener (`127.0.0.1:8765`).
- Per-session CSRF token validation and `Origin` checks on all state-mutating `POST` routes.
- CSPRNG single-use OAuth `state` nonces with constant-time comparison.
- Strict HTML escaping on all dynamic output plus `Content-Security-Policy`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, and `Cache-Control: no-store`.
- Owner-only (`0600`) atomic writes for `.linkedin_tokens.json` on Unix and redacted `Debug` output for secrets and stream keys.

## Reporting a Vulnerability

Please open a private security advisory in GitHub (**Security → Advisories → Report a vulnerability**) rather than a public issue.
