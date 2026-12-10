<?php

use Illuminate\Database\Migrations\Migration;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Support\Facades\Schema;

/**
 * Tables Oxidize needs in the shared database. The PHP app owns that schema, so the Rust side
 * never migrates it.
 *
 * - oxidize_messages: messages from Oxidize::toRust() waiting for the Rust app.
 * - oxidize_failed_jobs: the Rust app's failed jobs (set DB_QUEUE_FAILED_TABLE=oxidize_failed_jobs
 *   in the Rust app). Laravel Rust's failed_jobs has different columns from PHP's
 *   (job_id and error instead of uuid and exception), so the two can't share a table.
 */
return new class extends Migration
{
    public function up(): void
    {
        Schema::create('oxidize_messages', function (Blueprint $table) {
            $table->id();
            $table->string('queue')->index();
            $table->longText('payload');
            $table->unsignedInteger('attempts')->default(0);
            $table->unsignedInteger('reserved_at')->nullable();
            $table->unsignedInteger('available_at');
            $table->unsignedInteger('created_at');
        });

        // The columns of Laravel Rust's own failed_jobs table (`queue::tables!`)...
        Schema::create('oxidize_failed_jobs', function (Blueprint $table) {
            $table->id();
            $table->string('job_id', 36)->unique();
            $table->string('connection');
            $table->string('queue');
            $table->longText('payload');
            $table->longText('error');
            $table->timestamp('failed_at');

            $table->index(['connection', 'queue', 'failed_at']);
        });
    }

    public function down(): void
    {
        Schema::dropIfExists('oxidize_failed_jobs');
        Schema::dropIfExists('oxidize_messages');
    }
};
