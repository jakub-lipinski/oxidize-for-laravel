<?php

namespace Oxidize\Console;

use Illuminate\Console\Command;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Schema;
use Oxidize\Manifest;
use Oxidize\Oxidize;
use Oxidize\RustApp;
use Oxidize\Toolchain;
use Symfony\Component\Process\Process;
use Throwable;

use function Laravel\Prompts\confirm;
use function Laravel\Prompts\text;

class InstallCommand extends Command
{
    protected $signature = 'oxidize:install
        {--force : Regenerate the scaffolded routes, provider registration and Rust .env settings}
        {--skip-build : Do not run cargo build at the end}
        {--crate-path= : Use a local oxidize-laravel checkout instead of crates.io (for development)}
        {--migrate : Create the Oxidize tables without asking}';

    protected $description = 'Create the Laravel Rust app in ./rust and connect it to this app';

    /** The agent guideline and skills, shared with Laravel Boost. */
    private const BOOST = __DIR__.'/../../../resources/boost';

    /** @var list<string> */
    private array $changes = [];

    public function handle(Manifest $manifest, Toolchain $toolchain): int
    {
        $this->call('vendor:publish', ['--tag' => 'oxidize-config']);

        // 1. The toolchain. Oxidize never installs it.
        $missing = $toolchain->missing();
        if ($missing !== []) {
            foreach ($missing as $problem) {
                $this->components->error($problem);
            }
            $this->newLine();
            $this->line($toolchain->installInstructions());

            return self::FAILURE;
        }
        $this->components->info("Found {$toolchain->rustVersion()} and the Laravel CLI ({$toolchain->laravelCli()}).");

        // 2. What this app uses.
        $detected = $this->detect();
        $this->components->twoColumnDetail('<fg=gray>Laravel</>', $detected['laravel']);
        $this->components->twoColumnDetail('<fg=gray>Database</>', "{$detected['database']} ({$detected['feature']})");
        $this->components->twoColumnDetail('<fg=gray>Sessions</>', $detected['session']);
        $this->components->twoColumnDetail('<fg=gray>Users</>', ($detected['model'] ?? 'none').' in '.($detected['table'] ?? '?'));
        $this->components->twoColumnDetail('<fg=gray>Sanctum</>', $detected['sanctum'] ? 'installed' : 'not installed');
        $this->components->twoColumnDetail('<fg=gray>Herd</>', $detected['herd'] ? 'yes' : 'no');

        if (! $this->confirmUnusualSetup($detected)) {
            return self::FAILURE;
        }

        // Asked now, so the slow part below runs without anyone at the keyboard.
        $this->createTables();

        // 3. The Rust app, from the official installer.
        $rust = $manifest->rustPath();
        if (is_file($rust.'/Cargo.toml')) {
            $this->components->info("Using the existing Rust app in {$this->relative($rust)}.");
        } else {
            if (is_dir($rust) && count(scandir($rust)) > 2 && ! (count(scandir($rust)) === 3 && is_file($rust.'/oxidize.json'))) {
                $this->components->error("{$this->relative($rust)} exists and isn't a Rust app. Move it away or set OXIDIZE_RUST_PATH.");

                return self::FAILURE;
            }
            @unlink($rust.'/oxidize.json');
            @rmdir($rust);

            $this->components->info('Creating the Rust app with `laravel new --rust`. The first build can take a few minutes.');
            $status = $this->runProcess([$toolchain->laravelCli(), 'new', basename($rust), '--rust'], dirname($rust));
            if ($status !== 0 || ! is_file($rust.'/Cargo.toml')) {
                $this->components->error('`laravel new --rust` failed. Its output is above.');

                return self::FAILURE;
            }
            $this->changes[] = "Created the Rust app in {$this->relative($rust)}";
            $this->leaveStarterRoutesToPhp($rust);
        }

        // 4. The crate, the provider and the routes.
        if (! $this->addCrate($rust, $detected['feature'])) {
            return self::FAILURE;
        }
        $this->registerProviders($rust);
        $this->mapUsersTable($rust, $detected['table']);
        $this->scaffoldRoutes($rust);
        $this->configureRustEnv($rust, $detected);
        $this->workOxidizeQueue($rust);
        $this->addAgentSkills($rust);

        // 5. The manifest, now and after every composer install or dump-autoload.
        if ($manifest->write()) {
            $this->changes[] = "Wrote {$this->relative($manifest->path())}";
        }
        $this->ignore($rust.'/.gitignore', '/oxidize.json');
        $this->addComposerHook();

        foreach ($this->changes as $change) {
            $this->components->twoColumnDetail($change, '<fg=green>done</>');
        }
        if ($this->changes === []) {
            $this->components->info('Everything was already in place.');
        }

        if (! $this->option('skip-build')) {
            $this->components->info('Building the Rust app with `cargo build`.');
            if ($this->runProcess(['cargo', 'build'], $rust) !== 0) {
                $this->components->error('cargo build failed. Its output is above.');

                return self::FAILURE;
            }
        }

        // 6. A check of the result, and the next step.
        if ($this->getApplication()?->has('oxidize:doctor')) {
            $this->call('oxidize:doctor', ['--local' => true]);
        }

        $this->newLine();
        $this->components->info('Next: php artisan oxidize:dev');
        $this->line('  For production, php artisan oxidize:proxy nginx (or caddy, traefik) writes the proxy rules.');
        $this->line('  php artisan oxidize:doctor checks the whole setup.');

        return self::SUCCESS;
    }

    /**
     * @return array{laravel: string, database: string, feature: string, session: string, model: ?string, table: ?string, sanctum: bool, herd: bool, cipher: string, encrypter: string}
     */
    private function detect(): array
    {
        $database = (string) config('database.connections.'.config('database.default').'.driver');
        $guard = config('auth.defaults.guard');
        $provider = config('auth.providers.'.config("auth.guards.$guard.provider"));
        $model = $provider['model'] ?? null;
        $table = $provider['table'] ?? null;
        if ($table === null && is_string($model) && class_exists($model)) {
            $table = (new $model)->getTable();
        }

        return [
            'laravel' => $this->laravel->version(),
            'database' => $database,
            'feature' => match ($database) {
                'mysql', 'mariadb' => 'database-mysql',
                'pgsql' => 'database-postgres',
                default => 'database-sqlite',
            },
            'session' => (string) config('session.driver'),
            'model' => $model,
            'table' => $table,
            'sanctum' => class_exists(\Laravel\Sanctum\Sanctum::class),
            'herd' => (bool) (getenv('HERD_HOME') ?: (new Process(['herd', '--version']))->run() === 0),
            'cipher' => (string) config('app.cipher'),
            'encrypter' => get_class(app('encrypter')),
        ];
    }

    /** Asks about what Oxidize can't detect or doesn't support. False stops the install. */
    private function confirmUnusualSetup(array &$detected): bool
    {
        if (! in_array($detected['database'], ['sqlite', 'mysql', 'mariadb', 'pgsql'], true)) {
            $this->components->error("Laravel Rust doesn't support the {$detected['database']} database driver.");

            return false;
        }

        if (! in_array($detected['session'], ['database', 'redis', 'file', 'cookie'], true)) {
            $this->components->warn("Oxidize reads database, redis, file and cookie sessions, not {$detected['session']}. Rust routes will see every visitor as a guest.");
            if (! confirm('Continue anyway?', default: false)) {
                return false;
            }
        }

        if ($detected['encrypter'] !== \Illuminate\Encryption\Encrypter::class) {
            $this->components->warn("This app uses a custom encrypter ({$detected['encrypter']}). Oxidize decrypts cookies the way Laravel's own encrypter does.");
            if (! confirm('Does it encrypt cookies the same way as Laravel?', default: false)) {
                return false;
            }
        }

        if ($detected['table'] === null) {
            $detected['table'] = text('Which table holds your users?', default: 'users', required: true);
        }

        if ($detected['session'] === 'redis' && config('database.redis.client') !== 'phpredis') {
            $this->components->warn('Oxidize reads Redis sessions written by phpredis. With predis, check that keys use the same prefix.');
        }

        return true;
    }

    /**
     * The tables from this package's migration: oxidize_messages, where Oxidize::toRust() leaves
     * messages for the Rust worker, and oxidize_failed_jobs. Creating them changes the PHP
     * app's schema, so the installer asks, and runs only this migration, never others pending.
     */
    private function createTables(): void
    {
        $connection = config('oxidize.rust_queue.connection');
        $table = config('oxidize.rust_queue.table', 'oxidize_messages');
        try {
            $schema = Schema::connection($connection);
            if ($schema->hasTable($table) && $schema->hasTable('oxidize_failed_jobs')) {
                return;
            }
        } catch (Throwable $e) {
            $this->components->warn("Could not check for the Oxidize tables: {$e->getMessage()}");

            return;
        }

        if (! $this->option('migrate')) {
            if (! $this->input->isInteractive()) {
                $this->components->warn("Skipped the Oxidize tables ($table and oxidize_failed_jobs). Add --migrate to create them.");

                return;
            }

            $this->components->info("Rust reads messages from PHP (Oxidize::toRust) from two new tables: $table and oxidize_failed_jobs.");
            if (! confirm('Create them now?', default: true)) {
                $this->components->info('Skipped. Create them later with: php artisan migrate');

                return;
            }
        }

        $this->call('migrate', [
            '--path' => realpath(__DIR__.'/../../database/migrations'),
            '--realpath' => true,
            '--force' => true,
        ]);
    }

    private function addCrate(string $rust, string $feature): bool
    {
        $cargo = file_get_contents($rust.'/Cargo.toml');

        // The framework's own database feature must match the PHP app's database...
        $updated = preg_replace_callback('/^(laravel-rust\s*=\s*\{[^}\n]*features\s*=\s*\[)([^\]]*)(\])/m', function (array $match) use ($feature) {
            $features = array_filter(array_map(fn ($f) => trim($f, " \"'"), explode(',', $match[2])));
            $features = array_values(array_filter($features, fn ($f) => ! str_starts_with($f, 'database-')));
            array_unshift($features, $feature);
            if (! in_array('redis', $features, true)) {
                $features[] = 'redis';
            }

            return $match[1].implode(', ', array_map(fn ($f) => "\"$f\"", $features)).$match[3];
        }, $cargo, 1);
        if ($updated !== $cargo) {
            file_put_contents($rust.'/Cargo.toml', $updated);
            $this->changes[] = "Set laravel-rust's database feature to $feature";
        }

        if (preg_match('/^oxidize-laravel\s*=/m', $updated) && ! $this->option('force')) {
            return true;
        }

        $path = $this->option('crate-path');
        $command = $path
            ? ['cargo', 'add', 'oxidize-laravel', '--path', $path, '--features', $feature]
            : ['cargo', 'add', 'oxidize-laravel@'.Oxidize::PACKAGE_VERSION, '--features', $feature];
        if ($this->runProcess($command, $rust, quiet: true) !== 0) {
            $this->components->error('`'.implode(' ', $command).'` failed.');

            return false;
        }
        $this->changes[] = 'Added oxidize-laravel '.($path ? "from $path" : Oxidize::PACKAGE_VERSION)." with $feature";

        return true;
    }

    /**
     * A new Rust app answers `/` with its welcome page and `/api/version`. Routes defined in Rust
     * win in front-door mode and in the generated proxy configs, so the PHP app keeps these paths.
     */
    private function leaveStarterRoutesToPhp(string $rust): void
    {
        $starter = [
            'src/routes/web.rs' => '    route.get("/", welcome::show);',
            'src/routes/api.rs' => '    route.get("/version", async || Json(json!({ "laravel": laravel::VERSION })));',
        ];

        foreach ($starter as $file => $line) {
            $path = $rust.'/'.$file;
            $source = is_file($path) ? file_get_contents($path) : '';
            if (str_contains($source, $line)) {
                $source = str_replace($line, "    // The PHP app serves this path; oxidize:install left the starter route out:\n    // ".ltrim($line), $source);
                // The welcome handler and json! are then unused...
                $source = str_replace(['use crate::http::handlers::welcome;', 'use serde_json::json;'], ['', ''], $source);
                // An empty route file would warn about the unused parameter...
                if ($file === 'src/routes/api.rs' && ! preg_match('/^\s*route\./m', $source)) {
                    $source = str_replace('pub fn routes(route: &mut Router) {', 'pub fn routes(_route: &mut Router) {', $source);
                }
                file_put_contents($path, preg_replace("/\n{3,}/", "\n\n", $source));
                $this->changes[] = "Left the starter route in $file to PHP";
            }
        }
    }

    private function registerProviders(string $rust): void
    {
        if (RustApp::registerProviders($rust)) {
            $this->changes[] = 'Registered OxidizeServiceProvider and PhpAuthServiceProvider in src/app.rs';
        }
    }

    /** Points the Rust User model at the PHP users table when it isn't `users`. */
    private function mapUsersTable(string $rust, ?string $table): void
    {
        $file = $rust.'/src/models/user.rs';
        if ($table === null || $table === 'users' || ! is_file($file)) {
            return;
        }

        $source = file_get_contents($file);
        $updated = preg_replace('/^#\[model\]$/m', "#[model(table = \"$table\")]", $source, 1);
        if ($updated !== $source) {
            file_put_contents($file, $updated);
            $this->changes[] = "Mapped the Rust User model to the $table table";
        }
    }

    private function scaffoldRoutes(string $rust): void
    {
        $handlers = $rust.'/src/http/handlers/oxidize.rs';
        if (! is_file($handlers) || $this->option('force')) {
            $stub = file_get_contents(__DIR__.'/../../stubs/rust/oxidize.rs');
            if (! is_file($handlers) || file_get_contents($handlers) !== $stub) {
                file_put_contents($handlers, $stub);
                $this->changes[] = 'Wrote src/http/handlers/oxidize.rs';
            }
        }

        $mod = $rust.'/src/http/handlers/mod.rs';
        $source = is_file($mod) ? file_get_contents($mod) : '';
        if (! preg_match('/^pub mod oxidize;$/m', $source)) {
            file_put_contents($mod, rtrim("pub mod oxidize;\n".$source)."\n");
        }

        $web = $rust.'/src/routes/web.rs';
        $source = file_get_contents($web);

        // Oxidize's front-door fallback sends unmatched requests to PHP; the app's own fallback
        // would replace it. Laravel Rust 0.1.5 chains it with .without_middleware(), so the
        // statement runs to its semicolon, across lines...
        $fallback = '/^([ \t]*)route\s*\.fallback\(async \|\| laravel::abort\(404\)\)[^;]*;/m';
        if (preg_match($fallback, $source)) {
            $source = preg_replace($fallback, "$1// Requests no route here matches go to the PHP app in front-door mode (php artisan\n$1// oxidize:dev), through Oxidize's fallback. A fallback of your own would replace it.", $source, 1);
            // ...and its PreventRequestForgery import is then unused.
            if (substr_count($source, 'PreventRequestForgery') === 1) {
                $source = preg_replace('/^use laravel::http::middleware::PreventRequestForgery;\n/m', '', $source);
            }
            file_put_contents($web, $source);
            $this->changes[] = "Replaced the 404 fallback in src/routes/web.rs with Oxidize's front door";
        }

        if (str_contains($source, '/oxidize/health')) {
            return;
        }

        $source = preg_replace('/^use crate::http::handlers::\{?([^};\n]+)\}?;$/m', 'use crate::http::handlers::{$1, oxidize};', $source, 1, $count);
        if ($count === 0) {
            $source = preg_replace('/^(use [^\n]+;\n)(?!use )/m', "$1use crate::http::handlers::oxidize;\n", $source, 1);
        }
        $source = preg_replace(
            '/(pub fn routes\(route: &mut Router\) \{\n)/',
            "$1    route.get(\"/oxidize/health\", oxidize::health);\n    route.get(\"/oxidize/whoami\", oxidize::whoami);\n\n",
            $source,
            1,
        );
        file_put_contents($web, $source);
        $this->changes[] = 'Added /oxidize/health and /oxidize/whoami to src/routes/web.rs';
    }

    /**
     * The Rust app's own settings: the PHP app's key and database, and a session, cache and queue
     * of its own so it never writes Rust payloads into the PHP tables.
     */
    private function configureRustEnv(string $rust, array $detected): void
    {
        $file = $rust.'/.env';
        if (! is_file($file)) {
            copy($rust.'/.env.example', $file);
        }

        $connection = config('database.connections.'.config('database.default'));
        $phpKey = (string) config('app.key');
        $cookie = (string) config('session.cookie');

        $settings = [
            // Secrets under the PHP app's own names, so both apps decrypt each other's cookies...
            'APP_KEY' => $phpKey,
            'APP_PREVIOUS_KEYS' => implode(',', (array) config('app.previous_keys', [])),
            'APP_URL' => (string) config('app.url'),
            'DB_CONNECTION' => match ($detected['database']) {
                'mysql', 'mariadb' => 'mysql',
                'pgsql' => 'postgres',
                default => 'sqlite',
            },
            'DATABASE_URL' => $this->databaseUrl($connection),
            'REDIS_URL' => $this->redisUrl(),
            'SESSION_DRIVER' => 'cookie',
            'SESSION_COOKIE' => $cookie.'-rust',
            'CACHE_STORE' => 'memory',
            'QUEUE_CONNECTION' => 'sync',
            'DB_QUEUE_FAILED_TABLE' => 'oxidize_failed_jobs',
        ];

        // Once set, rust/.env belongs to you: re-running only rewrites it with --force...
        $marker = '# Connected to the PHP app by php artisan oxidize:install';
        $env = file_get_contents($file);
        if (str_contains($env, $marker) && ! $this->option('force')) {
            return;
        }

        $original = $env;
        foreach ($settings as $key => $value) {
            $line = $key.'='.self::envValue($value);
            $env = preg_match("/^$key=.*$/m", $env)
                ? preg_replace("/^$key=.*$/m", addcslashes($line, '\\$'), $env, 1)
                : rtrim($env)."\n$line\n";
        }
        if (! str_contains($env, $marker)) {
            $env = "$marker\n$env";
        }

        if ($env !== $original) {
            file_put_contents($file, $env);
            $this->changes[] = 'Set the PHP app key, database, and a separate session, cache and queue in rust/.env';
        }
    }

    /**
     * `laravel dev` runs `queue:work` on the default connection, which the installer sets to
     * `sync` so Rust's own jobs never land in PHP's jobs table. The worker runs the `oxidize`
     * connection instead: the messages PHP sends with Oxidize::toRust().
     */
    private function workOxidizeQueue(string $rust): void
    {
        $file = $rust.'/package.json';
        if (! is_file($file)) {
            return;
        }

        $source = file_get_contents($file);
        $updated = str_contains($source, 'queue:work oxidize')
            ? $source
            : str_replace('-- queue:work\\"', '-- queue:work oxidize\\"', $source);
        if ($updated !== null && $updated !== $source) {
            file_put_contents($file, $updated);
            $this->changes[] = 'Set the dev queue worker to the oxidize connection in package.json';
        }
    }

    /**
     * The Rust app's agents read AGENTS.md and .agents/skills/, like those of every new Laravel
     * for Rust app. The oxidize-* skills and the AGENTS.md section belong to this package, so
     * every run brings them up to date. Laravel Boost installs the same files in the PHP app.
     */
    private function addAgentSkills(string $rust): void
    {
        $source = self::BOOST.'/skills';
        $changed = false;
        foreach (glob($source.'/*/*') ?: [] as $file) {
            $target = $rust.'/.agents/skills/'.substr($file, strlen($source) + 1);
            $content = file_get_contents($file);
            if (! is_file($target) || file_get_contents($target) !== $content) {
                @mkdir(dirname($target), 0755, true);
                file_put_contents($target, $content);
                $changed = true;
            }
        }
        if ($changed) {
            $this->changes[] = 'Added the Oxidize agent skills to .agents/skills in the Rust app';
        }

        $agents = $rust.'/AGENTS.md';
        if (! is_file($agents)) {
            return;
        }
        $source = file_get_contents($agents);
        $section = "<!-- oxidize:start -->\n".trim(file_get_contents(self::BOOST.'/guidelines/core.md'))."\n<!-- oxidize:end -->";
        $updated = preg_match('/<!-- oxidize:start -->.*?<!-- oxidize:end -->/s', $source)
            ? preg_replace_callback('/<!-- oxidize:start -->.*?<!-- oxidize:end -->/s', fn () => $section, $source, 1)
            : rtrim($source)."\n\n$section\n";
        if ($updated !== $source) {
            file_put_contents($agents, $updated);
            $this->changes[] = 'Described Oxidize in the Rust app\'s AGENTS.md';
        }
    }

    private function databaseUrl(array $connection): string
    {
        $driver = $connection['driver'] ?? 'sqlite';
        if ($driver === 'sqlite') {
            $path = (string) ($connection['database'] ?? database_path('database.sqlite'));

            // Laravel Rust reads sqlite://D:/path on Windows, with forward slashes...
            return 'sqlite://'.str_replace('\\', '/', realpath($path) ?: $path);
        }

        if (! empty($connection['url'])) {
            return (string) $connection['url'];
        }

        $scheme = match ($driver) {
            'pgsql' => 'postgres',
            default => 'mysql',
        };
        $credentials = rawurlencode((string) ($connection['username'] ?? ''));
        if (($connection['password'] ?? '') !== '') {
            $credentials .= ':'.rawurlencode((string) $connection['password']);
        }

        return sprintf(
            '%s://%s@%s:%s/%s',
            $scheme,
            $credentials,
            $connection['host'] ?? '127.0.0.1',
            $connection['port'] ?? ($scheme === 'postgres' ? 5432 : 3306),
            $connection['database'] ?? '',
        );
    }

    private function redisUrl(): string
    {
        $redis = (array) config('database.redis.default');
        if (! empty($redis['url'])) {
            return (string) $redis['url'];
        }

        $credentials = '';
        if (($redis['password'] ?? '') !== '' && $redis['password'] !== null) {
            $credentials = rawurlencode((string) ($redis['username'] ?? '')).':'.rawurlencode((string) $redis['password']).'@';
        }

        return sprintf('redis://%s%s:%s', $credentials, $redis['host'] ?? '127.0.0.1', $redis['port'] ?? 6379);
    }

    private static function envValue(string $value): string
    {
        return preg_match('/[\s#"\'$]/', $value) ? '"'.addcslashes($value, '"\\$').'"' : $value;
    }

    private function ignore(string $gitignore, string $entry): void
    {
        $content = is_file($gitignore) ? file_get_contents($gitignore) : '';
        if (! preg_match('/^'.preg_quote($entry, '/').'$/m', $content)) {
            file_put_contents($gitignore, rtrim($content)."\n\n# Written by php artisan oxidize:manifest\n$entry\n");
            $this->changes[] = "Ignored $entry in the Rust app";
        }
    }

    /** Regenerates the manifest after every composer install, update and dump-autoload. */
    private function addComposerHook(): void
    {
        $file = base_path('composer.json');
        if (! is_file($file)) {
            return;
        }

        try {
            $composer = json_decode(file_get_contents($file), true, 512, JSON_THROW_ON_ERROR);
        } catch (Throwable) {
            $this->components->warn('composer.json could not be read, so the manifest hook was not added.');

            return;
        }

        $hook = '@php artisan oxidize:manifest --if-installed --ansi';
        $scripts = (array) ($composer['scripts']['post-autoload-dump'] ?? []);
        if (in_array($hook, $scripts, true)) {
            return;
        }

        $composer['scripts']['post-autoload-dump'] = [...$scripts, $hook];
        file_put_contents($file, json_encode($composer, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE)."\n");
        $this->changes[] = 'Added oxidize:manifest to composer.json post-autoload-dump';
    }

    /** Runs a command, streaming its output, and returns its exit code. */
    private function runProcess(array $command, string $cwd, bool $quiet = false): int
    {
        $process = new Process($command, $cwd, app(Toolchain::class)->rustEnvironment(), null, null);

        return $process->run(function (string $type, string $output) use ($quiet) {
            if (! $quiet || $type === Process::ERR) {
                $this->output->write($output);
            }
        });
    }

    private function relative(string $path): string
    {
        $base = rtrim(base_path(), '/\\').DIRECTORY_SEPARATOR;

        return str_starts_with($path, $base) ? substr($path, strlen($base)) : $path;
    }
}
