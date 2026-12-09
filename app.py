#!/usr/bin/env python3
"""Local LinkedIn Live control panel; OBS supplies the video stream."""
import html
import json
import os
import secrets
import threading
import time
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent
HOST, PORT = "127.0.0.1", int(os.environ.get("PORT", "8765"))
API = "https://api.linkedin.com/v2"
SCOPES = {
    "member": "r_liteprofile r_member_live w_member_live",
    "organization": "r_organization_admin r_organization_live w_organization_live",
}
state = {"mode": None, "token": None, "owner": None, "owner_name": None, "asset": None,
         "ingest": None, "post": None, "recipe": None, "oauth_state": None}


def secret_file(name):
    p = ROOT / name
    return p.read_text().strip() if p.exists() else ""


def persist_token():
    if state["token"]:
        p = ROOT / ".linkedin_tokens.json"
        p.write_text(json.dumps({"mode": state["mode"], "token": state["token"]}))
        p.chmod(0o600)


def api(method, path, data=None, token=None):
    body = json.dumps(data).encode() if data is not None else None
    req = urllib.request.Request(API + path, data=body, method=method, headers={
        "Authorization": "Bearer " + (token or state["token"]),
        "Content-Type": "application/json", "X-Restli-Protocol-Version": "2.0.0"})
    with urllib.request.urlopen(req, timeout=25) as response:
        return json.loads(response.read()) if response.status != 204 else {}


def page(content, status=200):
    return f"""<!doctype html><meta charset=utf-8><meta name=viewport content='width=device-width'>
<title>LinkedIn Live for OBS</title><style>body{{font:16px system-ui;max-width:760px;margin:40px auto;padding:0 18px;color:#182230}}section{{border:1px solid #ccd4df;border-radius:10px;padding:18px;margin:16px 0}}input,select,button{{font:inherit;padding:9px;margin:5px 0}}button{{cursor:pointer}}code{{overflow-wrap:anywhere}}.secret{{background:#fff4d0;padding:12px}}</style>
<h1>LinkedIn Live for OBS</h1>{content}""", status


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass  # Never let request URLs/tokens leak to stdout.

    def send(self, body, status=200):
        if isinstance(body, tuple):
            body, status = body
        raw = body.encode()
        self.send_response(status)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def data(self):
        length = int(self.headers.get("Content-Length", "0"))
        return urllib.parse.parse_qs(self.rfile.read(length).decode())

    def do_GET(self):
        u = urllib.parse.urlparse(self.path)
        q = urllib.parse.parse_qs(u.query)
        if u.path == "/oauth/callback":
            if q.get("state", [None])[0] != state["oauth_state"]:
                return self.send(page("<p>OAuth state mismatch. Restart connection.</p>", 400), 400)
            try:
                token_data = self.exchange(q["code"][0])
                state["token"] = token_data["access_token"]
                persist_token()
                if state["mode"] == "member":
                    profile = api("GET", "/me", token=state["token"])
                    state["owner"] = "urn:li:person:" + profile["id"]
                    state["owner_name"] = "Personal profile"
                return self.redirect("/")
            except Exception as e:
                return self.send(page("<p>OAuth failed: " + html.escape(str(e)) + "</p>"), 400)
        if u.path == "/":
            return self.send(page(self.home()))
        if u.path == "/orgs":
            try:
                result = api("GET", "/organizationAcls?q=roleAssignee&projection=(elements*(organization~))")
                choices = "".join(f"<option value='{html.escape(x['organization'])}'>{html.escape(x.get('organization~',{}).get('localizedName',x['organization']))}</option>" for x in result.get("elements", []))
                return self.send(page("<form method=post action=/select><select name=owner>"+choices+"</select><button>Select Page</button></form>"))
            except Exception as e:
                return self.send(page("<p>Could not list Pages: "+html.escape(str(e))+"</p><a href=/>Back</a>"),400)
        self.send(page("Not found"),404)

    def exchange(self, code):
        data = urllib.parse.urlencode({"grant_type":"authorization_code", "code":code,
          "redirect_uri":f"http://{HOST}:{PORT}/oauth/callback", "client_id":secret_file(".linkedin_client_id"),
          "client_secret":secret_file(".linkedin_client_secret")}).encode()
        req=urllib.request.Request("https://www.linkedin.com/oauth/v2/accessToken",data=data)
        with urllib.request.urlopen(req,timeout=25) as r: return json.loads(r.read())

    def redirect(self, path):
        self.send_response(303); self.send_header("Location",path); self.end_headers()

    def do_POST(self):
        form=self.data()
        try:
            if self.path == "/connect":
                state["mode"]=form["mode"][0]; state["oauth_state"]=secrets.token_urlsafe(24)
                params={"response_type":"code","client_id":secret_file(".linkedin_client_id"),"redirect_uri":f"http://{HOST}:{PORT}/oauth/callback","state":state["oauth_state"],"scope":SCOPES[state["mode"]]}
                return self.redirect("https://www.linkedin.com/oauth/v2/authorization?"+urllib.parse.urlencode(params))
            if self.path == "/select":
                state["owner"]=form["owner"][0]; state["owner_name"]=state["owner"]; return self.redirect("/")
            if not state["token"]: raise ValueError("Connect LinkedIn first")
            if self.path == "/register":
                req={"registerLiveEventRequest":{"owner":state["owner"],"recipes":["urn:li:digitalmediaRecipe:feedshare-live-video"],"region":form["region"][0]}}
                result=api("POST","/liveAssetActions?action=register",req)["value"]
                state["asset"]=result["asset"]; state["ingest"]=next(x["url"] for x in result["ingestUrls"] if x["ingestProtocol"]=="RTMPS")
            elif self.path == "/publish":
                asset=state["asset"]
                recipe=api("GET","/assets/"+urllib.parse.quote(asset,safe=""))
                status=recipe.get("recipes",[{}])[0].get("status")
                if status != "AVAILABLE": raise ValueError("Live recipe is not AVAILABLE yet; check OBS is streaming, then retry.")
                post={"author":state["owner"],"lifecycleState":"PUBLISHED","specificContent":{"com.linkedin.ugc.ShareContent":{"shareCommentary":{"attributes":[],"text":form["comment"][0]},"shareMediaCategory":"LIVE_VIDEO","media":[{"media":asset,"status":"READY"}]}},"visibility":{"com.linkedin.ugc.MemberNetworkVisibility":"PUBLIC"}}
                api("POST","/ugcPosts",post); state["post"]="Published"
            elif self.path == "/end":
                time.sleep(0.1); api("POST","/liveAssetActions?action=end",{"asset":state["asset"]}); state.update(asset=None,ingest=None,post=None)
            return self.redirect("/")
        except Exception as e:
            self.send(page("<p>Action failed: "+html.escape(str(e))+"</p><a href=/>Back</a>"),400)

    def home(self):
        if not secret_file(".linkedin_client_id") or not secret_file(".linkedin_client_secret"):
            return "<p>Add your LinkedIn app credentials to <code>.linkedin_client_id</code> and <code>.linkedin_client_secret</code>.</p>"
        out="<section><h2>1. Connect LinkedIn</h2><form method=post action=/connect><select name=mode><option value=organization>Company Page</option><option value=member>Personal profile</option></select><button>Connect</button></form><small>Scopes are separate; reconnect to switch target type.</small></section>"
        if state["token"]:
            out+=f"<section><h2>Connected</h2><p>{html.escape(state['mode'] or '')}: {html.escape(state['owner_name'] or '')}</p>"
            if state["mode"]=="organization": out+="<a href=/orgs>Choose an administered Page</a>"
            out+="</section>"
        if state["owner"]:
            out+="<section><h2>2. Create OBS stream</h2><form method=post action=/register><label>Ingest region <select name=region><option>SOUTH_AMERICA</option><option>WEST_US</option><option>EAST_US_NORTH</option><option>WEST_EUROPE</option></select></label><button>Register event</button></form></section>"
        if state["asset"]:
            out+=f"<section><h2>3. Configure OBS</h2><p>Settings → Stream → Custom</p><p>Server:</p><div class=secret><code>{html.escape(state['ingest'] or '')}</code></div><p>Stream key: use the final path component of the server URL.</p><p>Start streaming in OBS, then publish:</p><form method=post action=/publish><input name=comment placeholder='LinkedIn post text' required><button>Publish live post</button></form><form method=post action=/end><button>End event after stopping OBS</button></form><p>Asset: <code>{html.escape(state['asset'])}</code></p></section>"
        return out+"<p>Local only: server binds to 127.0.0.1. Keep this window private; ingest URL is a stream credential.</p>"


if __name__ == "__main__":
    if secret_file(".linkedin_tokens.json"):
        try:
            saved=json.loads(secret_file(".linkedin_tokens.json")); state.update(token=saved["token"], mode=saved["mode"])
            if state["mode"]=="member":
                p=api("GET","/me"); state.update(owner="urn:li:person:"+p["id"],owner_name="Personal profile")
        except Exception: pass
    print(f"Open http://{HOST}:{PORT}")
    HTTPServer((HOST,PORT),Handler).serve_forever()
