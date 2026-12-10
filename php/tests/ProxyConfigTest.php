<?php

use Oxidize\ProxyConfig;

function proxyRoutes(): array
{
    return json_decode(file_get_contents(__DIR__.'/fixtures/rust-routes.json'), true);
}

function rustPattern(): string
{
    [$routes] = (new ProxyConfig(proxyRoutes()))->partition();
    $plain = array_filter($routes, fn ($route) => $route['domain'] === null);

    return '#^(?:'.implode('|', array_map(fn ($route) => substr($route['regex'], 1, -1), $plain)).')$#';
}

it('sends exactly the Rust paths to Rust', function (string $path, bool $rust) {
    expect(preg_match(rustPattern(), $path) === 1)->toBe($rust, $path);
})->with([
    ['/', true],
    ['/search', true],
    ['/search/', true],
    ['/search/boots', true],
    ['/search/boots/', true],
    ['/search/boots/more', false],
    ['/searching', false],
    ['/search/boots/quote', true],
    ['/api/search', true],
    ['/api/search/suggestions', true],
    ['/api/searches', false],
    ['/api', false],
    ['/archive', true],
    ['/archive/2026', true],
    ['/archive/2026/10', true],
    ['/archive/2026/10/01', false],
    ['/files/a/b/c.txt', true],
    ['/files', false],
    ['/users/user-7', true],
    ['/users/7', false],
    ['/blog/hello-world', true],
    ['/v1.0/price+tax', true],
    ['/v1x0/price+tax', false],
    ['/v1.0/priceetax', false],
    ['/{draft}', true],
    ['/login', false],
    ['/broadcasting/auth', false],
    ['/dashboard', false],
]);

it('leaves fallbacks and framework routes to PHP', function () {
    [$included, $skipped] = (new ProxyConfig(proxyRoutes()))->partition();

    expect(array_column($skipped, 'uri'))->toBe(['/broadcasting/auth', '/{fallback}', '/{*path}'])
        ->and(array_column($included, 'uri'))->not->toContain('/{fallback}')->not->toContain('/{*path}');

    [$included] = (new ProxyConfig(proxyRoutes(), includeFramework: true))->partition();
    expect(array_column($included, 'uri'))->toContain('/broadcasting/auth');
});

it('renders nginx with PHP-FPM', function () {
    expect((new ProxyConfig(proxyRoutes(), serverName: 'shop.test', root: '/srv/shop/public'))->render('nginx'))->toMatchSnapshot();
});

it('renders nginx with an HTTP PHP upstream', function () {
    expect((new ProxyConfig(proxyRoutes(), phpUpstream: 'http://php:8080', serverName: 'shop.test'))->render('nginx'))->toMatchSnapshot();
});

it('renders caddy', function () {
    expect((new ProxyConfig(proxyRoutes(), phpUpstream: 'unix:/run/php/php-fpm.sock', serverName: 'shop.test', root: '/srv/shop/public'))->render('caddy'))->toMatchSnapshot();
});

it('renders traefik', function () {
    expect((new ProxyConfig(proxyRoutes(), rustUpstream: 'http://rust:8000', phpUpstream: 'http://php:8080'))->render('traefik'))->toMatchSnapshot();
});

it('refuses FastCGI for traefik', function () {
    (new ProxyConfig(proxyRoutes()))->render('traefik');
})->throws(InvalidArgumentException::class, 'Traefik proxies HTTP only');

it('writes a file, then shows a diff and keeps it up to date', function () {
    $file = tempnam(sys_get_temp_dir(), 'oxidize-proxy');
    unlink($file);
    $routes = __DIR__.'/fixtures/rust-routes.json';

    $this->artisan('oxidize:proxy', ['server' => 'caddy', '--routes' => $routes, '--output' => $file])->assertSuccessful();
    expect(file_get_contents($file))->toContain('path_regexp rust');

    $this->artisan('oxidize:proxy', ['server' => 'caddy', '--routes' => $routes, '--output' => $file])
        ->expectsOutputToContain('is up to date')
        ->assertSuccessful();

    file_put_contents($file, "# edited by hand\n");
    $this->artisan('oxidize:proxy', ['server' => 'caddy', '--routes' => $routes, '--output' => $file, '--dry-run' => true])
        ->expectsOutputToContain('-# edited by hand')
        ->assertSuccessful();
    expect(file_get_contents($file))->toBe("# edited by hand\n");

    unlink($file);
});
