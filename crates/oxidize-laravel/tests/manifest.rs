//! The Rust app reads the PHP settings from `oxidize.json`, written by `php artisan
//! oxidize:manifest` (`fixtures/manifest/*.json` are real output from `examples/shop-php`).

mod common;

use std::collections::HashMap;
use std::path::Path;

use oxidize_laravel::PhpSessionConfig;
use oxidize_laravel::manifest::{Manifest, ManifestError};
use oxidize_laravel::queue::{HorizonConfig, PhpQueueConfig};
use oxidize_laravel::session::{ConfigSource, Serialization};

fn manifest(name: &str) -> Manifest {
    Manifest::read(&common::fixtures_dir().join("manifest").join(name)).unwrap()
}

fn lookup(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
    let vars: HashMap<String, String> = vars
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();

    move |name| vars.get(name).cloned()
}

#[test]
fn the_database_manifest_gives_the_php_session_settings() {
    let config = PhpSessionConfig::from_manifest(&manifest("database.json"), lookup(&[]));

    assert_eq!(config.driver, "database");
    assert_eq!(config.table, "sessions");
    assert_eq!(config.lifetime, 120);
    assert_eq!(config.cookie_name().unwrap(), "laravel-session");
    assert_eq!(config.serialization, Serialization::Json);
    assert_eq!(config.app_cipher.as_deref(), Some("AES-256-CBC"));
    assert_eq!(config.cookie_attributes.same_site.as_deref(), Some("lax"));
    assert_eq!(config.auth_guard, "web");
    assert!(config.deprecated.is_empty());
    assert!(matches!(config.source, ConfigSource::Manifest(_)));
}

#[test]
fn secrets_come_from_the_php_apps_variable_names() {
    let config = PhpSessionConfig::from_manifest(
        &manifest("database.json"),
        lookup(&[
            ("APP_KEY", "base64:key"),
            ("APP_PREVIOUS_KEYS", "base64:old"),
        ]),
    );

    assert_eq!(config.app_key.as_deref(), Some("base64:key"));
    assert_eq!(config.app_previous_keys.as_deref(), Some("base64:old"));
}

#[test]
fn the_rust_apps_own_session_variables_are_ignored() {
    // A fresh Laravel Rust app sets these for its own session...
    let config = PhpSessionConfig::from_manifest(
        &manifest("database.json"),
        lookup(&[
            ("SESSION_DRIVER", "cookie"),
            ("SESSION_COOKIE", "rust-session"),
            ("APP_NAME", "Rust"),
        ]),
    );

    assert_eq!(config.driver, "database");
    assert_eq!(config.cookie_name().unwrap(), "laravel-session");
    assert!(config.deprecated.is_empty());
}

#[test]
fn oxidize_overrides_still_win_and_are_reported() {
    let config = PhpSessionConfig::from_manifest(
        &manifest("database.json"),
        lookup(&[
            ("OXIDIZE_SESSION_COOKIE", "other"),
            ("OXIDIZE_REDIS_HOST", "redis"),
        ]),
    );

    assert_eq!(config.cookie_name().unwrap(), "other");
    assert_eq!(config.redis.host, "redis");
    // The Redis host describes the deployment, so only the cookie is deprecated...
    assert_eq!(config.deprecated, ["OXIDIZE_SESSION_COOKIE"]);
}

#[test]
fn a_password_confirmation_lasts_as_long_as_in_php() {
    let mut php = manifest("database.json");
    let timeout = |php: &Manifest, vars: &[(&str, &str)]| {
        PhpSessionConfig::from_manifest(php, lookup(vars)).password_timeout
    };

    php.auth.password_timeout = Some(900);
    assert_eq!(timeout(&php, &[]), 900);
    // Written by Oxidize 0.7...
    php.auth.password_timeout = None;
    assert_eq!(timeout(&php, &[]), 10800);
    // `$passwordTimeout ?: 10800`...
    assert_eq!(
        timeout(&php, &[("OXIDIZE_AUTH_PASSWORD_TIMEOUT", "0")]),
        10800
    );

    let config = PhpSessionConfig::from_environment(lookup(&[("AUTH_PASSWORD_TIMEOUT", "600")]));
    assert_eq!(config.password_timeout, 600);
}

#[test]
fn the_redis_manifest_gets_its_password_from_the_environment() {
    let config = PhpSessionConfig::from_manifest(
        &manifest("redis.json"),
        lookup(&[("REDIS_PASSWORD", "s3cret")]),
    );

    assert_eq!(config.driver, "redis");
    assert_eq!(config.redis_prefix().unwrap(), "shop-");
    assert_eq!(config.cache_prefix().unwrap(), "laravel-cache-");
    assert_eq!(
        config.redis.connection("default").unwrap(),
        ("rediss://user:s3cret@redis.example:6380".to_owned(), 2)
    );
    assert_eq!(config.redis.connection("cache").unwrap().1, 2);
}

#[test]
fn the_manifest_never_holds_a_password() {
    for name in ["database.json", "redis.json"] {
        let json =
            std::fs::read_to_string(common::fixtures_dir().join("manifest").join(name)).unwrap();
        assert!(!json.contains("s3cret"), "{name} holds a password");
        assert!(!json.contains("base64:"), "{name} holds a key");
    }
}

#[test]
fn the_manifest_is_found_through_oxidize_manifest_or_the_base_path() {
    let path = common::fixtures_dir().join("manifest/database.json");
    let found = Manifest::locate(&lookup(&[("OXIDIZE_MANIFEST", path.to_str().unwrap())]))
        .unwrap()
        .unwrap();
    assert_eq!(found.path, path);

    let none = Manifest::locate(&lookup(&[("APP_BASE_PATH", "/nonexistent")])).unwrap();
    assert!(none.is_none());

    let config = PhpSessionConfig::from_lookup(lookup(&[("SESSION_DRIVER", "file")]));
    assert_eq!(config.source, ConfigSource::Environment);
    assert_eq!(config.driver, "file");
}

#[test]
fn another_manifest_format_is_refused_with_a_fix() {
    let error = Manifest::parse(br#"{"format": 2}"#, Path::new("oxidize.json")).unwrap_err();
    assert!(matches!(error, ManifestError::Format { found: 2, .. }));
    assert!(error.to_string().contains("same version"));

    let error = Manifest::parse(b"{", Path::new("oxidize.json")).unwrap_err();
    assert!(error.to_string().contains("php artisan oxidize:manifest"));
}

#[test]
fn a_broken_manifest_stops_the_session_reader() {
    let config =
        PhpSessionConfig::from_lookup(lookup(&[("OXIDIZE_MANIFEST", "/nonexistent/oxidize.json")]));

    assert!(config.manifest_error.is_some());
    assert!(oxidize_laravel::PhpSessions::new(&config).is_err());
}

#[test]
fn reads_horizon_from_the_manifest() {
    let path = common::fixtures_dir().join("manifest").join("redis.json");
    let mut json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let horizon = |json: &serde_json::Value, vars: &[(&str, &str)]| {
        let manifest = Manifest::parse(json.to_string().as_bytes(), &path).unwrap();
        PhpQueueConfig::from_manifest(&manifest, lookup(vars)).horizon
    };

    // A manifest from before Horizon support, or from an app without Horizon...
    assert_eq!(horizon(&json, &[]), None);

    // What `oxidize:manifest` writes with Horizon's provider booted in shop-php...
    json["queue"]["horizon"] = serde_json::json!({
        "prefix": "laravel_horizon:", "connection": "default", "trim_pending": 60, "silenced": false,
    });
    assert_eq!(
        horizon(&json, &[]),
        Some(HorizonConfig {
            prefix: "laravel_horizon:".to_owned(),
            connection: "default".to_owned(),
            trim_pending: 60,
            silenced: false,
        })
    );
    assert_eq!(horizon(&json, &[("OXIDIZE_HORIZON_PREFIX", "")]), None);
    assert_eq!(
        horizon(&json, &[("OXIDIZE_HORIZON_CONNECTION", "jobs")]).map(|h| h.connection),
        Some("jobs".to_owned())
    );
}
