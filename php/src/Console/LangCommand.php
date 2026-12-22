<?php

namespace Oxidize\Console;

use Illuminate\Console\Command;
use Oxidize\Manifest;
use Oxidize\Translations;

class LangCommand extends Command
{
    protected $signature = 'oxidize:lang
        {locales?* : The languages to copy, such as pl or pt_BR (all of them by default)}
        {--check : Exit with 1 when the Rust app\'s translations are missing or stale, without writing}';

    protected $description = 'Copy this app\'s translations into the Rust app\'s lang directory';

    public function handle(Manifest $manifest, Translations $translations): int
    {
        $rust = $manifest->rustPath();
        if (! is_file($rust.'/Cargo.toml')) {
            $this->components->error("No Rust app in {$rust}. Run php artisan oxidize:install first.");

            return self::FAILURE;
        }

        $available = $translations->locales();
        $locales = $this->argument('locales') ?: $available;
        if ($unknown = array_diff($locales, $available)) {
            $this->components->error('No translations in lang/ for: '.implode(', ', $unknown));

            return self::FAILURE;
        }
        if ($locales === []) {
            $this->components->info('This app has no translations in lang/.');

            return self::SUCCESS;
        }

        $stale = [];
        foreach ($locales as $locale) {
            $lines = $translations->for($locale);
            $file = "{$rust}/lang/{$locale}.json";
            $existing = is_file($file) ? json_decode((string) file_get_contents($file), true) : [];
            if (! is_array($existing)) {
                $this->components->error("rust/lang/{$locale}.json isn't valid JSON. Fix or delete it first.");

                return self::FAILURE;
            }

            $merged = Translations::merge($existing, $lines);
            if ($lines === [] || Translations::json($merged) === Translations::json(Translations::merge($existing, []))) {
                $this->components->twoColumnDetail("rust/lang/{$locale}.json", 'up to date');

                continue;
            }
            if ($this->option('check')) {
                $stale[] = $locale;
                $this->components->twoColumnDetail("rust/lang/{$locale}.json", '<fg=red>stale</>');

                continue;
            }

            if (! is_dir($rust.'/lang')) {
                mkdir($rust.'/lang');
            }
            file_put_contents($file, Translations::json($merged));
            $this->components->twoColumnDetail("rust/lang/{$locale}.json", count($lines).' lines from PHP');
        }

        foreach ($translations->warnings as $warning) {
            $this->components->warn($warning);
        }

        if ($stale !== []) {
            $this->components->error('Run: php artisan oxidize:lang');

            return self::FAILURE;
        }

        return self::SUCCESS;
    }
}
