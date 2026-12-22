//! `php artisan oxidize:lang`: the files it writes, read by Laravel Rust, show what PHP's
//! `__()` and `trans_choice()` show (`fixtures/lang.json`).

mod common;

use std::fs;

use laravel::{Application, lang};
use oxidize_laravel::OxidizeServiceProvider;

use common::{fixture, str};

#[tokio::test]
async fn shows_the_same_text_as_php_for_every_count() {
    let fixture = fixture("lang.json");
    let root = std::env::temp_dir().join(format!("oxidize-lang-{}", std::process::id()));
    fs::create_dir_all(root.join("lang")).unwrap();
    for (locale, lines) in fixture["rust"].as_object().unwrap() {
        fs::write(root.join(format!("lang/{locale}.json")), lines.to_string()).unwrap();
    }

    let app = Application::configure()
        .for_testing(&root)
        .with_envs([
            ("OXIDIZE_SESSION_DRIVER", "cookie"),
            ("OXIDIZE_APP_NAME", "Laravel"),
        ])
        .with_providers(|providers| {
            providers.add(OxidizeServiceProvider);
        })
        .create();

    app.scope(async || {
        for case in fixture["plurals"].as_array().unwrap() {
            let locale = str(case, "/locale");
            lang::set_locale(locale);
            let plural = str(case, "/rust_text");
            let singular = plural.trim_end_matches('s');

            let counts = case["counts"].as_array().unwrap();
            for (count, text) in counts.iter().zip(case["texts"].as_array().unwrap()) {
                assert_eq!(
                    lang::choice!(count, singular, plural),
                    text.as_str().unwrap(),
                    "{count} in {locale}"
                );
            }
        }

        lang::set_locale("pl");
        assert_eq!(
            lang::get!("Welcome back, :name!", name = "Ada"),
            "Witaj ponownie, Ada!"
        );
        assert_eq!(lang::get!("Hello, :Name!", name = "ada"), "Cześć, Ada!");
        assert_eq!(lang::get!("Log in | Shop"), "Logowanie | Sklep");
    })
    .await;

    fs::remove_dir_all(root).unwrap();
}
