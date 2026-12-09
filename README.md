# LinkedIn Live Broadcaster

A lean, local Rust control panel for setting up and managing LinkedIn Live broadcasts while **OBS** (or FFmpeg) handles video encoding over RTMPS.

```text
Browser ──► Local Rust control panel (127.0.0.1:8765) ──► LinkedIn Live API
OBS     ────────────────────────────────────────────────► LinkedIn RTMPS ingest
```

## Features

- **Separate OAuth flows** for personal profiles (`r_liteprofile r_member_live w_member_live`) and Company Pages (`r_organization_admin r_organization_live w_organization_live`).
- **Explicit target selection** from administered Company Pages before event registration.
- **OBS-ready RTMPS split**: separates the LinkedIn RTMPS URL into OBS's Custom **Server** and **Stream key** fields.
- **Safe broadcast lifecycle**: checks live recipe readiness (`AVAILABLE`) before publishing, guards against duplicate end calls, and persists the authenticated target locally across restarts.
- **Hardened local web UI**: loopback-only binding, CSRF + `Origin` validation on `POST` routes, single-use CSPRNG OAuth `state`, HTML escaping, `Cache-Control: no-store`, CSP headers, and atomic `0600` token persistence.

## Prerequisites

1. **Rust stable** (`1.85+`, edition 2024).
2. **LinkedIn Developer App** with Live Events API access and the OAuth redirect URL registered as:
   ```text
   http://127.0.0.1:8765/oauth/callback
   ```
3. **Broadcaster eligibility**: LinkedIn separates API product access (Development vs. Standard tier) from member/Page broadcaster eligibility. Both must be satisfied for live API calls to succeed.

## Quick Start

Provide your LinkedIn app credentials via environment variables (recommended) or ignored local files in the working directory:

```sh
export LINKEDIN_CLIENT_ID="your_client_id"
export LINKEDIN_CLIENT_SECRET="your_client_secret"
cargo run --release
```

Or create `.linkedin_client_id` and `.linkedin_client_secret` (one value per file; both are gitignored) and run:

```sh
cargo run --release
```

Then open `http://127.0.0.1:8765`:

1. Choose **Company Page** or **Personal profile** and click **Connect**.
2. If broadcasting to a Company Page, click **Choose an administered Page** and select the target Page.
3. Choose an ingest region and click **Register event**.
4. In OBS, open **Settings → Stream → Custom**, paste the displayed **Server** and **Stream key**, and start streaming.
   - Recommended OBS settings: H.264 / AAC, 16:9, up to 1080p / 30 fps, ~6 Mbps video, 128 kbps audio.
5. Once ingest is active, enter your LinkedIn post text and click **Publish live post**.
6. Stop streaming in OBS first, then click **End event after stopping OBS**.

## Architecture

```text
src/
├── main.rs      # Loopback server startup and graceful shutdown
├── lib.rs       # Crate root
├── config.rs    # Redacted secrets, credential loading, atomic 0600 token store
├── domain.rs    # Typed modes/regions, RTMPS URL splitting, session state machine
├── linkedin.rs  # Shared-client typed LinkedIn v2 API wrapper
└── web.rs       # Axum router, CSRF/Origin guards, security headers, escaped HTML views
```

## Development

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Limitations

- Single-user local tool; active event details stay in memory and must be re-registered after a restart.
- OAuth token refresh is not implemented yet; reconnect when a token expires.

## Security & License

See [SECURITY.md](SECURITY.md) for the local trust model and vulnerability reporting, and [LICENSE](LICENSE) (MIT).

## References

- [LinkedIn Live Events API](https://learn.microsoft.com/en-ca/linkedin/consumer/integrations/live-video/)
- [LinkedIn Live access criteria](https://www.linkedin.com/help/billing/answer/a568503)
- [LinkedIn Live troubleshooting](https://www.linkedin.com/help/linkedin/answer/a547396)
