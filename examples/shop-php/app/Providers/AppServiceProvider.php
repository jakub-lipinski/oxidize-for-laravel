<?php

namespace App\Providers;

use App\Messages\SendOrderConfirmation;
use App\Messages\SendQuote;
use Illuminate\Support\ServiceProvider;
use Oxidize\Facades\Oxidize;

class AppServiceProvider extends ServiceProvider
{
    /**
     * Register any application services.
     */
    public function register(): void
    {
        // Horizon is installed for the fixtures and the e2e run only, outside package discovery,
        // so the queue stays plain Laravel unless E2E_HORIZON asks for it.
        if (env('E2E_HORIZON')) {
            $this->app->register(\Laravel\Horizon\HorizonServiceProvider::class);
        }
    }

    /**
     * Bootstrap any application services.
     */
    public function boot(): void
    {
        Oxidize::handle('orders.confirmation', SendOrderConfirmation::class);
        Oxidize::handle('catalog.quote', SendQuote::class);
    }
}
