<?php

namespace Tests\Feature;

use App\Ai\Agents\ShopAssistant;
use App\Models\User;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;
use Tests\TestCase;

class AssistantTest extends TestCase
{
    use RefreshDatabase;

    public function test_guests_are_sent_to_the_login_page(): void
    {
        $this->get('/assistant')->assertRedirect('/login');
        $this->postJson('/assistant/php', ['message' => 'Hello'])->assertUnauthorized();
    }

    public function test_the_answer_uses_the_customers_prices_and_is_kept(): void
    {
        $buyer = User::factory()->create(['is_b2b' => true]);
        $category = DB::table('categories')->insertGetId(['name' => 'Fasteners']);
        DB::table('products')->insert(['category_id' => $category, 'sku' => 'BOLT-1', 'name' => 'Bolt 1', 'net_cents' => 1137]);
        Http::fake(['*/chat/completions' => Http::sequence()
            ->push($this->chunks(['tool_calls' => [[
                'index' => 0,
                'id' => 'call_1',
                'type' => 'function',
                'function' => ['name' => 'search_products', 'arguments' => '{"query":"Bolt"}'],
            ]]], 'tool_calls'))
            ->push($this->chunks(['content' => 'Bolt 1 costs €9.66.'], 'stop')),
        ]);

        $answer = $this->actingAs($buyer)->postJson('/assistant/php', ['message' => 'Do you have bolts?'])->assertOk();

        $this->assertStringContainsString('Bolt 1 costs', $answer->streamedContent());
        $this->get('/assistant')
            ->assertSeeInOrder(['Do you have bolts?', 'Answered by PHP', 'Bolt 1', '€9.66', 'Bolt 1 costs €9.66.']);
    }

    public function test_the_page_shows_what_rust_answered(): void
    {
        $buyer = User::factory()->create();
        $row = fn (string $id, array $values) => $values + [
            'id' => $id,
            'conversation_id' => 'conversation',
            'participant_type' => User::class,
            'participant_id' => $buyer->id,
            'agent' => ShopAssistant::class,
            'attachments' => '[]',
            'steps' => '[]',
            'usage' => '[]',
            'meta' => '[]',
            'status' => 'completed',
        ];
        DB::table('agent_conversation_messages')->insert([
            $row('1', ['role' => 'user', 'content' => 'Which one is the cheapest?']),
            $row('2', [
                'role' => 'assistant',
                'content' => 'Bolt 2 is.',
                // Rust stores a tool's JSON as JSON, PHP as text...
                'steps' => json_encode([['content' => 'Bolt 2 is.', 'tool_calls' => [[
                    'id' => 'call_1',
                    'name' => 'search_products',
                    'arguments' => ['query' => 'Bolt'],
                    'result' => ['products' => [['name' => 'Bolt 2', 'category' => 'Fasteners', 'price' => '4.20']]],
                ]]]]),
                'meta' => json_encode(['provider' => 'ollama', 'model' => 'demo']),
            ]),
        ]);

        $this->actingAs($buyer)->get('/assistant')
            ->assertSeeInOrder(['Which one is the cheapest?', 'Answered by Rust', 'Bolt 2', '€4.20', 'Bolt 2 is.']);
        $this->actingAs(User::factory()->create())->get('/assistant')->assertDontSee('Bolt 2');
    }

    private function chunks(array $delta, string $reason): string
    {
        return collect([['delta' => $delta, 'finish_reason' => null], ['delta' => [], 'finish_reason' => $reason]])
            ->map(fn (array $choice) => 'data: '.json_encode(['id' => 'chatcmpl-1', 'model' => 'demo', 'choices' => [['index' => 0] + $choice]])."\n\n")
            ->implode('')."data: [DONE]\n\n";
    }
}
