<?php

namespace Oxidize\Console;

use Illuminate\Console\Command;
use Illuminate\Support\Str;
use Oxidize\Manifest;
use Oxidize\RustApp;
use Oxidize\Toolchain;
use Symfony\Component\Process\Process;

/**
 * Prepares the Rust app on the server it runs on: rust/.env from the PHP app's config, a
 * release build, and Supervisor and systemd configs for the server and the oxidize queue worker,
 * as the Laravel Rust deployment guide describes (docs/deployment.md, docs/queues.md).
 */
class DeployCommand extends Command
{
    protected $signature = 'oxidize:deploy
        {--name= : The process name (default: APP_NAME followed by -rust)}
        {--user= : The user the processes run as (default: the current user)}
        {--skip-build : Do not run cargo build --release}';

    protected $description = 'Build the Rust app for production and write its Supervisor and systemd configs';

    public function handle(Manifest $manifest, Toolchain $toolchain): int
    {
        $rust = $manifest->rustPath();
        if (! is_file($rust.'/Cargo.toml')) {
            $this->components->error("No Rust app in {$rust}. Run php artisan oxidize:install first.");

            return self::FAILURE;
        }

        $manifest->write();
        $this->prepareEnvironment($rust);

        if (! $this->option('skip-build')) {
            $this->components->info('Building the Rust app with `cargo build --release`.');
            $build = new Process(['cargo', 'build', '--release'], $rust, $toolchain->rustEnvironment(), null, null);
            if ($build->run(fn (string $type, string $output) => $this->output->write($output)) !== 0) {
                $this->components->error('cargo build --release failed. Its output is above.');

                return self::FAILURE;
            }
        }

        $binary = $this->binary($rust, $toolchain);
        if ($binary === null) {
            return self::FAILURE;
        }
        if (! is_file($binary)) {
            $this->components->error("$binary doesn't exist. Build it with cargo build --release, or run this command without --skip-build.");

            return self::FAILURE;
        }

        $name = $this->option('name') ?: Str::slug((string) config('app.name')).'-rust';
        $user = $this->option('user') ?: $this->currentUser();

        $directory = $rust.'/deploy';
        @mkdir($directory, 0755, true);
        @mkdir($rust.'/storage/logs', 0755, true);
        file_put_contents($directory.'/.gitignore', "# Written by php artisan oxidize:deploy for this server\n*\n");
        file_put_contents($directory.'/supervisor.conf', self::supervisor($name, $user, $rust, $binary));
        file_put_contents($directory."/$name.service", self::systemd($name, $user, $rust, $binary, worker: false));
        file_put_contents($directory."/$name-worker.service", self::systemd($name, $user, $rust, $binary, worker: true));

        $this->components->info("Wrote rust/deploy/supervisor.conf, $name.service and $name-worker.service.");
        $this->line('  The first time, add them to Supervisor or systemd:');
        $this->line("    sudo ln -sf $directory/supervisor.conf /etc/supervisor/conf.d/$name.conf && sudo supervisorctl update");
        $this->line("    sudo cp $directory/*.service /etc/systemd/system/ && sudo systemctl daemon-reload && sudo systemctl enable --now $name $name-worker");
        $this->line('  After every deploy, restart both processes:');
        $this->line("    sudo supervisorctl restart $name $name-worker");
        $this->line("    sudo systemctl restart $name $name-worker");
        $this->line('  Send the Rust routes to Rust with: php artisan oxidize:proxy nginx (or caddy, traefik)');

        return self::SUCCESS;
    }

    /**
     * rust/.env isn't in Git, so a new server gets it the way oxidize:install writes it. The Rust
     * app then runs in the PHP app's environment: a new app's .env says APP_ENV=local and
     * APP_DEBUG=true, and debug mode shows error details to anyone (docs/deployment.md).
     */
    private function prepareEnvironment(string $rust): void
    {
        if (RustApp::connectEnv($rust)) {
            $this->components->info('Wrote rust/.env from the PHP app\'s key, database and Redis settings.');
        }

        $environment = (string) config('app.env');
        $debug = config('app.debug') ? 'true' : 'false';
        if (RustApp::setEnv($rust, ['APP_ENV' => $environment, 'APP_DEBUG' => $debug])) {
            $this->components->info("Set APP_ENV=$environment and APP_DEBUG=$debug in rust/.env, as in the PHP app.");
        }
    }

    /** The release binary: the package's name in Cargo's target directory. */
    private function binary(string $rust, Toolchain $toolchain): ?string
    {
        $metadata = new Process(['cargo', 'metadata', '--format-version', '1', '--no-deps'], $rust, $toolchain->rustEnvironment());
        $metadata->run();
        $data = json_decode($metadata->getOutput(), true);
        $package = $data['packages'][0] ?? null;
        if (! $metadata->isSuccessful() || $package === null) {
            $this->components->error('cargo metadata failed: '.trim($metadata->getErrorOutput()));

            return null;
        }

        foreach ($package['targets'] as $target) {
            if (in_array('bin', $target['kind'], true)) {
                return $data['target_directory'].'/release/'.$target['name'].(PHP_OS_FAMILY === 'Windows' ? '.exe' : '');
            }
        }
        $this->components->error("The Rust app's Cargo.toml has no binary.");

        return null;
    }

    private function currentUser(): string
    {
        if (function_exists('posix_geteuid')) {
            return posix_getpwuid(posix_geteuid())['name'] ?? 'www-data';
        }

        return getenv('USER') ?: 'www-data';
    }

    /**
     * The server stops within SERVER_SHUTDOWN_TIMEOUT (20 s by default) and the worker waits for
     * running jobs, so Supervisor waits longer than both before it kills them.
     */
    public static function supervisor(string $name, string $user, string $rust, string $binary): string
    {
        $program = fn (string $program, string $command, int $wait) => <<<INI
            [program:$program]
            command=$command
            directory=$rust
            user=$user
            autostart=true
            autorestart=true
            stopsignal=TERM
            stopwaitsecs=$wait
            redirect_stderr=true
            stdout_logfile=$rust/storage/logs/$program.log

            INI;

        return "; Written by php artisan oxidize:deploy\n\n"
            .$program($name, self::quote($binary), 30)
            ."\n"
            .$program("$name-worker", self::quote($binary).' queue:work oxidize', 150);
    }

    /** Both Supervisor and systemd split a command on spaces unless it's quoted. */
    private static function quote(string $path): string
    {
        return preg_match('/\s/', $path) ? '"'.$path.'"' : $path;
    }

    public static function systemd(string $name, string $user, string $rust, string $binary, bool $worker): string
    {
        $description = $worker ? "$name queue worker (Laravel Rust)" : "$name (Laravel Rust)";
        $command = self::quote($binary).($worker ? ' queue:work oxidize' : '');
        $wait = $worker ? 150 : 30;

        return <<<UNIT
            # Written by php artisan oxidize:deploy
            [Unit]
            Description=$description
            After=network.target

            [Service]
            User=$user
            WorkingDirectory=$rust
            ExecStart=$command
            Restart=always
            KillSignal=SIGTERM
            TimeoutStopSec=$wait

            [Install]
            WantedBy=multi-user.target

            UNIT;
    }
}
