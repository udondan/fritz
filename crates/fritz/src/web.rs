//! The requests to servers on the internet, which only some commands make:
//! `fritz version --check` and `fritz firmware notes`. They name the program
//! and nothing else about the caller.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use reqwest::Url;
use reqwest::redirect::Policy;
use rustls::ClientConfig;
use rustls_platform_verifier::BuilderVerifierExt;

pub(crate) const TIMEOUT: Duration = Duration::from_secs(10);

/// The URL `given` by the variable `name`, or `default`. Plain HTTP only to
/// loopback addresses, so that the answer cannot be changed on the way.
pub(crate) fn url(name: &str, given: Option<&str>, default: &str) -> anyhow::Result<Url> {
    let url = given.unwrap_or(default);
    let url = Url::parse(url).with_context(|| format!("{name} is not a URL"))?;
    match url.scheme() {
        "https" => Ok(url),
        "http" if is_loopback(&url) => Ok(url),
        _ => bail!("{name} must be an https URL, or http to a loopback address"),
    }
}

fn is_loopback(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    host == "localhost"
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// An HTTP client that trusts the roots of the system and takes the proxy
/// from `HTTPS_PROXY`, except for loopback addresses.
pub(crate) fn client(
    url: &Url,
    timeout: Duration,
    redirect: Policy,
) -> anyhow::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .user_agent("fritz")
        .timeout(timeout)
        .redirect(redirect)
        .https_only(url.scheme() == "https");
    if is_loopback(url) {
        builder = builder.no_proxy();
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(BuilderVerifierExt::with_platform_verifier)
        .map(|tls| builder.tls_backend_preconfigured(tls.with_no_client_auth()))
        .map_err(anyhow::Error::from)
        .and_then(|builder| builder.build().map_err(anyhow::Error::from))
}

/// Why a request to `server` failed.
pub(crate) fn error(server: &str, error: &reqwest::Error, timeout: Duration) -> anyhow::Error {
    if error.is_timeout() {
        anyhow::anyhow!(
            "{server} did not answer within {} seconds",
            timeout.as_secs_f32()
        )
    } else {
        anyhow::anyhow!("cannot reach {server}, are you offline? ({error})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: &str = "https://example.com/default";

    #[test]
    fn sets_up_https_clients_without_connecting() {
        let url = url("NAME", None, DEFAULT).unwrap();
        assert!(client(&url, TIMEOUT, Policy::none()).is_ok());
    }

    #[test]
    fn allows_plain_http_only_to_loopback() {
        assert_eq!(url("NAME", None, DEFAULT).unwrap().as_str(), DEFAULT);
        for allowed in [
            "https://example.com/releases",
            "http://127.0.0.1:1/releases",
            "http://[::1]:1/releases",
            "http://localhost:1/releases",
        ] {
            let url = url("NAME", Some(allowed), DEFAULT).unwrap();
            assert_eq!(url.as_str(), allowed);
        }
        for refused in ["http://example.com/releases", "ftp://127.0.0.1/", "nothing"] {
            assert!(url("NAME", Some(refused), DEFAULT).is_err(), "{refused}");
        }
        assert!(!is_loopback(&Url::parse("file:///tmp").unwrap()));
    }
}
