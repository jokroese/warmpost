import assert from 'node:assert/strict';
import { mkdtemp, rm } from 'node:fs/promises';
import { createServer, request } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { test } from 'node:test';
import { EmailSendBudget } from './email-budget.mjs';
import { deliveryDiagnostic, resendSender } from './mail.mjs';
import { readConfig, startAuthService } from './server.mjs';

const origin = 'https://post.example';
const email = 'reader@example.test';
const sendPath = '/api/auth/email-otp/send-verification-otp';
const verifyPath = '/api/auth/sign-in/email-otp';
const sessionPath = '/api/auth/get-session?disableRefresh=true';
const configEnv = {
  WARMPOST_ORIGIN: origin,
  WARMPOST_AUTH_SECRET: 'ed8bd5410fcd65256dd77f743587f8fe92e88689c4c0db46866ee289f84d39b6e',
  WARMPOST_SESSION_SECRET: 'ed8bd5410fcd65256dd77f743587f8fe92e88689c4c0db46866ee289f84d39b6e',
  RESEND_API_KEY: 're_test_key',
  WARMPOST_EMAIL_FROM: 'Warmpost <post@example.test>',
  WARMPOST_EDGE_BIND: '127.0.0.1:0',
};

function send(app, path, { method = 'GET', body, chunks, headers = {}, local = false } = {}) {
  return new Promise((resolve, reject) => {
    const req = request(new URL(path, app.localOrigin), {
      method,
      headers: { ...(local ? {} : { Host: new URL(origin).host }), ...headers },
    }, async res => {
      try {
        const parts = [];
        for await (const part of res) parts.push(part);
        const body = Buffer.concat(parts).toString();
        resolve({ status: res.statusCode, headers: res.headers, body, json: () => JSON.parse(body) });
      } catch (error) { reject(error); }
    });
    req.once('error', reject);
    if (chunks) for (const chunk of chunks) req.write(chunk);
    req.end(body);
  });
}

function post(app, path, value, options = {}) {
  return send(app, path, {
    ...options,
    method: 'POST',
    body: JSON.stringify(value),
    headers: { 'Content-Type': 'application/json', Origin: origin, ...options.headers },
  });
}

function editDatabase(config, sql) {
  const db = new DatabaseSync(join(config.dataDir, 'auth.sqlite'));
  try { db.exec(sql); }
  finally { db.close(); }
}

async function mockBackend(t, respond) {
  const backend = createServer(respond ?? ((req, res) => {
    res.writeHead(req.url === '/healthz' ? 200 : 404).end();
  }));
  await new Promise(resolve => backend.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise(resolve => backend.close(resolve)));
  return `http://127.0.0.1:${backend.address().port}`;
}

async function fixture(t, { backend, env, sendEmail } = {}) {
  const dataDir = await mkdtemp(join(tmpdir(), 'warmpost-auth-test-'));
  const config = readConfig({
    ...configEnv,
    WARMPOST_DATA: dataDir,
    WARMPOST_BACKEND_URL: backend ?? await mockBackend(t),
    ...env,
  });
  const emails = [];
  const dependencies = { sendEmail: sendEmail ?? (async message => { emails.push(message); }) };
  const app = await startAuthService(config, dependencies);
  t.after(async () => {
    await app.close();
    await rm(dataDir, { recursive: true, force: true });
  });
  return { app, config, dependencies, emails };
}

const cookie = response => response.headers['set-cookie'][0].split(';')[0];

// Exercise the real Better Auth HTTP endpoints against on-disk SQLite.
test('email OTP signs up once, persists an updated name, signs back in and revokes sessions', async t => {
  const { app, config, dependencies, emails } = await fixture(t);
  assert.equal((await send(app, '/healthz', { local: true })).status, 200);
  assert.equal((await send(app, sessionPath, { local: true })).json(), null);
  const sent = await post(app, sendPath, { email: email.toUpperCase(), type: 'sign-in' });
  assert.equal(sent.status, 200, sent.body);
  assert.deepEqual(sent.json(), { success: true });
  assert.equal(emails[0].email, email);
  assert.match(emails[0].otp, /^\d{6}$/);
  {
    const db = new DatabaseSync(join(config.dataDir, 'auth.sqlite'), { readOnly: true });
    try {
      const stored = db.prepare('select value from verification').get().value;
      assert.equal(stored.split(':')[0].length > 6, true);
      assert.notEqual(stored.split(':')[0], emails[0].otp);
    } finally { db.close(); }
  }
  const signedIn = await post(app, verifyPath, { email, otp: emails[0].otp });
  assert.equal(signedIn.status, 200, signedIn.body);
  const user = signedIn.json().user;
  assert.equal(user.name, '');
  assert.equal(user.emailVerified, true);
  assert.match(signedIn.headers['set-cookie'][0], /^__Secure-.*HttpOnly.*Secure.*SameSite=Lax/i);
  const headers = { Cookie: cookie(signedIn) };
  assert.equal((await post(app, verifyPath, { email, otp: emails[0].otp })).status, 400);
  const current = await send(app, sessionPath, { local: true, headers });
  assert.equal(current.status, 200);
  assert.equal(current.json().session.userId, user.id);
  assert.equal(current.headers['set-cookie'], undefined);
  assert.equal(current.headers['cache-control'], 'no-store');

  const edit = await post(app, '/api/auth/update-user', { name: '  Morgan  ' }, { headers });
  assert.equal(edit.status, 200, edit.body);
  await app.close();
  const restarted = await startAuthService(config, dependencies);
  t.after(() => restarted.close());
  const restored = await send(restarted, sessionPath, { local: true, headers });
  assert.equal(restored.json().user.name, 'Morgan');

  const logout = await post(restarted, '/api/auth/sign-out', {}, { local: true, headers });
  assert.equal(logout.status, 200, logout.body);
  assert.ok(logout.headers['set-cookie'].length > 1);
  assert.equal((await send(restarted, sessionPath, { local: true, headers })).json(), null);
  assert.equal((await post(restarted, sendPath, { email, type: 'sign-in' })).status, 200);
  const returning = await post(restarted, verifyPath, { email, otp: emails.at(-1).otp });
  assert.equal(returning.status, 200, returning.body);
  assert.equal(returning.json().user.id, user.id);
  assert.equal(returning.json().user.name, 'Morgan');
});

test('sign-in code is unusable after three wrong attempts', async t => {
  const { app, emails } = await fixture(t);
  assert.equal((await post(app, sendPath, { email, type: 'sign-in' })).status, 200);
  const { otp } = emails[0];
  for (let attempt = 0; attempt < 3; attempt++) {
    assert.equal((await post(app, verifyPath, { email, otp: otp === '123456' ? '123457' : '123456' })).status, 400);
    if (attempt === 1) {
      assert.equal((await post(app, sendPath, { email, type: 'sign-in' })).status, 200);
      assert.equal(emails[1].otp, otp);
    }
  }
  assert.equal((await post(app, verifyPath, { email, otp })).status, 403);
});

test('a failed session deletion keeps the cookie and reports that sign-out failed', async t => {
  const { app, config, emails } = await fixture(t);
  assert.equal((await post(app, sendPath, { email, type: 'sign-in' })).status, 200);
  const signedIn = await post(app, verifyPath, { email, otp: emails[0].otp });
  assert.equal(signedIn.status, 200);
  const headers = { Cookie: cookie(signedIn) };
  editDatabase(config, `
    CREATE TRIGGER block_session_deletion BEFORE DELETE ON session
    BEGIN SELECT RAISE(FAIL, 'test deletion failure'); END;
  `);
  const failed = await post(app, '/api/auth/sign-out', {}, { local: true, headers });
  assert.equal(failed.status, 503);
  assert.equal(failed.headers['set-cookie'], undefined);
  assert.equal((await send(app, sessionPath, { local: true, headers })).json().user.email, email);
  editDatabase(config, 'DROP TRIGGER block_session_deletion;');
  assert.equal((await post(app, '/api/auth/sign-out', {}, { local: true, headers })).status, 200);
  assert.equal((await send(app, sessionPath, { local: true, headers })).json(), null);
});

test('resends reuse a delivered code after an email failure', async t => {
  const delivered = [];
  let providerUnavailable = false;
  const { app } = await fixture(t, { sendEmail: async ({ otp }) => {
    if (providerUnavailable) throw new Error('test delivery failure');
    delivered.push(otp);
  } });
  const body = { email, type: 'sign-in' };
  assert.equal((await post(app, sendPath, body)).status, 200);
  const otp = delivered[0];
  const wrong = otp === '123456' ? '123457' : '123456';
  assert.equal((await post(app, verifyPath, { email, otp: wrong })).status, 400);
  providerUnavailable = true;
  assert.equal((await post(app, sendPath, body)).status, 502);
  providerUnavailable = false;
  assert.equal((await post(app, sendPath, body)).status, 200);
  assert.deepEqual(delivered, [otp, otp]);
  const verified = await post(app, verifyPath, { email, otp });
  assert.equal(verified.status, 200, verified.body);
});

test('recipient email budget is enforced and persists across service restarts', async t => {
  const { app, config, dependencies, emails } = await fixture(t);
  const body = { email, type: 'sign-in' };
  for (let attempt = 0; attempt < 5; attempt++) {
    assert.equal((await post(app, sendPath, body)).status, 200);
  }
  const limited = await post(app, sendPath, body);
  assert.equal(limited.status, 429);
  assert.equal(limited.json().code, 'OTP_SEND_BUDGET_EXHAUSTED');
  assert.match(limited.headers['retry-after'], /^\d+$/);
  assert.equal(emails.length, 5);

  await app.close();
  const restarted = await startAuthService(config, dependencies);
  t.after(() => restarted.close());
  const stillLimited = await post(restarted, sendPath, body);
  assert.equal(stillLimited.status, 429);
  assert.equal(emails.length, 5);
});

test('global email budget caps sends across recipients and releases capacity after the window', t => {
  let now = 10_000;
  const db = new DatabaseSync(':memory:');
  t.after(() => db.close());
  const budget = new EmailSendBudget(db, { now: () => now, recipientPerHour: 5, globalPerHour: 2 });
  assert.deepEqual(budget.reserve('one@example.test'), { allowed: true });
  assert.deepEqual(budget.reserve('two@example.test'), { allowed: true });
  assert.deepEqual(budget.reserve('three@example.test'), { allowed: false, retryAfter: 3600 });
  now += 60 * 60 * 1000;
  assert.deepEqual(budget.reserve('three@example.test'), { allowed: true });
});

test('a concurrent first send cannot queue a second sign-in code', { timeout: 3_000 }, async t => {
  const ready = Promise.withResolvers();
  const finish = Promise.withResolvers();
  const delivered = [];
  const { app } = await fixture(t, { sendEmail: async ({ otp }) => {
    delivered.push(otp);
    ready.resolve();
    await finish.promise;
  } });
  const body = { email, type: 'sign-in' };
  const first = post(app, sendPath, body);
  await ready.promise;
  try {
    const concurrent = await post(app, sendPath, { ...body, email: email.toUpperCase() });
    assert.equal(concurrent.status, 429);
    assert.equal(concurrent.headers['retry-after'], '5');
    assert.equal(delivered.length, 1);
  } finally { finish.resolve(); }
  assert.equal((await first).status, 200);
  assert.equal((await post(app, sendPath, body)).status, 200);
  assert.deepEqual(delivered, [delivered[0], delivered[0]]);
});

test('auth rejects foreign or absent mutation origins, other routes and oversized JSON', async t => {
  const { app, emails } = await fixture(t);
  const otpRequest = { type: 'sign-in', email };
  assert.equal((await post(app, sendPath, otpRequest, { headers: { Origin: 'https://other.example' } })).status, 403);
  assert.equal((await send(app, sendPath, { method: 'POST', body: JSON.stringify(otpRequest) })).status, 403);
  assert.equal((await post(app, sendPath, otpRequest, { headers: { 'Sec-Fetch-Site': 'cross-site' } })).status, 403);
  assert.equal((await post(app, sendPath, { ...otpRequest, type: 'email-verification' })).status, 400);
  assert.equal((await post(app, '/api/auth/sign-in/social', {})).status, 404);
  assert.equal((await send(app, sendPath)).status, 404);
  assert.equal((await send(app, '/api/auth', { headers: { Host: 'bad.example' } })).status, 403);
  assert.equal((await post(app, sendPath, { ...otpRequest, email: 'x'.repeat(20_000) })).status, 413);
  assert.equal((await send(app, sendPath, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Origin: origin },
    chunks: ['{"email":"', 'x'.repeat(16_384), '"}'],
  })).status, 413);
  assert.equal(emails.length, 0);
});

test('provider delivery failure reaches the browser and the Resend response stays private', async t => {
  const requests = [];
  const sender = resendSender({
    apiKey: configEnv.RESEND_API_KEY,
    emailFrom: configEnv.WARMPOST_EMAIL_FROM,
    fetchEmail: async (url, options) => {
      requests.push({ url, options });
      const { to } = JSON.parse(options.body);
      if (to[0] === email) return new Response('private provider response', { status: 422 });
      return new Response('{"id":"test-id"}', { status: 200 });
    },
  });
  const { app } = await fixture(t, { sendEmail: sender });
  const [failed, success] = await Promise.all([
    post(app, sendPath, { email, type: 'sign-in' }),
    post(app, sendPath, { email: 'other@example.test', type: 'sign-in' }),
  ]);
  assert.equal(failed.status, 502, failed.body);
  assert.equal(failed.json().code, 'EMAIL_DELIVERY_FAILED');
  assert.doesNotMatch(failed.body, /private provider response|reader@example|\d{6}/);
  assert.deepEqual(success.json(), { success: true });
  const request = requests.find(({ options }) => JSON.parse(options.body).to[0] === email);
  assert.equal(request.url, 'https://api.resend.com/emails');
  assert.equal(request.options.headers.Authorization, 'Bearer re_test_key');
  assert.equal(request.options.redirect, 'error');
  assert.ok(request.options.signal instanceof AbortSignal);
  assert.match(JSON.parse(request.options.body).text, /\d{6}/);
});

test('streams Rust traffic and checks its health without trusting client forwarding headers', async t => {
  const requests = [];
  const backend = await mockBackend(t, async (req, res) => {
    if (req.url === '/healthz') return res.writeHead(503).end();
    const parts = [];
    for await (const part of req) parts.push(part);
    requests.push({ path: req.url, headers: req.headers, body: Buffer.concat(parts).toString() });
    res.writeHead(201, { 'Set-Cookie': ['first=a', 'second=b'] }).end('Created');
  });
  const { app } = await fixture(t, { backend });
  const proxied = await send(app, '/api/devices?cursor=a%2Bb', {
    method: 'POST',
    headers: {
      Origin: origin, Cookie: 'existing=secret', Authorization: 'Bearer device',
      'X-Forwarded-For': '203.0.113.42', Forwarded: 'for=203.0.113.42',
      'X-Real-IP': '203.0.113.42', 'X-Warmpost-Client-IP': '203.0.113.42',
    },
    chunks: ['abc', 'xyz'],
  });
  assert.equal(proxied.status, 201);
  assert.deepEqual(proxied.headers['set-cookie'], ['first=a', 'second=b']);
  assert.equal(requests[0].path, '/api/devices?cursor=a%2Bb');
  assert.equal(requests[0].body, 'abcxyz');
  assert.equal(requests[0].headers.host, 'post.example');
  assert.equal(requests[0].headers.origin, origin);
  assert.equal(requests[0].headers.cookie, 'existing=secret');
  assert.equal(requests[0].headers.authorization, 'Bearer device');
  assert.equal(requests[0].headers['x-warmpost-client-ip'], '127.0.0.1');
  assert.equal(requests[0].headers['x-forwarded-for'], undefined);
  assert.equal(requests[0].headers.forwarded, undefined);
  assert.equal(requests[0].headers['x-real-ip'], undefined);
  assert.equal((await send(app, '/api/auth/signup?invite=abc')).status, 201);
  assert.equal((await send(app, '/healthz', { local: true })).status, 503);
});

test('rate limits use the rightmost untrusted IP through a trusted proxy', async t => {
  const { app, emails } = await fixture(t, { env: { WARMPOST_TRUSTED_PROXIES: '127.0.0.0/8' } });
  for (let index = 0; index < 21; index++) {
    const headers = {
      'X-Forwarded-For': `198.51.100.${index + 1}, 203.0.113.42, 127.0.0.2`,
      'X-Warmpost-Client-IP': `198.51.100.${index + 1}`,
      'X-Warmpost-Local-Auth': '1',
    };
    const response = await post(app, sendPath, { email: `test${index}@example.test`, type: 'sign-in' }, { headers });
    assert.equal(response.status, index < 20 ? 200 : 429, response.body);
    if (index === 20) assert.ok(response.headers['x-retry-after']);
  }
  assert.equal(emails.length, 20);
  const otherClient = await post(app, sendPath, { email, type: 'sign-in' }, {
    headers: { 'X-Forwarded-For': '203.0.113.41' },
  });
  assert.equal(otherClient.status, 200);
});

test('an unexpected backend launch failure stops the managed edge', async t => {
  const dataDir = await mkdtemp(join(tmpdir(), 'warmpost-auth-test-'));
  t.after(() => rm(dataDir, { recursive: true, force: true }));
  const app = await startAuthService(readConfig({
    ...configEnv,
    WARMPOST_DATA: dataDir,
    WARMPOST_BACKEND_BINARY: join(dataDir, 'missing-backend'),
  }));
  assert.equal(await app.exited, true);
  assert.equal(app.server.listening, false);
});

test('account deletion removes service data before revoking the identity', async t => {
  let allowDeletion = false;
  const calls = [];
  const backend = await mockBackend(t, async (req, res) => {
    if (req.url !== '/api/internal/delete-account') return res.writeHead(404).end();
    const parts = [];
    for await (const part of req) parts.push(part);
    calls.push({
      body: JSON.parse(Buffer.concat(parts).toString()),
      secret: req.headers['x-warmpost-internal-secret'],
    });
    res.writeHead(allowDeletion ? 204 : 503).end();
  });
  const { app, config, emails } = await fixture(t, { backend });
  assert.equal((await post(app, '/api/internal/delete-account', { subject: 'forged' }, {
    headers: { 'x-warmpost-internal-secret': configEnv.WARMPOST_SESSION_SECRET },
  })).status, 404);
  assert.equal((await post(app, sendPath, { email, type: 'sign-in' })).status, 200);
  const signedIn = await post(app, verifyPath, { email, otp: emails[0].otp });
  assert.equal(signedIn.status, 200, signedIn.body);
  const headers = { Cookie: cookie(signedIn) };
  const subject = signedIn.json().user.id;

  const blocked = await post(app, '/api/auth/delete-user', {}, { headers });
  assert.notEqual(blocked.status, 200);
  assert.equal((await send(app, sessionPath, { local: true, headers })).json().user.id, subject);

  allowDeletion = true;
  const deleted = await post(app, '/api/auth/delete-user', {}, { headers });
  assert.equal(deleted.status, 200, deleted.body);
  assert.equal((await send(app, sessionPath, { local: true, headers })).json(), null);
  {
    const db = new DatabaseSync(join(config.dataDir, 'auth.sqlite'), { readOnly: true });
    try {
      assert.equal(db.prepare('SELECT COUNT(*) AS count FROM user WHERE id=?').get(subject).count, 0);
      assert.equal(db.prepare('SELECT COUNT(*) AS count FROM session WHERE userId=?').get(subject).count, 0);
    } finally { db.close(); }
  }
  assert.deepEqual(calls, [
    { body: { subject }, secret: configEnv.WARMPOST_SESSION_SECRET },
    { body: { subject }, secret: configEnv.WARMPOST_SESSION_SECRET },
  ]);
});

test('config requires an origin, auth secret and provider configuration', () => {
  assert.throws(() => readConfig({ ...configEnv, WARMPOST_ORIGIN: 'http://example.test' }), /HTTPS origin/);
  assert.throws(() => readConfig({ ...configEnv, WARMPOST_ORIGIN: 'https://example.test/' }), /HTTPS origin/);
  assert.throws(() => readConfig({ ...configEnv, WARMPOST_ORIGIN: 'http://localhost:8000', WARMPOST_EDGE_BIND: '0.0.0.0:8000' }), /requires loopback/);
  assert.throws(() => readConfig({ ...configEnv, WARMPOST_AUTH_SECRET: 'short' }), /at least 32/);
  assert.throws(() => readConfig({ ...configEnv, RESEND_API_KEY: '' }), /RESEND_API_KEY/);
  assert.throws(() => readConfig({ ...configEnv, WARMPOST_BACKEND_URL: 'http://example.test:8001' }), /loopback origin/);
  assert.throws(() => readConfig({ ...configEnv, WARMPOST_TRUSTED_PROXIES: '0.0.0.0/0' }), /CIDR ranges/);
  assert.doesNotThrow(() => readConfig({ ...configEnv, WARMPOST_TRUSTED_PROXIES: '127.0.0.1, fd00::/64' }));
});


test('delivery diagnostics expose status and known network failures without sensitive details', async () => {
  for (const [fetchEmail, expected] of [
    [async () => new Response('private response and recipient', { status: 403 }), /HTTP 403/],
    [async () => { throw new DOMException('private timeout details', 'TimeoutError'); }, /timed out/],
    [async () => { throw new Error('private connection details', { cause: { code: 'ENOTFOUND' } }); }, /ENOTFOUND/],
    [async () => { throw new Error('secret', { cause: { code: 'private value' } }); }, /connection failed/],
  ]) {
    const sender = resendSender({ apiKey: 'secret', emailFrom: 'private sender', fetchEmail });
    await assert.rejects(sender({ email: 'private recipient', otp: '123456' }), error => {
      const diagnostic = deliveryDiagnostic(error);
      assert.match(diagnostic, expected);
      assert.doesNotMatch(diagnostic, /private|secret|123456/);
      return true;
    });
  }
  assert.equal(deliveryDiagnostic(new Error('secret')), 'Unknown delivery failure.');
});
