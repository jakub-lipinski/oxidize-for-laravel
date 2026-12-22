<?php

namespace App\Ai\Agents;

use App\Ai\Tools\SearchProducts;
use App\Models\User;
use Laravel\Ai\Concerns\RemembersConversations;
use Laravel\Ai\Contracts\Agent;
use Laravel\Ai\Contracts\Conversational;
use Laravel\Ai\Contracts\HasTools;
use Laravel\Ai\Promptable;

/** Answers questions about the catalog. `src/ai/shop_assistant.rs` is the same agent in Rust. */
class ShopAssistant implements Agent, Conversational, HasTools
{
    use Promptable, RemembersConversations;

    public function __construct(public User $buyer) {}

    public function instructions(): string
    {
        return 'You help customers of a workshop supplies shop. Search the catalog before you name a product or a price. Prices are net, in euros.';
    }

    public function tools(): iterable
    {
        return [new SearchProducts($this->buyer)];
    }
}
