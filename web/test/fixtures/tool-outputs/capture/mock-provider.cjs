// A scripted OpenAI-protocol model for capturing real tool outputs (M7.34). The last user message holds a line
// `CALL <json>` with {name, arguments}; the model calls that tool, then answers "captured." after the tool result.
// Every tool message the controller sends back is appended to $CAPTURE_LOG as JSON lines (the full, untruncated text).
const http = require('http'), fs = require('fs');
const LOG = process.env.CAPTURE_LOG || 'tool-messages.jsonl';
const port = Number(process.env.MOCK_PORT || 18097);
const RED_PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC';
const BLUE_PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYPgPAAEDAQAIicLsAAAAAElFTkSuQmCC';
const sse = (res, delta, finish) => {
  res.writeHead(200, {'Content-Type': 'text/event-stream'});
  res.write(`data: ${JSON.stringify({choices: [{index: 0, delta, finish_reason: null}]})}\n\n`);
  res.write(`data: ${JSON.stringify({choices: [{index: 0, delta: {}, finish_reason: finish}], usage: {prompt_tokens: 10, completion_tokens: 2}})}\n\n`);
  res.end('data: [DONE]\n\n');
};
http.createServer((req, res) => {
  const chunks = []; req.on('data', c => chunks.push(c)); req.on('end', () => {
    const raw = Buffer.concat(chunks), body = raw.toString();
    let j = {}; try { j = JSON.parse(body); } catch { /* models probe */ }
    const u = new URL(req.url, 'http://x');
    // Local fixtures for the network tools: a SearXNG JSON search, a page for the browser, OpenAI image generation and Gemini grounded search.
    if (u.pathname === '/search') { res.writeHead(200, {'Content-Type': 'application/json'}); return res.end(JSON.stringify({results: [
      {title: 'Runes \u2022 Svelte docs', url: 'https://svelte.dev/docs/svelte/what-are-runes', content: 'Runes are symbols that you use in .svelte and .svelte.js files to control the Svelte compiler.'},
      {title: 'Introducing runes', url: 'https://svelte.dev/blog/runes', content: 'Svelte 5 introduces runes, a powerful set of primitives for controlling reactivity.'},
      {title: '$state \u2022 Svelte', url: 'https://svelte.dev/docs/svelte/$state', content: 'The $state rune allows you to create reactive state.'}]})); }
    if (u.pathname === '/page') { res.writeHead(200, {'Content-Type': 'text/html'}); return res.end('<!doctype html><title>Capture fixture page</title><h1>Fixture</h1><p>A local page for the browser tool capture.</p><input id=q><button id=go>Go</button>'); }
    if (u.pathname === '/article') {
      res.writeHead(200, {'Content-Type': 'text/html; charset=utf-8'});
      return res.end('<!doctype html><title>Fetch fixture page</title><nav>Site menu</nav><main><h1>Fixture guide</h1><p>Read the <a href="/guide">setup guide</a>.</p><p>' + 'The rest of the guide follows. '.repeat(10) + '</p></main>');
    }
    if (u.pathname.endsWith('/images/generations')) { res.writeHead(200, {'Content-Type': 'application/json'}); return res.end(JSON.stringify({data: [{b64_json: RED_PNG}]})); }
    if (u.pathname.endsWith('/images/edits')) {
      if (!req.headers['content-type']?.startsWith('multipart/form-data;') || !body.includes('name="image"') || !raw.includes(Buffer.from(RED_PNG, 'base64'))) {
        res.writeHead(400); return res.end('Expected the fixture source image.');
      }
      res.writeHead(200, {'Content-Type': 'application/json'});
      return res.end(JSON.stringify({data: [{b64_json: BLUE_PNG}]}));
    }
    if (u.pathname.endsWith(':generateContent')) { res.writeHead(200, {'Content-Type': 'application/json'}); return res.end(JSON.stringify({candidates: [{content: {parts: [{text: 'Svelte 5 runes such as $state, $derived and $effect replace the older reactive declarations.'}]}, groundingMetadata: {groundingChunks: [{web: {uri: 'https://svelte.dev/docs/svelte/what-are-runes', title: 'svelte.dev'}}, {web: {uri: 'https://svelte.dev/blog/runes', title: 'svelte.dev'}}]}}]})); }
    // A streamable-HTTP MCP server: text (Markdown) from search_docs, an image part and JSON text from get_logo.
    if (u.pathname === '/mcp') {
      const reply = r => { res.writeHead(200, {'Content-Type': 'application/json'}); res.end(JSON.stringify({jsonrpc: '2.0', id: j.id, result: r})); };
      if (j.id === undefined) { res.writeHead(202); return res.end(); }
      if (j.method === 'initialize') return reply({protocolVersion: '2025-11-25', capabilities: {tools: {}}, serverInfo: {name: 'capture-docs', version: '0.0.1'}});
      if (j.method === 'tools/list') return reply({tools: [{name: 'search_docs', description: 'Search the docs.', inputSchema: {type: 'object', properties: {q: {type: 'string'}}}}, {name: 'get_logo', description: 'The logo.', inputSchema: {type: 'object'}}]});
      if (j.method === 'tools/call' && j.params?.name === 'search_docs') return reply({content: [{type: 'text', text: `# Results for ${j.params.arguments?.q ?? ''}\n\n- **Runes**: reactive primitives\n- **Snippets**: reusable markup`}]});
      if (j.method === 'tools/call') return reply({content: [{type: 'image', data: RED_PNG, mimeType: 'image/png'}, {type: 'text', text: '{"width":1,"height":1}'}]});
      return reply({});
    }
    if (req.method === 'GET') { res.writeHead(200, {'Content-Type': 'application/json'}); return res.end(JSON.stringify({data: [{id: 'capture-1'}]})); }
    const msgs = j.messages ?? [], last = msgs[msgs.length - 1] ?? {};
    if (last.role === 'tool') {
      fs.appendFileSync(LOG, JSON.stringify({tool_call_id: last.tool_call_id, content: last.content}) + '\n');
      return sse(res, {role: 'assistant', content: 'captured.'}, 'stop');
    }
    const user = [...msgs].reverse().find(m => m.role === 'user');
    const text = typeof user?.content === 'string' ? user.content : (user?.content ?? []).map(p => p.text ?? '').join('');
    const m = /CALL (\{.*\})\s*$/m.exec(text);
    if (!m) return sse(res, {role: 'assistant', content: 'no CALL line.'}, 'stop');
    const call = JSON.parse(m[1]);
    sse(res, {role: 'assistant', tool_calls: [{index: 0, id: 'cap-' + Date.now(), type: 'function', function: {name: call.name, arguments: JSON.stringify(call.arguments ?? {})}}]}, 'tool_calls');
  });
}).listen(port, '127.0.0.1', () => console.log('mock provider on', port));
