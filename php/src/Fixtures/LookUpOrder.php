<?php

namespace Oxidize\Fixtures;

use Illuminate\Contracts\JsonSchema\JsonSchema;
use Laravel\Ai\Contracts\Tool;
use Laravel\Ai\Tools\Request;

/** A tool that runs without approval. Without an order it returns the last one. */
class LookUpOrder implements Tool
{
    public function description(): string
    {
        return 'Looks up an order.';
    }

    public function handle(Request $request): string
    {
        return json_encode(
            ['order' => $request['order'] ?? 7, 'status' => 'wysłane', 'url' => 'https://shop.test/orders/7'],
            JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES,
        );
    }

    public function schema(JsonSchema $schema): array
    {
        return ['order' => $schema->integer()];
    }
}
