<?php

namespace Oxidize\Fixtures;

use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Auth\User;
use Illuminate\Foundation\Queue\Queueable;

/**
 * A queued job with every kind of property Rust can supply: models (one nullable), an enum,
 * an array, a float, a bool, and protected and private properties. `oxidize:fixtures` dispatches
 * it and describes it with `oxidize:jobs`, so the tests can rebuild PHP's payload.
 */
class SyncCustomer implements ShouldQueue
{
    use Queueable;

    public $tries = 3;

    public $timeout = 30;

    public $backoff = [5, 10];

    public function __construct(
        public User $user,
        public ?User $referrer,
        public OrderStatus $status,
        protected array $items,
        private ?string $note,
        public float $total,
        public bool $gift,
    ) {}

    public function handle(): void
    {
        //
    }
}
