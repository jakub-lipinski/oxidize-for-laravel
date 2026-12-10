<?php

namespace Oxidize;

use Symfony\Component\Process\ExecutableFinder;
use Symfony\Component\Process\Process;

/**
 * Finds Rust (rustc and cargo 1.99 or later) and the Laravel Rust CLI. Oxidize never
 * installs them: it prints the official install commands for the current OS instead.
 */
class Toolchain
{
    public const MINIMUM_RUST = '1.99.0';

    private ?string $rustVersion = null;

    private string|false|null $laravelCli = null;

    /** @return list<string> What is missing or too old, as messages. */
    public function missing(): array
    {
        $missing = [];

        $rustc = $this->version(['rustc', '--version'], '/^rustc (\d+\.\d+\.\d+)/');
        if ($rustc === null) {
            $missing[] = 'Rust is not installed (rustc was not found on PATH).';
        } elseif (version_compare($rustc, self::MINIMUM_RUST, '<')) {
            $missing[] = "Rust $rustc is too old. Laravel Rust needs ".self::MINIMUM_RUST.' or later: run `rustup update`.';
        }
        $this->rustVersion = $rustc === null ? null : "rustc $rustc";

        if ($this->version(['cargo', '--version'], '/^cargo (\d+\.\d+\.\d+)/') === null) {
            $missing[] = 'Cargo is not installed (cargo was not found on PATH).';
        }

        if ($this->laravelCli() === null) {
            $missing[] = 'The Laravel Rust CLI was not found. Herd and the Composer installer also provide a `laravel` command, but it must print "Laravel CLI" for `laravel --version`.';
        }

        return $missing;
    }

    public function rustVersion(): ?string
    {
        return $this->rustVersion;
    }

    /** The Laravel Rust CLI: ~/.laravel/bin/laravel first, then `laravel` on PATH. */
    public function laravelCli(): ?string
    {
        if ($this->laravelCli !== null) {
            return $this->laravelCli ?: null;
        }

        $home = getenv('HOME') ?: getenv('USERPROFILE') ?: '';
        $candidates = [];
        foreach (['laravel', 'laravel.exe'] as $name) {
            $candidates[] = $home.DIRECTORY_SEPARATOR.'.laravel'.DIRECTORY_SEPARATOR.'bin'.DIRECTORY_SEPARATOR.$name;
        }
        $candidates[] = (new ExecutableFinder)->find('laravel');

        foreach (array_filter($candidates) as $candidate) {
            if (is_file($candidate) && $this->version([$candidate, '--version'], '/^Laravel CLI\b/') !== null) {
                return $this->laravelCli = $candidate;
            }
        }

        $this->laravelCli = false;

        return null;
    }

    /**
     * Environment overrides for a process in the Rust app: they unset the variables Laravel's
     * Dotenv put into this process from the PHP app's .env (Illuminate/Support/Env.php enables
     * putenv by default), so the Rust app reads its own rust/.env instead.
     *
     * @return array<string, false>
     */
    public function rustEnvironment(): array
    {
        $file = app()->environmentFilePath();
        if (! is_file($file)) {
            return [];
        }

        try {
            $keys = array_keys(\Dotenv\Dotenv::parse((string) file_get_contents($file)));
        } catch (\Throwable) {
            return [];
        }

        return array_fill_keys(array_values(array_filter($keys, fn ($key) => getenv($key) !== false)), false);
    }

    /** The official install commands for this OS. */
    public function installInstructions(): string
    {
        if (PHP_OS_FAMILY === 'Windows') {
            return <<<'TXT'
            Install the missing tools, open a new terminal, and run this command again:

              Rust:          download and run rustup-init.exe from https://rustup.rs
              Laravel CLI:   powershell -ExecutionPolicy Bypass -c "irm https://laravel.com/install.ps1 | iex"

            The Laravel CLI installs to %USERPROFILE%\.laravel\bin. If `laravel --version` prints
            another installer, move that directory above Herd's or Composer's in your user Path.
            TXT;
        }

        return <<<'TXT'
        Install the missing tools, open a new terminal, and run this command again:

          Rust:          curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
          Laravel CLI:   curl -fsSL https://laravel.com/install.sh | sh

        The Laravel CLI installs to ~/.laravel/bin. If `laravel --version` prints another
        installer (Herd or laravel/installer), move ~/.laravel/bin ahead of it on your PATH.
        TXT;
    }

    /** Runs a version command and returns the first capture of $pattern, or '' with no capture. */
    private function version(array $command, string $pattern): ?string
    {
        try {
            $process = new Process($command);
            $process->setTimeout(30);
            $process->run();
        } catch (\Throwable) {
            return null;
        }

        if (! $process->isSuccessful() || ! preg_match($pattern, trim($process->getOutput()), $match)) {
            return null;
        }

        return $match[1] ?? '';
    }
}
