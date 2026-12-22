//! Which URL a venue endpoint that carries credentials may be set to, shared
//! by the config check and the venue that connects to it.

use url::{Host, Url};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndpointTransport {
    Http,
    WebSocket,
}

/// Check that credentials may be sent to `url`: `https://` or `wss://` to any
/// host, or plain `http://` or `ws://` to a loopback one (a local proxy).
///
/// User info is refused: `http://localhost:x@example.com` names the host
/// `example.com`. The error does not repeat the URL, which could hold a secret.
pub fn check_endpoint_url(url: &str, transport: EndpointTransport) -> Result<(), String> {
    let (secure, plain) = match transport {
        EndpointTransport::Http => ("https", "http"),
        EndpointTransport::WebSocket => ("wss", "ws"),
    };
    let allowed = Url::parse(url.trim()).is_ok_and(|url| {
        let loopback = match url.host() {
            Some(Host::Domain(name)) => name == "localhost",
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            None => return false,
        };
        let scheme = url.scheme() == secure || (url.scheme() == plain && loopback);
        scheme && url.username().is_empty() && url.password().is_none()
    });
    allowed.then_some(()).ok_or_else(|| {
        format!("must be a {secure}:// URL ({plain}:// only to a loopback host) without user info")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use EndpointTransport::{Http, WebSocket};

    #[test]
    fn credentials_go_only_over_tls_or_to_a_loopback_host() {
        for (transport, url) in [
            (Http, "https://api.bitget.com"),
            (Http, "http://127.0.0.2:8080"),
            (Http, "HTTP://LOCALHOST:8080/path"),
            (WebSocket, "wss://ws.bitget.com/v3/ws/private"),
            (WebSocket, "ws://[::1]:8081/v3/ws/private"),
        ] {
            assert_eq!(check_endpoint_url(url, transport), Ok(()), "{url}");
        }
        for (transport, url) in [
            // Plain text to another host, even one that starts like loopback.
            (Http, "http://rest.example.com"),
            (Http, "http://0.0.0.0"),
            (Http, "http://127.0.0.1.example.com"),
            (WebSocket, "ws://localhostx"),
            // Another scheme, or none.
            (WebSocket, "https://api.bitget.com"),
            (Http, "https://"),
            (Http, "api.bitget.com"),
            // User info, whatever the host and scheme.
            (Http, "http://localhost:x@example.com"),
            (Http, "http://user@localhost"),
            (WebSocket, "wss://token@ws.example.com/v3/ws/private"),
        ] {
            let error = check_endpoint_url(url, transport).unwrap_err();
            assert!(error.contains("without user info"), "{url}");
            assert!(!error.contains("example.com"), "{error}");
        }
    }
}
