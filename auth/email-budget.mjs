import { createHash } from 'node:crypto';

// Keep abuse controls useful for a small deployment: one recipient can receive
// at most five messages per hour, and the service can send at most 100 per hour.
const WINDOW_MS = 60 * 60 * 1000;
export const EMAIL_BUDGETS = Object.freeze({ recipientPerHour: 5, globalPerHour: 100 });

export class EmailSendBudget {
  constructor(db, { now = Date.now, recipientPerHour = EMAIL_BUDGETS.recipientPerHour,
    globalPerHour = EMAIL_BUDGETS.globalPerHour } = {}) {
    this.db = db;
    this.now = now;
    this.recipientPerHour = recipientPerHour;
    this.globalPerHour = globalPerHour;
    db.exec(`
      CREATE TABLE IF NOT EXISTS email_send_budget (
        id INTEGER PRIMARY KEY,
        recipient_hash TEXT NOT NULL,
        attempted_at INTEGER NOT NULL
      );
      CREATE INDEX IF NOT EXISTS email_send_budget_attempted_at
        ON email_send_budget(attempted_at);
      CREATE INDEX IF NOT EXISTS email_send_budget_recipient_attempted_at
        ON email_send_budget(recipient_hash, attempted_at);
    `);
    this.globalCount = db.prepare('SELECT COUNT(*) AS count FROM email_send_budget WHERE attempted_at > ?');
    this.recipientCount = db.prepare(`
      SELECT COUNT(*) AS count, MIN(attempted_at) AS oldest
      FROM email_send_budget WHERE recipient_hash = ? AND attempted_at > ?
    `);
    this.globalOldest = db.prepare('SELECT MIN(attempted_at) AS oldest FROM email_send_budget WHERE attempted_at > ?');
    this.addAttempt = db.prepare('INSERT INTO email_send_budget(recipient_hash, attempted_at) VALUES (?, ?)');
    this.prune = db.prepare('DELETE FROM email_send_budget WHERE attempted_at <= ?');
  }

  reserve(recipient) {
    const now = this.now();
    const cutoff = now - WINDOW_MS;
    const hash = createHash('sha256').update(recipient.trim().toLowerCase()).digest('hex');
    this.db.exec('BEGIN IMMEDIATE');
    try {
      this.prune.run(cutoff);
      const global = this.globalCount.get(cutoff).count;
      const perRecipient = this.recipientCount.get(hash, cutoff);
      if (perRecipient.count >= this.recipientPerHour || global >= this.globalPerHour) {
        const oldest = global >= this.globalPerHour
          ? this.globalOldest.get(cutoff).oldest
          : perRecipient.oldest;
        const retryAfter = Math.max(1, Math.ceil((oldest + WINDOW_MS - now) / 1000));
        this.db.exec('ROLLBACK');
        return { allowed: false, retryAfter };
      }
      this.addAttempt.run(hash, now);
      this.db.exec('COMMIT');
      return { allowed: true };
    } catch (error) {
      this.db.exec('ROLLBACK');
      throw error;
    }
  }
}
