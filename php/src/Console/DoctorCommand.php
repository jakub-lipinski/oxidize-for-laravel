<?php

namespace Oxidize\Console;

use Illuminate\Console\Command;
use Illuminate\Cookie\CookieValuePrefix;
use Illuminate\Support\Facades\Auth;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Schema;
use Illuminate\Support\Str;
use Oxidize\Manifest;
use Oxidize\Oxidize;
use Oxidize\RustApp;
use Oxidize\Toolchain;
use Symfony\Component\Console\Formatter\OutputFormatter;
use Throwable;

/**
 * Checks that the PHP app, the Rust app and the proxy in front of them agree, and prints the
 * exact fix for each failure. --fix applies only local, safe fixes: it regenerates the manifest,
 * registers the provider in src/app.rs, and writes proxy configs to files. It never touches a
 * server.
 */
class DoctorCommand extends Command
{
    protected $signature = 'oxidize:doctor
        {--fix : Apply the safe local fixes: regenerate the manifest, register the provider, write proxy configs to files}
        {--rust-url= : Where the Rust app listens (default: http://127.0.0.1 and SERVER_PORT from rust/.env, or 8000)}
        {--url= : The public URL that should send Rust routes to Rust (default: APP_URL)}
        {--local : Skip the checks that need the running apps}';

    protected $description = 'Check the PHP app, the Rust app, the session and auth bridge, the queues and the proxy';

    /** @var list<array{group: string, status: string, message: string, fix: ?string}> */
    private array $results = [];

    /** @var list<string> */
    private array $fixed = [];

    private ?array $probe = null;

    private ?string $probeError = null;

    public function handle(Manifest $manifest, Toolchain $toolchain): int
    {
        $rust = $manifest->rustPath();
        $rustEnv = RustApp::env($rust);
        $rustUrl = rtrim((string) ($this->option('rust-url') ?: 'http://127.0.0.1:'.($rustEnv['SERVER_PORT'] ?? 8000)), '/');

        $this->checkPhpApp();
        $this->checkToolchain($toolchain, $rust);
        $this->checkManifest($manifest);
        $this->checkDatabase($rustEnv);
        $this->checkConversations($manifest);
        $this->checkTokens($manifest);

        if ($this->option('local')) {
            foreach (['Session', 'Auth bridge', 'Cache', 'Queue bridge', 'Proxy', 'Versions'] as $group) {
                $this->result($group, 'skip', 'Skipped with --local.');
            }
        } else {
            $session = $this->probeSession($rustUrl);
            $this->checkSession($rustUrl, $session);
            $this->checkAuth($session);
            $this->checkCache();
            $this->checkQueue();
            $this->checkProxy($rustUrl);
            $this->checkVersions($rust);
        }

        return $this->report();
    }

    private function checkPhpApp(): void
    {
        $version = $this->laravel->version();
        if (version_compare($version, '11.0', '<')) {
            $this->result('PHP app', 'fail', "Laravel $version isn't supported.", 'Oxidize supports Laravel 11, 12 and 13.');
        } elseif (blank(config('app.key'))) {
            $this->result('PHP app', 'fail', 'APP_KEY is not set.', 'Run: php artisan key:generate');
        } elseif (! in_array(config('session.driver'), ['database', 'redis', 'file', 'cookie'], true)) {
            $this->result('PHP app', 'fail', 'Oxidize reads database, redis, file and cookie sessions, not '.config('session.driver').'.', 'Set SESSION_DRIVER to one of database, redis, file or cookie.');
        } else {
            $this->result('PHP app', 'pass', "Laravel $version, ".config('session.driver').' sessions.');
        }
    }

    private function checkToolchain(Toolchain $toolchain, string $rust): void
    {
        $missing = $toolchain->missing();
        if ($missing !== []) {
            $this->result('Rust toolchain', 'fail', implode(' ', $missing), $toolchain->installInstructions());

            return;
        }

        if (! is_file($rust.'/Cargo.toml')) {
            $this->result('Rust toolchain', 'fail', "{$toolchain->rustVersion()}, but there is no Rust app in $rust.", 'Run: php artisan oxidize:install');

            return;
        }

        if (! RustApp::hasProvider($rust)) {
            if ($this->option('fix') && RustApp::registerProviders($rust)) {
                $this->fixed[] = 'Registered OxidizeServiceProvider and PhpAuthServiceProvider in rust/src/app.rs. Rebuild and restart the Rust app.';
                $this->result('Rust toolchain', 'pass', 'Registered the missing OxidizeServiceProvider in src/app.rs.');

                return;
            }

            $this->result('Rust toolchain', 'fail', 'rust/src/app.rs does not register OxidizeServiceProvider.', "Add to Application::configure() in rust/src/app.rs:\n  .with_providers(|providers| {\n      providers.add(oxidize_laravel::OxidizeServiceProvider);\n      providers.add(oxidize_laravel::PhpAuthServiceProvider::<User>::new());\n  })\nor run: php artisan oxidize:doctor --fix");

            return;
        }

        $this->result('Rust toolchain', 'pass', "{$toolchain->rustVersion()}, the Laravel CLI, and the provider in src/app.rs.");
    }

    private function checkManifest(Manifest $manifest): void
    {
        $fresh = $manifest->build()['hash'];
        $written = $manifest->writtenHash();

        if ($written === $fresh) {
            $this->result('Manifest', 'pass', 'rust/oxidize.json matches the PHP config.');

            return;
        }

        $problem = $written === null ? 'rust/oxidize.json is missing.' : "rust/oxidize.json is stale: the PHP config changed since it was written ($written, now $fresh).";
        if ($this->option('fix')) {
            $manifest->write();
            $this->fixed[] = 'Regenerated rust/oxidize.json. Restart the Rust app to load it.';
            $this->result('Manifest', 'pass', 'Regenerated rust/oxidize.json.');

            return;
        }

        $this->result('Manifest', 'fail', $problem, 'Run: php artisan oxidize:manifest (or php artisan oxidize:doctor --fix), then restart the Rust app.');
    }

    private function checkDatabase(array $rustEnv): void
    {
        try {
            DB::connection()->getPdo();
        } catch (Throwable $exception) {
            $this->result('Database', 'fail', 'The PHP app cannot connect to its database: '.Str::limit($exception->getMessage(), 160), 'Check the DB_* settings in .env.');

            return;
        }

        $url = $rustEnv['DATABASE_URL'] ?? null;
        if (blank($url)) {
            $this->result('Database', 'fail', 'rust/.env has no DATABASE_URL.', 'Set DATABASE_URL in rust/.env to the PHP app\'s database, or run php artisan oxidize:install --force.');

            return;
        }

        $connection = config('database.connections.'.config('database.default'));
        $driver = $connection['driver'] ?? '';
        $rust = parse_url(str_replace('sqlite://', 'sqlite://localhost', (string) $url));
        $same = match ($driver) {
            'sqlite' => ($left = realpath((string) $connection['database'])) !== false
                && $left === realpath(urldecode(explode('?', substr((string) $url, strlen('sqlite://')))[0])),
            'mysql', 'mariadb', 'pgsql' => ltrim($rust['path'] ?? '', '/') === (string) ($connection['database'] ?? '')
                && in_array($rust['host'] ?? '', [(string) ($connection['host'] ?? ''), 'localhost', '127.0.0.1'], true),
            default => false,
        };

        if (! $same) {
            $this->result('Database', 'fail', "rust/.env's DATABASE_URL doesn't point to the PHP app's $driver database.", 'Set DATABASE_URL in rust/.env to the same database as the PHP app (php artisan oxidize:install --force rewrites it).');

            return;
        }

        $this->result('Database', 'pass', "Both apps use the same $driver database.");
    }

    /**
     * Laravel's AI SDKs for PHP and Rust store conversations in tables with the same names and
     * different columns. Reported only when the PHP app has laravel/ai.
     */
    private function checkConversations(Manifest $manifest): void
    {
        $ai = $manifest->ai();
        if ($ai === null) {
            return;
        }

        $table = $ai['messages_table'];
        try {
            $columns = Schema::connection($ai['connection'])->getColumnListing($table);
        } catch (Throwable) {
            $columns = [];
        }

        if ($columns === []) {
            $this->result('AI conversations', 'skip', "laravel/ai's table $table doesn't exist. Publish and run its migrations if your agents remember conversations.");

            return;
        }

        // The steps column is PHP's, the payload column Rust's (laravel::ai::tables!())...
        if (! in_array('steps', $columns, true)) {
            $this->result('AI conversations', 'fail', "$table has the columns of Laravel Rust's AI SDK, so PHP's agents can't store conversations in it.", "Give PHP's tables other names under conversations.tables in config/ai.php, run laravel/ai's migration, then php artisan oxidize:manifest.");

            return;
        }

        if ($table === 'agent_conversation_messages' && $migration = $this->rustMigrationWith('ai::tables!', $manifest)) {
            $this->result('AI conversations', 'fail', "$migration creates $table, which PHP's laravel/ai already uses with other columns.", 'Delete that migration and use PHP\'s conversations through PhpConversations, or keep the Rust app\'s AI tables in a database of its own.');

            return;
        }

        $this->result('AI conversations', 'pass', "$table belongs to PHP. Rust agents read it through PhpConversations, not for_user().");
    }

    /**
     * Sanctum and Laravel Rust keep personal access tokens in a table with the same name and
     * different columns. Reported only when the PHP app has Sanctum.
     */
    private function checkTokens(Manifest $manifest): void
    {
        if ($manifest->sanctum() === null) {
            return;
        }

        $table = 'personal_access_tokens';
        try {
            $columns = Schema::getColumnListing($table);
        } catch (Throwable) {
            $columns = [];
        }

        if ($columns === []) {
            $this->result('API tokens', 'skip', "Sanctum's table $table doesn't exist. Publish and run its migration if your app issues tokens.");

            return;
        }

        // A morph in Sanctum, a user_id in Laravel Rust (laravel::auth::tokens_table!())...
        if (! in_array('tokenable_type', $columns, true)) {
            $this->result('API tokens', 'fail', "$table has the columns of Laravel Rust's own tokens, so Sanctum can't use it.", "Drop the table if it holds no tokens you need, then run Sanctum's migration: php artisan vendor:publish --tag=sanctum-migrations && php artisan migrate");

            return;
        }

        if ($migration = $this->rustMigrationWith('auth::tokens_table!', $manifest)) {
            $this->result('API tokens', 'fail', "$migration creates $table, which Sanctum already uses with other columns.", 'Delete that migration, issue tokens in PHP and protect Rust routes with PhpSanctum.');

            return;
        }

        if (preg_match('/\bauth\s*\.\s*tokens\(/', (string) @file_get_contents($manifest->rustPath('src/app.rs')))) {
            $this->result('API tokens', 'fail', "rust/src/app.rs turns on Laravel Rust's own tokens with auth.tokens(), which can't read Sanctum's $table.", 'Remove auth.tokens() and protect Rust routes with PhpSanctum.');

            return;
        }

        $this->result('API tokens', 'pass', "$table belongs to Sanctum. Rust routes accept its tokens through PhpSanctum.");
    }

    /** The first Rust migration that calls the macro, by file name. */
    private function rustMigrationWith(string $macro, Manifest $manifest): ?string
    {
        foreach (glob($manifest->rustPath('database/migrations/*.rs')) ?: [] as $migration) {
            if (str_contains((string) file_get_contents($migration), $macro)) {
                return basename($migration);
            }
        }

        return null;
    }

    /**
     * Writes a real session through the PHP session handler, with a nonce and, when there is
     * one, a user, and asks the Rust probe to read it back.
     *
     * @return array{nonce: string, user: mixed, cookies: string, cleanup: callable}|null
     */
    private function probeSession(string $rustUrl): ?array
    {
        $nonce = Str::random(32);
        $session = app('session')->driver();
        $session->setId(null);
        $session->start();
        $session->put('_oxidize_probe', $nonce);

        $user = null;
        try {
            $guard = Auth::guard(config('auth.defaults.guard'));
            $model = config('auth.providers.'.config('auth.guards.'.config('auth.defaults.guard').'.provider').'.model');
            if (method_exists($guard, 'getName') && is_string($model) && class_exists($model) && ($first = $model::query()->first())) {
                $user = $first->getAuthIdentifier();
                $session->put($guard->getName(), $user);
            }
        } catch (Throwable) {
            $user = null;
        }
        $session->save();

        // The cookies a browser would send, encrypted as EncryptCookies::encrypt does
        // (Illuminate/Cookie/Middleware/EncryptCookies.php): the value prefixed with
        // CookieValuePrefix::create() and encrypted without serialization...
        $encrypter = app('encrypter');
        $cookies = [config('session.cookie') => $session->getId()];
        foreach (app('cookie')->getQueuedCookies() as $queued) {
            $cookies[$queued->getName()] = $queued->getValue();
        }
        $header = collect($cookies)
            ->map(fn ($value, $name) => $name.'='.rawurlencode($encrypter->encrypt(CookieValuePrefix::create($name, $encrypter->getKey()).$value, false)))
            ->implode('; ');

        try {
            $response = Http::timeout(5)
                ->withHeaders(['X-Oxidize-Probe' => self::signature((string) config('app.key')), 'Cookie' => $header])
                ->get($rustUrl.'/_oxidize/probe');
            $this->probe = $response->json() ?? ['error' => 'status '.$response->status()];
            if ($response->status() === 404) {
                $this->probe = ['error' => 'not-found'];
            }
        } catch (Throwable $exception) {
            $this->probe = null;
            $this->probeError = $exception->getMessage();
        } finally {
            $session->getHandler()->destroy($session->getId());
        }

        return ['nonce' => $nonce, 'user' => $user, 'cookies' => $header];
    }

    private function checkSession(string $rustUrl, ?array $session): void
    {
        if ($this->probe === null) {
            $this->result('Session', 'skip', "The Rust app isn't answering at $rustUrl.", 'Start it with php artisan oxidize:dev, or pass --rust-url.');

            return;
        }
        if (($this->probe['error'] ?? null) === 'not-found') {
            $this->result('Session', 'fail', "$rustUrl/_oxidize/probe returned 404: the running Rust app doesn't have OxidizeServiceProvider.", 'Register the provider (php artisan oxidize:doctor --fix), then rebuild and restart the Rust app.');

            return;
        }
        if (($this->probe['error'] ?? null) === 'signature') {
            $this->result('Session', 'fail', "The Rust app's APP_KEY is not the PHP app's APP_KEY, so it can't decrypt PHP cookies.", 'Set APP_KEY in rust/.env (or the Rust process environment) to the PHP app\'s APP_KEY, then restart the Rust app.');

            return;
        }
        if (isset($this->probe['error'])) {
            $this->result('Session', 'fail', 'The probe failed: '.$this->probe['error'].'.', 'Check the Rust app\'s log.');

            return;
        }

        $rustCookie = $this->probe['session']['cookie'] ?? null;
        if ($rustCookie !== config('session.cookie')) {
            $override = in_array('OXIDIZE_SESSION_COOKIE', $this->probe['deprecated'] ?? [], true) ? ' OXIDIZE_SESSION_COOKIE overrides the manifest.' : '';
            $this->result('Session', 'fail', "Rust reads the session cookie \"$rustCookie\", PHP writes \"".config('session.cookie')."\".$override", 'Remove OXIDIZE_SESSION_COOKIE from the Rust environment and regenerate the manifest (php artisan oxidize:manifest), then restart the Rust app.');

            return;
        }

        if (($this->probe['session']['probe'] ?? null) !== $session['nonce']) {
            $this->result('Session', 'fail', 'Rust found the session cookie but could not read the session PHP just wrote ('.config('session.driver').' driver).', 'Check that both apps use the same session store: the database, Redis prefix or session files path in rust/oxidize.json.');

            return;
        }

        $this->result('Session', 'pass', 'Rust read a '.config('session.driver').' session PHP just wrote.');
    }

    private function checkAuth(?array $session): void
    {
        if ($this->probe === null || isset($this->probe['error'])) {
            $this->result('Auth bridge', 'skip', 'Needs the session check to pass first.');

            return;
        }

        $guard = (string) config('auth.defaults.guard');
        if (! in_array($guard, $this->probe['auth']['registered'] ?? [], true)) {
            $this->result('Auth bridge', 'fail', "The Rust app has no PhpAuth for the \"$guard\" guard.", 'Register oxidize_laravel::PhpAuthServiceProvider::<User>::new() in rust/src/app.rs.');

            return;
        }

        if ($session['user'] !== null && ($this->probe['session']['user_id'] ?? null) != $session['user']) {
            $this->result('Auth bridge', 'fail', 'Rust did not read the logged-in user from the PHP session.', "Check that the Rust app's guard is \"$guard\" (rust/oxidize.json, auth.guard).");

            return;
        }

        $this->result('Auth bridge', 'pass', "PhpAuth is registered for \"$guard\"".($session['user'] !== null ? ' and read the user from the session.' : '. There are no users to test a login with.'));
    }

    /** The cache store PhpCache and PhpThrottle use, and its prefix, as Rust reads them. */
    private function checkCache(): void
    {
        $default = (string) config('cache.default');
        $driver = config("cache.stores.$default.driver");
        if (! in_array($driver, ['database', 'redis'], true)) {
            $this->result('Cache', 'skip', "The default cache store \"$default\" uses the $driver driver. PhpCache and PhpThrottle need a database or redis store.");

            return;
        }

        if ($this->probe === null || isset($this->probe['error']) || ! isset($this->probe['cache'])) {
            $this->result('Cache', 'skip', 'Needs the session check to pass first.');

            return;
        }

        $cache = $this->probe['cache'];
        $limiter = (string) (config('cache.limiter') ?: $default);
        $prefix = (string) (config("cache.stores.$default.prefix") ?? config('cache.prefix'));

        if (($cache['default'] ?? null) !== $default || ($cache['limiter'] ?? null) !== $limiter) {
            $this->result('Cache', 'fail', "Rust uses the \"{$cache['default']}\" store and \"{$cache['limiter']}\" for rate limits; PHP uses \"$default\" and \"$limiter\".", 'Regenerate the manifest (php artisan oxidize:manifest) and remove OXIDIZE_CACHE_STORE and OXIDIZE_CACHE_LIMITER from the Rust environment.');

            return;
        }
        if (config("cache.stores.$default.prefix") === null && ($cache['prefix'] ?? null) !== $prefix) {
            $this->result('Cache', 'fail', "Rust prefixes cache keys with \"{$cache['prefix']}\", PHP with \"$prefix\".", 'Regenerate the manifest and remove OXIDIZE_CACHE_PREFIX from the Rust environment.');

            return;
        }

        $this->result('Cache', 'pass', "Both apps use the \"$default\" store with the prefix \"$prefix\"".($limiter !== $default ? ", and \"$limiter\" for rate limits." : '.'));
    }

    private function checkQueue(): void
    {
        $rustQueue = config('oxidize.rust_queue');
        if (($rustQueue['driver'] ?? 'database') === 'database') {
            $connection = $rustQueue['connection'] ?? null;
            try {
                $exists = Schema::connection($connection)->hasTable($rustQueue['table'] ?? 'oxidize_messages');
            } catch (Throwable) {
                $exists = false;
            }
            if (! $exists) {
                // Only Oxidize::toRust() needs the table, so an app that doesn't send messages to
                // Rust is fine without it.
                $this->result('Queue bridge', 'skip', 'The '.($rustQueue['table'] ?? 'oxidize_messages').' table is missing, so PHP can\'t send messages to Rust yet.', 'Run: php artisan migrate');

                return;
            }
        }

        if ($this->probe !== null && ! isset($this->probe['error'])) {
            $phpDefault = config('queue.connections.'.config('queue.default').'.driver');
            $expected = in_array($phpDefault, ['database', 'redis'], true) ? $phpDefault : 'database';
            if (($this->probe['queue']['php_connection'] ?? null) !== $expected) {
                $this->result('Queue bridge', 'fail', "Rust sends messages to the PHP {$this->probe['queue']['php_connection']} queue, but PHP works the $expected queue.", 'Remove OXIDIZE_PHP_QUEUE_CONNECTION from the Rust environment, or set it to '.$expected.'.');

                return;
            }
            if (($this->probe['queue']['rust_driver'] ?? null) !== ($rustQueue['driver'] ?? 'database')) {
                $this->result('Queue bridge', 'fail', 'PHP stores messages for Rust in '.($rustQueue['driver'] ?? 'database')." but Rust reads {$this->probe['queue']['rust_driver']}.", 'Regenerate the manifest and remove OXIDIZE_RUST_QUEUE_DRIVER from the Rust environment.');

                return;
            }
        }

        $this->result('Queue bridge', 'pass', 'Messages go to the PHP '.config('queue.default').' queue and to Rust through '.($rustQueue['driver'] ?? 'database').'.');
    }

    private function checkProxy(string $rustUrl): void
    {
        $url = rtrim((string) ($this->option('url') ?: config('app.url')), '/');
        if ($url === '') {
            $this->result('Proxy', 'skip', 'APP_URL is not set.', 'Pass --url with the public URL.');

            return;
        }

        try {
            $response = Http::timeout(5)->withoutRedirecting()->get($url.'/_oxidize/probe');
            $reached = ($response->json('runtime') === 'rust');
        } catch (Throwable) {
            $this->result('Proxy', 'skip', "Nothing answers at $url.", 'Start the proxy or the apps, or pass --url.');

            return;
        }

        if ($reached) {
            $this->result('Proxy', 'pass', "$url/_oxidize/probe reached Rust".($url === $rustUrl ? ' (front-door mode).' : '.'));

            return;
        }

        $fix = 'Send the Rust routes to Rust: php artisan oxidize:proxy nginx|caddy|traefik --output=<file>, then reload the server. In development, use the URL php artisan oxidize:dev prints.';
        if ($this->option('fix')) {
            foreach (['nginx' => 'nginx.conf', 'caddy' => 'Caddyfile'] as $server => $file) {
                $path = app(Manifest::class)->rustPath('proxy'.DIRECTORY_SEPARATOR.$file);
                @mkdir(dirname($path), 0755, true);
                if ($this->callSilently('oxidize:proxy', ['server' => $server, '--output' => $path]) === self::SUCCESS) {
                    $this->fixed[] = "Wrote $path. Copy it to your server and reload it; Oxidize never changes server files.";
                }
            }
        }

        $this->result('Proxy', 'fail', "$url/_oxidize/probe did not reach Rust (status {$response->status()}): the proxy sends it to PHP.", $fix);
    }

    private function checkVersions(string $rust): void
    {
        $php = Oxidize::PACKAGE_VERSION;
        $rustVersion = ($this->probe['oxidize'] ?? null) ?: RustApp::crateVersion($rust);
        if ($rustVersion === null) {
            $this->result('Versions', 'skip', "PHP package $php; the Rust crate version is unknown.");

            return;
        }

        $minor = fn (string $version) => implode('.', array_slice(explode('.', $version), 0, 2));
        if ($minor($php) !== $minor($rustVersion)) {
            $this->result('Versions', 'fail', "The PHP package is $php and the Rust crate is $rustVersion.", "Release them in lockstep: composer require jakub-lipinski/oxidize-for-laravel:^{$minor($rustVersion)} or, in rust/, cargo add oxidize-laravel@$php.");

            return;
        }

        $this->result('Versions', 'pass', "PHP package $php, Rust crate $rustVersion.");
    }

    private function result(string $group, string $status, string $message, ?string $fix = null): void
    {
        $this->results[] = compact('group', 'status', 'message', 'fix');
    }

    private function report(): int
    {
        $this->newLine();
        foreach ($this->results as $result) {
            $badge = match ($result['status']) {
                'pass' => '<fg=green;options=bold>PASS</>',
                'fail' => '<fg=red;options=bold>FAIL</>',
                default => '<fg=yellow;options=bold>SKIP</>',
            };
            $this->components->twoColumnDetail($result['group'], $badge);
            $this->line('  <fg=gray>'.OutputFormatter::escape($result['message']).'</>');
            if ($result['status'] !== 'pass' && $result['fix'] !== null) {
                foreach (explode("\n", $result['fix']) as $index => $line) {
                    $this->line(($index === 0 ? '  Fix: ' : '       ').OutputFormatter::escape($line));
                }
            }
        }

        $counted = array_filter($this->results, fn ($result) => $result['status'] !== 'skip');
        $passed = count(array_filter($counted, fn ($result) => $result['status'] === 'pass'));
        $skipped = count($this->results) - count($counted);

        $this->newLine();
        $summary = "$passed/".count($counted).' passed'.($skipped > 0 ? ", $skipped skipped" : '');
        $passed === count($counted) ? $this->components->info($summary) : $this->components->error($summary);

        if ($this->fixed !== []) {
            $this->line('<options=bold>Changed by --fix:</>');
            foreach ($this->fixed as $change) {
                $this->line("  - $change");
            }
        }

        return $passed === count($counted) ? self::SUCCESS : self::FAILURE;
    }

    /** The probe signature: "<time>.<HMAC-SHA256 of "oxidize-probe-v1\n<time>" keyed with APP_KEY>". */
    public static function signature(string $key, ?int $time = null): string
    {
        $time ??= time();

        return $time.'.'.hash_hmac('sha256', "oxidize-probe-v1\n$time", $key);
    }
}
