mod doctor;
#[cfg(feature = "database")]
mod import;

#[cfg(feature = "database")]
fn database(connection: Option<&str>) -> laravel::Result<laravel::db::Connection> {
    match connection {
        Some(name) => laravel::db::connection(name),
        None => laravel::db::default_connection(),
    }
}

pub(crate) use doctor::configure;
