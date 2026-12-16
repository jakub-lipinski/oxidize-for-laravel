use laravel::auth::RequestGuard;
use laravel::prelude::*;
use laravel::view::View;
use oxidize_laravel::auth::PhpLoginRequired;
use oxidize_laravel::{PhpAuth, PhpSession, to_php};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::models::{Category, Product, User};

#[laravel::query]
pub struct Filters {
    q: Option<String>,
    category: Option<u64>,
    quoted: Option<String>,
}

#[derive(Serialize)]
struct ResultRow {
    id: u64,
    sku: String,
    name: String,
    category: String,
    net_cents: u64,
    list_net_cents: u32,
    price: String,
    list_price: String,
}

#[derive(Serialize)]
struct SearchResults {
    products: Vec<ResultRow>,
    cart_count: u64,
    is_b2b: bool,
}

#[derive(Deserialize)]
struct CartItem {
    qty: u64,
}

pub async fn index(Query(filters): Query<Filters>, mut request: Request) -> laravel::Result<View> {
    let (results, buyer, session) = search(&filters, &mut request).await?;
    let categories = Category::query().order_by("name").get().await?;
    Ok(view(
        "search",
        data! {
            results,
            buyer => buyer.is_some(),
            csrf => session.csrf_token(),
            query => filters.query(),
            category => filters.category(),
            quoted => filters.quoted.as_deref() == Some("1"),
            categories,
        },
    )
    .with_header("cache-control", "private, no-store"))
}

pub async fn api(Query(filters): Query<Filters>, mut request: Request) -> laravel::Result<impl IntoResponse> {
    let (results, _, _) = search(&filters, &mut request).await?;
    Ok(Json(results).with_header("cache-control", "private, no-store"))
}

pub async fn quote(
    Params(id): Params<u64>,
    Authenticated(buyer): Authenticated<User>,
) -> laravel::Result<impl IntoResponse> {
    let product = Product::find_or_fail(id).await?;
    to_php(
        "catalog.quote",
        json!({ "user_id": buyer.id, "product_id": product.id }),
    )
    .dispatch()
    .await?;

    Ok(Redirect::to("/search?quoted=1").status(303))
}

async fn search(
    filters: &Filters,
    request: &mut Request,
) -> laravel::Result<(SearchResults, Option<User>, PhpSession)> {
    let guard = laravel::resolve::<PhpAuth<User>>().await?;
    let buyer = match guard.user(request).await {
        Ok(user) => user,
        Err(error) if error.is::<PhpLoginRequired>() => None,
        Err(error) => return Err(error),
    };
    let session = PhpSession::of(request).await?;
    let cart_count = session
        .get::<serde_json::Value>("cart.items")
        .map_err(|error| laravel::Error::msg(error.to_string()))?
        .map(|items| match items {
            serde_json::Value::Object(items) => items.into_values().collect(),
            serde_json::Value::Array(items) => items,
            _ => Vec::new(),
        })
        .unwrap_or_default()
        .into_iter()
        .filter_map(|item| serde_json::from_value::<CartItem>(item).ok())
        .fold(0_u64, |count, item| count.saturating_add(item.qty));
    let is_b2b = buyer.as_ref().is_some_and(|user| user.is_b2b);

    let query = filters.query();
    let mut products = Product::query();
    if !query.is_empty() {
        products = products.filter(Product::name.starts_with(query));
    }
    if let Some(category) = filters.category() {
        products = products.filter(Product::category_id.eq(category));
    }
    let products = products
        .with(Product::category)
        .order_by("name")
        .order_by("id")
        .limit(24)
        .get()
        .await?
        .into_iter()
        .map(|product| {
            let category = product.category.name.clone();
            let list_net = u64::from(product.net_cents);
            let net = if is_b2b { (list_net * 85 + 50) / 100 } else { list_net };
            ResultRow {
                id: product.id,
                sku: product.sku,
                name: product.name,
                category,
                net_cents: net,
                list_net_cents: product.net_cents,
                price: format!("{0}.{1:02}", net / 100, net % 100),
                list_price: format!("{0}.{1:02}", list_net / 100, list_net % 100),
            }
        })
        .collect();

    Ok((
        SearchResults {
            products,
            cart_count,
            is_b2b,
        },
        buyer,
        session,
    ))
}

impl Filters {
    fn query(&self) -> String {
        self.q
            .as_deref()
            .unwrap_or_default()
            .chars()
            .take(100)
            .collect::<String>()
            .trim()
            .to_owned()
    }

    fn category(&self) -> Option<u64> {
        self.category.filter(|id| *id != 0)
    }
}
