<?php

namespace Oxidize\Console;

use Illuminate\Console\Command;
use Oxidize\Manifest;
use Oxidize\Toolchain;
use Symfony\Component\Process\Process;

/**
 * Runs the Rust app's own `laravel oxidize:import` in ./rust, so it works from the PHP app
 * like every other Oxidize command.
 */
class ImportCommand extends Command
{
    protected $signature = 'oxidize:import
        {tables?* : The tables to generate Laravel Rust models for}
        {--all : Every table on the connection}
        {--connection= : The Laravel Rust database connection to inspect}
        {--check : Fail if model files are missing or different, without writing}
        {--force : Replace model files whose content differs}';

    protected $description = 'Generate Laravel Rust models in ./rust/src/models from existing tables';

    public function handle(Manifest $manifest, Toolchain $toolchain): int
    {
        $rust = $manifest->rustPath();
        if (! is_file($rust.'/Cargo.toml')) {
            $this->components->error("No Rust app in {$rust}. Run php artisan oxidize:install first.");

            return self::FAILURE;
        }
        if ($toolchain->laravelCli() === null) {
            $this->components->error('The Laravel Rust CLI was not found.');
            $this->line($toolchain->installInstructions());

            return self::FAILURE;
        }

        $command = [$toolchain->laravelCli(), 'oxidize:import', ...$this->argument('tables')];
        foreach (['all', 'check', 'force'] as $flag) {
            if ($this->option($flag)) {
                $command[] = "--$flag";
            }
        }
        if ($this->option('connection')) {
            $command[] = '--connection='.$this->option('connection');
        }

        $process = new Process($command, $rust, $toolchain->rustEnvironment(), null, null);

        return $process->run(fn (string $type, string $output) => $this->output->write($output));
    }
}
