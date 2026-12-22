//! Writes that mustn't run twice, and timestamps as Eloquent writes them.

use laravel::time::Timestamp;

/// Runs a write in a transaction of its own, so it runs at most once.
///
/// Since Laravel Rust 0.5, a query whose connection drops runs once more on a new connection,
/// unless it's in a transaction (`docs/database.md`). If the server had
/// already committed the first attempt, an insert into PHP's `jobs` would queue the job twice.
/// In a transaction the caller gets the error instead. Inside the application's own transaction
/// this is a savepoint.
pub(crate) async fn at_most_once<T>(
    connection: Option<&str>,
    write: impl IntoFuture<Output = laravel::Result<T>>,
) -> laravel::Result<T> {
    let connection = match connection {
        Some(name) => laravel::db::connection(name)?,
        None => laravel::db::default_connection()?,
    };

    connection.transaction(async |_| write.await).await
}

/// A timestamp as Eloquent writes it: `Y-m-d H:i:s` in the app's timezone.
pub(crate) fn stored_time(time: Timestamp, timezone: &str) -> String {
    time.in_tz(timezone)
        .unwrap_or_else(|_| time.to_zoned_datetime(laravel::time::tz::TimeZone::UTC))
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string()
}
