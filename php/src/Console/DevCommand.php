<?php

namespace Oxidize\Console;

use Illuminate\Console\Command;
use Oxidize\Manifest;
use Oxidize\Toolchain;
use Symfony\Component\Process\ExecutableFinder;
use Symfony\Component\Process\PhpExecutableFinder;
use Symfony\Component\Process\Process;
use Throwable;

class DevCommand extends Command
{
    protected $signature = 'oxidize:dev
        {--port= : The port of the one URL to open (default: the first free port from 8000)}
        {--php-port= : The port for php artisan serve (default: a free port)}
        {--no-herd : Start php artisan serve even when Herd serves this app}';

    protected $description = 'Run the PHP and Rust apps behind one URL: Rust routes in Rust, everything else in PHP';

    /** @var array<string, Process> */
    private array $processes = [];

    /** @var array<string, string> Unfinished output lines, by process. */
    private array $partial = [];

    private bool $stopping = false;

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

        $manifest->write();

        $port = (int) ($this->option('port') ?: self::freePort(8000));
        [$upstream, $upstreamHost] = $this->startPhp();
        if ($upstream === null) {
            return self::FAILURE;
        }

        $this->start('rust', new Process([$toolchain->laravelCli(), 'dev'], $rust, [
            ...$toolchain->rustEnvironment(),
            'SERVER_PORT' => (string) $port,
            'OXIDIZE_FRONT_DOOR' => $upstream,
            'OXIDIZE_FRONT_DOOR_HOST' => $upstreamHost ? 'upstream' : '',
            'FORCE_COLOR' => '1',
        ], null, null));

        $this->trapSignals();

        $url = "http://127.0.0.1:$port";
        $announced = false;
        while (! $this->stopping) {
            foreach ($this->processes as $name => $process) {
                if (! $process->isRunning()) {
                    $this->flush($name);
                    $this->components->error("The $name process stopped (exit code {$process->getExitCode()}). Stopping the others.");
                    $this->stopAll();

                    return self::FAILURE;
                }
            }

            if (! $announced && self::answers($url.'/oxidize/health')) {
                $announced = true;
                $this->newLine();
                $this->components->info("Open $url");
                $this->line("  Rust routes are served by Rust; everything else comes from PHP at $upstream.");
                $this->line('  Press Ctrl+C to stop both apps.');
                $this->newLine();
            }

            usleep(100_000);
        }

        $this->stopAll();

        return self::SUCCESS;
    }

    /**
     * Uses this app's Herd site, or starts php artisan serve.
     *
     * @return array{0: ?string, 1: bool} The PHP app's URL and whether its host must be kept.
     */
    private function startPhp(): array
    {
        if (! $this->option('no-herd') && ($site = $this->herdSite()) !== null) {
            $this->components->info("Herd serves this app at $site. Rust will pass other requests to it.");

            return [$site, true];
        }

        $port = (int) ($this->option('php-port') ?: self::freePort(8100));
        $php = (new PhpExecutableFinder)->find(false) ?: 'php';
        $this->start('php', new Process([$php, 'artisan', 'serve', '--host=127.0.0.1', "--port=$port", '--no-reload'], base_path(), null, null, null));

        $url = "http://127.0.0.1:$port";
        $deadline = microtime(true) + 30;
        while (! self::answers($url.'/up', anyStatus: true)) {
            if (microtime(true) > $deadline || ! $this->processes['php']->isRunning()) {
                $this->flush('php');
                $this->components->error('php artisan serve did not start.');
                $this->stopAll();

                return [null, false];
            }
            usleep(100_000);
        }

        return [$url, false];
    }

    /** The URL Herd serves this app at, from `herd parked --json`. */
    private function herdSite(): ?string
    {
        $herd = (new ExecutableFinder)->find('herd');
        if ($herd === null) {
            return null;
        }

        try {
            $process = new Process([$herd, 'parked', '--json']);
            $process->setTimeout(15);
            $process->run();
            $sites = json_decode($process->getOutput(), true);
        } catch (Throwable) {
            return null;
        }

        $base = realpath(base_path());
        foreach (is_array($sites) ? $sites : [] as $site) {
            if (isset($site['path'], $site['url']) && realpath($site['path']) === $base) {
                return rtrim($site['url'], '/');
            }
        }

        return null;
    }

    private function start(string $name, Process $process): void
    {
        $this->processes[$name] = $process;
        $this->partial[$name] = '';
        $process->start(function (string $type, string $output) use ($name) {
            $this->partial[$name] .= $output;
            while (($newline = strpos($this->partial[$name], "\n")) !== false) {
                $this->prefixed($name, substr($this->partial[$name], 0, $newline));
                $this->partial[$name] = substr($this->partial[$name], $newline + 1);
            }
        });
    }

    private function prefixed(string $name, string $line): void
    {
        $color = $name === 'rust' ? '208' : '75';
        $prefix = $this->output->isDecorated() ? "\e[38;5;{$color}m[$name]\e[0m" : "[$name]";

        $this->output->writeln($prefix.' '.rtrim($line, "\r"), \Symfony\Component\Console\Output\OutputInterface::OUTPUT_RAW);
    }

    private function flush(string $name): void
    {
        if (($this->partial[$name] ?? '') !== '') {
            $this->prefixed($name, $this->partial[$name]);
            $this->partial[$name] = '';
        }
    }

    private function trapSignals(): void
    {
        $stop = function () {
            $this->stopping = true;
        };

        if (function_exists('pcntl_async_signals') && defined('SIGINT')) {
            $this->trap([SIGINT, SIGTERM], $stop);
        }

        if (function_exists('sapi_windows_set_ctrl_handler')) {
            sapi_windows_set_ctrl_handler(function () use ($stop) {
                $stop();
            });
        }
    }

    private function stopAll(): void
    {
        foreach (array_reverse($this->processes) as $name => $process) {
            if ($process->isRunning()) {
                // `laravel dev` runs npm, nodemon, cargo and the server below it. Remember the
                // whole tree first: if the CLI exits before its children, they would be orphaned...
                $tree = self::descendants((int) $process->getPid());
                $process->stop(5);
                self::stopTree($tree);
            }
            $this->flush($name);
        }

        $this->newLine();
        $this->components->info('Stopped.');
    }

    /** @return list<int> The process IDs below $pid, deepest first, on macOS and Linux. */
    private static function descendants(int $pid): array
    {
        if ($pid <= 0 || PHP_OS_FAMILY === 'Windows') {
            return [];
        }

        $ps = new Process(['ps', '-A', '-o', 'pid=,ppid=']);
        $ps->run();
        $children = [];
        foreach (preg_split('/\R/', trim($ps->getOutput())) as $line) {
            if (preg_match('/^\s*(\d+)\s+(\d+)\s*$/', $line, $match)) {
                $children[(int) $match[2]][] = (int) $match[1];
            }
        }

        $found = [];
        $walk = function (int $parent) use (&$walk, &$found, $children) {
            foreach ($children[$parent] ?? [] as $child) {
                $walk($child);
                $found[] = $child;
            }
        };
        $walk($pid);

        return $found;
    }

    /** SIGTERM, then SIGKILL after two seconds, for the processes still running. */
    private static function stopTree(array $pids): void
    {
        if ($pids === []) {
            return;
        }
        if (! function_exists('posix_kill')) {
            (new Process(['kill', '-TERM', ...array_map('strval', $pids)]))->run();
            usleep(2_000_000);
            (new Process(['kill', '-KILL', ...array_map('strval', $pids)]))->run();

            return;
        }

        $alive = fn () => array_values(array_filter($pids, fn ($pid) => @posix_kill($pid, 0)));
        foreach ($alive() as $pid) {
            @posix_kill($pid, 15);
        }
        $deadline = microtime(true) + 2;
        while ($alive() !== [] && microtime(true) < $deadline) {
            usleep(100_000);
        }
        foreach ($alive() as $pid) {
            @posix_kill($pid, 9);
        }
    }

    private static function freePort(int $from): int
    {
        for ($port = $from; $port < $from + 100; $port++) {
            $socket = @stream_socket_server("tcp://127.0.0.1:$port");
            if ($socket !== false) {
                fclose($socket);

                return $port;
            }
        }

        $socket = stream_socket_server('tcp://127.0.0.1:0');
        $port = (int) substr(strrchr(stream_socket_get_name($socket, false), ':'), 1);
        fclose($socket);

        return $port;
    }

    private static function answers(string $url, bool $anyStatus = false): bool
    {
        $context = stream_context_create(['http' => ['timeout' => 1, 'ignore_errors' => true]]);
        $body = @file_get_contents($url, false, $context);
        if ($body === false) {
            return false;
        }

        $headers = function_exists('http_get_last_response_headers') ? http_get_last_response_headers() : ($http_response_header ?? []);

        return $anyStatus || str_contains($headers[0] ?? '', ' 200');
    }
}
