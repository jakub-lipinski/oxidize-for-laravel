mod common;

use std::time::Duration;

use common::{fixture, str};
use oxidize_laravel::queue::Envelope;
use oxidize_laravel::queue::php::{
    PayloadFor, PhpJobOptions, command, horizon_payload, json_encode, payload, php_microtime,
};
use oxidize_laravel::queue::{HorizonConfig, PhpQueueConfig};
use serde_json::{Value, json};

fn envelope(message: &Value) -> Envelope {
    serde_json::from_value(message.clone()).unwrap()
}

#[test]
fn writes_the_php_payloads_php_writes() {
    for connection in ["database", "redis"] {
        let fixture = fixture(&format!("queue/rust-message-{connection}.json"));
        let message = envelope(&fixture["message"]);

        for case in fixture["cases"].as_array().unwrap() {
            let options = &case["options"];
            let options = PhpJobOptions {
                connection: connection.to_owned(),
                queue: str(options, "/queue").to_owned(),
                tries: options["tries"].as_u64().map(|tries| tries as u32),
                backoff: options["backoff"]
                    .as_array()
                    .map(|waits| waits.iter().map(|wait| wait.as_u64().unwrap()).collect()),
                delay: options["delay"].as_u64().map(Duration::from_secs),
            };
            let php = &case["payload"];
            let target = if connection == "redis" {
                PayloadFor::Redis
            } else {
                PayloadFor::Database
            };

            assert_eq!(
                String::from_utf8(command(&message, &options)).unwrap(),
                str(php, "/data/command"),
                "{connection} {}",
                case["case"]
            );

            let ours = payload(
                &message,
                &options,
                str(php, "/uuid"),
                php["createdAt"].as_i64().unwrap(),
                target,
                php["id"].as_str().unwrap_or_default(),
            );
            assert_eq!(ours, str(case, "/raw"), "{connection} {}", case["case"]);
        }
    }
}

#[test]
fn writes_the_payloads_horizon_pushes() {
    let fixture = fixture("queue/horizon.json");
    let message = envelope(&fixture["message"]);

    for case in fixture["cases"].as_array().unwrap() {
        let options = &case["options"];
        let options = PhpJobOptions {
            connection: "redis".to_owned(),
            queue: str(case, "/horizon/job/queue").to_owned(),
            tries: options["tries"].as_u64().map(|tries| tries as u32),
            backoff: options["backoff"]
                .as_array()
                .map(|waits| waits.iter().map(|wait| wait.as_u64().unwrap()).collect()),
            delay: options["delay"].as_u64().map(Duration::from_secs),
        };
        let php = &case["payload"];

        let ours = horizon_payload(
            &message,
            &options,
            str(php, "/uuid"),
            php["createdAt"].as_i64().unwrap(),
            php["silenced"].as_bool().unwrap(),
            str(php, "/pushedAt"),
        );
        assert_eq!(ours, str(case, "/raw"), "{}", case["case"]);
        // The job hash holds the same payload, under its id: Horizon's id is the uuid...
        assert_eq!(str(case, "/horizon/job/payload"), ours);
        assert_eq!(str(php, "/id"), str(php, "/uuid"));
        assert_eq!(
            str(case, "/horizon/job_key"),
            format!("{}{}", str(&fixture, "/horizon/prefix"), str(php, "/id"))
        );
        // EXPIREAT now + horizon.trim.pending minutes, read back a moment later as a TTL...
        let ttl = case["horizon"]["job_ttl"].as_u64().unwrap();
        let kept = fixture["horizon"]["trim_pending"].as_u64().unwrap() * 60;
        assert!((kept - 5..=kept).contains(&ttl), "TTL {ttl}");
        // The time strings are microtime(true) as PHP prints it...
        let created_at = str(case, "/horizon/job/created_at");
        assert_eq!(php_microtime(created_at.parse().unwrap()), created_at);
        let score = case["horizon"]["pending_jobs"]["score"].as_f64().unwrap();
        assert_eq!(php_microtime(score), format!("-{created_at}"));
    }
}

#[test]
fn prints_microtime_like_php() {
    assert_eq!(php_microtime(1796563828.4096), "1796563828.4096");
    assert_eq!(php_microtime(-1796563828.4116), "-1796563828.4116");
    assert_eq!(php_microtime(1796563828.41), "1796563828.41");
    assert_eq!(php_microtime(1796563828.0), "1796563828");
    assert_eq!(php_microtime(1796563828.40999), "1796563828.41");
}

#[test]
fn horizon_is_on_only_when_configured() {
    let config = |vars: &[(&str, &str)]| {
        let vars: Vec<(String, String)> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        PhpQueueConfig::from_environment(move |name| {
            vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
        })
        .horizon
    };

    assert_eq!(config(&[]), None);
    assert_eq!(config(&[("OXIDIZE_HORIZON_PREFIX", "")]), None);
    assert_eq!(
        config(&[
            ("OXIDIZE_HORIZON_PREFIX", "shop_horizon:"),
            ("OXIDIZE_HORIZON_CONNECTION", "horizon"),
        ]),
        Some(HorizonConfig {
            prefix: "shop_horizon:".to_owned(),
            connection: "horizon".to_owned(),
            trim_pending: 60,
            silenced: false,
        })
    );
}

#[test]
fn escapes_json_like_php() {
    assert_eq!(
        json_encode(&json!({ "url": "https://a/b", "quote": "\"", "slash": "\\" })),
        r#"{"url":"https:\/\/a\/b","quote":"\"","slash":"\\"}"#
    );
    assert_eq!(json_encode(&json!("Zażółć 🦀")), "\"Zażółć 🦀\"");
    // What php -r 'echo json_encode("tab\there\x01\u{2028}\u{2029}é/", JSON_UNESCAPED_UNICODE);' prints...
    assert_eq!(
        json_encode(&json!("tab\there\u{1}\u{2028}\u{2029}é/")),
        "\"tab\\there\\u0001\\u2028\\u2029é\\/\""
    );
    assert_eq!(
        json_encode(&json!([1, null, true, 1.5])),
        "[1,null,true,1.5]"
    );
}

#[cfg(feature = "database-sqlite")]
mod worker {
    use laravel::db::{self, col, values};
    use laravel::queue::{Attempt, Queueable, job};
    use laravel::testing::prelude::*;
    use oxidize_laravel::queue::Envelope;
    use oxidize_laravel::{OxidizeServiceProvider, from_php};
    use serde_json::{Value, json};

    /// Writes a row for each run, and fails its first `fail_times` attempts.
    #[derive(Queueable)]
    pub struct ReindexProducts {
        pub category: String,
        #[serde(default)]
        pub fail_times: u32,
    }

    #[job(name = "tests.reindex-products", tries = 3)]
    impl ReindexProducts {
        async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
            db::table("reindexes")
                .insert(values! { category: self.category.clone(), attempt: i64::from(attempt.number()) })
                .await?;

            if attempt.number() <= self.fail_times {
                return Err(laravel::Error::msg(format!(
                    "the search index is down (attempt {})",
                    attempt.number()
                )));
            }

            Ok(())
        }
    }

    fn app() -> Application {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let database = std::env::temp_dir().join(format!(
            "oxidize-queue-{}-{number}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&database);

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                (
                    "DATABASE_URL",
                    format!("sqlite://{}?mode=rwc", database.display()),
                ),
                ("OXIDIZE_SESSION_DRIVER", "cookie".to_owned()),
                ("OXIDIZE_RUST_QUEUE_DRIVER", "database".to_owned()),
                ("DB_QUEUE_FAILED_TABLE", "oxidize_failed_jobs".to_owned()),
            ])
            .with_providers(|providers| {
                providers.add(OxidizeServiceProvider);
                providers.add(from_php::<ReindexProducts>("search.reindex"));
            })
            .create()
    }

    /// The tables the PHP package's migration creates, plus one the test job writes to.
    async fn tables() {
        db::query!(
            "CREATE TABLE oxidize_messages (id integer primary key autoincrement, queue varchar not null, payload text not null, attempts integer not null default 0, reserved_at integer, available_at integer not null, created_at integer not null)"
        )
        .statement()
        .await
        .unwrap();
        db::query!(
            "CREATE TABLE oxidize_failed_jobs (id integer primary key autoincrement, job_id varchar not null unique, connection varchar not null, queue varchar not null, payload text not null, error text not null, failed_at datetime not null)"
        )
        .statement()
        .await
        .unwrap();
        db::query!("CREATE TABLE reindexes (id integer primary key autoincrement, category varchar not null, attempt integer not null)")
            .statement()
            .await
            .unwrap();
    }

    /// What `Oxidize::toRust()` stores.
    async fn to_rust(name: &str, payload: Value, available_at: i64) -> String {
        let now = oxidize_now();
        let envelope = Envelope::new(name, payload, now);

        db::table("oxidize_messages")
            .insert(values! {
                queue: "default",
                payload: serde_json::to_string(&envelope).unwrap(),
                attempts: 0_i64,
                reserved_at: None::<i64>,
                available_at: available_at,
                created_at: now,
            })
            .await
            .unwrap();

        envelope.id
    }

    fn oxidize_now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    async fn reindex_attempts(category: &str) -> Vec<i64> {
        db::table("reindexes")
            .filter(col("category").eq(category.to_owned()))
            .order_by("id")
            .pluck("attempt")
            .await
            .unwrap()
    }

    async fn failed_error(id: &str) -> Option<String> {
        db::table("oxidize_failed_jobs")
            .filter(col("job_id").eq(id.to_owned()))
            .value("error")
            .await
            .unwrap()
    }

    async fn messages_left() -> i64 {
        db::table("oxidize_messages").count().await.unwrap() as i64
    }

    #[laravel::test(app = app)]
    async fn runs_php_messages_as_rust_jobs(app: Application) {
        tables().await;
        to_rust(
            "search.reindex",
            json!({ "category": "mugs" }),
            oxidize_now(),
        )
        .await;

        app.command("queue:work oxidize --stop-when-empty")
            .await
            .assert_successful();

        assert_eq!(reindex_attempts("mugs").await, [1]);
        assert_eq!(messages_left().await, 0);
    }

    /// Before the PHP app runs its migration, the worker finds nothing to do instead of failing.
    #[laravel::test(app = app)]
    async fn waits_quietly_for_a_missing_messages_table(app: Application) {
        app.command("queue:work oxidize --stop-when-empty")
            .await
            .assert_successful();
    }

    #[laravel::test(app = app)]
    async fn retries_with_the_jobs_own_tries(app: Application) {
        tables().await;
        to_rust(
            "search.reindex",
            json!({ "category": "flaky", "fail_times": 1 }),
            oxidize_now(),
        )
        .await;
        let doomed = to_rust(
            "search.reindex",
            json!({ "category": "down", "fail_times": 9 }),
            oxidize_now(),
        )
        .await;

        app.command("queue:work oxidize --stop-when-empty")
            .await
            .assert_successful();

        // Succeeds on its second attempt...
        assert_eq!(reindex_attempts("flaky").await, [1, 2]);
        // ...and fails for good after tries = 3, into the Rust app's own failed jobs table.
        assert_eq!(reindex_attempts("down").await, [1, 2, 3]);
        let error = failed_error(&doomed)
            .await
            .expect("the job failed for good");
        assert!(
            error.contains("the search index is down (attempt 3)"),
            "{error}"
        );
        assert_eq!(messages_left().await, 0);
    }

    #[laravel::test(app = app)]
    async fn fails_unknown_messages_with_a_clear_error(app: Application) {
        tables().await;
        let id = to_rust("search.unknown", json!({}), oxidize_now()).await;

        app.command("queue:work oxidize --stop-when-empty")
            .await
            .assert_successful();

        let error = failed_error(&id).await.expect("the message failed");
        assert!(
            error.contains("no Rust job is routed for the PHP message `search.unknown`"),
            "{error}"
        );
    }

    #[laravel::test(app = app)]
    async fn fails_messages_from_a_newer_envelope_version(app: Application) {
        tables().await;
        let mut envelope =
            Envelope::new("search.reindex", json!({ "category": "x" }), oxidize_now());
        envelope.v = 2;
        db::table("oxidize_messages")
            .insert(values! {
                queue: "default",
                payload: serde_json::to_string(&envelope).unwrap(),
                attempts: 0_i64,
                reserved_at: None::<i64>,
                available_at: oxidize_now(),
                created_at: oxidize_now(),
            })
            .await
            .unwrap();

        app.command("queue:work oxidize --stop-when-empty")
            .await
            .assert_successful();

        let error = failed_error(&envelope.id)
            .await
            .expect("the message failed");
        assert!(error.contains("envelope version 2"), "{error}");
    }

    #[laravel::test(app = app)]
    async fn dispatches_jobs_onto_the_php_jobs_table(_app: Application) {
        // Laravel 13's create_jobs_table migration...
        db::query!(
            "CREATE TABLE jobs (id integer primary key autoincrement, queue varchar not null, payload text not null, attempts integer not null, reserved_at integer, available_at integer not null, created_at integer not null)"
        )
        .statement()
        .await
        .unwrap();

        let id = oxidize_laravel::to_php(
            "orders.confirmation",
            json!({ "order_id": 1001, "url": "https://shop.test/orders/1001" }),
        )
        .on_queue("emails")
        .delay(std::time::Duration::from_secs(30))
        .tries(2)
        .backoff([std::time::Duration::from_secs(5)])
        .dispatch()
        .await
        .unwrap();

        let (queue, payload, attempts, reserved_at, available_at, created_at): (
            String,
            String,
            i64,
            Option<i64>,
            i64,
            i64,
        ) = db::table("jobs")
            .select([
                "queue",
                "payload",
                "attempts",
                "reserved_at",
                "available_at",
                "created_at",
            ])
            .first()
            .await
            .unwrap()
            .expect("a jobs row");

        assert_eq!((queue.as_str(), attempts, reserved_at), ("emails", 0, None));
        assert_eq!(available_at, created_at + 30);

        let payload: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(payload["displayName"], "Oxidize\\Jobs\\HandleRustMessage");
        assert_eq!(payload["job"], "Illuminate\\Queue\\CallQueuedHandler@call");
        assert_eq!(
            (
                payload["maxTries"].clone(),
                payload["backoff"].clone(),
                payload["delay"].clone()
            ),
            (json!(2), json!("5"), json!(30))
        );

        let command = oxidize_laravel::php_serde::unserialize(
            payload["data"]["command"].as_str().unwrap().as_bytes(),
        )
        .unwrap();
        let oxidize_laravel::PhpValue::Object(job) = command else {
            panic!("the command is the job object")
        };
        let message = &job
            .properties
            .iter()
            .find(|(key, _)| {
                *key == oxidize_laravel::php_serde::PhpKey::String(b"message".to_vec())
            })
            .unwrap()
            .1;
        let message = message.to_json().unwrap();
        assert_eq!(message["v"], 1);
        assert_eq!(message["id"], json!(id));
        assert_eq!(message["name"], "orders.confirmation");
        assert_eq!(
            message["payload"],
            json!({ "order_id": 1001, "url": "https://shop.test/orders/1001" })
        );
    }

    #[laravel::test(app = app)]
    async fn leaves_delayed_messages_until_they_are_due(app: Application) {
        tables().await;
        to_rust(
            "search.reindex",
            json!({ "category": "later" }),
            oxidize_now() + 3600,
        )
        .await;

        app.command("queue:work oxidize --stop-when-empty")
            .await
            .assert_successful();

        assert!(reindex_attempts("later").await.is_empty());
        assert_eq!(messages_left().await, 1);
    }
}

#[cfg(any(feature = "database", feature = "redis"))]
#[test]
fn malformed_envelope_does_not_expose_values_in_errors() {
    let payload = oxidize_laravel::queue::driver::rust_payload(r#"{"v":"a secret fixture value"}"#);
    assert!(!payload.contains("a secret fixture value"));
    assert!(payload.contains("isn't a valid envelope"));
}
