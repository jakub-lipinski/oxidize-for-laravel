//! Rust → PHP: genuine Laravel PHP queue jobs that run `Oxidize\Jobs\HandleRustMessage`.
//!
//! The payload is what `Illuminate\Queue\Queue::createPayload()` writes for that job, and the
//! command is `serialize()` of the job object as `SerializesModels::__serialize()` builds it.
//! `fixtures/queue/rust-message-{database,redis}.json` hold PHP's own output, which the tests
//! compare byte for byte.

use std::time::Duration;

use serde_json::{Map, Value, json};

use super::{Envelope, PhpQueueConfig};
use crate::php_serde::{self, PhpKey, PhpObject, PhpValue};

/// The PHP job class that runs messages from Rust.
pub const JOB_CLASS: &str = "Oxidize\\Jobs\\HandleRustMessage";

/// How a message is queued on the PHP side.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhpJobOptions {
    /// The PHP queue connection's name, which the job records as its `connection`.
    pub connection: String,
    pub queue: String,
    /// The job's `$tries`, and the payload's `maxTries`.
    pub tries: Option<u32>,
    /// The job's `$backoff` in seconds, and the payload's `backoff`.
    pub backoff: Option<Vec<u64>>,
    pub delay: Option<Duration>,
}

/// `serialize($job)` for `HandleRustMessage`. `SerializesModels::__serialize()` keeps the
/// declared properties in order (`tries`, `backoff`, `message`, then the `Queueable` trait's
/// `connection`, `queue`, `delay`) and skips those still at their default.
pub fn command(message: &Envelope, options: &PhpJobOptions) -> Vec<u8> {
    let property = |name: &str, value: PhpValue| (PhpKey::String(name.as_bytes().to_vec()), value);
    let string = |value: &str| PhpValue::String(value.as_bytes().to_vec());
    let mut properties = Vec::new();

    if let Some(tries) = options.tries {
        properties.push(property("tries", PhpValue::Int(i64::from(tries))));
    }
    if let Some(backoff) = &options.backoff {
        let seconds = backoff
            .iter()
            .enumerate()
            .map(|(index, seconds)| (PhpKey::Int(index as i64), PhpValue::Int(*seconds as i64)))
            .collect();
        properties.push(property("backoff", PhpValue::Array(seconds)));
    }
    properties.push(property("message", message.to_php()));
    properties.push(property("connection", string(&options.connection)));
    properties.push(property("queue", string(&options.queue)));
    if let Some(delay) = options.delay {
        properties.push(property("delay", PhpValue::Int(delay.as_secs() as i64)));
    }

    php_serde::serialize(&PhpValue::Object(PhpObject {
        class: JOB_CLASS.as_bytes().to_vec(),
        properties,
    }))
}

/// Which PHP queue the payload is for: Redis payloads carry an `id` and `attempts` too
/// (`RedisQueue::createPayloadArray()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadFor {
    Database,
    Redis,
}

/// `Queue::createPayload()` for `HandleRustMessage`, as PHP's `json_encode()` writes it.
pub fn payload(
    message: &Envelope,
    options: &PhpJobOptions,
    uuid: &str,
    now: i64,
    target: PayloadFor,
    redis_id: &str,
) -> String {
    let value = database_payload(message, options, uuid, now);

    json_encode(&match target {
        PayloadFor::Database => value,
        PayloadFor::Redis => redis_payload(value, redis_id),
    })
}

/// The Redis payload as Horizon's `RedisQueue` pushes it: the `id` is the `uuid`, and
/// `JobPayload::prepare()` appends `type`, `tags`, `silenced` and `pushedAt`, then encodes it
/// again with `json_encode()` and no flags, so non-ASCII text is `\u` escaped.
pub fn horizon_payload(
    message: &Envelope,
    options: &PhpJobOptions,
    uuid: &str,
    now: i64,
    silenced: bool,
    pushed_at: &str,
) -> String {
    let value = redis_payload(database_payload(message, options, uuid, now), uuid);

    horizon_encode(value, &HorizonJob::message(silenced), pushed_at)
}

/// What Horizon's `JobPayload::prepare()` adds to a payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HorizonJob {
    /// `job`, or `broadcast` for a `BroadcastEvent`.
    pub kind: String,
    pub tags: Vec<String>,
    pub silenced: bool,
}

impl HorizonJob {
    /// `HandleRustMessage`: `Tags::for()` finds no `tags()` method and no model properties.
    fn message(silenced: bool) -> Self {
        Self {
            kind: "job".to_owned(),
            tags: Vec::new(),
            silenced,
        }
    }
}

/// `$payload` after Horizon's `JobPayload::prepare()`: `type`, `tags`, `silenced` and
/// `pushedAt` appended, encoded again by `json_encode()` with no flags.
pub fn horizon_encode(mut payload: Value, horizon: &HorizonJob, pushed_at: &str) -> String {
    let object = payload.as_object_mut().expect("the payload is an object");
    object.insert("type".to_owned(), Value::from(horizon.kind.as_str()));
    object.insert("tags".to_owned(), json!(horizon.tags));
    object.insert("silenced".to_owned(), Value::from(horizon.silenced));
    object.insert("pushedAt".to_owned(), Value::from(pushed_at));

    let mut out = String::new();
    write_json(&mut out, &payload, true);

    out
}

/// `RedisQueue::createPayloadArray()` merges `id` and `attempts` into the payload before
/// `Queue::createPayload()` appends `delay`.
pub fn redis_payload(mut payload: Value, redis_id: &str) -> Value {
    let object = payload.as_object_mut().expect("the payload is an object");
    let delay = object.shift_remove("delay");
    object.insert("id".to_owned(), Value::from(redis_id));
    object.insert("attempts".to_owned(), Value::from(0));
    if let Some(delay) = delay {
        object.insert("delay".to_owned(), delay);
    }

    payload
}

/// `Queue::createPayload()` for `HandleRustMessage` on the database queue.
fn database_payload(message: &Envelope, options: &PhpJobOptions, uuid: &str, now: i64) -> Value {
    let command =
        String::from_utf8(command(message, options)).expect("JSON values serialize to UTF-8");
    let backoff = options.backoff.as_ref().map(|backoff| {
        backoff
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",")
    });

    json!({
        "uuid": uuid,
        "displayName": JOB_CLASS,
        "job": "Illuminate\\Queue\\CallQueuedHandler@call",
        "maxTries": options.tries,
        "maxExceptions": null,
        "failOnTimeout": false,
        "countCrashesAsExceptions": false,
        "backoff": backoff,
        "timeout": null,
        "retryUntil": null,
        "deleteWhenMissingModels": false,
        "data": {
            "commandName": JOB_CLASS,
            "command": command,
            "batchId": null,
        },
        "createdAt": now,
        "delay": options.delay.map(|delay| delay.as_secs()),
    })
}

/// `str_replace(',', '.', microtime(true))`: the float as PHP prints it with `precision = 14`.
/// Right for Unix times in seconds; values below 1 or above 1e14 need PHP's %G rules.
pub fn php_microtime(seconds: f64) -> String {
    let digits = seconds.abs().log10().floor() as i32 + 1;
    let text = format!("{seconds:.*}", (14 - digits).max(0) as usize);

    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    }
}

/// PHP's `json_encode($value, JSON_UNESCAPED_UNICODE)`: `/` is escaped as `\/`, non-ASCII stays
/// as it is, and control characters and the line terminators U+2028 and U+2029 are escaped.
pub fn json_encode(value: &Value) -> String {
    let mut out = String::new();
    write_json(&mut out, value, false);

    out
}

/// `escape_unicode`: PHP's default, without `JSON_UNESCAPED_UNICODE`.
fn write_json(out: &mut String, value: &Value, escape_unicode: bool) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
        Value::Number(number) => match (number.as_i64(), number.as_u64()) {
            (Some(int), _) => out.push_str(&int.to_string()),
            (None, Some(int)) => out.push_str(&int.to_string()),
            _ => out.push_str(&php_json_float(number.as_f64().unwrap_or_default())),
        },
        Value::String(text) => write_json_string(out, text, escape_unicode),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_json(out, item, escape_unicode);
            }
            out.push(']');
        }
        Value::Object(fields) => write_json_object(out, fields, escape_unicode),
    }
}

fn write_json_object(out: &mut String, fields: &Map<String, Value>, escape_unicode: bool) {
    out.push('{');
    for (index, (key, item)) in fields.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_json_string(out, key, escape_unicode);
        out.push(':');
        write_json(out, item, escape_unicode);
    }
    out.push('}');
}

fn write_json_string(out: &mut String, text: &str, escape_unicode: bool) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '/' => out.push_str("\\/"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if escape_unicode && !c.is_ascii() => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Floats in `json_encode()` with `serialize_precision = -1`: like `serialize()`, with a
/// lowercase exponent.
fn php_json_float(value: f64) -> String {
    let text = String::from_utf8(php_serde::serialize(&PhpValue::Float(value))).expect("ASCII");
    let text = text
        .trim_start_matches("d:")
        .trim_end_matches(';')
        .replace('E', "e");

    if text.contains(['.', 'e']) || text.contains("INF") || text.contains("NAN") {
        text
    } else {
        format!("{text}.0")
    }
}

/// A job for the PHP queue: where it goes, and `Queue::createPayload()`'s output for the
/// database queue.
#[cfg_attr(not(any(feature = "database", feature = "redis")), allow(dead_code))]
pub(crate) struct Outgoing {
    pub(crate) uuid: String,
    /// The push time, `Carbon::now()->getTimestamp()`.
    pub(crate) now: i64,
    pub(crate) queue: String,
    pub(crate) delay: Option<Duration>,
    pub(crate) payload: Value,
    pub(crate) horizon: HorizonJob,
}

/// Pushes a message for `HandleRustMessage` onto the PHP queue.
pub(super) async fn push(
    config: &PhpQueueConfig,
    message: &Envelope,
    options: &PhpJobOptions,
) -> laravel::Result<()> {
    let uuid = super::uuid_v4();
    let now = crate::session::unix_now();
    let outgoing = Outgoing {
        payload: database_payload(message, options, &uuid, now),
        uuid,
        now,
        queue: options.queue.clone(),
        delay: options.delay,
        horizon: HorizonJob::message(config.horizon.as_ref().is_some_and(|h| h.silenced)),
    };

    push_outgoing(config, outgoing).await
}

/// Pushes a payload onto the PHP queue: a `jobs` row (`DatabaseQueue::pushToDatabase()`), or
/// the Redis list with the `notify` list (`LuaScripts::push()`), or the `:delayed` sorted set
/// (`LuaScripts::later()`).
pub(crate) async fn push_outgoing(config: &PhpQueueConfig, job: Outgoing) -> laravel::Result<()> {
    let now = job.now;
    let available_at = now + job.delay.map_or(0, |delay| delay.as_secs() as i64);

    match config.php_connection.as_str() {
        "database" => push_to_database(config, &job, now, available_at).await,
        "redis" => push_to_redis(config, job, now, available_at).await,
        other => Err(laravel::Error::msg(format!(
            "OXIDIZE_PHP_QUEUE_CONNECTION={other:?} isn't supported; use database or redis"
        ))),
    }
}

#[cfg(feature = "database")]
async fn push_to_database(
    config: &PhpQueueConfig,
    job: &Outgoing,
    now: i64,
    available_at: i64,
) -> laravel::Result<()> {
    use laravel::db::{self, values};

    let mut query = db::table(config.php_database_table.clone());
    if let Some(connection) = &config.php_database_connection {
        query = query.connection(connection.clone());
    }

    let insert = query.insert(values! {
        queue: job.queue.clone(),
        payload: json_encode(&job.payload),
        attempts: 0_i64,
        reserved_at: None::<i64>,
        available_at: available_at,
        created_at: now,
    });
    crate::db::at_most_once(config.php_database_connection.as_deref(), insert).await?;

    Ok(())
}

#[cfg(not(feature = "database"))]
async fn push_to_database(_: &PhpQueueConfig, _: &Outgoing, _: i64, _: i64) -> laravel::Result<()> {
    Err(laravel::Error::msg(
        "the database PHP queue needs oxidize-laravel's database-sqlite, database-mysql or database-postgres feature",
    ))
}

#[cfg(feature = "redis")]
async fn push_to_redis(
    config: &PhpQueueConfig,
    job: Outgoing,
    now: i64,
    available_at: i64,
) -> laravel::Result<()> {
    let payload = match &config.horizon {
        Some(horizon) => {
            let name = job.payload["displayName"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let pushed_at = php_microtime(unix_micro_now());
            let payload = horizon_encode(
                redis_payload(job.payload, &job.uuid),
                &job.horizon,
                &pushed_at,
            );
            store_horizon_job(
                horizon,
                &config.php_connection,
                &job.queue,
                &job.uuid,
                &name,
                now,
                &payload,
            )
            .await?;
            payload
        }
        None => json_encode(&redis_payload(job.payload, &super::random_string(32))),
    };
    let connection = laravel::redis::connection(super::PHP_QUEUE_REDIS)?;
    let key = format!("{}queues:{}", config.redis_prefix()?, job.queue);

    if job.delay.is_some() {
        // LuaScripts::later()...
        let (): () = connection
            .command("ZADD")
            .arg(format!("{key}:delayed"))
            .arg(available_at)
            .arg(payload)
            .await?;
    } else {
        // LuaScripts::push(): the job, then a notification for blocking pops...
        let (): () = connection
            .command("EVAL")
            .arg("redis.call('rpush', KEYS[1], ARGV[1])\nredis.call('rpush', KEYS[2], 1)")
            .arg(2)
            .arg(&key)
            .arg(format!("{key}:notify"))
            .arg(payload)
            .await?;
    }

    Ok(())
}

/// What Horizon's `StoreJob` listener writes before the push
/// (`RedisJobRepository::pushed()`): the job in `recent_jobs` and `pending_jobs`, scored by
/// minus the push time, and the job hash, kept for `horizon.trim.pending` minutes. The keys are
/// on Horizon's connection, under `horizon.prefix` alone.
#[cfg(feature = "redis")]
async fn store_horizon_job(
    horizon: &super::HorizonConfig,
    connection: &str,
    queue: &str,
    id: &str,
    name: &str,
    now: i64,
    payload: &str,
) -> laravel::Result<()> {
    let time = unix_micro_now();
    let prefix = &horizon.prefix;
    let (): () = laravel::redis::connection(super::HORIZON_REDIS)?
        .command("EVAL")
        .arg(
            "redis.call('zadd', KEYS[1], ARGV[1], ARGV[2])\n\
             redis.call('zadd', KEYS[2], ARGV[1], ARGV[2])\n\
             redis.call('hmset', KEYS[3], 'id', ARGV[2], 'connection', ARGV[3], 'queue', ARGV[4], \
             'name', ARGV[5], 'status', 'pending', 'payload', ARGV[6], 'created_at', ARGV[7], \
             'updated_at', ARGV[7])\n\
             redis.call('expireat', KEYS[3], ARGV[8])",
        )
        .arg(3)
        .arg(format!("{prefix}recent_jobs"))
        .arg(format!("{prefix}pending_jobs"))
        .arg(format!("{prefix}{id}"))
        .arg(php_microtime(-time))
        .arg(id)
        .arg(connection)
        .arg(queue)
        .arg(name)
        .arg(payload)
        .arg(php_microtime(time))
        .arg(now + horizon.trim_pending as i64 * 60)
        .await?;

    Ok(())
}

/// `microtime(true)`.
#[cfg(feature = "redis")]
fn unix_micro_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

#[cfg(not(feature = "redis"))]
async fn push_to_redis(_: &PhpQueueConfig, _: Outgoing, _: i64, _: i64) -> laravel::Result<()> {
    Err(laravel::Error::msg(
        "the redis PHP queue needs oxidize-laravel's redis feature",
    ))
}
