<?php

use Oxidize\Console\DeployCommand;
use Oxidize\RustApp;

it('points to oxidize:install when there is no Rust app', function () {
    config()->set('oxidize.rust_path', sys_get_temp_dir().'/oxidize-no-rust-'.bin2hex(random_bytes(4)));

    $this->artisan('oxidize:deploy')
        ->expectsOutputToContain('Run php artisan oxidize:install first.')
        ->assertFailed();
});

it('writes rust/.env on a server and matches the PHP environment', function () {
    $rust = sys_get_temp_dir().'/oxidize-deploy-'.bin2hex(random_bytes(4));
    mkdir($rust);
    file_put_contents($rust.'/Cargo.toml', "[package]\nname = \"rust\"\n");
    file_put_contents($rust.'/.env.example', "APP_NAME=rust\nAPP_ENV=local\nAPP_DEBUG=true\n");
    config()->set('oxidize.rust_path', $rust);
    config()->set('app.key', 'base64:'.base64_encode(random_bytes(32)));
    config()->set('app.env', 'production');
    config()->set('app.debug', false);

    try {
        // The fake app has no source, so the build step fails after the environment...
        $this->artisan('oxidize:deploy', ['--skip-build' => true])->assertFailed();

        expect(RustApp::env($rust))
            ->toMatchArray([
                'APP_ENV' => 'production',
                'APP_DEBUG' => 'false',
                'APP_KEY' => config('app.key'),
                'SESSION_DRIVER' => 'cookie',
                'QUEUE_CONNECTION' => 'sync',
            ]);
    } finally {
        (new Illuminate\Filesystem\Filesystem)->deleteDirectory($rust);
    }
});

it('runs the server and the oxidize worker under Supervisor', function () {
    $config = DeployCommand::supervisor('shop-rust', 'forge', '/home/forge/shop/rust', '/home/forge/shop/rust/target/release/rust');

    expect($config)
        ->toContain("[program:shop-rust]\ncommand=/home/forge/shop/rust/target/release/rust\ndirectory=/home/forge/shop/rust\nuser=forge\n")
        ->toContain("[program:shop-rust-worker]\ncommand=/home/forge/shop/rust/target/release/rust queue:work oxidize\n")
        ->toContain('stdout_logfile=/home/forge/shop/rust/storage/logs/shop-rust-worker.log')
        ->toContain("stopwaitsecs=30\n")
        ->toContain("stopwaitsecs=150\n");
});

it('writes systemd units for the server and the worker', function () {
    $server = DeployCommand::systemd('shop-rust', 'forge', '/srv/my shop/rust', '/srv/my shop/rust/target/release/rust', worker: false);
    $worker = DeployCommand::systemd('shop-rust', 'forge', '/srv/my shop/rust', '/srv/my shop/rust/target/release/rust', worker: true);

    expect($server)
        ->toContain("WorkingDirectory=/srv/my shop/rust\nExecStart=\"/srv/my shop/rust/target/release/rust\"\n")
        ->toContain('TimeoutStopSec=30')
        ->and($worker)
        ->toContain("ExecStart=\"/srv/my shop/rust/target/release/rust\" queue:work oxidize\n")
        ->toContain('TimeoutStopSec=150');
});

it('gives the Rust app a TLS Redis URL', function (array $redis, string $url) {
    $rust = sys_get_temp_dir().'/oxidize-redis-'.bin2hex(random_bytes(4));
    mkdir($rust);
    file_put_contents($rust.'/.env.example', "REDIS_URL=redis://127.0.0.1:6379\n");
    config()->set('database.redis.default', $redis);

    try {
        RustApp::connectEnv($rust, '# test');

        expect(RustApp::env($rust)['REDIS_URL'])->toBe($url);
    } finally {
        (new Illuminate\Filesystem\Filesystem)->deleteDirectory($rust);
    }
})->with([
    'tls in the host' => [['host' => 'tls://cache.internal', 'password' => 'p@ss', 'port' => 6380], 'rediss://:p%40ss@cache.internal:6380'],
    'tls as the scheme' => [['scheme' => 'tls', 'host' => 'cache.internal', 'port' => 6380], 'rediss://cache.internal:6380'],
    'tls in the url' => [['url' => 'tls://user:secret@cache.internal:6380/1'], 'rediss://user:secret@cache.internal:6380/1'],
    'no tls' => [['host' => 'redis', 'port' => 6379], 'redis://redis:6379'],
]);
