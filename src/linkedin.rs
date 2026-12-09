use crate::{
    config::{Credentials, SecretString},
    domain::{BroadcastEvent, BroadcastRegion, IngestEndpoint, Owner, TargetMode},
};
use reqwest::{Client, Method, StatusCode, redirect};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{fmt, time::Duration};
use url::form_urlencoded;

pub const DEFAULT_API_BASE: &str = "https://api.linkedin.com/v2";
pub const DEFAULT_OAUTH_BASE: &str = "https://www.linkedin.com/oauth/v2";
const LIVE_VIDEO_RECIPE: &str = "urn:li:digitalmediaRecipe:feedshare-live-video";
const MAX_ERROR_MESSAGE_LEN: usize = 240;

#[derive(Debug)]
pub enum LinkedInError {
    ClientBuild(reqwest::Error),
    Network(reqwest::Error),
    ApiStatus { status: StatusCode, message: String },
    InvalidResponse(&'static str),
}

impl fmt::Display for LinkedInError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClientBuild(err) => write!(f, "Failed to initialize HTTP client: {err}"),
            Self::Network(_) => write!(f, "Could not reach LinkedIn API; check network and retry"),
            Self::ApiStatus { status, message } => {
                if message.is_empty() {
                    write!(f, "LinkedIn API returned HTTP {}", status.as_u16())
                } else {
                    write!(
                        f,
                        "LinkedIn API returned HTTP {}: {message}",
                        status.as_u16()
                    )
                }
            }
            Self::InvalidResponse(detail) => {
                write!(f, "Unexpected response from LinkedIn: {detail}")
            }
        }
    }
}

impl std::error::Error for LinkedInError {}

#[derive(Clone)]
pub struct LinkedInClient {
    http: Client,
    api_base: String,
    oauth_base: String,
}

impl LinkedInClient {
    pub fn new() -> Result<Self, LinkedInError> {
        Self::with_bases(DEFAULT_API_BASE, DEFAULT_OAUTH_BASE)
    }

    pub fn with_bases(
        api_base: impl Into<String>,
        oauth_base: impl Into<String>,
    ) -> Result<Self, LinkedInError> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .redirect(redirect::Policy::none())
            .build()
            .map_err(LinkedInError::ClientBuild)?;

        Ok(Self {
            http,
            api_base: api_base.into().trim_end_matches('/').to_string(),
            oauth_base: oauth_base.into().trim_end_matches('/').to_string(),
        })
    }

    pub fn authorization_url(
        &self,
        client_id: &str,
        redirect_uri: &str,
        state: &str,
        mode: TargetMode,
    ) -> String {
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair("response_type", "code")
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", state)
            .append_pair("scope", mode.scopes())
            .finish();
        format!("{}/authorization?{query}", self.oauth_base)
    }

    pub async fn exchange_code(
        &self,
        creds: &Credentials,
        code: &str,
        redirect_uri: &str,
    ) -> Result<SecretString, LinkedInError> {
        let response = self
            .http
            .post(format!("{}/accessToken", self.oauth_base))
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect_uri),
                ("client_id", creds.client_id.as_str()),
                ("client_secret", creds.client_secret.expose()),
            ])
            .send()
            .await
            .map_err(LinkedInError::Network)?;

        let status = response.status();
        let bytes = response.bytes().await.map_err(LinkedInError::Network)?;
        if !status.is_success() {
            return Err(LinkedInError::ApiStatus {
                status,
                message: extract_safe_error(&bytes),
            });
        }

        let payload: AccessTokenResponse = serde_json::from_slice(&bytes)
            .map_err(|_| LinkedInError::InvalidResponse("invalid OAuth token payload"))?;
        SecretString::new(payload.access_token)
            .ok_or(LinkedInError::InvalidResponse("empty access token"))
    }

    pub async fn get_member_profile(&self, token: &SecretString) -> Result<Owner, LinkedInError> {
        let profile: MemberProfileResponse = self
            .api_json(Method::GET, "/me", token, Option::<&()>::None)
            .await?;
        let id = profile.id.trim();
        if id.is_empty() {
            return Err(LinkedInError::InvalidResponse("missing member id"));
        }

        let full_name = [
            profile.localized_first_name.as_deref().unwrap_or(""),
            profile.localized_last_name.as_deref().unwrap_or(""),
        ]
        .into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");

        Ok(Owner {
            urn: format!("urn:li:person:{id}"),
            name: if full_name.is_empty() {
                TargetMode::Member.label().to_string()
            } else {
                full_name
            },
        })
    }

    pub async fn list_admin_organizations(
        &self,
        token: &SecretString,
    ) -> Result<Vec<Owner>, LinkedInError> {
        let response: OrganizationAclsResponse = self
            .api_json(
                Method::GET,
                "/organizationAcls?q=roleAssignee&projection=(elements*(organization~))",
                token,
                Option::<&()>::None,
            )
            .await?;

        let orgs = response
            .elements
            .into_iter()
            .filter_map(|el| {
                let urn = el.organization?.trim().to_string();
                if urn.is_empty() {
                    return None;
                }
                let name = el
                    .organization_details
                    .and_then(|d| d.localized_name)
                    .map(|n| n.trim().to_string())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| urn.clone());
                Some(Owner { urn, name })
            })
            .collect();

        Ok(orgs)
    }

    pub async fn register_live_event(
        &self,
        token: &SecretString,
        owner_urn: &str,
        region: BroadcastRegion,
    ) -> Result<BroadcastEvent, LinkedInError> {
        let body = RegisterLiveEventEnvelope {
            register_live_event_request: RegisterLiveEventRequest {
                owner: owner_urn,
                recipes: [LIVE_VIDEO_RECIPE],
                region: region.as_api_str(),
            },
        };

        let response: RegisterLiveEventResponse = self
            .api_json(
                Method::POST,
                "/liveAssetActions?action=register",
                token,
                Some(&body),
            )
            .await?;

        let asset = response.value.asset.trim().to_string();
        if asset.is_empty() {
            return Err(LinkedInError::InvalidResponse("missing live asset URN"));
        }

        let rtmps_url = response
            .value
            .ingest_urls
            .into_iter()
            .find(|u| u.ingest_protocol == "RTMPS")
            .map(|u| u.url)
            .ok_or(LinkedInError::InvalidResponse(
                "no RTMPS ingest URL returned",
            ))?;

        let ingest = IngestEndpoint::parse(&rtmps_url)
            .map_err(|_| LinkedInError::InvalidResponse("malformed RTMPS ingest URL"))?;

        Ok(BroadcastEvent {
            asset,
            ingest,
            published: false,
            ending: false,
        })
    }

    pub async fn is_asset_available(
        &self,
        token: &SecretString,
        asset_urn: &str,
    ) -> Result<bool, LinkedInError> {
        let encoded: String = form_urlencoded::byte_serialize(asset_urn.as_bytes()).collect();
        let path = format!("/assets/{encoded}");
        let response: AssetStatusResponse = self
            .api_json(Method::GET, &path, token, Option::<&()>::None)
            .await?;

        Ok(response
            .recipes
            .iter()
            .any(|recipe| recipe.status == "AVAILABLE"))
    }

    pub async fn publish_live_post(
        &self,
        token: &SecretString,
        owner_urn: &str,
        asset_urn: &str,
        comment: &str,
    ) -> Result<(), LinkedInError> {
        let body = UgcPostRequest {
            author: owner_urn,
            lifecycle_state: "PUBLISHED",
            specific_content: SpecificContent {
                share_content: ShareContent {
                    share_commentary: ShareCommentary {
                        attributes: [],
                        text: comment,
                    },
                    share_media_category: "LIVE_VIDEO",
                    media: [MediaItem {
                        media: asset_urn,
                        status: "READY",
                    }],
                },
            },
            visibility: Visibility {
                member_network_visibility: "PUBLIC",
            },
        };

        self.api_empty(Method::POST, "/ugcPosts", token, Some(&body))
            .await
    }

    pub async fn end_live_event(
        &self,
        token: &SecretString,
        asset_urn: &str,
    ) -> Result<(), LinkedInError> {
        let body = EndLiveEventRequest { asset: asset_urn };
        self.api_empty(
            Method::POST,
            "/liveAssetActions?action=end",
            token,
            Some(&body),
        )
        .await
    }

    async fn api_json<B: Serialize + ?Sized, R: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        token: &SecretString,
        body: Option<&B>,
    ) -> Result<R, LinkedInError> {
        let bytes = self.send_api(method, path, token, body).await?;
        serde_json::from_slice(&bytes)
            .map_err(|_| LinkedInError::InvalidResponse("unparseable JSON body"))
    }

    async fn api_empty<B: Serialize + ?Sized>(
        &self,
        method: Method,
        path: &str,
        token: &SecretString,
        body: Option<&B>,
    ) -> Result<(), LinkedInError> {
        let _ = self.send_api(method, path, token, body).await?;
        Ok(())
    }

    async fn send_api<B: Serialize + ?Sized>(
        &self,
        method: Method,
        path: &str,
        token: &SecretString,
        body: Option<&B>,
    ) -> Result<Vec<u8>, LinkedInError> {
        let mut req = self
            .http
            .request(method, format!("{}{}", self.api_base, path))
            .bearer_auth(token.expose())
            .header("X-Restli-Protocol-Version", "2.0.0");

        if let Some(payload) = body {
            req = req.json(payload);
        }

        let response = req.send().await.map_err(LinkedInError::Network)?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(LinkedInError::Network)?;

        if !status.is_success() {
            return Err(LinkedInError::ApiStatus {
                status,
                message: extract_safe_error(&bytes),
            });
        }

        Ok(bytes.to_vec())
    }
}

#[derive(Deserialize)]
struct ApiErrorPayload {
    message: Option<String>,
    error_description: Option<String>,
    error: Option<String>,
}

/// Extracts only safe, bounded error text from LinkedIn error payloads so arbitrary
/// response fields or credentials are never echoed verbatim to the UI.
fn extract_safe_error(bytes: &[u8]) -> String {
    let parsed: Option<ApiErrorPayload> = serde_json::from_slice(bytes).ok();
    let raw = parsed
        .and_then(|p| p.message.or(p.error_description).or(p.error))
        .unwrap_or_default();
    let cleaned = raw.trim();
    if cleaned.chars().count() > MAX_ERROR_MESSAGE_LEN {
        let truncated: String = cleaned.chars().take(MAX_ERROR_MESSAGE_LEN).collect();
        format!("{truncated}...")
    } else {
        cleaned.to_string()
    }
}

#[derive(Deserialize)]
struct AccessTokenResponse {
    access_token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemberProfileResponse {
    id: String,
    localized_first_name: Option<String>,
    localized_last_name: Option<String>,
}

#[derive(Deserialize)]
struct OrganizationAclsResponse {
    #[serde(default)]
    elements: Vec<OrganizationAclElement>,
}

#[derive(Deserialize)]
struct OrganizationAclElement {
    organization: Option<String>,
    #[serde(rename = "organization~")]
    organization_details: Option<OrganizationDetails>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrganizationDetails {
    localized_name: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RegisterLiveEventEnvelope<'a> {
    register_live_event_request: RegisterLiveEventRequest<'a>,
}

#[derive(Serialize)]
struct RegisterLiveEventRequest<'a> {
    owner: &'a str,
    recipes: [&'a str; 1],
    region: &'a str,
}

#[derive(Deserialize)]
struct RegisterLiveEventResponse {
    value: RegisterLiveEventValue,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterLiveEventValue {
    asset: String,
    #[serde(default)]
    ingest_urls: Vec<IngestUrlEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IngestUrlEntry {
    ingest_protocol: String,
    url: String,
}

#[derive(Deserialize)]
struct AssetStatusResponse {
    #[serde(default)]
    recipes: Vec<RecipeStatus>,
}

#[derive(Deserialize)]
struct RecipeStatus {
    status: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UgcPostRequest<'a> {
    author: &'a str,
    lifecycle_state: &'a str,
    specific_content: SpecificContent<'a>,
    visibility: Visibility<'a>,
}

#[derive(Serialize)]
struct SpecificContent<'a> {
    #[serde(rename = "com.linkedin.ugc.ShareContent")]
    share_content: ShareContent<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ShareContent<'a> {
    share_commentary: ShareCommentary<'a>,
    share_media_category: &'a str,
    media: [MediaItem<'a>; 1],
}

#[derive(Serialize)]
struct ShareCommentary<'a> {
    attributes: [&'a str; 0],
    text: &'a str,
}

#[derive(Serialize)]
struct MediaItem<'a> {
    media: &'a str,
    status: &'a str,
}

#[derive(Serialize)]
struct Visibility<'a> {
    #[serde(rename = "com.linkedin.ugc.MemberNetworkVisibility")]
    member_network_visibility: &'a str,
}

#[derive(Serialize)]
struct EndLiveEventRequest<'a> {
    asset: &'a str,
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::StatusCode as AxumStatus, routing::post};
    use serde_json::json;
    use tokio::net::TcpListener;

    #[test]
    fn authorization_url_encodes_parameters_and_mode_scopes() {
        let client = LinkedInClient::with_bases(
            "https://api.example.test/v2",
            "https://oauth.example.test/v2",
        )
        .unwrap();

        let url = client.authorization_url(
            "cid_123",
            "http://127.0.0.1:8765/oauth/callback",
            "state_abc",
            TargetMode::Organization,
        );

        assert!(url.starts_with("https://oauth.example.test/v2/authorization?"));
        assert!(url.contains("client_id=cid_123"));
        assert!(url.contains("state=state_abc"));
        assert!(url.contains("r_organization_admin"));
        assert!(!url.contains("w_member_live"));
    }

    #[tokio::test]
    async fn api_error_extracts_message_without_leaking_extra_fields() {
        let mock = Router::new().route(
            "/oauth/accessToken",
            post(|| async {
                (
                    AxumStatus::BAD_REQUEST,
                    Json(json!({
                        "error": "invalid_grant",
                        "error_description": "Authorization code expired",
                        "debug_secret": "SHOULD_NEVER_BE_ECHOED"
                    })),
                )
            }),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, mock).await.unwrap();
        });

        let client = LinkedInClient::with_bases(
            format!("http://{addr}/api"),
            format!("http://{addr}/oauth"),
        )
        .unwrap();
        let creds = Credentials {
            client_id: "id".into(),
            client_secret: SecretString::new("sec").unwrap(),
        };

        let err = client
            .exchange_code(&creds, "bad_code", "http://127.0.0.1:8765/oauth/callback")
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("400"));
        assert!(msg.contains("Authorization code expired"));
        assert!(!msg.contains("SHOULD_NEVER_BE_ECHOED"));
    }
}
