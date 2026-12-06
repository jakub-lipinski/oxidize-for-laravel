//! Existing PHP jobs and broadcast events queued from Rust, against what PHP itself pushed:
//! `fixtures/queue/php-jobs.json` holds the description `oxidize:jobs` generates for each class
//! and PHP's own pushes on the database and Redis queues.

mod common;

/// What `php artisan oxidize:jobs` generated for the fixture classes. `scripts/e2e.sh` checks
/// that it is up to date.
#[path = "php_jobs/mod.rs"]
mod generated;

use std::time::Duration;

use common::{fixture, str};
use oxidize_laravel::queue::php::PayloadFor;
use oxidize_laravel::queue::{PhpArg, PhpJob};
use serde_json::Value;

fn leak(text: &str) -> &'static str {
    Box::leak(text.to_owned().into_boxed_str())
}

/// The job a case dispatched, built from the generated description and the same arguments.
fn job(fixture: &Value, case: &Value) -> PhpJob {
    let spec = leak(str(
        fixture,
        &format!("/specs/{}", str(case, "/class").replace('/', "~1")),
    ));
    let mut job = PhpJob::from_spec(spec).database_default(str(fixture, "/database_default"));

    for arg in case["args"].as_array().unwrap() {
        let name = leak(arg[0].as_str().unwrap());
        let value = match arg[1].as_str().unwrap() {
            "int" => PhpArg::Int(arg[2].as_i64().unwrap()),
            "float" => PhpArg::Float(arg[2].as_f64().unwrap()),
            "string" => PhpArg::String(arg[2].as_str().unwrap().to_owned()),
            "bool" => PhpArg::Bool(arg[2].as_bool().unwrap()),
            "null" => PhpArg::Null,
            "json" => PhpArg::Json(Ok(arg[2].clone())),
            "case" => PhpArg::Case(leak(arg[2].as_str().unwrap())),
            other => panic!("unknown argument type {other}"),
        };
        job = job.arg(name, value);
    }

    let options = &case["options"];
    // A job's queue is what ->onQueue() set; a broadcast's comes from its description...
    if let Some(queue) = options["queue"].as_str() {
        job = job.on_queue(queue);
    }
    if let Some(delay) = options["delay"].as_u64() {
        job = job.delay(Duration::from_secs(delay));
    }
    if let Some(socket) = options["socket"].as_str() {
        job = job.to_others(socket);
    }

    job
}

#[test]
fn queues_php_classes_as_php_does() {
    let fixture = fixture("queue/php-jobs.json");
    let cases = fixture["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 8);

    for case in cases {
        let job = job(&fixture, case);
        let payload = &case["payload"];
        let (target, redis_id) = match str(case, "/connection") {
            "database" => (PayloadFor::Database, ""),
            _ => (PayloadFor::Redis, str(payload, "/id")),
        };

        let ours = job
            .payload(
                str(payload, "/uuid"),
                payload["createdAt"].as_i64().unwrap(),
                target,
                redis_id,
            )
            .unwrap();

        assert_eq!(
            ours,
            str(case, "/raw"),
            "{} on {}",
            str(case, "/case"),
            str(case, "/connection")
        );
        assert_eq!(
            String::from_utf8(job.command().unwrap()).unwrap(),
            str(payload, "/data/command")
        );
    }
}

#[test]
fn refuses_wrong_and_missing_arguments() {
    let fixture = fixture("queue/php-jobs.json");
    let spec = leak(str(
        &fixture,
        "/specs/Oxidize\\Fixtures\\WalletBalanceUpdated",
    ));
    let full = || {
        PhpJob::from_spec(spec)
            .arg("userId", 42)
            .arg("balance", 1500)
            .arg("delta", -100)
            .arg("reason", "entry_fee")
    };

    assert!(full().command().is_ok());
    assert!(PhpJob::from_spec(spec).arg("userId", 42).command().is_err());
    assert!(full().arg("balance", "a lot").command().is_err());
    assert!(full().arg("reason", PhpArg::Null).command().is_err());
    // PHP doesn't delay broadcasts...
    assert!(
        full()
            .delay(Duration::from_secs(5))
            .payload("uuid", 0, PayloadFor::Database, "")
            .is_err()
    );
}

#[test]
fn tags_models_for_horizon() {
    let fixture = fixture("queue/php-jobs.json");
    let case = fixture["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["case"] == "job-with-options")
        .unwrap();

    let payload: Value = serde_json::from_str(
        &job(&fixture, case)
            .horizon_payload("uuid", 0, "1.5")
            .unwrap(),
    )
    .unwrap();

    assert_eq!(payload["id"], "uuid");
    assert_eq!(payload["type"], "job");
    // The user is also the referrer, and Tags::for() keeps each model once...
    assert_eq!(
        payload["tags"],
        serde_json::json!(["Illuminate\\Foundation\\Auth\\User:1"])
    );
    assert_eq!(payload["silenced"], false);
}

#[test]
fn queues_php_classes_as_horizon_does() {
    let descriptions = fixture("queue/php-jobs.json");
    let fixture = fixture("queue/horizon.json");
    let cases = fixture["php_jobs"].as_array().unwrap();
    assert_eq!(cases.len(), 2);

    for case in cases {
        let payload = &case["payload"];
        let ours = job(&descriptions, case)
            .horizon_payload(
                str(payload, "/uuid"),
                payload["createdAt"].as_i64().unwrap(),
                str(payload, "/pushedAt"),
            )
            .unwrap();

        assert_eq!(ours, str(case, "/raw"), "{}", str(case, "/case"));
    }
}

#[test]
fn generated_builders_queue_what_php_queued() {
    use generated::sync_customer::{OrderStatus, SyncCustomer};
    use generated::wallet_balance_updated::WalletBalanceUpdated;

    let fixture = fixture("queue/php-jobs.json");
    let case = |name: &str, connection: &str| {
        fixture["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|case| case["case"] == name && case["connection"] == connection)
            .unwrap()
            .clone()
    };

    let job = case("job-with-options", "database");
    let payload = &job["payload"];
    let ours = SyncCustomer::new(
        1,
        Some(1),
        OrderStatus::Pending,
        serde_json::json!({ "gift_wrap": true, "lines": [1, 2] }),
        Some("Zażółć gęślą jaźń 🦀 https://shop.test/".to_owned()),
        10.0,
        true,
    )
    .database_default(str(&fixture, "/database_default"))
    .on_queue("oxidize-fixtures-php-jobs-options")
    .delay(Duration::from_secs(30))
    .payload(
        str(payload, "/uuid"),
        payload["createdAt"].as_i64().unwrap(),
        PayloadFor::Database,
        "",
    )
    .unwrap();
    assert_eq!(ours, str(&job, "/raw"));

    let broadcast = case("broadcast-to-others", "redis");
    let payload = &broadcast["payload"];
    let ours = WalletBalanceUpdated::new(42, 1400, -100, "entry_fee")
        .to_others("1234.5678")
        .payload(
            str(payload, "/uuid"),
            payload["createdAt"].as_i64().unwrap(),
            PayloadFor::Redis,
            str(payload, "/id"),
        )
        .unwrap();
    assert_eq!(ours, str(&broadcast, "/raw"));
}
