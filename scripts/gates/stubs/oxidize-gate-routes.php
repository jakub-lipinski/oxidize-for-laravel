<?php

// Test-only routes the Oxidize gate scripts add to a fresh Laravel app. They log a user in with
// "remember me", fill a cart, and report what the Rust app should read from the same session.

use App\Models\User;
use Illuminate\Support\Facades\Auth;
use Illuminate\Support\Facades\Hash;
use Illuminate\Support\Facades\Route;

Route::get('/gate/login', function () {
    $user = User::firstWhere('email', 'gate@example.com') ?? User::forceCreate([
        'name' => 'Gate Customer',
        'email' => 'gate@example.com',
        'password' => Hash::make('password'),
    ]);

    Auth::login($user, remember: true);
    session()->passwordConfirmed();

    session()->put('cart', [
        'items' => [
            ['sku' => 'TSHIRT-RED-M', 'qty' => 2, 'price' => 19.99],
            ['sku' => 'MUG-CRAB', 'qty' => 1, 'price' => 12.5],
        ],
        'currency' => 'PLN',
    ]);

    return [
        'session_id' => session()->getId(),
        'user_id' => $user->getAuthIdentifier(),
        'name' => $user->name,
        'cart' => session('cart'),
        'driver' => config('session.driver'),
        'cookie' => config('session.cookie'),
        'csrf_token' => session()->token(),
    ];
});

Route::get('/gate/logout', function () {
    Auth::logout();
    session()->invalidate();
    session()->regenerateToken();

    return ['logged_out' => true];
});

Route::get('/gate/password', function () {
    User::where('email', 'gate@example.com')->firstOrFail()
        ->forceFill(['password' => Hash::make('a-new-password')])
        ->save();

    return ['password_changed' => true];
});

Route::get('/gate/php-page', fn () => ['runtime' => 'php', 'user' => Auth::user()?->only('id', 'name')]);

Route::match(['post', 'put'], '/gate/form', fn (Illuminate\Http\Request $request) => [
    'runtime' => 'php',
    'method' => $request->method(),
    'title' => $request->input('title'),
]);

Route::put('/gate/upload', fn (Illuminate\Http\Request $request) => [
    'title' => $request->input('title'),
    'name' => $request->file('photo')?->getClientOriginalName(),
    'sha1' => sha1_file($request->file('photo')?->getRealPath() ?? ''),
]);
