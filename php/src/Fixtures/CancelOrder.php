<?php

namespace Oxidize\Fixtures;

use Illuminate\Contracts\JsonSchema\JsonSchema;
use Laravel\Ai\Approvals\Approval;
use Laravel\Ai\Concerns\InteractsWithApprovals;
use Laravel\Ai\Contracts\Approvable;
use Laravel\Ai\Contracts\Tool;
use Laravel\Ai\Tools\Request;

/** A tool that waits for a person's approval. */
class CancelOrder implements Approvable, Tool
{
    use InteractsWithApprovals;

    public function description(): string
    {
        return 'Cancels an order.';
    }

    public function handle(Request $request): string
    {
        return 'Cancelled.';
    }

    public function schema(JsonSchema $schema): array
    {
        return ['order' => $schema->integer()->required()];
    }

    protected function needsApproval(Request $request): Approval|bool
    {
        return Approval::required('Cancelling is final.');
    }
}
