//! PHP → Rust: the `oxidize` queue driver, which reads the envelopes `Oxidize::toRust()` stores
//! and hands the Rust worker a genuine Rust job payload for the job routed with
//! [`from_php`](super::from_php). The worker then retries, backs off, times out and records
//! failures as it does for any job.
//!
//! Envelopes live in a database table (`oxidize_messages`) or a Redis list
//! (`oxidize:messages:{queue}`, with `:delayed` and `:reserved` sorted sets), never in either
//! app's jobs table.

use std::sync::Arc;
#[cfg(feature = "database")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use laravel::container::Container;
use laravel::queue::{Driver, Job, LEASE, Queueable, Reservation, ReservedJob, job};
use serde_json::{Value, json};

use super::{Envelope, PhpQueueConfig, VERSION, job_for, name_for};
use crate::session::unix_now;

/// The driver's name in `ConnectionConfig::custom`.
pub const DRIVER: &str = "oxidize";

/// The Rust payload format this driver writes (`laravel-rust-queue`'s `Payload`, version 1).
const RUST_PAYLOAD_VERSION: u32 = 1;

/// Reads messages from the PHP app.
#[derive(Clone)]
pub struct OxidizeDriver {
    storage: Arc<Storage>,
    /// Whether the worker already said that the messages table is missing.
    #[cfg(feature = "database")]
    missing_table_reported: Arc<AtomicBool>,
}

enum Storage {
    #[cfg(feature = "database")]
    Database {
        connection: Option<String>,
        table: String,
    },
    #[cfg(feature = "redis")]
    Redis { prefix: String },
}

impl OxidizeDriver {
    pub(super) async fn new(app: &Container) -> laravel::Result<Self> {
        let config = app.config().section::<PhpQueueConfig>().clone();

        let storage = match config.rust_driver.as_str() {
            #[cfg(feature = "database")]
            "database" => Storage::Database {
                connection: config.rust_connection.clone(),
                table: config.rust_table.clone(),
            },
            #[cfg(feature = "redis")]
            "redis" => {
                let name = config.rust_connection.as_deref().unwrap_or("default");
                let (url, database) = config.redis.connection(name)?;
                app.resolve::<laravel::redis::RedisManager>()
                    .await?
                    .add_connection(
                        super::RUST_QUEUE_REDIS,
                        laravel::config::redis::ConnectionConfig::new(url).database(database),
                    );

                Storage::Redis {
                    prefix: format!("{}oxidize:messages:", config.redis_prefix()?),
                }
            }
            other => {
                return Err(laravel::Error::msg(format!(
                    "OXIDIZE_RUST_QUEUE_DRIVER={other:?} isn't available; use database (with a database-* feature) or redis (with the redis feature)"
                )));
            }
        };

        Ok(Self {
            storage: Arc::new(storage),
            #[cfg(feature = "database")]
            missing_table_reported: Arc::new(AtomicBool::new(false)),
        })
    }
}

impl Driver for OxidizeDriver {
    type Job = OxidizeJob;

    /// Jobs pushed onto this connection, such as by `queue:retry`, go back as envelopes.
    async fn push(&self, queue: &str, payload: String, delay: Duration) -> laravel::Result<()> {
        let envelope = envelope_from_rust(&payload)?;
        let json = serde_json::to_string(&envelope)
            .map_err(|_| laravel::Error::msg("could not encode the queue envelope"))?;
        let now = unix_now();
        let available_at = now + delay.as_secs() as i64;

        match &*self.storage {
            #[cfg(feature = "database")]
            Storage::Database { connection, table } => {
                use laravel::db::values;

                let insert = database_table(connection, table).insert(values! {
                    queue: queue.to_owned(),
                    payload: json,
                    attempts: 0_i64,
                    reserved_at: None::<i64>,
                    available_at: available_at,
                    created_at: now,
                });
                crate::db::at_most_once(connection.as_deref(), insert).await?;
            }
            #[cfg(feature = "redis")]
            Storage::Redis { prefix } => {
                let connection = laravel::redis::connection(super::RUST_QUEUE_REDIS)?;
                let key = format!("{prefix}{queue}");
                let (): () = if delay.is_zero() {
                    connection.command("RPUSH").arg(key).arg(json).await?
                } else {
                    connection
                        .command("ZADD")
                        .arg(format!("{key}:delayed"))
                        .arg(available_at)
                        .arg(json)
                        .await?
                };
            }
        }

        Ok(())
    }

    async fn reserve(&self, queues: &[String]) -> laravel::Result<Option<OxidizeJob>> {
        for queue in queues {
            let reserved = match &*self.storage {
                #[cfg(feature = "database")]
                Storage::Database { connection, table } => {
                    match reserve_from_database(connection, table, queue).await {
                        Ok(reserved) => reserved,
                        // The PHP app creates the table with its migration. Until then nothing
                        // can arrive, so the worker waits quietly instead of failing every poll.
                        Err(_) if !table_exists(connection, table).await => {
                            if !self.missing_table_reported.swap(true, Ordering::Relaxed) {
                                tracing::warn!(
                                    "Oxidize: the {table} table doesn't exist yet, so messages from PHP can't arrive. Create it in the PHP app with: php artisan migrate"
                                );
                            }
                            return Ok(None);
                        }
                        Err(error) => return Err(error),
                    }
                }
                #[cfg(feature = "redis")]
                Storage::Redis { prefix } => reserve_from_redis(prefix, queue).await?,
            };

            if let Some((handle, envelope_json, attempts)) = reserved {
                return Ok(Some(OxidizeJob {
                    storage: Arc::clone(&self.storage),
                    queue: queue.clone(),
                    payload: rust_payload(&envelope_json),
                    attempts,
                    handle,
                }));
            }
        }

        Ok(None)
    }

    async fn clear(&self, queue: &str) -> laravel::Result<u64> {
        match &*self.storage {
            #[cfg(feature = "database")]
            Storage::Database { connection, table } => {
                use laravel::db::col;

                Ok(database_table(connection, table)
                    .filter(col("queue").eq(queue.to_owned()))
                    .delete()
                    .await?)
            }
            #[cfg(feature = "redis")]
            Storage::Redis { prefix } => {
                let connection = laravel::redis::connection(super::RUST_QUEUE_REDIS)?;
                let key = format!("{prefix}{queue}");
                let count: u64 = connection.command("LLEN").arg(&key).await?;
                let (): () = connection
                    .command("DEL")
                    .arg(&key)
                    .arg(format!("{key}:delayed"))
                    .arg(format!("{key}:reserved"))
                    .await?;

                Ok(count)
            }
        }
    }
}

/// A reserved message: a database row, or the exact `:reserved` member in Redis.
enum Handle {
    #[cfg(feature = "database")]
    Row(i64),
    #[cfg(feature = "redis")]
    Member(String),
}

/// A message reserved for a worker, presented as the Rust job it's routed to.
pub struct OxidizeJob {
    storage: Arc<Storage>,
    queue: String,
    payload: String,
    attempts: u32,
    handle: Handle,
}

impl ReservedJob for OxidizeJob {
    fn queue(&self) -> &str {
        &self.queue
    }

    fn payload(&self) -> &str {
        &self.payload
    }

    fn attempts(&self) -> u32 {
        self.attempts
    }

    async fn renew(&self) -> laravel::Result<Reservation> {
        match (&*self.storage, &self.handle) {
            #[cfg(feature = "database")]
            (Storage::Database { connection, table }, Handle::Row(id)) => {
                use laravel::db::values;

                let updated = self
                    .row(connection, table, *id)
                    .update(values! { reserved_at: unix_now() })
                    .await?;
                Ok(reservation(updated))
            }
            #[cfg(feature = "redis")]
            (Storage::Redis { prefix }, Handle::Member(member)) => {
                let renewed = redis_script(
                    RENEW,
                    &[format!("{prefix}{}:reserved", self.queue)],
                    &[member.clone(), (unix_now() + lease_seconds()).to_string()],
                )
                .await?;
                Ok(reservation(renewed))
            }
            #[allow(unreachable_patterns)]
            _ => unreachable!("a job's handle matches its storage"),
        }
    }

    async fn delete(&self) -> laravel::Result<Reservation> {
        match (&*self.storage, &self.handle) {
            #[cfg(feature = "database")]
            (Storage::Database { connection, table }, Handle::Row(id)) => Ok(reservation(
                self.row(connection, table, *id).delete().await?,
            )),
            #[cfg(feature = "redis")]
            (Storage::Redis { prefix }, Handle::Member(member)) => {
                let connection = laravel::redis::connection(super::RUST_QUEUE_REDIS)?;
                let removed: u64 = connection
                    .command("ZREM")
                    .arg(format!("{prefix}{}:reserved", self.queue))
                    .arg(member)
                    .await?;
                Ok(reservation(removed))
            }
            #[allow(unreachable_patterns)]
            _ => unreachable!("a job's handle matches its storage"),
        }
    }

    async fn release(&self, delay: Duration) -> laravel::Result<Reservation> {
        let available_at = unix_now() + delay.as_secs() as i64;

        match (&*self.storage, &self.handle) {
            #[cfg(feature = "database")]
            (Storage::Database { connection, table }, Handle::Row(id)) => {
                use laravel::db::values;

                let updated = self
                    .row(connection, table, *id)
                    .update(values! { reserved_at: None::<i64>, available_at: available_at })
                    .await?;
                Ok(reservation(updated))
            }
            #[cfg(feature = "redis")]
            (Storage::Redis { prefix }, Handle::Member(member)) => {
                let key = format!("{prefix}{}", self.queue);
                let released = redis_script(
                    RELEASE,
                    &[format!("{key}:reserved"), format!("{key}:delayed"), key],
                    &[
                        member.clone(),
                        available_at.to_string(),
                        u64::from(!delay.is_zero()).to_string(),
                    ],
                )
                .await?;
                Ok(reservation(released))
            }
            #[allow(unreachable_patterns)]
            _ => unreachable!("a job's handle matches its storage"),
        }
    }
}

impl OxidizeJob {
    /// The row while this worker holds it: its `attempts` is still this reservation's.
    #[cfg(feature = "database")]
    fn row(&self, connection: &Option<String>, table: &str, id: i64) -> laravel::db::Builder {
        use laravel::db::col;

        database_table(connection, table)
            .filter(col("id").eq(id) & col("attempts").eq(i64::from(self.attempts)))
    }
}

fn reservation(changed: u64) -> Reservation {
    if changed > 0 {
        Reservation::Held
    } else {
        Reservation::Lost
    }
}

fn lease_seconds() -> i64 {
    LEASE.as_secs().max(1) as i64
}

/// Whether the messages table exists. When that can't be checked either, the caller reports
/// its original error.
#[cfg(feature = "database")]
async fn table_exists(connection: &Option<String>, table: &str) -> bool {
    let db = match connection {
        Some(name) => laravel::db::connection(name),
        None => laravel::db::default_connection(),
    };
    match db {
        Ok(db) => db
            .schema()
            .has_table(table.to_owned())
            .await
            .unwrap_or(true),
        Err(_) => true,
    }
}

#[cfg(feature = "database")]
fn database_table(connection: &Option<String>, table: &str) -> laravel::db::Builder {
    let query = laravel::db::table(table.to_owned());

    match connection {
        Some(connection) => query.connection(connection.clone()),
        None => query,
    }
}

/// Claims the oldest available message, as the database queue driver does: a row that's due
/// and unreserved, or whose reservation lapsed, moves to its next attempt only if no other
/// worker moved it first.
#[cfg(feature = "database")]
async fn reserve_from_database(
    connection: &Option<String>,
    table: &str,
    queue: &str,
) -> laravel::Result<Option<(Handle, String, u32)>> {
    use laravel::db::{col, values};

    let now = unix_now();
    let candidates: Vec<(i64, i64)> = database_table(connection, table)
        .select(["id", "attempts"])
        .filter(
            col("queue").eq(queue.to_owned())
                & ((col("reserved_at").is_null() & col("available_at").le(now))
                    | col("reserved_at").le(now - lease_seconds())),
        )
        .order_by("id")
        .limit(5)
        .get()
        .await?;

    for (id, attempts) in candidates {
        let claimed = database_table(connection, table)
            .filter(col("id").eq(id) & col("attempts").eq(attempts))
            .update(values! { attempts: attempts + 1, reserved_at: now })
            .await?;
        if claimed == 0 {
            continue;
        }

        let payload: Option<String> = database_table(connection, table)
            .filter(col("id").eq(id))
            .value("payload")
            .await?;
        if let Some(payload) = payload {
            let attempts = u32::try_from(attempts + 1).unwrap_or(u32::MAX);
            return Ok(Some((Handle::Row(id), payload, attempts)));
        }
    }

    Ok(None)
}

/// Moves due delayed and lapsed reserved messages back to the list, pops the next one, counts
/// the attempt in its envelope, and reserves it until the lease ends. The envelope is edited as
/// text, not re-encoded, so payloads keep every number and empty object as PHP wrote them: the
/// last `"attempts":N` is the envelope's own, since the payload comes before it.
#[cfg(feature = "redis")]
const RESERVE: &str = r#"
local function migrate(from, to, now)
    local due = redis.call('zrangebyscore', from, '-inf', now)
    if #due > 0 then
        redis.call('zremrangebyscore', from, '-inf', now)
        for i = 1, #due, 100 do
            redis.call('rpush', to, unpack(due, i, math.min(i + 99, #due)))
        end
    end
end

migrate(KEYS[2], KEYS[1], ARGV[1])
migrate(KEYS[3], KEYS[1], ARGV[1])

local message = redis.call('lpop', KEYS[1])
if not message then
    return false
end

local from, to, count = nil, nil, nil
local position = 1
while true do
    local s, e, n = string.find(message, '"attempts":(%d+)', position)
    if not s then break end
    from, to, count = s, e, n
    position = e + 1
end
if from then
    message = string.sub(message, 1, from - 1) .. '"attempts":' .. (tonumber(count) + 1) .. string.sub(message, to + 1)
end

redis.call('zadd', KEYS[3], ARGV[2], message)
return message
"#;

/// Extends a reservation, if this worker still holds it.
#[cfg(feature = "redis")]
const RENEW: &str = r#"
if redis.call('zscore', KEYS[1], ARGV[1]) then
    redis.call('zadd', KEYS[1], ARGV[2], ARGV[1])
    return 1
end
return 0
"#;

/// Puts a reserved message back, keeping its counted attempts, if this worker still holds it.
#[cfg(feature = "redis")]
const RELEASE: &str = r#"
if redis.call('zrem', KEYS[1], ARGV[1]) == 0 then
    return 0
end
if ARGV[3] == '1' then
    redis.call('zadd', KEYS[2], ARGV[2], ARGV[1])
else
    redis.call('rpush', KEYS[3], ARGV[1])
end
return 1
"#;

#[cfg(feature = "redis")]
async fn reserve_from_redis(
    prefix: &str,
    queue: &str,
) -> laravel::Result<Option<(Handle, String, u32)>> {
    let key = format!("{prefix}{queue}");
    let now = unix_now();
    let connection = laravel::redis::connection(super::RUST_QUEUE_REDIS)?;

    let reserved: Option<String> = connection
        .command("EVAL")
        .arg(RESERVE)
        .arg(3)
        .arg(&key)
        .arg(format!("{key}:delayed"))
        .arg(format!("{key}:reserved"))
        .arg(now)
        .arg(now + lease_seconds())
        .await?;

    Ok(reserved.map(|member| {
        let attempts = serde_json::from_str::<Envelope>(&member)
            .map_or(1, |envelope| envelope.attempts.max(1));
        (Handle::Member(member.clone()), member, attempts)
    }))
}

#[cfg(feature = "redis")]
async fn redis_script(script: &str, keys: &[String], args: &[String]) -> laravel::Result<u64> {
    let connection = laravel::redis::connection(super::RUST_QUEUE_REDIS)?;
    let mut command = connection
        .command::<u64>("EVAL")
        .arg(script)
        .arg(keys.len());
    for key in keys {
        command = command.arg(key);
    }
    for arg in args {
        command = command.arg(arg);
    }

    command.await
}

/// The Rust job payload for an envelope: the routed job, with the payload as its fields. An
/// envelope that can't be read, has another version, or has no route becomes an
/// [`UnhandledPhpMessage`] that fails with the reason.
pub fn rust_payload(envelope_json: &str) -> String {
    let (id, job, data, created_at) = match serde_json::from_str::<Envelope>(envelope_json) {
        Ok(envelope) if envelope.v != VERSION => unhandled(
            &envelope,
            format!(
                "the PHP message `{}` uses envelope version {}, but this version of Oxidize reads version {VERSION}",
                envelope.name, envelope.v
            ),
        ),
        Ok(envelope) => match job_for(&envelope.name) {
            Some(job) => (
                envelope.id.clone(),
                job,
                envelope.payload.clone(),
                envelope.created_at,
            ),
            None => unhandled(
                &envelope,
                format!(
                    "no Rust job is routed for the PHP message `{}`; add `oxidize_laravel::from_php::<YourJob>(\"{}\")` to your providers",
                    envelope.name, envelope.name
                ),
            ),
        },
        Err(_) => (
            super::uuid_v4(),
            UnhandledPhpMessage::NAME,
            json!({ "name": "", "reason": "a message from PHP isn't a valid envelope" }),
            unix_now(),
        ),
    };

    // laravel-rust-queue's Payload, version 1: the fields a Rust worker reads...
    let id = id
        .parse::<laravel::queue::JobId>()
        .map_or_else(|_| super::uuid_v4(), |id| id.to_string());
    json!({
        "version": RUST_PAYLOAD_VERSION,
        "id": id,
        "job": job,
        "data": data,
        "dispatched_at": created_at,
    })
    .to_string()
}

fn unhandled(envelope: &Envelope, reason: String) -> (String, &'static str, Value, i64) {
    (
        envelope.id.clone(),
        UnhandledPhpMessage::NAME,
        json!({ "name": envelope.name, "reason": reason }),
        envelope.created_at,
    )
}

/// The envelope for a Rust job payload pushed onto the `oxidize` connection.
pub fn envelope_from_rust(payload: &str) -> laravel::Result<Envelope> {
    let payload: Value = serde_json::from_str(payload)
        .map_err(|_| laravel::Error::msg("invalid Rust job payload"))?;
    let job = payload["job"].as_str().unwrap_or_default();
    let name = name_for(job).ok_or_else(|| {
        laravel::Error::msg(format!(
            "the `oxidize` connection only carries jobs routed with oxidize_laravel::from_php(), and `{job}` isn't"
        ))
    })?;

    Ok(Envelope {
        v: VERSION,
        id: payload["id"]
            .as_str()
            .map_or_else(super::uuid_v4, str::to_owned),
        name,
        payload: payload["data"].clone(),
        attempts: 0,
        created_at: unix_now(),
    })
}

/// A message from PHP the Rust app can't run. It fails at once, so the reason lands in the
/// failed jobs table.
#[derive(Queueable)]
pub struct UnhandledPhpMessage {
    pub name: String,
    pub reason: String,
}

#[job(name = "oxidize.unhandled-php-message")]
impl UnhandledPhpMessage {
    async fn handle(self) -> laravel::Result<()> {
        Err(laravel::Error::msg(self.reason))
    }
}
