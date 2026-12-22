<?php

namespace Oxidize;

use Illuminate\Support\Arr;
use Illuminate\Support\Facades\File;
use Illuminate\Translation\MessageSelector;
use MessageFormatter;

/**
 * This app's translations in the format Laravel Rust reads: lang/{locale}.json, keyed by the
 * English text, with plural forms by CLDR category (`docs/localization.md`).
 *
 * - lang/{locale}.json keeps its keys.
 * - lang/{locale}/{group}.php has keys such as "messages.welcome", which Rust doesn't use. Its lines
 *   get the English line with the same key instead, so Laravel's own validation and login messages
 *   come out translated too.
 * - "one|many" lines become an object of plural forms.
 */
class Translations
{
    /** Counts that tell apart every plural rule in getPluralIndex() and CLDR. */
    private const LARGE_COUNTS = [1000, 1000000];

    /** More exact counts than this and a line's ranges can't be written as plural forms. */
    private const MAX_EXACT_FORMS = 25;

    /** @var list<string> What couldn't be converted, for the command to report. */
    public array $warnings = [];

    public function __construct(private readonly MessageSelector $selector = new MessageSelector) {}

    /**
     * The locales with a JSON file or a directory of groups in lang/.
     *
     * @return list<string>
     */
    public function locales(): array
    {
        $path = lang_path();
        if (! is_dir($path)) {
            return [];
        }

        return collect(File::files($path))
            ->filter(fn ($file) => $file->getExtension() === 'json')
            ->map(fn ($file) => $file->getBasename('.json'))
            ->merge(collect(File::directories($path))->map(fn ($directory) => basename($directory)))
            ->reject(fn (string $locale) => $locale === 'vendor')
            ->unique()
            ->sort()
            ->values()
            ->all();
    }

    /**
     * A locale's lines for Rust.
     *
     * @return array<string, string|array<string, string>>
     */
    public function for(string $locale): array
    {
        $loader = app('translator')->getLoader();
        $english = $locale === 'en' ? [] : $loader->load('en', '*', '*');
        $lines = [];

        foreach ($loader->load($locale, '*', '*') as $key => $line) {
            $this->add($lines, $locale, (string) $key, $english[$key] ?? (string) $key, $line);
        }

        foreach ($this->groups($locale) as $group) {
            $source = Arr::dot($loader->load('en', $group));
            foreach (Arr::dot($loader->load($locale, $group)) as $key => $line) {
                // validation.attributes names fields, which Rust labels in words ("last_name" is
                // "last name")...
                $text = $group === 'validation' && str_starts_with($key, 'attributes.')
                    ? str_replace('_', ' ', substr($key, strlen('attributes.')))
                    : ($source[$key] ?? null);

                if (is_string($text) && $text !== '') {
                    $this->add($lines, $locale, null, $text, $line);
                } elseif (is_string($line) && $line !== '') {
                    $this->warnings[] = "{$locale}/{$group}.php: {$key} has no English line to use as its key";
                }
            }
        }

        return $lines;
    }

    /**
     * Rust's file with this app's lines in it: they win over what the file has, and lines only Rust
     * has stay. Sorted like `laravel lang:publish` sorts it.
     *
     * @param  array<string, string|array<string, string>>  $rust
     * @param  array<string, string|array<string, string>>  $lines
     */
    public static function merge(array $rust, array $lines): array
    {
        $merged = array_replace($rust, $lines);
        uksort($merged, fn ($a, $b) => strcmp(mb_strtolower((string) $a), mb_strtolower((string) $b)) ?: strcmp((string) $a, (string) $b));

        return $merged;
    }

    public static function json(array $lines): string
    {
        return json_encode((object) $lines, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE | JSON_THROW_ON_ERROR)."\n";
    }

    /** @return list<string> */
    private function groups(string $locale): array
    {
        $path = lang_path($locale);
        if (! is_dir($path)) {
            return [];
        }

        return collect(File::allFiles($path))
            ->filter(fn ($file) => $file->getExtension() === 'php')
            ->map(fn ($file) => str_replace('\\', '/', substr($file->getRelativePathname(), 0, -4)))
            ->sort()
            ->values()
            ->all();
    }

    /**
     * @param  array<string, string|array<string, string>>  $lines
     * @param  ?string  $key  The line's key in the JSON file, or null for a group's line, which its
     *                        English text identifies.
     */
    private function add(array &$lines, string $locale, ?string $key, string $english, mixed $line): void
    {
        if (! is_string($line) || $line === '') {
            return;
        }

        if (self::isPlural($line) || self::isPlural($english)) {
            $key = $this->forLargeCounts($english, 'en');
            $line = $this->pluralForms($line, $locale, $key);
            if ($line === null) {
                return;
            }
            // English already has its singular and plural in the Rust code...
            if ($locale === 'en' && ! collect($line)->keys()->contains(fn ($form) => str_starts_with($form, '='))) {
                return;
            }
        } elseif ($key === null) {
            $key = $english;
            if ($locale === 'en') {
                return;
            }
        }

        if (! isset($lines[$key])) {
            $lines[$key] = $line;
        } elseif ($lines[$key] !== $line) {
            $this->warnings[] = "{$locale}: \"{$key}\" has more than one translation; the first one is used";
        }
    }

    /**
     * Whether a line has forms for trans_choice(). Text such as "Log in | Shop" also has a "|",
     * with spaces around it and no count.
     */
    private static function isPlural(string $line): bool
    {
        return str_contains($line, '|')
            && (str_contains($line, ':count') || preg_match('/(^|\|)\s*[{\[][-\d*,.\s]+[}\]]/', $line) || ! str_contains($line, ' | '));
    }

    private function forLargeCounts(string $line, string $locale): string
    {
        return trim($this->selector->choose($line, max(self::LARGE_COUNTS), $locale));
    }

    /**
     * "one|many" as Rust's plural forms, by asking MessageSelector what PHP shows for each count
     * and ICU which category the count is in. Counts that differ from the rest of their category,
     * such as "{0}", get a form of their own.
     *
     * @return ?array<string, string>
     */
    private function pluralForms(string $line, string $locale, string $key): ?array
    {
        if (! class_exists(MessageFormatter::class)) {
            $this->warnings[] = "{$locale}: \"{$key}\" has plural forms, which need PHP's intl extension to convert";

            return null;
        }

        $byCategory = [];
        foreach ([...range(0, 200), ...self::LARGE_COUNTS] as $count) {
            $category = MessageFormatter::formatMessage(
                $locale,
                '{0, plural, zero{zero} one{one} two{two} few{few} many{many} other{other}}',
                [$count],
            );
            $byCategory[$category][$count] = trim($this->selector->choose($line, $count, $locale));
        }

        $forms = $exact = [];
        foreach ($byCategory as $category => $texts) {
            // On a tie, the larger count is the rule and the smaller one the exception...
            $usual = array_count_values(array_reverse($texts));
            arsort($usual);
            $forms[$category] = (string) array_key_first($usual);
            foreach ($texts as $count => $text) {
                if ($text !== $forms[$category]) {
                    $exact[$count] = $text;
                }
            }
        }

        if (count($exact) > self::MAX_EXACT_FORMS) {
            $this->warnings[] = "{$locale}: the ranges of \"{$key}\" don't fit plural forms; translate it in the Rust app";

            return null;
        }

        // Rust requires "other", which some languages use only for fractions...
        $forms['other'] ??= $this->forLargeCounts($line, $locale);
        ksort($exact);

        $ordered = [];
        foreach ($exact as $count => $text) {
            $ordered["={$count}"] = $text;
        }
        foreach (['zero', 'one', 'two', 'few', 'many', 'other'] as $category) {
            if (isset($forms[$category])) {
                $ordered[$category] = $forms[$category];
            }
        }

        return $ordered;
    }
}
