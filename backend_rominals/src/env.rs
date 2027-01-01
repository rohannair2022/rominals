//! Helpers for reading settings from environment variables.

/// The trimmed value, or `None` when it is unset or blank.
pub(crate) fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub(crate) fn parse_env_bool(raw: &str) -> Option<bool> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// A setting that is on or off; `default` when it is unset or neither.
pub(crate) fn switch(name: &str, default: bool) -> bool {
    env_value(name)
        .and_then(|raw| parse_env_bool(&raw))
        .unwrap_or(default)
}

/// What a setting may be. The app falls back to its default for anything else,
/// so `problems` is the only place that says so.
enum Kind {
    /// Never repeated in a message: keys, ids and addresses.
    Private,
    Text,
    Switch,
    Number(f64, f64),
    File,
    OneOf(&'static [&'static str]),
}

const BACKENDS: &[&str] = &[
    "mlx",
    "ollama",
    "llamacpp",
    "llama.cpp",
    "llama-server",
    "openai",
    "openai-compatible",
    "lmstudio",
    "lm-studio",
];

const SETTINGS: &[(&str, Kind)] = &[
    ("ALERTS", Kind::Switch),
    ("ALERTS_DRY_RUN", Kind::Switch),
    ("ALERTS_INTERVAL_MINUTES", Kind::Number(1.0, 1e6)),
    ("ALERTS_MARKET_NEWS", Kind::Switch),
    ("ALERTS_MAX_AGE_HOURS", Kind::Number(1.0, 1e6)),
    ("ALERTS_MIN_SCORE", Kind::Number(1.0, 10.0)),
    ("ALERTS_WATCHLIST", Kind::Text),
    ("ANALYST_ALERTS", Kind::Switch),
    ("COMP_TICKER", Kind::Text),
    ("CONTACT_EMAIL", Kind::Private),
    ("FEEDS_FILE", Kind::File),
    ("FEEDS_INTERVAL_SECONDS", Kind::Number(1.0, 1e9)),
    ("FINNHUB_API_KEY", Kind::Private),
    ("FMP_API_KEY", Kind::Private),
    ("GOOGLE_NEWS", Kind::Switch),
    ("LLAMA_INSTANCES", Kind::Number(1.0, 64.0)),
    ("LLAMA_MODEL_PATH", Kind::File),
    ("LLAMA_SERVER_ARGS", Kind::Text),
    ("LLAMA_SERVER_BIN", Kind::Text),
    ("LLM_API_KEY", Kind::Private),
    ("LLM_BACKEND", Kind::OneOf(BACKENDS)),
    ("LLM_BASE_URL", Kind::Private),
    ("LLM_ENABLE_THINKING", Kind::Switch),
    ("LLM_MAX_CONCURRENT", Kind::Number(1.0, 1e3)),
    ("LLM_MAX_TOKENS", Kind::Number(1.0, 1e6)),
    ("LLM_MODEL", Kind::Text),
    ("LLM_PARALLEL_WORKERS", Kind::Number(1.0, 1e3)),
    ("LLM_TEMPERATURE", Kind::Number(0.0, 2.0)),
    ("MASSIVE_API_KEY", Kind::Private),
    ("MLX_ENABLE_THINKING", Kind::Switch),
    ("MLX_MAX_TOKENS", Kind::Number(1.0, 1e6)),
    ("MLX_MODEL", Kind::Text),
    ("MLX_PARALLEL_WORKERS", Kind::Number(1.0, 1e3)),
    ("MLX_PYTHON_BIN", Kind::Text),
    ("MLX_SERVER_PORT", Kind::Number(1.0, 65535.0)),
    ("MLX_TEMPERATURE", Kind::Number(0.0, 2.0)),
    ("MOVE_ALERTS", Kind::Switch),
    ("MOVE_PERCENT", Kind::Number(1.0, 50.0)),
    ("NINJAS_API_KEY", Kind::Private),
    ("OLLAMA_BIN", Kind::Text),
    ("OPENCLAW_BIN", Kind::Text),
    ("OPENCLAW_CONTAINER", Kind::Text),
    ("STATE_DIR", Kind::Text),
    ("THEME", Kind::Text), // The theme says so itself.
    ("USER_AGENT", Kind::Private),
    ("WHATSAPP_GROUP_JID", Kind::Private),
];

/// Settings that are misspelled or hold something the app can't use.
pub(crate) fn problems(variables: impl Iterator<Item = (String, String)>) -> Vec<String> {
    let mut found = Vec::new();
    for (name, value) in variables {
        let Some(short) = name.strip_prefix("ROMINALS_") else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() || short.starts_with("TEST_") || short.starts_with("PREVIEW_") {
            continue;
        }
        let Some((_, kind)) = SETTINGS.iter().find(|(known, _)| *known == short) else {
            found.push(format!("{name} is not a setting, so it does nothing"));
            continue;
        };
        let wrong = match kind {
            Kind::Private | Kind::Text => None,
            Kind::Switch => parse_env_bool(value)
                .is_none()
                .then(|| "should be on or off".to_string()),
            Kind::Number(least, most) => {
                let number = value.trim_end_matches('%').parse::<f64>();
                let fits = number.is_ok_and(|number| (*least..=*most).contains(&number));
                (!fits).then(|| {
                    if *most >= 1e3 {
                        format!("should be a number from {least}")
                    } else {
                        format!("should be a number from {least} to {most}")
                    }
                })
            }
            Kind::File => {
                (!std::path::Path::new(value).is_file()).then(|| "names no file".to_string())
            }
            Kind::OneOf(names) => (!names.contains(&value.to_ascii_lowercase().as_str()))
                .then(|| format!("should be one of {}", names.join(", "))),
        };
        if let Some(wrong) = wrong {
            found.push(format!("{name} {wrong}"));
        }
    }
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_env_bool_accepts_common_true_values() {
        assert_eq!(parse_env_bool("1"), Some(true));
        assert_eq!(parse_env_bool("true"), Some(true));
        assert_eq!(parse_env_bool("YES"), Some(true));
        assert_eq!(parse_env_bool(" on "), Some(true));
    }

    #[test]
    fn parse_env_bool_accepts_common_false_values() {
        assert_eq!(parse_env_bool("0"), Some(false));
        assert_eq!(parse_env_bool("false"), Some(false));
        assert_eq!(parse_env_bool("NO"), Some(false));
        assert_eq!(parse_env_bool(" off "), Some(false));
    }

    #[test]
    fn parse_env_bool_rejects_unknown_values() {
        assert_eq!(parse_env_bool(""), None);
        assert_eq!(parse_env_bool("maybe"), None);
    }

    fn check(name: &str, value: &str) -> Vec<String> {
        problems([(name.to_string(), value.to_string())].into_iter())
    }

    #[test]
    fn wrong_settings_are_named_without_their_value() {
        for (name, value, says) in [
            ("ROMINALS_ALERT", "off", "not a setting"),
            ("ROMINALS_ALERTS", "offf", "on or off"),
            ("ROMINALS_ALERTS_MIN_SCORE", "11", "from 1 to 10"),
            ("ROMINALS_MOVE_PERCENT", "five", "from 1 to 50"),
            ("ROMINALS_FEEDS_FILE", "no/such/file", "names no file"),
            ("ROMINALS_LLM_BACKEND", "gpu", "one of"),
        ] {
            let found = check(name, value);
            assert_eq!(found.len(), 1, "{name}");
            assert!(
                found[0].contains(says) && !found[0].contains(value),
                "{found:?}"
            );
        }
        for (name, value) in [
            ("ROMINALS_ALERTS", " Off "),
            ("ROMINALS_MOVE_PERCENT", "7%"),
            ("ROMINALS_FMP_API_KEY", "anything"),
            ("ROMINALS_LLM_MODEL", ""),
            ("PATH", "x"),
        ] {
            assert_eq!(check(name, value), Vec::<String>::new(), "{name}");
        }
    }

    /// Every setting in the documentation is known here.
    #[test]
    fn every_documented_setting_is_checked() {
        let text = include_str!("../../docs/CONFIGURATION.md");
        let mut seen = 0;
        for part in text.split("`ROMINALS_").skip(1) {
            let name: String = part
                .chars()
                .take_while(|c| c.is_ascii_uppercase() || *c == '_')
                .collect();
            // `ROMINALS_MLX_*` stands for several, and tests have their own.
            if name.ends_with('_') || name.starts_with("TEST_") {
                continue;
            }
            seen += 1;
            assert!(SETTINGS.iter().any(|(known, _)| *known == name), "{name}");
        }
        assert!(seen > 30);
    }
}
