use laravel::ai::{self, Agent, Tools};
use serde_json::{Value, json};

use crate::models::{Product, User};

/// Answers questions about the catalog. `App\Ai\Agents\ShopAssistant` is the same agent in PHP.
pub struct ShopAssistant {
    pub buyer: User,
}

impl ShopAssistant {
    /// The PHP agent's class name, under which both apps store the conversation.
    pub const PHP_CLASS: &str = "App\\Ai\\Agents\\ShopAssistant";
}

#[ai::agent]
impl Agent for ShopAssistant {
    fn instructions(&self) -> String {
        "You help customers of a workshop supplies shop. Search the catalog before you name a product or a price. Prices are net, in euros.".into()
    }

    fn tools(&self) -> Tools<Self> {
        ai::tools![search_products]
    }
}

/// Search the catalog by the start of a product name.
#[ai::tool]
async fn search_products(
    assistant: &ShopAssistant,
    /// The start of the product name, such as Bolt.
    query: String,
) -> laravel::Result<Value> {
    let products: Vec<Value> = Product::query()
        .filter(Product::name.starts_with(query))
        .with(Product::category)
        .order_by("name")
        .limit(5)
        .get()
        .await?
        .into_iter()
        .map(|product| {
            let net = product.net_cents_for(Some(&assistant.buyer));
            json!({
                "name": product.name,
                "category": product.category.name,
                "price": format!("{0}.{1:02}", net / 100, net % 100),
            })
        })
        .collect();

    Ok(json!({ "products": products }))
}
