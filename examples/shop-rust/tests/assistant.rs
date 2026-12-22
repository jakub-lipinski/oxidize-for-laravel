use app::ai::ShopAssistant;
use app::models::User;
use laravel::ai::{Agent, Reply};
use laravel::db::{self, values};
use laravel::testing::prelude::*;

#[laravel::test]
async fn the_assistant_searches_the_catalog_with_the_customers_prices(_app: Application) {
    // The catalog's schema belongs to the PHP app...
    db::query!("CREATE TABLE categories (id integer primary key, name varchar not null)")
        .statement()
        .await
        .unwrap();
    db::query!("CREATE TABLE products (id integer primary key, category_id integer not null references categories (id), sku varchar not null, name varchar not null, net_cents integer not null)")
        .statement()
        .await
        .unwrap();
    db::table("categories")
        .insert(values! { id: 1, name: "Fasteners" })
        .await
        .unwrap();
    db::table("products")
        .insert(values! { id: 1, category_id: 1, sku: "BOLT-1", name: "Bolt 1", net_cents: 1137 })
        .await
        .unwrap();
    let mut buyer = User::factory().create().await.unwrap();
    buyer.is_b2b = true;
    let _fake = ShopAssistant::fake().script([
        Reply::call("search_products", json!({ "query": "Bolt" })),
        Reply::text("Bolt 1 costs €9.66."),
    ]);

    let response = ShopAssistant { buyer }.prompt("Do you have bolts?").await.unwrap();

    assert_eq!(response.text, "Bolt 1 costs €9.66.");
    let result = &response.steps[0].tool_results[0];
    assert_eq!(
        result.output.as_text(),
        json!({ "products": [{ "name": "Bolt 1", "category": "Fasteners", "price": "9.66" }] }).to_string()
    );
}
