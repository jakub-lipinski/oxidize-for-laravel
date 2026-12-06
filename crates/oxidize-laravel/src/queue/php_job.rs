//! Rust → PHP: existing PHP jobs and broadcast events, queued exactly as PHP queues them.
//!
//! `php artisan oxidize:jobs App\\Jobs\\SendWelcome` describes the class and writes a Rust
//! builder for it into the Rust app's `src/php_jobs/`:
//!
//! ```ignore
//! use crate::php_jobs::send_welcome::SendWelcome;
//!
//! SendWelcome::new(user_id, "Ada")
//!     .delay(Duration::from_secs(30))
//!     .dispatch()
//!     .await?;
//! ```
//!
//! The description comes from PHP itself: the class goes through Laravel's own dispatcher into a
//! queue that records the push, so it holds the connection and queue PHP would pick, the
//! payload `Queue::createPayload()` builds (`maxTries`, `backoff`, `timeout` and the rest) and
//! the object's serialized properties in order, with the constructor's parameters left open.
//! [`PhpJob`] fills in only those parameters, the queue, the delay and the broadcast socket, and
//! pushes the job through the same code as [`to_php`](super::to_php).
//! `fixtures/queue/php-jobs.json` holds PHP's own pushes, which the tests rebuild byte for byte.
//!
//! Models travel as PHP's `ModelIdentifier` (class, key, no relations, connection), as
//! `SerializesModels` writes a model fetched from the database.

use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use super::php::{self, HorizonJob, Outgoing, PayloadFor};
use super::{PhpQueue, PhpQueueConfig};
use crate::php_serde::{self, PhpKey, PhpObject, PhpValue};

/// The description format this version reads (`Oxidize\PhpJobs::FORMAT`).
const FORMAT: u32 = 1;

/// PHP's `Illuminate\Contracts\Database\ModelIdentifier`.
const MODEL_IDENTIFIER: &str = "Illuminate\\Contracts\\Database\\ModelIdentifier";

/// A constructor argument for a [`PhpJob`]. The generated builders convert their parameters
/// into these.
#[derive(Debug, Clone, PartialEq)]
pub enum PhpArg {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    /// A PHP array, from JSON.
    Json(Result<Value, String>),
    /// An enum case by name.
    Case(&'static str),
}

impl From<bool> for PhpArg {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<i64> for PhpArg {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<i32> for PhpArg {
    fn from(value: i32) -> Self {
        Self::Int(i64::from(value))
    }
}

impl From<f64> for PhpArg {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}

impl From<String> for PhpArg {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<&str> for PhpArg {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<Value> for PhpArg {
    fn from(value: Value) -> Self {
        Self::Json(Ok(value))
    }
}

impl<T: Into<PhpArg>> From<Option<T>> for PhpArg {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Null, Into::into)
    }
}

/// A PHP job or broadcast event for the PHP queue, built by the code `php artisan oxidize:jobs`
/// generates. Send it with [`dispatch`](Self::dispatch).
#[derive(Debug, Clone)]
#[must_use = "a job is only queued when dispatched"]
pub struct PhpJob {
    spec: &'static str,
    args: Vec<(&'static str, PhpArg)>,
    queue: Option<String>,
    delay: Option<Duration>,
    socket: Option<String>,
    database_default: Option<String>,
}

impl PhpJob {
    /// A job from the description `oxidize:jobs` embeds in the generated module.
    pub fn from_spec(spec: &'static str) -> Self {
        Self {
            spec,
            args: Vec::new(),
            queue: None,
            delay: None,
            socket: None,
            database_default: None,
        }
    }

    /// An array argument, from anything that serializes to JSON.
    pub fn json(value: &impl serde::Serialize) -> PhpArg {
        PhpArg::Json(serde_json::to_value(value).map_err(|error| error.to_string()))
    }

    /// Sets the constructor parameter `name`.
    pub fn arg(mut self, name: &'static str, value: impl Into<PhpArg>) -> Self {
        self.args.push((name, value.into()));
        self
    }

    /// Pushes onto this queue instead of the one PHP would pick. For a job, also what
    /// `->onQueue()` sets on it.
    pub fn on_queue(mut self, queue: impl Into<String>) -> Self {
        self.queue = Some(queue.into());
        self
    }

    /// Makes a job available after `delay`, in whole seconds, as `->delay()` does. PHP doesn't
    /// delay broadcasts, so dispatching a delayed broadcast fails.
    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }

    /// For a broadcast event, leaves out the connection with this socket ID (the `X-Socket-ID`
    /// header), as `broadcast(...)->toOthers()` does.
    pub fn to_others(mut self, socket_id: impl Into<String>) -> Self {
        self.socket = Some(socket_id.into());
        self
    }

    /// The PHP app's default database connection, which a model records unless its class names
    /// its own. [`dispatch`](Self::dispatch) takes it from the manifest.
    pub fn database_default(mut self, connection: impl Into<String>) -> Self {
        self.database_default = Some(connection.into());
        self
    }

    /// Pushes the job onto the PHP queue and returns its UUID.
    pub async fn dispatch(mut self) -> laravel::Result<String> {
        let config = laravel::resolve::<PhpQueue>().await?;
        self.database_default
            .get_or_insert_with(|| config.0.php_database_default.clone());
        let outgoing = self.outgoing(&config.0, super::uuid_v4(), crate::session::unix_now())?;
        let uuid = outgoing.uuid.clone();

        php::push_outgoing(&config.0, outgoing).await?;

        Ok(uuid)
    }

    /// `serialize()` of the job, or of the `BroadcastEvent` wrapping the event.
    pub fn command(&self) -> laravel::Result<Vec<u8>> {
        let spec = self.spec()?;

        Ok(php_serde::serialize(&self.command_value(&spec)?))
    }

    /// The payload PHP would push, encoded as PHP's `json_encode()` writes it, with the given
    /// UUID and time. For Redis, `redis_id` is the payload's `id`.
    pub fn payload(
        &self,
        uuid: &str,
        now: i64,
        target: PayloadFor,
        redis_id: &str,
    ) -> laravel::Result<String> {
        let spec = self.spec()?;
        let delay = self.effective_delay(&spec)?;
        let payload = self.database_payload(&spec, uuid, now, delay)?;

        Ok(php::json_encode(&match target {
            PayloadFor::Database => payload,
            PayloadFor::Redis => php::redis_payload(payload, redis_id),
        }))
    }

    /// The payload as Horizon's `RedisQueue` pushes it, with the given `pushedAt`.
    pub fn horizon_payload(
        &self,
        uuid: &str,
        now: i64,
        pushed_at: &str,
    ) -> laravel::Result<String> {
        let spec = self.spec()?;
        let delay = self.effective_delay(&spec)?;
        let payload = self.database_payload(&spec, uuid, now, delay)?;

        Ok(php::horizon_encode(
            php::redis_payload(payload, uuid),
            &self.horizon(&spec)?,
            pushed_at,
        ))
    }

    fn outgoing(
        &self,
        config: &PhpQueueConfig,
        uuid: String,
        now: i64,
    ) -> laravel::Result<Outgoing> {
        let spec = self.spec()?;

        // Dispatcher::dispatchToQueue() picks the connection from #[Connection], the
        // `connection` property or a queue route; Oxidize pushes to one connection only...
        if let Some(connection) = &spec.connection
            && connection != &config.php_connection
        {
            return Err(laravel::Error::msg(format!(
                "{} is queued on the PHP connection {connection:?}, but Oxidize pushes to {:?} (OXIDIZE_PHP_QUEUE_CONNECTION)",
                spec.class, config.php_connection
            )));
        }
        if spec.horizon.explicit_tags && config.horizon.is_some() {
            return Err(laravel::Error::msg(format!(
                "{} defines tags(), which Horizon calls while dispatching; Rust can't run it",
                spec.class
            )));
        }

        let delay = self.effective_delay(&spec)?;
        let queue = self
            .queue
            .clone()
            .or_else(|| spec.queue.clone())
            .unwrap_or_else(|| config.php_queue().to_owned());

        Ok(Outgoing {
            payload: self.database_payload(&spec, &uuid, now, delay)?,
            horizon: self.horizon(&spec)?,
            uuid,
            now,
            queue,
            delay,
        })
    }

    fn spec(&self) -> laravel::Result<Spec> {
        let spec: Spec = serde_json::from_str(self.spec).map_err(|error| {
            laravel::Error::msg(format!(
                "a PHP job description isn't readable ({error}); run php artisan oxidize:jobs again"
            ))
        })?;
        if spec.format != FORMAT {
            return Err(laravel::Error::msg(format!(
                "{} was generated for description format {}, and this oxidize-laravel reads {FORMAT}; run php artisan oxidize:jobs again",
                spec.class, spec.format
            )));
        }

        Ok(spec)
    }

    /// `->delay()`, else the class's own delay (`$delay` or `#[Delay]`). Zero means none.
    fn effective_delay(&self, spec: &Spec) -> laravel::Result<Option<Duration>> {
        if spec.kind == Kind::Broadcast && self.delay.is_some() {
            return Err(laravel::Error::msg(format!(
                "{} is a broadcast event, and PHP doesn't delay broadcasts",
                spec.class
            )));
        }

        Ok(self
            .delay
            .or(spec.delay.map(Duration::from_secs))
            .filter(|delay| delay.as_secs() > 0))
    }

    /// `Queue::createPayload()` for the database queue: PHP's own payload with this job's UUID,
    /// command, time and delay.
    fn database_payload(
        &self,
        spec: &Spec,
        uuid: &str,
        now: i64,
        delay: Option<Duration>,
    ) -> laravel::Result<Value> {
        let command =
            String::from_utf8(php_serde::serialize(&self.command_value(spec)?)).map_err(|_| {
                laravel::Error::msg(format!("{}'s serialized form isn't UTF-8", spec.class))
            })?;

        let mut payload = spec.payload.clone();
        let object = payload
            .as_object_mut()
            .ok_or_else(|| laravel::Error::msg("a PHP job description has no payload"))?;
        object.insert("uuid".to_owned(), Value::from(uuid));
        // Laravel 11's payload has no createdAt or delay...
        if object.contains_key("createdAt") {
            object.insert("createdAt".to_owned(), Value::from(now));
        }
        if object.contains_key("delay") {
            object.insert(
                "delay".to_owned(),
                Value::from(delay.map(|delay| delay.as_secs())),
            );
        }
        if let Some(data) = object.get_mut("data").and_then(Value::as_object_mut) {
            data.insert("command".to_owned(), Value::from(command));
        }

        Ok(payload)
    }

    /// The serialized object: the job, or `BroadcastEvent` with the event inside.
    fn command_value(&self, spec: &Spec) -> laravel::Result<PhpValue> {
        let event = self.object(spec, &spec.object, None)?;

        match (&spec.kind, &spec.wrapper) {
            (Kind::Job, _) => Ok(event),
            (Kind::Broadcast, Some(wrapper)) => self.object(spec, wrapper, Some(event)),
            (Kind::Broadcast, None) => Err(laravel::Error::msg(
                "a broadcast description has no BroadcastEvent",
            )),
        }
    }

    fn object(
        &self,
        spec: &Spec,
        object: &ObjectSpec,
        event: Option<PhpValue>,
    ) -> laravel::Result<PhpValue> {
        let mut event = event;
        let mut properties = Vec::new();

        for property in &object.properties {
            let value = if let Some(slot) = &property.slot {
                self.slot_value(spec, slot)?
            } else if property.event {
                event
                    .take()
                    .ok_or_else(|| laravel::Error::msg("a broadcast description has two events"))?
            } else if let Some(option) = &property.option {
                let value = match (option.as_str(), &self.queue, self.delay, &self.socket) {
                    ("queue", Some(queue), _, _) => {
                        Some(PhpValue::String(queue.clone().into_bytes()))
                    }
                    ("delay", _, Some(delay), _) => Some(PhpValue::Int(delay.as_secs() as i64)),
                    ("socket", _, _, Some(socket)) => {
                        Some(PhpValue::String(socket.clone().into_bytes()))
                    }
                    _ => property.value.as_deref().map(unserialize).transpose()?,
                };
                let default = property.default.as_deref().map(unserialize).transpose()?;

                // SerializesModels leaves out a property still at its default...
                match (value, default) {
                    (Some(value), Some(default)) if object.skips_defaults && value == default => {
                        continue;
                    }
                    (Some(value), _) => value,
                    (None, Some(default)) if !object.skips_defaults => default,
                    (None, _) => continue,
                }
            } else if let Some(value) = &property.value {
                unserialize(value)?
            } else {
                continue;
            };

            properties.push((PhpKey::String(property.key.clone().into_bytes()), value));
        }

        Ok(PhpValue::Object(PhpObject {
            class: object.class.clone().into_bytes(),
            properties,
        }))
    }

    fn given(&self, spec: &Spec, name: &str) -> laravel::Result<&PhpArg> {
        self.args
            .iter()
            .rev()
            .find(|(arg, _)| *arg == name)
            .map(|(_, value)| value)
            .ok_or_else(|| {
                laravel::Error::msg(format!("{} needs the argument {name:?}", spec.class))
            })
    }

    /// A constructor argument as PHP holds it in the serialized object.
    fn slot_value(&self, spec: &Spec, name: &str) -> laravel::Result<PhpValue> {
        let slot = spec
            .slots
            .iter()
            .find(|slot| slot.name == name)
            .ok_or_else(|| {
                laravel::Error::msg(format!("{} has no parameter {name:?}", spec.class))
            })?;
        let arg = self.given(spec, name)?;
        let wrong = || {
            laravel::Error::msg(format!(
                "{}'s {name:?} takes {:?}, not {arg:?}",
                spec.class, slot.kind
            ))
        };

        Ok(match (&slot.kind, arg) {
            (_, PhpArg::Null) if slot.nullable => PhpValue::Null,
            (SlotType::Int, PhpArg::Int(value)) => PhpValue::Int(*value),
            (SlotType::Float, PhpArg::Float(value)) => PhpValue::Float(*value),
            (SlotType::String, PhpArg::String(value)) => {
                PhpValue::String(value.clone().into_bytes())
            }
            (SlotType::Bool, PhpArg::Bool(value)) => PhpValue::Bool(*value),
            (SlotType::Array, PhpArg::Json(json)) => {
                let json = json.as_ref().map_err(|error| {
                    laravel::Error::msg(format!("{}'s {name:?}: {error}", spec.class))
                })?;
                match PhpValue::from_json(json) {
                    Ok(array @ PhpValue::Array(_)) => array,
                    _ => {
                        return Err(laravel::Error::msg(format!(
                            "{}'s {name:?} must be a JSON array or object",
                            spec.class
                        )));
                    }
                }
            }
            (SlotType::Enum, PhpArg::Case(case)) => {
                let enumeration = slot.enumeration.as_ref().ok_or_else(wrong)?;
                if !enumeration.cases.iter().any(|known| known == case) {
                    return Err(wrong());
                }
                PhpValue::Enum {
                    class: enumeration.class.clone().into_bytes(),
                    case: case.as_bytes().to_vec(),
                }
            }
            (SlotType::Model, PhpArg::Int(_) | PhpArg::String(_)) => {
                let model = slot.model.as_ref().ok_or_else(wrong)?;
                let id = match arg {
                    PhpArg::Int(id) if model.key == KeyType::Int => PhpValue::Int(*id),
                    PhpArg::String(id) if model.key == KeyType::String => {
                        PhpValue::String(id.clone().into_bytes())
                    }
                    _ => return Err(wrong()),
                };
                let connection = model
                    .connection
                    .clone()
                    .or_else(|| self.database_default.clone());
                model_identifier(&model.class, id, connection)
            }
            _ => return Err(wrong()),
        })
    }

    /// What Horizon's `JobPayload::prepare()` adds: the models' tags (`Tags::for()`), and
    /// whether the class or one of those tags is silenced.
    fn horizon(&self, spec: &Spec) -> laravel::Result<HorizonJob> {
        let mut tags: Vec<String> = Vec::new();
        for name in &spec.horizon.model_tags {
            let Some(model) = spec
                .slots
                .iter()
                .find(|slot| &slot.name == name)
                .and_then(|slot| slot.model.as_ref())
            else {
                continue;
            };
            let tag = match self.given(spec, name)? {
                PhpArg::Int(id) => format!("{}:{id}", model.class),
                PhpArg::String(id) => format!("{}:{id}", model.class),
                _ => continue,
            };
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        }

        let silenced = spec.horizon.silenced
            || tags
                .iter()
                .any(|tag| spec.horizon.silenced_tags.contains(tag));

        Ok(HorizonJob {
            kind: spec.horizon.kind.clone(),
            tags,
            silenced,
        })
    }
}

/// `new ModelIdentifier(get_class($model), $model->getQueueableId(), [], $connection)`, the
/// form `SerializesModels` gives a model without loaded relations. A model fetched from the
/// database records the name of its connection: its class's own, or the default.
fn model_identifier(class: &str, id: PhpValue, connection: Option<String>) -> PhpValue {
    let property = |name: &str, value: PhpValue| (PhpKey::String(name.as_bytes().to_vec()), value);

    PhpValue::Object(PhpObject {
        class: MODEL_IDENTIFIER.as_bytes().to_vec(),
        properties: vec![
            property("class", PhpValue::String(class.as_bytes().to_vec())),
            property("id", id),
            property("relations", PhpValue::Array(Vec::new())),
            property(
                "connection",
                connection.map_or(PhpValue::Null, |connection| {
                    PhpValue::String(connection.into_bytes())
                }),
            ),
            property("collectionClass", PhpValue::Null),
        ],
    })
}

fn unserialize(value: &str) -> laravel::Result<PhpValue> {
    php_serde::unserialize(value.as_bytes()).map_err(|error| {
        laravel::Error::msg(format!(
            "a PHP job description holds an unreadable value: {error}"
        ))
    })
}

/// What `Oxidize\PhpJobs::describe()` writes.
#[derive(Debug, Deserialize)]
struct Spec {
    format: u32,
    class: String,
    kind: Kind,
    slots: Vec<Slot>,
    object: ObjectSpec,
    wrapper: Option<ObjectSpec>,
    connection: Option<String>,
    queue: Option<String>,
    delay: Option<u64>,
    payload: Value,
    horizon: HorizonSpec,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Job,
    Broadcast,
}

#[derive(Debug, Deserialize)]
struct Slot {
    name: String,
    nullable: bool,
    #[serde(rename = "type")]
    kind: SlotType,
    #[serde(rename = "enum")]
    enumeration: Option<EnumSpec>,
    model: Option<ModelSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum SlotType {
    Int,
    Float,
    String,
    Bool,
    Array,
    Enum,
    Model,
}

#[derive(Debug, Deserialize)]
struct EnumSpec {
    class: String,
    cases: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ModelSpec {
    class: String,
    connection: Option<String>,
    key: KeyType,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum KeyType {
    Int,
    String,
}

#[derive(Debug, Deserialize)]
struct ObjectSpec {
    class: String,
    skips_defaults: bool,
    properties: Vec<Property>,
}

/// One serialized property: a constructor slot, an option Rust may set, the broadcast's event,
/// or a value PHP serialized.
#[derive(Debug, Deserialize)]
struct Property {
    key: String,
    slot: Option<String>,
    option: Option<String>,
    default: Option<String>,
    value: Option<String>,
    #[serde(default)]
    event: bool,
}

#[derive(Debug, Deserialize)]
struct HorizonSpec {
    #[serde(rename = "type")]
    kind: String,
    model_tags: Vec<String>,
    explicit_tags: bool,
    silenced: bool,
    silenced_tags: Vec<String>,
}
