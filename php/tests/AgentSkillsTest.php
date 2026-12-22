<?php

use Illuminate\Support\Facades\Artisan;
use Symfony\Component\Yaml\Yaml;

function boostPath(string $path = ''): string
{
    return dirname(__DIR__, 2).'/resources/boost'.($path === '' ? '' : '/'.$path);
}

/** @return array<string, string> skill directory name => SKILL.md path */
function skillFiles(): array
{
    $files = [];
    foreach (glob(boostPath('skills/*'), GLOB_ONLYDIR) as $directory) {
        $files[basename($directory)] = $directory.'/SKILL.md';
    }

    return $files;
}

it('ships every skill with the frontmatter Boost and agentskills.io read', function () {
    expect(skillFiles())->toHaveCount(9);

    foreach (skillFiles() as $directory => $file) {
        expect($file)->toBeFile();

        // The same parsing as Laravel Boost's SkillComposer::parseSkillFrontmatter()...
        preg_match('/^\s*---[^\S\r\n]*\R(.*?)\R---[^\S\r\n]*(?:\R|$)/s', file_get_contents($file), $match);
        expect($match)->not->toBeEmpty("$directory has no frontmatter");
        $frontmatter = Yaml::parse($match[1]);

        expect($frontmatter['name'])->toBe($directory)
            ->and($frontmatter['name'])->toMatch('/^oxidize-[a-z0-9]+(-[a-z0-9]+)*$/')
            ->and(strlen($frontmatter['name']))->toBeLessThanOrEqual(64)
            ->and($frontmatter['description'])->toBeString()
            ->and(strlen($frontmatter['description']))->toBeGreaterThan(80)->toBeLessThanOrEqual(1024)
            ->and($frontmatter['description'])->toContain('Use when');
    }
});

it('names only skills that exist', function () {
    $sources = [boostPath('guidelines/core.md'), ...array_values(skillFiles())];

    foreach ($sources as $file) {
        preg_match_all('/`(oxidize-[a-z-]+)`/', file_get_contents($file), $matches);
        foreach (array_unique($matches[1]) as $skill) {
            if ($skill === 'oxidize-laravel') {
                continue; // the crate
            }
            expect(array_key_exists($skill, skillFiles()))->toBeTrue(basename(dirname($file))." names a missing skill $skill");
        }
    }
});

it('uses only Artisan commands and options that exist', function () {
    $commands = Artisan::all();
    $sources = [boostPath('guidelines/core.md'), ...array_values(skillFiles())];

    foreach ($sources as $file) {
        preg_match_all('/php artisan (oxidize:[a-z]+)((?: +(?:--[a-z-]+(?:=\S+)?|nginx|caddy|traefik))*)/', file_get_contents($file), $matches, PREG_SET_ORDER);
        foreach ($matches as [$usage, $name, $arguments]) {
            expect(array_key_exists($name, $commands))->toBeTrue("$usage in ".basename(dirname($file)));
            preg_match_all('/--([a-z-]+)/', $arguments, $options);
            foreach ($options[1] as $option) {
                expect($commands[$name]->getDefinition()->hasOption($option))->toBeTrue("$usage in ".basename(dirname($file)));
            }
        }
    }
});

it('keeps the guideline free of Blade syntax', function () {
    // Boost renders .md guidelines as they are, but the same text goes into the Rust app's AGENTS.md...
    expect(file_get_contents(boostPath('guidelines/core.md')))
        ->toStartWith('## Oxidize for Laravel')
        ->not->toContain('{{')
        ->not->toContain('<!--');
});

it('copies the skills into the Rust app and describes Oxidize in its AGENTS.md', function () {
    $rust = sys_get_temp_dir().'/oxidize-skills-'.uniqid();
    mkdir($rust.'/.agents/skills/writing-laravel-rust-apps', 0755, true);
    file_put_contents($rust.'/.agents/skills/writing-laravel-rust-apps/SKILL.md', "framework skill\n");
    file_put_contents($rust.'/AGENTS.md', "# App\n\nThe framework's instructions.\n");

    try {
        expect(runInstallStep('addAgentSkills', $rust))->toHaveCount(2);

        foreach (skillFiles() as $directory => $file) {
            expect(file_get_contents("$rust/.agents/skills/$directory/SKILL.md"))->toBe(file_get_contents($file));
        }
        expect(file_get_contents($rust.'/.agents/skills/writing-laravel-rust-apps/SKILL.md'))->toBe("framework skill\n");

        $agents = file_get_contents($rust.'/AGENTS.md');
        expect($agents)
            ->toStartWith("# App\n\nThe framework's instructions.\n\n<!-- oxidize:start -->\n## Oxidize for Laravel")
            ->toEndWith("<!-- oxidize:end -->\n");

        // A second run changes nothing...
        expect(runInstallStep('addAgentSkills', $rust))->toBe([])
            ->and(file_get_contents($rust.'/AGENTS.md'))->toBe($agents);

        // ...and a later one replaces outdated copies and the section in place, keeping the rest.
        file_put_contents("$rust/.agents/skills/oxidize-queue-bridge/SKILL.md", 'old');
        file_put_contents($rust.'/AGENTS.md', str_replace('## Oxidize for Laravel', '## Old', $agents)."\nMy notes.\n");
        expect(runInstallStep('addAgentSkills', $rust))->toHaveCount(2)
            ->and(file_get_contents("$rust/.agents/skills/oxidize-queue-bridge/SKILL.md"))->toBe(file_get_contents(skillFiles()['oxidize-queue-bridge']))
            ->and(file_get_contents($rust.'/AGENTS.md'))->toBe($agents."\nMy notes.\n");
    } finally {
        (new Illuminate\Filesystem\Filesystem)->deleteDirectory($rust);
    }
});

it('adds the skills to a Rust app without AGENTS.md', function () {
    $rust = sys_get_temp_dir().'/oxidize-skills-'.uniqid();
    mkdir($rust);

    try {
        expect(runInstallStep('addAgentSkills', $rust))->toHaveCount(1)
            ->and("$rust/.agents/skills/oxidize-troubleshooting/SKILL.md")->toBeFile()
            ->and("$rust/AGENTS.md")->not->toBeFile();
    } finally {
        (new Illuminate\Filesystem\Filesystem)->deleteDirectory($rust);
    }
});
