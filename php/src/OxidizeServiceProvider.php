<?php

namespace Oxidize;

use Illuminate\Contracts\Http\Kernel;
use Illuminate\Support\ServiceProvider;
use Illuminate\Support\Facades\Route;
use Oxidize\Console\DeployCommand;
use Oxidize\Console\DevCommand;
use Oxidize\Console\DoctorCommand;
use Oxidize\Console\FixturesCommand;
use Oxidize\Console\ImportCommand;
use Oxidize\Console\InstallCommand;
use Oxidize\Console\JobsCommand;
use Oxidize\Console\LangCommand;
use Oxidize\Console\ManifestCommand;
use Oxidize\Console\ProxyCommand;
use Oxidize\Console\SchemaFixturesCommand;
use Oxidize\Console\ShadowCommand;
use Oxidize\Http\HandshakeController;
use Oxidize\Http\Middleware\MatchFrontDoorScheme;
use Oxidize\Http\Middleware\ShadowToRust;

class OxidizeServiceProvider extends ServiceProvider
{
    public function register(): void
    {
        $this->mergeConfigFrom(__DIR__.'/../config/oxidize.php', 'oxidize');

        $this->app->singleton(Oxidize::class);
        $this->app->singleton(Manifest::class);
        $this->app->singleton(Shadow::class);
    }

    public function boot(): void
    {
        $this->loadMigrationsFrom(__DIR__.'/../database/migrations');

        $this->app['router']->aliasMiddleware('oxidize.shadow', ShadowToRust::class);

        if ($this->app->environment('local')) {
            $this->app->make(Kernel::class)->prependMiddleware(MatchFrontDoorScheme::class);
        }

        if (! $this->app->routesAreCached() && $this->app->environment('local', 'testing') && config('oxidize.handshake_secret')) {
            Route::get('/oxidize/handshake', HandshakeController::class);
        }

        if ($this->app->runningInConsole()) {
            $this->publishes([
                __DIR__.'/../config/oxidize.php' => config_path('oxidize.php'),
            ], 'oxidize-config');

            $this->commands([
                FixturesCommand::class,
                SchemaFixturesCommand::class,
                InstallCommand::class,
                ManifestCommand::class,
                DevCommand::class,
                ProxyCommand::class,
                DoctorCommand::class,
                ShadowCommand::class,
                JobsCommand::class,
                ImportCommand::class,
                LangCommand::class,
                DeployCommand::class,
            ]);
        }
    }
}
