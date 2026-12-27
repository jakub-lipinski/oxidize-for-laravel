//! The Rust half of `scripts/e2e.sh`. The script drives the real PHP app with curl, then runs
//! this test with the cookie jar, PHP's account of the session, and the PHP app's settings (the
//! manifest or, for Oxidize 0.1 compatibility, `OXIDIZE_*` variables). `E2E_MODE` says what PHP
//! just did:
//!
//! - `signed-in`: a user logged in with "remember me". The Rust app reads the session, the
//!   protected route lets them in (also with only the remember-me cookie, as after the session
//!   expired), CSRF tokens from the PHP session work, and with writes on, Rust changes the
//!   session for the script to read back from PHP.
//! - `signed-out`: the user logged out, or their password changed. The protected route turns
//!   them away.
//! - `shared-state`: PHP cached a value, counted one hit against a rate limit, issued a
//!   Sanctum token and took a cache lock. Rust reads the value and caches one for PHP, counts
//!   two hits against the same limit, authenticates with the token, can't take or release PHP's
//!   lock without its owner, and takes a lock for PHP to find held.
//! - `to-php`: Rust queues messages for PHP's `HandleRustMessage`.
//! - `php-jobs`: Rust queues the shop's own `App\Jobs\ConfirmOrder` and `App\Events\OrderShipped`
//!   through the builders `php artisan oxidize:jobs` generated in `tests/e2e_jobs/`.
//! - `conversation`: PHP's assistant searched for bolts. Rust goes on with that conversation,
//!   answering from PHP's search, then searches for gloves for PHP to go on from.
//!
//! Run it through the script, not on its own.

#![cfg(feature = "database-sqlite")]

mod common;

#[path = "e2e_jobs/mod.rs"]
mod e2e_jobs;

use common::json_eq;
use common::user::User;
use laravel::auth::{Authenticate, Authenticated};
use laravel::http::middleware::PreventRequestForgery;
use laravel::prelude::*;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use oxidize_laravel::{
    OxidizeServiceProvider, PhpAbilities, PhpAccessToken, PhpAuth, PhpAuthServiceProvider,
    PhpCache, PhpCsrf, PhpRequirePassword, PhpSanctum, PhpSanctumServiceProvider, PhpSession,
    PhpThrottle,
};
use serde_json::{Value, json};

async fn whoami(session: PhpSession) -> laravel::Result<Json<Value>> {
    Ok(Json(json!({
        "session_id": session.id(),
        "user_id": session.user_id::<i64>()?,
        "cart": session.get::<Value>("cart")?,
        "first_sku": session.get::<String>("cart.items.0.sku")?,
    })))
}

async fn account(Authenticated(user): Authenticated<User>) -> Json<Value> {
    Json(json!({ "id": user.id, "email": user.email }))
}

async fn checkout() -> &'static str {
    "ok"
}

async fn token(Authenticated(user): Authenticated<User>, token: PhpAccessToken) -> Json<Value> {
    Json(json!({ "id": user.id, "token": token.id(), "abilities": token.abilities() }))
}

async fn apply_coupon(session: PhpSession) -> laravel::Result<&'static str> {
    session.put("cart.coupon", "RUST10")?;
    session.flash("status", "Coupon applied from Rust")?;
    session.forget("visits")?;

    Ok("ok")
}

fn app() -> Application {
    // The gate scripts point the test at a Rust app directory holding the PHP app's oxidize.json...
    let base =
        std::env::var("E2E_RUST_APP").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned());

    Application::configure()
        .for_testing(base)
        .with_providers(|providers| {
            providers.add(OxidizeServiceProvider);
            providers.add(PhpAuthServiceProvider::<User>::new());
            providers.add(PhpSanctumServiceProvider::<User>::new());
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/whoami", whoami);
                route
                    .get("/throttled", checkout)
                    .middleware(PhpThrottle::new(5, 1));
                route
                    .middleware(Authenticate::via::<PhpSanctum<User>>())
                    .group(|route| {
                        route
                            .get("/token", token)
                            .middleware(PhpAbilities::all(["orders:read"]));
                    });

                route
                    .middleware(Authenticate::via::<PhpAuth<User>>())
                    .group(|route| {
                        route.get("/account", account);
                        route
                            .get("/billing", account)
                            .middleware(PhpRequirePassword::new());
                    });

                route
                    .middleware(PhpCsrf)
                    .without_middleware::<PreventRequestForgery>()
                    .group(|route| {
                        route.post("/checkout", checkout);
                        route.post("/coupon", apply_coupon);
                    });
            });
        })
        .create()
}

/// The cookies in curl's Netscape-format cookie jar. curl writes HttpOnly cookies with a
/// `#HttpOnly_` prefix on the domain.
fn jar_cookies(jar: &str) -> Vec<(String, String)> {
    jar.lines()
        .filter_map(|line| {
            let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
            if line.starts_with('#') || line.trim().is_empty() {
                return None;
            }

            let fields: Vec<&str> = line.split('\t').collect();
            (fields.len() == 7).then(|| (fields[5].to_owned(), fields[6].to_owned()))
        })
        .collect()
}

fn header(cookies: &[(String, String)]) -> String {
    cookies
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// `decodeURIComponent()` for a cookie value.
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(byte) = value
                .get(index + 1..index + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }

    String::from_utf8(decoded).unwrap()
}

fn required(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} isn't set; run scripts/e2e.sh"))
}

#[laravel::test(app = app)]
#[ignore = "needs the PHP app; run scripts/e2e.sh"]
async fn follows_the_php_app(app: Application) {
    let mode = required("E2E_MODE");
    if mode == "to-php" {
        return to_php().await;
    }
    if mode == "php-jobs" {
        return php_jobs().await;
    }
    if mode == "shared-state" {
        return shared_state(&app).await;
    }
    #[cfg(feature = "ai")]
    if mode == "conversation" {
        return conversation::continues().await;
    }

    let cookies = jar_cookies(&std::fs::read_to_string(required("E2E_COOKIE_JAR")).unwrap());
    let expected: Value =
        serde_json::from_str(&std::fs::read_to_string(required("E2E_EXPECTED")).unwrap()).unwrap();
    let driver = required("E2E_DRIVER");

    match mode.as_str() {
        "signed-in" => signed_in(&app, &driver, &cookies, &expected).await,
        "signed-out" => signed_out(&app, &driver, &cookies).await,
        mode => panic!("unknown E2E_MODE {mode}"),
    }
}

/// The shop's own job and broadcast event, queued for PHP's worker as PHP would queue them.
async fn php_jobs() {
    use e2e_jobs::confirm_order::ConfirmOrder;
    use e2e_jobs::order_shipped::OrderShipped;

    let user: i64 = required("E2E_USER_ID").parse().unwrap();

    ConfirmOrder::new(user, 77, json!([{ "sku": "MUG-CRAB", "qty": 1 }]))
        .dispatch()
        .await
        .unwrap();
    OrderShipped::new(77, "DHL")
        .to_others("1234.5678")
        .dispatch()
        .await
        .unwrap();

    println!("Rust queued ConfirmOrder and OrderShipped for the PHP worker");
}

/// PHP's `App\Ai\Agents\ShopAssistant`, continued by a Rust agent on the same model server.
#[cfg(feature = "ai")]
mod conversation {
    use laravel::ai::{self, Agent, Message};
    use oxidize_laravel::PhpConversations;
    use serde_json::{Value, json};

    const PHP_CLASS: &str = "App\\Ai\\Agents\\ShopAssistant";

    #[ai::agent(
        instructions = "You help customers of a workshop supplies shop.",
        tools = [search_products]
    )]
    struct ShopAssistant;

    /// Search the catalog by the start of a product name.
    #[ai::tool]
    async fn search_products(query: String) -> Value {
        json!({ "products": [
            { "name": format!("{query} 0002"), "category": "Safety equipment", "price": "3.10" },
            { "name": format!("{query} 0001"), "category": "Safety equipment", "price": "2.50" },
        ] })
    }

    pub async fn continues() {
        let user: i64 = super::required("E2E_USER_ID").parse().unwrap();
        let conversations = laravel::resolve::<PhpConversations>().await.unwrap();
        let conversation = conversations
            .latest(user, PHP_CLASS)
            .await
            .unwrap()
            .expect("PHP started a conversation");

        let questions = [
            (
                "Which one is the cheapest?",
                "Bolt 0002 is the cheapest at €11.00 net",
            ),
            ("Do you have gloves?", "Glove 0002 costs €3.10 net"),
        ];
        for (question, expected) in questions {
            let mut messages = conversation.messages().await.unwrap();
            let prompt = Message::user(question);
            messages.push(prompt.clone());

            let response = ShopAssistant
                .with_messages(messages)
                .stream()
                .finish()
                .await
                .unwrap();
            assert!(
                response.text.contains(expected),
                "Rust answered {question:?} with {:?}",
                response.text
            );
            conversation
                .record(PHP_CLASS, &prompt, &response)
                .await
                .unwrap();
            println!("Rust answered {question:?} in PHP's conversation");
        }

        assert!(
            conversations
                .find(conversation.id(), user + 1)
                .await
                .is_err(),
            "another user opened the conversation"
        );
    }
}

/// The PHP cache, a rate limit and a Sanctum token, shared with the PHP app.
async fn shared_state(app: &Application) {
    let cache = laravel::resolve::<PhpCache>().await.unwrap();
    let store = cache.store(&required("E2E_CACHE_STORE")).unwrap();

    let from_php: Value = store
        .get("e2e:from-php")
        .await
        .unwrap()
        .expect("PHP cached a value");
    assert!(json_eq(
        &from_php,
        &json!({ "name": "Crab mug", "price": 12.5, "tags": ["mug"] })
    ));
    store
        .put(
            "e2e:from-rust",
            &json!({ "source": "rust", "items": [1, 2, 3], "price": 0.1 }),
            std::time::Duration::from_secs(600),
        )
        .await
        .unwrap();

    // PHP counted one hit for this IP; Rust counts two more against the same key...
    for remaining in ["3", "2"] {
        let response = app.get("/throttled").with_ip([203, 0, 113, 7]).await;
        response.assert_ok();
        assert_eq!(response.header("x-ratelimit-remaining"), Some(remaining));
    }

    let response = app
        .get("/token")
        .header("authorization", format!("Bearer {}", required("E2E_TOKEN")))
        .await;
    response.assert_ok();
    assert_eq!(response.json()["abilities"], json!(["orders:read"]));

    app.get("/token")
        .header("authorization", "Bearer 1|not-the-token")
        .header("accept", "application/json")
        .await
        .assert_status(401);

    shared_locks(store).await;
}

/// PHP holds `e2e:lock-php`. Rust can't take it or release it without PHP's owner, and takes
/// `e2e:lock-rust` for the script to check from PHP.
async fn shared_locks(store: &oxidize_laravel::cache::PhpCacheStore) {
    let ten = std::time::Duration::from_secs(10);
    let php_lock = store.lock("e2e:lock-php", ten);

    assert!(
        !php_lock.acquire().await.unwrap(),
        "Rust took the lock PHP holds"
    );
    assert!(
        !store
            .restore_lock("e2e:lock-php", "not-the-owner")
            .release()
            .await
            .unwrap(),
        "Rust released PHP's lock without its owner"
    );
    assert!(
        !php_lock.acquire().await.unwrap(),
        "PHP's lock is still held"
    );

    let php_owner = required("E2E_PHP_LOCK_OWNER");
    assert!(
        store
            .restore_lock("e2e:lock-php", &php_owner)
            .release()
            .await
            .unwrap(),
        "Rust released PHP's lock with its owner"
    );
    assert!(php_lock.acquire().await.unwrap());
    assert!(php_lock.release().await.unwrap());

    // A lock without a duration holds until it is released, and force_release frees it for
    // anyone...
    let forever = store.lock("e2e:lock-forever", std::time::Duration::ZERO);
    assert!(forever.acquire().await.unwrap());
    assert!(!store.lock("e2e:lock-forever", ten).acquire().await.unwrap());
    store
        .restore_lock("e2e:lock-forever", "anyone")
        .force_release()
        .await
        .unwrap();
    assert!(forever.acquire().await.unwrap());
    assert!(forever.release().await.unwrap());

    let rust_lock = store.lock("e2e:lock-rust", std::time::Duration::from_secs(60));
    assert!(rust_lock.acquire().await.unwrap());
    std::fs::write(required("E2E_RUST_LOCK_OWNER_FILE"), rust_lock.owner()).unwrap();
}

/// Queues messages for the PHP app's worker: one that succeeds, one that succeeds on its second
/// attempt, one that fails for good, and one no PHP handler knows.
async fn to_php() {
    let connection = required("OXIDIZE_PHP_QUEUE_CONNECTION");

    oxidize_laravel::to_php(
        "orders.confirmation",
        json!({ "order_id": 1, "email": "ada@example.com" }),
    )
    .dispatch()
    .await
    .unwrap();
    oxidize_laravel::to_php(
        "orders.confirmation",
        json!({ "order_id": 2, "email": "ada@example.com", "fail_times": 1 }),
    )
    .tries(2)
    .dispatch()
    .await
    .unwrap();
    oxidize_laravel::to_php(
        "orders.confirmation",
        json!({ "order_id": 3, "email": "ada@example.com", "fail_times": 9 }),
    )
    .tries(2)
    .dispatch()
    .await
    .unwrap();
    oxidize_laravel::to_php("orders.unknown", json!({}))
        .dispatch()
        .await
        .unwrap();

    println!("{connection}: Rust queued 4 messages for the PHP worker");
}

async fn signed_in(
    app: &Application,
    driver: &str,
    cookies: &[(String, String)],
    expected: &Value,
) {
    let all = header(cookies);
    let session_cookie = expected["cookie"].as_str().unwrap();
    assert!(
        cookies.iter().any(|(name, _)| name == session_cookie),
        "{driver}: no session cookie in the jar"
    );

    // The session, read as it is...
    let body = app
        .get("/whoami")
        .header("cookie", all.as_str())
        .await
        .json();
    assert_eq!(body["session_id"], expected["session_id"], "{driver}");
    assert_eq!(body["user_id"], expected["user_id"], "{driver}");
    assert!(
        json_eq(&body["cart"], &expected["cart"]),
        "{driver}: {} != {}",
        body["cart"],
        expected["cart"]
    );
    assert_eq!(body["first_sku"], json!("TSHIRT-RED-M"), "{driver}");

    // PhpAuth lets the user in from the session...
    let response = app.get("/account").header("cookie", all.as_str()).await;
    response.assert_ok();
    assert_eq!(response.json()["id"], expected["user_id"], "{driver}");

    // ...and from the remember-me cookie alone, as once the session has expired...
    let remember: Vec<_> = cookies
        .iter()
        .filter(|(name, _)| name.starts_with("remember_web_"))
        .cloned()
        .collect();
    assert_eq!(
        remember.len(),
        1,
        "{driver}: no remember-me cookie in the jar"
    );
    app.get("/account")
        .header("cookie", header(&remember))
        .await
        .assert_ok();
    println!(
        "{driver}: PhpAuth authenticated the PHP user from the session and from the remember-me cookie"
    );

    // The password the user confirmed in PHP, which the remember-me cookie alone doesn't prove...
    app.get("/billing")
        .header("cookie", all.as_str())
        .await
        .assert_ok();
    app.get("/billing")
        .header("cookie", header(&remember))
        .await
        .assert_status(423);
    println!("{driver}: PhpRequirePassword accepted the password confirmed on PHP");

    // CSRF tokens from the PHP session...
    let token = expected["csrf_token"].as_str().unwrap();
    let xsrf = cookies
        .iter()
        .find(|(name, _)| name == "XSRF-TOKEN")
        .expect("PHP sets XSRF-TOKEN")
        .1
        .clone();
    // JavaScript clients such as axios send the cookie's value decoded...
    let xsrf = percent_decode(&xsrf);

    app.post("/checkout")
        .header("cookie", all.as_str())
        .header("x-csrf-token", token)
        .await
        .assert_ok();
    app.post("/checkout")
        .header("cookie", all.as_str())
        .form([("_token", token)])
        .await
        .assert_ok();
    app.post("/checkout")
        .header("cookie", all.as_str())
        .header("x-xsrf-token", xsrf)
        .await
        .assert_ok();
    app.post("/checkout")
        .header("cookie", all.as_str())
        .header("x-csrf-token", "not-the-token")
        .await
        .assert_status(419);
    app.post("/checkout")
        .header("cookie", all.as_str())
        .await
        .assert_status(419);
    println!(
        "{driver}: PhpCsrf accepted _token, X-CSRF-TOKEN and X-XSRF-TOKEN, and rejected a wrong or missing token"
    );

    // Writes, read back by PHP in the script...
    if let Ok(out) = std::env::var("E2E_COOKIE_OUT") {
        let response = app
            .post("/coupon")
            .header("cookie", all.as_str())
            .header("x-csrf-token", token)
            .await;
        response.assert_ok();

        std::fs::write(out, cookies_after(cookies, &response)).unwrap();
        println!("{driver}: Rust wrote cart.coupon, flashed status and forgot visits");
    }
}

async fn signed_out(app: &Application, driver: &str, cookies: &[(String, String)]) {
    let all = header(cookies);

    app.get("/account")
        .header("cookie", all.as_str())
        .header("accept", "application/json")
        .await
        .assert_status(401);

    let response = app.get("/account").header("cookie", all.as_str()).await;
    let Ok(login_url) = std::env::var("OXIDIZE_LOGIN_URL") else {
        response.assert_status(401);
        println!("{driver}: PhpAuth turned the user away with a 401");
        return;
    };

    // With writes on and a PHP session to write to, the page goes into url.intended for the PHP
    // login to send the user back to, and the script checks that PHP reads it...
    if std::env::var("OXIDIZE_SESSION_WRITES").as_deref() == Ok("true") {
        response.assert_redirect_to(&login_url);
    } else {
        response.assert_redirect_to(format!(
            "{login_url}?redirect=http%3A%2F%2Flocalhost%2Faccount"
        ));
    }
    if let Ok(out) = std::env::var("E2E_COOKIE_OUT") {
        std::fs::write(out, cookies_after(cookies, &response)).unwrap();
    }

    println!(
        "{driver}: PhpAuth turned the user away: 401 for JSON, a redirect to the PHP login page for browsers"
    );
}

/// The `Cookie` header the browser sends after this response: a cookie driver session write
/// comes back as a new data cookie, named after the 40-character session ID.
fn cookies_after(cookies: &[(String, String)], response: &TestResponse) -> String {
    let mut updated = cookies.to_vec();

    for set_cookie in response.headers().get_all("set-cookie") {
        let pair = set_cookie.to_str().unwrap().split(';').next().unwrap();
        let (name, value) = pair.split_once('=').unwrap();
        if name.len() == 40 && name.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            updated.retain(|(existing, _)| existing != name);
            updated.push((name.to_owned(), value.to_owned()));
        }
    }

    header(&updated)
}
