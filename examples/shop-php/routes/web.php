<?php

use App\Http\Controllers\AssistantController;
use App\Http\Controllers\CatalogController;
use App\Messages\SendQuote;
use App\Models\Product;
use App\Models\User;
use Illuminate\Http\Request;
use Illuminate\Support\Facades\Auth;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Hash;
use Illuminate\Support\Facades\Route;

Route::get('/', [CatalogController::class, 'index']);
Route::get('/search', [CatalogController::class, 'index']);
Route::get('/search/api', [CatalogController::class, 'index'])->name('catalog.api.fallback');
Route::get('/catalog/api', [CatalogController::class, 'index'])->name('catalog.api.php');
Route::get('/login', fn () => view('login'))->name('login')->middleware('guest');
Route::post('/login', function (Request $request) {
    $credentials = $request->validate(['email' => ['required', 'email'], 'password' => ['required', 'string']]);

    if (! Auth::attempt($credentials)) {
        return back()->withErrors(['email' => 'The email or password was incorrect.'])->onlyInput('email');
    }

    $request->session()->regenerate();

    return redirect()->intended('/');
})->middleware(['guest', 'throttle:10,1']);
Route::post('/logout', function (Request $request) {
    Auth::logout();
    $request->session()->invalidate();
    $request->session()->regenerateToken();

    return redirect('/');
})->middleware('auth');

Route::get('/cart', function (Request $request) {
    $items = $request->session()->get('cart.items', []);
    $products = Product::findMany(array_column($items, 'product_id'))->keyBy('id');

    return view('cart', compact('items', 'products'));
});
Route::post('/cart/{product}', function (Request $request, Product $product) {
    $items = $request->session()->get('cart.items', []);
    $key = $product->sku;
    $items[$key] = ['product_id' => $product->id, 'sku' => $key, 'qty' => min(999, ($items[$key]['qty'] ?? 0) + 1)];
    $request->session()->put('cart.items', $items);

    return redirect('/cart');
});
Route::delete('/cart/{product}', function (Request $request, Product $product) {
    $request->session()->forget('cart.items.'.$product->sku);

    return redirect('/cart');
});
Route::post('/search/{product}/quote', function (Request $request, Product $product, SendQuote $quote) {
    $quote->handle(['user_id' => $request->user()->id, 'product_id' => $product->id]);

    return redirect('/search?quoted=1');
})->middleware(['auth', 'throttle:10,1']);

Route::get('/assistant', [AssistantController::class, 'show'])->middleware('auth');
Route::post('/assistant/php', [AssistantController::class, 'reply'])->middleware('auth');

// Used by scripts/e2e.sh: logs a customer in with "remember me", fills their cart, and reports
// what the Rust app should read from the same session...
if (app()->environment('testing') || (app()->isLocal() && config('app.e2e_routes'))) {
    Route::get('/e2e/login', function () {
        $user = User::firstWhere('email', 'e2e@example.com') ?? User::forceCreate([
            'name' => 'E2E Customer',
            'email' => 'e2e@example.com',
            'password' => Hash::make('password'),
        ]);

        Auth::login($user, remember: true);

        session()->put('cart', [
            'items' => [
                ['sku' => 'TSHIRT-RED-M', 'qty' => 2, 'price' => 19.99],
                ['sku' => 'MUG-CRAB', 'qty' => 1, 'price' => 12.5],
            ],
            'currency' => 'PLN',
        ]);
        session()->put('visits', 3);
        session()->passwordConfirmed();

        return [
            'session_id' => session()->getId(),
            'user_id' => $user->getAuthIdentifier(),
            'cart' => session('cart'),
            'driver' => config('session.driver'),
            'cookie' => config('session.cookie'),
            'csrf_token' => session()->token(),
        ];
    });

    // What PHP sees in the session now, after Rust may have written to it...
    Route::get('/e2e/session', function () {
        return [
            'user_id' => Auth::id(),
            'cart' => session('cart'),
            'status' => session('status'),
            'flash_new' => session('_flash.new'),
            'visits' => session('visits'),
            'intended' => session('url.intended'),
        ];
    });

    // What the queue bridge left behind, on both sides...
    Route::get('/e2e/queue-state', function () {
        return [
            'confirmations' => DB::table('order_confirmations')->orderBy('id')->get(['order_id', 'attempt']),
            'failed' => DB::table('failed_jobs')->orderBy('id')->pluck('exception')->map(fn ($exception) => strtok($exception, "\n")),
            'reindexes' => DB::table('search_reindexes')->orderBy('id')->get(['category', 'attempt']),
            'rust_failed' => DB::table('oxidize_failed_jobs')->orderBy('id')->pluck('error'),
            'messages_left' => DB::table('oxidize_messages')->count(),
        ];
    });

    Route::get('/e2e/logout', function () {
        Auth::logout();
        session()->invalidate();
        session()->regenerateToken();

        return ['logged_out' => true];
    });

    // Changes the password behind the session's back, as another device would...
    Route::get('/e2e/password', function () {
        User::where('email', 'e2e@example.com')->firstOrFail()
            ->forceFill(['password' => Hash::make('a-new-password')])
            ->save();

        return ['password_changed' => true];
    });
}
