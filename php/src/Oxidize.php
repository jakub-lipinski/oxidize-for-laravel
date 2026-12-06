<?php

namespace Oxidize;

use Illuminate\Contracts\Foundation\Application;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Redis;
use Illuminate\Support\Str;
use InvalidArgumentException;
use Oxidize\Exceptions\UnknownRustMessage;
use Oxidize\Jobs\HandleRustMessage;
use stdClass;

/**
 * The message bridge between this app and the Laravel for Rust app. Messages travel in a
 * neutral envelope: {"v":1,"id":uuid,"name":"orders.confirmation","payload":{...},"attempts":n,"created_at":unix}.
 */
class Oxidize
{
    /** The envelope format this version reads and writes. */
    public const VERSION = 1;

    /** This package's version, released in lockstep with the oxidize-laravel crate. */
    public const PACKAGE_VERSION = '0.4.0';

    /**
     * Handler classes by message name.
     *
     * @var array<string, class-string>
     */
    protected array $handlers = [];

    public function __construct(protected Application $app) {}

    /**
     * Run messages named $name from the Rust app with $handler. Its handle() method is called with
     * method injection, and may take the payload as `array $payload`, the whole envelope as
     * `array $message`, and the queued job as `HandleRustMessage $job` (for attempts() or fail()).
     *
     * @param  class-string  $handler
     */
    public function handle(string $name, string $handler): static
    {
        $this->handlers[$name] = $handler;

        return $this;
    }

    /**
     * The handler class registered for a message name.
     *
     * @return class-string|null
     */
    public function handlerFor(string $name): ?string
    {
        return $this->handlers[$name] ?? null;
    }

    /**
     * Send a message to the Rust app, where the handler registered with
     * oxidize_laravel::from_php() for $name runs it. Returns the message ID.
     *
     * @param  array<string, mixed>  $payload
     */
    public function toRust(string $name, array $payload = [], ?string $queue = null, int $delay = 0): string
    {
        $config = $this->app['config']->get('oxidize.rust_queue');
        $queue ??= $config['queue'];
        $now = now()->getTimestamp();

        $message = [
            'v' => self::VERSION,
            'id' => (string) Str::uuid(),
            'name' => $name,
            // An empty payload is an object, not a list...
            'payload' => $payload === [] ? new stdClass : $payload,
            'attempts' => 0,
            'created_at' => $now,
        ];
        $json = json_encode($message, JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE | JSON_THROW_ON_ERROR);

        match ($config['driver']) {
            'database' => DB::connection($config['connection'])->table($config['table'])->insert([
                'queue' => $queue,
                'payload' => $json,
                'attempts' => 0,
                'reserved_at' => null,
                'available_at' => $now + $delay,
                'created_at' => $now,
            ]),
            'redis' => $delay > 0
                ? Redis::connection($config['connection'])->zadd("oxidize:messages:{$queue}:delayed", $now + $delay, $json)
                : Redis::connection($config['connection'])->rpush("oxidize:messages:{$queue}", $json),
            default => throw new InvalidArgumentException("Unsupported Oxidize rust_queue driver [{$config['driver']}]; use database or redis."),
        };

        return $message['id'];
    }

    /**
     * Run a message from the Rust app with its registered handler. Messages with an unknown name
     * or envelope version fail at once, without retries.
     *
     * @param  array<string, mixed>  $message
     */
    public function handleRustMessage(array $message, HandleRustMessage $job): void
    {
        if (($message['v'] ?? null) !== self::VERSION) {
            $job->fail(UnknownRustMessage::version($message['v'] ?? null));

            return;
        }

        $handler = $this->handlerFor($message['name']);

        if ($handler === null) {
            $job->fail(UnknownRustMessage::named($message['name']));

            return;
        }

        $this->app->call([$this->app->make($handler), 'handle'], [
            'payload' => $message['payload'],
            'message' => $message,
            'job' => $job,
        ]);
    }
}
