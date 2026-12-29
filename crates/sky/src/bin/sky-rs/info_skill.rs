//! Bundle skills with independent profile ownership. Only explicit Codex registration writes outside the prefix.
use super::util;
use sky::json::JsonValue;
use std::fs;
use std::path::Path;

pub(super) const FILE: &str = "skills/sky-info/SKILL.md";
pub(super) const KEY: &str = "info_skill_sha256";
const BODY: &[u8] = include_bytes!("../../../skills/sky-info/SKILL.md");
const MAX_BYTES: usize = 16 * 1024;

/// Never elevate edited profile text into hook context.
pub(super) fn instructions(config: &Path) -> Option<String> {
    let path = config.parent()?.join(FILE);
    let (installed, _) = util::read_operator_file(&path, MAX_BYTES).ok()??;
    if installed != BODY {
        return None;
    }
    // Honor the last matching local skill setting, including inline arrays.
    // Consult only the user profile, never the project.
    let (settings, _) =
        util::read_operator_file(config, sky::json::MAX_CONTROL_JSON_BYTES).ok()??;
    let doc = super::registration::parse(std::str::from_utf8(&settings).ok()?).ok()?;
    // A reverted or replaced MCP registration must also silence the old hook.
    let sky = super::registration::sky_entry(&doc).ok()??;
    if sky.get("enabled").and_then(toml_edit::Item::as_bool) == Some(false) {
        return None;
    }
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let command = Path::new(sky.get("command")?.as_str()?);
    if command != exe {
        // An operator may use a credential launcher. Both its absolute path
        // and this installation must be pinned explicitly in the profile.
        let pin = Path::new(sky.get("env")?.get("SKY_HOOK_LAUNCHER")?.as_str()?);
        let args = sky.get("args")?.as_array()?;
        if !command.is_absolute()
            || pin != command
            || args.len() != 4
            || args.get(0)?.as_str()? != "serve"
            || args.get(1)?.as_str()? != "--session-projects"
            || args.get(2)?.as_str()? != "--base"
            || Path::new(args.get(3)?.as_str()?).join(super::install::executable()) != exe
        {
            return None;
        }
    }
    if let Some(rules) = doc.get("skills").and_then(|item| item.get("config")) {
        let mut enabled = true;
        for rule in (0_usize..).map_while(|i| rules.get(i)) {
            if rule.get("name").and_then(toml_edit::Item::as_str) == Some("sky-info")
                || rule
                    .get("path")
                    .and_then(toml_edit::Item::as_str)
                    .map(Path::new)
                    == Some(&path)
            {
                enabled = rule.get("enabled").and_then(toml_edit::Item::as_bool)?;
            }
        }
        if !enabled {
            return None;
        }
    }
    let mut lines = std::str::from_utf8(BODY).ok()?.lines();
    if lines.next()? != "---" {
        return None;
    }
    lines.find(|line| *line == "---")?;
    Some(lines.collect::<Vec<_>>().join("\n"))
}

#[derive(Clone, Copy)]
pub(super) struct Skill {
    pub file: &'static str,
    pub key: &'static str,
    body: &'static [u8],
}

pub(super) const ALL: &[Skill] = &[
    Skill {
        file: FILE,
        key: KEY,
        body: BODY,
    },
    Skill {
        file: "skills/sky/SKILL.md",
        key: "sky_skill_sha256",
        body: include_bytes!("../../../skills/sky/SKILL.md"),
    },
    Skill {
        file: "skills/sky-review/SKILL.md",
        key: "sky_review_skill_sha256",
        body: include_bytes!("../../../skills/sky-review/SKILL.md"),
    },
    Skill {
        file: "skills/sky-cost/SKILL.md",
        key: "sky_cost_skill_sha256",
        body: include_bytes!("../../../skills/sky-cost/SKILL.md"),
    },
    Skill {
        file: "skills/sky-doctor/SKILL.md",
        key: "sky_doctor_skill_sha256",
        body: include_bytes!("../../../skills/sky-doctor/SKILL.md"),
    },
];

pub(super) fn bundle(stage: &Path, marker: &mut JsonValue) -> Result<(), String> {
    for skill in ALL {
        let path = stage.join(skill.file);
        util::ensure_dir(path.parent().unwrap(), 0o700)?;
        util::write_new(&path, skill.body, 0o600)?;
        util::set_field(marker, skill.key, util::s(sky::sha256::hex(skill.body)));
    }
    Ok(())
}

pub(super) fn verify(root: &Path, marker: &JsonValue) -> Result<(), String> {
    for skill in ALL {
        if let Some(expected) = marker.get(skill.key) {
            let (bytes, _) = util::read_operator_file(&root.join(skill.file), MAX_BYTES)?
                .ok_or_else(|| format!("Missing bundled {}", skill.file))?;
            if expected.as_str() != Some(&sky::sha256::hex(&bytes)) {
                return Err(format!("Bundled {} changed", skill.file));
            }
        }
    }
    Ok(())
}

pub(super) fn register(home: &Path, receipt: &Path, limit: usize) -> JsonValue {
    let mut result = register_skill(ALL[0], home, receipt, limit);
    let additional = ALL[1..]
        .iter()
        .map(|skill| register_skill(*skill, home, receipt, limit))
        .collect();
    util::set_field(&mut result, "additional", JsonValue::Array(additional));
    result
}

fn register_skill(skill: Skill, home: &Path, receipt: &Path, limit: usize) -> JsonValue {
    let path = home.join(skill.file);
    let status = match register_inner(skill, &path, receipt, limit) {
        Ok(status) => status,
        Err(error) => {
            eprintln!("Sky MCP registered, {} unavailable: {error}", skill.file);
            "unavailable"
        }
    };
    util::obj(vec![
        ("path", util::s(path.display().to_string())),
        ("status", util::s(status)),
    ])
}

fn register_inner(
    skill: Skill,
    path: &Path,
    receipt: &Path,
    limit: usize,
) -> Result<&'static str, String> {
    let (bytes, _) = util::read_operator_file(receipt, limit)?.ok_or("Missing Codex receipt")?;
    let mut record = util::parse_json(std::str::from_utf8(&bytes).map_err(|e| e.to_string())?)?;
    let digest = sky::sha256::hex(skill.body);
    let folder = path.parent().ok_or("Invalid skill path")?;
    util::reject_symlink_components(path)?;
    if folder.try_exists().map_err(|e| e.to_string())? {
        // Never take over an operator's directory, even with an identical SKILL.md.
        let ours = util::get_str(&record, skill.key) == Some(&digest)
            && util::read_operator_file(path, MAX_BYTES)?
                .is_some_and(|(file, _)| file == skill.body);
        return Ok(if ours { "installed" } else { "preserved" });
    }
    util::ensure_dir(folder.parent().ok_or("Missing skills folder")?, 0o700)?;
    fs::create_dir(folder).map_err(|e| e.to_string())?;
    let result = (|| {
        util::set_mode(folder, 0o700)?;
        util::write_new(path, skill.body, 0o600)?;
        // Claim only a file actually created here. On a failed receipt write
        // undo our own unchanged file, leaving concurrent edits alone.
        util::set_field(&mut record, skill.key, util::s(&digest));
        if let Err(e) = util::write_operator_file(
            receipt,
            record.to_string().as_bytes(),
            Some(&sky::sha256::hex(&bytes)),
            limit,
            0o600,
        ) {
            let _ = util::remove_operator_file(path, &digest, MAX_BYTES);
            return Err(e);
        }
        Ok("installed")
    })();
    if result.is_err() {
        let _ = fs::remove_dir(folder);
    }
    result
}

pub(super) fn detach(base: &Path, home: &Path, receipt: &JsonValue) {
    for skill in ALL {
        detach_skill(*skill, base, home, receipt);
    }
}

fn detach_skill(skill: Skill, base: &Path, home: &Path, receipt: &JsonValue) {
    let Some(digest) = util::get_str(receipt, skill.key) else {
        return;
    };
    // A newer executable may unregister an older, verified installation.
    // Accept its bundled skill only when the profile receipt agrees. The
    // final digest check below still preserves any edits in the profile.
    if digest != sky::sha256::hex(skill.body)
        && !util::read_json(&base.join("INSTALL.json"), 8192)
            .is_ok_and(|marker| util::get_str(&marker, skill.key) == Some(digest))
    {
        return;
    }
    let path = home.join(skill.file);
    if util::remove_operator_file(&path, digest, MAX_BYTES).is_ok() {
        // No recursive deletion. A sibling file keeps its directory.
        let _ = fs::remove_dir(path.parent().unwrap());
    }
}
