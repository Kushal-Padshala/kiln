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
        "opencode" => Some(("opencode", &["auth", "login"])),
        // GitHub for issues and PRs: gh owns the browser sign-in and the token.
        "github" => Some(("gh", &["auth", "login", "--web", "--git-protocol", "https"])),
        _ => None,
    }
}
pub fn docs(name: &str) -> Option<&'static str> {
    match name {
        "claude" => Some("https://code.claude.com/docs/en/setup"),
        "codex" => Some("https://developers.openai.com/codex/cli"),
        "opencode" => Some("https://opencode.ai/docs"),
        _ => None,
    }
}
fn parse(name: &str, success: bool, text: &str) -> Status {
    if name == "opencode" {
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
        return if counts.iter().any(|&n| n > 0) { Status::Saved }
            else if !counts.is_empty() { Status::SignedOut } else { Status::Unknown };
    }
    if name == "claude" {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else { return Status::Unknown };
        return match v["loggedIn"].as_bool() {
            Some(false) => Status::SignedOut,
            Some(true) if v["authMethod"] == "claude.ai" => Status::Subscription,
            Some(true) => Status::Api,
            None => Status::Unknown,
        };
    }
    let text = text.to_ascii_lowercase();
    if success && text.contains("logged in using chatgpt") { Status::Subscription }
    else if success && text.contains("api key") { Status::Api }
    else if text.contains("not logged in") { Status::SignedOut }
    else { Status::Unknown }
}
pub async fn probe(name: &str, installed: bool) -> Status {
    if !installed { return Status::Missing; }
    let args: &[&str] = match name {
        "claude" => &["auth", "status", "--json"],
        "codex" => &["login", "status"],
        "opencode" => &["auth", "list", "--pure"],
        _ => return Status::External,
    };
    let output = tokio::time::timeout(Duration::from_secs(8), Command::new(name).args(args)
        .stdin(std::process::Stdio::null()).kill_on_drop(true).output()).await;
    let Ok(Ok(o)) = output else { return Status::Unknown };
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
}
