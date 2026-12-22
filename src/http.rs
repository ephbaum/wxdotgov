//! Shared HTTP client construction.
//!
//! Both upstream services this tool talks to — the National Weather Service API
//! and OpenStreetMap's Nominatim — require a User-Agent that identifies the
//! application and provides a way to make contact. Nominatim's usage policy is
//! explicit that requests without one may be blocked. Building the client in one
//! place keeps that header from drifting between call sites.
//!
//! `reqwest::Client` owns a connection pool and is designed to be built once and
//! reused, so it is cached here rather than constructed per request.

use anyhow::{Context, Result};
use std::sync::OnceLock;
use std::time::Duration;

/// Contact point advertised to upstream APIs. Both services accept a project URL
/// in place of an email address.
const CONTACT: &str = "https://github.com/ephbaum/wxdotgov";

/// Ceiling on a single request. `reqwest` applies no timeout by default, which
/// previously let an unresponsive upstream hang the CLI indefinitely.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Environment variable allowing operators to override the User-Agent, e.g. to
/// substitute their own contact address when running a fork.
const USER_AGENT_ENV: &str = "WXDOTGOV_USER_AGENT";

/// The User-Agent sent to both upstream APIs.
///
/// Derived from the crate name and version so it cannot fall out of step with
/// `Cargo.toml` the way the previous hardcoded `RustWeatherCLI/0.1` string did.
pub fn user_agent() -> String {
    match std::env::var(USER_AGENT_ENV) {
        Ok(custom) if !custom.trim().is_empty() => custom,
        _ => format!(
            "{}/{} ({})",
            env!("CARGO_PKG_NAME"),
            env!("CARGO_PKG_VERSION"),
            CONTACT
        ),
    }
}

/// Read an upstream base-URL override from the environment variable `var`.
///
/// Unset or blank means "use the built-in default", mirroring
/// `WXDOTGOV_USER_AGENT`. These exist so the end-to-end tests in `tests/cli.rs`
/// can point the compiled binary at local mock servers; they also let an
/// operator target a self-hosted Nominatim or a caching proxy in front of the
/// NWS API.
pub fn base_url_override(var: &str) -> Result<Option<String>> {
    parse_base_url(var, std::env::var(var).ok())
}

/// The pure half of [`base_url_override`], split out so it can be tested
/// without mutating process-wide environment state.
///
/// The value is validated up front: a typo would otherwise surface as an opaque
/// reqwest "builder error" with no mention of the variable responsible. A
/// trailing slash is trimmed because callers append paths starting with `/`.
fn parse_base_url(var: &str, raw: Option<String>) -> Result<Option<String>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let url = reqwest::Url::parse(trimmed)
        .with_context(|| format!("{var} is not a valid URL: '{trimmed}'"))?;
    if !matches!(url.scheme(), "http" | "https") {
        anyhow::bail!("{var} must be an http or https URL, got '{trimmed}'");
    }

    Ok(Some(trimmed.trim_end_matches('/').to_string()))
}

static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

/// A process-wide HTTP client carrying the shared User-Agent and timeouts.
pub fn client() -> Result<&'static reqwest::Client> {
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }

    let client = reqwest::Client::builder()
        .user_agent(user_agent())
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .context("Error building HTTP client")?;

    // A concurrent caller may have won the race; its client is equivalent.
    Ok(CLIENT.get_or_init(|| client))
}

/// Read an error response body for use in a message, bounded so a full HTML
/// page cannot flood the terminal.
///
/// Both upstream services answer some failures with HTML rather than JSON --
/// Nominatim does it for blocked and rate-limited requests -- so an unbounded
/// interpolation of the body into an error is a page of markup in the user's
/// scrollback. Reading the body is itself fallible, and a failure there is not
/// worth surfacing in place of the status that actually caused the error, so
/// this reports the absence instead of propagating.
pub async fn error_body(response: reqwest::Response) -> String {
    const MAX: usize = 200;

    let body = response.text().await.unwrap_or_default();
    let body = body.trim();

    if body.is_empty() {
        return "<no response body>".to_string();
    }
    if body.chars().count() <= MAX {
        return body.to_string();
    }
    let head: String = body.chars().take(MAX).collect();
    format!("{head}...")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agent_reports_crate_name_and_version() {
        // Guards against the placeholder-contact regression: the UA must carry
        // the real crate version and a reachable contact, never a stub address.
        let ua = user_agent();
        assert!(
            ua.starts_with(concat!(env!("CARGO_PKG_NAME"), "/")),
            "got: {ua}"
        );
        assert!(ua.contains(env!("CARGO_PKG_VERSION")), "got: {ua}");
        assert!(ua.contains(CONTACT), "got: {ua}");
        assert!(
            !ua.contains("example.com"),
            "placeholder contact in UA: {ua}"
        );
    }

    #[test]
    fn base_url_unset_or_blank_uses_default() {
        assert_eq!(parse_base_url("V", None).unwrap(), None);
        assert_eq!(parse_base_url("V", Some(String::new())).unwrap(), None);
        assert_eq!(parse_base_url("V", Some("  ".into())).unwrap(), None);
    }

    #[test]
    fn base_url_is_trimmed() {
        assert_eq!(
            parse_base_url("V", Some(" http://127.0.0.1:1234/ ".into())).unwrap(),
            Some("http://127.0.0.1:1234".to_string())
        );
        assert_eq!(
            parse_base_url("V", Some("https://example.org/nominatim".into())).unwrap(),
            Some("https://example.org/nominatim".to_string())
        );
    }

    #[test]
    fn base_url_rejects_garbage_naming_the_variable() {
        for bad in ["not a url", "ftp://example.org", "127.0.0.1:8080"] {
            let err = parse_base_url("WXDOTGOV_NWS_URL", Some(bad.into()))
                .expect_err(bad)
                .to_string();
            assert!(err.contains("WXDOTGOV_NWS_URL"), "{bad}: {err}");
        }
    }

    #[test]
    fn client_is_reused_across_calls() {
        let first = client().expect("client should build");
        let second = client().expect("client should build");
        assert!(
            std::ptr::eq(first, second),
            "client should be cached, not rebuilt"
        );
    }
}
