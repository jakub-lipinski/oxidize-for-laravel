<?php

namespace Oxidize;

use Illuminate\Contracts\Foundation\Application;
use Illuminate\Support\Facades\File;
use Oxidize\Jobs\HandleRustMessage;
use Throwable;

/**
 * The PHP app's resolved configuration that the Rust app needs, written to rust/oxidize.json.
 *
 * Everything comes from config(), so cached config, config files and env() defaults all count.
 * The file never holds a secret: the Rust app reads APP_KEY, APP_PREVIOUS_KEYS, DB_PASSWORD and
 * REDIS_PASSWORD from the same environment variables as this app (see "secrets" below).
 */
class Manifest
{
    /** The manifest format the Rust crate reads. */
    public const FORMAT = 1;

    /** Environment variables the Rust app reads for the secrets left out of the manifest. */
    public const SECRETS = [
        'app_key' => 'APP_KEY',
        'app_previous_keys' => 'APP_PREVIOUS_KEYS',
        'database_password' => 'DB_PASSWORD',
        'redis_password' => 'REDIS_PASSWORD',
    ];

    public function __construct(protected Application $app) {}

    /** Where the manifest lives: config('oxidize.manifest'), by default rust/oxidize.json. */
    public function path(): string
    {
        return config('oxidize.manifest') ?: $this->rustPath('oxidize.json');
    }

    /** A path inside the Rust app's directory, config('oxidize.rust_path') or ./rust. */
    public function rustPath(string $path = ''): string
    {
        $base = rtrim(config('oxidize.rust_path') ?: base_path('rust'), '/\\');

        return $path === '' ? $base : $base.DIRECTORY_SEPARATOR.$path;
    }

    /**
     * The manifest as an array, with its hash last.
     *
     * @return array<string, mixed>
     */
    public function build(): array
    {
        $manifest = [
            'format' => self::FORMAT,
            'oxidize' => Oxidize::PACKAGE_VERSION,
            'laravel' => $this->app->version(),
            'app' => [
                'name' => (string) config('app.name'),
                'env' => (string) config('app.env'),
                'url' => (string) config('app.url'),
                // Eloquent writes and reads timestamps such as Sanctum's expires_at in this zone.
                'timezone' => (string) config('app.timezone', 'UTC'),
                // Laravel's config/app.php hardcodes it; there is no APP_CIPHER in PHP.
                'cipher' => (string) config('app.cipher', 'AES-256-CBC'),
            ],
            'secrets' => self::SECRETS,
            'session' => $this->session(),
            'redis' => $this->redis(),
            'cache' => $this->cache(),
            'database' => $this->database(),
            'auth' => $this->auth(),
            'sanctum' => $this->sanctum(),
            'queue' => $this->queue(),
            'ai' => $this->ai(),
        ];

        $manifest['hash'] = self::hash($manifest);

        return $manifest;
    }

    /** The JSON the manifest file holds. */
    public function json(): string
    {
        return json_encode($this->build(), JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n";
    }

    /**
     * Writes the manifest unless the file already holds the same content.
     *
     * @return bool Whether the file changed.
     */
    public function write(?string $path = null): bool
    {
        $path ??= $this->path();
        $json = $this->json();

        if (is_file($path) && file_get_contents($path) === $json) {
            return false;
        }

        File::ensureDirectoryExists(dirname($path));
        file_put_contents($path, $json);

        return true;
    }

    /**
     * The hash of the written manifest, or null when there is none or it can't be read.
     */
    public function writtenHash(?string $path = null): ?string
    {
        $path ??= $this->path();

        try {
            $manifest = json_decode((string) @file_get_contents($path), true, 64, JSON_THROW_ON_ERROR);
        } catch (Throwable) {
            return null;
        }

        return is_array($manifest) && is_string($manifest['hash'] ?? null) ? $manifest['hash'] : null;
    }

    /** "sha256:" and the SHA-256 of the manifest's JSON without its hash. */
    public static function hash(array $manifest): string
    {
        unset($manifest['hash']);

        return 'sha256:'.hash('sha256', json_encode($manifest, JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR));
    }

    /** @return array<string, mixed> */
    protected function session(): array
    {
        $driver = (string) config('session.driver');
        $store = config('session.store');

        return [
            'driver' => $driver,
            'lifetime' => (int) config('session.lifetime'),
            'expire_on_close' => (bool) config('session.expire_on_close'),
            'encrypt' => (bool) config('session.encrypt'),
            // SessionManager reads it with a 'php' default (Illuminate/Session/SessionManager.php).
            'serialization' => (string) config('session.serialization', 'php'),
            'files' => $driver === 'file' ? (realpath((string) config('session.files')) ?: config('session.files')) : null,
            'connection' => config('session.connection'),
            'table' => (string) config('session.table', 'sessions'),
            'store' => $store,
            // SessionManager::createCacheHandler overrides the store's prefix with session.prefix.
            'cache_prefix' => in_array($driver, ['redis', 'memcached', 'dynamodb', 'apc'], true)
                ? (string) (config('session.prefix') ?: config('cache.stores.'.($store ?? $driver).'.prefix', config('cache.prefix', '')))
                : null,
            'cookie' => (string) config('session.cookie'),
            'path' => (string) config('session.path', '/'),
            'domain' => config('session.domain'),
            'secure' => (bool) config('session.secure'),
            'http_only' => (bool) config('session.http_only', true),
            'same_site' => config('session.same_site'),
            'partitioned' => (bool) config('session.partitioned', false),
        ];
    }

    /** @return array<string, mixed> */
    protected function redis(): array
    {
        $connection = function (string $name): ?array {
            $config = config("database.redis.$name");
            if (! is_array($config)) {
                return null;
            }

            return [
                'url' => isset($config['url']) && $config['url'] !== '' ? self::withoutPassword((string) $config['url']) : null,
                'scheme' => $config['scheme'] ?? null,
                'host' => isset($config['host']) ? (string) $config['host'] : null,
                'port' => isset($config['port']) ? (int) $config['port'] : null,
                'username' => $config['username'] ?? null,
                'database' => (int) ($config['database'] ?? 0),
            ];
        };

        // default and cache, plus the redis cache stores' value and lock connections, so Rust can
        // reach every connection a store or its locks use.
        $names = ['default', 'cache'];
        foreach ($this->cacheStores() as $store) {
            if ($store['driver'] === 'redis') {
                array_push($names, $store['connection'], $store['lock_connection']);
            }
        }
        // Horizon's keys live on horizon.use, which Rust needs to reach as well.
        if ($horizon = $this->horizon()) {
            $names[] = $horizon['connection'];
        }
        $names = array_values(array_unique(array_filter($names)));

        return [
            'client' => (string) config('database.redis.client', 'phpredis'),
            'prefix' => (string) config('database.redis.options.prefix', ''),
            'connections' => array_filter(array_map($connection, array_combine($names, $names))),
        ];
    }

    /** @return array<string, mixed> */
    protected function database(): array
    {
        $default = (string) config('database.default');
        $names = array_unique(array_filter([
            $default,
            config('session.connection'),
            config('queue.connections.database.connection'),
            ...array_map(fn ($store) => $store['driver'] === 'database' ? $store['connection'] : null, $this->cacheStores()),
            ...array_map(fn ($store) => $store['driver'] === 'database' ? $store['lock_connection'] : null, $this->cacheStores()),
            $this->ai()['connection'] ?? null,
        ]));

        $connections = [];
        foreach ($names as $name) {
            $config = config("database.connections.$name");
            if (! is_array($config)) {
                continue;
            }

            $connections[$name] = [
                'driver' => $config['driver'] ?? null,
                'database' => ($config['driver'] ?? null) === 'sqlite' && is_string($config['database'] ?? null) && $config['database'] !== ':memory:'
                    ? (realpath($config['database']) ?: $config['database'])
                    : ($config['database'] ?? null),
                'host' => $config['host'] ?? null,
                'port' => isset($config['port']) ? (int) $config['port'] : null,
                'username' => $config['username'] ?? null,
                'prefix' => (string) ($config['prefix'] ?? ''),
            ];
        }

        return ['default' => $default, 'connections' => $connections];
    }

    /** @return array<string, mixed> */
    protected function cache(): array
    {
        return [
            'default' => config('cache.default'),
            'prefix' => (string) config('cache.prefix', ''),
            // RateLimiter's store (CacheServiceProvider: cache.limiter, else the default store).
            'limiter' => config('cache.limiter'),
            'stores' => $this->cacheStores(),
        ];
    }

    /**
     * The database and redis cache stores, the two drivers the Rust app can read. A store's
     * own prefix wins over cache.prefix (CacheManager::getPrefix).
     *
     * @return array<string, array<string, mixed>>
     */
    protected function cacheStores(): array
    {
        $stores = [];
        foreach ((array) config('cache.stores', []) as $name => $config) {
            $driver = $config['driver'] ?? null;
            if (! in_array($driver, ['database', 'redis'], true)) {
                continue;
            }

            $connection = $config['connection'] ?? ($driver === 'redis' ? 'default' : null);

            $stores[$name] = [
                'driver' => $driver,
                'connection' => $connection,
                'table' => $driver === 'database' ? (string) ($config['table'] ?? 'cache') : null,
                'prefix' => isset($config['prefix']) ? (string) $config['prefix'] : null,
                // CacheManager::createRedisDriver and createDatabaseDriver: locks use lock_connection,
                // else the store's connection, and the database store's lock_table and lock_timeout.
                'lock_connection' => $config['lock_connection'] ?? $connection,
                'lock_table' => $driver === 'database' ? (string) ($config['lock_table'] ?? 'cache_locks') : null,
                'lock_timeout' => $driver === 'database' ? (int) ($config['lock_timeout'] ?? 86400) : null,
            ];
        }

        return $stores;
    }

    /** @return array<string, mixed> */
    protected function auth(): array
    {
        $guard = (string) config('auth.defaults.guard', 'web');
        $provider = config("auth.guards.$guard.provider");
        $providerConfig = config("auth.providers.$provider", []);
        $model = $providerConfig['model'] ?? null;

        $table = $providerConfig['table'] ?? null;
        if ($table === null && is_string($model) && class_exists($model)) {
            try {
                $table = (new $model)->getTable();
            } catch (Throwable) {
                $table = null;
            }
        }

        return [
            'guard' => $guard,
            'driver' => config("auth.guards.$guard.driver"),
            'provider' => $provider,
            'model' => $model,
            'table' => $table,
            // AuthServiceProvider passes it to RequirePassword, which takes three hours for null or 0.
            'password_timeout' => (int) (config('auth.password_timeout') ?: 10800),
        ];
    }

    /** @return array<string, mixed>|null */
    public function sanctum(): ?array
    {
        if (! class_exists(\Laravel\Sanctum\Sanctum::class) || ! is_array(config('sanctum'))) {
            return null;
        }

        return [
            'stateful' => array_values(array_filter((array) config('sanctum.stateful', []))),
            'guard' => (array) config('sanctum.guard', ['web']),
            'expiration' => config('sanctum.expiration'),
            'token_prefix' => (string) config('sanctum.token_prefix', ''),
            // PersonalAccessToken::tokenable is a morphTo, so tokens name the model's morph class.
            'tokenable_type' => $this->userMorphClass(),
        ];
    }

    /**
     * Where laravel/ai stores conversations (Laravel\Ai\Storage\DatabaseConversationStore and
     * Laravel\Ai\Models\Conversation), or null when it isn't installed.
     *
     * @return array<string, mixed>|null
     */
    public function ai(): ?array
    {
        if (! class_exists(\Laravel\Ai\AiServiceProvider::class)) {
            return null;
        }

        return [
            'connection' => config('ai.conversations.connection'),
            'conversations_table' => (string) config('ai.conversations.tables.conversations', 'agent_conversations'),
            'messages_table' => (string) config('ai.conversations.tables.messages', 'agent_conversation_messages'),
            'participant_type' => $this->userMorphClass(),
        ];
    }

    /** The morph class of the default guard's users, such as App\Models\User. */
    protected function userMorphClass(): ?string
    {
        $model = config('auth.providers.'.config('auth.guards.'.config('auth.defaults.guard', 'web').'.provider').'.model');
        if (! is_string($model) || ! class_exists($model)) {
            return null;
        }

        try {
            return (new $model)->getMorphClass();
        } catch (Throwable) {
            return $model;
        }
    }

    /** @return array<string, mixed> */
    protected function queue(): array
    {
        $connections = [];
        foreach ((array) config('queue.connections', []) as $name => $config) {
            if (! in_array($config['driver'] ?? null, ['database', 'redis'], true)) {
                continue;
            }

            $connections[$name] = array_filter([
                'driver' => $config['driver'],
                'connection' => $config['connection'] ?? null,
                'table' => $config['table'] ?? null,
                'queue' => $config['queue'] ?? 'default',
            ], fn ($value) => $value !== null);
        }

        return [
            'default' => (string) config('queue.default'),
            'connections' => $connections,
            'failed_table' => config('queue.failed.table'),
            'rust' => config('oxidize.rust_queue'),
            'horizon' => $this->horizon(),
        ];
    }

    /**
     * Horizon's settings when it is installed and configured, so Rust pushes show up on its
     * dashboard. Horizon::use() replaces the Redis prefix on its connection with horizon.prefix.
     *
     * @return array<string, mixed>|null
     */
    protected function horizon(): ?array
    {
        // Horizon's service provider merges config/horizon.php, so the config is there when it runs...
        if (! is_array(config('horizon'))) {
            return null;
        }

        return [
            'prefix' => (string) (config('horizon.prefix') ?: 'horizon:'),
            'connection' => (string) config('horizon.use', 'default'),
            'trim_pending' => (int) config('horizon.trim.pending', 60),
            'silenced' => in_array(HandleRustMessage::class, (array) config('horizon.silenced', []), true),
        ];
    }

    /** A URL with its password removed: the Rust app reads REDIS_PASSWORD instead. */
    protected static function withoutPassword(string $url): string
    {
        return preg_replace('#^([a-z][a-z0-9+.-]*://)([^:@/]*):[^@/]*@#i', '$1$2@', $url) ?? $url;
    }
}
