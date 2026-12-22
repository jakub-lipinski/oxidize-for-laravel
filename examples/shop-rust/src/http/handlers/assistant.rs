use laravel::ai::{self, Agent, Message};
use laravel::auth::Authenticated;
use laravel::prelude::*;
use oxidize_laravel::PhpConversations;

use crate::ai::ShopAssistant;
use crate::models::User;

#[laravel::input]
#[validate(authenticated)]
pub struct Question {
    #[validate(required, max_length(1000))]
    message: String,
    #[serde(default)]
    fresh: bool,
}

/// `POST /assistant/rust`: goes on with the customer's last conversation, whichever app answered
/// in it, and stores the turn where PHP finds it.
pub async fn reply(
    Authenticated(buyer): Authenticated<User>,
    conversations: Inject<PhpConversations>,
    Valid(input): Valid<Question>,
) -> laravel::Result<ai::Stream> {
    let latest = if input.fresh {
        None
    } else {
        conversations.latest(buyer.id, ShopAssistant::PHP_CLASS).await?
    };
    let mut messages = match &latest {
        Some(conversation) => conversation.messages().await?,
        None => Vec::new(),
    };
    let prompt = Message::user(input.message);
    messages.push(prompt.clone());

    let buyer_id = buyer.id;
    Ok(ShopAssistant { buyer }
        .with_messages(messages)
        .stream()
        .vercel()
        .on_finish(async move |response| {
            let conversation = match latest {
                Some(conversation) => conversation,
                None => conversations.start(buyer_id, &prompt.text()).await?,
            };

            conversation.record(ShopAssistant::PHP_CLASS, &prompt, &response).await
        }))
}
