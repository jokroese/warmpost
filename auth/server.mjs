import { AsyncLocalStorage } from 'node:async_hooks';
import { spawn } from 'node:child_process';
import { mkdir } from 'node:fs/promises';
import { createServer } from 'node:http';
import { isIP } from 'node:net';
import { join, resolve } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { fileURLToPath } from 'node:url';
import { betterAuth } from 'better-auth';
import { getMigrations } from 'better-auth/db/migration';
import { fromNodeHeaders } from 'better-auth/node';
import { emailOTP } from 'better-auth/plugins';
import proxyAddr from 'proxy-addr';
import { clientAddress, isLoopback, json, proxyRequest, readBody, requestHeaders } from './http.mjs';
import { EmailSendBudget } from './email-budget.mjs';
import { deliveryDiagnostic, resendSender } from './mail.mjs';

const sendOtpPath = '/api/auth/email-otp/send-verification-otp';
const signInPath = '/api/auth/sign-in/email-otp';
const sessionPath = '/api/auth/get-session';
const profilePath = '/api/auth/update-user';
const signOutPath = '/api/auth/sign-out';
const deleteUserPath = '/api/auth/delete-user';
const authPaths = new Map([
  [sendOtpPath, 'POST'], [signInPath, 'POST'], [sessionPath, 'GET'],
  [profilePath, 'POST'], [signOutPath, 'POST'], [deleteUserPath, 'POST'],
]);
const legacyPaths = new Set(['login', 'signup', 'email', 'account', 'callback'].map(path => `/api/auth/${path}`));
const backendBind = '127.0.0.1:8001';
const localAuthHeader = 'x-warmpost-local-auth';
const authBodyLimit = 16 * 1024;
const loopbackHosts = new Set(['localhost', '127.0.0.1', '[::1]']);

function required(env, name) {
  const value = env[name]?.trim();
  if (!value) throw new Error(`${name} is required.`);
  return value;
}

export function readConfig(env = process.env) {
  const browserOrigin = required(env, 'WARMPOST_ORIGIN');
  const origin = URL.parse(browserOrigin);
  const localHttp = origin?.protocol === 'http:' && loopbackHosts.has(origin.hostname);
  if (origin?.origin !== browserOrigin || (!localHttp && origin?.protocol !== 'https:')) {
    throw new Error('WARMPOST_ORIGIN must be an HTTPS origin without a trailing slash. Local HTTP may use loopback.');
  }
  const bind = env.WARMPOST_EDGE_BIND ?? (localHttp ? '127.0.0.1:8000' : '0.0.0.0:8000');
  const match = /^(127\.0\.0\.1|0\.0\.0\.0|\[::1\]|\[::\]):([0-9]+)$/.exec(bind);
  const port = Number(match?.[2]);
  const host = match?.[1].replace(/^\[|\]$/g, '');
  if (!match || port > 65535 || (localHttp && !isLoopback(host))) {
    throw new Error('WARMPOST_EDGE_BIND must be a wildcard or loopback IP and port. Local HTTP requires loopback.');
  }

  const unmanaged = !!env.WARMPOST_BACKEND_URL;
  const backend = URL.parse(env.WARMPOST_BACKEND_URL || `http://${backendBind}`);
  if (backend?.protocol !== 'http:' || !loopbackHosts.has(backend.hostname) || backend.href !== `${backend.origin}/`) {
    throw new Error('WARMPOST_BACKEND_URL must be an HTTP loopback origin.');
  }
  if (Number(backend.port || 80) === port) throw new Error('The edge and backend must use different ports.');

  const trustedProxies = env.WARMPOST_TRUSTED_PROXIES?.split(',').map(network => network.trim()).filter(Boolean) ?? [];
  const validCidr = /^([^/]+)\/(\d{1,3})$/;
  if (trustedProxies.some(network => {
    if (isIP(network)) return false;
    const [, address, prefix] = validCidr.exec(network) ?? [];
    const family = isIP(address ?? '');
    return !family || Number(prefix) === 0 || Number(prefix) > (family === 4 ? 32 : 128);
  })) throw new Error('WARMPOST_TRUSTED_PROXIES must contain comma-separated trusted IPs or CIDR ranges.');

  const secret = required(env, 'WARMPOST_AUTH_SECRET');
  if (secret.length < 32) throw new Error('WARMPOST_AUTH_SECRET must have at least 32 characters.');
  const internalSecret = required(env, 'WARMPOST_SESSION_SECRET');
  if (internalSecret.length < 32) throw new Error('WARMPOST_SESSION_SECRET must have at least 32 characters.');
  return {
    origin, host, port, backend, unmanaged, secret, internalSecret,
    trustProxy: proxyAddr.compile(trustedProxies),
    backendBinary: env.WARMPOST_BACKEND_BINARY || 'warmpost-server',
    dataDir: env.WARMPOST_DATA || '.data',
    apiKey: required(env, 'RESEND_API_KEY'),
    emailFrom: required(env, 'WARMPOST_EMAIL_FROM'),
  };
}

function isAuthPath(pathname) {
  return pathname === '/api/auth' || pathname.startsWith('/api/auth/');
}

async function handleAuth(req, res, url, auth, delivery, headers, sendsInFlight) {
  if (authPaths.get(url.pathname) !== req.method) {
    req.resume();
    return json(res, 404, { error: 'Not found.' });
  }
  const origin = req.headers.origin;
  if ((origin !== undefined && origin !== url.origin) ||
      req.headers['sec-fetch-site'] === 'cross-site' ||
      (req.method === 'POST' && origin !== url.origin)) {
    req.resume();
    return json(res, 403, { error: 'Invalid request origin.' });
  }

  let body;
  let recipient;
  if (req.method === 'POST') {
    body = await readBody(req, authBodyLimit);
    if (!body) {
      res.setHeader('Connection', 'close');
      req.resume();
      return json(res, 413, { error: 'Request body is too large.' });
    }
    if (body.length || url.pathname !== signOutPath) {
      if (req.headers['content-type']?.split(';')[0].trim().toLowerCase() !== 'application/json') {
        return json(res, 415, { error: 'Send a JSON request body.' });
      }
      let payload;
      try { payload = JSON.parse(body); }
      catch { return json(res, 400, { error: 'Invalid JSON request body.' }); }
      if (!payload || typeof payload !== 'object' || Array.isArray(payload)) {
        return json(res, 400, { error: 'Send a JSON object.' });
      }
      if (url.pathname === sendOtpPath) {
        if (payload.type !== 'sign-in') return json(res, 400, { error: 'Only sign-in codes are available.' });
        if (typeof payload.email === 'string') recipient = payload.email.toLowerCase();
      }
      if (url.pathname === signInPath && Object.keys(payload).some(key => key !== 'email' && key !== 'otp')) {
        return json(res, 400, { error: 'Send only the email address and sign-in code.' });
      }
      if (url.pathname === profilePath) {
        const name = typeof payload.name === 'string' ? payload.name.trim() : '';
        if (Object.keys(payload).length !== 1 || !name || name.length > 120) {
          return json(res, 400, { error: 'Enter a display name of 1 to 120 characters.' });
        }
        body = Buffer.from(JSON.stringify({ name }));
      }
    }
    headers['content-length'] = String(body.length);
  } else {
    req.resume();
    delete headers['content-length'];
  }

  const request = new Request(url, {
    method: req.method,
    headers: fromNodeHeaders(headers),
    body: body?.length ? body : undefined,
  });
  if (recipient && sendsInFlight.has(recipient)) {
    // Two first sends can issue different codes before either can reuse the other's code.
    res.setHeader('Retry-After', '5');
    return json(res, 429, { code: 'OTP_SEND_IN_PROGRESS', message: 'A code request is already in progress.' });
  }
  if (recipient) sendsInFlight.add(recipient);
  const mailStatus = {};
  let response;
  try { response = await delivery.run(mailStatus, () => auth.handler(request)); }
  finally { if (recipient) sendsInFlight.delete(recipient); }
  if (mailStatus.failed) {
    return json(res, 502, { code: 'EMAIL_DELIVERY_FAILED', message: 'Could not send a sign-in code. Try again.' });
  }
  if (mailStatus.budgetExceeded) {
    res.setHeader('Retry-After', String(mailStatus.retryAfter));
    return json(res, 429, { code: 'OTP_SEND_BUDGET_EXHAUSTED', message: 'Too many sign-in codes requested. Try again later.' });
  }
  if (url.pathname === signOutPath && response.ok && request.headers.has('cookie')) {
    // Better Auth clears its cookies even if deleting the stored session failed.
    try {
      const session = await auth.api.getSession({
        headers: request.headers,
        query: { disableCookieCache: true, disableRefresh: true },
      });
      if (session) throw new Error('Session is still active.');
    } catch {
      return json(res, 503, { code: 'SIGN_OUT_UNAVAILABLE', message: 'Could not sign out. Try again.' });
    }
  }
  for (const [name, value] of response.headers) {
    if (name !== 'set-cookie') res.setHeader(name, value);
  }
  if (response.headers.has('set-cookie')) res.setHeader('Set-Cookie', response.headers.getSetCookie());
  res.setHeader('Cache-Control', 'no-store');
  res.setHeader('Referrer-Policy', 'no-referrer');
  res.setHeader('X-Content-Type-Options', 'nosniff');
  res.writeHead(response.status);
  res.end(response.body ? Buffer.from(await response.arrayBuffer()) : undefined);
}

const localRateLimit = rule => request => request.headers.get(localAuthHeader) ? false : rule;

export async function startAuthService(config = readConfig(), { sendEmail = resendSender(config) } = {}) {
  await mkdir(config.dataDir, { recursive: true, mode: 0o700 });
  const db = new DatabaseSync(join(config.dataDir, 'auth.sqlite'));
  const delivery = new AsyncLocalStorage();
  const sendsInFlight = new Set();
  let server;
  let localOrigin;
  try {
    db.exec('PRAGMA busy_timeout = 5000; PRAGMA journal_mode = WAL;');
    const emailBudget = new EmailSendBudget(db);
    const authOptions = {
      appName: 'Warmpost',
      baseURL: config.origin.origin,
      secret: config.secret,
      database: db,
      trustedOrigins: [config.origin.origin],
      logger: { disabled: true },
      telemetry: { enabled: false },
      session: { expiresIn: 7 * 86400, updateAge: 86400, cookieCache: { enabled: false } },
      user: { deleteUser: {
        enabled: true,
        async beforeDelete(user) {
          const response = await fetch(new URL('/api/internal/delete-account', config.backend), {
            method: 'POST',
            headers: {
              'Content-Type': 'application/json',
              'x-warmpost-internal-secret': config.internalSecret,
            },
            body: JSON.stringify({ subject: user.id }),
            redirect: 'error',
            signal: AbortSignal.timeout(5000),
          });
          await response.body?.cancel();
          if (!response.ok) throw new Error('Could not remove Warmpost account data.');
        },
      } },
      advanced: {
        useSecureCookies: config.origin.protocol === 'https:',
        ipAddress: { ipAddressHeaders: ['x-warmpost-client-ip'] },
      },
      rateLimit: {
        enabled: true,
        storage: 'database',
        customRules: {
          '/email-otp/send-verification-otp': { window: 60, max: 20 },
          '/sign-in/email-otp': { window: 60, max: 45 },
          '/get-session': localRateLimit({ window: 60, max: 120 }),
          '/sign-out': localRateLimit({ window: 60, max: 30 }),
        },
      },
      plugins: [emailOTP({
        otpLength: 6, expiresIn: 300, allowedAttempts: 3, storeOTP: 'encrypted', resendStrategy: 'reuse',
        async sendVerificationOTP({ email, otp }) {
          // Better Auth awaits this callback but converts a rejection to success.
          const budget = emailBudget.reserve(email);
          if (!budget.allowed) {
            const status = delivery.getStore();
            status.budgetExceeded = true;
            status.retryAfter = budget.retryAfter;
            return;
          }
          try { await sendEmail({ email, otp }); }
          catch (error) {
            delivery.getStore().failed = true;
            console.error('Sign-in email delivery failed.', deliveryDiagnostic(error));
          }
        },
      })],
    };
    const migrations = await getMigrations(authOptions);
    await migrations.runMigrations();
    const auth = betterAuth(authOptions);
    await auth.$context;
    const checkDb = db.prepare('SELECT 1 FROM session LIMIT 1');

    server = createServer({ headersTimeout: 10_000, requestTimeout: 30_000 }, async (req, res) => {
      try {
        const url = URL.parse(req.url, config.origin);
        if (!req.url.startsWith('/') || req.url.startsWith('//') || url?.origin !== config.origin.origin) {
          req.resume();
          return json(res, 400, { error: 'Invalid request URL.' });
        }
        const local = isLoopback(req.socket.remoteAddress) && req.headers.host === localOrigin.host;
        const localAuth = local && (url.pathname === sessionPath || url.pathname === signOutPath);
        const health = url.pathname === '/healthz' && ['GET', 'HEAD'].includes(req.method);
        if (req.headers.host !== config.origin.host && !localAuth && !(local && health)) {
          req.resume();
          return json(res, 403, { error: 'Invalid request host.' });
        }
        if (health) {
          req.resume();
          let ready = false;
          try {
            checkDb.get();
            const response = await fetch(new URL('/healthz', config.backend), {
              method: 'GET', redirect: 'error', signal: AbortSignal.timeout(2_000),
            });
            await response.body?.cancel();
            ready = response.ok;
          } catch { /* Either service can be unavailable during startup. */ }
          res.writeHead(ready ? 200 : 503, { 'Cache-Control': 'no-store' });
          return res.end();
        }
        const address = clientAddress(req, config.trustProxy);
        const legacy = legacyPaths.has(url.pathname) && ['GET', 'HEAD'].includes(req.method);
        if (url.pathname.startsWith('/api/internal/')) {
          req.resume();
          return json(res, 404, { error: 'Not found.' });
        }
        if (isAuthPath(url.pathname) && !legacy) {
          const headers = requestHeaders(req, address);
          if (localAuth) headers[localAuthHeader] = '1';
          await handleAuth(req, res, url, auth, delivery, headers, sendsInFlight);
        } else {
          proxyRequest(req, res, config.backend, address);
        }
      } catch {
        req.resume();
        if (res.destroyed) return;
        if (res.headersSent) res.destroy();
        else json(res, 500, { error: 'Could not complete the request.' });
      }
    });

    await new Promise((resolveListen, rejectListen) => {
      server.once('error', rejectListen);
      server.listen(config.port, config.host, () => {
        const loopback = config.host === '::1' ? '[::1]' : '127.0.0.1';
        localOrigin = new URL(`http://${loopback}:${server.address().port}`);
        server.removeListener('error', rejectListen);
        resolveListen();
      });
    });
  } catch (error) {
    if (server?.listening) server.close();
    db.close();
    throw error;
  }

  let child;
  let stopping;
  let childExited = false;
  let failed = false;
  let notifyExit;
  const exited = new Promise(resolveExit => { notifyExit = resolveExit; });
  const childClosed = config.unmanaged ? Promise.resolve() : new Promise(resolveChild => {
    const { WARMPOST_AUTH_SECRET, RESEND_API_KEY, WARMPOST_EMAIL_FROM, ...backendEnv } = process.env;
    child = spawn(config.backendBinary, [], {
      env: {
        ...backendEnv,
        WARMPOST_BIND: backendBind,
        WARMPOST_ORIGIN: config.origin.origin,
        WARMPOST_DATA: config.dataDir,
        WARMPOST_AUTH_URL: localOrigin.origin,
      },
      stdio: 'inherit',
    });
    const childExit = () => {
      childExited = true;
      if (!stopping) {
        failed = true;
        console.error('Warmpost backend stopped unexpectedly.');
        void close();
      }
    };
    child.once('error', childExit);
    child.once('exit', childExit);
    child.once('close', resolveChild);
  });

  function close(signal = 'SIGTERM') {
    if (!stopping) {
      const serverClosed = new Promise(resolveServer => server.close(resolveServer));
      stopping = Promise.all([serverClosed, childClosed]).then(() => {
        clearTimeout(deadline);
        db.close();
        notifyExit(failed);
      });
      const deadline = setTimeout(() => {
        server.closeAllConnections();
        if (child && !childExited) child.kill('SIGKILL');
      }, 8_000);
      deadline.unref();
      if (child && !childExited) child.kill(signal);
    }
    return stopping;
  }

  return { server, localOrigin, close, exited };
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  let config;
  try { config = readConfig(); }
  catch (error) { console.error(error.message); }
  if (!config) process.exitCode = 1;
  else {
    try {
      const app = await startAuthService(config);
      for (const signal of ['SIGINT', 'SIGTERM']) process.once(signal, () => { void app.close(signal); });
      if (await app.exited) process.exitCode = 1;
    } catch {
      console.error('Could not start the Warmpost authentication service.');
      process.exitCode = 1;
    }
  }
}
