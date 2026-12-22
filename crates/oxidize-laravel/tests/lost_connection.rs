//! Writes to the PHP app's tables when the database connection drops after the server ran them.
//! Laravel Rust 0.5 then runs a query again, which would queue a job twice.
#![cfg(feature = "database-mysql")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use laravel::{Application, db};
use oxidize_laravel::{OxidizeServiceProvider, PhpCache};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const PREPARE: u8 = 0x16;
const EXECUTE: u8 = 0x17;

/// A MySQL proxy that drops the connection once, after the server ran the first prepared
/// statement starting with `statement` and before the client sees the answer.
async fn proxy(server: String, statement: &'static str) -> (u16, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let dropped = Arc::new(AtomicBool::new(false));

    let done = Arc::clone(&dropped);
    tokio::spawn(async move {
        loop {
            let (client, _) = listener.accept().await.unwrap();
            let server = TcpStream::connect(&server).await.unwrap();
            tokio::spawn(relay(client, server, statement, Arc::clone(&done)));
        }
    });

    (port, dropped)
}

async fn relay(
    mut client: TcpStream,
    mut server: TcpStream,
    statement: &'static str,
    done: Arc<AtomicBool>,
) {
    let mut matched = false;
    let (mut from_client, mut from_server) = (vec![0; 65536], vec![0; 65536]);
    loop {
        tokio::select! {
            read = client.read(&mut from_client) => {
                let Ok(size @ 1..) = read else { return };
                let packet = &from_client[..size];
                server.write_all(packet).await.unwrap();

                // A command packet: 3 bytes of length, a sequence number, the command...
                match packet.get(4) {
                    Some(&PREPARE) => {
                        let sql = String::from_utf8_lossy(&packet[5..]).to_ascii_lowercase();
                        matched = sql.starts_with(statement);
                    }
                    Some(&EXECUTE) if matched && !done.swap(true, Ordering::SeqCst) => {
                        let _ = server.read(&mut from_server).await;
                        return;
                    }
                    _ => {}
                }
            }
            read = server.read(&mut from_server) => {
                let Ok(size @ 1..) = read else { return };
                if client.write_all(&from_server[..size]).await.is_err() {
                    return;
                }
            }
        }
    }
}

fn app(url: &str) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DATABASE_URL", url),
            ("OXIDIZE_APP_NAME", "Laravel"),
            ("OXIDIZE_SESSION_DRIVER", "cookie"),
            ("OXIDIZE_CACHE_STORE", "database"),
            ("OXIDIZE_PHP_QUEUE_CONNECTION", "database"),
        ])
        .with_providers(|providers| {
            providers.add(OxidizeServiceProvider);
        })
        .create()
}

#[tokio::test]
#[ignore = "set OXIDIZE_TEST_MYSQL_URL to an empty MySQL database"]
async fn writes_run_at_most_once_when_the_connection_drops() {
    let url = std::env::var("OXIDIZE_TEST_MYSQL_URL").expect("OXIDIZE_TEST_MYSQL_URL");
    let (credentials, address) = url.rsplit_once('@').expect("user:password@host/database");
    let (server, database) = address.split_once('/').expect("a database");
    let through = |port: u16| format!("{credentials}@127.0.0.1:{port}/{database}?sslmode=disabled");

    let direct = app(&url);
    direct
        .scope(async || {
            for sql in [
                "DROP TABLE IF EXISTS jobs, cache",
                "CREATE TABLE jobs (id bigint unsigned not null auto_increment primary key, queue varchar(255) not null, payload longtext not null, attempts tinyint unsigned not null, reserved_at int unsigned null, available_at int unsigned not null, created_at int unsigned not null)",
                "CREATE TABLE cache (`key` varchar(255) not null primary key, value mediumtext not null, expiration int not null)",
            ] {
                db::default_connection().unwrap().query(sql).statement().await.unwrap();
            }
        })
        .await;

    // A job for PHP: an error, and nothing queued twice...
    let (port, dropped) = proxy(server.to_owned(), "insert into `jobs`").await;
    app(&through(port))
        .scope(async || {
            let result = oxidize_laravel::to_php("orders.confirm", json!({ "id": 1 }))
                .dispatch()
                .await;
            assert!(dropped.load(Ordering::SeqCst), "the connection was dropped");
            assert!(result.is_err());

            // The next dispatch gets a new connection...
            oxidize_laravel::to_php("orders.confirm", json!({ "id": 2 }))
                .dispatch()
                .await
                .unwrap();
        })
        .await;

    // A counter: an error, and not counted twice...
    let (port, dropped) = proxy(server.to_owned(), "update `cache`").await;
    app(&through(port))
        .scope(async || {
            let cache = laravel::resolve::<PhpCache>().await.unwrap();
            let store = cache.default_store().unwrap();
            store
                .put("hits", &5, Duration::from_secs(60))
                .await
                .unwrap();
            assert!(store.increment("hits", 1).await.is_err());
            assert!(dropped.load(Ordering::SeqCst), "the connection was dropped");
            assert_eq!(store.get::<i64>("hits").await.unwrap(), Some(5));
            assert_eq!(store.increment("hits", 1).await.unwrap(), Some(6));
        })
        .await;

    direct
        .scope(async || {
            let jobs = db::table("jobs").count().await.unwrap();
            assert_eq!(jobs, 1, "only the second dispatch is queued");
        })
        .await;
}
