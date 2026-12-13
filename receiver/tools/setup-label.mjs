// Run once when preparing a pre-flashed receiver. Keep input/output private.
import QRCode from '../../frontend/node_modules/qrcode/lib/index.js';
import { readFile, writeFile } from 'node:fs/promises';
const [serialLog, output] = process.argv.slice(2);
if (!serialLog || !output) throw new Error('Usage: node tools/setup-label.mjs SERIAL_LOG PRIVATE_OUTPUT.html');
const log = await readFile(serialLog, 'utf8');
const matches = [...log.matchAll(/SETUP WIFI: (Warmpost-[a-f0-9]{6}) PASSWORD: ((?:[a-z]{1,5}-){4}[0-9]{4}|[a-f0-9]{24}) URL: http:\/\/192\.168\.4\.1/g)];
const match = matches.at(-1);
if (!match) throw new Error('No setup credentials found. Boot the receiver into setup mode first.');
const link = [...log.matchAll(/SETUP LINK: (https:\/\/[a-z0-9.-]+\/#receiver=[a-f0-9]{64})/g)].at(-1)?.[1];
if (!link) throw new Error('No account setup link found. Use the account-first receiver firmware.');
const qr = await QRCode.toDataURL(link, { width: 320, margin: 2 });
// Strict matching above ensures the values are safe HTML text.
await writeFile(output, `<!doctype html><html lang="en"><meta charset="utf-8"><title>Warmpost receiver setup card</title><style>body{font:18px/1.5 system-ui;max-width:28rem;margin:2rem}code{font-size:1.1em;overflow-wrap:anywhere}@media print{body{margin:1cm}}</style><h1>Your Warmpost receiver</h1><p>Keep this card private with your receiver. Scan this code while connected to the internet to start setup.</p><img alt="Scan to set up this receiver" src="${qr}" width="320" height="320"><p><a href="${link}">Set up this receiver in Warmpost</a></p><p><strong>Wi-Fi network</strong><br><code>${match[1]}</code></p><p><strong>Wi-Fi password</strong><br><code>${match[2]}</code></p><p>Start with the QR code above and sign in. Follow Warmpost’s instructions to join this Wi-Fi network and open <strong>http://192.168.4.1</strong>. After connection, the hotspot closes. Return to your account tab for the test print.</p><p>To reopen setup: press and release RESET, then hold BOOT for 2 seconds during the first 5 seconds.</p></html>`, { mode: 0o600, flag: 'wx' });
console.log('Setup card created. Supply it with this receiver; do not commit it.');
