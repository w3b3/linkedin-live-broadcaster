use crate::config::SecretString;
use serde::{Deserialize, Serialize};
use std::fmt;
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TargetMode {
    Member,
    Organization,
}

impl TargetMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "member" => Some(Self::Member),
            "organization" => Some(Self::Organization),
            _ => None,
        }
    }

    pub fn scopes(self) -> &'static str {
        match self {
            Self::Member => "r_liteprofile r_member_live w_member_live",
            Self::Organization => "r_organization_admin r_organization_live w_organization_live",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Member => "Personal profile",
            Self::Organization => "Company Page",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BroadcastRegion {
    SouthAmerica,
    WestUs,
    WestEurope,
}

impl BroadcastRegion {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "SOUTH_AMERICA" => Some(Self::SouthAmerica),
            "WEST_US" => Some(Self::WestUs),
            "WEST_EUROPE" => Some(Self::WestEurope),
            _ => None,
        }
    }

    pub fn as_api_str(self) -> &'static str {
        match self {
            Self::SouthAmerica => "SOUTH_AMERICA",
            Self::WestUs => "WEST_US",
            Self::WestEurope => "WEST_EUROPE",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    pub urn: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestEndpoint {
    server: String,
    stream_key: SecretString,
}

impl IngestEndpoint {
    /// Splits a LinkedIn RTMPS ingest URL into the OBS Custom Server base URL
    /// and the Stream Key (including any query parameters attached to the key).
    pub fn parse(rtmps_url: &str) -> Result<Self, DomainError> {
        let parsed = Url::parse(rtmps_url).map_err(|_| DomainError::InvalidIngestUrl)?;
        if parsed.scheme() != "rtmps" || parsed.host_str().is_none() {
            return Err(DomainError::InvalidIngestUrl);
        }

        let path = parsed.path();
        let trimmed = path.strip_prefix('/').unwrap_or(path);
        let (app_path, raw_key) = trimmed
            .rsplit_once('/')
            .ok_or(DomainError::InvalidIngestUrl)?;

        if app_path.is_empty() || raw_key.is_empty() {
            return Err(DomainError::InvalidIngestUrl);
        }

        let mut server_url = parsed.clone();
        server_url.set_query(None);
        server_url.set_fragment(None);
        server_url.set_path(&format!("/{app_path}"));

        let raw_stream_key = match parsed.query() {
            Some(query) if !query.is_empty() => format!("{raw_key}?{query}"),
            _ => raw_key.to_string(),
        };
        let stream_key = SecretString::new(raw_stream_key).ok_or(DomainError::InvalidIngestUrl)?;

        Ok(Self {
            server: server_url.to_string(),
            stream_key,
        })
    }

    pub fn server(&self) -> &str {
        &self.server
    }

    pub fn stream_key(&self) -> &str {
        self.stream_key.expose()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BroadcastEvent {
    pub asset: String,
    pub ingest: IngestEndpoint,
    pub published: bool,
    pub ending: bool,
}

#[derive(Debug, Clone)]
struct PendingOAuth {
    mode: TargetMode,
    state: SecretString,
}

#[derive(Debug, Clone)]
pub struct AuthSession {
    pub mode: TargetMode,
    pub token: SecretString,
    pub owner: Option<Owner>,
    pub available_orgs: Vec<Owner>,
    pub active_event: Option<BroadcastEvent>,
}

#[derive(Debug, Default)]
pub struct SessionState {
    pending_oauth: Option<PendingOAuth>,
    auth: Option<AuthSession>,
}

impl SessionState {
    pub fn restore(mode: TargetMode, token: SecretString, owner: Option<Owner>) -> Self {
        Self {
            pending_oauth: None,
            auth: Some(AuthSession {
                mode,
                token,
                owner,
                available_orgs: Vec::new(),
                active_event: None,
            }),
        }
    }

    pub fn auth(&self) -> Option<&AuthSession> {
        self.auth.as_ref()
    }

    pub fn begin_oauth(&mut self, mode: TargetMode) -> Result<String, DomainError> {
        let raw_state = random_hex(32)?;
        let state = SecretString::new(&raw_state).ok_or(DomainError::EntropyFailure)?;
        self.pending_oauth = Some(PendingOAuth { mode, state });
        Ok(raw_state)
    }

    /// Validates and consumes the pending OAuth state nonce (single-use).
    pub fn consume_oauth_state(
        &mut self,
        received_state: Option<&str>,
    ) -> Result<TargetMode, DomainError> {
        let pending = self
            .pending_oauth
            .take()
            .ok_or(DomainError::OAuthStateMismatch)?;
        let received = received_state.ok_or(DomainError::OAuthStateMismatch)?;

        if received.is_empty()
            || !constant_time_eq(pending.state.expose().as_bytes(), received.as_bytes())
        {
            return Err(DomainError::OAuthStateMismatch);
        }

        Ok(pending.mode)
    }

    pub fn set_authenticated(
        &mut self,
        mode: TargetMode,
        token: SecretString,
        owner: Option<Owner>,
    ) {
        self.auth = Some(AuthSession {
            mode,
            token,
            owner,
            available_orgs: Vec::new(),
            active_event: None,
        });
    }

    pub fn token(&self) -> Result<SecretString, DomainError> {
        self.auth
            .as_ref()
            .map(|a| a.token.clone())
            .ok_or(DomainError::NotAuthenticated)
    }

    pub fn set_available_orgs(&mut self, orgs: Vec<Owner>) -> Result<(), DomainError> {
        let auth = self.auth.as_mut().ok_or(DomainError::NotAuthenticated)?;
        auth.available_orgs = orgs;
        Ok(())
    }

    /// Validates that `urn` is in `available_orgs` without mutating state yet,
    /// returning `(mode, token, owner)` so callers can persist before committing.
    pub fn resolve_org_selection(
        &self,
        urn: &str,
    ) -> Result<(TargetMode, SecretString, Owner), DomainError> {
        let auth = self.auth.as_ref().ok_or(DomainError::NotAuthenticated)?;
        let chosen = auth
            .available_orgs
            .iter()
            .find(|o| o.urn == urn)
            .cloned()
            .ok_or(DomainError::InvalidOwnerSelection)?;
        Ok((auth.mode, auth.token.clone(), chosen))
    }

    pub fn commit_org_selection(&mut self, owner: Owner) -> Result<(), DomainError> {
        let auth = self.auth.as_mut().ok_or(DomainError::NotAuthenticated)?;
        auth.owner = Some(owner);
        auth.active_event = None;
        Ok(())
    }

    pub fn owner_and_token(&self) -> Result<(Owner, SecretString), DomainError> {
        let auth = self.auth.as_ref().ok_or(DomainError::NotAuthenticated)?;
        let owner = auth.owner.clone().ok_or(DomainError::OwnerNotSelected)?;
        Ok((owner, auth.token.clone()))
    }

    pub fn set_active_event(&mut self, event: BroadcastEvent) -> Result<(), DomainError> {
        let auth = self.auth.as_mut().ok_or(DomainError::NotAuthenticated)?;
        auth.active_event = Some(event);
        Ok(())
    }

    pub fn publish_context(&self) -> Result<(String, Owner, SecretString), DomainError> {
        let auth = self.auth.as_ref().ok_or(DomainError::NotAuthenticated)?;
        let owner = auth.owner.clone().ok_or(DomainError::OwnerNotSelected)?;
        let event = auth
            .active_event
            .as_ref()
            .ok_or(DomainError::NoActiveEvent)?;
        if event.ending {
            return Err(DomainError::EventAlreadyEnding);
        }
        Ok((event.asset.clone(), owner, auth.token.clone()))
    }

    pub fn mark_published(&mut self, asset: &str) {
        if let Some(auth) = self.auth.as_mut() {
            if let Some(event) = auth.active_event.as_mut() {
                if event.asset == asset {
                    event.published = true;
                }
            }
        }
    }

    /// Marks the active event as ending and returns `(asset_urn, token)`.
    /// Rejects duplicate concurrent end requests with `EventAlreadyEnding`.
    pub fn begin_end_event(&mut self) -> Result<(String, SecretString), DomainError> {
        let auth = self.auth.as_mut().ok_or(DomainError::NotAuthenticated)?;
        let event = auth
            .active_event
            .as_mut()
            .ok_or(DomainError::NoActiveEvent)?;
        if event.ending {
            return Err(DomainError::EventAlreadyEnding);
        }
        event.ending = true;
        Ok((event.asset.clone(), auth.token.clone()))
    }

    pub fn finish_end_event(&mut self, asset: &str) {
        if let Some(auth) = self.auth.as_mut() {
            if auth.active_event.as_ref().is_some_and(|e| e.asset == asset) {
                auth.active_event = None;
            }
        }
    }

    pub fn abort_end_event(&mut self, asset: &str) {
        if let Some(auth) = self.auth.as_mut() {
            if let Some(event) = auth.active_event.as_mut() {
                if event.asset == asset {
                    event.ending = false;
                }
            }
        }
    }

    pub fn disconnect(&mut self) {
        self.pending_oauth = None;
        self.auth = None;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomainError {
    InvalidIngestUrl,
    OAuthStateMismatch,
    NotAuthenticated,
    OwnerNotSelected,
    InvalidOwnerSelection,
    NoActiveEvent,
    EventAlreadyEnding,
    EntropyFailure,
}

impl fmt::Display for DomainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIngestUrl => write!(f, "LinkedIn did not return a valid RTMPS ingest URL"),
            Self::OAuthStateMismatch => write!(f, "OAuth state mismatch; restart connection"),
            Self::NotAuthenticated => write!(f, "Connect LinkedIn first"),
            Self::OwnerNotSelected => write!(f, "Choose a broadcast target first"),
            Self::InvalidOwnerSelection => {
                write!(
                    f,
                    "Selected Page is not in your authorized organization list"
                )
            }
            Self::NoActiveEvent => write!(f, "No active live event"),
            Self::EventAlreadyEnding => write!(f, "Event end is already in progress"),
            Self::EntropyFailure => write!(f, "System random generator failed"),
        }
    }
}

impl std::error::Error for DomainError {}

pub fn random_hex(num_bytes: usize) -> Result<String, DomainError> {
    let mut bytes = vec![0u8; num_bytes];
    getrandom::fill(&mut bytes).map_err(|_| DomainError::EntropyFailure)?;
    let mut out = String::with_capacity(num_bytes * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_rtmps_url_into_obs_server_and_stream_key() {
        let ep = IngestEndpoint::parse(
            "rtmps://12345.global-contribute.live-video.net:443/app/sk_us-west-2_secret123",
        )
        .expect("valid RTMPS URL should parse");

        assert_eq!(
            ep.server(),
            "rtmps://12345.global-contribute.live-video.net:443/app"
        );
        assert_eq!(ep.stream_key(), "sk_us-west-2_secret123");
    }

    #[test]
    fn preserves_query_string_on_rtmps_stream_key() {
        let ep = IngestEndpoint::parse("rtmps://ingest.example.com:443/live/stream_key?auth=tok")
            .expect("valid RTMPS URL with query should parse");

        assert_eq!(ep.server(), "rtmps://ingest.example.com:443/live");
        assert_eq!(ep.stream_key(), "stream_key?auth=tok");
    }

    #[test]
    fn rejects_non_rtmps_or_incomplete_ingest_urls() {
        for bad in [
            "http://example.com/app/key",
            "rtmp://example.com/app/key",
            "rtmps://example.com/",
            "rtmps://example.com/app/",
            "rtmps://example.com/only_one_segment",
            "not a url",
        ] {
            assert_eq!(
                IngestEndpoint::parse(bad),
                Err(DomainError::InvalidIngestUrl),
                "expected {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn debug_redacts_stream_key() {
        let ep = IngestEndpoint::parse("rtmps://ingest.example.com:443/app/super_secret_key")
            .expect("valid RTMPS URL");
        let rendered = format!("{ep:?}");
        assert!(rendered.contains("rtmps://ingest.example.com:443/app"));
        assert!(rendered.contains("[REDACTED]"));
        assert!(!rendered.contains("super_secret_key"));
    }

    #[test]
    fn target_mode_scopes_stay_separated() {
        assert_eq!(TargetMode::parse("member"), Some(TargetMode::Member));
        assert_eq!(
            TargetMode::parse("organization"),
            Some(TargetMode::Organization)
        );
        assert_eq!(TargetMode::parse("both"), None);

        assert!(TargetMode::Member.scopes().contains("w_member_live"));
        assert!(!TargetMode::Member.scopes().contains("organization"));
        assert!(
            TargetMode::Organization
                .scopes()
                .contains("w_organization_live")
        );
        assert!(!TargetMode::Organization.scopes().contains("member"));
    }

    #[test]
    fn random_hex_generates_unique_expected_length_tokens() {
        let a = random_hex(32).expect("csprng should succeed");
        let b = random_hex(32).expect("csprng should succeed");
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn constant_time_eq_handles_equal_unequal_and_different_lengths() {
        assert!(constant_time_eq(b"abcdef", b"abcdef"));
        assert!(!constant_time_eq(b"abcdef", b"abcdeg"));
        assert!(!constant_time_eq(b"abcdef", b"abcde"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn oauth_state_is_single_use_and_rejects_missing_state() {
        let mut session = SessionState::default();
        assert_eq!(
            session.consume_oauth_state(None),
            Err(DomainError::OAuthStateMismatch)
        );

        let nonce = session.begin_oauth(TargetMode::Organization).unwrap();
        assert_eq!(
            session.consume_oauth_state(Some(&nonce)),
            Ok(TargetMode::Organization)
        );
        // Replay with the same nonce must fail.
        assert_eq!(
            session.consume_oauth_state(Some(&nonce)),
            Err(DomainError::OAuthStateMismatch)
        );
    }

    #[test]
    fn select_org_only_accepts_authorized_orgs_and_guards_publish_and_end() {
        let mut session = SessionState::default();
        let token = SecretString::new("tok_123").unwrap();
        session.set_authenticated(TargetMode::Organization, token, None);
        session
            .set_available_orgs(vec![Owner {
                urn: "urn:li:organization:42".into(),
                name: "Acme Corp".into(),
            }])
            .unwrap();

        assert_eq!(
            session.resolve_org_selection("urn:li:organization:999"),
            Err(DomainError::InvalidOwnerSelection)
        );
        let (_, _, chosen) = session
            .resolve_org_selection("urn:li:organization:42")
            .unwrap();
        assert_eq!(chosen.name, "Acme Corp");
        session.commit_org_selection(chosen).unwrap();

        let ingest = IngestEndpoint::parse("rtmps://ingest.example.com:443/app/key123").unwrap();
        session
            .set_active_event(BroadcastEvent {
                asset: "urn:li:digitalmediaAsset:1".into(),
                ingest,
                published: false,
                ending: false,
            })
            .unwrap();

        // Wrong asset URN must not mark current event published.
        session.mark_published("urn:li:digitalmediaAsset:stale");
        assert!(
            !session
                .auth()
                .unwrap()
                .active_event
                .as_ref()
                .unwrap()
                .published
        );

        let (asset, _) = session.begin_end_event().unwrap();
        assert_eq!(asset, "urn:li:digitalmediaAsset:1");
        assert_eq!(
            session.publish_context(),
            Err(DomainError::EventAlreadyEnding)
        );
        assert_eq!(
            session.begin_end_event(),
            Err(DomainError::EventAlreadyEnding)
        );

        session.abort_end_event(&asset);
        assert!(session.begin_end_event().is_ok());
        session.finish_end_event(&asset);
        assert_eq!(session.begin_end_event(), Err(DomainError::NoActiveEvent));
    }
}
