// The chat on /assistant. Both apps stream the Vercel AI SDK's UI message protocol, so one reader
// handles either answer. An app with React or Vue would use the SDK's useChat() instead.
const chat = document.querySelector('.chat');
const messages = document.querySelector('#messages');
const empty = document.querySelector('#empty');
const errorText = document.querySelector('#chat-error');
const composer = document.querySelector('#composer');
const send = composer.querySelector('[type=submit]');
const freshButton = document.querySelector('#fresh');
let fresh = false;

function add(template) {
    messages.append(document.querySelector(template).content.cloneNode(true));

    return messages.lastElementChild;
}

/** Yields the JSON parts of a server-sent event stream, to the end of the response. */
async function* parts(response) {
    let buffer = '';
    for await (const chunk of response.body.pipeThrough(new TextDecoderStream())) {
        buffer += chunk;
        const events = buffer.split('\n\n');
        buffer = events.pop();
        for (const event of events) {
            const data = event.split('\n').find((line) => line.startsWith('data:'))?.slice(5).trim();
            if (data && data !== '[DONE]') yield JSON.parse(data);
        }
    }
}

function showProducts(answer, output) {
    // PHP streams a tool's result as text, Rust as { kind: 'json', value: ... }...
    const { products = [] } = typeof output === 'string' ? JSON.parse(output) : output.value;
    if (!products.length) return;

    const list = document.createElement('ul');
    list.className = 'found';
    for (const product of products) {
        const item = document.createElement('li');
        const name = document.createElement('span');
        const price = document.createElement('span');
        name.textContent = product.name;
        price.textContent = `€${product.price}`;
        price.className = 'price';
        item.append(name, ' ', price);
        list.append(item);
    }
    answer.append(list);
}

async function ask(message, app, answer) {
    const response = await fetch(`/assistant/${app.toLowerCase()}`, {
        method: 'POST',
        headers: {
            Accept: 'application/json',
            'Content-Type': 'application/json',
            'X-CSRF-TOKEN': chat.dataset.token,
        },
        body: JSON.stringify({ message, fresh }),
    });

    if (response.status === 401 || response.status === 419) {
        throw new Error('Your session has ended. Reload the page and sign in to continue.');
    }
    if (!response.ok) {
        throw new Error(`${app} could not answer (HTTP ${response.status}). Send the message again.`);
    }

    let paragraph;
    for await (const part of parts(response)) {
        if (part.type === 'text-start') {
            paragraph = document.createElement('p');
            answer.append(paragraph);
        } else if (part.type === 'text-delta') {
            paragraph.append(part.delta);
        } else if (part.type === 'tool-output-available') {
            showProducts(answer, part.output);
        } else if (part.type === 'error') {
            throw new Error('The answer stopped before the end. Send the message again.');
        }
        answer.scrollIntoView({ block: 'nearest' });
    }
}

composer.addEventListener('submit', async (event) => {
    event.preventDefault();
    if (send.getAttribute('aria-disabled') === 'true') return;

    const message = composer.elements.message.value.trim();
    const app = composer.elements.app.value;
    if (!message) return;

    errorText.textContent = '';
    empty.hidden = true;
    send.setAttribute('aria-disabled', 'true');
    const question = add('#question');
    question.querySelector('p').textContent = message;
    const answer = add('#answer');
    answer.dataset.app = app;
    answer.querySelector('p').textContent = `${app} is answering…`;
    composer.elements.message.value = '';

    try {
        await ask(message, app, answer);
        answer.querySelector('p').textContent = `Answered by ${app}`;
        freshButton.hidden = false;
        fresh = false;
    } catch (error) {
        // Neither app keeps an unfinished answer, so take the turn back...
        question.remove();
        answer.remove();
        composer.elements.message.value = message;
        errorText.textContent = error instanceof TypeError
            ? 'The connection was lost. Send the message again.'
            : error.message;
    } finally {
        answer.removeAttribute('aria-busy');
        send.removeAttribute('aria-disabled');
        // On a phone, focusing the field would open the keyboard over the answer...
        if (matchMedia('(pointer: fine)').matches) composer.elements.message.focus();
    }
});

freshButton.addEventListener('click', () => {
    fresh = true;
    messages.replaceChildren();
    errorText.textContent = '';
    empty.hidden = false;
    freshButton.hidden = true;
    composer.elements.message.focus();
});
