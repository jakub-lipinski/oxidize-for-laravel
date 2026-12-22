<?php

namespace Oxidize\Fixtures;

use Laravel\Ai\Concerns\RemembersConversations;
use Laravel\Ai\Contracts\Agent;
use Laravel\Ai\Contracts\Conversational;
use Laravel\Ai\Contracts\HasTools;
use Laravel\Ai\Promptable;

/** The agent whose conversations `oxidize:fixtures` records. Needs laravel/ai. */
class OrderAssistant implements Agent, Conversational, HasTools
{
    use Promptable, RemembersConversations;

    public function instructions(): string
    {
        return 'You help customers with their orders.';
    }

    public function tools(): iterable
    {
        return [new LookUpOrder, new CancelOrder];
    }
}
