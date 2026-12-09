# LinkedIn Live Broadcaster

Plan for a local tool to set up and manage LinkedIn Live streams, including broadcasts to the Brasileiro.ca Company Page.

## Feasibility

LinkedIn's Live Events API supports both member and organization owners. A Company Page is a supported target when the authorizing member has the required Page admin role and the Page is eligible for LinkedIn Live. Personal profile and Page access are separate, and API scopes for member and organization broadcasting cannot be combined in one OAuth authorization request.

The API currently has Development and Standard tiers. Development has limited API quotas; Standard requires LinkedIn review and a demonstration against its certification cases. Broadcaster eligibility is an additional requirement. This access approval is the main project dependency.

## Proposed first version

Build a local control panel for OAuth, target selection, event setup, and stream lifecycle. Use OBS or FFmpeg as the encoder and forward its RTMPS output to LinkedIn, rather than building video encoding into the app.

### Scope

1. **Check prerequisites**
   - Confirm the Brasileiro.ca Page is eligible for LinkedIn Live.
   - Confirm the operator is a Page Administrator and has personal-profile Live access if that target is desired.
   - Create/select a LinkedIn developer app and request Live Events API access.
2. **Connect and select a target**
   - Implement LinkedIn OAuth with least-privilege scopes.
   - Use separate authorization paths for member and organization broadcasting.
   - List available organization targets and require explicit selection before creating an event.
3. **Register a live event**
   - Register the event for the chosen Person or Organization URN.
   - Display the RTMPS ingest URL and stream key for OBS/FFmpeg.
   - Keep credentials local and redact them from logs and diagnostics.
4. **Manage the broadcast**
   - Wait for ingest to start before creating the LinkedIn post.
   - Show event/recipe status and provide an explicit end-event action.
   - Handle LinkedIn's registration and ingest timeouts with clear recovery guidance.
5. **Verify and prepare for approval**
   - Exercise the flow with Development Tier access and a low-risk test.
   - Confirm that the intended Page is the event owner and that the resulting post is visible there.
   - Capture LinkedIn's Standard Tier certification evidence before launch.

## Acceptance criteria

- The operator can authenticate for either a personal profile or an authorized Company Page using the appropriate scopes.
- The selected target is visible and confirmed before event registration.
- An event can be registered, streamed through an external RTMPS encoder, posted after ingest begins, monitored, and ended.
- Stream credentials and OAuth tokens are never written to logs or committed files.
- The setup documentation distinguishes LinkedIn broadcaster eligibility from API tier approval.

## API notes

- Live asset registration uses `liveAssetActions` with the `register` action and an owner URN (`urn:li:person:…` or `urn:li:organization:…`).
- Page owners are Organization URNs; LinkedIn requires the member to be an Organization Administrator to post on behalf of that Page.
- Prefer RTMPS when LinkedIn provides an RTMPS ingest URL.
- Create the post only after ingestion begins.

## References

- [Live Events API](https://learn.microsoft.com/en-ca/linkedin/consumer/integrations/live-video/)
- [LinkedIn Live access criteria](https://www.linkedin.com/help/billing/answer/a568503)
- [LinkedIn Live troubleshooting](https://www.linkedin.com/help/linkedin/answer/a547396)
