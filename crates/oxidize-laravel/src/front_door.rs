//! Front-door mode: the Rust app serves its own routes and passes every other request to the PHP
//! app, so one URL serves both apps in development.
//!
//! Set `OXIDIZE_FRONT_DOOR` to the PHP app's URL, such as `http://127.0.0.1:8001`
//! (`php artisan oxidize:dev` does this). [`OxidizeServiceProvider`](crate::OxidizeServiceProvider)
//! then registers a catch-all route and a fallback for `/`, outside the `web` and `api` middleware
//! groups, that proxy the request: the method (undoing the framework's form method spoofing), path, query, headers,
//! cookies and the streamed body go to PHP, and PHP's status, headers and streamed body come back
//! untouched, redirects included. WebSocket and other HTTP/1.1 upgrades pass through, and
//! streamed responses such as server-sent events are relayed as they arrive.
//!
//! The Rust router is the only routing table: a route defined in the Rust app is served by Rust,
//! anything else reaches PHP, with any method and under any prefix, `/api` included. The
//! application's own fallback would still take `/`, so remove `route.fallback(..)` from
//! `src/routes/web.rs` (`oxidize:install` does). A request with a method other than GET or HEAD
//! to `/` itself gets a 404 from Rust. The catch-all answers before the files in the Rust app's
//! `public/` directory, so PHP serves those paths; in development Vite serves the Rust app's
//! assets.
//!
//! The `Host` header is kept, so PHP builds links and redirects for the URL the browser uses.
//! For an upstream that routes by host name, such as a Herd site, set `OXIDIZE_FRONT_DOOR_HOST`
//! to `upstream` to send the upstream's host instead. `X-Forwarded-For`, `-Host`, `-Proto` and
//! `-Port` describe the original request.
//!
//! Front-door mode makes the Rust process a single point of failure for the whole site. Use it
//! for development. In production, put Nginx, Caddy or Traefik in front of both apps
//! (`php artisan oxidize:proxy`).

use std::sync::OnceLock;

use laravel::container::Inject;
use laravel::http::{Request, Response, StatusCode};
use reqwest::header::{self, HeaderMap, HeaderName, HeaderValue};

/// The front door's settings, from `OXIDIZE_FRONT_DOOR` and `OXIDIZE_FRONT_DOOR_HOST`.
#[derive(Debug, Clone)]
pub struct FrontDoor {
    /// The PHP app's base URL, without a trailing slash.
    pub upstream: String,
    /// Send the upstream's host instead of the browser's.
    pub upstream_host: bool,
    client: reqwest::Client,
}

/// Headers that describe one connection and never travel through a proxy (RFC 9110, 7.6.1).
const HOP_BY_HOP: [&str; 8] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
];

impl FrontDoor {
    /// Reads `OXIDIZE_FRONT_DOOR`. `None` when it's unset or empty: front-door mode is off.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let upstream = lookup("OXIDIZE_FRONT_DOOR").filter(|url| !url.trim().is_empty())?;

        Some(Self::new(
            &upstream,
            lookup("OXIDIZE_FRONT_DOOR_HOST").as_deref() == Some("upstream"),
        ))
    }

    /// A front door to `upstream`, such as `http://127.0.0.1:8001`.
    pub fn new(upstream: &str, upstream_host: bool) -> Self {
        Self {
            upstream: upstream.trim().trim_end_matches('/').to_owned(),
            upstream_host,
            client: client(),
        }
    }
}

fn client() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

    CLIENT
        .get_or_init(|| {
            // The framework builds rustls without a default provider and installs ring itself
            // (laravel-rust-core's tls.rs). Only one provider can be the default, so this matches
            // it; rustls 0.23.48 deprecated ring's for lacking post-quantum key exchange...
            if rustls::crypto::CryptoProvider::get_default().is_none() {
                #[allow(deprecated)]
                let _ = rustls::crypto::ring::default_provider().install_default();
            }

            reqwest::Client::builder()
                // Redirects go back to the browser untouched...
                .redirect(reqwest::redirect::Policy::none())
                .http1_only()
                .no_proxy()
                .build()
                .expect("the HTTP client builds")
        })
        .clone()
}

/// The fallback handler that sends a request to the PHP app.
pub async fn proxy(front_door: Inject<FrontDoor>, request: Request) -> Response {
    let is_secure = request.is_secure();
    let client_ip = request.ip();
    let path_and_query = request
        .uri()
        .path_and_query()
        .map_or("/", |path| path.as_str())
        .to_owned();

    let mut request = request.into_http();
    let original_method = original_method(&mut request).await;
    let browser_host = request.headers().get(header::HOST).cloned();
    let upgrade = request.headers().get(header::UPGRADE).cloned();
    let client_upgrade = upgrade.is_some().then(|| hyper::upgrade::on(&mut request));

    let mut headers = forwarded_headers(request.headers(), upgrade.as_ref());
    match (&browser_host, front_door.upstream_host) {
        (Some(host), false) => {
            headers.insert(header::HOST, host.clone());
        }
        _ => {
            headers.remove(header::HOST);
        }
    }
    if let Some(host) = &browser_host {
        headers.insert("x-forwarded-host", host.clone());
        if let Some(port) = host
            .to_str()
            .ok()
            .and_then(|host| host.rsplit_once(':'))
            .map(|(_, port)| port)
            && let Ok(port) = HeaderValue::from_str(port)
        {
            headers.insert("x-forwarded-port", port);
        }
    }
    let forwarded_for = match request
        .headers()
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
    {
        Some(previous) => format!("{previous}, {client_ip}"),
        None => client_ip.to_string(),
    };
    if let Ok(value) = HeaderValue::from_str(&forwarded_for) {
        headers.insert("x-forwarded-for", value);
    }
    headers.insert(
        "x-forwarded-proto",
        HeaderValue::from_static(if is_secure { "https" } else { "http" }),
    );

    let has_body = request.headers().contains_key(header::CONTENT_LENGTH)
        || request.headers().contains_key(header::TRANSFER_ENCODING);
    let body = request.into_body();

    let mut upstream = front_door
        .client
        .request(
            original_method,
            format!("{}{path_and_query}", front_door.upstream),
        )
        .headers(headers);
    if has_body {
        upstream = upstream.body(reqwest::Body::wrap_stream(body.into_data_stream()));
    }

    let response = match upstream.send().await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(upstream = %front_door.upstream, error = %error, "Oxidize front door: the PHP app didn't answer");

            return Response::new(format!(
                "Oxidize front door: the PHP app at {} isn't answering. Start it, or check OXIDIZE_FRONT_DOOR.",
                front_door.upstream
            ))
            .with_status(StatusCode::BAD_GATEWAY);
        }
    };

    let status = response.status();
    let mut builder = http::Response::builder().status(status);
    if let Some(response_headers) = builder.headers_mut() {
        for (name, value) in response.headers() {
            if !is_hop_by_hop(name)
                || (status == StatusCode::SWITCHING_PROTOCOLS && is_upgrade_header(name))
            {
                response_headers.append(name.clone(), value.clone());
            }
        }
    }

    if status == StatusCode::SWITCHING_PROTOCOLS
        && let Some(client_upgrade) = client_upgrade
    {
        tokio::spawn(async move {
            let (Ok(client), Ok(mut php)) = (client_upgrade.await, response.upgrade().await) else {
                tracing::warn!("Oxidize front door: an upgraded connection couldn't be relayed");
                return;
            };
            let mut client = hyper_util::rt::TokioIo::new(client);
            let _ = tokio::io::copy_bidirectional(&mut client, &mut php).await;
        });

        return Response::from_http(
            builder
                .body(axum::body::Body::empty())
                .expect("a valid response"),
        );
    }

    Response::from_http(
        builder
            .body(axum::body::Body::from_stream(response.bytes_stream()))
            .expect("a valid response"),
    )
}

/// The method the browser sent. The framework's global `SpoofMethods` middleware turns a `POST`
/// with `_method` (or `X-HTTP-Method-Override`) into `PUT`, `PATCH` or `DELETE` before routing.
/// PHP does that itself from the same field, so it gets the `POST` back.
async fn original_method(request: &mut http::Request<axum::body::Body>) -> http::Method {
    let method = request.method().clone();
    if !matches!(
        method,
        http::Method::PUT | http::Method::PATCH | http::Method::DELETE
    ) {
        return method;
    }

    let spoofed = |value: Option<&str>| {
        value.is_some_and(|value| value.eq_ignore_ascii_case(method.as_str()))
    };
    let header = request
        .headers()
        .get("x-http-method-override")
        .and_then(|value| value.to_str().ok());
    let query = request
        .uri()
        .query()
        .and_then(|query| form_field(query.as_bytes(), "_method"));
    if spoofed(header) || spoofed(query.as_deref()) {
        return http::Method::POST;
    }

    // SpoofMethods reads `_method` only from a URL-encoded body it has already buffered, so
    // reading it again here stays within the framework's body limit...
    let urlencoded = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("application/x-www-form-urlencoded"));
    if !urlencoded {
        return method;
    }

    let body = std::mem::take(request.body_mut());
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return method;
    };
    let field = form_field(&bytes, "_method");
    *request.body_mut() = axum::body::Body::from(bytes);

    if spoofed(field.as_deref()) {
        http::Method::POST
    } else {
        method
    }
}

/// A field of a URL-encoded form or query string, decoded.
fn form_field(form: &[u8], name: &str) -> Option<String> {
    form.split(|byte| *byte == b'&').find_map(|pair| {
        let (key, value) = match pair.iter().position(|byte| *byte == b'=') {
            Some(index) => (&pair[..index], &pair[index + 1..]),
            None => (pair, &[][..]),
        };
        (percent_decode(key) == name.as_bytes())
            .then(|| String::from_utf8_lossy(&percent_decode(value)).into_owned())
    })
}

fn percent_decode(value: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::with_capacity(value.len());
    let mut index = 0;
    while index < value.len() {
        match value[index] {
            b'+' => decoded.push(b' '),
            b'%' if index + 2 < value.len() => {
                match std::str::from_utf8(&value[index + 1..index + 3])
                    .ok()
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                {
                    Some(byte) => {
                        decoded.push(byte);
                        index += 2;
                    }
                    None => decoded.push(b'%'),
                }
            }
            byte => decoded.push(byte),
        }
        index += 1;
    }

    decoded
}

fn is_hop_by_hop(name: &HeaderName) -> bool {
    HOP_BY_HOP.contains(&name.as_str()) || name == header::UPGRADE
}

fn is_upgrade_header(name: &HeaderName) -> bool {
    name == header::UPGRADE || name == header::CONNECTION
}

/// The request's headers without the hop-by-hop ones, except an upgrade's `Connection` and
/// `Upgrade`, and without those the `Connection` header names.
fn forwarded_headers(original: &HeaderMap, upgrade: Option<&HeaderValue>) -> HeaderMap {
    let named_by_connection: Vec<String> = original
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|name| name.trim().to_ascii_lowercase())
        .collect();

    let mut headers = HeaderMap::with_capacity(original.len());
    for (name, value) in original {
        if is_hop_by_hop(name)
            || named_by_connection
                .iter()
                .any(|named| named == name.as_str())
        {
            continue;
        }
        headers.append(name.clone(), value.clone());
    }

    if let Some(upgrade) = upgrade {
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(header::UPGRADE, upgrade.clone());
    }

    headers
}
