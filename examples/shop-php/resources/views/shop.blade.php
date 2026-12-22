<!doctype html>
<html lang="en">
<head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    <title>@yield('title') · Oxidize Supply</title>
    <link rel="stylesheet" href="/shop.css">
</head>
<body>
<a class="skip" href="#main">Skip to content</a>
<header><div class="shell bar">
    <a class="brand" href="/">Oxidize Supply</a>
    <nav aria-label="Shop">
        <a href="/search">Search</a>
        <a href="/assistant" @if (request()->is('assistant')) aria-current="page" @endif>Assistant</a>
        <a href="/cart">Cart ({{ array_sum(array_column(session('cart.items', []), 'qty')) }})</a>
        @auth
            <form method="post" action="/logout">@csrf <button class="secondary">Sign out</button></form>
        @else
            <a href="/login">Sign in</a>
        @endauth
    </nav>
</div></header>
<main id="main" class="shell">@yield('content')</main>
</body>
</html>
