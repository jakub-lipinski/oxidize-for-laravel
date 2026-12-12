<?php

it('points to oxidize:install when there is no Rust app', function () {
    config()->set('oxidize.rust_path', sys_get_temp_dir().'/oxidize-no-rust-'.bin2hex(random_bytes(4)));

    $this->artisan('oxidize:import', ['tables' => ['users']])
        ->expectsOutputToContain('Run php artisan oxidize:install first.')
        ->assertFailed();
});
