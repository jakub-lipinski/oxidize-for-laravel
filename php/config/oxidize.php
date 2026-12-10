<?php

return [

    /*
    |--------------------------------------------------------------------------
    | Rust app
    |--------------------------------------------------------------------------
    |
    | The Laravel Rust app lives in rust_path (./rust by default), and
    | `php artisan oxidize:manifest` writes this app's resolved settings to
    | the manifest file it reads. The manifest never contains secrets.
    |
    */

    'rust_path' => env('OXIDIZE_RUST_PATH', base_path('rust')),

    'manifest' => env('OXIDIZE_MANIFEST'),

    // Enable the signed handshake on the local PHP listener.
    'handshake_secret' => env('OXIDIZE_HANDSHAKE_SECRET'),

    /*
    |--------------------------------------------------------------------------
    | Messages to Rust
    |--------------------------------------------------------------------------
    |
    | Oxidize::toRust() stores messages for the Rust app here, never in a jobs
    | table. "database" uses the table below on the given connection, "redis"
    | uses the list "oxidize:messages:{queue}" on the given Redis connection.
    | The Rust app reads them with its "oxidize" queue connection.
    |
    */

    'rust_queue' => [
        'driver' => env('OXIDIZE_RUST_QUEUE_DRIVER', 'database'),
        'connection' => env('OXIDIZE_RUST_QUEUE_CONNECTION'),
        'table' => env('OXIDIZE_RUST_QUEUE_TABLE', 'oxidize_messages'),
        'queue' => env('OXIDIZE_RUST_QUEUE', 'default'),
    ],

    /*
    |--------------------------------------------------------------------------
    | Shadow requests
    |--------------------------------------------------------------------------
    |
    | Routes with the "oxidize.shadow" middleware keep answering from PHP. After
    | each response is sent, the same GET request also goes to the Rust app at
    | "url", and the two responses are compared. "sample" is the percentage of
    | requests that are copied. JSON paths in "ignore" (dot notation, "*" for
    | any segment) are left out of the comparison. Run `php artisan
    | oxidize:shadow` to see the results per route.
    |
    */

    'shadow' => [
        'enabled' => (bool) env('OXIDIZE_SHADOW', true),
        'url' => env('OXIDIZE_SHADOW_URL', 'http://127.0.0.1:8000'),
        'sample' => (int) env('OXIDIZE_SHADOW_SAMPLE', 100),
        'timeout' => (float) env('OXIDIZE_SHADOW_TIMEOUT', 2),
        'ignore' => [],
        'log_channel' => env('OXIDIZE_SHADOW_LOG_CHANNEL'),
        // Differences are logged by path only, since responses can hold personal data.
        'log_values' => (bool) env('OXIDIZE_SHADOW_LOG_VALUES', false),
        'cache_store' => env('OXIDIZE_SHADOW_CACHE_STORE'),
    ],

];
