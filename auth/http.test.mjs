import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { test } from 'node:test';
import { proxyRequest } from './http.mjs';

async function listen(t, handler) {
  const server = createServer(handler);
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  t.after(() => {
    server.closeAllConnections();
    return new Promise(resolve => server.close(resolve));
  });
  return new URL(`http://127.0.0.1:${server.address().port}`);
}

test('device events stream through the proxy before completion and disconnect upstream', { timeout: 3_000 }, async t => {
  let upstreamResponse;
  let closed;
  const upstreamClosed = new Promise(resolve => { closed = resolve; });
  const backend = await listen(t, (req, res) => {
    assert.equal(req.url, '/api/device/events');
    assert.equal(req.headers.authorization, 'Bearer receiver-test-token');
    assert.equal(req.headers['x-warmpost-protocol'], '2');
    upstreamResponse = res;
    res.once('close', closed);
    res.writeHead(200, {
      'Content-Type': 'text/event-stream',
      'Cache-Control': 'no-store',
      'X-Accel-Buffering': 'no',
    });
    res.write(': connected\n\n');
  });
  const proxy = await listen(t, (req, res) => proxyRequest(req, res, backend, '127.0.0.1'));
  const abort = new AbortController();
  t.after(() => abort.abort());
  const response = await fetch(new URL('/api/device/events', proxy), {
    headers: { Authorization: 'Bearer receiver-test-token', 'X-Warmpost-Protocol': '2' },
    signal: abort.signal,
  });
  assert.equal(response.status, 200);
  assert.equal(response.headers.get('content-type'), 'text/event-stream');
  assert.equal(response.headers.get('x-accel-buffering'), 'no');
  const reader = response.body.getReader();
  assert.equal(new TextDecoder().decode((await reader.read()).value), ': connected\n\n');
  // The upstream is still open: no event may be buffered until response end.
  upstreamResponse.write('event: work\ndata: available\n\n');
  assert.equal(new TextDecoder().decode((await reader.read()).value), 'event: work\ndata: available\n\n');
  abort.abort();
  await upstreamClosed;
});
