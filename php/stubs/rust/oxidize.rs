//! Routes added by `php artisan oxidize:install`. They show that this app shares the PHP app's
//! domain and session, and are safe to remove once you have routes of your own.

use laravel::auth::RequestGuard;
use laravel::container::Inject;
use laravel::http::{Json, Request};
use oxidize_laravel::PhpAuth;
use serde_json::{Value, json};

use crate::models::User;

/// GET /oxidize/health
pub async fn health() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "runtime": "rust",
        "oxidize": oxidize_laravel::VERSION,
    }))
}

/// GET /oxidize/whoami: the user logged in to the PHP app, or null for a guest.
pub async fn whoami(auth: Inject<PhpAuth<User>>, mut request: Request) -> laravel::Result<Json<Value>> {
    let user = auth
        .user(&mut request)
        .await?
        .map(|user| json!({ "id": user.id, "name": user.name }));

    Ok(Json(json!({
        "runtime": "rust",
        "user": user,
        "session": "shared",
    })))
}
