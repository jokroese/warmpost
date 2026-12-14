use rusqlite::{OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

use super::Store;
use crate::{ApiError, Result};

pub(super) const DELETED_HISTORY_LIFETIME: i64 = 30 * 24 * 3600;

pub(super) fn purge_deleted_history(tx: &Transaction<'_>, now: i64) -> Result<()> {
    let cutoff = now - DELETED_HISTORY_LIFETIME;
    let has_expired_accounts = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM accounts WHERE deleted<=?1)",
        [cutoff],
        |row| row.get::<_, bool>(0),
    )?;
    if !has_expired_accounts {
        return Ok(());
    }
    tx.pragma_update(None, "secure_delete", true)?;

    // Remove expired deliveries from saved receipts as well as live history.
    // Receipts retain the original order and fields for surviving destinations.
    tx.execute(
        "WITH expired_deliveries AS MATERIALIZED (
            SELECT d.id, d.post_id FROM deliveries d
            JOIN printers p ON p.id=d.printer_id
            JOIN accounts a ON a.id=p.owner_id
            WHERE a.deleted<=?1 AND d.state IN ('sent', 'failed', 'uncertain', 'expired', 'cancelled')
         )
         UPDATE posts SET submission=json_set(submission, '$.deliveries', json((
            SELECT json_group_array(json(entry.value) ORDER BY entry.key)
            FROM json_each(posts.submission, '$.deliveries') entry
            WHERE json_extract(entry.value, '$.id') NOT IN (SELECT id FROM expired_deliveries)
         )))
         WHERE json_valid(submission) AND id IN (SELECT post_id FROM expired_deliveries)",
        [cutoff],
    )?;

    tx.execute(
        "WITH expired_accounts AS (SELECT id FROM accounts WHERE deleted<=?1)
         DELETE FROM deliveries
         WHERE state IN ('sent', 'failed', 'uncertain', 'expired', 'cancelled') AND (
            post_id IN (SELECT id FROM posts WHERE author_id IN expired_accounts)
            OR printer_id IN (SELECT id FROM printers WHERE owner_id IN expired_accounts)
         )",
        [cutoff],
    )?;
    // A post can lose its last delivery here only after its author or every
    // destination has been deleted. Keep receipts for all younger submissions.
    tx.execute(
        "DELETE FROM posts WHERE created<=?1
         AND NOT EXISTS(SELECT 1 FROM deliveries WHERE post_id=posts.id)",
        [cutoff],
    )?;
    tx.execute(
        "DELETE FROM printers WHERE owner_id IN (SELECT id FROM accounts WHERE deleted<=?1)
         AND NOT EXISTS(SELECT 1 FROM deliveries WHERE printer_id=printers.id)",
        [cutoff],
    )?;
    // Keep the separate identity tombstone indefinitely. A provider account
    // can still exist if provider deletion failed after Warmpost committed.
    tx.execute(
        "DELETE FROM accounts WHERE deleted<=?1
         AND NOT EXISTS(SELECT 1 FROM posts WHERE author_id=accounts.id)
         AND NOT EXISTS(SELECT 1 FROM printers WHERE owner_id=accounts.id)",
        [cutoff],
    )?;
    Ok(())
}

pub(super) fn identity_digest(issuer: &str, subject: &str) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update((issuer.len() as u64).to_be_bytes());
    digest.update(issuer);
    digest.update(subject);
    digest.finalize().into()
}

pub(super) fn deleted_account() -> ApiError {
    ApiError::unauthorised("This Warmpost account has been deleted.")
}

impl Store {
    /// Check inside the write transaction because a request may have authenticated
    /// before account deletion.
    pub(super) fn write_as<T>(
        &self,
        account: &str,
        task: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.write(|tx| {
            let active = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM accounts WHERE id=?1 AND deleted IS NULL)",
                [account],
                |row| row.get::<_, bool>(0),
            )?;
            if !active {
                return Err(deleted_account());
            }
            task(tx)
        })
    }

    pub fn delete_identity(&self, issuer: &str, subject: &str, now: i64) -> Result<()> {
        self.write(|tx| {
            tx.pragma_update(None, "secure_delete", true)?;
            let digest = identity_digest(issuer, subject);
            if tx.execute(
                "INSERT INTO deleted_identities (digest, deleted) VALUES (?1, ?2)
                 ON CONFLICT (digest) DO NOTHING",
                params![digest, now],
            )? == 0
            {
                return Ok(());
            }

            let account = tx
                .query_row(
                    "SELECT id FROM accounts WHERE issuer=?1 AND subject=?2 AND deleted IS NULL",
                    params![issuer, subject],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            let Some(account) = account else {
                return Ok(());
            };

            // An authorised attempt may have reached paper. Preserve that uncertainty,
            // release the claim and prevent any further transfer of the raster.
            tx.execute(
                "UPDATE deliveries SET
                    state=CASE state WHEN 'attempting' THEN 'uncertain' ELSE 'cancelled' END,
                    claimed=0, finished=?2
                 WHERE state IN ('queued', 'received', 'attempting') AND (
                    post_id IN (SELECT id FROM posts WHERE author_id=?1)
                    OR printer_id IN (SELECT id FROM printers WHERE owner_id=?1)
                 )",
                params![account, now],
            )?;
            tx.execute("DELETE FROM previews WHERE author_id=?1", [&account])?;
            tx.execute(
                "UPDATE posts SET height=0, sha256='', raster=NULL, submission=NULL,
                    idempotency_key=char(1) || id, request_digest=zeroblob(32)
                 WHERE author_id=?1",
                [&account],
            )?;
            // A different account may still retry an old submission. Anonymise
            // its saved receipt while preserving the other deliveries.
            tx.execute(
                "UPDATE posts SET submission=CASE WHEN json_valid(submission) THEN
                    json_set(submission, '$.deliveries', json((
                        SELECT json_group_array(json(CASE
                            WHEN json_extract(entry.value, '$.printer_id')
                                IN (SELECT id FROM printers WHERE owner_id=?1)
                            THEN json_set(entry.value,
                                '$.printer_name', 'Deleted printer',
                                '$.recipient_name', 'Deleted account')
                            ELSE entry.value END) ORDER BY entry.key)
                        FROM json_each(posts.submission, '$.deliveries') entry
                    ))) END
                 WHERE author_id<>?1 AND submission IS NOT NULL AND id IN (
                    SELECT d.post_id FROM deliveries d JOIN printers p ON p.id=d.printer_id
                    WHERE p.owner_id=?1
                 )",
                [&account],
            )?;

            tx.execute(
                "DELETE FROM invitations WHERE recipient_id=?1 OR accepted_by=?1",
                [&account],
            )?;
            tx.execute(
                "DELETE FROM grants WHERE recipient_id=?1 OR account_id=?1",
                [&account],
            )?;
            tx.execute(
                "DELETE FROM receiving WHERE account_id=?1
                 OR printer_id IN (SELECT id FROM printers WHERE owner_id=?1)",
                [&account],
            )?;
            tx.execute("DELETE FROM receiver_setups WHERE account_id=?1", [&account])?;
            tx.execute(
                "DELETE FROM receiver_pairings
                 WHERE printer_id IN (SELECT id FROM printers WHERE owner_id=?1)",
                [&account],
            )?;

            // Keep anonymous foreign-key records only where delivery history needs them.
            tx.execute(
                "DELETE FROM printers WHERE owner_id=?1
                 AND NOT EXISTS(SELECT 1 FROM deliveries WHERE printer_id=printers.id)",
                [&account],
            )?;
            tx.execute(
                "UPDATE printers SET deleted=coalesce(deleted, ?2), name='Deleted printer',
                    enabled=0, token_digest=NULL, last_contact=NULL, timezone='UTC',
                    windows='[]', paused=0, per_sender_limit=NULL, total_limit=NULL,
                    firmware_installed_version=NULL, firmware_attempted_sequence=NULL,
                    firmware_attempted_version=NULL, firmware_outcome=NULL, firmware_reported_at=NULL,
                    watchdog_event_id=NULL, watchdog_reset_count=0, watchdog_reset_reason=NULL,
                    watchdog_progress_stage=NULL, watchdog_reported_at=NULL
                 WHERE owner_id=?1",
                params![account, now],
            )?;
            tx.execute(
                "DELETE FROM accounts WHERE id=?1
                 AND NOT EXISTS(SELECT 1 FROM printers WHERE owner_id=?1)
                 AND NOT EXISTS(SELECT 1 FROM posts WHERE author_id=?1)",
                [&account],
            )?;
            tx.execute(
                "UPDATE accounts SET deleted=?2, issuer='', subject=id, name='Deleted account'
                 WHERE id=?1",
                params![account, now],
            )?;
            Ok(())
        })
    }
}
