//! Conversations shared with PHP's `laravel/ai` package.
//!
//! Laravel's AI SDKs for PHP and Rust both store conversations in `agent_conversations` and
//! `agent_conversation_messages`, but with different columns, so on a shared database neither
//! can use the other's tables. [`PhpConversations`] reads PHP's tables and turns the rows into
//! [`Message`]s for a Rust agent, so a chat that started in PHP goes on in Rust. With
//! `OXIDIZE_AI_WRITES=true` it also stores Rust's turns the way PHP does, and PHP can go on from
//! there.
//!
//! ```ignore
//! use laravel::ai::{self, Agent, Message};
//! use oxidize_laravel::PhpConversations;
//!
//! pub async fn reply(
//!     Authenticated(user): Authenticated<User>,
//!     Params(id): Params<String>,
//!     conversations: Resolve<PhpConversations>,
//!     input: Reply,
//! ) -> laravel::Result<ai::Stream> {
//!     // A 404 when the conversation doesn't exist or belongs to someone else.
//!     let conversation = conversations.find(&id, user.id).await?;
//!     let mut messages = conversation.messages().await?;
//!     let prompt = Message::user(input.message);
//!     messages.push(prompt.clone());
//!
//!     Ok(ShopAssistant
//!         .with_messages(messages)
//!         .stream()
//!         .on_finish(async move |response| {
//!             conversation
//!                 .record("App\\Ai\\Agents\\ShopAssistant", &prompt, &response)
//!                 .await
//!         }))
//! }
//! ```
//!
//! The formats come from `Laravel\Ai\Storage\DatabaseConversationStore` (laravel/ai 1.7) and are
//! checked against `fixtures/ai/conversations.json`.
//!
//! What differs from PHP:
//!
//! - Tool approvals stay in the framework that asked for them. [`PhpConversation::messages`]
//!   leaves out calls that still wait for one, and [`PhpConversation::record`] refuses a response
//!   that does.
//! - A turn that fails, or whose client disconnects, isn't stored. PHP stores the steps a failed
//!   turn completed.
//! - Attachments PHP refers to by a provider's file ID or an S3 location are left out, with a
//!   warning in the log. Those on a storage disk need a disk with the same name in the Rust app.

use std::sync::Arc;

use laravel::ai::{
    Attachment, AttachmentSource, Message, Response, Step, ToolCall, ToolOutput, ToolResult, Usage,
};
use laravel::config::Env;
use laravel::db::{col, values};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::env::{Vars, php_truthy};
use crate::manifest::Manifest;

/// `RemembersConversations::maxConversationMessages()`: how many rows a turn starts from.
const MAX_MESSAGES: u64 = 100;

/// Where PHP keeps its conversations, and whether Rust may add to them.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct PhpConversationsConfig {
    /// `config('ai.conversations.connection')`, or the default connection.
    /// `OXIDIZE_AI_CONNECTION` overrides it.
    pub connection: Option<String>,
    /// `config('ai.conversations.tables.conversations')`.
    pub conversations_table: String,
    /// `config('ai.conversations.tables.messages')`.
    pub messages_table: String,
    /// The morph class of the user model, which rows hold in `participant_type`.
    /// `OXIDIZE_AI_PARTICIPANT_TYPE` overrides it.
    pub participant_type: String,
    /// `config('app.timezone')`, in which PHP writes `created_at` and `updated_at`.
    pub timezone: String,
    /// `OXIDIZE_AI_WRITES=true`: allow [`PhpConversations::start`] and
    /// [`PhpConversation::record`].
    pub writes: bool,
}

impl PhpConversationsConfig {
    pub fn from_env(env: &Env) -> Self {
        Self::from_lookup(|name| env.get::<String>(name))
    }

    /// From the manifest when there is one, or else from laravel/ai's defaults and `OXIDIZE_*`
    /// variables.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let vars = Vars(&lookup);
        let manifest = Manifest::locate(&lookup).ok().flatten();
        let timezone = manifest.as_ref().map_or_else(
            || "UTC".to_owned(),
            |manifest| manifest.app.timezone.clone(),
        );
        let ai = manifest.and_then(|manifest| manifest.ai);

        Self {
            connection: vars
                .oxidize_only("AI_CONNECTION")
                .filter(|connection| !connection.is_empty())
                .or_else(|| ai.as_ref().and_then(|ai| ai.connection.clone())),
            conversations_table: ai.as_ref().map_or_else(
                || "agent_conversations".to_owned(),
                |ai| ai.conversations_table.clone(),
            ),
            messages_table: ai.as_ref().map_or_else(
                || "agent_conversation_messages".to_owned(),
                |ai| ai.messages_table.clone(),
            ),
            participant_type: vars
                .oxidize_only("AI_PARTICIPANT_TYPE")
                .or_else(|| ai.and_then(|ai| ai.participant_type))
                .unwrap_or_else(|| "App\\Models\\User".to_owned()),
            timezone,
            writes: vars
                .oxidize_only("AI_WRITES")
                .is_some_and(|value| php_truthy(&value)),
        }
    }
}

/// The conversations PHP's `laravel/ai` stores. Registered by
/// [`OxidizeServiceProvider`](crate::OxidizeServiceProvider); take it as `Resolve<PhpConversations>`.
#[derive(Debug, Clone)]
pub struct PhpConversations {
    config: Arc<PhpConversationsConfig>,
}

impl PhpConversations {
    pub fn new(config: PhpConversationsConfig) -> Self {
        Self {
            config: Arc::new(config),
        }
    }

    /// The user's conversation with this ID, or a `404` when there is none or it belongs to
    /// someone else (`DatabaseConversationStore::conversationBelongsTo()`).
    ///
    /// `user_id` must come from the logged-in user, never from the request.
    pub async fn find(&self, id: &str, user_id: impl ToString) -> laravel::Result<PhpConversation> {
        let user_id = user_id.to_string();
        let stored: Option<String> = self
            .table(&self.config.conversations_table)
            .filter(col("id").eq(id))
            .filter(col("participant_type").eq(self.config.participant_type.as_str()))
            .filter(owned_by(&user_id))
            .value("id")
            .await?;

        stored
            .map(|id| self.conversation(id, user_id))
            .ok_or_else(|| laravel::abort_with(404, "Conversation not found."))
    }

    /// The user's most recent conversation with a PHP agent, by its class name, as PHP's
    /// `continueLastConversation()` finds it.
    pub async fn latest(
        &self,
        user_id: impl ToString,
        agent: &str,
    ) -> laravel::Result<Option<PhpConversation>> {
        let user_id = user_id.to_string();
        let id: Option<String> = self
            .table(&self.config.messages_table)
            .filter(col("participant_type").eq(self.config.participant_type.as_str()))
            .filter(owned_by(&user_id))
            .filter(col("agent").eq(agent))
            .order_by(col("id").desc())
            .value("conversation_id")
            .await?;

        Ok(id.map(|id| self.conversation(id, user_id)))
    }

    /// Starts a conversation for the user. PHP has the model write the title; here it's the
    /// given text, such as the first prompt, cut to 100 characters. Needs
    /// `OXIDIZE_AI_WRITES=true`.
    pub async fn start(
        &self,
        user_id: impl ToString,
        title: &str,
    ) -> laravel::Result<PhpConversation> {
        use laravel::prelude::Str;

        self.ensure_writes()?;
        let user_id = user_id.to_string();
        let id = laravel::str::uuid7().to_string();
        let now = self.now();

        let insert = self
            .table(&self.config.conversations_table)
            .insert(values! {
                id: id.as_str(),
                participant_type: self.config.participant_type.as_str(),
                participant_id: key(&user_id),
                title: title.squish().limit(100),
                created_at: now.as_str(),
                updated_at: now.as_str(),
            });
        crate::db::at_most_once(self.config.connection.as_deref(), insert).await?;

        Ok(self.conversation(id, user_id))
    }

    fn conversation(&self, id: String, user_id: String) -> PhpConversation {
        PhpConversation {
            conversations: self.clone(),
            id,
            user_id,
        }
    }

    fn table(&self, table: &str) -> laravel::db::Builder {
        let query = laravel::db::table(table.to_owned());
        match &self.config.connection {
            Some(connection) => query.connection(connection.clone()),
            None => query,
        }
    }

    fn now(&self) -> String {
        crate::db::stored_time(laravel::now().timestamp(), &self.config.timezone)
    }

    fn ensure_writes(&self) -> laravel::Result<()> {
        if self.config.writes {
            return Ok(());
        }

        Err(laravel::Error::msg(
            "Oxidize only reads PHP's conversations; set OXIDIZE_AI_WRITES=true to let the Rust app add to them",
        ))
    }
}

/// `participant_id` is an unsigned integer in laravel/ai's migration, and text in an app that
/// changed it for UUIDs.
fn key(id: &str) -> laravel::db::Value<'static> {
    match id.parse::<i64>() {
        Ok(id) => id.into(),
        Err(_) => id.to_owned().into(),
    }
}

fn owned_by(user_id: &str) -> laravel::db::Condition {
    col("participant_id").eq(key(user_id))
}

/// One user's conversation, from [`PhpConversations`].
#[derive(Debug, Clone)]
pub struct PhpConversation {
    conversations: PhpConversations,
    id: String,
    user_id: String,
}

impl PhpConversation {
    /// The conversation's UUID, the same in both apps.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The last 100 stored messages as PHP's agent would send them to the model
    /// (`DatabaseConversationStore::getLatestConversationMessages()`), for
    /// `Agent::with_messages()` or `PendingPrompt::messages()`.
    pub async fn messages(&self) -> laravel::Result<Vec<Message>> {
        self.latest_messages(MAX_MESSAGES).await
    }

    /// [`messages`](Self::messages) from the last `limit` rows. A row is a prompt, or a whole
    /// answer with its tool calls.
    pub async fn latest_messages(&self, limit: u64) -> laravel::Result<Vec<Message>> {
        let mut rows: Vec<Row> = self
            .conversations
            .table(&self.conversations.config.messages_table)
            .select(["role", "content", "attachments", "steps", "status"])
            .filter(col("conversation_id").eq(self.id.as_str()))
            .order_by(col("id").desc())
            .limit(limit)
            .get()
            .await?;
        rows.reverse();

        let mut messages = Vec::new();
        for row in rows {
            row.append_to(&mut messages)?;
        }
        Ok(messages)
    }

    /// Stores a turn the Rust agent answered: the prompt and the response, as two rows like
    /// PHP's `storeUserMessage()` and `storeAssistantMessage()`. `agent` is the PHP agent's
    /// class name, which PHP looks for in `continueLastConversation()`. Needs
    /// `OXIDIZE_AI_WRITES=true`.
    pub async fn record<T: 'static>(
        &self,
        agent: &str,
        prompt: &Message,
        response: &Response<T>,
    ) -> laravel::Result<()> {
        self.conversations.ensure_writes()?;
        if response.is_awaiting_approval() {
            return Err(laravel::Error::msg(
                "the response waits for a tool approval, which PHP can't resume; Oxidize stores only finished turns",
            ));
        }

        let attachments: Vec<Value> = prompt
            .attachments()
            .map(stored_attachment)
            .collect::<laravel::Result<_>>()?;
        let steps = stored_steps(response);
        let is_text = std::any::TypeId::of::<T>() == std::any::TypeId::of::<String>();
        let content = if is_text {
            joined_text(&steps)
        } else {
            response.text.clone()
        };

        let config = &self.conversations.config;
        let connection = match &config.connection {
            Some(name) => laravel::db::connection(name)?,
            None => laravel::db::default_connection()?,
        };
        let now = self.conversations.now();
        // PHP orders a conversation by these IDs. Two from the same millisecond sort at random
        // (`laravel::str::uuid7`)...
        let mut ids = [laravel::str::uuid7(), laravel::str::uuid7()];
        ids.sort();
        let [prompt_id, answer_id] = ids.map(|id| id.to_string());
        let insert =
            |id: &str, role: &str, content: String, attachments: String, turn: [String; 3]| {
                let [steps, usage, meta] = turn;
                self.conversations
                    .table(&config.messages_table)
                    .insert(values! {
                        id: id,
                        conversation_id: self.id.as_str(),
                        participant_type: config.participant_type.as_str(),
                        participant_id: key(&self.user_id),
                        agent: agent,
                        role: role,
                        content: content,
                        attachments: attachments,
                        steps: steps,
                        usage: usage,
                        meta: meta,
                        status: "completed",
                        created_at: now.as_str(),
                        updated_at: now.as_str(),
                    })
            };
        let empty = || "[]".to_owned();

        connection
            .transaction(async |_| {
                let attachments = serde_json::to_string(&attachments)?;
                insert(
                    &prompt_id,
                    "user",
                    prompt.text(),
                    attachments,
                    [empty(), empty(), empty()],
                )
                .await?;

                let turn = [
                    serde_json::to_string(&steps)?,
                    stored_usage(&response.usage).to_string(),
                    stored_meta(response).to_string(),
                ];
                insert(&answer_id, "assistant", content.clone(), empty(), turn).await?;

                self.conversations
                    .table(&config.conversations_table)
                    .filter(col("id").eq(self.id.as_str()))
                    .update(values! { updated_at: now.as_str() })
                    .await
            })
            .await?;

        Ok(())
    }
}

#[derive(laravel::db::FromRow)]
struct Row {
    role: String,
    content: String,
    attachments: String,
    steps: String,
    status: String,
}

/// An entry of the `steps` column: one round trip to the model.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct StoredStep {
    content: String,
    tool_calls: Vec<Map<String, Value>>,
    reasoning: String,
    replay_blocks: Vec<Value>,
    provider_tool_calls: Vec<Value>,
}

impl Row {
    /// `userMessageFrom()` and `assistantTurnFrom()`.
    fn append_to(self, messages: &mut Vec<Message>) -> laravel::Result<()> {
        if self.role == "user" {
            let attachments: Vec<Value> = serde_json::from_str(&self.attachments)?;
            messages.push(Message::user_with_attachments(
                self.content,
                attachments.iter().filter_map(attachment).collect(),
            ));
            return Ok(());
        }

        let steps: Vec<StoredStep> = serde_json::from_str(&self.steps)?;
        for step in steps {
            let mut calls = Vec::new();
            let mut results = Vec::new();
            for stored in &step.tool_calls {
                // PendingApproval::isAnswered(): a call without a result was never answered. A
                // failed turn may still have run it, and PHP tells the model so...
                let output = match stored.get("result") {
                    Some(Value::String(text)) => ToolOutput::Text(text.clone()),
                    Some(result) => ToolOutput::Json(result.clone()),
                    None if self.status == "failed" => ToolOutput::text(INTERRUPTED),
                    None => continue,
                };
                let call = tool_call(stored);
                results.push(ToolResult {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                    output,
                    result_id: call.result_id.clone(),
                    failed: flag(stored, "failed"),
                    denied: flag(stored, "denied"),
                });
                calls.push(call);
            }

            if !step.content.is_empty() || !calls.is_empty() {
                messages.push(Message::assistant_step(
                    step.content,
                    String::new(),
                    calls,
                    Vec::new(),
                    None,
                ));
            }
            if !results.is_empty() {
                messages.push(Message::tool_results(results));
            }
        }

        Ok(())
    }
}

/// `DatabaseConversationStore::interruptedResultFor()`.
const INTERRUPTED: &str =
    "This tool call was interrupted before a result was recorded, so it may or may not have run.";

fn tool_call(stored: &Map<String, Value>) -> ToolCall {
    let text = |key: &str| stored.get(key).and_then(Value::as_str).map(str::to_owned);

    ToolCall {
        id: text("id").unwrap_or_default(),
        name: text("name").unwrap_or_default(),
        // PHP writes a call without arguments as an empty list; providers want an object...
        arguments: match stored.get("arguments") {
            Some(Value::Object(arguments)) => Value::Object(arguments.clone()),
            _ => json!({}),
        },
        result_id: text("result_id"),
    }
}

fn flag(stored: &Map<String, Value>, key: &str) -> bool {
    stored.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// `Laravel\Ai\Files\File::fromArray()`, for the files a Rust agent can send.
fn attachment(stored: &Value) -> Option<Attachment> {
    let text = |key: &str| stored.get(key).and_then(Value::as_str);
    let (location, kind) = text("type").unwrap_or_default().split_once('-')?;

    let attachment = match location {
        "base64" => Attachment {
            media_type: String::new(),
            filename: None,
            source: AttachmentSource::Base64 {
                data: text("base64")?.to_owned(),
            },
        },
        "remote" => {
            // The type comes from the URL's extension when PHP stored none...
            let path = text("url")?.split(['?', '#']).next().unwrap_or_default();
            Attachment::from_url(text("url")?, Attachment::from_path(path).media_type)
        }
        "local" => Attachment::from_path(text("path")?),
        "stored" => match text("disk") {
            Some(disk) => Attachment::from_storage_disk(disk, text("path")?),
            None => Attachment::from_storage(text("path")?),
        },
        _ => {
            tracing::warn!(
                r#type = text("type"),
                "Left out an attachment of a PHP conversation that a Rust agent can't send"
            );
            return None;
        }
    };

    let attachment = match text("mime") {
        Some(mime) => attachment.content_type(mime),
        None if attachment.media_type.is_empty()
            || attachment.media_type == "application/octet-stream" =>
        {
            attachment.content_type(match kind {
                "image" => "image/png",
                "audio" => "audio/mpeg",
                "video" => "video/mp4",
                _ => "application/pdf",
            })
        }
        None => attachment,
    };
    Some(match text("name") {
        Some(name) => attachment.name(name),
        None => attachment,
    })
}

/// The attachment as PHP's `File` classes serialize it (`toArray()`).
fn stored_attachment(attachment: &Attachment) -> laravel::Result<Value> {
    let kind = ["image", "audio", "video"]
        .into_iter()
        .find(|kind| attachment.media_type.starts_with(&format!("{kind}/")))
        .unwrap_or("document");
    let name = &attachment.filename;
    let mime = &attachment.media_type;

    Ok(match &attachment.source {
        AttachmentSource::Base64 { data } => {
            json!({ "type": format!("base64-{kind}"), "name": name, "base64": data, "mime": mime })
        }
        AttachmentSource::Url { url } => {
            json!({ "type": format!("remote-{kind}"), "name": name, "url": url, "mime": mime })
        }
        AttachmentSource::Path { path } => {
            json!({ "type": format!("local-{kind}"), "name": name, "path": path, "mime": mime })
        }
        AttachmentSource::Storage { disk, path } => {
            json!({ "type": format!("stored-{kind}"), "name": name, "path": path, "disk": disk })
        }
        AttachmentSource::Upload { .. } => {
            return Err(laravel::Error::msg(
                "an uploaded file is gone after the request; store it on a disk and attach it from there",
            ));
        }
    })
}

/// `stepsFor()`: the response's steps, or one made of its text.
fn stored_steps<T>(response: &Response<T>) -> Vec<StoredStep> {
    if response.steps.is_empty() {
        return vec![StoredStep {
            content: response.text.clone(),
            reasoning: response.reasoning.clone(),
            ..StoredStep::default()
        }];
    }

    response
        .steps
        .iter()
        .map(|step| StoredStep {
            content: step.text.clone(),
            tool_calls: step
                .tool_calls
                .iter()
                .map(|call| stored_tool_call(call, step))
                .collect(),
            reasoning: step.reasoning.clone(),
            ..StoredStep::default()
        })
        .collect()
}

/// `toolCallsFor()`: the call with its result.
fn stored_tool_call(call: &ToolCall, step: &Step) -> Map<String, Value> {
    let result = step.tool_results.iter().find(|result| result.id == call.id);
    let arguments = result.map_or(&call.arguments, |result| &result.arguments);

    let mut stored = Map::new();
    stored.insert("id".to_owned(), json!(call.id));
    stored.insert("name".to_owned(), json!(call.name));
    stored.insert(
        "arguments".to_owned(),
        match arguments {
            // json_encode() of PHP's empty array...
            Value::Object(arguments) if arguments.is_empty() => json!([]),
            arguments => arguments.clone(),
        },
    );
    stored.insert("result_id".to_owned(), json!(call.result_id));
    if let Some(result) = result {
        stored.insert(
            "result".to_owned(),
            match &result.output {
                ToolOutput::Json(value) => value.clone(),
                output => json!(output.as_text()),
            },
        );
        if result.denied {
            stored.insert("denied".to_owned(), json!(true));
        }
        if result.failed {
            stored.insert("failed".to_owned(), json!(true));
        }
    }
    stored
}

/// `contentFor()` and `TextDelta::join()`: a new paragraph after each step that ran tools.
fn joined_text(steps: &[StoredStep]) -> String {
    let mut paragraphs = vec![String::new()];
    let mut after_tools = false;
    for step in steps {
        if after_tools {
            paragraphs.push(String::new());
        }
        if let Some(paragraph) = paragraphs.last_mut() {
            paragraph.push_str(&step.content);
        }
        after_tools = !step.tool_calls.is_empty();
    }
    paragraphs.retain(|paragraph| !paragraph.trim().is_empty());

    paragraphs.join("\n\n")
}

/// `TextUsage::toArray()`.
fn stored_usage(usage: &Usage) -> Value {
    json!({
        "input_tokens": usage.input_tokens,
        "output_tokens": usage.output_tokens,
        "cache_read_input_tokens": usage.cache_read_input_tokens,
        "cache_write_input_tokens": usage.cache_write_input_tokens,
        "reasoning_tokens": usage.reasoning_tokens,
    })
}

/// `Meta::toArray()`, with `UrlCitation::toArray()`.
fn stored_meta<T>(response: &Response<T>) -> Value {
    let citations: Vec<Value> = response
        .citations
        .iter()
        .map(|citation| {
            json!({ "url": citation.url, "title": citation.title, "start_index": null, "end_index": null })
        })
        .collect();

    json!({ "provider": response.provider, "model": response.model, "citations": citations })
}
