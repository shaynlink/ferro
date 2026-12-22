//! Validation for URLs handed to native "open" capabilities.

use ferro_sdk::{FerroError, FerroErrorKind};

/// Validates whether `url` is safe to pass to a native shell-open capability.
///
/// Only `https://`, loopback `http://` and `devtools://` URLs are allowed. Loopback hosts are
/// matched exactly so `http://localhost.example.com` is rejected.
///
/// # Errors
///
/// Returns [`FerroError`] with [`FerroErrorKind::Runtime`] when the scheme or host is disallowed.
pub fn validate_external_url(url: &str) -> Result<(), FerroError> {
    let trimmed = url.trim();
    if trimmed.starts_with("https://") || trimmed.starts_with("devtools://") {
        return Ok(());
    }
    if let Some(rest) = trimmed.strip_prefix("http://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        if host == "localhost"
            || host.starts_with("localhost:")
            || host == "127.0.0.1"
            || host.starts_with("127.0.0.1:")
            || host == "[::1]"
            || host.starts_with("[::1]:")
        {
            return Ok(());
        }
    }
    Err(FerroError::new(
        FerroErrorKind::Runtime,
        format!("disallowed external URL `{url}`"),
    ))
}

#[cfg(test)]
mod tests {
    use super::validate_external_url;

    #[test]
    fn validates_safe_external_and_local_urls() {
        assert!(validate_external_url("https://github.com/shaynlink/ferro").is_ok());
        assert!(validate_external_url("http://localhost:1420/").is_ok());
        assert!(validate_external_url("http://127.0.0.1:8080/health").is_ok());
        assert!(validate_external_url("http://[::1]:9000/").is_ok());
        assert!(validate_external_url("devtools://devtools/bundled/js_app.html").is_ok());
        assert!(validate_external_url("http://example.com").is_err());
        assert!(validate_external_url("http://localhost.evil.com").is_err());
        assert!(validate_external_url("file:///etc/passwd").is_err());
    }
}
