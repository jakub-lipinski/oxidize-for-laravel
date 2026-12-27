---
name: oxidize-ai
description: Moves an AI chat or agent from laravel/ai in the Laravel PHP app to Laravel Rust's AI SDK, with one conversation history that both apps read and continue through PhpConversations. Use when a streaming chat endpoint holds PHP-FPM workers, when porting an agent and its tools to Rust, when Rust should continue a conversation PHP stored, or when agent_conversations tables or columns clash between the apps.
---

# AI chats across both apps

A streamed answer holds a PHP-FPM worker until the model's last word. In Rust it's a small task, so the endpoint that streams is worth moving while the rest of the assistant, such as its page and history, stays in PHP.

Both apps have an AI SDK from Laravel: `laravel/ai` in PHP and `laravel::ai` in Rust. Read the framework's own docs first: the `ai-sdk` skill in the Rust app, and the Boost docs or `vendor/laravel/ai` in the PHP app.

## Who owns the tables

Both SDKs name their tables `agent_conversations` and `agent_conversation_messages`, with different columns. On the shared database PHP owns them:

- Don't add `ai::tables!` to the Rust app, and don't use Rust's `RemembersConversations`, `.for_user(..)` or `.resume(..)`. They expect Rust's columns and fail on PHP's.
- Read and write conversations through `oxidize_laravel::PhpConversations`.
- `php artisan oxidize:doctor` has an "AI conversations" area that warns about a clash.

## Moving a chat endpoint

1. In `rust/Cargo.toml`, add the `ai` feature to both `laravel-rust` and `oxidize-laravel`. `oxidize-laravel` also needs its database feature.
2. Run `php artisan oxidize:manifest` after installing `laravel/ai` or changing `config/ai.php`: the tables, connection and user type come from there.
3. Port the agent. Keep the instructions, the model and the order of tools. A tool must have the same name in both apps, because the model sees calls from either in the history: PHP's name is `name()`, or the class's base name (`SearchProducts`), and Rust's is the function name (`search_products`). Add `name()` to the PHP tool rather than renaming the calls already stored.
4. Port each tool's authorization with it. A PHP tool that checks a policy or scopes a query to `$this->user` needs the same check in Rust, from the agent's own fields. Never take the user from the model's arguments.
5. Write the handler:

```rust
use laravel::ai::{self, Agent, Message};
use laravel::auth::Authenticated;
use laravel::prelude::*;
use oxidize_laravel::PhpConversations;

/// The PHP agent's class. Both apps store the conversation under this name.
const PHP_AGENT: &str = "App\\Ai\\Agents\\ShopAssistant";

pub async fn reply(
    Authenticated(user): Authenticated<User>,
    conversations: Inject<PhpConversations>,
    Valid(input): Valid<Question>,
) -> laravel::Result<ai::Stream> {
    let conversation = match conversations.latest(user.id, PHP_AGENT).await? {
        Some(conversation) => conversation,
        None => conversations.start(user.id, &input.message).await?,
    };
    let mut messages = conversation.messages().await?;
    let prompt = Message::user(input.message);
    messages.push(prompt.clone());

    Ok(ShopAssistant { user }
        .with_messages(messages)
        .stream()
        .vercel()
        .on_finish(async move |response| conversation.record(PHP_AGENT, &prompt, &response).await))
}
```

6. Protect the route like the PHP one (see `oxidize-php-auth-and-csrf` and `oxidize-cache-and-rate-limits`):

```rust
route
    .post("/assistant", assistant::reply)
    .without_middleware::<PreventRequestForgery>()
    .middleware(PhpCsrf)
    .middleware(Authenticate::via::<PhpAuth<User>>())
    .middleware(PhpThrottle::new(20, 1));
```

7. Set `OXIDIZE_AI_WRITES=true` in the Rust app's environment. `start` and `record` fail without it; reading works.
8. Set the provider in the Rust app's environment (`AI_PROVIDER` and its API key). It isn't in the manifest. `openai-compatible` in PHP is `ollama` or a custom `OpenAiCompatible` provider in Rust.

## The API

- `find(id, user_id)`: that conversation, or a 404 when it doesn't exist or belongs to someone else. Pass the logged-in user's ID.
- `latest(user_id, php_class)`: the user's last conversation with the agent, like `continueLastConversation()`.
- `start(user_id, title)`: a new one. PHP asks the model for a title; here you pass text.
- `messages()`: the last 100 rows, as PHP would send them. `latest_messages(n)` for fewer.
- `record(php_class, &prompt, &response)`: the finished turn, in PHP's format.

## Limits

- Pass the history with `.with_messages(..)`, prompt included. `.prompt(..)` starts without it.
- `record` refuses a response that waits for a tool approval, and `messages()` leaves out pending calls. Keep agents whose tools need approval in one app.
- `on_finish` doesn't run when the client disconnects or the turn fails, so that turn isn't stored. Log failures with `.on_error(..)`. It gets only the error, while PHP keeps the steps a failed turn finished.
- A file from the request can't be stored after it ends. Put it on a storage disk with the same name in both apps and attach it from there.
- One frontend reads both streams with `.vercel()` in Rust and `->usingVercelDataProtocol()` in PHP, but a tool's `output` is text from PHP and `{ kind, value }` from Rust.

## Verify

- Test the Rust agent with `let _fake = ShopAssistant::fake().script([Reply::call(..), Reply::text(..)])`. Keep the guard in a variable: the fake ends when it drops.
- Start a conversation in PHP, ask Rust something that needs PHP's last answer, then go on in PHP. `php artisan tinker --execute 'dump((new App\Ai\Agents\ShopAssistant($u = App\Models\User::first()))->continueLastConversation($u)->messages());'` shows what PHP reads back.
- `php artisan oxidize:doctor` passes.
- A streamed answer arrives word by word through the proxy: `curl -N`. Nginx buffers PHP's stream unless the response has `X-Accel-Buffering: no`; Rust sends it.
