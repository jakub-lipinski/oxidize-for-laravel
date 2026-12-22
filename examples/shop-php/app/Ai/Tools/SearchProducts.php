<?php

namespace App\Ai\Tools;

use App\Models\Product;
use App\Models\User;
use Illuminate\Contracts\JsonSchema\JsonSchema;
use Laravel\Ai\Contracts\Tool;
use Laravel\Ai\Tools\Request;

class SearchProducts implements Tool
{
    public function __construct(public User $buyer) {}

    /** Both apps use one name, because the model sees earlier calls from either of them. */
    public function name(): string
    {
        return 'search_products';
    }

    public function description(): string
    {
        return 'Search the catalog by the start of a product name.';
    }

    public function handle(Request $request): string
    {
        $products = Product::with('category')
            ->whereLike('name', $request['query'].'%')
            ->orderBy('name')
            ->limit(5)
            ->get()
            ->map(fn (Product $product) => [
                'name' => $product->name,
                'category' => $product->category->name,
                'price' => number_format($product->netCentsFor($this->buyer) / 100, 2, '.', ''),
            ]);

        return json_encode(['products' => $products], JSON_THROW_ON_ERROR);
    }

    public function schema(JsonSchema $schema): array
    {
        return ['query' => $schema->string()->description('The start of the product name, such as Bolt.')->required()];
    }
}
