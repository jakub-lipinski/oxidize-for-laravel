<?php

use Illuminate\Http\Request;
use Oxidize\Http\Middleware\MatchFrontDoorScheme;

/** The URL PHP builds for a request that reached a secured Herd site. */
function linkFor(array $server): string
{
    $request = Request::create('https://127.0.0.1:8000/knit', server: $server);

    return (new MatchFrontDoorScheme)->handle($request, fn (Request $request) => response($request->root()))->getContent();
}

it('links with the scheme the browser used at the front door', function () {
    expect(linkFor(['REMOTE_ADDR' => '127.0.0.1', 'HTTP_X_FORWARDED_PROTO' => 'http']))->toBe('http://127.0.0.1:8000')
        ->and(linkFor(['REMOTE_ADDR' => '127.0.0.1', 'HTTP_X_FORWARDED_PROTO' => 'https']))->toBe('https://127.0.0.1:8000');
});

it('ignores the header from another machine and requests without it', function () {
    expect(linkFor(['REMOTE_ADDR' => '203.0.113.9', 'HTTP_X_FORWARDED_PROTO' => 'http']))->toBe('https://127.0.0.1:8000')
        ->and(linkFor(['REMOTE_ADDR' => '127.0.0.1']))->toBe('https://127.0.0.1:8000');
});

it('runs only in the local environment', function () {
    expect(app(Illuminate\Contracts\Http\Kernel::class)->hasMiddleware(MatchFrontDoorScheme::class))->toBeFalse();

    app()->detectEnvironment(fn () => 'local');
    (new Oxidize\OxidizeServiceProvider(app()))->boot();

    expect(app(Illuminate\Contracts\Http\Kernel::class)->hasMiddleware(MatchFrontDoorScheme::class))->toBeTrue();
});
