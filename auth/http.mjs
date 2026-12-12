import { request } from 'node:http';
import { isIP } from 'node:net';
import proxyAddr from 'proxy-addr';

const hopHeaders = ['connection', 'keep-alive', 'proxy-authenticate', 'proxy-authorization',
  'proxy-connection', 'te', 'trailer', 'transfer-encoding', 'upgrade'];
const identityHeaders = ['forwarded', 'x-real-ip', 'cf-connecting-ip', 'true-client-ip',
  'fly-client-ip', 'x-client-ip', 'x-warmpost-client-ip', 'x-warmpost-local-auth'];
export const isLoopback = proxyAddr.compile(['127.0.0.0/8', '::1/128']);

export function clientAddress(req, trustProxy) {
  const address = proxyAddr(req, trustProxy);
  return isIP(address) ? address : req.socket.remoteAddress;
}

function endToEndHeaders(headers) {
  const result = { ...headers };
  const connectionHeaders = (result.connection ?? '').split(',').map(name => name.trim().toLowerCase());
  for (const name of [...hopHeaders, ...connectionHeaders]) delete result[name];
  return result;
}

export function requestHeaders(req, address) {
  const headers = endToEndHeaders(req.headers);
  for (const name of Object.keys(headers)) {
    if (identityHeaders.includes(name) || name.startsWith('x-forwarded-')) delete headers[name];
  }
  headers['x-warmpost-client-ip'] = address;
  return headers;
}

export function json(res, status, value) {
  res.writeHead(status, {
    'Cache-Control': 'no-store',
    'Content-Type': 'application/json; charset=utf-8',
    'Referrer-Policy': 'no-referrer',
    'X-Content-Type-Options': 'nosniff',
  });
  res.end(JSON.stringify(value));
}

export function proxyRequest(req, res, backend, address) {
  const upstream = request({
    hostname: backend.hostname.replace(/^\[|\]$/g, ''),
    port: backend.port || 80,
    method: req.method,
    path: req.url,
    headers: requestHeaders(req, address),
    timeout: 30_000,
  }, response => {
    res.writeHead(response.statusCode, endToEndHeaders(response.headers));
    response.once('error', () => res.destroy());
    response.pipe(res);
  });
  upstream.once('timeout', () => upstream.destroy());
  upstream.once('error', () => {
    if (res.destroyed) return;
    if (res.headersSent) res.destroy();
    else json(res, 502, { error: 'The application is temporarily unavailable.' });
  });
  req.once('error', () => upstream.destroy());
  res.once('close', () => {
    if (!res.writableFinished) upstream.destroy();
  });
  req.pipe(upstream);
}

export async function readBody(req, limit) {
  if (Number(req.headers['content-length']) > limit) return null;
  const chunks = [];
  let length = 0;
  for await (const chunk of req.iterator({ destroyOnReturn: false })) {
    length += chunk.length;
    if (length > limit) return null;
    chunks.push(chunk);
  }
  return Buffer.concat(chunks, length);
}
