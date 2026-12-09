use crate::{
    config::{Credentials, PersistedSession, TokenStore},
    domain::{
        BroadcastRegion, DomainError, Owner, SessionState, TargetMode, constant_time_eq, random_hex,
    },
    linkedin::{LinkedInClient, LinkedInError},
};
use axum::{
    Router,
    extract::{Form, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::Deserialize;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Mutex;
use url::Url;

pub const DEFAULT_ADDR: ([u8; 4], u16) = ([127, 0, 0, 1], 8765);
pub const DEFAULT_END_GRACE_PERIOD: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct AppConfig {
    pub root: PathBuf,
    pub callback_url: String,
    pub end_grace_period: Duration,
}

impl AppConfig {
    pub fn local(root: PathBuf, port: u16) -> Self {
        Self {
            root,
            callback_url: format!("http://127.0.0.1:{port}/oauth/callback"),
            end_grace_period: DEFAULT_END_GRACE_PERIOD,
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    inner: Arc<AppInner>,
}

struct AppInner {
    credentials: Option<Credentials>,
    tokens: TokenStore,
    linkedin: LinkedInClient,
    session: Mutex<SessionState>,
    csrf_token: String,
    callback_url: String,
    allowed_origins: Vec<String>,
    end_grace_period: Duration,
}

impl AppState {
    pub fn build(
        config: AppConfig,
        credentials: Option<Credentials>,
        linkedin: LinkedInClient,
    ) -> Result<Self, DomainError> {
        let tokens = TokenStore::new(&config.root);
        let session = match tokens.load() {
            Some(saved) => SessionState::restore(saved.mode, saved.token, saved.owner),
            None => SessionState::default(),
        };

        let csrf_token = random_hex(32)?;
        let allowed_origins = derive_allowed_origins(&config.callback_url);

        Ok(Self {
            inner: Arc::new(AppInner {
                credentials,
                tokens,
                linkedin,
                session: Mutex::new(session),
                csrf_token,
                callback_url: config.callback_url,
                allowed_origins,
                end_grace_period: config.end_grace_period,
            }),
        })
    }

    pub fn csrf_token(&self) -> &str {
        &self.inner.csrf_token
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(home))
        .route("/connect", post(connect))
        .route("/oauth/callback", get(callback))
        .route("/orgs", get(orgs))
        .route("/select", post(select))
        .route("/register", post(register))
        .route("/publish", post(publish))
        .route("/end", post(end))
        .route("/disconnect", post(disconnect))
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

async fn security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'unsafe-inline'; form-action 'self' https://www.linkedin.com; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    res
}

fn derive_allowed_origins(callback_url: &str) -> Vec<String> {
    let Ok(parsed) = Url::parse(callback_url) else {
        return Vec::new();
    };
    let origin = parsed.origin().ascii_serialization();
    let mut origins = vec![origin];
    if parsed.host_str() == Some("127.0.0.1") {
        if let Some(port) = parsed.port() {
            origins.push(format!("{}://localhost:{port}", parsed.scheme()));
        } else {
            origins.push(format!("{}://localhost", parsed.scheme()));
        }
    }
    origins
}

fn verify_csrf(state: &AppState, headers: &HeaderMap, submitted: &str) -> Result<(), AppError> {
    if let Some(origin_header) = headers.get(header::ORIGIN) {
        let origin = origin_header
            .to_str()
            .map_err(|_| AppError::forbidden("Invalid Origin header"))?;
        if !state
            .inner
            .allowed_origins
            .iter()
            .any(|allowed| allowed == origin)
        {
            return Err(AppError::forbidden("Cross-origin POST request rejected"));
        }
    }

    if submitted.is_empty()
        || !constant_time_eq(state.inner.csrf_token.as_bytes(), submitted.as_bytes())
    {
        return Err(AppError::forbidden(
            "Invalid or missing CSRF token; reload the control panel and retry",
        ));
    }

    Ok(())
}

async fn persist_session(store: TokenStore, saved: PersistedSession) -> Result<(), AppError> {
    tokio::task::spawn_blocking(move || store.save(&saved))
        .await
        .map_err(|_| AppError::internal("Failed to join token persistence task"))?
        .map_err(|_| AppError::internal("Failed to persist OAuth token locally"))
}

async fn clear_persisted_session(store: TokenStore) -> Result<(), AppError> {
    tokio::task::spawn_blocking(move || store.clear())
        .await
        .map_err(|_| AppError::internal("Failed to join token cleanup task"))?
        .map_err(|_| AppError::internal("Failed to remove local OAuth token file"))
}

#[derive(Deserialize)]
struct ConnectForm {
    _csrf: String,
    mode: String,
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Deserialize)]
struct SelectForm {
    _csrf: String,
    owner: String,
}

#[derive(Deserialize)]
struct RegisterForm {
    _csrf: String,
    region: String,
}

#[derive(Deserialize)]
struct PublishForm {
    _csrf: String,
    comment: String,
}

#[derive(Deserialize)]
struct CsrfOnlyForm {
    _csrf: String,
}

async fn home(State(app): State<AppState>) -> Html<String> {
    let session = app.inner.session.lock().await;
    render_home(
        app.inner.credentials.is_some(),
        &session,
        &app.inner.csrf_token,
    )
}

async fn connect(
    State(app): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<ConnectForm>,
) -> Result<Redirect, AppError> {
    verify_csrf(&app, &headers, &form._csrf)?;

    let creds = app
        .inner
        .credentials
        .as_ref()
        .ok_or(AppError::MissingCredentials)?;
    let mode = TargetMode::parse(&form.mode)
        .ok_or_else(|| AppError::bad_request("Unknown broadcast target type"))?;

    let oauth_state = {
        let mut session = app.inner.session.lock().await;
        session.begin_oauth(mode)?
    };

    let url = app.inner.linkedin.authorization_url(
        &creds.client_id,
        &app.inner.callback_url,
        &oauth_state,
        mode,
    );
    Ok(Redirect::to(&url))
}

async fn callback(
    State(app): State<AppState>,
    Query(query): Query<CallbackQuery>,
) -> Result<Redirect, AppError> {
    if let Some(err) = query.error {
        let detail = query
            .error_description
            .filter(|d| !d.trim().is_empty())
            .map(|d| format!("LinkedIn OAuth failed ({err}): {d}"))
            .unwrap_or_else(|| format!("LinkedIn OAuth failed: {err}"));
        return Err(AppError::bad_request(detail));
    }

    let code = query
        .code
        .filter(|c| !c.trim().is_empty())
        .ok_or_else(|| AppError::bad_request("Missing authorization code"))?;

    let creds = app
        .inner
        .credentials
        .as_ref()
        .ok_or(AppError::MissingCredentials)?;

    let mode = {
        let mut session = app.inner.session.lock().await;
        session.consume_oauth_state(query.state.as_deref())?
    };

    let token = app
        .inner
        .linkedin
        .exchange_code(creds, &code, &app.inner.callback_url)
        .await?;

    let owner = match mode {
        TargetMode::Member => Some(app.inner.linkedin.get_member_profile(&token).await?),
        TargetMode::Organization => None,
    };

    persist_session(
        app.inner.tokens.clone(),
        PersistedSession {
            mode,
            token: token.clone(),
            owner: owner.clone(),
        },
    )
    .await?;

    {
        let mut session = app.inner.session.lock().await;
        session.set_authenticated(mode, token, owner);
    }

    Ok(Redirect::to("/"))
}

async fn orgs(State(app): State<AppState>) -> Result<Html<String>, AppError> {
    let token = {
        let session = app.inner.session.lock().await;
        session.token()?
    };

    let org_list = app.inner.linkedin.list_admin_organizations(&token).await?;

    {
        let mut session = app.inner.session.lock().await;
        session.set_available_orgs(org_list.clone())?;
    }

    Ok(render_orgs(&org_list, &app.inner.csrf_token))
}

async fn select(
    State(app): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<SelectForm>,
) -> Result<Redirect, AppError> {
    verify_csrf(&app, &headers, &form._csrf)?;

    let (mode, token, chosen) = {
        let session = app.inner.session.lock().await;
        session.resolve_org_selection(&form.owner)?
    };

    persist_session(
        app.inner.tokens.clone(),
        PersistedSession {
            mode,
            token,
            owner: Some(chosen.clone()),
        },
    )
    .await?;

    {
        let mut session = app.inner.session.lock().await;
        session.commit_org_selection(chosen)?;
    }

    Ok(Redirect::to("/"))
}

async fn register(
    State(app): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<RegisterForm>,
) -> Result<Redirect, AppError> {
    verify_csrf(&app, &headers, &form._csrf)?;

    let region = BroadcastRegion::parse(&form.region)
        .ok_or_else(|| AppError::bad_request("Unknown broadcast region"))?;

    let (owner, token) = {
        let session = app.inner.session.lock().await;
        session.owner_and_token()?
    };

    let event = app
        .inner
        .linkedin
        .register_live_event(&token, &owner.urn, region)
        .await?;

    {
        let mut session = app.inner.session.lock().await;
        session.set_active_event(event)?;
    }

    Ok(Redirect::to("/"))
}

async fn publish(
    State(app): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<PublishForm>,
) -> Result<Redirect, AppError> {
    verify_csrf(&app, &headers, &form._csrf)?;

    let comment = form.comment.trim();
    if comment.is_empty() {
        return Err(AppError::bad_request("LinkedIn post text cannot be empty"));
    }

    let (asset, owner, token) = {
        let session = app.inner.session.lock().await;
        session.publish_context()?
    };

    if !app
        .inner
        .linkedin
        .is_asset_available(&token, &asset)
        .await?
    {
        return Err(AppError::conflict(
            "Live recipe is not AVAILABLE yet. Confirm OBS is streaming and retry.",
        ));
    }

    app.inner
        .linkedin
        .publish_live_post(&token, &owner.urn, &asset, comment)
        .await?;

    {
        let mut session = app.inner.session.lock().await;
        session.mark_published(&asset);
    }

    Ok(Redirect::to("/"))
}

async fn end(
    State(app): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Redirect, AppError> {
    verify_csrf(&app, &headers, &form._csrf)?;

    let (asset, token) = {
        let mut session = app.inner.session.lock().await;
        session.begin_end_event()?
    };

    // Run the grace period and LinkedIn API call in a detached task so cancelling
    // or closing the browser request mid-wait can never strand `ending = true`.
    let inner = Arc::clone(&app.inner);
    let result = tokio::spawn(async move {
        if !inner.end_grace_period.is_zero() {
            tokio::time::sleep(inner.end_grace_period).await;
        }

        match inner.linkedin.end_live_event(&token, &asset).await {
            Ok(()) => {
                let mut session = inner.session.lock().await;
                session.finish_end_event(&asset);
                Ok(())
            }
            Err(err) => {
                let mut session = inner.session.lock().await;
                session.abort_end_event(&asset);
                Err(AppError::from(err))
            }
        }
    })
    .await
    .map_err(|_| AppError::internal("Event termination task interrupted"))?;

    result?;
    Ok(Redirect::to("/"))
}

async fn disconnect(
    State(app): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<CsrfOnlyForm>,
) -> Result<Redirect, AppError> {
    verify_csrf(&app, &headers, &form._csrf)?;

    {
        let mut session = app.inner.session.lock().await;
        session.disconnect();
    }

    clear_persisted_session(app.inner.tokens.clone()).await?;
    Ok(Redirect::to("/"))
}

pub enum AppError {
    MissingCredentials,
    BadRequest(String),
    Unauthorized(String),
    Forbidden(String),
    Conflict(String),
    Upstream(LinkedInError),
    Internal(String),
}

impl AppError {
    fn bad_request(msg: impl Into<String>) -> Self {
        Self::BadRequest(msg.into())
    }

    fn forbidden(msg: impl Into<String>) -> Self {
        Self::Forbidden(msg.into())
    }

    fn conflict(msg: impl Into<String>) -> Self {
        Self::Conflict(msg.into())
    }

    fn internal(msg: impl Into<String>) -> Self {
        Self::Internal(msg.into())
    }

    fn status_and_message(&self) -> (StatusCode, String) {
        match self {
            Self::MissingCredentials => (
                StatusCode::SERVICE_UNAVAILABLE,
                "LinkedIn app credentials are not configured. Set LINKEDIN_CLIENT_ID and LINKEDIN_CLIENT_SECRET or create .linkedin_client_id and .linkedin_client_secret, then restart."
                    .into(),
            ),
            Self::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg.clone()),
            Self::Unauthorized(msg) => (StatusCode::UNAUTHORIZED, msg.clone()),
            Self::Forbidden(msg) => (StatusCode::FORBIDDEN, msg.clone()),
            Self::Conflict(msg) => (StatusCode::CONFLICT, msg.clone()),
            Self::Upstream(err) => {
                let status = match err {
                    LinkedInError::ApiStatus { status, .. }
                        if *status == reqwest::StatusCode::UNAUTHORIZED =>
                    {
                        StatusCode::UNAUTHORIZED
                    }
                    LinkedInError::ApiStatus { status, .. }
                        if *status == reqwest::StatusCode::FORBIDDEN =>
                    {
                        StatusCode::FORBIDDEN
                    }
                    LinkedInError::ApiStatus { status, .. }
                        if *status == reqwest::StatusCode::BAD_REQUEST =>
                    {
                        StatusCode::BAD_REQUEST
                    }
                    _ => StatusCode::BAD_GATEWAY,
                };
                (status, err.to_string())
            }
            Self::Internal(msg) => (StatusCode::INTERNAL_SERVER_ERROR, msg.clone()),
        }
    }
}

impl From<DomainError> for AppError {
    fn from(err: DomainError) -> Self {
        match err {
            DomainError::NotAuthenticated => Self::Unauthorized(err.to_string()),
            DomainError::OAuthStateMismatch
            | DomainError::InvalidOwnerSelection
            | DomainError::OwnerNotSelected
            | DomainError::InvalidIngestUrl => Self::BadRequest(err.to_string()),
            DomainError::NoActiveEvent | DomainError::EventAlreadyEnding => {
                Self::Conflict(err.to_string())
            }
            DomainError::EntropyFailure => Self::Internal(err.to_string()),
        }
    }
}

impl From<LinkedInError> for AppError {
    fn from(err: LinkedInError) -> Self {
        Self::Upstream(err)
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, message) = self.status_and_message();
        let body = format!(
            "<section class=\"error\"><h2>Request failed ({})</h2><p>{}</p><p><a href=\"/\">Back to control panel</a></p></section>",
            status.as_u16(),
            escape_html(&message),
        );
        (status, layout(&body)).into_response()
    }
}

pub fn escape_html(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#x27;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn layout(body: &str) -> Html<String> {
    Html(format!(
        "<!doctype html>\
<html lang=\"en\">\
<head>\
<meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>LinkedIn Live for OBS</title>\
<style>\
body{{font:16px/1.5 system-ui,sans-serif;max-width:760px;margin:40px auto;padding:0 18px;color:#182230}}\
section{{border:1px solid #ccd4df;border-radius:10px;padding:18px;margin:16px 0}}\
.error{{border-color:#c93b2b;background:#fff5f5}}\
input,select,button{{font:inherit;padding:9px;margin:5px 0}}\
button{{cursor:pointer}}\
code{{overflow-wrap:anywhere}}\
.secret{{background:#fff4d0;padding:12px;border-radius:6px}}\
.badge{{display:inline-block;padding:2px 8px;border-radius:999px;background:#e6f4ea;color:#137333;font-size:14px}}\
</style>\
</head>\
<body>\
<h1>LinkedIn Live for OBS</h1>\
{body}\
</body>\
</html>"
    ))
}

fn csrf_input(csrf_token: &str) -> String {
    format!(
        "<input type=\"hidden\" name=\"_csrf\" value=\"{}\">",
        escape_html(csrf_token)
    )
}

fn render_home(has_credentials: bool, session: &SessionState, csrf_token: &str) -> Html<String> {
    if !has_credentials {
        return layout(
            "<section><h2>Setup required</h2>\
<p>Configure LinkedIn app credentials using <code>LINKEDIN_CLIENT_ID</code> and <code>LINKEDIN_CLIENT_SECRET</code> \
environment variables, or place them in <code>.linkedin_client_id</code> and <code>.linkedin_client_secret</code> \
in the working directory, then restart the server.</p></section>",
        );
    }

    let csrf = csrf_input(csrf_token);
    let mut out = String::new();

    out.push_str(&format!(
        "<section><h2>1. Connect LinkedIn</h2>\
<form method=\"post\" action=\"/connect\">{csrf}\
<select name=\"mode\">\
<option value=\"organization\">Company Page</option>\
<option value=\"member\">Personal profile</option>\
</select> \
<button type=\"submit\">Connect</button>\
</form>\
<small>Personal profile and Company Page scopes are requested separately.</small></section>"
    ));

    if let Some(auth) = session.auth() {
        let mode_label = escape_html(auth.mode.label());
        let target_text = match &auth.owner {
            Some(owner) => escape_html(&owner.name),
            None => match auth.mode {
                TargetMode::Organization => "Authorization complete — choose a Page below".into(),
                TargetMode::Member => "Target not cached — click Connect to refresh profile".into(),
            },
        };

        out.push_str(&format!(
            "<section><h2>Connected</h2><p><strong>{mode_label}:</strong> {target_text}</p>"
        ));
        if auth.mode == TargetMode::Organization {
            out.push_str("<p><a href=\"/orgs\">Choose an administered Page</a></p>");
        }
        out.push_str(&format!(
            "<form method=\"post\" action=\"/disconnect\">{csrf}\
<button type=\"submit\">Disconnect</button></form></section>"
        ));

        if auth.owner.is_some() {
            out.push_str(&format!(
                "<section><h2>2. Register OBS stream</h2>\
<form method=\"post\" action=\"/register\">{csrf}\
<select name=\"region\">\
<option value=\"SOUTH_AMERICA\">SOUTH_AMERICA</option>\
<option value=\"WEST_US\">WEST_US</option>\
<option value=\"WEST_EUROPE\">WEST_EUROPE</option>\
</select> \
<button type=\"submit\">Register event</button>\
</form></section>"
            ));
        }

        if let Some(event) = &auth.active_event {
            let server = escape_html(event.ingest.server());
            let stream_key = escape_html(event.ingest.stream_key());
            let asset = escape_html(&event.asset);
            let status_badge = if event.published {
                "<p><span class=\"badge\">Live post published</span></p>"
            } else {
                ""
            };

            out.push_str(&format!(
                "<section><h2>3. Configure OBS</h2>\
{status_badge}\
<p>OBS: Settings &rarr; Stream &rarr; Custom</p>\
<p>Server:</p><div class=\"secret\"><code>{server}</code></div>\
<p>Stream key:</p><div class=\"secret\"><code>{stream_key}</code></div>\
<p>Start streaming in OBS, then publish:</p>\
<form method=\"post\" action=\"/publish\">{csrf}\
<input name=\"comment\" placeholder=\"LinkedIn post text\" required> \
<button type=\"submit\">Publish live post</button>\
</form>\
<form method=\"post\" action=\"/end\">{csrf}\
<button type=\"submit\">End event after stopping OBS</button>\
</form>\
<p>Asset: <code>{asset}</code></p></section>"
            ));
        }
    }

    out.push_str(
        "<p><small>Loopback only (127.0.0.1). Keep the active stream key private. \
OBS: H.264/AAC, 16:9, up to 1080p/30 fps.</small></p>",
    );
    layout(&out)
}

fn render_orgs(orgs: &[Owner], csrf_token: &str) -> Html<String> {
    if orgs.is_empty() {
        return layout(
            "<section><h2>No administered Pages found</h2>\
<p>Your LinkedIn account does not appear to administer any eligible Company Pages.</p>\
<p><a href=\"/\">Back to control panel</a></p></section>",
        );
    }

    let csrf = csrf_input(csrf_token);
    let mut out = format!(
        "<section><h2>Choose Company Page</h2>\
<form method=\"post\" action=\"/select\">{csrf}<select name=\"owner\">"
    );
    for org in orgs {
        out.push_str(&format!(
            "<option value=\"{}\">{}</option>",
            escape_html(&org.urn),
            escape_html(&org.name),
        ));
    }
    out.push_str(
        "</select> <button type=\"submit\">Select Page</button></form>\
<p><a href=\"/\">Back to control panel</a></p></section>",
    );
    layout(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_html_neutralizes_xss_characters() {
        let payload = r#"<script>alert("x" & 'y')</script>"#;
        assert_eq!(
            escape_html(payload),
            "&lt;script&gt;alert(&quot;x&quot; &amp; &#x27;y&#x27;)&lt;/script&gt;"
        );
    }

    #[test]
    fn derive_allowed_origins_includes_loopback_aliases() {
        let origins = derive_allowed_origins("http://127.0.0.1:8765/oauth/callback");
        assert_eq!(
            origins,
            vec!["http://127.0.0.1:8765", "http://localhost:8765"]
        );
    }
}
