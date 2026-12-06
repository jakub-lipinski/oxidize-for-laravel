<?php

namespace Oxidize\Fixtures;

use Illuminate\Broadcasting\InteractsWithSockets;
use Illuminate\Broadcasting\PrivateChannel;
use Illuminate\Contracts\Broadcasting\ShouldBroadcast;
use Illuminate\Foundation\Events\Dispatchable;
use Illuminate\Queue\SerializesModels;

/**
 * A broadcast event with scalar properties, as apps commonly send from Rust. `oxidize:fixtures`
 * broadcasts it and describes it with `oxidize:jobs`, so the tests can rebuild PHP's payload.
 */
class WalletBalanceUpdated implements ShouldBroadcast
{
    use Dispatchable, InteractsWithSockets, SerializesModels;

    public $tries = 5;

    /** Its own queue, so a running worker never picks up the fixture broadcasts. */
    public $broadcastQueue = 'oxidize-fixtures-broadcast';

    public function __construct(
        public int $userId,
        public int $balance,
        public int $delta,
        public string $reason,
    ) {}

    public function broadcastOn(): array
    {
        return [new PrivateChannel('wallets.'.$this->userId)];
    }
}
