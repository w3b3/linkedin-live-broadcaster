use axum::{extract::{Form, Query, State}, response::{Html, Redirect}, routing::{get, post}, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{fs, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Mutex;
use url::form_urlencoded;

const API: &str = "https://api.linkedin.com/v2";
const CALLBACK: &str = "http://127.0.0.1:8765/oauth/callback";
#[derive(Clone, Default)]
struct App { root: PathBuf, inner: Arc<Mutex<Session>> }
#[derive(Default, Serialize, Deserialize)]
struct Session { mode: Option<String>, token: Option<String>, owner: Option<String>, owner_name: Option<String>, asset: Option<String>, ingest: Option<String>, oauth_state: Option<String> }
#[derive(Deserialize)] struct Connect { mode: String }
#[derive(Deserialize)] struct Callback { code: Option<String>, state: Option<String>, error: Option<String> }
#[derive(Deserialize)] struct Register { region: String }
#[derive(Deserialize)] struct Publish { comment: String }
#[derive(Deserialize)] struct Select { owner: String }

fn read_secret(root: &PathBuf, name: &str) -> String { fs::read_to_string(root.join(name)).unwrap_or_default().trim().to_string() }
async fn call(app: &App, method: reqwest::Method, path: &str, body: Option<Value>) -> Result<(Value, reqwest::header::HeaderMap), String> {
    let token = app.inner.lock().await.token.clone().ok_or("Connect LinkedIn first")?;
    let client = reqwest::Client::new();
    let mut req = client.request(method, format!("{API}{path}")).bearer_auth(token).header("X-Restli-Protocol-Version", "2.0.0");
    if let Some(v) = body { req = req.json(&v); }
    let response = req.send().await.map_err(|e| e.to_string())?;
    let status=response.status(); let headers=response.headers().clone();
    let bytes=response.bytes().await.map_err(|e|e.to_string())?;
    if !status.is_success() { return Err(format!("LinkedIn returned {status}: {}",String::from_utf8_lossy(&bytes))); }
    Ok((serde_json::from_slice(&bytes).unwrap_or(Value::Null), headers))
}
fn layout(body: String) -> Html<String> { Html(format!("<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width'><title>LinkedIn Live for OBS</title><style>body{{font:16px system-ui;max-width:760px;margin:40px auto;padding:0 18px;color:#182230}}section{{border:1px solid #ccd4df;border-radius:10px;padding:18px;margin:16px 0}}input,select,button{{font:inherit;padding:9px;margin:5px 0}}button{{cursor:pointer}}code{{overflow-wrap:anywhere}}.secret{{background:#fff4d0;padding:12px}}</style><h1>LinkedIn Live for OBS</h1>{body}")) }
async fn home(State(app): State<App>) -> Html<String> {
    let s=app.inner.lock().await; let mut out=String::new();
    if read_secret(&app.root,".linkedin_client_id").is_empty() || read_secret(&app.root,".linkedin_client_secret").is_empty() { out.push_str("<p>Add credentials to <code>.linkedin_client_id</code> and <code>.linkedin_client_secret</code>.</p>"); return layout(out); }
    out.push_str("<section><h2>1. Connect LinkedIn</h2><form method=post action=/connect><select name=mode><option value=organization>Company Page</option><option value=member>Personal profile</option></select><button>Connect</button></form><small>Member and Page scopes are separate.</small></section>");
    if let Some(mode)=&s.mode { out+=&format!("<section><h2>Connected</h2><p>{mode}: {}</p>",s.owner_name.as_deref().unwrap_or("Authorization complete")); if mode=="organization" {out.push_str("<a href=/orgs>Choose an administered Page</a>");} out.push_str("</section>"); }
    if s.owner.is_some() { out.push_str("<section><h2>2. Register OBS stream</h2><form method=post action=/register><select name=region><option>SOUTH_AMERICA</option><option>WEST_US</option><option>WEST_EUROPE</option></select><button>Register event</button></form></section>"); }
    if let (Some(asset),Some(ingest))=(&s.asset,&s.ingest) { let key=ingest.rsplit('/').next().unwrap_or(""); out+=&format!("<section><h2>3. Configure OBS</h2><p>Settings → Stream → Custom</p><p>Server:</p><div class=secret><code>{ingest}</code></div><p>Stream key:</p><div class=secret><code>{key}</code></div><p>Start OBS, then publish:</p><form method=post action=/publish><input name=comment placeholder='LinkedIn post text' required><button>Publish live post</button></form><form method=post action=/end><button>End event after stopping OBS</button></form><p>Asset: <code>{asset}</code></p></section>"); }
    out.push_str("<p>Loopback only. Keep the active ingest URL private. OBS: H.264/AAC, 16:9, up to 1080p/30fps.</p>"); layout(out)
}
async fn connect(State(app):State<App>,Form(form):Form<Connect>) -> Result<Redirect,Html<String>> {
    let scopes=match form.mode.as_str(){"member"=>"r_liteprofile r_member_live w_member_live","organization"=>"r_organization_admin r_organization_live w_organization_live",_=>return Err(layout("Unknown target type".into()))};
    let id=read_secret(&app.root,".linkedin_client_id"); let nonce=format!("{}{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
    {let mut s=app.inner.lock().await;s.mode=Some(form.mode);s.oauth_state=Some(nonce.clone());}
    let url=format!("https://www.linkedin.com/oauth/v2/authorization?{}",form_urlencoded::Serializer::new(String::new()).append_pair("response_type","code").append_pair("client_id",&id).append_pair("redirect_uri",CALLBACK).append_pair("state",&nonce).append_pair("scope",scopes).finish()); Ok(Redirect::to(&url))
}
async fn callback(State(app):State<App>,Query(q):Query<Callback>) -> Result<Redirect,Html<String>> {
    if let Some(err)=q.error{return Err(layout(format!("LinkedIn OAuth failed: {err}")));}
    let code=q.code.ok_or_else(||layout("Missing authorization code".into()))?;
    let mode={let s=app.inner.lock().await;if s.oauth_state.as_deref()!=q.state.as_deref(){return Err(layout("OAuth state mismatch; restart connection".into()));}s.mode.clone().unwrap_or_default()};
    let client=reqwest::Client::new(); let response=client.post("https://www.linkedin.com/oauth/v2/accessToken").form(&[("grant_type","authorization_code"),("code",&code),("redirect_uri",CALLBACK),("client_id",&read_secret(&app.root,".linkedin_client_id")),("client_secret",&read_secret(&app.root,".linkedin_client_secret"))]).send().await.map_err(|e|layout(e.to_string()))?;
    let tok:Value=response.json().await.map_err(|e|layout(e.to_string()))?; let access=tok["access_token"].as_str().ok_or_else(||layout(tok.to_string()))?.to_string();
    {let mut s=app.inner.lock().await;s.token=Some(access.clone());}
    let p=app.root.join(".linkedin_tokens.json");fs::write(&p,json!({"mode":mode,"token":access}).to_string()).map_err(|e|layout(e.to_string()))?;
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; fs::set_permissions(p,fs::Permissions::from_mode(0o600)).ok(); }
    if mode=="member" {let (me,_)=call(&app,reqwest::Method::GET,"/me",None).await.map_err(|e|layout(e))?;let mut s=app.inner.lock().await;s.owner=Some(format!("urn:li:person:{}",me["id"].as_str().unwrap_or_default()));s.owner_name=Some("Personal profile".into());}
    Ok(Redirect::to("/"))
}
async fn orgs(State(app):State<App>) -> Result<Html<String>,Html<String>> {
    let (data,_)=call(&app,reqwest::Method::GET,"/organizationAcls?q=roleAssignee&projection=(elements*(organization~))",None).await.map_err(|e|layout(e))?;
    let mut out="<form method=post action=/select><select name=owner>".to_string();for el in data["elements"].as_array().into_iter().flatten(){let id=el["organization"].as_str().unwrap_or("");let name=el["organization~"]["localizedName"].as_str().unwrap_or(id);out+=&format!("<option value=\"{id}\">{name}</option>");}out.push_str("</select><button>Select Page</button></form>");Ok(layout(out))
}
async fn select(State(app):State<App>,Form(f):Form<Select>)->Redirect{let mut s=app.inner.lock().await;s.owner=Some(f.owner.clone());s.owner_name=Some(f.owner);Redirect::to("/")}
async fn register(State(app):State<App>,Form(f):Form<Register>)->Result<Redirect,Html<String>>{
    let owner=app.inner.lock().await.owner.clone().ok_or_else(||layout("Choose a target first".into()))?;
    let req=json!({"registerLiveEventRequest":{"owner":owner,"recipes":["urn:li:digitalmediaRecipe:feedshare-live-video"],"region":f.region}});
    let (data,_)=call(&app,reqwest::Method::POST,"/liveAssetActions?action=register",Some(req)).await.map_err(|e|layout(e))?;let value=&data["value"];
    let ingest=value["ingestUrls"].as_array().and_then(|xs|xs.iter().find(|x|x["ingestProtocol"]=="RTMPS")).and_then(|x|x["url"].as_str()).ok_or_else(||layout("No RTMPS URL returned".into()))?.to_string();
    let mut s=app.inner.lock().await;s.asset=value["asset"].as_str().map(str::to_string);s.ingest=Some(ingest);Ok(Redirect::to("/"))
}
async fn publish(State(app):State<App>,Form(f):Form<Publish>)->Result<Redirect,Html<String>>{
    let (asset,owner)={let s=app.inner.lock().await;(s.asset.clone().ok_or_else(||layout("Register an event first".into()))?,s.owner.clone().unwrap_or_default())};
    let (recipe,_)=call(&app,reqwest::Method::GET,&format!("/assets/{}",url::form_urlencoded::byte_serialize(asset.as_bytes()).collect::<String>()),None).await.map_err(|e|layout(e))?;
    if recipe["recipes"][0]["status"]!="AVAILABLE"{return Err(layout("Recipe is not AVAILABLE yet. Confirm OBS is streaming and retry.".into()));}
    let body=json!({"author":owner,"lifecycleState":"PUBLISHED","specificContent":{"com.linkedin.ugc.ShareContent":{"shareCommentary":{"attributes":[],"text":f.comment},"shareMediaCategory":"LIVE_VIDEO","media":[{"media":asset,"status":"READY"}]}},"visibility":{"com.linkedin.ugc.MemberNetworkVisibility":"PUBLIC"}});
    call(&app,reqwest::Method::POST,"/ugcPosts",Some(body)).await.map_err(|e|layout(e))?;Ok(Redirect::to("/"))
}
async fn end(State(app):State<App>)->Result<Redirect,Html<String>>{let asset=app.inner.lock().await.asset.clone().ok_or_else(||layout("No active event".into()))?;tokio::time::sleep(Duration::from_secs(10)).await;call(&app,reqwest::Method::POST,"/liveAssetActions?action=end",Some(json!({"asset":asset}))).await.map_err(|e|layout(e))?;let mut s=app.inner.lock().await;s.asset=None;s.ingest=None;Ok(Redirect::to("/"))}
#[tokio::main]
async fn main(){let root=std::env::current_dir().expect("cannot determine working directory");let app=App{root:root.clone(),..Default::default()};if let Ok(v)=fs::read_to_string(root.join(".linkedin_tokens.json")){if let Ok(v)=serde_json::from_str::<Value>(&v){let mut s=app.inner.lock().await;s.mode=v["mode"].as_str().map(str::to_string);s.token=v["token"].as_str().map(str::to_string);}}
 let router=Router::new().route("/",get(home)).route("/connect",post(connect)).route("/oauth/callback",get(callback)).route("/orgs",get(orgs)).route("/select",post(select)).route("/register",post(register)).route("/publish",post(publish)).route("/end",post(end)).with_state(app);
 let addr=SocketAddr::from(([127,0,0,1],8765));println!("Open http://{addr}");axum::serve(tokio::net::TcpListener::bind(addr).await.unwrap(),router).await.unwrap();}
