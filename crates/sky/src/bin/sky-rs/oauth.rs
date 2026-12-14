//! ChatGPT native-app PKCE flow. Endpoints are fixed, never supplied by model output.

use std::collections::BTreeMap;
use std::io::Write;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ring::{digest, signature};
use sky::json::{self, JsonValue};

use super::net;
use super::oauth_store::Session;

const ISSUER: &str = "https://auth.openai.com";
const API: &str = "https://api.openai.com/v1";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const REPLY_CAP: usize = 2_000_000;

fn endpoint(text: &str) -> Result<net::Url, String> {
    net::parse_url(text).filter_https()
}

trait HttpsOnly {
    fn filter_https(self) -> Result<net::Url, String>;
}

impl HttpsOnly for Result<net::Url, String> {
    fn filter_https(self) -> Result<net::Url, String> {
        self.and_then(|url| {
            if url.https {
                Ok(url)
            } else {
                Err("expected an HTTPS endpoint".into())
            }
        })
    }
}

#[derive(Debug)]
pub struct TokenError {
    pub status: u16,
    detail: String,
}

impl From<String> for TokenError {
    fn from(detail: String) -> Self {
        Self {
            status: 503,
            detail,
        }
    }
}

impl From<TokenError> for String {
    fn from(error: TokenError) -> Self {
        error.detail
    }
}

impl TokenError {
    fn upstream(status: u16) -> Self {
        let downstream = match status {
            400 | 401 => 401,
            403 | 429 | 503 | 504 => status,
            _ => 502,
        };
        Self {
            status: downstream,
            detail: format!("OpenAI HTTP {status}"),
        }
    }
}

fn document(
    method: &str,
    url: &net::Url,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<JsonValue, TokenError> {
    let deadline = Instant::now() + Duration::from_secs(25);
    let mut response =
        net::exchange(method, url, headers, body, deadline).map_err(|error| TokenError {
            status: error.status(),
            detail: "Cannot reach OpenAI".into(),
        })?;
    if !(200..300).contains(&response.status) {
        return Err(TokenError::upstream(response.status));
    }
    let data = response
        .read_to_end(REPLY_CAP)
        .map_err(|error| TokenError {
            status: net::classify(&error).status(),
            detail: "Cannot read OpenAI reply".into(),
        })?;
    if data.is_empty() {
        return Ok(JsonValue::Null);
    }
    json::parse_control(std::str::from_utf8(&data).map_err(|_| TokenError {
        status: 502,
        detail: "Invalid OpenAI JSON".into(),
    })?)
    .map_err(|_| TokenError {
        status: 502,
        detail: "Invalid OpenAI JSON".into(),
    })
}

fn post_form(url: &net::Url, fields: &[(&str, &str)]) -> Result<JsonValue, TokenError> {
    let owned: Vec<(String, String)> = fields
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    let body = net::form_encode(&owned);
    let headers = vec![(
        "content-type".to_string(),
        "application/x-www-form-urlencoded".to_string(),
    )];
    document("POST", url, &headers, &body)
}

pub(super) fn now() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|v| v.as_secs())
        .map_err(|_| "Invalid clock".into())
}

pub(super) fn random() -> Result<String, String> {
    let mut bytes = [0; 48];
    sky::secutil::fill_random(&mut bytes).map_err(|_| "Secure randomness unavailable")?;
    Ok(sky::b64::encode_url_safe(&bytes))
}

fn string<'a>(obj: &'a JsonValue, key: &str) -> Result<&'a str, String> {
    obj.get(key)
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Missing OAuth field {key}"))
}

fn set(object: &mut JsonValue, key: &str, value: JsonValue) {
    if let JsonValue::Object(fields) = object {
        if let Some((_, slot)) = fields.iter_mut().find(|(name, _)| name == key) {
            *slot = value;
        } else {
            fields.push((key.to_string(), value));
        }
    }
}

fn checked_tokens(data: &JsonValue, initial: bool) -> Result<JsonValue, String> {
    if !string(data, "token_type")?.eq_ignore_ascii_case("bearer") {
        return Err("Expected bearer token".into());
    }
    let mut update = JsonValue::Object(vec![]);
    for key in ["access_token", "refresh_token"] {
        let token = string(data, key)?;
        if !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("Invalid OAuth token".into());
        }
        set(&mut update, key, JsonValue::String(token.into()));
    }
    let ttl = data
        .get("expires_in")
        .and_then(JsonValue::as_u64)
        .filter(|v| *v > 0)
        .ok_or("Invalid token lifetime")?;
    let expires_at = now()?.checked_add(ttl).ok_or("Invalid expiry")?;
    set(
        &mut update,
        "expires_at",
        JsonValue::Number(expires_at.to_string()),
    );
    if initial || data.get("scope").is_some() {
        let scopes: Vec<String> = string(data, "scope")?
            .split_ascii_whitespace()
            .map(str::to_string)
            .collect();
        if !["resource.invoke", "chatgpt.tokens.use.direct"]
            .iter()
            .all(|s| scopes.iter().any(|have| have == s))
        {
            return Err("ChatGPT plan scopes were not granted".into());
        }
        set(
            &mut update,
            "scopes",
            JsonValue::Array(scopes.into_iter().map(JsonValue::String).collect()),
        );
    }
    Ok(update)
}

fn identity(jwt: &str, keys: &JsonValue, client_id: &str, nonce: &str) -> Result<String, String> {
    let bad = "Invalid OpenAI ID token";
    let parts: Vec<_> = jwt.split('.').collect();
    if parts.len() != 3 {
        return Err(bad.into());
    }
    let decode = |s: &str| sky::b64::decode_url_safe(s).map_err(|_| bad);
    let header: JsonValue =
        json::parse_control(std::str::from_utf8(&decode(parts[0])?).map_err(|_| bad)?)
            .map_err(|_| bad)?;
    let kid = string(&header, "kid")?;
    if header.get("alg").and_then(JsonValue::as_str) != Some("RS256") {
        return Err(bad.into());
    }
    let key_rows = keys.get("keys").and_then(JsonValue::as_array).ok_or(bad)?;
    let mut matches = key_rows.iter().filter(|k| {
        k.get("kid").and_then(JsonValue::as_str) == Some(kid)
            && k.get("kty").and_then(JsonValue::as_str) == Some("RSA")
            && k.get("use").is_none_or(|v| v.as_str() == Some("sig"))
            && k.get("alg").is_none_or(|v| v.as_str() == Some("RS256"))
    });
    let key = matches.next().ok_or(bad)?;
    if matches.next().is_some() {
        return Err(bad.into());
    }
    let rsa = signature::RsaPublicKeyComponents {
        n: &decode(string(key, "n")?)?,
        e: &decode(string(key, "e")?)?,
    };
    let (signed, _) = jwt.rsplit_once('.').ok_or(bad)?;
    rsa.verify(
        &signature::RSA_PKCS1_2048_8192_SHA256,
        signed.as_bytes(),
        &decode(parts[2])?,
    )
    .map_err(|_| bad)?;
    let claims: JsonValue =
        json::parse_control(std::str::from_utf8(&decode(parts[1])?).map_err(|_| bad)?)
            .map_err(|_| bad)?;
    let aud = claims.get("aud");
    let permitted = aud.and_then(JsonValue::as_str) == Some(client_id)
        || aud.and_then(JsonValue::as_array).is_some_and(|ids| {
            ids.iter().any(|v| v.as_str() == Some(client_id))
                && (ids.len() == 1
                    || claims.get("azp").and_then(JsonValue::as_str) == Some(client_id))
        });
    if !permitted
        || claims
            .get("azp")
            .and_then(JsonValue::as_str)
            .is_some_and(|v| v != client_id)
        || claims.get("iss").and_then(JsonValue::as_str) != Some(ISSUER)
        || claims.get("nonce").and_then(JsonValue::as_str) != Some(nonce)
        || claims.get("exp").and_then(JsonValue::as_u64).unwrap_or(0) <= now()?
    {
        return Err(bad.into());
    }
    Ok(string(&claims, "sub")?.into())
}

fn open_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut cmd = Command::new("/usr/bin/open");
    #[cfg(target_os = "linux")]
    let mut cmd = Command::new("/usr/bin/xdg-open");
    #[cfg(windows)]
    let mut cmd = {
        let root = std::env::var_os("SystemRoot").ok_or("Missing SystemRoot")?;
        let mut cmd = Command::new(Path::new(&root).join("System32/rundll32.exe"));
        cmd.arg("url.dll,FileProtocolHandler");
        cmd
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    return Err("Browser sign-in is unsupported on this platform".into());
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    {
        let mut child = cmd
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "Cannot open sign-in browser; use a desktop session")?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

fn callback(socket: &mut TcpStream, host: &str, state: &str) -> Option<BTreeMap<String, String>> {
    let head = net::read_request_head(socket, 16384).ok()?;
    if head.method != "GET" {
        return None;
    }
    let mut hosts = head.headers.iter().filter(|(name, _)| name == "host");
    if hosts.next().map(|(_, value)| value.as_slice()) != Some(host.as_bytes())
        || hosts.next().is_some()
    {
        return None;
    }
    let query = head.path.strip_prefix("/auth/callback?")?;
    let pairs = net::query_fields(query, 20).ok()?;
    let mut fields = BTreeMap::new();
    for (name, value) in pairs {
        if fields.insert(name, value).is_some() {
            return None;
        }
    }
    if !sky::secutil::ct_eq(fields.get("state")?.as_bytes(), state.as_bytes())
        || !(fields.contains_key("code") || fields.contains_key("error"))
    {
        return None;
    }
    let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\nReturn to Sky to finish.");
    Some(fields)
}

pub fn login(base: &Path, change: bool) -> Result<(), String> {
    login_mode(base, change, false)
}

pub(super) fn listen() -> Result<(TcpListener, String), String> {
    let listener =
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| "Cannot bind sign-in callback")?;
    listener
        .set_nonblocking(true)
        .map_err(|_| "Cannot configure sign-in callback")?;
    let host = listener
        .local_addr()
        .map_err(|_| "Missing callback address")?
        .to_string();
    Ok((listener, host))
}

pub(super) fn authorize(
    listener: TcpListener,
    host: &str,
    url: &str,
    state: &str,
    headless: bool,
) -> Result<BTreeMap<String, String>, String> {
    if headless {
        let port = listener
            .local_addr()
            .map_err(|_| "Missing callback address")?
            .port();
        eprintln!(
            "On your desktop, first forward the callback if Sky runs remotely:\nssh -N -o ExitOnForwardFailure=yes -L {host}:{host} YOUR_SSH_HOST\nOpen this private URL within 180 seconds (loopback port {port}):\n{url}"
        );
    } else {
        eprintln!("Continue in your browser.");
        open_browser(url)?;
    }
    let deadline = Instant::now() + Duration::from_secs(180);
    let fields = loop {
        if Instant::now() >= deadline {
            return Err("OAuth sign-in timed out".into());
        }
        match listener.accept() {
            Ok((mut socket, _)) => {
                if socket.set_nonblocking(false).is_err()
                    || socket
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .is_err()
                    || socket
                        .set_write_timeout(Some(Duration::from_secs(3)))
                        .is_err()
                {
                    continue;
                }
                let _ = socket.set_write_timeout(Some(Duration::from_secs(3)));
                if let Some(fields) = callback(&mut socket, host, state) {
                    break fields;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return Err("Callback listener failed".into()),
        }
    };
    if fields.contains_key("error") {
        return Err("OAuth sign-in was declined".into());
    }
    Ok(fields)
}

pub fn login_mode(base: &Path, change: bool, headless: bool) -> Result<(), String> {
    let session = Session::open(base)?;
    let mut current = session.load()?;
    if change {
        if current
            .get("refresh_token")
            .is_some_and(|v| v.as_str().is_some())
        {
            return Err("Sign out before changing accounts".into());
        }
        current = JsonValue::Object(vec![]);
    }
    let (state, nonce, verifier) = (random()?, random()?, random()?);
    let challenge =
        sky::b64::encode_url_safe(digest::digest(&digest::SHA256, verifier.as_bytes()).as_ref());
    let (listener, host) = listen()?;
    let redirect = format!("http://{host}/auth/callback");
    let saved_id = current
        .get("client_id")
        .and_then(JsonValue::as_str)
        .map(str::to_string);
    let host_id = session.host_id()?;
    let mut pairs: Vec<(String, String)> = vec![
        (
            "client_id".into(),
            saved_id
                .clone()
                .unwrap_or_else(|| "dynamic_agent_client".into()),
        ),
        ("response_type".into(), "code".into()),
        ("redirect_uri".into(), redirect.clone()),
        ("scope".into(), SCOPE.into()),
        ("resource".into(), API.into()),
        ("state".into(), state.clone()),
        ("nonce".into(), nonce.clone()),
        ("ext_agent_host_id".into(), host_id),
        ("code_challenge_method".into(), "S256".into()),
        ("code_challenge".into(), challenge),
    ];
    if saved_id.is_none() {
        pairs.push(("agent_name_hint".into(), "Sky".into()));
    }
    let query =
        String::from_utf8(net::form_encode(&pairs)).map_err(|_| "Invalid authorize query")?;
    let url = format!("{ISSUER}/api/accounts/authorize?{query}");
    let fields = authorize(listener, &host, &url, &state, headless)?;
    let id = fields
        .get("client_id")
        .map(String::as_str)
        .or(saved_id.as_deref())
        .ok_or("Missing client registration")?
        .to_string();
    let suffix = id
        .strip_prefix("oaiapp_")
        .ok_or("Invalid client registration")?;
    if suffix.is_empty()
        || !suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        || saved_id.as_deref().is_some_and(|old| old != id)
    {
        return Err("Unexpected client registration".into());
    }
    let token = post_form(
        &endpoint(TOKEN)?,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", &id),
            (
                "code",
                fields
                    .get("code")
                    .map(String::as_str)
                    .ok_or("Missing authorization code")?,
            ),
            ("code_verifier", &verifier),
            ("redirect_uri", &redirect),
            ("resource", API),
        ],
    )?;
    let jwks = document(
        "GET",
        &endpoint(&format!("{ISSUER}/.well-known/jwks.json"))?,
        &[],
        &[],
    )?;
    let jwt = string(&token, "id_token")?;
    let subject = identity(jwt, &jwks, &id, &nonce)?;
    if current
        .get("subject")
        .and_then(JsonValue::as_str)
        .is_some_and(|s| s != subject)
    {
        return Err("Choose the original account".into());
    }
    let mut creds = checked_tokens(&token, true)?;
    set(&mut creds, "client_id", JsonValue::String(id));
    set(&mut creds, "id_token", JsonValue::String(jwt.into()));
    set(&mut creds, "subject", JsonValue::String(subject));
    session.save(&creds)
}

pub fn access_token_sync(base: &Path) -> Result<String, TokenError> {
    let session = Session::open(base)?;
    let mut creds = session.load()?;
    if creds
        .get("expires_at")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0)
        > now()? + 90
    {
        return Ok(string(&creds, "access_token")?.into());
    }
    let refresh = string(&creds, "refresh_token").map_err(|_| TokenError {
        status: 401,
        detail: "Run chatgpt-login first".into(),
    })?;
    let data = post_form(
        &endpoint(TOKEN)?,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh),
            ("client_id", string(&creds, "client_id")?),
            ("resource", API),
        ],
    )?;
    let changes = checked_tokens(&data, false).map_err(|detail| TokenError {
        status: 502,
        detail,
    })?;
    if let JsonValue::Object(rows) = changes {
        for (key, value) in rows {
            set(&mut creds, &key, value);
        }
    }
    session.save(&creds)?;
    Ok(string(&creds, "access_token")?.into())
}

pub fn models(base: &Path) -> Result<Vec<String>, String> {
    let token = access_token_sync(base)?;
    let headers = vec![("authorization".to_string(), format!("Bearer {token}"))];
    let doc = document("GET", &endpoint(&format!("{API}/models"))?, &headers, &[])?;
    let rows = doc
        .get("models")
        .and_then(JsonValue::as_array)
        .ok_or("Invalid ChatGPT model catalog")?;
    Ok(rows
        .iter()
        .filter(|r| r.get("visibility").and_then(JsonValue::as_str) == Some("list"))
        .filter_map(|r| r.get("slug").and_then(JsonValue::as_str))
        .map(str::to_owned)
        .collect())
}

pub const PREFERRED_MODEL: &str = "gpt-6-luna";

pub fn select_model(catalog: &[String], requested: Option<&str>) -> Result<String, String> {
    let available = |name: &str| catalog.iter().any(|m| m == name);
    if let Some(name) = requested {
        return available(name)
            .then(|| name.to_owned())
            .ok_or_else(|| format!("Model {name} is not listed for this account"));
    }
    [PREFERRED_MODEL, "gpt-6.1-terra"]
        .into_iter()
        .find(|name| available(name))
        .map(str::to_owned)
        .ok_or_else(|| {
            "Luna and Terra are unavailable. Choose a listed model explicitly with --model (see chatgpt-models)"
                .into()
        })
}

pub fn check_model(base: &Path, model: &str) -> Result<(), String> {
    select_model(&models(base)?, Some(model)).map(|_| ())
}

pub fn logout(base: &Path) -> Result<bool, String> {
    let session = Session::open(base)?;
    let creds = session.load()?;
    let Some(token) = creds.get("refresh_token").and_then(JsonValue::as_str) else {
        return Ok(creds
            .get("remote_revocation_confirmed")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false));
    };
    let id = string(&creds, "client_id")?;
    let confirmed = (|| -> Result<(), String> {
        let discovery = document(
            "GET",
            &endpoint(&format!("{ISSUER}/.well-known/openid-configuration"))?,
            &[],
            &[],
        )?;
        let url = endpoint(string(&discovery, "revocation_endpoint")?)?;
        let origin = if url.port == 443 {
            format!("https://{}", url.host)
        } else {
            format!("https://{}:{}", url.host, url.port)
        };
        if origin != ISSUER {
            return Err("Unexpected revocation issuer".into());
        }
        post_form(
            &url,
            &[
                ("token", token),
                ("client_id", id),
                ("token_type_hint", "refresh_token"),
            ],
        )?;
        Ok(())
    })()
    .is_ok();
    let mut cleared = JsonValue::Object(vec![]);
    set(
        &mut cleared,
        "remote_revocation_confirmed",
        JsonValue::Bool(confirmed),
    );
    set(&mut cleared, "client_id", JsonValue::String(id.into()));
    if let Some(subject) = creds.get("subject").cloned() {
        set(&mut cleared, "subject", subject);
    }
    session.save(&cleared)?;
    Ok(confirmed)
}

#[cfg(test)]
mod audit_session_tests {
    use super::super::util;
    use super::*;
    #[test]
    fn chatgpt_grant_and_refresh_preserve_required_scopes() {
        let grant = json::parse_control(r#"{"token_type":"Bearer","access_token":"sample","refresh_token":"offline","expires_in":3600,"scope":"resource.invoke chatgpt.tokens.use.direct"}"#).unwrap();
        let initial = checked_tokens(&grant, true).unwrap();
        assert_eq!(string(&initial, "access_token").unwrap(), "sample");
        assert_eq!(initial.get("scopes").unwrap().as_array().unwrap().len(), 2);
        let rotated = json::parse_control(r#"{"token_type":"Bearer","access_token":"new","refresh_token":"rotated","expires_in":1800}"#).unwrap();
        assert!(checked_tokens(&rotated, true).is_err());
        let update = checked_tokens(&rotated, false).unwrap();
        assert_eq!(string(&update, "refresh_token").unwrap(), "rotated");
        assert!(update.get("scopes").is_none());
        assert!(update.get("expires_at").unwrap().as_u64().unwrap() > now().unwrap());
    }

    #[test]
    fn chatgpt_catalog_prefers_luna_then_terra_and_requires_explicit_sol() {
        let catalog: Vec<String> = ["gpt-6.2-sol", "gpt-6.1-sol", "gpt-6.1-terra", "gpt-6-luna"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(select_model(&catalog, None).unwrap(), "gpt-6-luna");
        assert_eq!(select_model(&catalog[..3], None).unwrap(), "gpt-6.1-terra");
        assert!(
            select_model(&catalog[..2], None)
                .unwrap_err()
                .contains("--model")
        );
        assert_eq!(
            select_model(&catalog[..2], Some("gpt-6.2-sol")).unwrap(),
            "gpt-6.2-sol"
        );
        assert!(select_model(&catalog[..2], Some("gpt-6-luna")).is_err());
    }

    #[test]
    fn logout_repeats_only_recorded_revocation_status() {
        let dir = util::TempDir::new().unwrap();
        assert!(!logout(dir.path()).unwrap());
        for confirmed in [false, true] {
            Session::open(dir.path())
                .unwrap()
                .save(&util::obj(vec![(
                    "remote_revocation_confirmed",
                    JsonValue::Bool(confirmed),
                )]))
                .unwrap();
            for _ in 0..2 {
                assert_eq!(logout(dir.path()).unwrap(), confirmed);
            }
        }
    }

    #[test]
    fn oauth_distinguishes_storage_auth_and_upstream_status() {
        let dir = util::TempDir::new().unwrap();
        assert_eq!(access_token_sync(dir.path()).unwrap_err().status, 401);
        assert_eq!(
            access_token_sync(&dir.path().join("missing-install"))
                .unwrap_err()
                .status,
            503
        );
        for (upstream, expected) in [
            (400, 401),
            (401, 401),
            (403, 403),
            (429, 429),
            (500, 502),
            (503, 503),
            (504, 504),
        ] {
            assert_eq!(TokenError::upstream(upstream).status, expected);
        }
    }
}
