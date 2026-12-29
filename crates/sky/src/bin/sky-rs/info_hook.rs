//! Submit a fixed routing hint. Never quote a prompt, schedule a worker or
//! read a project here. The parent decides when a bounded step exists.
use super::{info_skill, install, registration, util};
use sky::json::{JsonValue, MAX_CONTROL_JSON_BYTES};
use std::io::{self, Read, Write};

mod json;
mod profile;
pub(super) use profile::{KEY, detach, register};

const EVENT: &str = "UserPromptSubmit";

fn mentions_sky(prompt: &str) -> bool {
    let lower = prompt.to_lowercase();
    // An explicit mention already loads the skill in Codex.
    if lower.contains("$sky-info") {
        return false;
    }
    let mut words = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .peekable();
    let mut last = "";
    while let Some(word) = words.next() {
        let next = words.peek().copied().unwrap_or_default();
        match word {
            "скай" | "ская" | "скаю" | "скаем" | "скаём" | "скае" | "скайбенч" | "скайбенча"
            | "скайбенче" | "skybench" | "skyrs" => return true,
            "sky" => {
                let product = [
                    "rs",
                    "info",
                    "bench",
                    "benchmark",
                    "delegate",
                    "status",
                    "result",
                    "costs",
                    "mcp",
                    "skill",
                    "worker",
                ];
                let weather = [
                    "blue", "night", "clear", "dark", "starry", "cloudy", "evening", "morning",
                ];
                let other = [
                    "blue", "news", "sports", "tv", "lounge", "diving", "line", "above",
                ];
                if product.contains(&next)
                    || last == "nex"
                    || (!weather.contains(&last)
                        && !other.contains(&next)
                        && !(last == "the" && matches!(next, "" | "is")))
                {
                    return true;
                }
            }
            _ => {}
        }
        last = word;
    }
    false
}

const AUTO: &str = "Sky Auto. After discovery and at each new step, use sky_delegate for each authorized, checkable subtask, even a website typo. Respect opt-outs and data permissions. Answer simple questions directly. Keep architecture, decisions and acceptance with the parent. Design, images and 3D need explicit assignment to Sky. Separate independent text or code.";
const ASK: &str =
    "Sky Ask. Identify checkable work as it emerges. Obtain user approval before delegation.";
const MANUAL: &str = "Sky Manual. Delegate only work explicitly assigned to Sky by the user.";
const BOUNDS: &str = "Parent owns architecture, decisions and acceptance. Design, images and 3D need explicit assignment to Sky. Respect opt-outs and data permissions.";
const PROCEDURE: &str = "When delegating, call sky_delegate once per scope with exact inputs, outputs and focused checks. Await SUCCEEDED without polling. Reuse passed checks and inspect the relevant diff. Expand review for risk, coverage gaps or requirements. Never auto-apply.";

fn mode() -> &'static str {
    match std::env::var("SKY_DELEGATION")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "auto" => "auto",
        "ask" => "ask",
        _ => "manual",
    }
}

fn routing(mode: &str) -> String {
    match mode {
        "auto" => AUTO.into(),
        "ask" => format!("{ASK} {BOUNDS}"),
        _ => format!("{MANUAL} {BOUNDS}"),
    }
}

pub(super) fn guidance() -> String {
    format!(
        "{} {PROCEDURE} For Sky questions see https://github.com/teo-nex/Sky#readme",
        routing(mode())
    )
}

fn hint(prompt: &str, mode: &str) -> Option<String> {
    let lower = prompt.trim().to_lowercase();
    if lower.is_empty()
        || lower.split_whitespace().any(|token| {
            matches!(
                token.trim_end_matches(['.', ',', ':', '?', '!']),
                "$sky" | "$sky-info" | "$sky-cost" | "$sky-doctor" | "$sky-review"
            )
        })
    {
        return None;
    }
    let normalized = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    if [
        "без скай",
        "без ская",
        "без sky",
        "не используй скай",
        "не используй sky",
        "не делегируй",
        "не подключай скай",
        "не подключай sky",
        "without sky",
        "don't use sky",
        "do not use sky",
        "no sky",
        "do not delegate",
        "don't delegate",
    ]
    .iter()
    .any(|v| {
        normalized.match_indices(v).any(|(i, _)| {
            let word = |c: char| c.is_alphanumeric() || c == '_';
            !normalized[..i].ends_with(word) && !normalized[i + v.len()..].starts_with(word)
        })
    }) {
        return None;
    }
    Some(routing(mode))
}

fn context(input: &str) -> Option<JsonValue> {
    let event = sky::json::parse_control(input).ok()?;
    if util::get_str(&event, "hook_event_name")? != EVENT {
        return None;
    }
    let prompt = util::get_str(&event, "prompt")?;
    let mut guidance = hint(prompt, mode())?;
    let config = registration::profile_path().ok()?;
    let body = info_skill::instructions(&config)?;
    if mentions_sky(prompt) {
        guidance.push_str("\nSky (sky-info skill)\n");
        guidance.push_str(&body);
    }
    Some(util::obj(vec![(
        "hookSpecificOutput",
        util::obj(vec![
            ("hookEventName", util::s(EVENT)),
            ("additionalContext", util::s(guidance)),
        ]),
    )]))
}

pub(super) fn run() {
    let mut input = String::new();
    if io::stdin()
        .lock()
        .take(MAX_CONTROL_JSON_BYTES as u64 + 1)
        .read_to_string(&mut input)
        .is_ok()
        && let Some(output) = context(&input)
    {
        let _ = writeln!(io::stdout().lock(), "{output}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_reconsiders_unstructured_work_without_echoing_input() {
        for prompt in [
            "продолжи",
            "сделай нормально",
            "исправь опечатку на сайте",
            "fix CANARY",
            "исправь без скайпа",
            "no skyline",
            "Review PR",
            "3D",
        ] {
            assert_eq!(hint(prompt, "auto").as_deref(), Some(AUTO));
        }
        for prompt in [
            "",
            "  ",
            "сегодня без   Ская",
            "Не используй Sky",
            "don't delegate",
            "$sky-cost, помоги",
            "$sky-info",
        ] {
            assert!(hint(prompt, "auto").is_none());
        }
        assert!(hint("Help", "ask").unwrap().starts_with(ASK));
        assert!(hint("Help", "manual").unwrap().starts_with(MANUAL));
    }

    #[test]
    fn product_mentions_and_ordinary_prompts() {
        for prompt in [
            "Что такое Скай?",
            "цена Ская",
            "работать со скаем",
            "поручи Скаю ревью",
            "Sky 5.0.8",
            "run the Sky benchmark",
            "тео и скайбенч",
            "sky_costs.py",
            "Use sky_delegate",
            "Can Sky review my PR?",
            "install sky-rs",
            "teo-nex/Sky",
        ] {
            assert!(mentions_sky(prompt), "{prompt}");
        }
        for prompt in [
            "",
            "сколько стоит код?",
            "запускай тесты",
            "Skype, скайп",
            "skyline",
            "the sky is blue",
            "take a picture of the sky",
            "blue sky",
            "night sky",
            "Sky News",
            "Why is the sky blue?",
            "Review this PR",
            "$sky-info explain Sky",
        ] {
            assert!(!mentions_sky(prompt), "{prompt}");
        }
    }
}
