FROM composer:2 AS composer
FROM php:8.4-fpm
RUN apt-get update && apt-get install -y --no-install-recommends unzip \
    && docker-php-ext-install pdo_mysql opcache \
    && pecl install redis && docker-php-ext-enable redis \
    && rm -rf /var/lib/apt/lists/*
RUN mv "$PHP_INI_DIR/php.ini-production" "$PHP_INI_DIR/php.ini"
# The image starts at most 5 workers, and every open chat holds one.
RUN printf '[www]\npm = static\npm.max_children = ${FPM_WORKERS}\n' > /usr/local/etc/php-fpm.d/zz-workers.conf
ENV FPM_WORKERS=10
COPY --from=composer /usr/bin/composer /usr/local/bin/composer
WORKDIR /app
COPY composer.json ./
COPY php php
COPY examples/shop-php examples/shop-php
WORKDIR /app/examples/shop-php
RUN mkdir -p storage/framework/cache/data storage/framework/sessions storage/framework/views bootstrap/cache \
    && COMPOSER_ALLOW_SUPERUSER=1 composer install --no-dev --no-interaction --no-progress --optimize-autoloader \
    && chown -R www-data:www-data storage bootstrap/cache
