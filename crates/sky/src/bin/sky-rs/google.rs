//! Google Desktop OAuth with PKCE. The endpoint is derived from validated
//! project and location, including on reload, before using an access token.
use super::{
    net, oauth,
    oauth_store::Session,
    util::{self, n, obj, s},
};
use sky::json::{self, JsonValue};
use std::{
    path::Path,
    time::{Duration, Instant},
};

fn component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}
pub fn endpoint(project: &str, location: &str) -> Result<String, String> {
    if !component(project) || !component(location) {
        return Err("Invalid Google project or location".into());
    }
    let prefix = if location == "global" {
        String::new()
    } else {
        format!("{location}-")
    };
    Ok(format!(
        "https://{prefix}aiplatform.googleapis.com/v1beta1/projects/{project}/locations/{location}/endpoints/openapi"
    ))
}
pub fn validate(url: &str) -> Result<(), String> {
    let parts: Vec<_> = url.split('/').collect();
    if parts.len() != 10 || endpoint(parts[5], parts[7])? != url {
        return Err("Invalid Vertex AI endpoint".into());
    }
    Ok(())
}
fn client() -> Result<(String, String), String> {
    let id = std::env::var("SKY_GOOGLE_CLIENT_ID")
        .map_err(|_| "Set SKY_GOOGLE_CLIENT_ID for your Desktop OAuth client")?;
    let secret =
        std::env::var("SKY_GOOGLE_CLIENT_SECRET").map_err(|_| "Set SKY_GOOGLE_CLIENT_SECRET")?;
    if !id.ends_with(".apps.googleusercontent.com") || secret.is_empty() {
        return Err("Invalid Google Desktop OAuth client".into());
    }
    Ok((id, secret))
}

fn exchange(
    fields: Vec<(&str, &str)>,
    previous: Option<&str>,
    id: &str,
) -> Result<JsonValue, String> {
    let body = net::form_encode(
        &fields
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect::<Vec<_>>(),
    );
    let mut response = net::exchange(
        "POST",
        &net::parse_url("https://oauth2.googleapis.com/token")?,
        &[(
            "content-type".into(),
            "application/x-www-form-urlencoded".into(),
        )],
        &body,
        Instant::now() + Duration::from_secs(25),
    )
    .map_err(|_| "Cannot reach Google OAuth")?;
    if response.status != 200 {
        return Err(format!("Google OAuth HTTP {}", response.status));
    }
    let raw = response
        .read_to_end(65536)
        .map_err(|_| "Cannot read Google OAuth response")?;
    parse_tokens(&raw, previous, id)
}

fn parse_tokens(raw: &[u8], previous: Option<&str>, id: &str) -> Result<JsonValue, String> {
    let doc =
        json::parse_control(std::str::from_utf8(raw).map_err(|_| "Invalid Google OAuth response")?)
            .map_err(|_| "Invalid Google OAuth response")?;
    let access = util::require_str(&doc, "access_token")?;
    let refresh = util::get_str(&doc, "refresh_token")
        .or(previous)
        .filter(|s| !s.is_empty())
        .ok_or("Google did not grant offline access")?;
    let ttl = doc
        .get("expires_in")
        .and_then(JsonValue::as_u64)
        .filter(|v| (61..=86400).contains(v))
        .ok_or("Missing Google expiry")?;
    Ok(obj(vec![
        ("client", s(id)),
        ("access", s(access)),
        ("refresh", s(refresh)),
        ("expires", n(oauth::now()? + ttl)),
    ]))
}

pub fn login(base: &Path, headless: bool) -> Result<(), String> {
    let (id, secret) = client()?;
    let (listener, host) = oauth::listen()?;
    let redirect = format!("http://{host}/auth/callback");
    let state = oauth::random()?;
    let verifier = oauth::random()?;
    let challenge = sky::b64::encode_url_safe(
        ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()).as_ref(),
    );
    let query = net::form_encode(&[
        ("client_id".into(), id.clone()),
        ("response_type".into(), "code".into()),
        ("redirect_uri".into(), redirect.clone()),
        ("state".into(), state.clone()),
        (
            "scope".into(),
            "https://www.googleapis.com/auth/cloud-platform".into(),
        ),
        ("access_type".into(), "offline".into()),
        ("prompt".into(), "consent".into()),
        ("code_challenge_method".into(), "S256".into()),
        ("code_challenge".into(), challenge),
    ]);
    let url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?{}",
        String::from_utf8(query).map_err(|_| "Invalid OAuth query")?
    );
    let params = oauth::authorize(listener, &host, &url, &state, headless)?;
    let code = params.get("code").ok_or("Missing Google code")?;
    let row = exchange(
        vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", &id),
            ("client_secret", &secret),
            ("redirect_uri", &redirect),
            ("code_verifier", &verifier),
        ],
        None,
        &id,
    )?;
    let session = Session::open(base)?;
    let mut profiles = session.profiles()?;
    util::set_field(&mut profiles, "google", row);
    session.save_profiles(&profiles)
}
pub fn token(base: &Path) -> Result<String, String> {
    let session = Session::open(base)?;
    let mut profiles = session.profiles()?;
    let row = profiles
        .get("google")
        .ok_or("Use login --provider google")?;
    if row.get("expires").and_then(JsonValue::as_u64).unwrap_or(0) > oauth::now()? + 60 {
        return util::require_str(row, "access");
    }
    let (id, secret) = client()?;
    if util::get_str(row, "client") != Some(&id) {
        return Err("Google client changed; sign in again".into());
    }
    let refresh = util::require_str(row, "refresh")?;
    let updated = exchange(
        vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh),
            ("client_id", &id),
            ("client_secret", &secret),
        ],
        Some(&refresh),
        &id,
    )?;
    let access = util::require_str(&updated, "access")?;
    util::set_field(&mut profiles, "google", updated);
    session.save_profiles(&profiles)?;
    Ok(access)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn google_offline_grant_and_refresh() {
        let initial = br#"{"access_token":"sample","refresh_token":"offline","expires_in":3600}"#;
        let renewed = br#"{"access_token":"new","expires_in":1800}"#;
        let first = parse_tokens(initial, None, "desktop").unwrap();
        assert_eq!(util::get_str(&first, "client"), Some("desktop"));
        assert_eq!(util::get_str(&first, "refresh"), Some("offline"));
        assert!(parse_tokens(renewed, None, "desktop").is_err());
        let next = parse_tokens(renewed, util::get_str(&first, "refresh"), "desktop").unwrap();
        assert_eq!(util::get_str(&next, "access"), Some("new"));
        assert_eq!(util::get_str(&next, "refresh"), Some("offline"));
        assert!(next.get("expires").unwrap().as_u64().unwrap() > oauth::now().unwrap());
    }

    #[test]
    fn only_derived_vertex_endpoints_can_receive_a_token() {
        for region in ["global", "us-central1"] {
            let url = endpoint("sky-project", region).unwrap();
            assert!(validate(&url).is_ok());
            assert!(validate(&url.replace("googleapis.com", "example.org")).is_err());
            assert!(validate(&(url + "/extra")).is_err());
        }
        assert!(endpoint("test/another", "us-west1").is_err());
        assert!(endpoint("test", "foo.example").is_err());
    }
}
