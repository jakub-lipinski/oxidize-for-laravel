//! `PhpAuth`, `PhpCsrf` and session writes against the fixtures, in a Rust app whose own key
//! differs from the PHP app's, with sessions in a SQLite database.

#![cfg(feature = "database-sqlite")]

mod common;

use common::user::User;
use common::{fixture, str};
use laravel::auth::{Authenticate, Authenticated, RequestGuard};
use laravel::container::Registrar;
use laravel::db::{self, col, values};
use laravel::foundation::ServiceProvider;
use laravel::http::middleware::PreventRequestForgery;
use laravel::prelude::*;
use laravel::testing::prelude::*;
use oxidize_laravel::cookie::cookie_value_prefix;
use oxidize_laravel::php_serde::{self, PhpValue};
use oxidize_laravel::{
    AppKey, Cipher, OxidizeServiceProvider, PhpAuth, PhpAuthServiceProvider, PhpCsrf, PhpEncrypter,
    PhpRequirePassword, PhpSession, PhpSessionConfig, PhpSessions,
};
use serde_json::{Value, json};

async fn account(Authenticated(user): Authenticated<User>) -> Json<Value> {
    Json(json!({ "id": user.id, "email": user.email }))
}

async fn greeting(user: Option<Authenticated<User>>) -> String {
    match user {
        Some(Authenticated(user)) => format!("Hello, {}", user.name),
        None => "Hello, guest".to_owned(),
    }
}

/// A second guard for `.or::<G>()`: the user whose ID is in `X-Test-User`.
struct HeaderGuard;

impl RequestGuard for HeaderGuard {
    type User = User;

    async fn user(&self, request: &mut Request) -> laravel::Result<Option<User>> {
        let Some(id) = request
            .headers()
            .get("x-test-user")
            .and_then(|id| id.to_str().ok()?.parse::<i64>().ok())
        else {
            return Ok(None);
        };

        User::find(id).await
    }
}

struct HeaderGuardProvider;

impl ServiceProvider for HeaderGuardProvider {
    fn register(&self, app: &mut Registrar) {
        app.singleton(async |_| Ok(HeaderGuard));
    }
}

async fn checkout() -> &'static str {
    "ok"
}

async fn put_coupon(session: PhpSession) -> laravel::Result<&'static str> {
    session.put("cart.coupon", "RUST10")?;
    session.flash("status", "Coupon applied from Rust")?;
    session.forget("visits")?;

    Ok("ok")
}

fn configure(name: &str, envs: &[(&str, &str)]) -> laravel::foundation::ApplicationBuilder {
    let auth = fixture("auth.json");
    // Each test gets its own database, since tests run in parallel...
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let database = std::env::temp_dir().join(format!(
        "oxidize-auth-{}-{name}-{number}.sqlite",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&database);

    let mut variables = vec![
        (
            "DATABASE_URL".to_owned(),
            format!("sqlite://{}?mode=rwc", database.display()),
        ),
        (
            "OXIDIZE_APP_KEY".to_owned(),
            str(&auth, "/meta/keys/app_key").to_owned(),
        ),
        (
            "OXIDIZE_APP_PREVIOUS_KEYS".to_owned(),
            auth["meta"]["keys"]["app_previous_keys"][0]
                .as_str()
                .unwrap()
                .to_owned(),
        ),
        ("OXIDIZE_APP_NAME".to_owned(), "Laravel".to_owned()),
        ("OXIDIZE_SESSION_DRIVER".to_owned(), "database".to_owned()),
        // The fixtures were generated earlier, so their sessions would have expired...
        ("OXIDIZE_SESSION_LIFETIME".to_owned(), "52560000".to_owned()),
    ];
    variables.extend(
        envs.iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
    );

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs(variables)
        .with_providers(|providers| {
            providers.add(OxidizeServiceProvider);
            providers.add(PhpAuthServiceProvider::<User>::new());
            providers.add(HeaderGuardProvider);
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route
                    .middleware(Authenticate::via::<PhpAuth<User>>())
                    .group(|route| {
                        route.get("/account", account);
                    });

                route
                    .get("/greeting", greeting)
                    .middleware(Authenticate::via::<PhpAuth<User>>().optional());
                route
                    .get("/either", account)
                    .middleware(Authenticate::via::<PhpAuth<User>>().or::<HeaderGuard>());

                route
                    .get("/billing", account)
                    .middleware(Authenticate::via::<PhpAuth<User>>())
                    .middleware(PhpRequirePassword::new());
                route
                    .get("/payout", account)
                    .middleware(Authenticate::via::<PhpAuth<User>>())
                    .middleware(
                        PhpRequirePassword::new().timeout(std::time::Duration::from_secs(900)),
                    );

                route
                    .middleware(PhpCsrf)
                    .without_middleware::<PreventRequestForgery>()
                    .group(|route| {
                        route.post("/checkout", checkout);
                    });

                route
                    .post("/coupon", put_coupon)
                    .without_middleware::<PreventRequestForgery>();
            });
        })
}

fn plain_app() -> Application {
    configure("plain", &[]).create()
}

fn plain_app_2() -> Application {
    configure("plain-2", &[]).create()
}

fn plain_app_3() -> Application {
    configure("plain-3", &[]).create()
}

fn csrf_app() -> Application {
    configure("csrf", &[]).create()
}

fn without_session_check_app() -> Application {
    configure(
        "no-session-check",
        &[("OXIDIZE_AUTHENTICATE_SESSION", "false")],
    )
    .create()
}

fn login_url_app() -> Application {
    configure(
        "login-url",
        &[("OXIDIZE_LOGIN_URL", "http://shop.test/login")],
    )
    .create()
}

fn confirm_password_app() -> Application {
    configure(
        "confirm-password",
        &[("OXIDIZE_CONFIRM_PASSWORD_URL", "/user/confirm-password")],
    )
    .create()
}

fn confirm_password_writes_app() -> Application {
    configure(
        "confirm-password-writes",
        &[
            ("OXIDIZE_CONFIRM_PASSWORD_URL", "/user/confirm-password"),
            ("OXIDIZE_SESSION_WRITES", "true"),
        ],
    )
    .create()
}

fn writes_app() -> Application {
    configure(
        "writes",
        &[
            ("OXIDIZE_LOGIN_URL", "/login"),
            ("OXIDIZE_SESSION_WRITES", "true"),
        ],
    )
    .create()
}

fn writes_php_app() -> Application {
    configure("writes-php", &[("OXIDIZE_SESSION_WRITES", "true")]).create()
}

fn writes_encrypted_app() -> Application {
    configure(
        "writes-encrypted",
        &[
            ("OXIDIZE_SESSION_WRITES", "true"),
            ("OXIDIZE_SESSION_ENCRYPT", "true"),
        ],
    )
    .create()
}

/// Laravel's users and sessions tables, holding the fixtures' user and session rows.
async fn seed(session: &Value) {
    let auth = fixture("auth.json");

    db::query!(
        "CREATE TABLE users (id integer primary key, name varchar not null, email varchar not null, password varchar not null, remember_token varchar)"
    )
    .statement()
    .await
    .unwrap();
    db::query!(
        "CREATE TABLE sessions (id varchar not null primary key, user_id integer, ip_address varchar, user_agent text, payload text not null, last_activity integer not null)"
    )
    .statement()
    .await
    .unwrap();

    db::table("users")
        .insert(values! {
            id: 1_i64,
            name: "Ada Lovelace",
            email: "ada@example.com",
            password: str(&auth, "/user/password").to_owned(),
            remember_token: str(&auth, "/user/remember_token").to_owned(),
        })
        .await
        .unwrap();

    let row = &session["storage"]["row"];
    db::table("sessions")
        .insert(values! {
            id: str(row, "/id").to_owned(),
            user_id: row["user_id"].as_i64(),
            ip_address: str(row, "/ip_address").to_owned(),
            user_agent: str(row, "/user_agent").to_owned(),
            payload: str(row, "/payload").to_owned(),
            last_activity: row["last_activity"].as_i64().unwrap(),
        })
        .await
        .unwrap();
}

/// The `name=value` part of a fixture's `Set-Cookie`, as the browser sends it back.
fn sent(cookie: &Value) -> String {
    str(cookie, "/set_cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

fn session_cookie(session: &Value) -> String {
    sent(&session["session_cookie"])
}

fn remember_cookie() -> String {
    sent(&fixture("auth.json")["remember_cookie"])
}

/// Changes the stored JSON session, as another PHP request would.
async fn change_session(session: &Value, change: impl FnOnce(&mut Value)) {
    use base64::Engine;

    let mut payload = serde_json::from_slice(&stored_payload(session).await).unwrap();
    change(&mut payload);
    db::table("sessions")
        .filter(col("id").eq(str(session, "/session_id").to_owned()))
        .update(values! {
            payload: base64::engine::general_purpose::STANDARD.encode(payload.to_string()),
        })
        .await
        .unwrap();
}

/// `Store::passwordConfirmed()`, this many seconds ago.
async fn confirm_password(session: &Value, seconds_ago: i64) {
    let time = laravel::now().timestamp().as_second() - seconds_ago;
    change_session(session, |payload| {
        payload["auth"] = json!({ "password_confirmed_at": time });
    })
    .await;
}

async fn stored_payload(session: &Value) -> Vec<u8> {
    let payload: String = db::table("sessions")
        .filter(col("id").eq(str(session, "/session_id").to_owned()))
        .value("payload")
        .await
        .unwrap()
        .expect("the session row exists");

    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(payload)
        .unwrap()
}

#[laravel::test(app = plain_app)]
async fn the_php_session_authenticates_the_user(app: Application) {
    let session = fixture("sessions/database-json.json");
    seed(&session).await;

    let response = app
        .get("/account")
        .header("cookie", session_cookie(&session))
        .await;

    response.assert_ok();
    assert_eq!(
        response.json(),
        json!({ "id": 1, "email": "ada@example.com" })
    );
}

#[laravel::test(app = plain_app_2)]
async fn the_remember_me_cookie_authenticates_without_a_session(app: Application) {
    seed(&fixture("sessions/database-json.json")).await;

    app.get("/account")
        .header("cookie", remember_cookie())
        .await
        .assert_ok();

    // EloquentUserProvider::retrieveByToken() compares the token in the users table...
    db::table("users")
        .filter(col("id").eq(1_i64))
        .update(values! { remember_token: "cycled-by-a-logout" })
        .await
        .unwrap();

    app.get("/account")
        .header("cookie", remember_cookie())
        .header("accept", "application/json")
        .await
        .assert_status(401);
}

#[tokio::test]
async fn store_failure_is_guest_by_default_and_unavailable_when_fail_closed() {
    let fixture = fixture("sessions/database-json.json");
    for (setting, expected) in [("false", 401), ("true", 503)] {
        let app = configure("outage", &[("OXIDIZE_SESSION_FAIL_CLOSED", setting)]).create();
        app.scope(async || {
            seed(&fixture).await;
            db::query!("DROP TABLE sessions").statement().await.unwrap();
        })
        .await;
        app.get("/account")
            .header(
                "cookie",
                format!("{}; {}", session_cookie(&fixture), remember_cookie()),
            )
            .header("accept", "application/json")
            .await
            .assert_status(expected);
    }
}

#[laravel::test(app = plain_app)]
async fn tampered_session_cookie_is_guest_even_with_a_valid_remember_token(app: Application) {
    let session = fixture("sessions/database-json.json");
    seed(&session).await;
    let cookie = session_cookie(&session);
    let (name, _) = cookie.split_once('=').unwrap();
    app.get("/account")
        .header("cookie", format!("{name}=tampered; {}", remember_cookie()))
        .header("accept", "application/json")
        .await
        .assert_status(401);
}

#[laravel::test(app = plain_app_3)]
async fn a_password_change_in_php_logs_the_user_out(app: Application) {
    let session = fixture("sessions/database-json.json");
    seed(&session).await;
    let both = format!("{}; {}", session_cookie(&session), remember_cookie());

    app.get("/account")
        .header("cookie", both.as_str())
        .await
        .assert_ok();

    db::table("users")
        .filter(col("id").eq(1_i64))
        .update(values! { password: "$2y$12$changedchangedchangedchangedchangedchangedchangedcha" })
        .await
        .unwrap();

    app.get("/account")
        .header("cookie", both.as_str())
        .header("accept", "application/json")
        .await
        .assert_status(401);
}

#[laravel::test(app = without_session_check_app)]
async fn the_password_check_can_be_turned_off(app: Application) {
    let session = fixture("sessions/database-json.json");
    seed(&session).await;

    db::table("users")
        .filter(col("id").eq(1_i64))
        .update(values! { password: "$2y$12$changedchangedchangedchangedchangedchangedchangedcha" })
        .await
        .unwrap();

    app.get("/account")
        .header("cookie", session_cookie(&session))
        .await
        .assert_ok();
}

#[laravel::test(app = plain_app)]
async fn guests_get_the_frameworks_response(app: Application) {
    seed(&fixture("sessions/database-json.json")).await;

    app.get("/account")
        .header("accept", "application/json")
        .await
        .assert_status(401);
    // Without OXIDIZE_LOGIN_URL or a login page, browsers get a 401 too...
    app.get("/account").await.assert_status(401);
}

#[laravel::test(app = login_url_app)]
async fn guests_are_sent_to_the_php_login_page(app: Application) {
    seed(&fixture("sessions/database-json.json")).await;

    app.get("/account?tab=orders").await.assert_redirect_to(
        "http://shop.test/login?redirect=http%3A%2F%2Flocalhost%2Faccount%3Ftab%3Dorders",
    );
    app.get("/account")
        .header("accept", "application/json")
        .await
        .assert_status(401);
}

#[laravel::test(app = login_url_app)]
async fn optional_routes_and_fallback_guards_let_guests_through_with_a_login_url(app: Application) {
    let session = fixture("sessions/database-json.json");
    seed(&session).await;
    app.get("/greeting")
        .await
        .assert_ok()
        .assert_see("Hello, guest");
    app.get("/greeting")
        .header("cookie", session_cookie(&session))
        .await
        .assert_ok()
        .assert_see("Hello, Ada Lovelace");

    app.get("/either")
        .header("x-test-user", "1")
        .await
        .assert_ok()
        .assert_json_path("id", 1);
    app.get("/either")
        .await
        .assert_redirect_to("http://shop.test/login?redirect=http%3A%2F%2Flocalhost%2Feither");
}

#[laravel::test(app = confirm_password_app)]
async fn a_password_confirmed_in_php_counts_in_rust(app: Application) {
    let session = fixture("sessions/database-json.json");
    seed(&session).await;
    let get = |path: &str| app.get(path).header("cookie", session_cookie(&session));

    // Never confirmed, in RequirePassword's words...
    let response = get("/billing").header("accept", "application/json").await;
    response.assert_status(423);
    assert_eq!(
        response.json()["message"],
        "Password confirmation required."
    );
    get("/billing?tab=cards").await.assert_redirect_to(
        "/user/confirm-password?redirect=http%3A%2F%2Flocalhost%2Fbilling%3Ftab%3Dcards",
    );

    confirm_password(&session, 60).await;
    get("/billing").await.assert_ok();
    get("/payout").await.assert_ok();

    // `/payout` accepts 15 minutes, `/billing` the default three hours...
    confirm_password(&session, 1000).await;
    get("/billing").await.assert_ok();
    get("/payout")
        .header("accept", "application/json")
        .await
        .assert_status(423);
    confirm_password(&session, 10900).await;
    get("/billing")
        .header("accept", "application/json")
        .await
        .assert_status(423);

    // A guest is a guest, whatever the session says about a password.
    confirm_password(&session, 60).await;
    db::table("users").delete().await.unwrap();
    get("/billing")
        .header("accept", "application/json")
        .await
        .assert_status(401);
}

#[laravel::test(app = plain_app)]
async fn without_a_confirmation_page_browsers_get_a_423(app: Application) {
    let session = fixture("sessions/database-json.json");
    seed(&session).await;

    app.get("/billing")
        .header("cookie", session_cookie(&session))
        .await
        .assert_status(423);
}

#[laravel::test(app = confirm_password_writes_app)]
async fn the_confirmation_page_gets_url_intended_when_writes_are_on(app: Application) {
    let session = fixture("sessions/database-json.json");
    seed(&session).await;

    app.get("/billing")
        .header("cookie", session_cookie(&session))
        .await
        .assert_redirect_to("/user/confirm-password");

    let stored: Value = serde_json::from_slice(&stored_payload(&session).await).unwrap();
    assert_eq!(stored["url"]["intended"], json!("http://localhost/billing"));
}

#[laravel::test(app = plain_app)]
async fn a_user_who_owes_php_a_two_factor_code_is_a_guest(app: Application) {
    let session = fixture("sessions/database-json.json");
    seed(&session).await;
    // Fortify's RedirectIfTwoFactorAuthenticatable::twoFactorChallengeResponse(): the password was
    // right, and SessionGuard::login() hasn't run yet...
    change_session(&session, |payload| {
        let payload = payload.as_object_mut().unwrap();
        payload.retain(|key, _| !key.starts_with("login_web_"));
        payload.insert("login".to_owned(), json!({ "id": 1, "remember": true }));
    })
    .await;

    app.get("/account")
        .header("cookie", session_cookie(&session))
        .header("accept", "application/json")
        .await
        .assert_status(401);
}

#[laravel::test(app = writes_app)]
async fn guests_with_a_php_session_get_url_intended_when_writes_are_on(app: Application) {
    let session = fixture("sessions/database-json.json");
    seed(&session).await;
    db::table("users").delete().await.unwrap();

    app.get("/account")
        .header("cookie", session_cookie(&session))
        .await
        .assert_redirect_to("/login");

    let stored: Value = serde_json::from_slice(&stored_payload(&session).await).unwrap();
    assert_eq!(stored["url"]["intended"], json!("http://localhost/account"));
    assert_eq!(stored["cart"], session["attributes"]["cart"]);
}

#[laravel::test(app = csrf_app)]
async fn csrf_tokens_come_from_the_php_session(app: Application) {
    let session = fixture("sessions/database-json.json");
    seed(&session).await;
    let cookie = session_cookie(&session);
    let token = str(&session, "/attributes/_token");

    app.post("/checkout")
        .header("cookie", cookie.as_str())
        .header("x-csrf-token", token)
        .await
        .assert_ok();
    app.post("/checkout")
        .header("cookie", cookie.as_str())
        .form([("_token", token)])
        .await
        .assert_ok();

    // The X-XSRF-TOKEN header carries the encrypted XSRF-TOKEN cookie...
    let encrypter = PhpEncrypter::new(
        AppKey::new(Cipher::Aes256Cbc, str(&session, "/meta/keys/app_key"), &[]).unwrap(),
    );
    let key = encrypter.key().current().to_vec();
    let xsrf = encrypter
        .encrypt_string(format!(
            "{}{token}",
            cookie_value_prefix("XSRF-TOKEN", &key)
        ))
        .unwrap();
    app.post("/checkout")
        .header("cookie", cookie.as_str())
        .header("x-xsrf-token", xsrf)
        .await
        .assert_ok();

    app.post("/checkout")
        .header("cookie", cookie.as_str())
        .header("x-csrf-token", "wrong")
        .await
        .assert_status(419);
    app.post("/checkout")
        .header("cookie", cookie.as_str())
        .await
        .assert_status(419);
    app.post("/checkout")
        .header("cookie", cookie.as_str())
        .header("x-xsrf-token", "garbage")
        .await
        .assert_status(419);
    app.post("/checkout")
        .header("x-csrf-token", token)
        .await
        .assert_status(419);
}

#[laravel::test(app = writes_app)]
async fn writes_change_only_the_keys_rust_touched(app: Application) {
    let session = fixture("sessions/database-json.json");
    seed(&session).await;

    app.post("/coupon")
        .header("cookie", session_cookie(&session))
        .await
        .assert_ok();

    let stored: Value = serde_json::from_slice(&stored_payload(&session).await).unwrap();
    let mut expected = session["attributes"].clone();
    expected["cart"]["coupon"] = json!("RUST10");
    expected["status"] = json!("Coupon applied from Rust");
    expected["_flash"]["new"] = json!(["status"]);
    // array_diff() keeps keys 0 and 1, which json_encode() writes as a list...
    expected["_flash"]["old"] = json!(["errors", "_old_input"]);
    expected.as_object_mut().unwrap().shift_remove("visits");

    assert_eq!(stored, expected);
}

#[laravel::test(app = writes_php_app)]
async fn writes_keep_php_serialized_sessions_in_php_format(app: Application) {
    let session = fixture("sessions/database-php.json");
    seed(&session).await;

    app.post("/coupon")
        .header("cookie", session_cookie(&session))
        .await
        .assert_ok();

    let PhpValue::Array(stored) = php_serde::unserialize(&stored_payload(&session).await).unwrap()
    else {
        panic!("expected an array");
    };
    let PhpValue::Array(original) =
        php_serde::unserialize(str(&session, "/payload").as_bytes()).unwrap()
    else {
        panic!("expected an array");
    };

    // The flashed ViewErrorBag object and every other key Rust didn't touch are byte for byte
    // what PHP wrote...
    for (key, value) in &original {
        let key_name = match key {
            php_serde::PhpKey::String(bytes) => String::from_utf8_lossy(bytes).into_owned(),
            php_serde::PhpKey::Int(int) => int.to_string(),
        };
        if ["cart", "visits", "status", "_flash"].contains(&key_name.as_str()) {
            continue;
        }

        let kept = stored
            .iter()
            .find(|(stored_key, _)| stored_key == key)
            .map(|(_, value)| value);
        assert_eq!(
            kept.map(php_serde::serialize),
            Some(php_serde::serialize(value)),
            "{key_name}"
        );
    }
    assert!(
        !stored
            .iter()
            .any(|(key, _)| *key == php_serde::PhpKey::String(b"visits".to_vec()))
    );
}

#[laravel::test(app = writes_encrypted_app)]
async fn writes_re_encrypt_encrypted_sessions(app: Application) {
    let session = fixture("sessions/database-json-encrypted.json");
    seed(&session).await;

    app.post("/coupon")
        .header("cookie", session_cookie(&session))
        .await
        .assert_ok();

    let sessions = PhpSessions::new(&PhpSessionConfig::from_lookup(|name| match name {
        "APP_KEY" => Some(str(&session, "/meta/keys/app_key").to_owned()),
        "SESSION_ENCRYPT" => Some("true".to_owned()),
        _ => None,
    }))
    .unwrap();
    let PhpValue::String(payload) = sessions
        .encrypter()
        .decrypt(std::str::from_utf8(&stored_payload(&session).await).unwrap())
        .unwrap()
    else {
        panic!("an encrypted session holds a PHP string");
    };
    let stored: Value = serde_json::from_slice(&payload).unwrap();

    assert_eq!(stored["cart"]["coupon"], json!("RUST10"));
    assert_eq!(stored["_token"], session["attributes"]["_token"]);
}

#[laravel::test(app = writes_app)]
async fn writes_never_create_a_session(app: Application) {
    let session = fixture("sessions/database-json.json");
    seed(&session).await;
    db::table("sessions").delete().await.unwrap();

    // There's no session to change, so the handler's put() fails...
    app.post("/coupon")
        .header("cookie", session_cookie(&session))
        .await
        .assert_status(500);
    assert_eq!(db::table("sessions").count().await.unwrap(), 0);
}

#[laravel::test(app = plain_app)]
async fn writes_are_off_by_default(app: Application) {
    let session = fixture("sessions/database-json.json");
    seed(&session).await;

    app.post("/coupon")
        .header("cookie", session_cookie(&session))
        .await
        .assert_status(500);
    assert_eq!(
        stored_payload(&session).await,
        str(&session, "/payload").as_bytes()
    );
}
