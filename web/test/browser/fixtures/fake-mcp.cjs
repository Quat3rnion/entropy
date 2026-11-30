// A tiny MCP server over stdio (newline-delimited JSON-RPC), for the WRITE test that connects a real server. It offers two tools and runs nothing else.
const rl = require('node:readline').createInterface({input: process.stdin});
const send = o => process.stdout.write(JSON.stringify(o) + '\n');
rl.on('line', line => {
  let m; try { m = JSON.parse(line); } catch { return; }
  if (m.method === 'initialize') send({jsonrpc: '2.0', id: m.id, result: {protocolVersion: '2025-11-25', capabilities: {tools: {}}, serverInfo: {name: 'fake-docs', version: '0.0.1'}}});
  else if (m.method === 'tools/list') send({jsonrpc: '2.0', id: m.id, result: {tools: [{name: 'search_docs', description: 'Search the docs (read only).', inputSchema: {type: 'object', properties: {q: {type: 'string'}}}}, {name: 'delete_page', description: 'Delete a page.', inputSchema: {type: 'object'}}]}});
  else if (m.id !== undefined) send({jsonrpc: '2.0', id: m.id, result: {}});
});
