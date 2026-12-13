#!/usr/bin/env node
// 5.16: a minimal reverse proxy that mounts a controller under a path prefix, like a production
// location block. Every request whose path starts with PREFIX has the prefix stripped and is forwarded
// to UPSTREAM (bodies and responses are streamed, so SSE works). Anything else escapes the prefix: it
// is recorded and answered 404, which a browser surfaces as a failed resource, so a test can prove the
// panel never leaves its prefix.
//   PREFIX=/entropy/ UPSTREAM=http://127.0.0.1:18095 PORT=18096 node prefixed-proxy.cjs
const http = require('node:http');

const PORT = Number(process.env.PORT || 18096);
const PREFIX = '/' + (process.env.PREFIX || '/entropy/').replace(/^\/+|\/+$/g, '') + '/';
const UPSTREAM = new URL(process.env.UPSTREAM || 'http://127.0.0.1:18095');
const escapes = [];

const server = http.createServer((req, res) => {
  const path = req.url || '/';
  if (!path.startsWith(PREFIX)) {
    escapes.push(`${req.method} ${path}`);
    res.writeHead(404, {'Content-Type': 'application/json'});
    res.end(JSON.stringify({error: `escaped the ${PREFIX} prefix`, path}));
    return;
  }
  const rest = path.slice(PREFIX.length - 1) || '/'; // keeps the leading '/' of the stripped path
  const target = new URL(rest, UPSTREAM);
  const headers = {...req.headers, host: UPSTREAM.host};
  const upstream = http.request({
    hostname: UPSTREAM.hostname, port: UPSTREAM.port, method: req.method,
    path: target.pathname + target.search, headers,
  }, ur => {
    res.writeHead(ur.statusCode || 502, ur.headers);
    ur.pipe(res);
  });
  upstream.on('error', error => {
    if (!res.headersSent) res.writeHead(502, {'Content-Type': 'application/json'});
    res.end(JSON.stringify({error: `upstream unreachable: ${error.message}`}));
  });
  req.pipe(upstream);
});

server.listen(PORT, '127.0.0.1', () => {
  console.log(`prefixed proxy: ${PREFIX} -> ${UPSTREAM.href} on 127.0.0.1:${PORT}`);
});
process.on('SIGTERM', () => server.close(() => process.exit(0)));
