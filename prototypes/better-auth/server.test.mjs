import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { startPrototype } from './server.mjs';

async function fixture(t) {
  const dataDir = await mkdtemp(join(tmpdir(), 'warmpost-auth-test-'));
  const app = await startPrototype({ port: 0, dataDir });
  t.after(async () => { await app.close(); await rm(dataDir, { recursive: true, force: true }); });
  async function request(path, { method = 'GET', body, cookie, origin = app.origin } = {}) {
    const headers = { origin };
    if (cookie) headers.cookie = cookie;
    if (body !== undefined) headers['content-type'] = 'application/json';
    return fetch(app.origin + path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body), redirect: 'manual' });
  }
  async function send(email) {
    const response = await request('/api/auth/email-otp/send-verification-otp', { method: 'POST', body: { email, type: 'sign-in' } });
    assert.equal(response.status, 200, await response.text());
    const inbox = await (await request('/api/inbox')).json();
    return inbox.messages.find(message => message.email === email).code;
  }
  async function verify(email, otp) {
    return request('/api/auth/sign-in/email-otp', { method: 'POST', body: { email, otp } });
  }
  return { app, request, send, verify };
}
const cookieFrom = response => response.headers.getSetCookie().map(value => value.split(';')[0]).join('; ');

test('new and returning users use the same OTP flow; wrong and consumed codes fail', async t => {
  const { request, send, verify } = await fixture(t);
  assert.equal((await (await request('/api/prototype')).json()).user, null);
  const email = 'alex@example.test';
  const code = await send(email);
  assert.equal((await (await request('/api/prototype')).json()).user, null);
  const wrong = await verify(email, code === '000000' ? '111111' : '000000');
  assert.equal(wrong.ok, false);
  const signedIn = await verify(email, code);
  assert.equal(signedIn.status, 200, await signedIn.clone().text());
  const cookie = cookieFrom(signedIn);
  assert.ok(cookie);
  assert.ok(signedIn.headers.getSetCookie().some(value => /httponly/i.test(value)));
  const first = await (await request('/api/prototype', { cookie })).json();
  assert.equal(first.user.email, email);
  assert.equal(first.user.name, '');
  assert.deepEqual(first.connections, []);
  const named = await request('/api/auth/update-user', { method: 'POST', body: { name: 'Alex' }, cookie });
  assert.equal(named.status, 200, await named.text());
  const logout = await request('/api/auth/sign-out', { method: 'POST', body: {}, cookie });
  assert.equal(logout.status, 200);
  assert.equal((await (await request('/api/prototype', { cookie })).json()).user, null);
  const replay = await verify(email, code);
  assert.equal(replay.ok, false);
  // The same account can sign in again with a fresh code (covered separately).
});

test('returning users retain their identity and name', async t => {
  const { request, send, verify } = await fixture(t);
  const email = 'returning@example.test';
  let response = await verify(email, await send(email));
  let cookie = cookieFrom(response);
  const first = await (await request('/api/prototype', { cookie })).json();
  assert.equal((await request('/api/auth/update-user', { method: 'POST', body: { name: 'Jules' }, cookie })).status, 200);
  await request('/api/auth/sign-out', { method: 'POST', body: {}, cookie });
  response = await verify(email, await send(email));
  assert.equal(response.status, 200, await response.clone().text());
  cookie = cookieFrom(response);
  const returning = await (await request('/api/prototype', { cookie })).json();
  assert.equal(returning.user.id, first.user.id);
  assert.equal(returning.user.name, 'Jules');
});

test('invitations require explicit authenticated acceptance and are single-use and account-scoped', async t => {
  const { request, send, verify } = await fixture(t);
  const { inviteUrl } = await (await request('/api/prototype/invitations', { method: 'POST', body: {} })).json();
  const token = new URL(inviteUrl, 'http://localhost').searchParams.get('invite');
  const path = `/api/invitations/${token}`;
  assert.equal((await request(path)).status, 200);
  assert.equal((await request(path, { method: 'POST', body: {} })).status, 401);
  const alice = cookieFrom(await verify('alice@example.test', await send('alice@example.test')));
  assert.deepEqual((await (await request('/api/prototype', { cookie: alice })).json()).connections, []);
  assert.equal((await request(path, { method: 'POST', body: {}, cookie: alice })).status, 200);
  assert.equal((await request(path, { method: 'POST', body: {}, cookie: alice })).status, 200);
  assert.equal((await (await request('/api/prototype', { cookie: alice })).json()).connections.length, 1);
  const other = cookieFrom(await verify('other@example.test', await send('other@example.test')));
  assert.equal((await request(path, { method: 'POST', body: {}, cookie: other })).status, 410);
  assert.deepEqual((await (await request('/api/prototype', { cookie: other })).json()).connections, []);
  assert.equal((await request('/api/invitations/' + '0'.repeat(64))).status, 410);
});

test('test inbox and mutations reject cross-origin requests; unused auth routes stay closed', async t => {
  const { request } = await fixture(t);
  assert.equal((await request('/api/inbox', { origin: 'https://other.example' })).status, 403);
  assert.equal((await request('/api/prototype/invitations', { method: 'POST', body: {}, origin: 'https://other.example' })).status, 403);
  assert.equal((await request('/api/auth/email-otp/get-verification-otp')).status, 404);
  assert.equal((await request('/api/auth/sign-up/email', { method: 'POST', body: {} })).status, 404);
});

test('Better Auth rate-limits repeated email requests', async t => {
  const { request } = await fixture(t);
  for (let i = 0; i < 3; i++) {
    assert.equal((await request('/api/auth/email-otp/send-verification-otp', { method: 'POST', body: { email: 'limited@example.test', type: 'sign-in' } })).status, 200);
  }
  const limited = await request('/api/auth/email-otp/send-verification-otp', { method: 'POST', body: { email: 'limited@example.test', type: 'sign-in' } });
  assert.equal(limited.status, 429);
  assert.ok(Number(limited.headers.get('retry-after') ?? limited.headers.get('x-retry-after')) > 0);
});
