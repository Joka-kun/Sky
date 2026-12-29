//! Register the prompt hook only with an owned sky-info skill. Trust and
//! enablement belong to Codex. Never write hooks.state or change feature flags.
use super::{EVENT, MAX_CONTROL_JSON_BYTES as LIMIT, install, json, util};
use sky::json::JsonValue;
use std::path::Path;
use toml_edit::{DocumentMut, Item};

pub(crate) const KEY: &str = "info_hook_origin";

fn command(base: &Path) -> Result<String, String> {
    let path = base.join(install::executable());
    let exe = path.to_str().ok_or("Invalid executable path")?;
    if exe.chars().any(char::is_control) {
        return Err("Control character in executable path".into());
    }
    #[cfg(windows)]
    {
        if exe.contains(['%', '!', '"', '$', '`']) {
            return Err("Unsupported shell character in Windows executable path".into());
        }
        // cmd.exe cannot launch a quoted verbatim drive path. Shorten only
        // the shell command, and only if it resolves to the same executable.
        let exe = if let Some(plain) = exe.strip_prefix(r"\\?\") {
            let plain_path = Path::new(plain);
            if !matches!(plain_path.components().next(), Some(std::path::Component::Prefix(p))
                if matches!(p.kind(), std::path::Prefix::Disk(_)))
                || !plain_path.is_absolute()
                || plain_path.canonicalize().map_err(|e| e.to_string())? != path
            {
                return Err("Cannot represent this installation path in a Windows hook".into());
            }
            plain
        } else {
            exe
        };
        Ok(format!("\"{exe}\" sky-info-hook"))
    }
    #[cfg(not(windows))]
    Ok(format!("'{}' sky-info-hook", exe.replace('\'', "'\\''")))
}

fn inline_block(command: &str) -> String {
    format!(
        "\n\n[[hooks.{EVENT}]]\n[[hooks.{EVENT}.hooks]]\ntype = \"command\"\ncommand = {}\ntimeout = 3\n",
        toml_edit::Value::from(command)
    )
}

fn remove_inline(text: &str, command: &str) -> Option<String> {
    let doc = text.parse::<DocumentMut>().ok()?;
    let groups = doc.get("hooks")?.get(EVENT)?.as_array_of_tables()?;
    let mut matching = groups.iter().filter(|group| {
        if group.len() != 1 {
            return false;
        }
        let Some(handlers) = group.get("hooks").and_then(Item::as_array_of_tables) else {
            return false;
        };
        handlers.len() == 1
            && handlers.get(0).is_some_and(|entry| {
                entry.len() == 3
                    && entry.get("command").and_then(Item::as_str) == Some(command)
                    && entry.get("type").and_then(Item::as_str) == Some("command")
                    && entry.get("timeout").and_then(Item::as_integer) == Some(3)
            })
    });
    matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    let block = inline_block(command);
    if text.matches(&block).count() != 1 {
        return None;
    }
    let updated = text.replacen(&block, "", 1);
    updated.parse::<DocumentMut>().ok()?;
    Some(updated)
}

fn without_hook(text: &str, command: &str, origin: &str) -> Option<String> {
    match origin {
        "inline" => remove_inline(text, command),
        "file" | "root" | "event" | "group" => json::owned(text, &json::group(command), origin),
        _ => None,
    }
}

#[cfg(windows)]
fn verbatim_command(command: &str) -> String {
    command.replacen('"', r#""\\?\"#, 1)
}

// Upgrade only the exact old group in a receipted profile. An edited or
// ambiguous hook stays untouched, including all Codex trust decisions.
#[cfg(windows)]
fn upgrade_command(text: &str, command: &str, origin: &str) -> Option<String> {
    let old = verbatim_command(command);
    let remaining = without_hook(text, &old, origin)?;
    let group = if origin == "inline" {
        inline_block
    } else {
        json::group
    };
    let old_group = group(&old);
    if text.matches(&old_group).count() != 1 {
        return None;
    }
    let updated = text.replacen(&old_group, &group(command), 1);
    (without_hook(&updated, command, origin)? == remaining).then_some(updated)
}

fn read(path: &Path) -> Result<Option<String>, String> {
    util::read_operator_file(path, LIMIT)?
        .map(|(data, _)| {
            String::from_utf8(data).map_err(|_| "Invalid UTF-8 in Codex settings".into())
        })
        .transpose()
}

fn register_inner(
    base: &Path,
    config: &Path,
    receipt: &Path,
) -> Result<(&'static str, &'static str), String> {
    let previous = read(receipt)?.ok_or("Missing registration receipt")?;
    let mut record = util::parse_json(&previous)?;
    let command = command(base)?;
    let standalone = config.with_file_name("hooks.json");
    let settings = read(config)?.ok_or("Missing Codex configuration")?;
    let doc = settings
        .parse::<DocumentMut>()
        .map_err(|_| "Invalid Codex config")?;
    let hooks = doc.get("hooks").and_then(Item::as_table_like);
    // Trust records in [hooks.state] are independent of hook declarations.
    let inline = hooks.is_some_and(|h| h.iter().any(|(key, _)| key != "state"));
    let origin = util::get_str(&record, KEY);
    let inline = origin.map_or(inline, |source| source == "inline");
    let (path, name, original) = if inline {
        (config, "config.toml", Some(settings))
    } else {
        (standalone.as_path(), "hooks.json", read(&standalone)?)
    };
    let original = original.as_deref();
    if let Some(origin) = origin {
        // Respect manual removal, edits and disabled hooks on re-registration.
        let present = original
            .and_then(|text| without_hook(text, &command, origin))
            .is_some();
        #[cfg(windows)]
        if !present
            && let Some(text) = original
            && let Some(updated) = upgrade_command(text, &command, origin)
        {
            util::write_operator_file(
                path,
                updated.as_bytes(),
                Some(&sky::sha256::hex(text.as_bytes())),
                LIMIT,
                0o600,
            )?;
            return Ok(("registered", name));
        }
        return Ok((if present { "registered" } else { "preserved" }, name));
    }
    let (origin, updated) = if inline {
        let settings = original.ok_or("Missing Codex configuration")?;
        if settings.contains("sky-info-hook")
            || read(&standalone)?.is_some_and(|body| body.contains("sky-info-hook"))
        {
            return Ok(("preserved", name));
        }
        let updated = format!("{settings}{}", inline_block(&command));
        updated
            .parse::<DocumentMut>()
            .map_err(|_| "Cannot append a Codex hook to this TOML layout")?;
        ("inline", updated)
    } else {
        json::install(original, &json::group(&command))?
    };
    if origin == "preserved" {
        return Ok((origin, name));
    }
    // Record only the insertion point. No other hook commands or user prompts
    // are copied into the installation.
    util::set_field(&mut record, KEY, util::s(origin));
    let saved = record.to_string();
    util::write_operator_file(
        receipt,
        saved.as_bytes(),
        Some(&sky::sha256::hex(previous.as_bytes())),
        LIMIT,
        0o600,
    )?;
    let hash = original.map(|old| sky::sha256::hex(old.as_bytes()));
    if let Err(error) =
        util::write_operator_file(path, updated.as_bytes(), hash.as_deref(), LIMIT, 0o600)
    {
        let _ = util::write_operator_file(
            receipt,
            previous.as_bytes(),
            Some(&sky::sha256::hex(saved.as_bytes())),
            LIMIT,
            0o600,
        );
        return Err(error);
    }
    Ok(("registered", name))
}

pub(crate) fn register(base: &Path, config: &Path, receipt: &Path) -> JsonValue {
    match register_inner(base, config, receipt) {
        Ok((status, file)) => util::obj(vec![
            ("status", util::s(status)),
            ("file", util::s(file)),
            ("event", util::s(EVENT)),
            ("mode", util::s(super::mode())),
            ("trust", util::s("unchanged")),
            (
                "next_step",
                util::s(
                    "Review sky-info-hook in Codex /hooks for routing or invoke $sky manually.",
                ),
            ),
        ]),
        Err(error) => {
            eprintln!("Sky MCP registered, sky-info hook unavailable: {error}");
            util::obj(vec![("status", util::s("unavailable"))])
        }
    }
}

pub(crate) fn detach(base: &Path, config: &Path, record: &JsonValue) -> Result<(), String> {
    let Some(origin) = util::get_str(record, KEY) else {
        return Ok(());
    };
    let standalone = config.with_file_name("hooks.json");
    let path = if origin == "inline" {
        config
    } else {
        &standalone
    };
    let Some(text) = read(path)? else {
        return Ok(());
    };
    let cmd = command(base)?;
    let updated = without_hook(&text, &cmd, origin);
    #[cfg(windows)]
    let updated = updated.or_else(|| without_hook(&text, &verbatim_command(&cmd), origin));
    let Some(updated) = updated else {
        return Ok(());
    };
    let expected = sky::sha256::hex(text.as_bytes());
    if origin == "file" && updated.is_empty() {
        util::remove_operator_file(path, &expected, LIMIT)
    } else {
        util::write_operator_file(path, updated.as_bytes(), Some(&expected), LIMIT, 0o600)
    }
}
