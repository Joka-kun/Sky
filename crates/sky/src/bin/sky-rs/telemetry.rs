// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Installation preferences. No network here, including on install and opt-out.
//! Only a run that started in the current enabled period may be counted.
mod send;
use crate::util::{self, obj, s};
use crate::{Opts, install, telemetry_report};
use sky::json::{self, JsonValue as Value};
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

const SETTINGS: &str = "telemetry.json";
const PREFERENCE: &str = ".sky-telemetry-default";
const MAX: usize = 1024;
const ENDPOINT: &str = "https://nexcoreai.ru/sky/v1/summary";
const NOTICE: &str = "Sky sends usage to nexcoreai.ru (Russia) after tasks: random installation ID, version, OS, outcome, hour, duration, error codes, token and cache counts. No code, prompts, paths or model names. Disable anytime: sky-rs telemetry off.";
const NOTICE_RU: &str = "После задач Sky отправляет на nexcoreai.ru (Россия) случайный ID установки, версию, ОС, статус, час, длительность, коды ошибок, счётчики токенов и кеша. Без кода, запросов, путей и имён моделей. Отключить позже — sky-rs telemetry off.";

fn suppressed() -> bool {
    let get =
        |name| std::env::var_os(name).map(|v| v.to_string_lossy().trim().to_ascii_lowercase());
    get("DO_NOT_TRACK").is_some_and(|v| !matches!(v.as_str(), "" | "0" | "false" | "no" | "off"))
        || get("SKY_TELEMETRY").is_some_and(|v| !matches!(v.as_str(), "1" | "true" | "yes" | "on"))
}

fn profile() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    let path = PathBuf::from(home);
    (path.is_absolute() && path.parent().is_some()).then(|| path.join(PREFERENCE))
}

// A single on/off default for future side-by-side upgrades. Never store the
// installation ID in a user profile. An unreadable prior choice defaults off.
fn previous() -> bool {
    let Some(path) = profile() else { return true };
    match util::read_operator_file(&path, MAX) {
        Ok(None) => true,
        Ok(Some((b, _))) => b == b"on\n",
        Err(_) => false,
    }
}

fn remember(enabled: bool) -> bool {
    let Some(path) = profile() else { return false };
    let Ok(data) = util::read_operator_file(&path, MAX) else {
        return false;
    };
    let value = if enabled { "on\n" } else { "off\n" };
    let previous = match data {
        None if enabled => return true,
        None => None,
        Some((b, _)) if b == value.as_bytes() => return true,
        Some((b, _)) if b == b"on\n" || b == b"off\n" => Some(sky::sha256::hex(&b)),
        Some(_) => return false,
    };
    util::write_operator_file(&path, value.as_bytes(), previous.as_deref(), MAX, 0o600).is_ok()
}

fn russian() -> bool {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.is_empty())
        .is_some_and(|v| v.to_ascii_lowercase().starts_with("ru"))
}

fn prompt(
    mut input: impl BufRead,
    mut out: impl Write,
    default: bool,
    ru: bool,
) -> io::Result<bool> {
    let (notice, question, hint) = match (ru, default) {
        (true, true) => (
            NOTICE_RU,
            "Телеметрия включена по умолчанию. Оставить включённой? [Д/н]",
            "Enter — оставить, н — отключить",
        ),
        (true, false) => (
            NOTICE_RU,
            "Телеметрия была отключена. Включить? [д/Н]",
            "Enter — оставить выключенной",
        ),
        (false, true) => (
            NOTICE,
            "Telemetry is on by default. Keep it on? [Y/n]",
            "Enter to keep, n to disable",
        ),
        (false, false) => (
            NOTICE,
            "Telemetry was off. Turn it on? [y/N]",
            "Enter to keep it off",
        ),
    };
    writeln!(out, "{notice}")?;
    loop {
        write!(out, "{question} ({hint}) ")?;
        out.flush()?;
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Ok(false);
        }
        match line.trim().to_lowercase().as_str() {
            "" => return Ok(default),
            "y" | "yes" | "да" | "д" | "on" | "1" => return Ok(true),
            "n" | "no" | "нет" | "н" | "off" | "0" => return Ok(false),
            _ => writeln!(
                out,
                "{}",
                if ru {
                    "Введите «да» или «нет»."
                } else {
                    "Enter yes or no."
                }
            )?,
        }
    }
}

pub(super) struct Choice {
    enabled: bool,
    remember: bool,
}

impl Choice {
    pub(super) fn select(opts: &Opts) -> Result<Self, String> {
        let explicit = match (opts.flag("no-telemetry"), opts.all("telemetry").as_slice()) {
            (false, []) => None,
            (true, []) => Some(false),
            (false, [s]) if s == "on" => Some(true),
            (false, [s]) if s == "off" => Some(false),
            _ => return Err("Choose --no-telemetry or --telemetry on|off once".into()),
        };
        if suppressed() {
            return Ok(Self {
                enabled: false,
                remember: explicit == Some(false),
            });
        }
        if let Some(enabled) = explicit {
            return Ok(Self {
                enabled,
                remember: true,
            });
        }
        let default = previous();
        if !cfg!(test)
            && io::stdin().is_terminal()
            && io::stderr().is_terminal()
            && !opts.flag("headless")
        {
            let enabled = prompt(io::stdin().lock(), io::stderr().lock(), default, russian())
                .map_err(|_| "Cannot read telemetry choice. Retry with --no-telemetry or --telemetry on.")?;
            Ok(Self {
                enabled,
                remember: true,
            })
        } else {
            // Do not consume a pipe that may contain credentials for --configure.
            if default && !cfg!(test) {
                let message = if russian() {
                    "Телеметрия включена по умолчанию. Для отказа при установке добавьте --no-telemetry."
                } else {
                    "Telemetry defaults to on. Install with --no-telemetry to opt out."
                };
                let notice = if russian() { NOTICE_RU } else { NOTICE };
                let _ = writeln!(io::stderr().lock(), "{message} {notice}");
            }
            Ok(Self {
                enabled: default,
                remember: false,
            })
        }
    }

    pub(super) fn initialize(&self, stage: &Path) -> bool {
        // Preferences must never prevent installation. A missing file is off.
        let enabled = self.enabled;
        if util::write_new(&stage.join(send::LOCK), b"", 0o600).is_err() {
            return false;
        }
        store(stage, enabled).is_ok() && enabled
    }

    pub(super) fn receipt(&self, enabled: bool) -> Value {
        let saved = !self.remember || remember(self.enabled);
        let mut receipt = status(enabled, saved);
        util::set_field(
            &mut receipt,
            "notice",
            s(if russian() { NOTICE_RU } else { NOTICE }),
        );
        util::set_field(&mut receipt, "install_opt_out", s("--no-telemetry"));
        if self.enabled && !enabled {
            util::set_field(
                &mut receipt,
                "warning",
                s("Telemetry unavailable. Sky is installed with telemetry off."),
            );
        }
        receipt
    }
}

fn status(enabled: bool, remembered: bool) -> Value {
    let suppressed = suppressed();
    let mut result = obj(vec![
        ("enabled", Value::Bool(enabled && !suppressed)),
        ("configured", Value::Bool(enabled)),
        ("disabled_by_environment", Value::Bool(suppressed)),
        ("endpoint", s(ENDPOINT)),
        ("disable", s("sky-rs telemetry off")),
        ("preview", s("sky-rs telemetry preview")),
    ]);
    if !remembered {
        util::set_field(
            &mut result,
            "warning",
            s(
                "Could not save your default for future installs. Use --no-telemetry to install offline.",
            ),
        );
    }
    result
}

fn valid_key(k: &str) -> bool {
    k.len() == 64
        && k.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn stored_key(base: &Path) -> Option<String> {
    let (bytes, mode) = util::read_operator_file(&base.join(SETTINGS), MAX).ok()??;
    if mode & 0o077 != 0 {
        return None;
    }
    let settings = json::parse_control(std::str::from_utf8(&bytes).ok()?).ok()?;
    if !settings.get("enabled")?.as_bool()? {
        return None;
    }
    let key = util::get_str(&settings, "key")?;
    valid_key(key).then(|| key.to_owned())
}

fn key(base: &Path) -> Option<String> {
    if suppressed() { None } else { stored_key(base) }
}

fn store(base: &Path, enabled: bool) -> Result<(), String> {
    let path = base.join(SETTINGS);
    let digest = util::read_operator_file(&path, MAX)?.map(|(bytes, _)| sky::sha256::hex(&bytes));
    let mut settings = obj(vec![("enabled", Value::Bool(enabled))]);
    // A previous waiter may still hold a mandatory Windows byte-range lock.
    // Never read or replace that file while publishing a new consent period.
    let retired = stored_key(base).map(|k| base.join(send::queue_name(&k)));
    let mut created = None;
    if enabled {
        let mut random = [0u8; 32];
        sky::secutil::fill_random(&mut random).map_err(|_| "Cannot generate telemetry key")?;
        let secret = sky::sha256::hex(&random);
        let queue = base.join(send::queue_name(&secret));
        util::write_new(&queue, b"", 0o600)?;
        created = Some(queue);
        util::set_field(&mut settings, "key", s(secret));
    }
    let bytes = format!("{}\n", json::stringify(&settings));
    let saved = util::write_operator_file(&path, bytes.as_bytes(), digest.as_deref(), MAX, 0o600);
    if let Some(path) = if saved.is_ok() { retired } else { created }
        && path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() == 0)
    {
        let _ = std::fs::remove_file(path);
    }
    saved
}

pub(super) fn queue_file(name: &str) -> bool {
    name.strip_prefix("telemetry-queue-")
        .and_then(|s| s.strip_suffix(".lock"))
        .is_some_and(valid_key)
}

pub(super) fn command(base: &Path, opts: &Opts) -> Result<Value, String> {
    let action = opts.one("action").unwrap_or("status");
    if action == "diagnose" {
        if opts.flag("logs") {
            return Err("--logs applies to telemetry local only".into());
        }
        let mut report = telemetry_report::report(base, opts)?;
        util::set_field(
            &mut report,
            "upload_enabled",
            Value::Bool(key(base).is_some()),
        );
        util::set_field(
            &mut report,
            "last_delivery",
            send::status(base).unwrap_or(Value::Null),
        );
        return Ok(report);
    }
    if action == "local" {
        return telemetry_report::report(base, opts);
    }
    if opts.one("days").is_some() || opts.flag("logs") {
        return Err("Use --days with local or diagnose, --logs with local only".into());
    }
    install::verify(base)?;
    if action == "preview" {
        return telemetry_report::automatic(base, key(base).as_deref());
    }
    let enabled = stored_key(base).is_some();
    let mut remembered = true;
    match action {
        "status" => (),
        "on" | "off" => {
            let on = action == "on";
            if on && suppressed() {
                return Err(
                    "DO_NOT_TRACK or SKY_TELEMETRY disables telemetry in this environment".into(),
                );
            }
            if !on || !enabled {
                store(base, on)?;
            }
            remembered = remember(on);
        }
        _ => return Err("Choose telemetry status, preview, off, on, diagnose or local".into()),
    }
    let mut result = status(stored_key(base).is_some(), remembered);
    util::set_field(
        &mut result,
        "last_delivery",
        send::status(base).unwrap_or(Value::Null),
    );
    util::set_field(&mut result, "ok", Value::Bool(true));
    Ok(result)
}

// Local per-run eligibility, never transmitted. No stable identifier in logs.
// A fresh key on re-enable prevents backfilling the previous period.
pub(super) fn ticket(key: &str, id: &str) -> String {
    sky::sha256::hex(format!("sky:usage:{id}:{key}").as_bytes())
}

pub(super) fn start(base: &Path, run: &Path) -> Option<String> {
    let id = run.file_name()?.to_str()?;
    Some(ticket(&key(base)?, id))
}

pub(super) use send::{background, schedule};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_locales_default_to_on_but_respect_an_existing_refusal() {
        for ru in [true, false] {
            for default in [true, false] {
                for (line, expected) in [
                    ("\n", default),
                    ("n\n", false),
                    ("НЕТ\n", false),
                    ("д\n", true),
                    ("No\n", false),
                    ("bad\ny\n", true),
                    ("", false),
                ] {
                    let mut out = vec![];
                    assert_eq!(
                        prompt(line.as_bytes(), &mut out, default, ru).unwrap(),
                        expected
                    );
                    let text = String::from_utf8(out).unwrap();
                    assert!(text.contains("nexcoreai.ru") && text.contains("sky-rs telemetry off"));
                }
            }
        }
    }
    #[test]
    fn opt_out_drops_secret_and_reactivation_rotates_it() {
        let dir = crate::util::TempDir::new().unwrap();
        let base = dir.path();
        assert!(stored_key(base).is_none());
        store(base, true).unwrap();
        let first = stored_key(base).unwrap();
        store(base, false).unwrap();
        assert!(stored_key(base).is_none());
        assert!(
            !util::read_text(&base.join(SETTINGS), MAX)
                .unwrap()
                .contains(&first)
        );
        store(base, true).unwrap();
        let second = stored_key(base).unwrap();
        assert_ne!(ticket(&first, "a"), ticket(&second, "a"));
        assert_ne!(ticket(&first, "a"), ticket(&first, "b"));
    }
}
