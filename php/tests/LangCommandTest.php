<?php

use Illuminate\Support\Facades\Artisan;
use Illuminate\Support\Facades\File;

beforeEach(function () {
    $this->dir = sys_get_temp_dir().'/oxidize-lang-'.bin2hex(random_bytes(4));
    File::ensureDirectoryExists($this->dir.'/rust');
    File::ensureDirectoryExists($this->dir.'/lang/pl');
    File::put($this->dir.'/rust/Cargo.toml', '');
    File::put($this->dir.'/lang/pl.json', json_encode(['Dashboard' => 'Pulpit', ':count apple|:count apples' => ':count jabłko|:count jabłka|:count jabłek']));
    File::put($this->dir.'/lang/pl/validation.php', "<?php return ['required' => 'Pole :attribute jest wymagane.', 'attributes' => ['last_name' => 'nazwisko']];");

    config()->set('oxidize.rust_path', $this->dir.'/rust');
    app()->useLangPath($this->dir.'/lang');
    app()->forgetInstance('translator');
    app()->forgetInstance('translation.loader');
});

afterEach(fn () => File::deleteDirectory($this->dir));

function rustLang(string $dir, string $locale): array
{
    return json_decode(File::get("$dir/rust/lang/$locale.json"), true, flags: JSON_THROW_ON_ERROR);
}

it('copies translations, plural forms and validation messages', function () {
    $this->artisan('oxidize:lang')->assertSuccessful();

    expect(rustLang($this->dir, 'pl'))->toBe([
        ':count apples' => ['one' => ':count jabłko', 'few' => ':count jabłka', 'many' => ':count jabłek', 'other' => ':count jabłek'],
        'Dashboard' => 'Pulpit',
        'last name' => 'nazwisko',
        'The :attribute field is required.' => 'Pole :attribute jest wymagane.',
    ]);
});

it('keeps lines only Rust has and fills in the empty ones', function () {
    File::ensureDirectoryExists($this->dir.'/rust/lang');
    // `laravel lang:publish pl` writes empty translations...
    File::put($this->dir.'/rust/lang/pl.json', json_encode(['Dashboard' => '', 'Next' => 'Dalej']));

    $this->artisan('oxidize:lang')->assertSuccessful();

    expect(rustLang($this->dir, 'pl'))->toMatchArray(['Dashboard' => 'Pulpit', 'Next' => 'Dalej']);
});

it('fails the check until the files are written, and after PHP changes', function () {
    $this->artisan('oxidize:lang', ['--check' => true])->assertFailed();
    expect(is_dir($this->dir.'/rust/lang'))->toBeFalse();

    $this->artisan('oxidize:lang')->assertSuccessful();
    $this->artisan('oxidize:lang', ['--check' => true])->assertSuccessful();

    File::put($this->dir.'/lang/pl.json', json_encode(['Dashboard' => 'Panel']));
    app()->forgetInstance('translator');
    app()->forgetInstance('translation.loader');
    $this->artisan('oxidize:lang', ['--check' => true])->assertFailed();
});

it('warns about a line whose ranges have no plural forms', function () {
    File::put($this->dir.'/lang/pl.json', json_encode([':count points' => '[0,60] Mało|[61,*] Dużo']));

    Artisan::call('oxidize:lang');

    expect(Artisan::output())->toContain('translate it in the Rust app')
        ->and(rustLang($this->dir, 'pl'))->not->toHaveKey(':count points');
});

it('refuses languages the app has no translations for', function () {
    $this->artisan('oxidize:lang', ['locales' => ['pl', 'xx']])->assertFailed();
});
