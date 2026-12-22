@extends('shop')
@section('title', 'Assistant')
@section('content')
<h1>Shop assistant</h1>
<p class="intro">Ask about products and prices. PHP and Rust share the conversation, so you can switch between them after any answer.</p>
<div class="chat" data-token="{{ csrf_token() }}">
    <div role="log" aria-label="Conversation">
    <ol class="messages" id="messages">
        @foreach ($messages as $message)
            @if ($message['role'] === 'user')
                <li class="question"><p>{{ $message['content'] }}</p></li>
            @else
                <li class="answer" data-app="{{ $message['app'] }}">
                    <p class="answered-by">Answered by {{ $message['app'] }}</p>
                    @if ($message['products']->isNotEmpty())
                        <ul class="found">
                            @foreach ($message['products'] as $product)
                                <li><span>{{ $product['name'] }}</span> <span class="price">€{{ $product['price'] }}</span></li>
                            @endforeach
                        </ul>
                    @endif
                    @foreach (explode("\n\n", $message['content']) as $paragraph)
                        <p>{{ $paragraph }}</p>
                    @endforeach
                </li>
            @endif
        @endforeach
    </ol>
    </div>
    <p class="notice" id="empty" @if ($messages->isNotEmpty()) hidden @endif>Try “Do you have bolts?”, then “Which one is the cheapest?”.</p>
    <p class="error" id="chat-error" role="alert"></p>
    <form id="composer">
        <fieldset class="apps">
            <legend>Next answer from</legend>
            <label><input type="radio" name="app" value="PHP" checked> PHP</label>
            <label><input type="radio" name="app" value="Rust"> Rust</label>
        </fieldset>
        <label class="control">Your message <input name="message" maxlength="1000" autocomplete="off" required></label>
        <div class="actions">
            <button type="submit">Send message</button>
            <button type="button" class="secondary" id="fresh" @if ($messages->isEmpty()) hidden @endif>New conversation</button>
        </div>
    </form>
</div>
<template id="answer"><li class="answer" aria-busy="true"><p class="answered-by"></p></li></template>
<template id="question"><li class="question"><p></p></li></template>
<script src="/assistant.js" defer></script>
@endsection
