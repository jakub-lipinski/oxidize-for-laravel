<?php

use Illuminate\Encryption\Encrypter;
use Illuminate\Support\Facades\File;
use Illuminate\Support\Facades\Redis;
use Illuminate\Support\Str;

const COMMITTED_FIXTURES = __DIR__.'/../../fixtures';

it('regenerates fixtures with the same structure as the committed ones', function () {
    try {
        Redis::connection()->ping();
    } catch (Throwable) {
        $this->markTestSkipped('oxidize:fixtures needs Redis. Start one and set REDIS_HOST / REDIS_PORT.');
    }

    $generated = sys_get_temp_dir().'/oxidize-fixtures-test-'.Str::random(8);

    try {
        $this->artisan('oxidize:fixtures', ['--path' => $generated])->assertSuccessful();

        // The Sanctum, Horizon and AI fixtures need laravel/sanctum, laravel/horizon and laravel/ai,
        // which shop-php has and the package doesn't...
        $committed = array_values(array_diff(fixtureFiles(COMMITTED_FIXTURES), [
            ...(class_exists(\Laravel\Sanctum\Sanctum::class) ? [] : ['sanctum.json']),
            ...(class_exists(\Laravel\Horizon\Horizon::class) ? [] : ['queue/horizon.json']),
            ...(class_exists(\Laravel\Ai\AiServiceProvider::class) ? [] : ['ai/conversations.json']),
        ]));

        expect(fixtureFiles($generated))->toBe($committed);

        foreach ($committed as $file) {
            $actual = readFixture("{$generated}/{$file}");
            $expected = readFixture(COMMITTED_FIXTURES."/{$file}");

            if (str_starts_with($file, 'queue/') && version_compare(app()->version(), '13.0.0', '<')) {
                $expected = olderQueueFixture($expected);
            }
            if (version_compare(app()->version(), '12.0.0', '<')) {
                // Laravel 11's StartSession only records the previous URL.
                unset($expected['attributes']['_previous']['route']);
            }

            expect(fixtureShape($actual))->toBe(fixtureShape($expected), "{$file} changed structure");
        }
    } finally {
        File::deleteDirectory($generated);
    }
});

it('refuses to run outside the local and testing environments', function () {
    $this->app->detectEnvironment(fn () => 'production');

    try {
        $this->artisan('oxidize:fixtures', ['--path' => sys_get_temp_dir().'/oxidize-never-written'])->assertFailed();
    } finally {
        // Testbench rolls back its migrations on teardown, which asks for confirmation in production...
        $this->app->detectEnvironment(fn () => 'testing');
    }

    expect(is_dir(sys_get_temp_dir().'/oxidize-never-written'))->toBeFalse();
});

it('commits encrypter payloads that decrypt with the recorded keys', function () {
    $fixture = readFixture(COMMITTED_FIXTURES.'/encrypter.json');
    $key = fn (string $key) => base64_decode(Str::after($key, 'base64:'));

    foreach ($fixture['cases'] as $case) {
        $encrypter = (new Encrypter($key($fixture['meta']['keys']['app_key']), $case['cipher']))
            ->previousKeys(array_map($key, $fixture['meta']['keys']['app_previous_keys']));

        expect($encrypter->decrypt($case['payload'], unserialize: false))->toBe($case['plaintext']);
    }
});

function olderQueueFixture(array $fixture): array
{
    $strip = static function (array $payload): array {
        unset($payload['countCrashesAsExceptions'], $payload['deleteWhenMissingModels']);
        if (version_compare(app()->version(), '12.0.0', '<')) {
            unset($payload['createdAt'], $payload['delay'], $payload['data']['batchId']);
        }

        return $payload;
    };

    if (isset($fixture['payload'])) {
        $fixture['payload'] = $strip($fixture['payload']);
    }
    foreach ($fixture['cases'] ?? [] as $index => $case) {
        $fixture['cases'][$index]['payload'] = $strip($case['payload']);
    }

    return $fixture;
}

function fixtureFiles(string $directory): array
{
    return collect(File::allFiles($directory))
        ->map(fn ($file) => $file->getRelativePathname())
        ->filter(fn ($path) => str_ends_with($path, '.json'))
        // oxidize:manifest writes these, not oxidize:fixtures...
        ->reject(fn ($path) => str_starts_with($path, 'manifest'.DIRECTORY_SEPARATOR))
        ->sort()
        ->values()
        ->all();
}

function readFixture(string $path): array
{
    return json_decode(file_get_contents($path), true, flags: JSON_THROW_ON_ERROR);
}

/**
 * Replaces every value with its type, keeping keys and list lengths, so random IVs,
 * session IDs and timestamps don't matter but any added, removed or retyped field does.
 */
function fixtureShape(mixed $value): mixed
{
    if (! is_array($value)) {
        return get_debug_type($value);
    }

    $shape = array_map(fixtureShape(...), $value);

    if (! array_is_list($value)) {
        ksort($shape);
    }

    return $shape;
}
