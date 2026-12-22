<?php

namespace Oxidize;

use Illuminate\Support\Str;

/**
 * Edits to the Rust app's source that both oxidize:install and oxidize:doctor --fix make.
 */
class RustApp
{
    /** Whether src/app.rs registers OxidizeServiceProvider. */
    public static function hasProvider(string $rust): bool
    {
        $file = $rust.'/src/app.rs';

        return is_file($file) && str_contains((string) file_get_contents($file), 'OxidizeServiceProvider');
    }

    /**
     * Registers OxidizeServiceProvider and PhpAuthServiceProvider::<User> in src/app.rs, inside
     * an existing with_providers() or in a new one after Application::configure().
     *
     * @return bool Whether the file changed.
     */
    public static function registerProviders(string $rust): bool
    {
        $file = $rust.'/src/app.rs';
        if (! is_file($file) || self::hasProvider($rust)) {
            return false;
        }

        $source = (string) file_get_contents($file);
        $providers = "providers.add(oxidize_laravel::OxidizeServiceProvider);\n"
            ."            providers.add(oxidize_laravel::PhpAuthServiceProvider::<User>::new());";

        if (preg_match('/\.with_providers\(\|(\w+)(?:, *_)?\|\s*\{/', $source, $match, PREG_OFFSET_CAPTURE)) {
            $insert = $match[0][1] + strlen($match[0][0]);
            $source = substr($source, 0, $insert)."\n            ".str_replace('providers.', $match[1][0].'.', $providers).substr($source, $insert);
        } else {
            $source = preg_replace(
                '/Application::configure\(\)\n/',
                "Application::configure()\n        .with_providers(|providers| {\n            $providers\n        })\n",
                $source,
                1,
            );
        }

        if (! str_contains($source, 'use crate::models::User;')) {
            $source = preg_replace('/^(use [^\n]+;\n)(?!use )/m', "$1use crate::models::User;\n", $source, 1);
        }

        file_put_contents($file, $source);

        return true;
    }

    /**
     * The Rust app's .env as key/value pairs, or [] without one.
     *
     * @return array<string, string|null>
     */
    public static function env(string $rust): array
    {
        $file = $rust.'/.env';
        if (! is_file($file)) {
            return [];
        }

        try {
            return \Dotenv\Dotenv::parse((string) file_get_contents($file));
        } catch (\Throwable) {
            return [];
        }
    }

    /**
     * The Rust app's own settings, written by oxidize:install and, on a server without
     * rust/.env, by oxidize:deploy: the PHP app's key and database, and a session, cache and
     * queue of its own so it never writes Rust payloads into the PHP tables. Once written,
     * rust/.env belongs to you: only $force writes these again.
     *
     * @return bool Whether the file changed.
     */
    public static function connectEnv(string $rust, bool $force = false): bool
    {
        $marker = '# Connected to the PHP app by php artisan oxidize:install';
        if (is_file($rust.'/.env') && str_contains((string) file_get_contents($rust.'/.env'), $marker) && ! $force) {
            return false;
        }

        $connection = config('database.connections.'.config('database.default'));
        $changed = self::setEnv($rust, [
            // Secrets under the PHP app's own names, so both apps decrypt each other's cookies...
            'APP_KEY' => (string) config('app.key'),
            'APP_PREVIOUS_KEYS' => implode(',', (array) config('app.previous_keys', [])),
            'APP_URL' => (string) config('app.url'),
            'DB_CONNECTION' => match ($connection['driver'] ?? 'sqlite') {
                'mysql', 'mariadb' => 'mysql',
                'pgsql' => 'postgres',
                default => 'sqlite',
            },
            'DATABASE_URL' => self::databaseUrl($connection),
            'REDIS_URL' => self::redisUrl(),
            'SESSION_DRIVER' => 'cookie',
            'SESSION_COOKIE' => config('session.cookie').'-rust',
            'CACHE_STORE' => 'memory',
            'QUEUE_CONNECTION' => 'sync',
            'DB_QUEUE_FAILED_TABLE' => 'oxidize_failed_jobs',
        ]);

        $env = (string) file_get_contents($rust.'/.env');
        if (! str_contains($env, $marker)) {
            file_put_contents($rust.'/.env', "$marker\n$env");
            $changed = true;
        }

        return $changed;
    }

    /**
     * Sets KEY=value lines in rust/.env, starting from .env.example when it doesn't exist.
     *
     * @param  array<string, string>  $settings
     * @return bool Whether the file changed.
     */
    public static function setEnv(string $rust, array $settings): bool
    {
        $file = $rust.'/.env';
        if (! is_file($file)) {
            copy($rust.'/.env.example', $file);
        }

        $original = $env = (string) file_get_contents($file);
        foreach ($settings as $key => $value) {
            $line = $key.'='.self::envValue($value);
            $env = preg_match("/^$key=.*$/m", $env)
                ? preg_replace("/^$key=.*$/m", addcslashes($line, '\\$'), $env, 1)
                : rtrim($env)."\n$line\n";
        }
        if ($env === $original) {
            return false;
        }
        file_put_contents($file, $env);

        return true;
    }

    private static function databaseUrl(array $connection): string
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

    /** The default Redis connection as a URL the Rust client reads: redis://, or rediss:// for TLS. */
    private static function redisUrl(): string
    {
        $redis = (array) config('database.redis.default');
        if (! empty($redis['url'])) {
            $url = (string) $redis['url'];

            return str_contains($url, '://')
                ? self::redisScheme(Str::before($url, '://')).'://'.Str::after($url, '://')
                : $url;
        }

        $credentials = '';
        if (($redis['password'] ?? '') !== '' && $redis['password'] !== null) {
            $credentials = rawurlencode((string) ($redis['username'] ?? '')).':'.rawurlencode((string) $redis['password']).'@';
        }

        // phpredis takes the scheme from the scheme option or the host (PhpRedisConnector::formatHost)...
        $host = (string) ($redis['host'] ?? '127.0.0.1');
        $scheme = str_contains($host, '://') ? Str::before($host, '://') : ($redis['scheme'] ?? 'tcp');

        return sprintf('%s://%s%s:%s', self::redisScheme($scheme), $credentials, Str::after($host, '://'), $redis['port'] ?? 6379);
    }

    private static function redisScheme(string $scheme): string
    {
        return in_array(strtolower($scheme), ['tls', 'rediss', 'valkeys'], true) ? 'rediss' : 'redis';
    }

    private static function envValue(string $value): string
    {
        return preg_match('/[\s#"\'$]/', $value) ? '"'.addcslashes($value, '"\\$').'"' : $value;
    }

    /** The oxidize-laravel version in the Rust app's Cargo.lock, or null. */
    public static function crateVersion(string $rust): ?string
    {
        $lock = @file_get_contents($rust.'/Cargo.lock');
        if ($lock !== false && preg_match('/name = "oxidize-laravel"\nversion = "([^"]+)"/', $lock, $match)) {
            return $match[1];
        }

        return null;
    }
}
