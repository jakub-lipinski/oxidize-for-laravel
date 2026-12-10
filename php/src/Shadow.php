<?php

namespace Oxidize;

use Illuminate\Contracts\Cache\Repository;
use Illuminate\Http\Request;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Str;
use Psr\Http\Message\ResponseInterface;
use Symfony\Component\HttpFoundation\Response;

/**
 * Compares a PHP response with the Rust app's answer to the same request, and keeps per-route
 * results in the cache for `php artisan oxidize:shadow`.
 */
class Shadow
{
    /** Marks a copied request. The Rust crate checks the same signature (src/shadow.rs). */
    public const HEADER = 'X-Oxidize-Shadow';

    /** How many differences one comparison keeps. */
    public const MAX_DIFFERENCES = 20;

    /** The routes with results, under this cache key. */
    protected const ROUTES_KEY = 'oxidize:shadow:routes';

    /**
     * `<unix time>.<hex HMAC-SHA256 of "oxidize-shadow-v1\n<time>\n<path and query>">`, keyed
     * with APP_KEY as written, like the doctor's probe signature.
     */
    public function signature(string $pathAndQuery, ?int $time = null): string
    {
        $time ??= time();

        return $time.'.'.hash_hmac('sha256', "oxidize-shadow-v1\n{$time}\n{$pathAndQuery}", (string) config('app.key'));
    }

    /** The route's URI pattern, such as "products/{product}", or the path without a route. */
    public function routeKey(Request $request): string
    {
        return $request->route()?->uri() ?? $request->path();
    }

    /**
     * What differs between the two responses: the status, a redirect's Location, then the JSON
     * documents value by value, or else the bodies byte for byte.
     *
     * @param  list<string>  $ignore  JSON paths in dot notation, with "*" for any segment.
     * @return array<string, array{php: mixed, rust: mixed}>
     */
    public function compare(Response $php, ResponseInterface $rust, array $ignore = []): array
    {
        $differences = [];

        if ($php->getStatusCode() !== $rust->getStatusCode()) {
            $differences['status'] = ['php' => $php->getStatusCode(), 'rust' => $rust->getStatusCode()];
        }

        if ($php->isRedirection() || ($rust->getStatusCode() >= 300 && $rust->getStatusCode() < 400)) {
            $phpLocation = $php->headers->get('Location');
            $rustLocation = $rust->getHeaderLine('Location') ?: null;
            if ($this->location($phpLocation) !== $this->location($rustLocation)) {
                $differences['location'] = ['php' => $phpLocation, 'rust' => $rustLocation];
            }

            return $differences;
        }

        $phpBody = (string) $php->getContent();
        $rustBody = (string) $rust->getBody();
        $phpJson = $this->json($php->headers->get('Content-Type'), $phpBody);
        $rustJson = $this->json($rust->getHeaderLine('Content-Type'), $rustBody);

        if ($phpJson !== null && $rustJson !== null) {
            $this->compareJson($phpJson[0], $rustJson[0], '', $ignore, $differences);

            return $differences;
        }

        if ($phpJson !== null || $rustJson !== null) {
            $differences['content-type'] = [
                'php' => $php->headers->get('Content-Type'),
                'rust' => $rust->getHeaderLine('Content-Type') ?: null,
            ];
        } elseif ($phpBody !== $rustBody) {
            $differences['body'] = ['php' => strlen($phpBody).' bytes', 'rust' => strlen($rustBody).' bytes'];
        }

        return $differences;
    }

    /**
     * Adds one comparison to the route's results.
     *
     * @param  array<string, array{php: mixed, rust: mixed}>  $differences
     */
    public function record(string $route, array $differences, float $phpSeconds, float $rustSeconds): void
    {
        $key = $this->key($route);
        $this->remember($route);

        $this->bump("{$key}:compared");
        $this->bump($differences === [] ? "{$key}:matched" : "{$key}:mismatched");
        $this->bump("{$key}:php_ms", (int) round($phpSeconds * 1000));
        $this->bump("{$key}:rust_ms", (int) round($rustSeconds * 1000));

        if ($differences !== []) {
            $this->cache()->forever("{$key}:last", [
                'at' => now()->toIso8601String(),
                'paths' => array_keys($differences),
            ]);
        }
    }

    /** Counts a copy that never got an answer, such as when Rust isn't running. */
    public function recordError(string $route, string $error): void
    {
        $key = $this->key($route);
        $this->remember($route);

        $this->bump("{$key}:errors");
        $this->cache()->forever("{$key}:last_error", ['at' => now()->toIso8601String(), 'error' => Str::limit($error, 200)]);
    }

    /**
     * The results per route.
     *
     * @return array<string, array{compared: int, matched: int, mismatched: int, errors: int, php_ms: ?float, rust_ms: ?float, last: ?array, last_error: ?array}>
     */
    public function stats(): array
    {
        $cache = $this->cache();
        $stats = [];

        foreach ((array) $cache->get(self::ROUTES_KEY, []) as $route) {
            $key = $this->key($route);
            $compared = (int) $cache->get("{$key}:compared", 0);

            $stats[$route] = [
                'compared' => $compared,
                'matched' => (int) $cache->get("{$key}:matched", 0),
                'mismatched' => (int) $cache->get("{$key}:mismatched", 0),
                'errors' => (int) $cache->get("{$key}:errors", 0),
                'php_ms' => $compared > 0 ? (int) $cache->get("{$key}:php_ms", 0) / $compared : null,
                'rust_ms' => $compared > 0 ? (int) $cache->get("{$key}:rust_ms", 0) / $compared : null,
                'last' => $cache->get("{$key}:last"),
                'last_error' => $cache->get("{$key}:last_error"),
            ];
        }

        ksort($stats);

        return $stats;
    }

    /** Forgets every result. */
    public function reset(): void
    {
        $cache = $this->cache();

        foreach ((array) $cache->get(self::ROUTES_KEY, []) as $route) {
            $key = $this->key($route);
            foreach (['compared', 'matched', 'mismatched', 'errors', 'php_ms', 'rust_ms', 'last', 'last_error'] as $suffix) {
                $cache->forget("{$key}:{$suffix}");
            }
        }

        $cache->forget(self::ROUTES_KEY);
    }

    /**
     * The decoded JSON document in a JSON response, wrapped so that a JSON null still counts.
     *
     * @return array{0: mixed}|null
     */
    protected function json(?string $contentType, string $body): ?array
    {
        if ($contentType === null || ! Str::contains(strtolower($contentType), ['/json', '+json'])) {
            return null;
        }

        try {
            return [json_decode($body, true, 512, JSON_THROW_ON_ERROR)];
        } catch (\JsonException) {
            return null;
        }
    }

    /**
     * @param  list<string>  $ignore
     * @param  array<string, array{php: mixed, rust: mixed}>  $differences
     */
    protected function compareJson(mixed $php, mixed $rust, string $path, array $ignore, array &$differences): void
    {
        if (count($differences) >= self::MAX_DIFFERENCES) {
            return;
        }

        if ($path !== '' && Str::is($ignore, $path)) {
            return;
        }

        if (is_array($php) && is_array($rust)) {
            // A list and an object differ even when both are empty in PHP...
            if (array_is_list($php) !== array_is_list($rust) && $php !== [] && $rust !== []) {
                $differences[$path ?: '(root)'] = ['php' => $this->describe($php), 'rust' => $this->describe($rust)];

                return;
            }

            foreach (array_unique([...array_keys($php), ...array_keys($rust)]) as $key) {
                $child = $path === '' ? (string) $key : "{$path}.{$key}";

                if (! array_key_exists($key, $php) || ! array_key_exists($key, $rust)) {
                    if (! Str::is($ignore, $child)) {
                        $differences[$child] = [
                            'php' => array_key_exists($key, $php) ? $this->describe($php[$key]) : '(missing)',
                            'rust' => array_key_exists($key, $rust) ? $this->describe($rust[$key]) : '(missing)',
                        ];
                    }

                    continue;
                }

                $this->compareJson($php[$key], $rust[$key], $child, $ignore, $differences);
            }

            return;
        }

        // 12 and 12.0 are the same JSON number...
        $same = is_numeric($php) && is_numeric($rust) && ! is_string($php) && ! is_string($rust)
            ? $php == $rust
            : $php === $rust;

        if (! $same) {
            $differences[$path ?: '(root)'] = ['php' => $this->describe($php), 'rust' => $this->describe($rust)];
        }
    }

    /**
     * A redirect target without its scheme and host: PHP's redirect() writes absolute URLs,
     * while Laravel Rust's Redirect::to() keeps the path it was given.
     */
    protected function location(?string $location): ?string
    {
        if ($location === null || ! preg_match('#^[a-z][a-z0-9+.-]*://[^/]+(.*)$#i', $location, $match)) {
            return $location;
        }

        return $match[1] === '' ? '/' : $match[1];
    }

    protected function describe(mixed $value): mixed
    {
        return is_array($value) ? (array_is_list($value) ? 'list of '.count($value) : 'object') : $value;
    }

    /** The database store's increment() skips a missing key, so it is added first. */
    protected function bump(string $key, int $by = 1): void
    {
        $this->cache()->add($key, 0, now()->addDays(30));
        $this->cache()->increment($key, $by);
    }

    protected function remember(string $route): void
    {
        $routes = (array) $this->cache()->get(self::ROUTES_KEY, []);
        if (! in_array($route, $routes, true)) {
            $routes[] = $route;
            $this->cache()->forever(self::ROUTES_KEY, $routes);
        }
    }

    protected function key(string $route): string
    {
        return 'oxidize:shadow:'.sha1($route);
    }

    protected function cache(): Repository
    {
        return Cache::store(config('oxidize.shadow.cache_store'));
    }
}
