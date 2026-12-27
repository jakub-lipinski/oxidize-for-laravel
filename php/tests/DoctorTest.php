<?php

use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\Artisan;
use Illuminate\Support\Facades\File;
use Illuminate\Support\Facades\Schema;
use Oxidize\Console\DoctorCommand;
use Oxidize\Manifest;

it('signs the probe the way the Rust app checks it', function () {
    // The same value is asserted in crates/oxidize-laravel/tests/probe.rs...
    expect(DoctorCommand::signature('base64:a2tra2tra2tra2tra2tra2tra2tra2tra2tra2tra2s=', 1000))
        ->toStartWith('1000.')
        ->toHaveLength(5 + 64);
});

it('reports a missing Rust app with the fix and fails', function () {
    config()->set('oxidize.rust_path', sys_get_temp_dir().'/oxidize-no-rust-'.bin2hex(random_bytes(4)));

    $this->artisan('oxidize:doctor', ['--local' => true])
        ->expectsOutputToContain('Manifest')
        ->expectsOutputToContain('Fix: Run: php artisan oxidize:manifest')
        ->assertFailed();
});

describe('AI conversations', function () {
    beforeEach(function () {
        $this->rust = sys_get_temp_dir().'/oxidize-ai-'.bin2hex(random_bytes(4));
        File::ensureDirectoryExists($this->rust.'/database/migrations');
        config()->set('oxidize.rust_path', $this->rust);
    });

    afterEach(fn () => File::deleteDirectory($this->rust));

    // laravel/ai needs Laravel 12, so the package's tests stand in for it...
    $withAi = fn () => app()->instance(Manifest::class, new class(app()) extends Manifest
    {
        public function ai(): ?array
        {
            return ['connection' => null, 'conversations_table' => 'agent_conversations', 'messages_table' => 'agent_conversation_messages', 'participant_type' => 'App\Models\User'];
        }
    });
    $table = fn (string $column) => Schema::create('agent_conversation_messages', function (Blueprint $table) use ($column) {
        $table->string('id')->primary();
        $table->text($column);
    });
    $doctor = function (): string {
        Artisan::call('oxidize:doctor', ['--local' => true]);

        return Artisan::output();
    };

    it('says nothing without laravel/ai', function () use ($doctor) {
        expect($doctor())->not->toContain('AI conversations');
    });

    it("accepts PHP's tables", function () use ($withAi, $table, $doctor) {
        $withAi();
        $table('steps');

        expect($doctor())->toContain('agent_conversation_messages belongs to PHP');
    });

    it("finds Rust's columns in the table PHP uses", function () use ($withAi, $table, $doctor) {
        $withAi();
        $table('payload');

        expect($doctor())->toContain("has the columns of Laravel Rust's AI SDK");
    });

    it('finds a Rust migration for the same tables', function () use ($withAi, $table, $doctor) {
        $withAi();
        $table('steps');
        file_put_contents($this->rust.'/database/migrations/0001_create_agent_conversations_tables.rs', 'laravel::ai::tables!();');

        expect($doctor())->toContain('0001_create_agent_conversations_tables.rs creates agent_conversation_messages');
    });
});

describe('API tokens', function () {
    beforeEach(function () {
        $this->rust = sys_get_temp_dir().'/oxidize-tokens-'.bin2hex(random_bytes(4));
        File::ensureDirectoryExists($this->rust.'/database/migrations');
        File::ensureDirectoryExists($this->rust.'/src');
        config()->set('oxidize.rust_path', $this->rust);
    });

    afterEach(fn () => File::deleteDirectory($this->rust));

    // The package's tests run without Sanctum...
    $withSanctum = fn () => app()->instance(Manifest::class, new class(app()) extends Manifest
    {
        public function sanctum(): ?array
        {
            return ['stateful' => [], 'guard' => ['web'], 'expiration' => null, 'token_prefix' => '', 'tokenable_type' => 'App\Models\User'];
        }
    });
    $table = fn (string $column) => Schema::create('personal_access_tokens', function (Blueprint $table) use ($column) {
        $table->id();
        $table->string($column);
    });
    $doctor = function (): string {
        Artisan::call('oxidize:doctor', ['--local' => true]);

        return Artisan::output();
    };

    it('says nothing without Sanctum', function () use ($doctor) {
        expect($doctor())->not->toContain('API tokens');
    });

    it("accepts Sanctum's table", function () use ($withSanctum, $table, $doctor) {
        $withSanctum();
        $table('tokenable_type');

        expect($doctor())->toContain('personal_access_tokens belongs to Sanctum');
    });

    it("finds Rust's columns in Sanctum's table", function () use ($withSanctum, $table, $doctor) {
        $withSanctum();
        $table('user_id');

        expect($doctor())->toContain("has the columns of Laravel Rust's own tokens");
    });

    it('finds a Rust migration for the same table', function () use ($withSanctum, $table, $doctor) {
        $withSanctum();
        $table('tokenable_type');
        file_put_contents($this->rust.'/database/migrations/0001_create_personal_access_tokens_table.rs', 'laravel::auth::tokens_table!();');

        expect($doctor())->toContain('0001_create_personal_access_tokens_table.rs creates personal_access_tokens');
    });

    it("finds Rust's own tokens turned on in src/app.rs", function () use ($withSanctum, $table, $doctor) {
        $withSanctum();
        $table('tokenable_type');
        file_put_contents($this->rust.'/src/app.rs', "auth.session::<Users<User>>();\nauth.tokens().prefix(\"acme_\");");

        expect($doctor())->toContain('with auth.tokens()');
    });
});
