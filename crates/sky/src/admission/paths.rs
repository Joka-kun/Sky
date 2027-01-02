// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Portable path rules shared by project discovery and explicit grants.
use std::path::Path;

const FORBIDDEN_COMPONENTS: &[&str] = &[
    "private",
    "reference",
    ".git",
    ".hg",
    ".svn",
    "__pycache__",
    ".env",
    "credentials",
    "secrets",
    ".ssh",
    ".aws",
    ".azure",
    ".gnupg",
    ".npmrc",
    ".pypirc",
    ".netrc",
    ".git-credentials",
];
const PUBLIC_DOT_COMPONENTS: &[&str] = &[
    ".github",
    ".cargo",
    ".gitignore",
    ".gitattributes",
    ".editorconfig",
    ".clippy.toml",
    ".eslintrc.json",
    ".eslintrc",
    ".prettierrc",
    ".prettierrc.json",
    ".npmignore",
];
const IGNORED_COMPONENTS: &[&str] = &[
    "node_modules",
    "target",
    "vendor",
    ".venv",
    "venv",
    ".next",
    ".cache",
    "dist",
    "build",
    ".tox",
    ".pytest_cache",
];

pub fn excluded_component(component: &str) -> bool {
    let lower = component.to_lowercase();
    (component.starts_with('.') && !PUBLIC_DOT_COMPONENTS.contains(&component))
        || IGNORED_COMPONENTS.contains(&lower.as_str())
        || FORBIDDEN_COMPONENTS.contains(&lower.as_str())
        || lower.starts_with(".env.")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
}

fn windows_reserved(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or(component)
        .to_lowercase();
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || (stem.len() == 4
            && (stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0')
}

pub fn validate_input(name: &str, allow_build: bool) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 240
        || name.contains('\\')
        || name.contains(':')
        || name.chars().any(|c| (c as u32) < 32)
        || name.starts_with('/')
    {
        return Err(format!("Invalid portable relative path: {name}"));
    }
    let mut parts = name.split('/').peekable();
    while let Some(component) = parts.next() {
        if component.is_empty()
            || component == "."
            || component == ".."
            || component.trim_end_matches([' ', '.']) != component
            || windows_reserved(component)
        {
            return Err(format!("Invalid portable relative path: {name}"));
        }
        if excluded_component(component)
            && !(allow_build && component.eq_ignore_ascii_case("build") && parts.peek().is_some())
        {
            return Err("Path contains a policy-excluded component".to_owned());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::validate_input;

    #[test]
    fn hidden_directories_are_policy_excluded() {
        assert_eq!(
            validate_input("src/.hidden/file.rs", false),
            Err("Path contains a policy-excluded component".to_owned())
        );
    }

    #[test]
    fn protected_names_are_policy_excluded() {
        for path in ["private/data.txt", "src/.git-credentials"] {
            assert_eq!(
                validate_input(path, false),
                Err("Path contains a policy-excluded component".to_owned()),
                "expected policy exclusion for {path}"
            );
        }
    }

    #[test]
    fn traversal_is_a_malformed_portable_path() {
        assert_eq!(
            validate_input("src/../secret.txt", false),
            Err("Invalid portable relative path: src/../secret.txt".to_owned())
        );
    }

    #[test]
    fn allowed_public_dot_paths_remain_valid() {
        for path in [
            ".github/workflows/check.yml",
            ".gitignore",
            ".cargo/config.toml",
        ] {
            assert_eq!(
                validate_input(path, false),
                Ok(()),
                "expected allowed path {path}"
            );
        }
    }
}

pub fn is_media_file(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "aac"
                    | "avif"
                    | "bmp"
                    | "flac"
                    | "gif"
                    | "ico"
                    | "jpeg"
                    | "jpg"
                    | "m4a"
                    | "m4v"
                    | "mkv"
                    | "mov"
                    | "mp3"
                    | "mp4"
                    | "ogg"
                    | "ogv"
                    | "png"
                    | "tif"
                    | "tiff"
                    | "wav"
                    | "webm"
                    | "webp"
            )
        })
}
