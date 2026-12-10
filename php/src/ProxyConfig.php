<?php

namespace Oxidize;

use InvalidArgumentException;

/**
 * Reverse proxy rules that send the Rust app's routes to Rust and everything else to PHP, built
 * from `laravel route:list --json` in the Rust app.
 *
 * Route URIs follow Laravel for Rust's router (laravel-rust-http, routing/pattern.rs and
 * routing/router.rs): `{name}` and `{name:field}` match one segment, text may come before a
 * parameter in its segment (`user-{id}`), `{*name}` matches the rest of the path, trailing
 * `{name?}` segments are optional, `{{` and `}}` are literal braces, and a request's trailing
 * slash is ignored. Proxies route by path, so a path belongs to one app whatever the method.
 */
class ProxyConfig
{
    public const SERVERS = ['nginx', 'caddy', 'traefik'];

    /**
     * @param  list<array{methods?: list<string>, uri: string, domain?: ?string, handler?: string}>  $routes
     */
    public function __construct(
        protected array $routes,
        protected string $rustUpstream = 'http://127.0.0.1:8000',
        protected string $phpUpstream = 'fastcgi://127.0.0.1:9000',
        protected string $serverName = 'localhost',
        protected string $root = '/var/www/html/public',
        protected bool $includeFramework = false,
    ) {}

    /**
     * The routes that go to Rust, and the ones left out with the reason.
     *
     * @return array{0: list<array{uri: string, domain: ?string, methods: list<string>, regex: string, exact: ?string}>, 1: list<array{uri: string, reason: string}>}
     */
    public function partition(): array
    {
        $included = [];
        $skipped = [];

        foreach ($this->routes as $route) {
            $uri = (string) $route['uri'];
            $handler = (string) ($route['handler'] ?? '');

            // Front-door mode adds a catch-all route next to its fallback (Laravel for Rust 0.3
            // fallbacks answer only GET and HEAD).
            if (str_contains($uri, '{fallback}') || $handler === 'oxidize_laravel::front_door::proxy') {
                $skipped[] = ['uri' => $uri, 'reason' => 'fallback: unmatched paths go to PHP'];

                continue;
            }
            if (! $this->includeFramework && str_starts_with($handler, 'laravel::')) {
                $skipped[] = ['uri' => $uri, 'reason' => "framework route ($handler); add --include-framework to send it to Rust"];

                continue;
            }

            $included[] = [
                'uri' => $uri,
                'domain' => $route['domain'] ?? null,
                'methods' => array_values(array_diff($route['methods'] ?? [], ['HEAD'])),
                'regex' => self::pathRegex($uri),
                'exact' => self::exactPath($uri),
            ];
        }

        usort($included, fn ($a, $b) => [$a['domain'] ?? '', $a['uri']] <=> [$b['domain'] ?? '', $b['uri']]);

        return [$included, $skipped];
    }

    public function render(string $server): string
    {
        return match ($server) {
            'nginx' => $this->nginx(),
            'caddy' => $this->caddy(),
            'traefik' => $this->traefik(),
            default => throw new InvalidArgumentException("Unknown server [$server]. Use one of: ".implode(', ', self::SERVERS).'.'),
        };
    }

    /**
     * A regex anchored on both ends that matches the paths a route answers, with or without a
     * trailing slash. The same syntax works in PCRE (Nginx) and RE2 (Caddy, Traefik).
     */
    public static function pathRegex(string $uri): string
    {
        $segments = array_values(array_filter(explode('/', trim($uri, '/')), fn ($segment) => $segment !== ''));
        if ($segments === []) {
            return '^/$';
        }

        $regex = '';
        $optional = 0;
        foreach ($segments as $segment) {
            if (preg_match('/^\{(\w+)\?\}$/', $segment)) {
                $regex .= '(?:/[^/]+';
                $optional++;

                continue;
            }

            $regex .= '/'.self::segmentRegex($segment);
        }
        $regex .= str_repeat(')?', $optional);

        // A wildcard already takes any trailing slash...
        return str_ends_with($regex, '.+') ? "^$regex$" : "^$regex/?$";
    }

    /** The path of a route without parameters, or null. */
    public static function exactPath(string $uri): ?string
    {
        if (preg_match('/(?<!\{)\{(?!\{)/', str_replace(['{{', '}}'], '', $uri))) {
            return null;
        }

        $path = '/'.trim(str_replace(['{{', '}}'], ['{', '}'], $uri), '/');

        return $path;
    }

    private static function segmentRegex(string $segment): string
    {
        $regex = '';
        $length = strlen($segment);
        for ($i = 0; $i < $length; $i++) {
            $char = $segment[$i];
            if (($char === '{' || $char === '}') && ($segment[$i + 1] ?? null) === $char) {
                $regex .= '\\'.$char;
                $i++;

                continue;
            }
            if ($char === '{') {
                $end = strpos($segment, '}', $i);
                $name = substr($segment, $i + 1, $end - $i - 1);
                $regex .= str_starts_with($name, '*') ? '.+' : '[^/]+';
                $i = $end;

                continue;
            }
            $regex .= self::escape($char);
        }

        return $regex;
    }

    private static function escape(string $text): string
    {
        return preg_replace('/[.\\\\+*?\[\]^$(){}|#]/', '\\\\$0', $text);
    }

    /** A domain pattern such as `{account}.example.com` as an anchored host regex. */
    private static function hostRegex(string $domain): string
    {
        $parts = preg_split('/(\{\w+\})/', $domain, -1, PREG_SPLIT_DELIM_CAPTURE | PREG_SPLIT_NO_EMPTY);

        return '^'.implode('', array_map(fn ($part) => preg_match('/^\{\w+\}$/', $part) ? '[^.]+' : self::escape($part), $parts)).'$';
    }

    /** @return array<string, list<array>> Routes by domain, '' for any host. */
    private function byDomain(array $routes): array
    {
        $groups = [];
        foreach ($routes as $route) {
            $groups[$route['domain'] ?? ''][] = $route;
        }
        ksort($groups);

        return $groups;
    }

    private function header(string $comment): string
    {
        [$included, $skipped] = $this->partition();
        $lines = [
            "Generated by php artisan oxidize:proxy from the Rust app's routes. Regenerate it after",
            'adding or removing a Rust route. Rust: '.$this->rustUpstream.'  PHP: '.$this->phpUpstream,
            '',
            'Rust routes:',
        ];
        foreach ($included as $route) {
            $lines[] = '  '.($route['domain'] ? $route['domain'].' ' : '').$route['uri'].'  ['.implode(', ', $route['methods']).']';
        }
        if ($included === []) {
            $lines[] = '  (none: every request goes to PHP)';
        }
        if ($skipped !== []) {
            $lines[] = 'Left to PHP:';
            foreach ($skipped as $route) {
                $lines[] = '  '.$route['uri'].' ('.$route['reason'].')';
            }
        }

        return implode("\n", array_map(fn ($line) => rtrim("$comment $line"), $lines))."\n";
    }

    private function nginx(): string
    {
        [$included] = $this->partition();
        [$phpKind, $php] = self::phpUpstream($this->phpUpstream);
        $proxyHeaders = "        proxy_http_version 1.1;\n"
            ."        proxy_set_header Connection \$connection_upgrade;\n"
            ."        proxy_set_header Upgrade \$http_upgrade;\n"
            ."        proxy_set_header Host \$host;\n"
            ."        proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;\n"
            ."        proxy_set_header X-Forwarded-Proto \$scheme;\n"
            ."        proxy_set_header X-Forwarded-Host \$host;\n";

        $out = $this->header('#');
        $out .= "\n# Keeps WebSocket upgrades working through the proxy.\nmap \$http_upgrade \$connection_upgrade {\n    default upgrade;\n    ''      '';\n}\n";
        $out .= "\nupstream oxidize_rust {\n    server ".self::hostPort($this->rustUpstream).";\n    keepalive 16;\n}\n";
        if ($phpKind === 'http') {
            $out .= "\nupstream oxidize_php {\n    server ".self::hostPort($php).";\n    keepalive 16;\n}\n";
        }

        $out .= "\nserver {\n    listen 80;\n    server_name {$this->serverName};\n";
        if ($phpKind !== 'http') {
            $out .= "    root {$this->root};\n    index index.php;\n";
        }
        $out .= "    charset utf-8;\n    client_max_body_size 64m;\n";

        foreach ($this->byDomain($included) as $domain => $routes) {
            $alternation = implode('|', array_map(fn ($route) => substr($route['regex'], 1, -1), $routes));
            if ($domain !== '') {
                $out .= "\n    # Routes on $domain belong in a server block with that server_name:\n";
                $out .= "    #   location ~ \"^(?:$alternation)$\" { proxy_pass http://oxidize_rust; }\n";

                continue;
            }

            // A regex location wins over the prefix location below, and comes before PHP's own
            // regex locations, which nginx checks in order...
            $out .= "\n    # Rust\n    location ~ \"^(?:$alternation)$\" {\n        proxy_pass http://oxidize_rust;\n$proxyHeaders    }\n";
        }

        $out .= "\n    # PHP\n";
        if ($phpKind === 'http') {
            $out .= "    location / {\n        proxy_pass http://oxidize_php;\n$proxyHeaders    }\n";
        } else {
            $fastcgi = $phpKind === 'unix' ? "unix:$php" : $php;
            $out .= "    location / {\n        try_files \$uri \$uri/ /index.php?\$query_string;\n    }\n\n";
            $out .= "    location ~ ^/index\\.php(/|$) {\n        fastcgi_pass $fastcgi;\n        fastcgi_param SCRIPT_FILENAME \$realpath_root\$fastcgi_script_name;\n        include fastcgi_params;\n        fastcgi_hide_header X-Powered-By;\n    }\n\n";
            $out .= "    location ~ /\\.(?!well-known).* {\n        deny all;\n    }\n";
        }
        $out .= "}\n";

        return $out;
    }

    private function caddy(): string
    {
        [$included] = $this->partition();
        $out = $this->header('#');
        $out .= "\n{$this->serverName} {\n";

        $name = 0;
        foreach ($this->byDomain($included) as $domain => $routes) {
            $matcher = $domain === '' ? '@rust' : '@rust_'.(++$name);
            $alternation = implode('|', array_map(fn ($route) => substr($route['regex'], 1, -1), $routes));
            $out .= "\t$matcher {\n";
            if ($domain !== '') {
                $out .= "\t\theader_regexp host Host ".self::hostRegex($domain)."\n";
            }
            $out .= "\t\tpath_regexp rust ^(?:$alternation)$\n\t}\n";
            // Laravel for Rust closes connections idle for 75 seconds (SERVER_IDLE_TIMEOUT). Caddy keeps
            // them for 2 minutes, so a request could go out on a connection Rust is closing and fail
            // with a 502. Nginx's upstream keepalive_timeout is already 60 seconds.
            $out .= "\thandle $matcher {\n\t\treverse_proxy ".self::caddyUpstream($this->rustUpstream)." {\n"
                ."\t\t\ttransport http {\n\t\t\t\tkeepalive 60s\n\t\t\t}\n\t\t}\n\t}\n\n";
        }

        [$phpKind, $php] = self::phpUpstream($this->phpUpstream);
        $out .= "\thandle {\n";
        if ($phpKind === 'http') {
            $out .= "\t\treverse_proxy ".self::caddyUpstream($php)."\n";
        } else {
            $out .= "\t\troot * {$this->root}\n\t\tphp_fastcgi ".($phpKind === 'unix' ? "unix/$php" : $php)."\n\t\tfile_server\n";
        }
        $out .= "\t}\n}\n";

        return $out;
    }

    private function traefik(): string
    {
        [$included] = $this->partition();
        [$phpKind, $php] = self::phpUpstream($this->phpUpstream);
        if ($phpKind !== 'http') {
            throw new InvalidArgumentException('Traefik proxies HTTP only. Pass --php-upstream=http://... (for example Nginx or FrankenPHP in front of PHP-FPM).');
        }

        $out = $this->header('#');
        $out .= "http:\n  routers:\n";
        $rules = [];
        foreach ($this->byDomain($included) as $domain => $routes) {
            $alternation = implode('|', array_map(fn ($route) => substr($route['regex'], 1, -1), $routes));
            $rule = "PathRegexp(`^(?:$alternation)$`)";
            if ($domain !== '') {
                $rule = 'HostRegexp(`'.self::hostRegex($domain).'`) && '.$rule;
            }
            $rules[] = $rule;
        }
        foreach ($rules as $index => $rule) {
            $name = $index === 0 ? 'oxidize-rust' : 'oxidize-rust-'.($index + 1);
            $out .= "    $name:\n      rule: \"".addcslashes($rule, '"\\')."\"\n      priority: 100\n      service: oxidize-rust\n";
        }
        $out .= "    oxidize-php:\n      rule: \"PathPrefix(`/`)\"\n      priority: 1\n      service: oxidize-php\n";
        $out .= "  services:\n";
        $out .= "    oxidize-rust:\n      loadBalancer:\n        serversTransport: oxidize-rust\n        servers:\n          - url: \"{$this->rustUpstream}\"\n";
        $out .= "    oxidize-php:\n      loadBalancer:\n        servers:\n          - url: \"$php\"\n";
        // Laravel for Rust closes connections idle for 75 seconds (SERVER_IDLE_TIMEOUT). Traefik keeps
        // them for 90, so a request could go out on a connection Rust is closing and fail with a 502.
        $out .= "  serversTransports:\n    oxidize-rust:\n      forwardingTimeouts:\n        idleConnTimeout: 60s\n";

        return $out;
    }

    /** `host:port` of an http(s) URL. */
    private static function hostPort(string $url): string
    {
        $parts = parse_url($url);
        if (! isset($parts['host'])) {
            throw new InvalidArgumentException("[$url] isn't an upstream URL such as http://127.0.0.1:8000.");
        }

        return $parts['host'].':'.($parts['port'] ?? (($parts['scheme'] ?? 'http') === 'https' ? 443 : 80));
    }

    private static function caddyUpstream(string $url): string
    {
        return str_starts_with($url, 'https://') ? $url : self::hostPort($url);
    }

    /**
     * The PHP upstream: `http(s)://host:port`, `fastcgi://host:port` (PHP-FPM) or a socket path
     * (`unix:/run/php/php-fpm.sock`).
     *
     * @return array{0: 'http'|'fastcgi'|'unix', 1: string}
     */
    private static function phpUpstream(string $upstream): array
    {
        return match (true) {
            str_starts_with($upstream, 'http://'), str_starts_with($upstream, 'https://') => ['http', rtrim($upstream, '/')],
            str_starts_with($upstream, 'fastcgi://') => ['fastcgi', substr($upstream, strlen('fastcgi://'))],
            str_starts_with($upstream, 'unix:') => ['unix', substr($upstream, strlen('unix:'))],
            default => throw new InvalidArgumentException("[$upstream] isn't a PHP upstream. Use http://host:port, fastcgi://host:port or unix:/path/to/php-fpm.sock."),
        };
    }
}
