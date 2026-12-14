//! Credentials belong to this installation. Only profile names enter policy/config.
use super::{
    Opts,
    config::ConfigFile,
    google, install, oauth,
    oauth_store::Session,
    provider,
    util::{self, n, obj, s},
};
use sky::json::JsonValue;
use std::{io::Read, path::Path};

pub fn name(text: &str) -> Result<&str, String> {
    if text.is_empty()
        || text.len() > 64
        || !text
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err("Use a short alphanumeric name with optional - or _".into());
    }
    Ok(text)
}
pub fn gateway(kind: &str) -> Result<&'static str, String> {
    match kind {
        "omniroute" => Ok("http://127.0.0.1:20128/v1"),
        "omp" => Ok("http://127.0.0.1:4000/v1"),
        _ => Err("Expected omniroute or omp".into()),
    }
}

pub fn manage(base: &Path, opts: &Opts, login: bool) -> Result<JsonValue, String> {
    install::verify(base)?;
    let kind = opts.one("provider").ok_or("Choose --provider")?;
    let headless = opts.flag("headless");
    if let Some(subscription) = opts.one("subscription") {
        if !login
            || kind != "omp"
            || headless
            || opts.flag("token-stdin")
            || opts.one("base-url").is_some()
            || opts.one("account").is_some()
            || subscription.starts_with('-')
        {
            return Err("Use login --provider omp --subscription PROVIDER alone".into());
        }
        let status = std::process::Command::new("omp")
            .args(["auth-broker", "login", name(subscription)?])
            .status()
            .map_err(|_| "Install Oh My Pi (omp) with Auth Broker support")?;
        if !status.success() {
            return Err("OMP Auth Broker login failed".into());
        }
        return Ok(obj(vec![
            ("ok", JsonValue::Bool(true)),
            ("managed_by", s("omp")),
        ]));
    }
    if !login && (headless || opts.flag("token-stdin") || opts.one("base-url").is_some()) {
        return Err("Login options cannot be used with logout".into());
    }
    if matches!(kind, "chatgpt" | "google") {
        if opts.one("account").is_some()
            || opts.one("base-url").is_some()
            || opts.flag("token-stdin")
        {
            return Err("OAuth uses fixed endpoints and one identity per installation".into());
        }
        match (kind, login) {
            ("chatgpt", true) => oauth::login_mode(base, false, headless)?,
            ("chatgpt", false) => {
                return Ok(obj(vec![(
                    "remote_revocation_confirmed",
                    JsonValue::Bool(oauth::logout(base)?),
                )]));
            }
            ("google", true) => google::login(base, headless)?,
            _ => remove(base, "google")?,
        }
    } else {
        let url = opts.one("base-url").unwrap_or(gateway(kind)?);
        provider::endpoint(url)?;
        if headless || opts.all("account").len() != 1 {
            return Err("Choose one gateway --account NAME".into());
        }
        let key = format!("{kind}/{}", name(opts.one("account").unwrap())?);
        if login {
            if !opts.flag("token-stdin") {
                return Err("Pipe one gateway token via --token-stdin".into());
            }
            let mut raw = String::new();
            std::io::stdin()
                .take(4099)
                .read_to_string(&mut raw)
                .map_err(|_| "Cannot read gateway token")?;
            let token = raw.trim_end_matches(['\r', '\n']);
            if raw.len() > 4098
                || token.is_empty()
                || token.len() > 4096
                || !token.bytes().all(|c| c.is_ascii_graphic())
            {
                return Err("Invalid gateway token".into());
            }
            let session = Session::open(base)?;
            let mut profiles = session.profiles()?;
            util::set_field(
                &mut profiles,
                &key,
                obj(vec![("url", s(url)), ("token", s(token))]),
            );
            session.save_profiles(&profiles)?;
        } else {
            remove(base, &key)?
        }
    }
    Ok(obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("provider", s(kind)),
    ]))
}

fn remove(base: &Path, key: &str) -> Result<(), String> {
    let session = Session::open(base)?;
    let JsonValue::Object(mut rows) = session.profiles()? else {
        return Err("Invalid profile store".into());
    };
    rows.retain(|(k, _)| k != key);
    session.save_profiles(&JsonValue::Object(rows))
}

/// Serialize rotation across concurrent workers. Never retry a failed turn under a different identity.
pub fn select(base: &Path, cfg: &ConfigFile, advance: bool) -> Result<String, String> {
    let session = Session::open(base)?;
    let mut profiles = session.profiles()?;
    let group = format!("cursor/{}/{}", cfg.provider_name, cfg.accounts.join(","));
    let pos = profiles
        .get(&group)
        .and_then(JsonValue::as_u64)
        .unwrap_or(0) as usize;
    let mut tokens = Vec::new();
    for account in &cfg.accounts {
        let key = format!("{}/{}", cfg.provider_name, name(account)?);
        let row = profiles
            .get(&key)
            .ok_or("Gateway profile missing; use login")?;
        if util::get_str(row, "url") != Some(cfg.base_url.as_str()) {
            return Err("Gateway profile belongs to a different endpoint".into());
        }
        tokens.push(util::require_str(row, "token")?);
    }
    if tokens.is_empty() {
        return Err("No gateway profile selected".into());
    }
    let current = pos % tokens.len();
    if advance && tokens.len() > 1 {
        util::set_field(
            &mut profiles,
            &group,
            n(((current + 1) % tokens.len()) as u64),
        );
        session.save_profiles(&profiles)?;
    }
    Ok(tokens.swap_remove(current))
}
