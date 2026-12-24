<?php

/** The web routes of a new Laravel Rust app, by framework version. */
dataset('starter web routes', [
    '0.1.4' => [<<<'RUST'
        use laravel::prelude::*;

        pub fn routes(route: &mut Router) {
            route.fallback(async || laravel::abort(404));
        }
        RUST],
    '0.1.5' => [<<<'RUST'
        use laravel::http::middleware::PreventRequestForgery;
        use laravel::prelude::*;

        pub fn routes(route: &mut Router) {
            route
                .fallback(async || laravel::abort(404))
                .without_middleware::<PreventRequestForgery>();
        }
        RUST],
    '0.3.0' => [<<<'RUST'
        use laravel::prelude::*;

        use crate::http::handlers::welcome;

        pub fn routes(route: &mut Router) {
            route.get("/", welcome::show);

            route.fallback(async || laravel::abort(404));
        }
        RUST],
]);

it('replaces the starter 404 fallback with the front door', function (string $web) {
    $rust = sys_get_temp_dir().'/oxidize-fallback-'.uniqid();
    mkdir($rust.'/src/routes', 0755, true);
    mkdir($rust.'/src/http/handlers', 0755, true);
    file_put_contents($rust.'/src/routes/web.rs', $web."\n");

    try {
        expect(runInstallStep('scaffoldRoutes', $rust))->toContain("Replaced the 404 fallback in src/routes/web.rs with Oxidize's front door");

        $source = file_get_contents($rust.'/src/routes/web.rs');
        expect($source)
            ->not->toContain('.fallback(')
            ->not->toContain('PreventRequestForgery')
            ->toContain("    // Requests no route here matches go to the PHP app in front-door mode (php artisan\n    // oxidize:dev)")
            ->toContain('route.get("/oxidize/whoami", oxidize::whoami);')
            ->toMatch('/^use crate::http::handlers::(oxidize|\{[^}]*\boxidize\});$/m');

        expect(runInstallStep('scaffoldRoutes', $rust))->toBe([])
            ->and(file_get_contents($rust.'/src/routes/web.rs'))->toBe($source);
    } finally {
        (new Illuminate\Filesystem\Filesystem)->deleteDirectory($rust);
    }
})->with('starter web routes');

it('keeps the PreventRequestForgery import when other routes use it', function () {
    $rust = sys_get_temp_dir().'/oxidize-fallback-'.uniqid();
    mkdir($rust.'/src/routes', 0755, true);
    mkdir($rust.'/src/http/handlers', 0755, true);
    file_put_contents($rust.'/src/routes/web.rs', <<<'RUST'
        use laravel::http::middleware::PreventRequestForgery;
        use laravel::prelude::*;

        pub fn routes(route: &mut Router) {
            route.post("/hook", hook).without_middleware::<PreventRequestForgery>();
            route
                .fallback(async || laravel::abort(404))
                .without_middleware::<PreventRequestForgery>();
        }

        RUST);

    try {
        runInstallStep('scaffoldRoutes', $rust);
        expect(file_get_contents($rust.'/src/routes/web.rs'))
            ->toContain('use laravel::http::middleware::PreventRequestForgery;')
            ->toContain('route.post("/hook", hook)')
            ->not->toContain('.fallback(');
    } finally {
        (new Illuminate\Filesystem\Filesystem)->deleteDirectory($rust);
    }
});

it('leaves the starter routes and their tests to PHP', function () {
    $rust = sys_get_temp_dir().'/oxidize-starter-'.uniqid();
    mkdir($rust.'/src/routes', 0755, true);
    mkdir($rust.'/tests');
    file_put_contents($rust.'/src/routes/web.rs', <<<'RUST'
        use laravel::prelude::*;

        use crate::http::handlers::welcome;

        pub fn routes(route: &mut Router) {
            route.get("/", welcome::show);
        }

        RUST);
    foreach (['welcome', 'api', 'mine'] as $test) {
        file_put_contents("$rust/tests/$test.rs", '');
    }

    try {
        runInstallStep('leaveStarterRoutesToPhp', $rust);

        // The api route was already gone, so its test isn't the starter's any more.
        expect(glob($rust.'/tests/*'))->toBe(["$rust/tests/api.rs", "$rust/tests/mine.rs"])
            ->and(file_get_contents($rust.'/src/routes/web.rs'))->toContain('// route.get("/", welcome::show);');
    } finally {
        (new Illuminate\Filesystem\Filesystem)->deleteDirectory($rust);
    }
});
