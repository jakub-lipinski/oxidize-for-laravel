<?php

use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Schema;
use Oxidize\Toolchain;

/**
 * Runs oxidize:install up to the Rust app, which a directory that isn't one stops: the tables
 * step runs before it.
 */
beforeEach(function () {
    $this->rust = sys_get_temp_dir().'/oxidize-tables-'.bin2hex(random_bytes(4));
    mkdir($this->rust);
    file_put_contents($this->rust.'/notes.txt', 'not a Rust app');
    config()->set('oxidize.rust_path', $this->rust);
    config()->set('session.driver', 'database');
    config()->set('app.key', 'base64:'.base64_encode(random_bytes(32)));

    // The TestCase migrates the package's tables; this app hasn't yet.
    Schema::dropIfExists('oxidize_messages');
    Schema::dropIfExists('oxidize_failed_jobs');
    DB::table('migrations')->where('migration', 'like', '%create_oxidize_tables')->delete();

    $toolchain = Mockery::mock(Toolchain::class)->makePartial();
    $toolchain->shouldReceive('missing')->andReturn([]);
    $toolchain->shouldReceive('rustVersion')->andReturn('rustc 1.99.0');
    $toolchain->shouldReceive('laravelCli')->andReturn('/usr/local/bin/laravel');
    $this->app->instance(Toolchain::class, $toolchain);
});

afterEach(function () {
    (new Illuminate\Filesystem\Filesystem)->deleteDirectory($this->rust);
});

it('creates the tables when the user agrees', function () {
    $this->artisan('oxidize:install')
        ->expectsConfirmation('Create them now?', 'yes')
        ->assertFailed();

    expect(Schema::hasTable('oxidize_messages'))->toBeTrue()
        ->and(Schema::hasTable('oxidize_failed_jobs'))->toBeTrue();
});

it('leaves the schema alone when the user declines', function () {
    $this->artisan('oxidize:install')
        ->expectsConfirmation('Create them now?', 'no')
        ->expectsOutputToContain('Create them later with: php artisan migrate')
        ->assertFailed();

    expect(Schema::hasTable('oxidize_messages'))->toBeFalse();
});

it('skips the tables without interaction unless --migrate is passed', function () {
    $this->artisan('oxidize:install', ['--no-interaction' => true])
        ->expectsOutputToContain('Add --migrate to create them')
        ->assertFailed();
    expect(Schema::hasTable('oxidize_messages'))->toBeFalse();

    $this->artisan('oxidize:install', ['--no-interaction' => true, '--migrate' => true])->assertFailed();
    expect(Schema::hasTable('oxidize_messages'))->toBeTrue();
});

it('does not ask when the tables exist', function () {
    $this->artisan('migrate', ['--path' => realpath(__DIR__.'/../database/migrations'), '--realpath' => true]);

    $this->artisan('oxidize:install')
        ->doesntExpectOutputToContain('Create them now?')
        ->assertFailed();
});
