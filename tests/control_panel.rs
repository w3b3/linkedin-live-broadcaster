use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use linkedin_live_broadcaster::{
    config::{Credentials, SecretString},
    linkedin::LinkedInClient,
    web::{AppConfig, AppState, router},
};
use reqwest::{Client, redirect};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tempfile::tempdir;
use tokio::net::TcpListener;
use url::Url;

#[derive(Default)]
struct MockLinkedInState {
    asset_available: AtomicBool,
    end_calls: AtomicUsize,
    publish_calls: AtomicUsize,
}

async fn spawn_mock_linkedin() -> (String, Arc<MockLinkedInState>) {
    let state = Arc::new(MockLinkedInState::default());

    let app = Router::new()
        .route(
            "/oauth/accessToken",
            post(|| async { Json(json!({ "access_token": "mock_access_token_xyz" })) }),
        )
        .route(
            "/api/me",
            get(|| async {
                Json(json!({
                    "id": "member_42",
                    "localizedFirstName": "Ada",
                    "localizedLastName": "Lovelace"
                }))
            }),
        )
        .route(
            "/api/organizationAcls",
            get(|| async {
                Json(json!({
                    "elements": [
                        {
                            "organization": "urn:li:organization:777",
                            "organization~": { "localizedName": "Acme <Live> & Co" }
                        }
                    ]
                }))
            }),
        )
        .route(
            "/api/liveAssetActions",
            post(
                |State(st): State<Arc<MockLinkedInState>>,
                 axum::extract::Query(q): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >| async move {
                    match q.get("action").map(String::as_str) {
                        Some("register") => (
                            StatusCode::OK,
                            Json(json!({
                                "value": {
                                    "asset": "urn:li:digitalmediaAsset:live123",
                                    "ingestUrls": [
                                        {
                                            "ingestProtocol": "RTMPS",
                                            "url": "rtmps://ingest.example.com:443/app/sk_live_secret_999"
                                        }
                                    ]
                                }
                            })),
                        ),
                        Some("end") => {
                            st.end_calls.fetch_add(1, Ordering::SeqCst);
                            (StatusCode::OK, Json(json!({})))
                        }
                        _ => (StatusCode::BAD_REQUEST, Json(json!({ "message": "unknown action" }))),
                    }
                },
            ),
        )
        .route(
            "/api/assets/{urn}",
            get(|State(st): State<Arc<MockLinkedInState>>| async move {
                let status = if st.asset_available.load(Ordering::SeqCst) {
                    "AVAILABLE"
                } else {
                    "PROCESSING"
                };
                Json(json!({ "recipes": [{ "status": status }] }))
            }),
        )
        .route(
            "/api/ugcPosts",
            post(
                |State(st): State<Arc<MockLinkedInState>>, Json(body): Json<Value>| async move {
                    assert_eq!(body["specificContent"]["com.linkedin.ugc.ShareContent"]["shareMediaCategory"], "LIVE_VIDEO");
                    st.publish_calls.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::CREATED, Json(json!({ "id": "urn:li:ugcPost:1" })))
                },
            ),
        )
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    (format!("http://{addr}"), state)
}

async fn spawn_control_panel(
    root: std::path::PathBuf,
    creds: Option<Credentials>,
    mock_base: &str,
    end_grace_period: Duration,
) -> (String, AppState) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let mut cfg = AppConfig::local(root, addr.port());
    cfg.end_grace_period = end_grace_period;

    let linkedin =
        LinkedInClient::with_bases(format!("{mock_base}/api"), format!("{mock_base}/oauth"))
            .unwrap();
    let state = AppState::build(cfg, creds, linkedin).unwrap();
    let app = router(state.clone());

    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    (format!("http://{addr}"), state)
}

fn no_redirect_client() -> Client {
    Client::builder()
        .redirect(redirect::Policy::none())
        .build()
        .unwrap()
}

fn test_creds() -> Credentials {
    Credentials {
        client_id: "test_client_id".into(),
        client_secret: SecretString::new("test_client_secret").unwrap(),
    }
}

async fn start_oauth(http: &Client, base: &str, csrf: &str, mode: &str) -> String {
    let res = http
        .post(format!("{base}/connect"))
        .form(&[("_csrf", csrf), ("mode", mode)])
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    let loc = Url::parse(res.headers()["location"].to_str().unwrap()).unwrap();
    loc.query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .unwrap()
}

#[tokio::test]
async fn home_sets_security_headers_and_prompts_when_credentials_missing() {
    let dir = tempdir().unwrap();
    let (mock_base, _) = spawn_mock_linkedin().await;
    let (base, _) =
        spawn_control_panel(dir.path().to_path_buf(), None, &mock_base, Duration::ZERO).await;

    let res = no_redirect_client().get(&base).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let csp = res.headers()["content-security-policy"].to_str().unwrap();
    assert!(csp.contains("form-action 'self' https://www.linkedin.com"));
    assert_eq!(res.headers()["x-content-type-options"], "nosniff");
    assert_eq!(res.headers()["x-frame-options"], "DENY");
    assert_eq!(res.headers()["referrer-policy"], "no-referrer");
    assert_eq!(res.headers()["cache-control"], "no-store, max-age=0");

    let body = res.text().await.unwrap();
    assert!(body.contains("Setup required"));
}

#[tokio::test]
async fn post_routes_reject_invalid_csrf_and_cross_origin_requests() {
    let dir = tempdir().unwrap();
    let (mock_base, _) = spawn_mock_linkedin().await;
    let (base, state) = spawn_control_panel(
        dir.path().to_path_buf(),
        Some(test_creds()),
        &mock_base,
        Duration::ZERO,
    )
    .await;
    let http = no_redirect_client();

    let bad_csrf = http
        .post(format!("{base}/connect"))
        .form(&[("_csrf", "wrong_token"), ("mode", "organization")])
        .send()
        .await
        .unwrap();
    assert_eq!(bad_csrf.status(), StatusCode::FORBIDDEN);

    let bad_origin = http
        .post(format!("{base}/connect"))
        .header("Origin", "https://evil.example")
        .form(&[("_csrf", state.csrf_token()), ("mode", "organization")])
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn oauth_callback_escapes_xss_and_rejects_missing_or_replayed_state() {
    let dir = tempdir().unwrap();
    let (mock_base, _) = spawn_mock_linkedin().await;
    let (base, state) = spawn_control_panel(
        dir.path().to_path_buf(),
        Some(test_creds()),
        &mock_base,
        Duration::ZERO,
    )
    .await;
    let http = no_redirect_client();

    // Reflected XSS attempt via OAuth error query parameter.
    let xss = http
        .get(format!(
            "{base}/oauth/callback?error=%3Cscript%3Ealert(1)%3C/script%3E"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(xss.status(), StatusCode::BAD_REQUEST);
    let body = xss.text().await.unwrap();
    assert!(!body.contains("<script>"));
    assert!(body.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));

    // Missing state before /connect must fail (no None == None bypass).
    let missing_state = http
        .get(format!("{base}/oauth/callback?code=abc"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_state.status(), StatusCode::BAD_REQUEST);

    // Begin OAuth, consume state once, then verify replay fails.
    let oauth_state = start_oauth(&http, &base, state.csrf_token(), "member").await;

    let ok = http
        .get(format!(
            "{base}/oauth/callback?code=valid_code&state={oauth_state}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::SEE_OTHER);

    let replay = http
        .get(format!(
            "{base}/oauth/callback?code=valid_code&state={oauth_state}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn full_organization_broadcast_lifecycle_and_restart_persistence() {
    let dir = tempdir().unwrap();
    let (mock_base, mock_state) = spawn_mock_linkedin().await;
    let (base, state) = spawn_control_panel(
        dir.path().to_path_buf(),
        Some(test_creds()),
        &mock_base,
        Duration::ZERO,
    )
    .await;
    let http = no_redirect_client();
    let csrf = state.csrf_token().to_string();

    // 1. Start OAuth for organization
    let oauth_state = start_oauth(&http, &base, &csrf, "organization").await;

    // 2. Complete OAuth callback
    let cb_res = http
        .get(format!(
            "{base}/oauth/callback?code=code_123&state={oauth_state}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(cb_res.status(), StatusCode::SEE_OTHER);

    // 3. List organizations and verify HTML escaping in Page name
    let orgs_html = http
        .get(format!("{base}/orgs"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(orgs_html.contains("Acme &lt;Live&gt; &amp; Co"));
    assert!(!orgs_html.contains("Acme <Live>"));

    // 4. Forged org URN must be rejected
    let forged = http
        .post(format!("{base}/select"))
        .form(&[
            ("_csrf", csrf.as_str()),
            ("owner", "urn:li:organization:99999"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(forged.status(), StatusCode::BAD_REQUEST);

    // 5. Select authorized Page
    let select_res = http
        .post(format!("{base}/select"))
        .form(&[
            ("_csrf", csrf.as_str()),
            ("owner", "urn:li:organization:777"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(select_res.status(), StatusCode::SEE_OTHER);

    // 6. Verify a fresh server instance restores both token AND chosen Page owner
    let (restarted_base, _) = spawn_control_panel(
        dir.path().to_path_buf(),
        Some(test_creds()),
        &mock_base,
        Duration::ZERO,
    )
    .await;
    let restarted_home = http
        .get(&restarted_base)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(restarted_home.contains("Acme &lt;Live&gt; &amp; Co"));
    assert!(restarted_home.contains("2. Register OBS stream"));

    // 7. Register live event and verify OBS Server vs Stream Key split
    let reg_res = http
        .post(format!("{base}/register"))
        .form(&[("_csrf", csrf.as_str()), ("region", "WEST_US")])
        .send()
        .await
        .unwrap();
    assert_eq!(reg_res.status(), StatusCode::SEE_OTHER);

    let home_after_reg = http.get(&base).send().await.unwrap().text().await.unwrap();
    assert!(home_after_reg.contains("<code>rtmps://ingest.example.com:443/app</code>"));
    assert!(home_after_reg.contains("<code>sk_live_secret_999</code>"));
    assert!(!home_after_reg.contains("rtmps://ingest.example.com:443/app/sk_live_secret_999"));

    // 8. Publishing before OBS ingest is AVAILABLE returns 409 Conflict
    let early_pub = http
        .post(format!("{base}/publish"))
        .form(&[("_csrf", csrf.as_str()), ("comment", "We are live!")])
        .send()
        .await
        .unwrap();
    assert_eq!(early_pub.status(), StatusCode::CONFLICT);
    assert_eq!(mock_state.publish_calls.load(Ordering::SeqCst), 0);

    // 9. Publishing once AVAILABLE succeeds
    mock_state.asset_available.store(true, Ordering::SeqCst);
    let pub_res = http
        .post(format!("{base}/publish"))
        .form(&[("_csrf", csrf.as_str()), ("comment", "We are live!")])
        .send()
        .await
        .unwrap();
    assert_eq!(pub_res.status(), StatusCode::SEE_OTHER);
    assert_eq!(mock_state.publish_calls.load(Ordering::SeqCst), 1);

    let home_live = http.get(&base).send().await.unwrap().text().await.unwrap();
    assert!(home_live.contains("Live post published"));

    // 10. End event
    let end_res = http
        .post(format!("{base}/end"))
        .form(&[("_csrf", csrf.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(end_res.status(), StatusCode::SEE_OTHER);
    assert_eq!(mock_state.end_calls.load(Ordering::SeqCst), 1);

    // 11. Disconnect wipes persisted token file
    let disc_res = http
        .post(format!("{base}/disconnect"))
        .form(&[("_csrf", csrf.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(disc_res.status(), StatusCode::SEE_OTHER);
    assert!(!dir.path().join(".linkedin_tokens.json").exists());
}

#[tokio::test]
async fn concurrent_end_requests_reject_duplicate_with_conflict() {
    let dir = tempdir().unwrap();
    let (mock_base, mock_state) = spawn_mock_linkedin().await;
    let (base, state) = spawn_control_panel(
        dir.path().to_path_buf(),
        Some(test_creds()),
        &mock_base,
        Duration::from_millis(150),
    )
    .await;
    let http = no_redirect_client();
    let csrf = state.csrf_token().to_string();

    // Authenticate member + register an event
    let oauth_state = start_oauth(&http, &base, &csrf, "member").await;
    http.get(format!("{base}/oauth/callback?code=c1&state={oauth_state}"))
        .send()
        .await
        .unwrap();
    http.post(format!("{base}/register"))
        .form(&[("_csrf", csrf.as_str()), ("region", "SOUTH_AMERICA")])
        .send()
        .await
        .unwrap();

    // Fire two /end requests simultaneously
    let req1 = http
        .post(format!("{base}/end"))
        .form(&[("_csrf", csrf.as_str())])
        .send();
    let req2 = http
        .post(format!("{base}/end"))
        .form(&[("_csrf", csrf.as_str())])
        .send();
    let (r1, r2) = tokio::join!(req1, req2);
    let mut statuses = [r1.unwrap().status(), r2.unwrap().status()];
    statuses.sort_by_key(|s| s.as_u16());

    assert_eq!(statuses, [StatusCode::SEE_OTHER, StatusCode::CONFLICT]);
    assert_eq!(mock_state.end_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cancelled_end_request_still_completes_without_wedging_session() {
    let dir = tempdir().unwrap();
    let (mock_base, mock_state) = spawn_mock_linkedin().await;
    let (base, state) = spawn_control_panel(
        dir.path().to_path_buf(),
        Some(test_creds()),
        &mock_base,
        Duration::from_millis(120),
    )
    .await;
    let http = no_redirect_client();
    let csrf = state.csrf_token().to_string();

    let oauth_state = start_oauth(&http, &base, &csrf, "member").await;
    http.get(format!("{base}/oauth/callback?code=c2&state={oauth_state}"))
        .send()
        .await
        .unwrap();
    http.post(format!("{base}/register"))
        .form(&[("_csrf", csrf.as_str()), ("region", "WEST_EUROPE")])
        .send()
        .await
        .unwrap();

    // Abort the /end request mid-grace-period by using a 30ms client timeout.
    let short_timeout_client = Client::builder()
        .timeout(Duration::from_millis(30))
        .redirect(redirect::Policy::none())
        .build()
        .unwrap();
    let aborted = short_timeout_client
        .post(format!("{base}/end"))
        .form(&[("_csrf", csrf.as_str())])
        .send()
        .await;
    assert!(aborted.is_err());

    // Wait for the detached task to complete the grace period and end call.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(mock_state.end_calls.load(Ordering::SeqCst), 1);

    // The active event should now be cleared (not wedged with ending=true).
    let home_html = http.get(&base).send().await.unwrap().text().await.unwrap();
    assert!(!home_html.contains("3. Configure OBS"));
}
