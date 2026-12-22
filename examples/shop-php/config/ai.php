<?php

return [

    // The demo's model speaks the Chat Completions format: examples/fake-llm by default, or a real
    // one such as Ollama at http://localhost:11434/v1.
    'default' => 'openai-compatible',

    'providers' => [
        'openai-compatible' => [
            'driver' => 'openai-compatible',
            'url' => env('OPENAI_COMPATIBLE_URL', 'http://127.0.0.1:11434/v1'),
            'key' => env('OPENAI_COMPATIBLE_API_KEY'),
            'models' => [
                'text' => [
                    'default' => env('OPENAI_COMPATIBLE_MODEL', 'demo'),
                ],
            ],
        ],
    ],

    'conversations' => [
        // Otherwise the first message of a conversation asks the model for a title too.
        'generate_title' => false,
    ],

];
