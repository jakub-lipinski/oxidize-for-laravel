//! `PhpSanctum`, `PhpAccessToken` and `PhpAbilities` against `fixtures/sanctum.json`: tokens PHP
//! issued with `createToken()`, and the users Sanctum's own guard found for them.

#![cfg(feature = "database-sqlite")]

mod common;

use common::user::User;
use common::{fixture, str};
use laravel::auth::{Authenticate, Authenticated};
use laravel::db::{self, col, values};
use laravel::prelude::*;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use oxidize_laravel::sanctum::PhpTokens;
use oxidize_laravel::{
    OxidizeServiceProvider, PhpAbilities, PhpAccessToken, PhpLimit, PhpSanctum,
    PhpSanctumServiceProvider, PhpThrottle,
};
use serde_json::{Value, json};

async fn me(Authenticated(user): Authenticated<User>, token: PhpAccessToken) -> Json<Value> {
    Json(json!({
        "id": user.id,
        "token": token.id(),
        "transient": token.is_transient(),
        "can_delete": token.can("orders:delete"),
    }))
}

async fn ok() -> &'static str {
    "ok"
}

fn configure(name: &str, envs: &[(&str, &str)]) -> laravel::foundation::ApplicationBuilder {
    let auth = fixture("auth.json");
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let database = std::env::temp_dir().join(format!(
        "oxidize-sanctum-{}-{name}-{number}.sqlite",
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
        ("OXIDIZE_APP_NAME".to_owned(), "Laravel".to_owned()),
        ("OXIDIZE_SESSION_DRIVER".to_owned(), "database".to_owned()),
        ("OXIDIZE_SESSION_LIFETIME".to_owned(), "52560000".to_owned()),
        ("OXIDIZE_CACHE_STORE".to_owned(), "database".to_owned()),
        ("OXIDIZE_DB_CONNECTION".to_owned(), "sqlite".to_owned()),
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
            providers.add(PhpSanctumServiceProvider::<User>::new());
        })
        .with_routing(|routing, _| {
            routing.api(|route| {
                route
                    .middleware(Authenticate::via::<PhpSanctum<User>>())
                    .group(|route| {
                        route.get("/me", me);
                        route
                            .get("/orders", ok)
                            .middleware(PhpAbilities::all(["orders:read"]));
                        route
                            .delete("/orders", ok)
                            .middleware(PhpAbilities::all(["orders:read", "orders:delete"]));
                        route
                            .post("/orders", ok)
                            .middleware(PhpAbilities::any(["orders:create", "orders:delete"]));
                    });
                // Against the docs, without the guard in front.
                route
                    .delete("/unguarded/orders", ok)
                    .middleware(PhpAbilities::all(["orders:read", "orders:delete"]));
                route.get("/limited", ok).middleware(PhpThrottle::new(3, 1));
                route.get("/named", ok).middleware(PhpThrottle::named(
                    "api",
                    PhpLimit::per_minute(3).by_user_or_ip(),
                ));
            });
        })
}

fn app() -> Application {
    configure("plain", &[]).create()
}

fn session_app() -> Application {
    configure("session", &[]).create()
}

fn last_used_app() -> Application {
    configure("last-used", &[("OXIDIZE_SANCTUM_LAST_USED", "true")]).create()
}

fn expiring_app() -> Application {
    configure("expiring", &[("OXIDIZE_SANCTUM_EXPIRATION", "1")]).create()
}

/// The users and personal_access_tokens tables with the fixture's rows. The limited token's
/// `expires_at` moves a year ahead, so the HTTP tests don't depend on when they run.
async fn seed() -> Value {
    let auth = fixture("auth.json");
    let sanctum = fixture("sanctum.json");

    db::query!(
        "CREATE TABLE users (id integer primary key, name varchar not null, email varchar not null, password varchar not null, remember_token varchar)"
    )
    .statement()
    .await
    .unwrap();
    // The table Sanctum's migration creates on SQLite...
    db::query!(
        "CREATE TABLE personal_access_tokens (id integer primary key autoincrement not null, tokenable_type varchar not null, tokenable_id integer not null, name text not null, token varchar not null, abilities text, last_used_at datetime, expires_at datetime, created_at datetime, updated_at datetime)"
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

    for (name, token) in sanctum["tokens"].as_object().unwrap() {
        let row = &token["row"];
        let expires_at = match name.as_str() {
            "limited" => Some("2099-01-01 00:00:00".to_owned()),
            _ => row["expires_at"].as_str().map(str::to_owned),
        };
        db::table("personal_access_tokens")
            .insert(values! {
                id: row["id"].as_i64().unwrap(),
                tokenable_type: str(row, "/tokenable_type").to_owned(),
                tokenable_id: row["tokenable_id"].as_i64().unwrap(),
                name: str(row, "/name").to_owned(),
                token: str(row, "/token").to_owned(),
                abilities: row["abilities"].as_str().map(str::to_owned),
                expires_at: expires_at,
                created_at: str(row, "/created_at").to_owned(),
                updated_at: str(row, "/updated_at").to_owned(),
            })
            .await
            .unwrap();
    }

    sanctum
}

fn bearer(sanctum: &Value, name: &str) -> String {
    format!(
        "Bearer {}",
        str(sanctum, &format!("/tokens/{name}/plain_text_token"))
    )
}

#[laravel::test(app = app)]
async fn php_tokens_authenticate_rust_routes(app: Application) {
    let sanctum = seed().await;

    let response = app
        .get("/api/me")
        .header("authorization", bearer(&sanctum, "all_abilities"))
        .await;
    response.assert_ok();
    assert_eq!(
        response.json(),
        json!({ "id": 1, "token": 1, "transient": false, "can_delete": true })
    );

    // Sanctum's guard rejected the expired token...
    assert!(sanctum["tokens"]["expired"]["authenticates_user_id"].is_null());
    app.get("/api/me")
        .header("authorization", bearer(&sanctum, "expired"))
        .header("accept", "application/json")
        .await
        .assert_status(401);

    // A wrong secret, an unknown ID and no token at all...
    let token = str(&sanctum, "/tokens/limited/plain_text_token");
    for value in [
        format!("Bearer {}x", token),
        "Bearer 99|abc".to_owned(),
        format!("Basic {token}"),
    ] {
        app.get("/api/me")
            .header("authorization", value)
            .header("accept", "application/json")
            .await
            .assert_status(401);
    }
}

#[laravel::test(app = app)]
async fn abilities_match_php(app: Application) {
    let sanctum = seed().await;
    let limited = bearer(&sanctum, "limited");

    // tokenCan() as PHP answered it for orders:read and orders:delete...
    assert_eq!(sanctum["tokens"]["limited"]["can"], json!([true, false]));

    let me = app.get("/api/me").header("authorization", &limited).await;
    assert_eq!(me.json()["can_delete"], json!(false));

    app.get("/api/orders")
        .header("authorization", &limited)
        .await
        .assert_ok();
    app.delete("/api/orders")
        .header("authorization", &limited)
        .header("accept", "application/json")
        .await
        .assert_status(403);
    app.post("/api/orders")
        .header("authorization", &limited)
        .await
        .assert_ok();
    app.delete("/api/orders")
        .header("authorization", bearer(&sanctum, "all_abilities"))
        .await
        .assert_ok();
}

#[laravel::test(app = session_app)]
async fn a_php_session_user_gets_a_transient_token(app: Application) {
    seed().await;
    let session = fixture("sessions/database-json.json");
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
    let cookie = str(&session, "/session_cookie/set_cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let response = app.get("/api/me").header("cookie", &cookie).await;
    response.assert_ok();
    assert_eq!(
        response.json(),
        json!({ "id": 1, "token": null, "transient": true, "can_delete": true })
    );
    app.delete("/api/orders")
        .header("cookie", cookie)
        .await
        .assert_ok();
}

#[laravel::test(app = last_used_app)]
async fn last_used_at_is_written_only_when_enabled(app: Application) {
    let sanctum = seed().await;

    app.get("/api/me")
        .header("authorization", bearer(&sanctum, "all_abilities"))
        .await
        .assert_ok();

    let last_used: Option<String> = db::table("personal_access_tokens")
        .filter(col("id").eq(1_i64))
        .value("last_used_at")
        .await
        .unwrap()
        .flatten();
    let last_used = last_used.expect("last_used_at is set");
    assert_eq!(last_used.len(), "2026-12-04 11:43:30".len(), "{last_used}");
}

#[laravel::test(app = app)]
async fn last_used_at_stays_untouched_by_default(app: Application) {
    let sanctum = seed().await;

    app.get("/api/me")
        .header("authorization", bearer(&sanctum, "all_abilities"))
        .await
        .assert_ok();

    let last_used: Option<Option<String>> = db::table("personal_access_tokens")
        .filter(col("id").eq(1_i64))
        .value("last_used_at")
        .await
        .unwrap();
    assert_eq!(last_used.flatten(), None);
}

#[laravel::test(app = expiring_app)]
async fn tokens_follow_expires_at_and_sanctum_expiration(app: Application) {
    let _ = app;
    let sanctum = seed().await;
    let tokens = laravel::resolve::<PhpTokens>().await.unwrap();
    let generated = sanctum["meta"]["generated_at_unix"].as_i64().unwrap();
    let at = |offset: i64| Timestamp::from_second(generated + offset).unwrap();
    let token = |name: &str| str(&sanctum, &format!("/tokens/{name}/plain_text_token")).to_owned();

    // sanctum.expiration is one minute here: created_at plus a minute...
    assert!(
        tokens
            .find(&token("all_abilities"), at(30))
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        tokens
            .find(&token("all_abilities"), at(120))
            .await
            .unwrap()
            .is_none()
    );

    // expires_at, in the past for the expired token since PHP created it...
    assert!(
        tokens
            .find(&token("expired"), at(0))
            .await
            .unwrap()
            .is_none()
    );
}

#[laravel::test(app = app)]
async fn throttles_count_the_token_user_like_php(app: Application) {
    let sanctum = seed().await;
    db::query!("CREATE TABLE cache (key varchar not null primary key, value text not null, expiration integer not null)")
        .statement()
        .await
        .unwrap();
    let cases = &fixture("cache/rate-limiter.json")["stores"]["database"]["cases"];

    for (path, case) in [
        ("/api/limited", &cases["user"]),
        ("/api/named", &cases["named_user"]),
    ] {
        for status in [200, 200, 200, 429] {
            app.get(path)
                .with_ip([203, 0, 113, 7])
                .header("authorization", bearer(&sanctum, "all_abilities"))
                .header("accept", "application/json")
                .await
                .assert_status(status);
        }

        // sha1('1') and md5('api1'), as PHP keyed the same user...
        for key in case["keys"].as_array().unwrap() {
            let stored: Option<String> = db::table("cache")
                .filter(col("key").eq(format!("laravel-cache-{}", key.as_str().unwrap())))
                .value("value")
                .await
                .unwrap();
            assert!(stored.is_some(), "{path} wrote {key}");
        }
    }
}

async fn seed_session(payload_override: Option<String>) -> String {
    let session = fixture("sessions/database-json.json");
    let row = &session["storage"]["row"];
    db::table("sessions")
        .insert(values! {
            id: str(row, "/id").to_owned(),
            user_id: row["user_id"].as_i64(),
            ip_address: str(row, "/ip_address").to_owned(),
            user_agent: str(row, "/user_agent").to_owned(),
            payload: payload_override.unwrap_or_else(|| str(row, "/payload").to_owned()),
            last_activity: row["last_activity"].as_i64().unwrap(),
        })
        .await
        .unwrap();

    str(&session, "/session_cookie/set_cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

#[laravel::test(app = last_used_app)]
async fn a_php_session_takes_precedence_over_a_bearer_token(app: Application) {
    let sanctum = seed().await;
    let cookie = seed_session(None).await;
    let limited = bearer(&sanctum, "limited");

    // Both session cookie and restricted bearer token on the same request:
    // the session authenticates the request, so the token is transient (all abilities)
    // and the bearer token's last_used_at stays untouched.
    let response = app
        .get("/api/me")
        .header("cookie", &cookie)
        .header("authorization", &limited)
        .await;
    response.assert_ok();
    assert_eq!(
        response.json(),
        json!({ "id": 1, "token": null, "transient": true, "can_delete": true })
    );

    app.delete("/api/orders")
        .header("cookie", &cookie)
        .header("authorization", &limited)
        .header("accept", "application/json")
        .await
        .assert_ok();

    let last_used: Option<Option<String>> = db::table("personal_access_tokens")
        .filter(col("id").eq(2_i64))
        .value("last_used_at")
        .await
        .unwrap();
    assert_eq!(last_used.flatten(), None);
}

#[laravel::test(app = session_app)]
async fn a_stale_php_session_does_not_bypass_bearer_token_abilities(app: Application) {
    let sanctum = seed().await;
    let auth = fixture("auth.json");
    let login_key = str(&auth, "/session_login_key");
    let stale_payload = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        serde_json::to_string(&json!({ login_key: 999 })).unwrap(),
    );
    let cookie = seed_session(Some(stale_payload)).await;
    let limited = bearer(&sanctum, "limited");

    // Session points at a non-existent user, so PhpSanctum falls back to the limited
    // bearer token and PhpAbilities must enforce that token's abilities.
    let response = app
        .get("/api/me")
        .header("cookie", &cookie)
        .header("authorization", &limited)
        .await;
    response.assert_ok();
    assert_eq!(
        response.json(),
        json!({ "id": 1, "token": 2, "transient": false, "can_delete": false })
    );

    app.delete("/api/orders")
        .header("cookie", &cookie)
        .header("authorization", &limited)
        .header("accept", "application/json")
        .await
        .assert_status(403);
}

#[laravel::test(app = session_app)]
async fn an_unverified_php_session_does_not_bypass_bearer_token_abilities_without_the_guard(
    app: Application,
) {
    let sanctum = seed().await;
    let auth = fixture("auth.json");
    let login_key = str(&auth, "/session_login_key");
    let stale_payload = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        serde_json::to_string(&json!({ login_key: 999 })).unwrap(),
    );
    let cookie = seed_session(Some(stale_payload)).await;
    let limited = bearer(&sanctum, "limited");

    // No guard checked the session's user, so the limited bearer token decides.
    app.delete("/api/unguarded/orders")
        .header("cookie", &cookie)
        .header("authorization", &limited)
        .header("accept", "application/json")
        .await
        .assert_status(403);

    // A session alone still gets a transient token, as before.
    app.delete("/api/unguarded/orders")
        .header("cookie", &cookie)
        .header("accept", "application/json")
        .await
        .assert_ok();
}

#[laravel::test(app = session_app)]
async fn a_remember_me_cookie_gets_a_transient_token(app: Application) {
    seed().await;
    let auth = fixture("auth.json");
    let remember = str(&auth, "/remember_cookie/set_cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let response = app.get("/api/me").header("cookie", &remember).await;
    response.assert_ok();
    assert_eq!(
        response.json(),
        json!({ "id": 1, "token": null, "transient": true, "can_delete": true })
    );

    app.delete("/api/orders")
        .header("cookie", &remember)
        .header("accept", "application/json")
        .await
        .assert_ok();
}
