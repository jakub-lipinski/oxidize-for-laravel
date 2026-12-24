<?php

namespace Oxidize\Http\Middleware;

use Closure;
use Illuminate\Http\Request;
use Symfony\Component\HttpFoundation\Response;

/**
 * Lets PHP build links with the scheme the browser uses when Rust is the front door.
 *
 * `oxidize:dev` opens http://127.0.0.1:8000 and passes requests to the PHP app, which a secured
 * Herd site serves over HTTPS. Herd takes the host from X-Forwarded-Host (its
 * LaravelValetDriver.php) but keeps its own scheme, so links and assets would point to
 * https://127.0.0.1:8000. The provider adds this in the local environment only, and it believes
 * only this machine.
 */
class MatchFrontDoorScheme
{
    public function handle(Request $request, Closure $next): Response
    {
        $scheme = $request->headers->get('X-Forwarded-Proto');

        if (in_array($request->server->get('REMOTE_ADDR'), ['127.0.0.1', '::1'], true) && in_array($scheme, ['http', 'https'], true)) {
            $request->server->set('HTTPS', $scheme === 'https' ? 'on' : 'off');
        }

        return $next($request);
    }
}
