//! Read-only authentication probes. Credentials stay in the provider's own CLI.
use std::time::Duration;
use tokio::process::Command;

#[derive(Clone, Debug, PartialEq)]
pub enum Status { Checking, Missing, SignedOut, Subscription, Api, Saved, Unknown, External }
impl Status {
    /// A provider can attempt work using its existing configuration. Unknown
    /// authentication is not the same as a confirmed signed-out account.
    pub fn can_reuse(&self) -> bool {
        !matches!(self, Self::Checking | Self::Missing | Self::SignedOut)
    }
    pub fn label(&self) -> &'static str {
        match self {
            Self::Checking => "Checking login…", Self::Missing => "Install CLI",
            Self::SignedOut => "Sign in to connect", Self::Subscription => "Subscription connected",
            Self::Api => "Existing API login · usage billing", Self::Saved => "Saved connections found",
            Self::Unknown => "Login unverified · try existing setup",
            Self::External => "Use existing CLI setup",
        }
    }
}
pub fn login(name: &str) -> Option<(&'static str, &'static [&'static str])> {
    match name {
        "claude" => Some(("claude", &["auth", "login", "--claudeai"])),
        "codex" => Some(("codex", &["login"])),
        "agy" => Some(("agy", &["acp", "--login"])),
        "opencode" => Some(("opencode", &["auth", "login"])),
        // GitHub for issues and PRs: gh owns the browser sign-in and the token.
        "github" => Some(("gh", &["auth", "login", "--web", "--git-protocol", "https"])),
        "cursor" => Some(("cursor-agent", &["login"])),
        "copilot" => Some(("copilot", &["login"])),
        "grok" => Some(("grok", &["login"])),
        "kiro" => Some(("kiro-cli", &["login"])),
        "kimi" => Some(("kimi", &["login"])),
        "cline" => Some(("cline", &["auth"])),
        "auggie" => Some(("auggie", &["auth", "login"])),
        "devin" => Some(("devin", &["auth", "login"])),
        "kilo" => Some(("kilo", &["auth", "login"])),
        "amp" => Some(("amp-acp", &["--setup"])),
        _ => None,
    }
}
pub fn docs(name: &str) -> Option<&'static str> {
    match name {
        "claude" => Some("https://code.claude.com/docs/en/setup"),
        "codex" => Some("https://developers.openai.com/codex/cli"),
        "agy" => Some("https://antigravity.google/docs/cli/overview"),
        "opencode" => Some("https://opencode.ai/docs"),
        "cursor" => Some("https://cursor.com/docs/cli/overview"),
        "copilot" => Some("https://docs.github.com/en/copilot/copilot-cli/using-github-copilot-cli/getting-started-with-github-copilot-cli"),
        "grok" => Some("https://docs.x.ai"),
        "droid" => Some("https://docs.factory.ai"),
        "goose" => Some("https://block.github.io/goose/"),
        "kiro" => Some("https://kiro.dev/docs"),
        "kimi" => Some("https://code.kimi.com"),
        "devin" => Some("https://docs.devin.ai"),
        "auggie" => Some("https://docs.augmentcode.com"),
        "cline" => Some("https://docs.cline.bot/cline-cli/cli-reference"),
        "qwen" => Some("https://github.com/QwenLM/qwen-code"),
        "kilo" => Some("https://kilo.ai/docs"),
        "vibe" => Some("https://docs.mistral.ai"),
        "amp" => Some("https://ampcode.com"),
        "stakpak" => Some("https://github.com/stakpak/agent"),
        "vtcode" => Some("https://github.com/vinhnx/VTCode"),
        _ => None,
    }
}
fn binary(name: &str) -> &str {
    crate::provider::PRESETS
        .iter()
        .find(|(n, _, _)| *n == name)
        .map(|(_, bin, _)| *bin)
        .unwrap_or(name)
}
fn has_env(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|v| !v.is_empty())
}
fn env_status_with<F: Fn(&str) -> bool>(name: &str, env: F) -> Option<Status> {
    match name {
        "agy" if env("GEMINI_API_KEY") => Some(Status::Api),
        "cursor" if env("CURSOR_API_KEY") || env("CURSOR_AUTH_TOKEN") => Some(Status::Api),
        "copilot" if env("COPILOT_PROVIDER_API_KEY") => Some(Status::Api),
        "copilot" if env("COPILOT_GITHUB_TOKEN") || env("GH_TOKEN") || env("GITHUB_TOKEN") => Some(Status::Saved),
        "grok" if env("XAI_API_KEY") => Some(Status::Api),
        "kimi" if env("KIMI_API_KEY") => Some(Status::Api),
        "devin" if env("WINDSURF_API_KEY") => Some(Status::Api),
        "cline" if env("CLINE_API_KEY") => Some(Status::Api),
        "qoder" if env("QODER_PERSONAL_ACCESS_TOKEN") => Some(Status::Saved),
        "vibe" if env("MISTRAL_API_KEY") => Some(Status::Api),
        "amp" if env("AMP_API_KEY") => Some(Status::Api),
        "stakpak" if env("STAKPAK_API_KEY") => Some(Status::Api),
        _ => None,
    }
}
fn parse(name: &str, success: bool, text: &str) -> Status {
    parse_with_env(name, success, text, has_env)
}
fn has_word(text: &str, word: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == word)
}
fn looks_like_email(text: &str) -> bool {
    text.split_whitespace().any(|raw| {
        let w = raw.trim_matches(|c: char| matches!(c, '<' | '>' | '(' | ')' | '[' | ']' | '"' | '\'' | ',' | ';' | ':' | '.'));
        let Some((local, domain)) = w.split_once('@') else { return false };
        let domain_ok = domain.contains('.')
            && domain.split('.').all(|label| !label.is_empty() && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
        !local.is_empty() && !local.contains('@') && domain_ok
    })
}
/// Logged-in / subscription / email signals. Signed-out phrases are not a subscription.
fn grok_subscription(lower: &str) -> bool {
    if lower.contains("not logged in") || lower.contains("not signed in")
        || lower.contains("not authenticated") || lower.contains("unauthenticated")
    {
        return false;
    }
    lower.contains("logged in")
        || lower.contains("signed in")
        || lower.contains("subscription")
        || has_word(lower, "authenticated")
        || looks_like_email(lower)
}
fn parse_with_env<F: Fn(&str) -> bool>(name: &str, success: bool, text: &str, env: F) -> Status {
    match name {
        "opencode" => {
            if !success { return Status::Unknown; }
            // auth list reports counts, not their validity. Strip terminal styling
            // before reading only those totals; never retain provider credentials.
            let mut chars = text.chars().peekable();
            let mut plain = String::new();
            while let Some(c) = chars.next() {
                if c == '\x1b' && chars.peek() == Some(&'[') {
                    chars.next();
                    for c in chars.by_ref() { if ('@'..='~').contains(&c) { break; } }
                } else { plain.push(c); }
            }
            let words: Vec<_> = plain.split_whitespace().collect();
            let mut counts = Vec::new();
            for pair in words.windows(2) {
                if matches!(pair[1], "credential" | "credentials" | "environment") {
                    if let Ok(count) = pair[0].parse::<u64>() { counts.push(count); }
                }
            }
            if counts.iter().any(|&n| n > 0) { Status::Saved }
            else if !counts.is_empty() { Status::SignedOut } else { Status::Unknown }
        }
        "claude" => {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else { return Status::Unknown };
            match v["loggedIn"].as_bool() {
                Some(false) => Status::SignedOut,
                Some(true) if v["authMethod"] == "claude.ai" => Status::Subscription,
                Some(true) => Status::Api,
                None => Status::Unknown,
            }
        }
        "codex" => {
            let text = text.to_ascii_lowercase();
            if success && text.contains("logged in using chatgpt") { Status::Subscription }
            else if success && text.contains("api key") { Status::Api }
            else if text.contains("not logged in") { Status::SignedOut }
            else { Status::Unknown }
        }
        "cursor" => {
            let lower = text.to_ascii_lowercase();
            if lower.contains("not logged in") || lower.contains("not signed in") {
                env_status_with(name, env).unwrap_or(Status::SignedOut)
            } else if success && lower.contains("api key") {
                Status::Api
            } else if success && (lower.contains("logged in") || lower.contains("signed in")) {
                Status::Subscription
            } else {
                env_status_with(name, env).unwrap_or(Status::Unknown)
            }
        }
        "grok" => {
            let lower = text.to_ascii_lowercase();
            if lower.contains("not logged in") || lower.contains("not signed in")
                || lower.contains("not authenticated") || lower.contains("unauthenticated")
            {
                env_status_with(name, env).unwrap_or(Status::SignedOut)
            } else if success && lower.contains("api key") {
                Status::Api
            } else if success && grok_subscription(&lower) {
                Status::Subscription
            } else {
                env_status_with(name, env).unwrap_or(Status::Unknown)
            }
        }
        "kiro" => {
            let lower = text.to_ascii_lowercase();
            if lower.contains("not logged in") || lower.contains("not signed in")
                || lower.contains("not authenticated") || lower.contains("no active session")
            {
                Status::SignedOut
            } else if success && !lower.trim().is_empty() {
                Status::Subscription
            } else {
                Status::Unknown
            }
        }
        "auggie" => {
            let lower = text.to_ascii_lowercase();
            if lower.contains("not logged in") || lower.contains("not signed in")
                || lower.contains("not authenticated")
            {
                Status::SignedOut
            } else if success && (lower.contains("logged in") || lower.contains("active")) {
                Status::Subscription
            } else {
                Status::Unknown
            }
        }
        "devin" => {
            let lower = text.to_ascii_lowercase();
            // "unauthenticated" contains "authenticated"; the signed-out check has to win.
            if lower.contains("unauthenticated") || lower.contains("not authenticated")
                || lower.contains("not logged in") || lower.contains("not signed in")
            {
                env_status_with(name, env).unwrap_or(Status::SignedOut)
            } else if success && (lower.contains("logged in") || has_word(&lower, "authenticated") || lower.contains("active")) {
                Status::Subscription
            } else {
                env_status_with(name, env).unwrap_or(Status::Unknown)
            }
        }
        "kilo" => {
            let lower = text.to_ascii_lowercase();
            if lower.contains("not logged in") || lower.contains("no credentials") {
                Status::SignedOut
            } else if success && lower.lines().any(|line| {
                (line.contains("connected") && !line.contains("disconnected"))
                    || (line.contains("configured") && !line.contains("not configured"))
            }) {
                Status::Saved
            } else {
                Status::Unknown
            }
        }
        _ => env_status_with(name, env).unwrap_or(Status::External),
    }
}
#[cfg(test)]
pub async fn probe(name: &str, installed: bool) -> Status {
    probe_bin(name, None, installed).await
}
pub async fn probe_bin(name: &str, bin: Option<&str>, installed: bool) -> Status {
    if !installed { return Status::Missing; }
    let args: &[&str] = match name {
        "claude" => &["auth", "status", "--json"],
        "codex" => &["login", "status"],
        "opencode" => &["auth", "list", "--pure"],
        "cursor" => &["status"],
        "grok" => &["whoami"],
        "kiro" => &["whoami"],
        "auggie" => &["auth", "status"],
        "devin" => &["auth", "status"],
        "kilo" => &["auth", "list"],
        _ => return env_status_with(name, has_env).unwrap_or(Status::External),
    };
    let program = bin.unwrap_or_else(|| binary(name));
    let output = tokio::time::timeout(Duration::from_secs(8), Command::new(program).args(args)
        .stdin(std::process::Stdio::null()).kill_on_drop(true).output()).await;
    let Ok(Ok(o)) = output else { return env_status_with(name, has_env).unwrap_or(Status::Unknown) };
    // Never store or display the raw response: some CLIs include account details.
    let stdout = String::from_utf8_lossy(&o.stdout);
    if name == "claude" { parse(name, o.status.success(), &stdout) }
    else { parse(name, o.status.success(), &format!("{stdout}{}", String::from_utf8_lossy(&o.stderr))) }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detects_saved_connections_without_claiming_a_subscription() {
        assert_eq!(parse("opencode",true,"\x1b[90m└  3 credentials\x1b[0m"),Status::Saved);
        assert_eq!(parse("opencode",true,"0 credentials\n1 environment variable"),Status::Saved);
        assert_eq!(parse("opencode",true,"0 credentials"),Status::SignedOut);
        assert_eq!(parse("opencode",false,"3 credentials"),Status::Unknown);
        assert_eq!(parse("opencode",true,"unexpected output"),Status::Unknown);
        for status in [Status::Subscription,Status::Api,Status::Saved,Status::Unknown,Status::External] {
            assert!(status.can_reuse());
        }
        for status in [Status::Checking,Status::Missing,Status::SignedOut] { assert!(!status.can_reuse()); }
    }
    #[test]
    fn distinguishes_subscription_api_and_failed_checks() {
        assert_eq!(parse("claude",true,r#"{"loggedIn":true,"authMethod":"claude.ai"}"#),Status::Subscription);
        assert_eq!(parse("claude",true,r#"{"loggedIn":true,"authMethod":"api_key"}"#),Status::Api);
        assert_eq!(parse("claude",false,r#"{"loggedIn":false}"#),Status::SignedOut);
        assert_eq!(parse("claude",false,"unsupported command"),Status::Unknown);
        assert_eq!(parse("codex",true,"Logged in using ChatGPT"),Status::Subscription);
        assert_eq!(parse("codex",true,"Logged in using an API key"),Status::Api);
        assert_eq!(parse("codex",false,"Not logged in"),Status::SignedOut);
        assert_eq!(parse("codex",false,"request timed out"),Status::Unknown);
    }
    #[test]
    fn parses_acp_preset_statuses_without_false_signed_out() {
        let no_env = |_: &str| false;
        assert_eq!(parse_with_env("cursor", true, "Logged in as user@example.com (Pro)", no_env), Status::Subscription);
        assert_eq!(parse_with_env("cursor", true, "Authenticated via API key", no_env), Status::Api);
        assert_eq!(parse_with_env("cursor", false, "Not Logged In", no_env), Status::SignedOut);
        assert_eq!(parse_with_env("cursor", false, "Not Logged In", |k| k == "CURSOR_API_KEY"), Status::Api);
        assert_eq!(parse_with_env("cursor", false, "Not Logged In", |k| k == "CURSOR_AUTH_TOKEN"), Status::Api);
        assert_eq!(parse_with_env("cursor", false, "unknown command 'status'", no_env), Status::Unknown);
        assert_eq!(parse_with_env("cursor", true, "Usage: cursor-agent [OPTIONS]", no_env), Status::Unknown);

        assert_eq!(parse_with_env("grok", true, "user@example.com", no_env), Status::Subscription);
        assert_eq!(parse_with_env("grok", true, "API key active", no_env), Status::Api);
        assert_eq!(parse_with_env("grok", false, "Not logged in", no_env), Status::SignedOut);
        assert_eq!(parse_with_env("grok", false, "Not logged in", |k| k == "XAI_API_KEY"), Status::Api);
        assert_eq!(parse_with_env("grok", false, "network error", no_env), Status::Unknown);
        assert_eq!(parse_with_env("grok", true, "  ", no_env), Status::Unknown);
        assert_eq!(parse_with_env("grok", true, "hello from grok", no_env), Status::Unknown);
        assert_eq!(parse_with_env("grok", true, "Usage: grok whoami", no_env), Status::Unknown);
        assert_eq!(parse_with_env("grok", true, "Logged in as user@x.ai", no_env), Status::Subscription);
        assert_eq!(parse_with_env("grok", true, "subscription: SuperGrok", no_env), Status::Subscription);
        assert_eq!(parse_with_env("grok", true, "unauthenticated", no_env), Status::SignedOut);

        assert_eq!(parse_with_env("kiro", true, "Logged in via AWS Builder ID", no_env), Status::Subscription);
        assert_eq!(parse_with_env("kiro", false, "Not logged in. Run 'kiro-cli login'", no_env), Status::SignedOut);
        assert_eq!(parse_with_env("kiro", false, "timeout", no_env), Status::Unknown);

        assert_eq!(parse_with_env("auggie", true, "Logged in as: user@example.com\nStatus: Active", no_env), Status::Subscription);
        assert_eq!(parse_with_env("auggie", false, "Status: Not logged in", no_env), Status::SignedOut);
        assert_eq!(parse_with_env("auggie", false, "error", no_env), Status::Unknown);

        assert_eq!(parse_with_env("devin", true, "Logged in as user@company.com", no_env), Status::Subscription);
        assert_eq!(parse_with_env("devin", false, "Not authenticated. Run 'devin auth login'", no_env), Status::SignedOut);
        assert_eq!(parse_with_env("devin", false, "Not authenticated", |k| k == "WINDSURF_API_KEY"), Status::Api);
        assert_eq!(parse_with_env("devin", true, "unauthenticated", no_env), Status::SignedOut);
        assert_eq!(parse_with_env("devin", true, "unauthenticated", |k| k == "WINDSURF_API_KEY"), Status::Api);
        assert_eq!(parse_with_env("devin", true, "authenticated as user", no_env), Status::Subscription);
        assert_eq!(parse_with_env("devin", false, "rpc error", no_env), Status::Unknown);

        assert_eq!(parse_with_env("kilo", true, "kilo (built-in)   OAuth   Connected (Active)\nanthropic  API Key  Not Configured", no_env), Status::Saved);
        assert_eq!(parse_with_env("kilo", true, "openai   API Key   Configured", no_env), Status::Saved);
        assert_eq!(parse_with_env("kilo", true, "No credentials configured", no_env), Status::SignedOut);
        assert_eq!(parse_with_env("kilo", true, "anthropic  API Key  Not Configured", no_env), Status::Unknown);
        assert_eq!(parse_with_env("kilo", false, "failed", no_env), Status::Unknown);
    }
    #[test]
    fn resolves_env_and_external_for_non_probed_presets() {
        let no_env = |_: &str| false;
        for name in ["agy", "copilot", "kimi", "cline", "amp", "vibe", "qoder", "stakpak", "goose", "qwen", "droid", "vtcode", "muse", "codebuddy", "custom-agent"] {
            assert_eq!(parse_with_env(name, true, "", no_env), Status::External, "expected External for {name}");
        }
        assert_eq!(env_status_with("agy", |k| k == "GEMINI_API_KEY"), Some(Status::Api));
        assert_eq!(env_status_with("copilot", |k| k == "COPILOT_PROVIDER_API_KEY"), Some(Status::Api));
        assert_eq!(env_status_with("copilot", |k| k == "COPILOT_GITHUB_TOKEN"), Some(Status::Saved));
        assert_eq!(env_status_with("copilot", |k| k == "GH_TOKEN"), Some(Status::Saved));
        assert_eq!(env_status_with("copilot", |k| k == "GITHUB_TOKEN"), Some(Status::Saved));
        assert_eq!(env_status_with("kimi", |k| k == "KIMI_API_KEY"), Some(Status::Api));
        assert_eq!(env_status_with("cline", |k| k == "CLINE_API_KEY"), Some(Status::Api));
        assert_eq!(env_status_with("qoder", |k| k == "QODER_PERSONAL_ACCESS_TOKEN"), Some(Status::Saved));
        assert_eq!(env_status_with("vibe", |k| k == "MISTRAL_API_KEY"), Some(Status::Api));
        assert_eq!(env_status_with("amp", |k| k == "AMP_API_KEY"), Some(Status::Api));
        assert_eq!(env_status_with("stakpak", |k| k == "STAKPAK_API_KEY"), Some(Status::Api));
        assert_eq!(env_status_with("goose", |_| true), None);
    }
    #[test]
    fn maps_login_commands_and_preset_binaries() {
        assert_eq!(binary("cursor"), "cursor-agent");
        assert_eq!(binary("kiro"), "kiro-cli");
        assert_eq!(binary("amp"), "amp-acp");
        assert_eq!(binary("agy"), "agy");
        assert_eq!(login("agy"), Some(("agy", &["acp", "--login"][..])));
        assert_eq!(login("cursor"), Some(("cursor-agent", &["login"][..])));
        assert_eq!(login("copilot"), Some(("copilot", &["login"][..])));
        assert_eq!(login("grok"), Some(("grok", &["login"][..])));
        assert_eq!(login("kiro"), Some(("kiro-cli", &["login"][..])));
        assert_eq!(login("kimi"), Some(("kimi", &["login"][..])));
        assert_eq!(login("cline"), Some(("cline", &["auth"][..])));
        assert_eq!(login("auggie"), Some(("auggie", &["auth", "login"][..])));
        assert_eq!(login("devin"), Some(("devin", &["auth", "login"][..])));
        assert_eq!(login("kilo"), Some(("kilo", &["auth", "login"][..])));
        assert_eq!(login("amp"), Some(("amp-acp", &["--setup"][..])));
        assert_eq!(login("github"), Some(("gh", &["auth", "login", "--web", "--git-protocol", "https"][..])));
        assert_eq!(login("qwen"), None);
        assert_eq!(login("unknown-agent"), None);
    }
    #[test]
    fn provides_docs_urls_for_supported_providers() {
        for name in ["claude", "codex", "agy", "opencode", "cursor", "copilot", "grok", "droid", "goose", "kiro", "kimi", "devin", "auggie", "cline", "qwen", "kilo", "vibe", "amp", "stakpak", "vtcode"] {
            let url = docs(name).unwrap_or_else(|| panic!("missing docs for {name}"));
            assert!(url.starts_with("https://"), "bad docs url for {name}: {url}");
        }
        assert_eq!(docs("unknown-agent"), None);
    }
    #[tokio::test]
    async fn probe_reports_missing_when_not_installed_and_external_for_unprobed() {
        assert_eq!(probe("cursor", false).await, Status::Missing);
        assert_eq!(probe("agy", false).await, Status::Missing);
        assert_eq!(probe("goose", true).await, Status::External);
        assert_eq!(probe("qwen", true).await, Status::External);
    }
    #[tokio::test]
    async fn probe_bin_executes_fake_cli_and_parses_output() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let ok_bin = dir.path().join("cursor-agent-ok");
        std::fs::write(&ok_bin, "#!/bin/sh\necho 'Logged in as dev@example.com (Pro)'\n").unwrap();
        std::fs::set_permissions(&ok_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(probe_bin("cursor", Some(ok_bin.to_str().unwrap()), true).await, Status::Subscription);

        let out_bin = dir.path().join("kiro-cli-out");
        std::fs::write(&out_bin, "#!/bin/sh\necho 'Not logged in' >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&out_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(probe_bin("kiro", Some(out_bin.to_str().unwrap()), true).await, Status::SignedOut);

        let err_bin = dir.path().join("grok-err");
        std::fs::write(&err_bin, "#!/bin/sh\necho 'unknown flag' >&2\nexit 2\n").unwrap();
        std::fs::set_permissions(&err_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(probe_bin("grok", Some(err_bin.to_str().unwrap()), true).await, Status::Unknown);
    }
}
