#![cfg(any(feature = "database-sqlite", feature = "database-mysql"))]

use std::fs;
use std::path::PathBuf;

use laravel::testing::MakesConsoleRequests;
use laravel::{Application, db};
use oxidize_laravel::OxidizeServiceProvider;

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        let mut nonce = [0; 8];
        getrandom::fill(&mut nonce).unwrap();
        let path = std::env::temp_dir().join(format!("oxidize-import-{}", hex::encode(nonce)));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn app(&self, url: &str) -> Application {
        Application::configure()
            .for_testing(&self.0)
            .with_envs([("OXIDIZE_SESSION_DRIVER", "cookie"), ("DATABASE_URL", url)])
            .with_config(|config, env| {
                config.database.add_connection(
                    "import_fixture",
                    laravel::config::database::ConnectionConfig::new(
                        env.get::<String>("DATABASE_URL").unwrap(),
                    ),
                );
            })
            .with_providers(|providers| {
                providers.add(OxidizeServiceProvider);
            })
            .create()
    }

    fn model(&self, name: &str) -> PathBuf {
        self.0.join(format!("src/models/{name}.rs"))
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

async fn load(app: &Application, fixture: &'static str) {
    app.scope(async || {
        let db = db::default_connection().unwrap();
        assert!(
            db.schema().tables().await.unwrap().is_empty(),
            "Use a fresh database for the schema fixture."
        );
        for statement in fixture
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("--"))
        {
            db.query(statement.trim_end_matches(';'))
                .statement()
                .await
                .unwrap();
        }
    })
    .await;
}

#[cfg(feature = "database-sqlite")]
#[tokio::test]
async fn imports_sqlite_and_detects_schema_drift_without_writing() {
    let dir = Project::new();
    let app = dir.app(&format!(
        "sqlite://{}/fixture.sqlite?mode=rwc",
        dir.0.display()
    ));
    load(&app, include_str!("../../../fixtures/schema/sqlite.sql")).await;

    app.command("oxidize:import --all --check")
        .await
        .assert_failed();
    assert!(!dir.model("user").exists());
    // The User of a new Laravel Rust app is the app's own, and mustn't stop the other models...
    fs::create_dir_all(dir.model("user").parent().unwrap()).unwrap();
    fs::write(dir.model("user"), "// the app's own User\n").unwrap();
    app.command("oxidize:import --all")
        .await
        .assert_successful()
        .assert_output_contains("= src/models/user.rs (yours, kept; --force replaces it)")
        .assert_error_output_contains("product_tag: skipped");
    assert_eq!(
        fs::read_to_string(dir.model("user")).unwrap(),
        "// the app's own User\n"
    );
    // ...unless it's named or forced.
    app.command("oxidize:import users").await.assert_failed();
    app.command("oxidize:import users --force")
        .await
        .assert_successful();
    app.command("oxidize:import --all --check")
        .await
        .assert_successful();

    let user = fs::read_to_string(dir.model("user")).unwrap();
    assert!(user.contains("#[derive(Authenticatable)]"));
    assert!(user.contains("#[serde(skip)]\n    pub password: PasswordHash"));
    assert!(user.contains("pub remember_token: Option<RememberToken>"));
    // IDs have the type of the User in a new Laravel Rust app, so relations to it compile...
    assert!(user.contains("pub id: u64"));
    let product = fs::read_to_string(dir.model("product")).unwrap();
    assert!(product.contains("pub category_id: u64"));
    // ...and other integers stay signed.
    assert!(product.contains("pub stock: i64"));
    assert!(product.contains("pub price: Decimal"));
    assert!(product.contains("pub compare_at_price: Option<Decimal>"));
    assert!(product.contains("pub published_at: Option<Timestamp>"));
    assert!(product.contains("// TODO: Consider a Rust enum"));
    assert!(product.contains("BelongsTo<super::category::Category>"));
    let category = fs::read_to_string(dir.model("category")).unwrap();
    assert!(category.contains("pub parent: BelongsTo<Option<Category>>"));
    let order = fs::read_to_string(dir.model("order")).unwrap();
    assert!(order.contains("#[column(\"query\")]"));
    assert!(order.contains("BelongsTo<super::product::Product>"));
    assert!(
        fs::read_to_string(dir.model("tag"))
            .unwrap()
            .contains("#[key]\n    pub slug: String")
    );

    app.scope(async || {
        db::query!("alter table products add column pinned_id integer references products")
            .statement()
            .await
            .unwrap();
        db::query!("alter table products add column barcode text")
            .statement()
            .await
            .unwrap();
        db::query!("create table jobs (id integer primary key autoincrement not null, created_at integer not null)")
            .statement()
            .await
            .unwrap();
    })
    .await;
    // PHP's jobs table keeps a Unix time there, and Laravel stamps a field with that name...
    app.command("oxidize:import jobs").await.assert_successful();
    assert!(
        fs::read_to_string(dir.model("job"))
            .unwrap()
            .contains("#[column(\"created_at\")]\n    pub created_at_field: i64")
    );
    app.command("oxidize:import products --check")
        .await
        .assert_failed()
        .assert_output_contains("~ src/models/product.rs");
    // Fortify's columns stay out of JSON, as in PHP, and `two_factor` isn't Rust's own credentials.
    // Laravel Rust 0.6 gave models methods such as `load_sum`...
    app.scope(async || {
        db::query!("create table members (id integer primary key autoincrement not null, email varchar not null, password varchar not null, two_factor_secret text, two_factor_recovery_codes text, two_factor text, load_sum integer)")
            .statement()
            .await
            .unwrap();
    })
    .await;
    app.command("oxidize:import members")
        .await
        .assert_successful();
    let member = fs::read_to_string(dir.model("member")).unwrap();
    for field in ["two_factor_secret", "two_factor_recovery_codes"] {
        assert!(member.contains(&format!("#[serde(skip)]\n    pub {field}: Option<String>")));
    }
    assert!(member.contains("#[column(\"two_factor\")]\n    pub two_factor_field: Option<String>"));
    assert!(member.contains("#[column(\"load_sum\")]\n    pub load_sum_field: Option<i64>"));

    // A stale model is reported, and doesn't stop the missing ones...
    fs::remove_file(dir.model("category")).unwrap();
    app.command("oxidize:import products categories")
        .await
        .assert_failed();
    assert_eq!(fs::read_to_string(dir.model("product")).unwrap(), product);
    assert_eq!(fs::read_to_string(dir.model("category")).unwrap(), category);
    app.command("oxidize:import products --force")
        .await
        .assert_successful();
    let regenerated = fs::read_to_string(dir.model("product")).unwrap();
    assert!(regenerated.contains("pub barcode: Option<String>"));
    assert!(regenerated.contains("pub pinned: BelongsTo<Option<Product>>"));
    app.command("oxidize:import products --check")
        .await
        .assert_successful();

    app.scope(async || {
        db::query!("drop table tags").statement().await.unwrap();
    })
    .await;
    app.command("oxidize:import --all --check")
        .await
        .assert_failed()
        .assert_output_contains("table removed or no longer importable");
    assert!(dir.model("tag").exists());
}

#[cfg(feature = "database-mysql")]
#[tokio::test]
#[ignore = "requires OXIDIZE_TEST_MYSQL_URL pointing to an empty MySQL database"]
async fn imports_the_mysql_schema_fixture() {
    let url = std::env::var("OXIDIZE_TEST_MYSQL_URL")
        .expect("point OXIDIZE_TEST_MYSQL_URL at an empty test database");
    let dir = Project::new();
    let app = dir.app(&url);
    load(&app, include_str!("../../../fixtures/schema/mysql.sql")).await;

    app.command("oxidize:import --all --connection=import_fixture")
        .await
        .assert_successful();
    app.command("oxidize:import --all --connection=import_fixture --check")
        .await
        .assert_successful();
    let product = fs::read_to_string(dir.model("product")).unwrap();
    assert!(product.contains("#[model(table = \"products\", connection = \"import_fixture\")]"));
    assert!(product.contains("pub id: u64"));
    assert!(product.contains("pub is_active: bool"));
    assert!(product.contains("pub price: Decimal"));
    assert!(product.contains("pub attributes: Option<serde_json::Value>"));
    assert!(product.contains("// TODO: Consider a Rust enum"));
    assert!(product.contains("#[column(\"type\")]"));
    assert!(product.contains("BelongsTo<super::category::Category>"));
    assert!(!dir.model("product_tag").exists());
}
