# Coding assistants

Oxidize ships a guideline and nine [Agent Skills](https://agentskills.io) for coding assistants such as Claude Code, Codex, Cursor and OpenCode. They tell an assistant which app owns what, which Oxidize API to use for a task, and which commands check the result, so it doesn't guess from Laravel PHP habits or invent a wire format.

## Skills

| Skill | Use it for |
| --- | --- |
| `oxidize-moving-routes-to-rust` | Porting a route from PHP to Rust step by step, comparing both answers with `oxidize.shadow`, and moving it back. |
| `oxidize-php-auth-and-csrf` | `PhpAuth`, Sanctum tokens with `PhpSanctum`, guest redirects to the PHP login, optional users, and `PhpCsrf` on routes PHP forms post to. |
| `oxidize-cache-and-rate-limits` | Reading and writing the PHP cache with `PhpCache`, and limits shared with PHP through `PhpThrottle`. |
| `oxidize-php-sessions` | Reading the PHP session with `PhpSession`, opt-in writes and their race, and missing session values. |
| `oxidize-queue-bridge` | `to_php()`, `Oxidize::handle()`, `Oxidize::toRust()`, `from_php()` and the `oxidize:jobs` builders for existing PHP jobs and broadcast events, with workers, retries and failures. |
| `oxidize-ai` | Moving an AI chat from `laravel/ai` to Rust, with one conversation history through `PhpConversations`. |
| `oxidize-shared-database` | Schema ownership, `oxidize:import`, schema changes across both apps, and writes from Rust. |
| `oxidize-dev-and-deploy` | `oxidize:dev`, `oxidize:deploy` with Supervisor and systemd, proxy rules from `oxidize:proxy`, the deploy order and Laravel Cloud. |
| `oxidize-troubleshooting` | `oxidize:doctor`, the signed probe, logs, and a table of symptoms with their causes. |

The guideline is a short section that's always in the assistant's context: the two apps, schema and session ownership, the manifest, the shared `APP_KEY`, and when to load the skills.

## In the PHP app, with Laravel Boost

[Laravel Boost](https://laravel.com/docs/boost) finds the guideline and skills in the package, as it does for other packages that ship them. Run its installer after `composer require` and select `jakub-lipinski/oxidize-for-laravel` when it asks which third-party guidelines and skills to install:

```sh
php artisan boost:install
```

Boost adds the guideline to `AGENTS.md` and `CLAUDE.md`, and the skills to the skill directories of the assistants you chose, such as `.claude/skills/` and `.agents/skills/`. `php artisan boost:update` refreshes them after you update Oxidize.

## In the Rust app

`php artisan oxidize:install` copies the skills into `rust/.agents/skills/`, next to the skills every new Laravel Rust app has, and adds the guideline to `rust/AGENTS.md` between `<!-- oxidize:start -->` and `<!-- oxidize:end -->`. An assistant working in `rust/` then has both the framework's skills and Oxidize's.

The `oxidize-*` skills and that section belong to the package: running `oxidize:install` again after an update brings them up to date and leaves the rest of `AGENTS.md` and your other skills alone. Put your own notes outside the markers.

For an app installed with Oxidize 0.2.0, update the package and run the installer once more:

```sh
composer update jakub-lipinski/oxidize-for-laravel
php artisan oxidize:install
```

## Without Boost

The files are plain Markdown in the package. Copy them to wherever your assistant reads skills:

```sh
mkdir -p .claude/skills
cp -r vendor/jakub-lipinski/oxidize-for-laravel/resources/boost/skills/* .claude/skills/
cat vendor/jakub-lipinski/oxidize-for-laravel/resources/boost/guidelines/core.md >> AGENTS.md
```

## Version-matched docs

The skills point assistants at the docs that match the installed version: `vendor/jakub-lipinski/oxidize-for-laravel/docs/` for Oxidize and the crate's source in `~/.cargo/registry`, and, in the Rust app, its own `writing-laravel-rust-apps` skill for the Laravel Rust guides.
