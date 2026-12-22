<?php

namespace App\Http\Controllers;

use App\Ai\Agents\ShopAssistant;
use Illuminate\Http\Request;
use Laravel\Ai\Models\ConversationMessage;
use Symfony\Component\HttpFoundation\Response;

class AssistantController extends Controller
{
    /** The page, with the customer's last conversation, whichever app answered in it. */
    public function show(Request $request)
    {
        $assistant = (new ShopAssistant($request->user()))->continueLastConversation($request->user());

        $messages = ConversationMessage::where('conversation_id', $assistant->currentConversation())
            ->orderBy('id')
            ->get()
            ->map(fn (ConversationMessage $message) => [
                'role' => $message->role,
                'content' => $message->content,
                // The demo's Rust app reaches the model through its `ollama` provider...
                'app' => ($message->meta['provider'] ?? null) === 'ollama' ? 'Rust' : 'PHP',
                'products' => collect($message->tool_results)->flatMap(fn (array $result) => (
                    is_string($result['result']) ? json_decode($result['result'], true) : $result['result']
                )['products'] ?? []),
            ]);

        return view('assistant', ['messages' => $messages]);
    }

    /** `POST /assistant/php`. The Rust app has the same endpoint at `/assistant/rust`. */
    public function reply(Request $request): Response
    {
        $input = $request->validate(['message' => ['required', 'string', 'max:1000'], 'fresh' => ['boolean']]);

        $assistant = new ShopAssistant($request->user());
        $input['fresh'] ?? false
            ? $assistant->forUser($request->user())
            : $assistant->continueLastConversation($request->user());

        $response = $assistant->stream($input['message'])->usingVercelDataProtocol()->toResponse($request);
        // Nginx would hold the words back until its buffer is full...
        $response->headers->set('X-Accel-Buffering', 'no');

        return $response;
    }
}
