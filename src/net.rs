//! HTTP, shared by feeds, the catalog and article pictures.

use std::sync::OnceLock;
use std::time::Duration;

use anyhow::Result;

pub fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .user_agent(concat!("B-Reader/", env!("CARGO_PKG_VERSION")))
            .build()
            .into()
    })
}

/// Errors without the URL: addresses can carry credentials or tokens.
pub fn clean(e: ureq::Error) -> anyhow::Error {
    match e {
        ureq::Error::StatusCode(code) => anyhow::anyhow!("the server answered {code}"),
        ureq::Error::Timeout(_) => anyhow::anyhow!("the server took too long"),
        ureq::Error::Io(_)
        | ureq::Error::ConnectionFailed
        | ureq::Error::HostNotFound
        | ureq::Error::ConnectProxyFailed(_) => anyhow::anyhow!("no connection"),
        ureq::Error::BodyExceedsLimit(_) => anyhow::anyhow!("the server sent too much"),
        _ => anyhow::anyhow!("request failed"),
    }
}

/// The body of `url`, up to 64 MiB.
pub fn get(url: &str) -> Result<Vec<u8>> {
    let mut response = agent().get(url).call().map_err(clean)?;
    response
        .body_mut()
        .with_config()
        .limit(64 << 20)
        .read_to_vec()
        .map_err(clean)
}

/// `href` as seen from the page at `base`.
pub fn join(base: &str, href: &str) -> Option<String> {
    Some(url::Url::parse(base).ok()?.join(href).ok()?.into())
}
