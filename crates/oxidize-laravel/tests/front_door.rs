//! Front-door mode: unmatched requests go to the PHP app through a fallback route, with the
//! method, headers, cookies and body intact, and PHP's response comes back untouched.

use std::net::SocketAddr;

use laravel::prelude::*;
use laravel::testing::prelude::*;
use oxidize_laravel::OxidizeServiceProvider;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A stand-in for the PHP app: echoes each request as JSON, redirects `/redirect`, and switches
/// `Upgrade: websocket` requests to an echo of raw bytes.
async fn upstream() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();

    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(serve(stream));
        }
    });

    address
}

async fn serve(mut stream: TcpStream) {
    let mut buffer = Vec::new();
    let head_end = loop {
        let mut chunk = [0_u8; 4096];
        let read = stream.read(&mut chunk).await.unwrap();
        if read == 0 {
            return;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
    };

    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let mut lines = head.lines();
    let mut request_line = lines.next().unwrap().split(' ');
    let method = request_line.next().unwrap().to_owned();
    let target = request_line.next().unwrap().to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(": "))
        .map(|(name, value)| (name.to_ascii_lowercase(), value.to_owned()))
        .collect();
    let header = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };

    if header("upgrade").as_deref() == Some("websocket") {
        stream
            .write_all(b"HTTP/1.1 101 Switching Protocols\r\nconnection: upgrade\r\nupgrade: websocket\r\n\r\n")
            .await
            .unwrap();
        let mut rest = buffer[head_end..].to_vec();
        loop {
            if !rest.is_empty() {
                stream.write_all(&rest).await.unwrap();
            }
            let mut chunk = [0_u8; 1024];
            let read = stream.read(&mut chunk).await.unwrap_or(0);
            if read == 0 {
                return;
            }
            rest = chunk[..read].to_vec();
        }
    }

    let length: usize = header("content-length").map_or(0, |length| length.parse().unwrap());
    let mut body = buffer[head_end..].to_vec();
    while body.len() < length {
        let mut chunk = [0_u8; 4096];
        let read = stream.read(&mut chunk).await.unwrap();
        body.extend_from_slice(&chunk[..read]);
    }

    let response = if target == "/redirect" {
        "HTTP/1.1 302 Found\r\nlocation: /elsewhere\r\nset-cookie: php_session=abc; path=/; httponly\r\nset-cookie: XSRF-TOKEN=xyz; path=/\r\ncontent-length: 0\r\n\r\n".to_owned()
    } else {
        let json = json!({
            "method": method,
            "target": target,
            "headers": headers.iter().map(|(name, value)| (name.clone(), Value::from(value.clone()))).collect::<serde_json::Map<_, _>>(),
            "body": String::from_utf8_lossy(&body),
        })
        .to_string();
        format!(
            "HTTP/1.1 201 Created\r\ncontent-type: application/json\r\nx-runtime: php\r\ncontent-length: {}\r\n\r\n{json}",
            json.len()
        )
    };
    stream.write_all(response.as_bytes()).await.unwrap();
}

fn app(upstream: &str) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("OXIDIZE_SESSION_DRIVER", "cookie"),
            ("OXIDIZE_FRONT_DOOR", upstream),
        ])
        .with_providers(|providers| {
            providers.add(OxidizeServiceProvider);
        })
        .with_routing(|routing, _| {
            routing
                .web(|route| {
                    route.get("/rust", async || "served by rust");
                    route.post("/rust/form", async || "posted to rust");
                })
                .api(|route| {
                    route.get("/rust", async || "rust api");
                });
        })
        .create()
}

#[laravel::test]
async fn rust_routes_stay_in_rust() {
    let address = upstream().await;
    let app = app(&format!("http://{address}"));

    let response = app.get("/rust").await;
    response.assert_ok();
    assert_eq!(response.text(), "served by rust");
}

#[laravel::test]
async fn unmatched_requests_reach_php_with_their_headers() {
    let address = upstream().await;
    let app = app(&format!("http://{address}/"));

    let response = app
        .get("/cart/items?page=2&sort=name")
        .header("host", "shop.test:8080")
        .header("cookie", "laravel-session=eyJpdiI6; XSRF-TOKEN=abc")
        .header("accept", "text/html")
        .await;

    response.assert_status(201);
    assert_eq!(response.header("x-runtime"), Some("php"));
    let echo: Value = response.json();
    assert_eq!(echo["method"], "GET");
    assert_eq!(echo["target"], "/cart/items?page=2&sort=name");
    // The PHP session cookie arrives as the browser sent it, not decrypted or dropped...
    assert_eq!(
        echo["headers"]["cookie"],
        "laravel-session=eyJpdiI6; XSRF-TOKEN=abc"
    );
    assert_eq!(echo["headers"]["host"], "shop.test:8080");
    assert_eq!(echo["headers"]["x-forwarded-host"], "shop.test:8080");
    assert_eq!(echo["headers"]["x-forwarded-port"], "8080");
    assert_eq!(echo["headers"]["x-forwarded-proto"], "http");
    assert!(echo["headers"]["x-forwarded-for"].is_string());
}

#[laravel::test]
async fn forms_keep_their_method_field_and_body() {
    let address = upstream().await;
    let app = app(&format!("http://{address}"));

    let response = app
        .post("/posts/1")
        .form([
            ("_method", "DELETE"),
            ("_token", "token"),
            ("title", "  padded  "),
        ])
        .await;

    response.assert_status(201);
    let echo: Value = response.json();
    // PHP spoofs the method from the same field, so it gets the browser's POST...
    assert_eq!(echo["method"], "POST");
    // ...and the body as sent, before TrimStrings or anything else touched it.
    assert_eq!(echo["body"], "_method=DELETE&_token=token&title=++padded++");

    let response = app.put("/posts/1").json(json!({ "title": "x" })).await;
    let echo: Value = response.json();
    assert_eq!(echo["method"], "PUT");
}

/// A form as a browser sends it, with a file after its fields.
fn upload(fields: &[(&str, &str)], file: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(
            format!("--XX\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
                .as_bytes(),
        );
    }
    body.extend_from_slice(b"--XX\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\n");
    body.extend_from_slice(file);
    body.extend_from_slice(b"\r\n--XX--\r\n");
    body
}

#[laravel::test]
async fn uploads_reach_php_whole() {
    let address = upstream().await;
    let app = app(&format!("http://{address}"));

    // Larger than the framework's 16 MB limit for uploads, which is PHP's to set here...
    let form = upload(&[("_token", "token")], &vec![b'x'; 17 * 1024 * 1024]);
    let response = app
        .post("/photos")
        .header("content-type", "multipart/form-data; boundary=XX")
        .header("content-length", form.len().to_string())
        .body(form.clone())
        .await;
    response.assert_status(201);
    let echo: Value = response.json();
    assert_eq!(echo["method"], "POST");
    assert_eq!(echo["headers"]["content-length"], form.len().to_string());
    assert!(
        echo["body"].as_str().unwrap().as_bytes() == form,
        "the form changed on the way"
    );

    // ...and a form with `_method` stays a POST: PHP reads uploads only from those.
    let form = upload(&[("_method", "PUT"), ("_token", "token")], b"pixels");
    let response = app
        .post("/photos/1")
        .header("content-type", "multipart/form-data; boundary=XX")
        .header("content-length", form.len().to_string())
        .body(form.clone())
        .await;
    response.assert_status(201);
    let echo: Value = response.json();
    assert_eq!(echo["method"], "POST");
    assert_eq!(echo["body"].as_str().unwrap().as_bytes(), form);
}

#[laravel::test]
async fn php_judges_the_body_not_rust() {
    let address = upstream().await;
    let app = app(&format!("http://{address}"));

    let response = app
        .post("/webhooks")
        .header("content-type", "application/json")
        .header("content-length", "9")
        .body("{\"broken\"")
        .await;
    response.assert_status(201);
    let echo: Value = response.json();
    assert_eq!(echo["body"], "{\"broken\"");
}

// Since laravel-rust 0.3 a fallback handles only GET and HEAD, so every other method needs a
// route of its own...
#[laravel::test]
async fn every_method_reaches_php() {
    let address = upstream().await;
    let app = app(&format!("http://{address}"));

    for (method, uri) in [
        ("POST", "/login"),
        ("PUT", "/posts/1"),
        ("PATCH", "/posts/1/title"),
        ("DELETE", "/posts/1"),
        ("OPTIONS", "/posts"),
        ("POST", "/rust/elsewhere"),
    ] {
        let response = app
            .request(method.parse().unwrap(), uri)
            .header("accept", "application/json")
            .await;
        response.assert_status(201);
        let echo: Value = response.json();
        assert_eq!(echo["method"], method, "{method} {uri}");
        assert_eq!(echo["target"], uri, "{method} {uri}");
    }

    // ...while Rust keeps its own routes.
    let response = app.post("/rust/form").await;
    response.assert_ok();
    assert_eq!(response.text(), "posted to rust");
}

// ...and since 0.3 the framework answers unmatched API URIs with a JSON 404 of its own.
#[laravel::test]
async fn api_paths_rust_does_not_serve_reach_php() {
    let address = upstream().await;
    let app = app(&format!("http://{address}"));

    let response = app.get("/api/rust").await;
    response.assert_ok();
    assert_eq!(response.text(), "rust api");

    for (method, uri) in [
        ("GET", "/api/user"),
        ("POST", "/api/orders"),
        ("GET", "/api"),
    ] {
        let response = app.request(method.parse().unwrap(), uri).await;
        response.assert_status(201);
        let echo: Value = response.json();
        assert_eq!(echo["method"], method, "{method} {uri}");
        assert_eq!(echo["target"], uri, "{method} {uri}");
    }
}

#[laravel::test]
async fn redirects_and_cookies_come_back_untouched() {
    let address = upstream().await;
    let app = app(&format!("http://{address}"));

    let response = app.get("/redirect").await;

    response.assert_status(302);
    assert_eq!(response.header("location"), Some("/elsewhere"));
    let cookies: Vec<_> = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        cookies,
        [
            "php_session=abc; path=/; httponly",
            "XSRF-TOKEN=xyz; path=/"
        ]
    );
}

#[laravel::test]
async fn an_unreachable_php_app_is_a_502() {
    let closed = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let app = app(&format!("http://{closed}"));

    let response = app.get("/anything").await;
    response.assert_status(502);
    assert!(response.text().contains("isn't answering"));
}

#[tokio::test]
async fn websocket_upgrades_pass_through() {
    let address = upstream().await;
    let app = app(&format!("http://{address}"));
    app.boot().await.unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rust = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app.into_router()).await.unwrap();
    });

    let mut stream = TcpStream::connect(rust).await.unwrap();
    stream
        .write_all(b"GET /app/socket HTTP/1.1\r\nhost: localhost\r\nconnection: upgrade\r\nupgrade: websocket\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\nsec-websocket-version: 13\r\n\r\n")
        .await
        .unwrap();

    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0_u8; 1];
        stream.read_exact(&mut byte).await.unwrap();
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).unwrap();
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    assert!(
        head.to_ascii_lowercase().contains("upgrade: websocket"),
        "{head}"
    );

    stream
        .write_all(b"ping through the front door")
        .await
        .unwrap();
    let mut echoed = [0_u8; 27];
    stream.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, b"ping through the front door");
}
