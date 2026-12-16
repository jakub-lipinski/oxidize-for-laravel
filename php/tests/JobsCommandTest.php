<?php

use Illuminate\Contracts\Broadcasting\ShouldBroadcastNow;
use Illuminate\Contracts\Queue\ShouldBeUnique;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\File;
use Oxidize\Fixtures\SyncCustomer;
use Oxidize\Fixtures\WalletBalanceUpdated;
use Oxidize\PhpJobs;

class JobWithConstructorCode implements ShouldQueue
{
    use Queueable;

    public function __construct(public int $orderId)
    {
        $this->onQueue('orders');
    }
}

class JobWithPlainParameter implements ShouldQueue
{
    use Queueable;

    public int $orderId;

    public function __construct(int $orderId) {}
}

class JobWithUntypedProperty implements ShouldQueue
{
    use Queueable;

    public function __construct(public $orderId) {}
}

class JobWithUnionType implements ShouldQueue
{
    use Queueable;

    public function __construct(public int|string $orderId) {}
}

class JobWithAbstractModel implements ShouldQueue
{
    use Queueable;

    public function __construct(public Model $user) {}
}

class JobWithTriesMethod implements ShouldQueue
{
    use Queueable;

    public function __construct(public int $orderId) {}

    public function tries(): int
    {
        return 3;
    }
}

class UniqueJob implements ShouldBeUnique, ShouldQueue
{
    use Queueable;

    public function __construct(public int $orderId) {}
}

class ImmediateBroadcast implements ShouldBroadcastNow
{
    public function __construct(public int $orderId) {}

    public function broadcastOn(): array
    {
        return [];
    }
}

class NotQueued
{
    public function __construct(public int $orderId) {}
}

class JobWithoutArguments implements ShouldQueue
{
    use Queueable;

    public $tries = 2;

    public function __construct(
        // Nothing to pass...
    ) {}
}

it('describes a queued job as PHP dispatches it', function () {
    $spec = app(PhpJobs::class)->describe(SyncCustomer::class);

    expect($spec['kind'])->toBe('job')
        ->and(array_column($spec['slots'], 'name'))->toBe(['user', 'referrer', 'status', 'items', 'note', 'total', 'gift'])
        ->and(array_column($spec['slots'], 'type'))->toBe(['model', 'model', 'enum', 'array', 'string', 'float', 'bool'])
        ->and($spec['slots'][1]['nullable'])->toBeTrue()
        ->and($spec['slots'][0]['model'])->toBe(['class' => 'Illuminate\Foundation\Auth\User', 'connection' => null, 'key' => 'int'])
        ->and(array_column($spec['object']['properties'], 'key'))->toBe(['user', 'referrer', 'status', "\0*\0items", "\0".SyncCustomer::class."\0note", 'total', 'gift', 'queue', 'delay'])
        ->and($spec['payload']['maxTries'])->toBe(3)
        ->and($spec['payload']['backoff'])->toBe('5,10')
        ->and($spec['payload']['timeout'])->toBe(30)
        ->and($spec['payload']['data']['commandName'])->toBe(SyncCustomer::class)
        ->and($spec['wrapper'])->toBeNull()
        ->and($spec['horizon']['model_tags'])->toBe(['user', 'referrer']);
});

it('describes a broadcast event inside BroadcastEvent', function () {
    $spec = app(PhpJobs::class)->describe(WalletBalanceUpdated::class);

    expect($spec['kind'])->toBe('broadcast')
        ->and($spec['queue'])->toBe('oxidize-fixtures-broadcast')
        ->and($spec['wrapper']['class'])->toBe('Illuminate\Broadcasting\BroadcastEvent')
        ->and(collect($spec['wrapper']['properties'])->firstWhere('key', 'event'))->toBe(['key' => 'event', 'event' => true])
        ->and(collect($spec['object']['properties'])->firstWhere('key', 'socket')['option'])->toBe('socket')
        ->and($spec['payload']['maxTries'])->toBe(5)
        ->and($spec['payload']['data']['commandName'])->toBe('Illuminate\Broadcasting\BroadcastEvent')
        ->and($spec['horizon']['type'])->toBe('broadcast');
});

it('refuses classes Rust cannot queue as PHP does', function (string $class, string $reason) {
    expect(fn () => app(PhpJobs::class)->describe($class))
        ->toThrow(InvalidArgumentException::class, $reason);
})->with([
    [JobWithConstructorCode::class, 'constructor runs code'],
    [JobWithPlainParameter::class, 'isn\'t a promoted property'],
    [JobWithUntypedProperty::class, 'needs a single type'],
    [JobWithUnionType::class, 'needs a single type'],
    [JobWithAbstractModel::class, 'has the type Illuminate\Database\Eloquent\Model'],
    [JobWithTriesMethod::class, 'defines tries()'],
    [UniqueJob::class, 'is unique'],
    [ImmediateBroadcast::class, 'ShouldBroadcastNow'],
    [NotQueued::class, 'neither ShouldQueue nor ShouldBroadcast'],
    ['App\Jobs\Missing', 'doesn\'t exist'],
]);

it('renders a builder without arguments', function () {
    $jobs = app(PhpJobs::class);
    $source = $jobs->render($jobs->describe(JobWithoutArguments::class));

    expect($source)->toContain('    pub fn new() -> PhpJob {'."\n".'        PhpJob::from_spec(SPEC)'."\n".'    }')
        ->and($jobs->module(JobWithoutArguments::class))->toBe('job_without_arguments');
});

it('writes, checks and declares the generated modules', function () {
    $path = sys_get_temp_dir().'/oxidize-jobs-'.uniqid();

    try {
        $this->artisan('oxidize:jobs', ['classes' => [SyncCustomer::class, WalletBalanceUpdated::class], '--path' => $path])
            ->assertSuccessful();

        expect(File::get("$path/mod.rs"))->toContain("pub mod sync_customer;\npub mod wallet_balance_updated;\n")
            ->and(File::get("$path/sync_customer.rs"))->toStartWith('//! '.PhpJobs::GENERATED)
            ->and(File::get("$path/sync_customer.rs"))->toContain('pub enum OrderStatus {');

        $this->artisan('oxidize:jobs', ['classes' => [SyncCustomer::class], '--path' => $path, '--check' => true])
            ->assertSuccessful();

        // A second run changes nothing, and mod.rs keeps one line per module...
        $this->artisan('oxidize:jobs', ['classes' => [SyncCustomer::class], '--path' => $path])
            ->assertSuccessful();
        expect(substr_count(File::get("$path/mod.rs"), 'pub mod sync_customer;'))->toBe(1);

        File::append("$path/sync_customer.rs", "// edited\n");
        $this->artisan('oxidize:jobs', ['classes' => [SyncCustomer::class], '--path' => $path, '--check' => true])
            ->assertFailed();

        File::put("$path/wallet_balance_updated.rs", "// mine\n");
        $this->artisan('oxidize:jobs', ['classes' => [WalletBalanceUpdated::class], '--path' => $path])
            ->assertFailed();
        expect(File::get("$path/wallet_balance_updated.rs"))->toBe("// mine\n");

        $this->artisan('oxidize:jobs', ['classes' => [WalletBalanceUpdated::class], '--path' => $path, '--force' => true])
            ->assertSuccessful();
        expect(File::get("$path/wallet_balance_updated.rs"))->toStartWith('//! '.PhpJobs::GENERATED);

        $this->artisan('oxidize:jobs', ['classes' => [UniqueJob::class], '--path' => $path])
            ->assertFailed();
        expect(File::exists("$path/unique_job.rs"))->toBeFalse();
    } finally {
        File::deleteDirectory($path);
    }
});
