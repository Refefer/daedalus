//! Shared helpers for engines that call remote OpenAI-compatible services from worker threads.

use std::time::Duration;

use url::Url;

pub fn blocking_client(timeout: Duration) -> anyhow::Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(timeout)
        .build()?)
}

/// `base` + `path`, keeping any path prefix such as `/v1`.
pub fn endpoint(base: &Url, path: &str) -> anyhow::Result<Url> {
    let mut base = base.clone();
    if !base.path().ends_with('/') {
        base.set_path(&format!("{}/", base.path()));
    }
    Ok(base.join(path)?)
}

/// The first part of an error response body, for messages.
pub fn error_body(resp: reqwest::blocking::Response) -> String {
    resp.text().unwrap_or_default().chars().take(300).collect()
}
