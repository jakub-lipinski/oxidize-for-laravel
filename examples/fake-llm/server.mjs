// A stand-in for a language model, so the demo assistant runs without an API key. It speaks the
// streaming Chat Completions format that Ollama and most model servers offer, and always gives
// the same answers: it searches the catalog for the product you name, and answers follow-up
// questions from the search results in the conversation it's sent.
//
//   node server.mjs        # PORT, FIRST_TOKEN_MS and TOKEN_DELAY_MS set the port and the pace
import { createServer } from 'node:http';
import { setTimeout as sleep } from 'node:timers/promises';

const port = Number(process.env.PORT ?? 11434);
const firstToken = Number(process.env.FIRST_TOKEN_MS ?? 300);
const tokenDelay = Number(process.env.TOKEN_DELAY_MS ?? 40);

const products = [
    'Bolt', 'Nut', 'Washer', 'Anchor', 'Drill bit', 'Hole saw', 'End mill', 'Cutting disc',
    'Glove', 'Safety glasses', 'Mask', 'Ear plug', 'Clamp', 'Wrench', 'Caliper', 'Socket',
];

const text = (message) => typeof message?.content === 'string'
    ? message.content
    : (message?.content ?? []).map((part) => part.text ?? '').join('');

/** The products of the last search in the conversation. */
function lastResults(messages) {
    const result = messages.findLast((message) => message.role === 'tool');

    try {
        return JSON.parse(text(result)).products ?? [];
    } catch {
        return [];
    }
}

function answer(messages) {
    const question = text(messages.findLast((message) => message.role === 'user'));
    const found = lastResults(messages);

    if (messages.at(-1)?.role === 'tool') {
        return found.length
            ? `I found these in the catalog. ${found[0].name} costs €${found[0].price} net. Ask me which one is the cheapest, or what a larger quantity would cost.`
            : 'Nothing in the catalog matches that name. Try bolts, drill bits or gloves.';
    }

    if (!found.length) {
        return 'I can search the catalog for you. Name a product, such as bolts, drill bits or gloves.';
    }

    const cheapest = found.reduce((a, b) => Number(b.price) < Number(a.price) ? b : a);
    const quantity = Number(question.match(/\d+/)?.[0]);

    return quantity
        ? `${quantity} pieces of ${cheapest.name}, the cheapest of them, cost €${(quantity * cheapest.price).toFixed(2)} net.`
        : `Of the products we looked at, ${cheapest.name} is the cheapest at €${cheapest.price} net.`;
}

/** The product to search for, when the last message names one and the agent has the tool. */
function searchFor({ messages, tools = [] }) {
    const last = messages.at(-1);
    const canSearch = tools.some((tool) => tool.function?.name === 'search_products');

    return last?.role === 'user' && canSearch
        ? products.find((product) => text(last).toLowerCase().includes(product.toLowerCase()))
        : undefined;
}

createServer(async (request, response) => {
    if (request.method !== 'POST' || !request.url.endsWith('/chat/completions')) {
        response.writeHead(request.url === '/health' ? 200 : 404).end();
        return;
    }

    let body = '';
    for await (const chunk of request) body += chunk;
    const input = JSON.parse(body);

    const id = `chatcmpl-${crypto.randomUUID()}`;
    const send = (choice, usage) => response.write(`data: ${JSON.stringify({
        id,
        object: 'chat.completion.chunk',
        created: Math.floor(Date.now() / 1000),
        model: input.model,
        choices: choice ? [{ index: 0, finish_reason: null, ...choice }] : [],
        ...(usage && { usage }),
    })}\n\n`);

    await sleep(firstToken);
    response.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });

    const product = searchFor(input);
    const words = product ? [] : answer(input.messages).match(/\S+\s*/g);

    if (product) {
        send({ delta: { role: 'assistant', tool_calls: [{
            index: 0,
            id: `call_${crypto.randomUUID().slice(0, 8)}`,
            type: 'function',
            function: { name: 'search_products', arguments: JSON.stringify({ query: product }) },
        }] } });
    }
    for (const word of words) {
        if (response.destroyed) return;
        send({ delta: { role: 'assistant', content: word } });
        await sleep(tokenDelay);
    }

    send({ delta: {}, finish_reason: product ? 'tool_calls' : 'stop' });
    // A rough count, as real servers send with `stream_options.include_usage`...
    const prompt = Math.ceil(body.length / 4);
    const completion = words.length || 12;
    send(null, { prompt_tokens: prompt, completion_tokens: completion, total_tokens: prompt + completion });
    response.end('data: [DONE]\n\n');
}).listen(port, () => console.log(`Fake model listening on port ${port}`));
