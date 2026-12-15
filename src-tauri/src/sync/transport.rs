//! Transport abstraction + Microsoft Graph OneDrive AppFolder (`Files.ReadWrite.AppFolder`)
//! implementation, plus OAuth2 PKCE token exchange & refresh.
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;

pub const MS_AUTH_URL: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";
pub const MS_TOKEN_URL: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/token";
pub const MS_SCOPES: &str = "Files.ReadWrite.AppFolder offline_access User.Read";
pub const GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0";
const GRAPH_APPROOT: &str = "https://graph.microsoft.com/v1.0/me/drive/special/approot";
const SIMPLE_UPLOAD_LIMIT: usize = 3_500_000;
const UPLOAD_CHUNK_SIZE: usize = 3_276_800; // Multiple of 320 KiB required by Microsoft Graph

#[derive(Clone, Debug)]
pub struct RemoteItem {
    pub name: String,
    pub etag: String,
    #[allow(dead_code)]
    pub size: u64,
}

#[derive(Clone, Debug)]
pub struct RemoteFile {
    pub etag: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug)]
pub enum TransportError {
    Unauthorized,
    NotFound,
    Network(String),
    Api(u16, String),
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized => write!(f, "OneDrive session expired — please sign in again."),
            Self::NotFound => write!(f, "File not found on OneDrive."),
            Self::Network(s) => write!(f, "Network error: {s}"),
            Self::Api(code, msg) => write!(f, "OneDrive error ({code}): {msg}"),
        }
    }
}

impl std::error::Error for TransportError {}

pub trait SyncTransport: Send + Sync {
    fn get_file(&self, path: &str) -> Result<RemoteFile, TransportError>;
    fn put_file(&self, path: &str, bytes: &[u8]) -> Result<String, TransportError>;
    fn list_folder(&self, folder: &str) -> Result<Vec<RemoteItem>, TransportError>;
}

#[derive(Deserialize, Clone, Debug)]
pub struct TokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default = "default_expires")]
    pub expires_in: i64,
}

fn default_expires() -> i64 {
    3600
}

fn http_client() -> anyhow::Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(45))
        .user_agent(concat!("Seda/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| anyhow::anyhow!("HTTP client error: {}", e.without_url()))
}

/// Strip URLs (which may contain pre-authenticated `tempauth`/`sig` capability query parameters)
/// from `reqwest::Error` before returning or writing to logs/diagnostics.
fn sanitize_net_err(e: reqwest::Error) -> String {
    e.without_url().to_string()
}

/// Official Microsoft Graph / OneDrive / SharePoint host suffixes allowed for pre-authenticated
/// `downloadUrl`, `uploadUrl`, and `/content` 302 targets. Rejects arbitrary HTTPS hosts, IP
/// literals, non-443 ports, and embedded userinfo to prevent SSRF and token redirection.
const ALLOWED_MS_STORAGE_SUFFIXES: &[&str] = &[
    "graph.microsoft.com",
    "onedrive.com",
    "1drv.com",
    "livefilestore.com",
    "storage.live.com",
    "microsoftpersonalcontent.com",
    "sharepoint.com",
    "sharepoint.us",
    "sharepoint.de",
    "sharepoint.cn",
    "sharepoint-df.com",
    "svc.ms",
];

fn host_matches_suffix(host: &str, suffix: &str) -> bool {
    host == suffix
        || (host.len() > suffix.len()
            && host.ends_with(suffix)
            && host.as_bytes()[host.len() - suffix.len() - 1] == b'.')
}

pub(crate) fn validate_ms_storage_url(raw: &str) -> Result<reqwest::Url, TransportError> {
    let url = reqwest::Url::parse(raw)
        .map_err(|_| TransportError::Api(400, "invalid OneDrive storage URL".into()))?;
    if url.scheme() != "https" {
        return Err(TransportError::Api(400, "OneDrive storage URL must use HTTPS".into()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(TransportError::Api(400, "OneDrive storage URL must not contain credentials".into()));
    }
    if !matches!(url.port(), None | Some(443)) {
        return Err(TransportError::Api(400, "OneDrive storage URL must use standard HTTPS port".into()));
    }
    let Some(host) = url.host_str() else {
        return Err(TransportError::Api(400, "OneDrive storage URL missing host".into()));
    };
    let host_lc = host.trim_end_matches('.').to_ascii_lowercase();
    if host_lc.parse::<std::net::IpAddr>().is_ok() {
        return Err(TransportError::Api(400, "OneDrive storage URL must not target an IP literal".into()));
    }
    if !ALLOWED_MS_STORAGE_SUFFIXES.iter().any(|s| host_matches_suffix(&host_lc, s)) {
        return Err(TransportError::Api(400, "OneDrive storage URL host is outside Microsoft domains".into()));
    }
    Ok(url)
}

pub(crate) fn validate_graph_url(raw: &str) -> Result<reqwest::Url, TransportError> {
    let url = reqwest::Url::parse(raw)
        .map_err(|_| TransportError::Api(400, "invalid Graph URL".into()))?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || !matches!(url.port(), None | Some(443))
        || url.host_str().map(|h| h.trim_end_matches('.').to_ascii_lowercase()).as_deref() != Some("graph.microsoft.com")
    {
        return Err(TransportError::Api(400, "unexpected pagination host".into()));
    }
    Ok(url)
}

pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "%{b:02X}");
            }
        }
    }
    out
}

pub fn build_authorize_url(client_id: &str, redirect_uri: &str, state: &str, challenge: &str) -> String {
    format!(
        "{MS_AUTH_URL}?client_id={}&response_type=code&redirect_uri={}&response_mode=query&scope={}&state={}&code_challenge={}&code_challenge_method=S256&prompt=select_account",
        url_encode(client_id),
        url_encode(redirect_uri),
        url_encode(MS_SCOPES),
        url_encode(state),
        url_encode(challenge),
    )
}

fn parse_oauth_error(status: u16, body: &str) -> String {
    #[derive(Deserialize)]
    struct ErrBody {
        error: Option<String>,
        error_description: Option<String>,
    }
    if let Ok(e) = serde_json::from_str::<ErrBody>(body) {
        if let Some(desc) = e.error_description {
            let short = desc.lines().next().unwrap_or(&desc);
            return format!("{}: {short}", e.error.unwrap_or_else(|| format!("HTTP {status}")));
        }
        if let Some(code) = e.error {
            return code;
        }
    }
    format!("HTTP {status}")
}

pub fn exchange_code(client_id: &str, redirect_uri: &str, code: &str, verifier: &str) -> anyhow::Result<TokenResponse> {
    let client = http_client()?;
    let resp = client
        .post(MS_TOKEN_URL)
        .form(&[
            ("client_id", client_id),
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
            ("scope", MS_SCOPES),
        ])
        .send()
        .map_err(|e| anyhow::anyhow!("Could not reach Microsoft sign-in: {}", sanitize_net_err(e)))?;
    let status = resp.status().as_u16();
    let body = resp.text().unwrap_or_default();
    if status < 200 || status >= 300 {
        anyhow::bail!("Microsoft sign-in failed: {}", parse_oauth_error(status, &body));
    }
    serde_json::from_str(&body).map_err(|e| anyhow::anyhow!("Invalid token response: {e}"))
}

pub fn refresh_access_token(client_id: &str, refresh_token: &str) -> Result<TokenResponse, TransportError> {
    let client = http_client().map_err(|e| TransportError::Network(e.to_string()))?;
    let resp = client
        .post(MS_TOKEN_URL)
        .form(&[
            ("client_id", client_id),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("scope", MS_SCOPES),
        ])
        .send()
        .map_err(|e| TransportError::Network(sanitize_net_err(e)))?;
    let status = resp.status().as_u16();
    let body = resp.text().unwrap_or_default();
    if status == 400 || status == 401 {
        if body.contains("invalid_grant") || body.contains("interaction_required") {
            return Err(TransportError::Unauthorized);
        }
        return Err(TransportError::Api(status, parse_oauth_error(status, &body)));
    }
    if !(200..300).contains(&status) {
        return Err(TransportError::Api(status, parse_oauth_error(status, &body)));
    }
    serde_json::from_str(&body).map_err(|e| TransportError::Api(status, format!("bad token json: {e}")))
}

pub fn fetch_profile(access_token: &str) -> anyhow::Result<(String, String)> {
    #[derive(Deserialize)]
    struct Me {
        #[serde(rename = "displayName", default)]
        display_name: String,
        #[serde(default)]
        mail: Option<String>,
        #[serde(rename = "userPrincipalName", default)]
        upn: Option<String>,
    }
    let client = http_client()?;
    let resp = client
        .get(format!("{GRAPH_BASE}/me?$select=displayName,mail,userPrincipalName"))
        .bearer_auth(access_token)
        .send()
        .map_err(|e| anyhow::anyhow!("Could not load Microsoft profile: {}", sanitize_net_err(e)))?;
    if !resp.status().is_success() {
        return Ok(("OneDrive user".into(), String::new()));
    }
    let me: Me = resp.json().unwrap_or(Me { display_name: String::new(), mail: None, upn: None });
    let email = me.mail.filter(|s| !s.is_empty()).or(me.upn).unwrap_or_default();
    let name = if me.display_name.trim().is_empty() { email.clone() } else { me.display_name };
    Ok((name, email))
}

/// Validate a safe relative AppFolder path (e.g. `vault.json`, `meetings/uuid.json`).
fn sanitize_rel_path(path: &str) -> Result<String, TransportError> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return Err(TransportError::Api(400, "empty path".into()));
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(TransportError::Api(400, format!("unsafe sync path segment: {seg}")));
        }
        parts.push(seg);
    }
    Ok(parts.join("/"))
}

pub type TokenProvider = Arc<dyn Fn(bool) -> Result<String, TransportError> + Send + Sync>;

pub struct OneDriveTransport {
    client: reqwest::blocking::Client,
    token: TokenProvider,
}

impl OneDriveTransport {
    pub fn new(token: TokenProvider) -> anyhow::Result<Self> {
        Ok(Self { client: http_client()?, token })
    }

    fn send_with_retry<F>(&self, mut build: F) -> Result<reqwest::blocking::Response, TransportError>
    where
        F: FnMut(&reqwest::blocking::Client, &str) -> reqwest::blocking::RequestBuilder,
    {
        let mut force_refresh = false;
        let mut refreshed_once = false;
        for attempt in 0..3 {
            let tok = (self.token)(force_refresh)?;
            force_refresh = false;
            let resp = build(&self.client, &tok).send().map_err(|e| TransportError::Network(sanitize_net_err(e)))?;
            let status = resp.status().as_u16();
            if status == 401 && !refreshed_once {
                refreshed_once = true;
                force_refresh = true;
                continue;
            }
            if (status == 429 || status == 503 || status == 504) && attempt < 2 {
                let wait_secs = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(2u64 << attempt)
                    .min(15);
                std::thread::sleep(Duration::from_secs(wait_secs));
                continue;
            }
            return Ok(resp);
        }
        Err(TransportError::Network("OneDrive temporarily unavailable after retries.".into()))
    }

    fn upload_large(&self, safe_path: &str, bytes: &[u8]) -> Result<String, TransportError> {
        #[derive(Deserialize)]
        struct Session {
            #[serde(rename = "uploadUrl")]
            upload_url: String,
        }
        let url = format!("{GRAPH_APPROOT}:/{safe_path}:/createUploadSession");
        let resp = self.send_with_retry(|c, tok| {
            c.post(&url)
                .bearer_auth(tok)
                .json(&serde_json::json!({ "item": { "@microsoft.graph.conflictBehavior": "replace" } }))
        })?;
        let status = resp.status().as_u16();
        if status == 401 {
            return Err(TransportError::Unauthorized);
        }
        if !(200..300).contains(&status) {
            return Err(TransportError::Api(status, resp.text().unwrap_or_default()));
        }
        let session: Session = resp.json().map_err(|e| TransportError::Api(status, sanitize_net_err(e)))?;
        let upload_url = validate_ms_storage_url(&session.upload_url)?;
        let total = bytes.len();
        let mut offset = 0usize;
        let mut final_etag = String::new();
        while offset < total {
            let end = (offset + UPLOAD_CHUNK_SIZE).min(total);
            let chunk = &bytes[offset..end];
            let range = format!("bytes {offset}-{}/{total}", end - 1);
            let r = self
                .client
                .put(upload_url.clone())
                .header("Content-Range", range)
                .body(chunk.to_vec())
                .send()
                .map_err(|e| TransportError::Network(sanitize_net_err(e)))?;
            let st = r.status().as_u16();
            if !(200..300).contains(&st) {
                return Err(TransportError::Api(st, r.text().unwrap_or_default()));
            }
            if st == 200 || st == 201 {
                #[derive(Deserialize)]
                struct ItemMeta {
                    #[serde(rename = "eTag", default)]
                    etag: String,
                }
                if let Ok(meta) = r.json::<ItemMeta>() {
                    final_etag = meta.etag;
                }
            }
            offset = end;
        }
        Ok(final_etag)
    }
}

impl SyncTransport for OneDriveTransport {
    fn get_file(&self, path: &str) -> Result<RemoteFile, TransportError> {
        let safe = sanitize_rel_path(path)?;
        // First fetch metadata to obtain stable Graph eTag alongside downloadUrl/content.
        #[derive(Deserialize)]
        struct DriveItem {
            #[serde(rename = "eTag", default)]
            etag: String,
            #[serde(rename = "@microsoft.graph.downloadUrl", default)]
            download_url: Option<String>,
        }
        let meta_url = format!("{GRAPH_APPROOT}:/{safe}?$select=id,eTag,@microsoft.graph.downloadUrl");
        let meta_resp = self.send_with_retry(|c, tok| c.get(&meta_url).bearer_auth(tok))?;
        let status = meta_resp.status().as_u16();
        if status == 404 {
            return Err(TransportError::NotFound);
        }
        if status == 401 {
            return Err(TransportError::Unauthorized);
        }
        if !(200..300).contains(&status) {
            return Err(TransportError::Api(status, meta_resp.text().unwrap_or_default()));
        }
        let item: DriveItem = meta_resp.json().map_err(|e| TransportError::Api(status, sanitize_net_err(e)))?;

        let content_resp = if let Some(raw_dl) = item.download_url.as_deref() {
            // Pre-authenticated Microsoft Graph downloadUrl: validate host and do NOT attach bearer token.
            let dl_url = validate_ms_storage_url(raw_dl)?;
            self.client.get(dl_url).send().map_err(|e| TransportError::Network(sanitize_net_err(e)))?
        } else {
            let content_url = format!("{GRAPH_APPROOT}:/{safe}:/content");
            let r = self.send_with_retry(|c, tok| c.get(&content_url).bearer_auth(tok))?;
            if r.status().is_redirection() {
                let loc = r
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| TransportError::Api(502, "missing redirect location".into()))?;
                let dl_url = validate_ms_storage_url(loc)?;
                self.client.get(dl_url).send().map_err(|e| TransportError::Network(sanitize_net_err(e)))?
            } else {
                r
            }
        };
        let cs = content_resp.status().as_u16();
        if cs == 404 {
            return Err(TransportError::NotFound);
        }
        if cs == 401 {
            return Err(TransportError::Unauthorized);
        }
        if !(200..300).contains(&cs) {
            return Err(TransportError::Api(cs, content_resp.text().unwrap_or_default()));
        }
        let bytes = content_resp.bytes().map_err(|e| TransportError::Network(sanitize_net_err(e)))?.to_vec();
        Ok(RemoteFile { etag: item.etag, bytes })
    }

    fn put_file(&self, path: &str, bytes: &[u8]) -> Result<String, TransportError> {
        let safe = sanitize_rel_path(path)?;
        if bytes.len() > SIMPLE_UPLOAD_LIMIT {
            return self.upload_large(&safe, bytes);
        }
        let url = format!("{GRAPH_APPROOT}:/{safe}:/content");
        let resp = self.send_with_retry(|c, tok| {
            c.put(&url)
                .bearer_auth(tok)
                .header("Content-Type", "application/json")
                .body(bytes.to_vec())
        })?;
        let status = resp.status().as_u16();
        if status == 401 {
            return Err(TransportError::Unauthorized);
        }
        if !(200..300).contains(&status) {
            return Err(TransportError::Api(status, resp.text().unwrap_or_default()));
        }
        #[derive(Deserialize)]
        struct PutMeta {
            #[serde(rename = "eTag", default)]
            etag: String,
        }
        let meta: PutMeta = resp.json().unwrap_or(PutMeta { etag: String::new() });
        Ok(meta.etag)
    }

    fn list_folder(&self, folder: &str) -> Result<Vec<RemoteItem>, TransportError> {
        #[derive(Deserialize)]
        struct Page {
            #[serde(default)]
            value: Vec<Entry>,
            #[serde(rename = "@odata.nextLink", default)]
            next_link: Option<String>,
        }
        #[derive(Deserialize)]
        struct Entry {
            #[serde(default)]
            name: String,
            #[serde(rename = "eTag", default)]
            etag: String,
            #[serde(default)]
            size: u64,
            #[serde(default)]
            folder: Option<serde_json::Value>,
        }
        let safe = sanitize_rel_path(folder)?;
        let mut next = Some(format!("{GRAPH_APPROOT}:/{safe}:/children?$select=name,eTag,size,folder&$top=200"));
        let mut items = Vec::new();
        for _ in 0..50 {
            let Some(url) = next.take() else { break };
            let parsed_url = validate_graph_url(&url)?;
            let resp = self.send_with_retry(|c, tok| c.get(parsed_url.clone()).bearer_auth(tok))?;
            let status = resp.status().as_u16();
            if status == 404 {
                return Ok(Vec::new());
            }
            if status == 401 {
                return Err(TransportError::Unauthorized);
            }
            if !(200..300).contains(&status) {
                return Err(TransportError::Api(status, resp.text().unwrap_or_default()));
            }
            let page: Page = resp.json().map_err(|e| TransportError::Api(status, sanitize_net_err(e)))?;
            for entry in page.value {
                if entry.folder.is_none() && !entry.name.is_empty() {
                    items.push(RemoteItem { name: entry.name, etag: entry.etag, size: entry.size });
                }
            }
            next = page.next_link;
        }
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ms_storage_url_allowlist_blocks_ssrf_and_permits_microsoft_hosts() {
        assert!(validate_ms_storage_url("https://public.bn.files.1drv.com/y4m123?tempauth=abc").is_ok());
        assert!(validate_ms_storage_url("https://contoso-my.sharepoint.com/personal/u/_layouts/15/download.aspx").is_ok());
        assert!(validate_ms_storage_url("https://my.microsoftpersonalcontent.com/personal/123").is_ok());
        assert!(validate_ms_storage_url("https://api.onedrive.com/rup/abc").is_ok());

        // SSRF / host confusion / non-443 / userinfo / HTTP must all be rejected
        assert!(validate_ms_storage_url("http://public.bn.files.1drv.com/x").is_err());
        assert!(validate_ms_storage_url("https://127.0.0.1/secret").is_err());
        assert!(validate_ms_storage_url("https://[::1]/secret").is_err());
        assert!(validate_ms_storage_url("https://localhost/secret").is_err());
        assert!(validate_ms_storage_url("https://evil.example/sharepoint.com").is_err());
        assert!(validate_ms_storage_url("https://notsharepoint.com/file").is_err());
        assert!(validate_ms_storage_url("https://user:pass@contoso.sharepoint.com/file").is_err());
        assert!(validate_ms_storage_url("https://contoso.sharepoint.com:8443/file").is_err());
    }

    #[test]
    fn graph_pagination_url_rejects_userinfo_and_foreign_hosts() {
        assert!(validate_graph_url("https://graph.microsoft.com/v1.0/me/drive/items").is_ok());
        assert!(validate_graph_url("https://graph.microsoft.com@evil.example/v1.0/").is_err());
        assert!(validate_graph_url("https://evil.graph.microsoft.com/v1.0/").is_err());
        assert!(validate_graph_url("https://graph.microsoft.com:8443/v1.0/").is_err());
    }
}
