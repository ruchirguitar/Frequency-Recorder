//! Keeps other websites away from the app's page on this PC.
//!
//! 127.0.0.1 has no password, and any site open in a browser on this PC can
//! send requests there. The browser's own rules stop most of it, but a site
//! can point its own name at 127.0.0.1 ("DNS rebinding") and then counts as
//! the same site. So the app answers only when it's addressed as this PC, and
//! only requests its own page sent. Other devices use the network listener
//! (remote.rs), whose sign-in cookie doesn't follow to another name.

use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).map(|v| v.to_str().unwrap_or("?"))
}

/// Whether a Host header names this PC itself, with or without a port.
fn is_this_pc(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    name == "127.0.0.1" || name.eq_ignore_ascii_case("localhost")
}

/// Whether the browser says our own page sent this. Programs that aren't
/// browsers send neither header and are let through: they could do anything
/// to the app's files anyway.
fn from_own_page(headers: &HeaderMap, host: &str) -> bool {
    let origin_ok = text(headers, "origin").is_none_or(|o| o.eq_ignore_ascii_case(&format!("http://{host}")));
    // "none" is the user typing the address or opening a bookmark
    let site_ok = text(headers, "sec-fetch-site").is_none_or(|s| s == "same-origin" || s == "none");
    origin_ok && site_ok
}

pub async fn only(req: Request, next: Next) -> Response {
    let host = text(req.headers(), "host").unwrap_or_default().to_string();
    let path = req.uri().path();
    // the page itself may be opened from a link; what it can do and show may not be used from elsewhere
    let guarded = path.starts_with("/api/") || path.starts_with("/audio/");
    if !is_this_pc(&host) || (guarded && !from_own_page(req.headers(), &host)) {
        return (StatusCode::FORBIDDEN, Json(json!({"error": "Frequency Recorder only answers its own page here."}))).into_response();
    }
    let mut res = next.run(req).await;
    // nor may another site show the page inside its own, to trick someone into clicking on it
    res.headers_mut().insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_this_pc() {
        for ok in ["127.0.0.1", "127.0.0.1:5050", "localhost:49731", "LOCALHOST"] {
            assert!(is_this_pc(ok), "{ok}");
        }
        for bad in ["", "evil.example", "evil.example:5050", "127.0.0.1.evil.example", "localhost.evil.example:5050", "evil.example:127.0.0.1", "192.168.1.20:5050"] {
            assert!(!is_this_pc(bad), "{bad}");
        }
    }
}
