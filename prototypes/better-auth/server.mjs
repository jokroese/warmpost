import { createServer } from 'node:http';
import { randomBytes } from 'node:crypto';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { join, dirname, resolve, extname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { DatabaseSync } from 'node:sqlite';
import { betterAuth } from 'better-auth';
import { emailOTP } from 'better-auth/plugins';
import { toNodeHandler, fromNodeHeaders } from 'better-auth/node';
import { getMigrations } from 'better-auth/db/migration';

const here = dirname(fileURLToPath(import.meta.url));
const authPaths = new Map([
  ['/api/auth/email-otp/send-verification-otp', 'POST'],
  ['/api/auth/sign-in/email-otp', 'POST'],
  ['/api/auth/get-session', 'GET'],
  ['/api/auth/update-user', 'POST'],
  ['/api/auth/sign-out', 'POST'],
]);
const json = (res, status, value) => {
  res.writeHead(status, { 'Content-Type': 'application/json' });
  res.end(JSON.stringify(value));
};

// This intentionally cannot be exposed on the network: the test inbox shows codes.
export async function startPrototype({ port = 8788, dataDir = join(here, '.data') } = {}) {
  await mkdir(dataDir, { recursive: true, mode: 0o700 });
  const secretPath = join(dataDir, 'secret');
  try { await writeFile(secretPath, randomBytes(32).toString('hex'), { flag: 'wx', mode: 0o600 }); }
  catch (error) { if (error.code !== 'EEXIST') throw error; }
  const secret = (await readFile(secretPath, 'utf8')).trim();
  const db = new DatabaseSync(join(dataDir, 'prototype.sqlite'));
  db.exec(`PRAGMA journal_mode=WAL;
    CREATE TABLE IF NOT EXISTS prototype_invitation (
      token TEXT PRIMARY KEY, expires INTEGER NOT NULL, accepted_by TEXT
    );
    CREATE TABLE IF NOT EXISTS prototype_connection (
      user_id TEXT NOT NULL, printer_id TEXT NOT NULL,
      PRIMARY KEY (user_id, printer_id)
    );`);
  let auth, handler, origin, demoInvite;
  let messages = [];
  const newInvitation = () => {
    const token = randomBytes(32).toString('hex');
    db.prepare('DELETE FROM prototype_invitation WHERE expires < ?').run(Date.now());
    db.prepare('INSERT INTO prototype_invitation(token, expires) VALUES (?, ?)')
      .run(token, Date.now() + 7 * 86400000);
    return `/?invite=${token}`;
  };
  const server = createServer(async (req, res) => {
    res.setHeader('Cache-Control', 'no-store');
    res.setHeader('Referrer-Policy', 'no-referrer');
    res.setHeader('X-Content-Type-Options', 'nosniff');
    res.setHeader('Content-Security-Policy', "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'");
    if (!auth) return json(res, 503, { error: 'Prototype is starting.' });
    let url;
    try { url = new URL(req.url, origin); }
    catch { req.resume(); return json(res, 400, { error: 'Invalid request URL.' }); }
    // Reject DNS rebinding and cross-origin API requests; allow normal invitation link navigation.
    if (req.headers.host !== new URL(origin).host ||
        url.pathname.startsWith('/api/') && req.headers['sec-fetch-site'] === 'cross-site' ||
        req.headers.origin && req.headers.origin !== origin ||
        !['GET', 'HEAD'].includes(req.method) && req.headers.origin !== origin) {
      req.resume();
      return json(res, 403, { error: 'Open the prototype at its localhost address.' });
    }
    try {
      if (url.pathname.startsWith('/api/auth/')) {
        if (authPaths.get(url.pathname) !== req.method) return json(res, 404, { error: 'Not found.' });
        // Better Auth sees a server-set address, never an untrusted forwarded header.
        req.headers['x-prototype-client-ip'] = req.socket.remoteAddress;
        await handler(req, res);
        return;
      }
      if (url.pathname === '/api/inbox' && req.method === 'GET') {
        messages = messages.filter(message => message.sentAt > Date.now() - 300000);
        return json(res, 200, { messages: [...messages].reverse() });
      }
      const session = url.pathname.startsWith('/api/')
        ? await auth.api.getSession({ headers: fromNodeHeaders(req.headers), query: { disableCookieCache: true } })
        : null;
      const user = session?.user?.emailVerified ? session.user : null;
      if (url.pathname === '/api/prototype' && req.method === 'GET') {
        const connections = user ? db.prepare('SELECT printer_id FROM prototype_connection WHERE user_id = ?').all(user.id)
          .map(row => ({ id: row.printer_id, name: 'Kitchen printer', owner: 'Bob' })) : [];
        return json(res, 200, { mailMode: 'inbox', inviteUrl: demoInvite, connections,
          user: user ? { id: user.id, email: user.email, name: user.name } : null });
      }
      if (url.pathname === '/api/prototype/invitations' && req.method === 'POST') {
        // Local test fixture only, deliberately separate from real printer ownership.
        req.resume();
        demoInvite = newInvitation();
        return json(res, 201, { inviteUrl: demoInvite });
      }
      const match = /^\/api\/invitations\/([a-f0-9]{64})$/.exec(url.pathname);
      if (match && ['GET', 'POST'].includes(req.method)) {
        const invite = db.prepare('SELECT * FROM prototype_invitation WHERE token = ?').get(match[1]);
        if (!invite || invite.expires <= Date.now()) return json(res, 410, { error: 'This invitation has expired. Try a new test invitation.' });
        if (invite.accepted_by && invite.accepted_by !== user?.id) return json(res, 410, { error: 'This invitation has already been used.' });
        if (req.method === 'GET') return json(res, 200, { printerName: 'Kitchen printer', ownerName: 'Bob', accepted: !!invite.accepted_by });
        req.resume();
        if (!user) return json(res, 401, { error: 'Sign in before accepting this invitation.' });
        db.exec('BEGIN IMMEDIATE');
        try {
          const claim = db.prepare('UPDATE prototype_invitation SET accepted_by = ? WHERE token = ? AND expires > ? AND (accepted_by IS NULL OR accepted_by = ?)')
            .run(user.id, match[1], Date.now(), user.id);
          if (claim.changes !== 1) {
            db.exec('ROLLBACK');
            return json(res, 410, { error: 'This invitation has expired or already been used.' });
          }
          db.prepare('INSERT OR IGNORE INTO prototype_connection(user_id, printer_id) VALUES (?, ?)').run(user.id, 'bob-kitchen');
          db.exec('COMMIT');
        } catch (error) { db.exec('ROLLBACK'); throw error; }
        return json(res, 200, { accepted: true });
      }
      if (url.pathname.startsWith('/api/')) return json(res, 404, { error: 'Not found.' });
      if (!['GET', 'HEAD'].includes(req.method)) return json(res, 405, { error: 'Method not allowed.' });
      const path = url.pathname.startsWith('/assets/') && /^\/assets\/[a-zA-Z0-9_.-]+$/.test(url.pathname)
        ? join(here, 'dist', url.pathname) : ['/', '/inbox'].includes(url.pathname) ? join(here, 'dist/index.html') : null;
      if (!path) return json(res, 404, { error: 'Not found.' });
      const body = await readFile(path);
      res.writeHead(200, { 'Content-Type': { '.html': 'text/html; charset=utf-8', '.js': 'text/javascript; charset=utf-8', '.css': 'text/css; charset=utf-8' }[extname(path)] ?? 'application/octet-stream' });
      res.end(req.method === 'HEAD' ? undefined : body);
    } catch (error) {
      // Do not log request URLs, email addresses, codes or session credentials.
      console.error('Prototype request failed:', error.name);
      if (!res.headersSent) json(res, 500, { error: 'Could not complete the request. Please try again.' });
      else res.end();
    }
  });
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, '127.0.0.1', resolve);
  });
  origin = `http://localhost:${server.address().port}`;
  try {
    const config = {
      appName: 'Warmpost', baseURL: origin, secret, database: db,
      trustedOrigins: [origin],
      session: { expiresIn: 7 * 86400, updateAge: 86400, cookieCache: { enabled: false } },
      advanced: { ipAddress: { ipAddressHeaders: ['x-prototype-client-ip'] } },
      rateLimit: { enabled: true, storage: 'database' },
      plugins: [emailOTP({
        otpLength: 6, expiresIn: 300, allowedAttempts: 3, storeOTP: 'hashed',
        async sendVerificationOTP({ email, otp, type }) {
          if (type !== 'sign-in') throw new Error('Unsupported prototype email');
          messages = messages.filter(message => message.sentAt > Date.now() - 300000 && message.email !== email);
          messages.push({ email, code: otp, sentAt: Date.now() });
          messages = messages.slice(-50);
        },
      })],
    };
    const migration = await getMigrations(config);
    await migration.runMigrations();
    auth = betterAuth(config);
    handler = toNodeHandler(auth);
    demoInvite = newInvitation();
  } catch (error) { server.close(); db.close(); throw error; }
  return { origin, server, close: async () => {
    server.closeIdleConnections();
    await new Promise(resolve => server.close(resolve));
    db.close();
  } };
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const app = await startPrototype({ port: Number(process.env.PORT ?? 8788) });
  console.log(`Warmpost prototype: ${app.origin}`);
  console.log(`Local test inbox: ${app.origin}/inbox (no emails are sent)`);
  for (const signal of ['SIGINT', 'SIGTERM']) process.once(signal, () => { void app.close().then(() => process.exit(0)); });
}
