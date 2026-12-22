//! `PhpConversations` against `fixtures/ai/conversations.json`: conversations laravel/ai stored
//! while its agents ran, the messages PHP rebuilds from them, and the rows PHP writes for a turn.

#![cfg(all(feature = "ai", feature = "database-sqlite"))]

mod common;

use common::{fixture, str};
use laravel::ai::{self, Agent, AttachmentSource, ContentPart, Message, Response, Role};
use laravel::db::{self, col, values};
use laravel::prelude::*;
use oxidize_laravel::ai::PhpConversationsConfig;
use oxidize_laravel::{OxidizeServiceProvider, PhpConversations};
use serde_json::{Value, json};

const FIXTURE: &str = "ai/conversations.json";

#[ai::agent(instructions = "You help customers with their orders.")]
#[derive(Default)]
struct OrderAssistant;

fn configure(envs: &[(&str, &str)]) -> Application {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let database =
        std::env::temp_dir().join(format!("oxidize-ai-{}-{number}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&database);

    let mut variables = vec![
        (
            "DATABASE_URL".to_owned(),
            format!("sqlite://{}?mode=rwc", database.display()),
        ),
        (
            "OXIDIZE_APP_KEY".to_owned(),
            str(&fixture(FIXTURE), "/meta/keys/app_key").to_owned(),
        ),
        ("OXIDIZE_APP_NAME".to_owned(), "Laravel".to_owned()),
        ("OXIDIZE_SESSION_DRIVER".to_owned(), "cookie".to_owned()),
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
        })
        .create()
}

fn reading_app() -> Application {
    configure(&[])
}

fn writing_app() -> Application {
    configure(&[("OXIDIZE_AI_WRITES", "true")])
}

/// laravel/ai's tables on SQLite with every conversation of the fixture.
async fn seed() -> (Value, PhpConversations) {
    let fixture = fixture(FIXTURE);

    db::query!(
        "CREATE TABLE agent_conversations (id varchar not null primary key, participant_type varchar, participant_id integer, title varchar not null, created_at datetime, updated_at datetime)"
    )
    .statement()
    .await
    .unwrap();
    db::query!(
        "CREATE TABLE agent_conversation_messages (id varchar not null primary key, conversation_id varchar not null, participant_type varchar, participant_id integer, agent varchar not null, role varchar not null, content text not null, attachments text not null, steps text not null, usage text not null, meta text not null, status varchar not null, created_at datetime, updated_at datetime)"
    )
    .statement()
    .await
    .unwrap();

    for stored in fixture["conversations"].as_object().unwrap().values() {
        let row = &stored["conversation"];
        let text = |row: &Value, key: &str| row[key].as_str().unwrap().to_owned();
        db::table("agent_conversations")
            .insert(values! {
                id: text(row, "id"),
                participant_type: text(row, "participant_type"),
                participant_id: row["participant_id"].as_i64(),
                title: text(row, "title"),
                created_at: text(row, "created_at"),
                updated_at: text(row, "updated_at"),
            })
            .await
            .unwrap();
        for row in stored["rows"].as_array().unwrap() {
            db::table("agent_conversation_messages")
                .insert(values! {
                    id: text(row, "id"),
                    conversation_id: text(row, "conversation_id"),
                    participant_type: text(row, "participant_type"),
                    participant_id: row["participant_id"].as_i64(),
                    agent: text(row, "agent"),
                    role: text(row, "role"),
                    content: text(row, "content"),
                    attachments: text(row, "attachments"),
                    steps: text(row, "steps"),
                    usage: text(row, "usage"),
                    meta: text(row, "meta"),
                    status: text(row, "status"),
                    created_at: text(row, "created_at"),
                    updated_at: text(row, "updated_at"),
                })
                .await
                .unwrap();
        }
    }

    let conversations = laravel::resolve::<PhpConversations>().await.unwrap();
    (fixture, (*conversations).clone())
}

fn conversation_id(fixture: &Value, name: &str) -> String {
    str(fixture, &format!("/conversations/{name}/conversation/id")).to_owned()
}

/// A Rust message in the shape the fixture lists PHP's messages.
fn described(message: &Message) -> Value {
    let arguments = |arguments: &Value| match arguments {
        // PHP's empty array...
        Value::Object(map) if map.is_empty() => json!([]),
        arguments => arguments.clone(),
    };

    match message.role {
        Role::Tool => json!({
            "role": "tool",
            "results": message.tool_results_iter().map(|result| json!({
                "id": result.id,
                "name": result.name,
                "arguments": arguments(&result.arguments),
                "text": result.output.as_text(),
            })).collect::<Vec<_>>(),
        }),
        Role::Assistant => json!({
            "role": "assistant",
            "content": message.text(),
            "tool_calls": message.tool_calls().map(|call| json!({
                "id": call.id,
                "name": call.name,
                "arguments": arguments(&call.arguments),
                "result_id": call.result_id,
            })).collect::<Vec<_>>(),
        }),
        _ => json!({ "role": "user", "content": message.text() }),
    }
}

/// The fixture's message with only the keys [`described`] has.
fn expected(message: &Value) -> Value {
    let only = |entries: &Value, keys: &[&str]| {
        entries
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                keys.iter()
                    .map(|key| ((*key).to_owned(), entry[*key].clone()))
                    .collect::<serde_json::Map<_, _>>()
            })
            .collect::<Vec<_>>()
    };

    match str(message, "/role") {
        "tool" => {
            json!({ "role": "tool", "results": only(&message["results"], &["id", "name", "arguments", "text"]) })
        }
        "assistant" => json!({
            "role": "assistant",
            "content": message["content"],
            "tool_calls": only(&message["tool_calls"], &["id", "name", "arguments", "result_id"]),
        }),
        _ => json!({ "role": "user", "content": message["content"] }),
    }
}

#[laravel::test(app = reading_app)]
async fn rebuilds_the_messages_php_sends_to_the_model(_app: Application) {
    let (fixture, conversations) = seed().await;

    for name in ["completed", "failed"] {
        let conversation = conversations
            .find(&conversation_id(&fixture, name), 1)
            .await
            .unwrap();
        let messages: Vec<Value> = conversation
            .messages()
            .await
            .unwrap()
            .iter()
            .map(described)
            .collect();
        let php: Vec<Value> = fixture["conversations"][name]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(expected)
            .collect();

        assert_eq!(messages, php, "{name}");
    }

    // A window of rows, a row being a whole turn...
    let completed = conversations
        .find(&conversation_id(&fixture, "completed"), 1)
        .await
        .unwrap();
    let last = completed.latest_messages(1).await.unwrap();
    assert_eq!(last.len(), 3);
    assert_eq!(last[2].text(), "Shipped as well.");
}

#[laravel::test(app = reading_app)]
async fn leaves_out_calls_that_wait_for_an_approval_in_php(_app: Application) {
    let (fixture, conversations) = seed().await;
    let messages = conversations
        .find(&conversation_id(&fixture, "paused"), 1)
        .await
        .unwrap()
        .messages()
        .await
        .unwrap();

    let calls: Vec<&str> = messages
        .iter()
        .flat_map(Message::tool_calls)
        .map(|call| call.id.as_str())
        .collect();
    let results: Vec<&str> = messages
        .iter()
        .flat_map(Message::tool_results_iter)
        .map(|result| result.id.as_str())
        .collect();
    assert_eq!(calls, ["toolu_5"]);
    assert_eq!(results, calls);
}

#[laravel::test(app = reading_app)]
async fn reads_the_attachments_a_rust_agent_can_send(_app: Application) {
    let (fixture, conversations) = seed().await;
    let messages = conversations
        .find(&conversation_id(&fixture, "attachments"), 1)
        .await
        .unwrap()
        .messages()
        .await
        .unwrap();

    let attachments: Vec<_> = messages[0].attachments().cloned().collect();
    let summary: Vec<(&str, Option<&str>)> = attachments
        .iter()
        .map(|attachment| {
            (
                attachment.media_type.as_str(),
                attachment.filename.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("image/png", Some("photo.png")),
            ("image/jpeg", Some("7.jpg")),
            ("image/webp", Some("7.webp")),
            ("application/pdf", Some("terms.pdf")),
            ("application/pdf", Some("invoice.pdf")),
        ]
    );
    assert_eq!(
        attachments[1].source,
        AttachmentSource::Storage {
            disk: Some("public".to_owned()),
            path: "orders/7.jpg".to_owned()
        }
    );
}

#[laravel::test(app = reading_app)]
async fn finds_only_the_users_own_conversations(_app: Application) {
    let (fixture, conversations) = seed().await;
    let id = conversation_id(&fixture, "completed");

    for (id, user_id) in [
        (id.as_str(), 2),
        ("01a29eea-0000-7000-8000-000000000000", 1),
    ] {
        let error = conversations.find(id, user_id).await.unwrap_err();
        assert_eq!(error.status(), 404);
    }

    let latest = conversations
        .latest(1, str(&fixture, "/agent"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(latest.id(), conversation_id(&fixture, "attachments"));
    assert!(
        conversations
            .latest(2, str(&fixture, "/agent"))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        conversations
            .latest(1, "App\\Ai\\Agents\\Other")
            .await
            .unwrap()
            .is_none()
    );
}

/// The response a Rust agent would give for the fixture's first and second turns.
fn response(turn: usize) -> Response {
    let answer = |order: i64| json!({ "kind": "text", "value": format!(r#"{{"order":{order},"status":"wysłane","url":"https://shop.test/orders/7"}}"#) });
    let call = |id: &str, arguments: Value| json!({ "id": id, "name": "LookUpOrder", "arguments": arguments, "result_id": id });
    let result = |id: &str, arguments: Value, order: i64| json!({ "id": id, "name": "LookUpOrder", "arguments": arguments, "result_id": id, "output": answer(order) });
    let (texts, calls, results, cached) = if turn == 0 {
        (
            ["Sprawdzam.", "Zamówienie 7 zostało wysłane."],
            json!([call("toolu_1", json!({ "order": 7 }))]),
            json!([result("toolu_1", json!({ "order": 7 }), 7)]),
            Some(5),
        )
    } else {
        (
            ["", "Shipped as well."],
            json!([
                call("toolu_2", json!({})),
                call("toolu_3", json!({ "order": 8 }))
            ]),
            json!([
                result("toolu_2", json!({}), 7),
                result("toolu_3", json!({ "order": 8 }), 8)
            ]),
            None,
        )
    };
    let step = |number: usize, tool_calls: Value, tool_results: Value| {
        json!({
            "number": number, "provider": "anthropic", "model": "claude-sonnet-5-5", "text": texts[number],
            "tool_calls": tool_calls, "tool_results": tool_results,
            "finish_reason": "stop", "usage": { "input_tokens": 20, "output_tokens": 10 },
        })
    };

    serde_json::from_value(json!({
        "output": texts[1], "text": texts[1],
        "usage": { "input_tokens": 40 + cached.unwrap_or(0), "output_tokens": 20, "cache_read_input_tokens": cached },
        "steps": [step(0, calls, results), step(1, json!([]), json!([]))],
        "messages": [], "provider": "anthropic", "model": "claude-sonnet-5-5",
        "finish_reason": "stop", "stopped_by": "model", "invocation_id": "test",
    }))
    .unwrap()
}

#[derive(Debug, PartialEq, laravel::db::FromRow)]
struct StoredRow {
    participant_type: String,
    participant_id: i64,
    agent: String,
    role: String,
    content: String,
    attachments: String,
    steps: String,
    usage: String,
    meta: String,
    status: String,
}

#[laravel::test(app = writing_app)]
async fn stores_turns_byte_for_byte_like_php(_app: Application) {
    let (fixture, conversations) = seed().await;
    let php_rows = fixture["conversations"]["completed"]["rows"]
        .as_array()
        .unwrap();
    let agent = str(&fixture, "/agent");

    let conversation = conversations.start(1, "Orders").await.unwrap();
    for (turn, prompt) in [&php_rows[0], &php_rows[2]].into_iter().enumerate() {
        // A model takes longer than the millisecond the IDs are ordered by...
        std::thread::sleep(std::time::Duration::from_millis(2));
        conversation
            .record(
                agent,
                &Message::user(str(prompt, "/content")),
                &response(turn),
            )
            .await
            .unwrap();
    }

    let rows: Vec<StoredRow> = db::table("agent_conversation_messages")
        .filter(col("conversation_id").eq(conversation.id()))
        .order_by(col("id"))
        .get()
        .await
        .unwrap();
    assert_eq!(rows.len(), 4);
    for (row, php) in rows.iter().zip(php_rows) {
        for (column, stored) in [
            ("participant_type", &row.participant_type),
            ("agent", &row.agent),
            ("role", &row.role),
            ("content", &row.content),
            ("attachments", &row.attachments),
            ("steps", &row.steps),
            ("usage", &row.usage),
            ("meta", &row.meta),
            ("status", &row.status),
        ] {
            assert_eq!(Some(stored.as_str()), php[column].as_str(), "{column}");
        }
        assert_eq!(row.participant_id, 1);
    }

    let times: Option<String> = db::table("agent_conversations")
        .filter(col("id").eq(conversation.id()))
        .value("updated_at")
        .await
        .unwrap();
    assert_eq!(times.unwrap().len(), str(&php_rows[0], "/created_at").len());
}

#[laravel::test(app = writing_app)]
async fn stores_attachments_php_can_read(_app: Application) {
    let (fixture, conversations) = seed().await;
    let php = conversations
        .find(&conversation_id(&fixture, "attachments"), 1)
        .await
        .unwrap();
    let prompt = php.messages().await.unwrap().remove(0);

    let conversation = conversations.start(1, "Copy").await.unwrap();
    conversation
        .record("Agent", &prompt, &response(0))
        .await
        .unwrap();

    let stored: Option<String> = db::table("agent_conversation_messages")
        .filter(col("conversation_id").eq(conversation.id()))
        .filter(col("role").eq("user"))
        .value("attachments")
        .await
        .unwrap();
    let stored: Vec<Value> = serde_json::from_str(&stored.unwrap()).unwrap();
    let php: Vec<Value> = serde_json::from_str(str(
        &fixture,
        "/conversations/attachments/rows/0/attachments",
    ))
    .unwrap();
    assert_eq!(stored.len(), 5);
    for (stored, php) in stored.iter().zip(&php) {
        for key in ["type", "name", "base64", "url", "path", "disk"] {
            assert_eq!(stored[key], php[key], "{key} of {php}");
        }
    }
}

#[laravel::test(app = reading_app)]
async fn writes_need_the_opt_in(_app: Application) {
    let (fixture, conversations) = seed().await;
    let conversation = conversations
        .find(&conversation_id(&fixture, "completed"), 1)
        .await
        .unwrap();

    let error = conversations.start(1, "New").await.unwrap_err();
    assert!(error.to_string().contains("OXIDIZE_AI_WRITES"), "{error}");
    let error = conversation
        .record("Agent", &Message::user("Hi"), &response(0))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("OXIDIZE_AI_WRITES"), "{error}");
    assert_eq!(db::table("agent_conversations").count().await.unwrap(), 4);
}

#[laravel::test(app = writing_app)]
async fn a_rust_agent_continues_a_php_conversation(_app: Application) {
    let (fixture, conversations) = seed().await;
    let conversation = conversations
        .find(&conversation_id(&fixture, "completed"), 1)
        .await
        .unwrap();

    let _fake = OrderAssistant::fake().reply("It arrives tomorrow.");
    let mut messages = conversation.messages().await.unwrap();
    let prompt = Message::user("When does it arrive?");
    messages.push(prompt.clone());
    let recorded = conversation.clone();
    let response = OrderAssistant
        .with_messages(messages)
        .stream()
        .on_finish(async move |response| {
            recorded.record("App\\Assistant", &prompt, &response).await
        })
        .finish()
        .await
        .unwrap();
    // The model got the whole history, PHP's tool calls included...
    assert_eq!(response.messages.len(), 10);
    assert!(matches!(
        response.messages[2].content[0],
        ContentPart::ToolResult(_)
    ));

    let messages = conversation.messages().await.unwrap();
    assert_eq!(messages[8].text(), "When does it arrive?");
    assert_eq!(messages[9].text(), "It arrives tomorrow.");
}

#[test]
fn the_manifest_names_the_tables_and_the_users_morph_class() {
    let manifest = common::fixtures_dir().join("manifest/database.json");
    let lookup = |overrides: &'static [(&str, &str)]| {
        let manifest = manifest.display().to_string();
        move |name: &str| match name {
            "OXIDIZE_MANIFEST" => Some(manifest.clone()),
            name => overrides
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned()),
        }
    };

    let config = PhpConversationsConfig::from_lookup(lookup(&[]));
    assert_eq!(config.connection, None);
    assert_eq!(config.conversations_table, "agent_conversations");
    assert_eq!(config.messages_table, "agent_conversation_messages");
    assert_eq!(config.participant_type, "App\\Models\\User");
    assert!(!config.writes);

    let config = PhpConversationsConfig::from_lookup(lookup(&[
        ("OXIDIZE_AI_CONNECTION", "chats"),
        ("OXIDIZE_AI_PARTICIPANT_TYPE", "customer"),
        ("OXIDIZE_AI_WRITES", "true"),
    ]));
    assert_eq!(config.connection.as_deref(), Some("chats"));
    assert_eq!(config.participant_type, "customer");
    assert!(config.writes);
}
