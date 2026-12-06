<?php

namespace App\Jobs;

use App\Models\User;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\DB;

/**
 * An ordinary application job that the Rust checkout queues through the builder
 * `php artisan oxidize:jobs` generated, without a PHP handler in between.
 */
class ConfirmOrder implements ShouldQueue
{
    use Queueable;

    public $tries = 2;

    public function __construct(
        public User $user,
        public int $orderId,
        public array $items,
    ) {}

    public function handle(): void
    {
        DB::table('order_confirmations')->insert([
            'order_id' => $this->orderId,
            'email' => $this->user->email,
            'message_id' => $this->job?->uuid() ?? '',
            'attempt' => $this->attempts(),
            'created_at' => now(),
            'updated_at' => now(),
        ]);
    }
}
