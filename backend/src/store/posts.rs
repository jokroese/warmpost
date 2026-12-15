use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{Store, account::purge_deleted_history, invalid, read_raster};
use crate::{ApiError, Result, render::Raster};

pub(super) const DELIVERY_LIFETIME: i64 = 7 * 24 * 3600;
const DRAFT_LIFETIME: i64 = 24 * 3600;
const QUEUE_CAPACITY: i64 = 1000;
const DRAFT_CAPACITY: i64 = 120;
const SUBMISSIONS_PER_MINUTE: i64 = 120;

#[derive(Debug, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_id: Option<String>,
    pub printer_id: String,
    pub printer_name: String,
    #[serde(default)]
    pub recipient_name: String,
    pub author_name: String,
    pub created: i64,
    pub expires: i64,
    pub state: String,
    pub detail: String,
    pub can_cancel: bool,
    pub can_resolve: bool,
}

impl Job {
    fn read(row: &Row<'_>, account: &str) -> rusqlite::Result<Self> {
        let state: String = row.get("state")?;
        let claimed: bool = row.get("claimed")?;
        let resolved: bool = row.get("resolved")?;
        let authored = row.get::<_, String>("author_id")? == account;
        let owned = row.get::<_, String>("owner_id")? == account;
        let detail = match state.as_str() {
            "queued" if claimed => "The receiver has claimed this post.",
            "received" => "The receiver is waiting to print.",
            "attempting" => "The receiver has started a print attempt.",
            "sent" => "The printer protocol completed.",
            "failed" => "The receiver stopped before starting a print attempt.",
            "uncertain" if resolved => "The uncertain attempt has been resolved.",
            "uncertain" if owned => "Check the paper before resolving this attempt.",
            "uncertain" => "The printer owner can check whether this post printed.",
            "expired" => "The post expired before printing.",
            "cancelled" => "The post was cancelled before printing.",
            _ => "",
        };
        Ok(Self {
            id: row.get("id")?,
            post_id: if authored {
                Some(row.get("post_id")?)
            } else {
                None
            },
            printer_id: row.get("printer_id")?,
            printer_name: row.get("printer_name")?,
            recipient_name: row.get("recipient_name")?,
            author_name: row.get("author_name")?,
            created: row.get("created")?,
            expires: row.get("expires")?,
            can_cancel: (authored || owned) && matches!(state.as_str(), "queued" | "received"),
            can_resolve: owned && state == "uncertain" && !resolved,
            state,
            detail: detail.to_owned(),
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Submission {
    pub post_id: String,
    pub deliveries: Vec<Job>,
}

pub(super) fn expire_queue(connection: &Connection, now: i64) -> Result<()> {
    connection.execute(
        "UPDATE deliveries SET state='expired', finished=?1, claimed=0
         WHERE state IN ('queued', 'received') AND expires<=?1",
        [now],
    )?;
    Ok(())
}

fn delete_old_previews(connection: &Connection, now: i64) -> Result<()> {
    connection.execute(
        "DELETE FROM previews WHERE created<=?1",
        [now - DRAFT_LIFETIME],
    )?;
    Ok(())
}

fn query_destinations(
    connection: &Connection,
    account: &str,
    recipient_ids: &[&str],
    printer_ids: &[&str],
    all: bool,
) -> Result<Vec<String>> {
    let mut destinations = Vec::new();
    if all {
        let mut statement = connection.prepare(
            "SELECT p.id FROM grants g JOIN receiving r ON r.account_id=g.recipient_id
             JOIN printers p ON p.id=r.printer_id AND p.owner_id=g.recipient_id
             WHERE g.account_id=?1 AND g.allowed=1 AND p.deleted IS NULL ORDER BY p.id",
        )?;
        destinations = statement
            .query_map([account], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if recipient_ids.contains(&account) {
            let own_printer = connection.query_row(
                "SELECT p.id FROM receiving r JOIN printers p ON p.id=r.printer_id AND p.owner_id=r.account_id WHERE r.account_id=?1 AND p.deleted IS NULL",
                [account], |row| row.get::<_, String>(0)
            ).optional()?.ok_or_else(|| ApiError::conflict("Choose a receiving printer in Settings to print for yourself."))?;
            destinations.push(own_printer);
        }
    } else {
        for &recipient in recipient_ids {
            let printer = connection.query_row(
                "SELECT p.id FROM receiving r JOIN printers p ON p.id=r.printer_id AND p.owner_id=r.account_id
                 WHERE r.account_id=?1 AND p.deleted IS NULL AND (r.account_id=?2 OR EXISTS(
                   SELECT 1 FROM grants g WHERE g.recipient_id=r.account_id AND g.account_id=?2 AND g.allowed=1))",
                params![recipient,account], |row| row.get::<_,String>(0)).optional()?
                .ok_or_else(|| ApiError::conflict("A selected person is not currently accepting posts. Refresh your connections."))?;
            destinations.push(printer);
        }
        // Explicit hardware selection is only for the owner's own test prints.
        for &printer in printer_ids {
            let owned: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM printers WHERE id=?1 AND owner_id=?2 AND deleted IS NULL)",
                params![printer,account], |row| row.get(0))?;
            if !owned {
                return Err(ApiError::conflict(
                    "Choose a person to send to, or one of your own printers to test.",
                ));
            }
            destinations.push(printer.to_owned());
        }
    }
    destinations.sort_unstable();
    destinations.dedup();
    Ok(destinations)
}

fn enforce_submission_capacity(
    connection: &Connection,
    account: &str,
    destinations: &[String],
    now: i64,
) -> Result<()> {
    let sent_recently: i64 = connection.query_row(
        "SELECT count(*) FROM posts WHERE author_id=?1 AND created>?2",
        params![account, now - 60],
        |row| row.get(0),
    )?;
    if sent_recently >= SUBMISSIONS_PER_MINUTE {
        return Err(ApiError::limited(
            "Too many posts were sent recently. Try again shortly.",
        ));
    }
    let mut count_queue = connection.prepare(
        "SELECT count(*) FROM deliveries WHERE printer_id=?1
         AND state IN ('queued', 'received', 'attempting')",
    )?;
    for printer in destinations {
        let pending: i64 = count_queue.query_row([printer], |row| row.get(0))?;
        if pending >= QUEUE_CAPACITY {
            return Err(ApiError::limited(
                "A printer’s queue is full. Try again later.",
            ));
        }
    }
    Ok(())
}

impl Store {
    pub fn cleanup(&self, now: i64) -> Result<()> {
        self.write(|tx| {
            expire_queue(tx, now)?;
            delete_old_previews(tx, now)?;
            tx.execute(
                "UPDATE posts SET raster=NULL WHERE raster IS NOT NULL AND created<=?1
                   AND NOT EXISTS(SELECT 1 FROM deliveries d WHERE d.post_id=posts.id
                                  AND d.state IN ('queued', 'received', 'attempting'))",
                [now - DELIVERY_LIFETIME],
            )?;
            purge_deleted_history(tx, now)
        })
    }

    pub fn create_preview(&self, account: &str, raster: Raster, now: i64) -> Result<String> {
        self.write_as(account, |tx| {
            delete_old_previews(tx, now)?;
            let drafts: i64 = tx.query_row(
                "SELECT count(*) FROM previews WHERE author_id=?1",
                [account],
                |row| row.get(0),
            )?;
            if drafts >= DRAFT_CAPACITY {
                return Err(ApiError::limited(
                    "Too many previews are waiting. Use an existing preview or try later.",
                ));
            }
            let id = Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO previews (id, author_id, created, height, sha256, raster)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![id, account, now, raster.height, raster.sha256, raster.bytes],
            )?;
            Ok(id)
        })
    }

    pub fn raster(&self, account: &str, id: &str, now: i64) -> Result<Option<Raster>> {
        self.connect()?
            .query_row(
                "SELECT height, raster, sha256 FROM previews
                 WHERE id=?1 AND author_id=?2 AND created>?3
                 UNION ALL
                 SELECT height, raster, sha256 FROM posts
                 WHERE id=?1 AND author_id=?2 AND created>?4 AND raster IS NOT NULL",
                params![id, account, now - DRAFT_LIFETIME, now - DELIVERY_LIFETIME],
                read_raster,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn submit(
        &self,
        account: &str,
        preview_id: &str,
        recipient_ids: &[String],
        printer_ids: &[String],
        all: bool,
        idempotency_key: &str,
        now: i64,
    ) -> Result<Submission> {
        if !(1..=128).contains(&idempotency_key.len())
            || !idempotency_key.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(invalid("A valid submission key is required."));
        }
        if all && (!printer_ids.is_empty() || recipient_ids.iter().any(|id| id != account)) {
            return Err(invalid("Choose all connections or selected recipients."));
        }
        let mut recipient_ids: Vec<_> = recipient_ids.iter().map(String::as_str).collect();
        recipient_ids.sort_unstable();
        recipient_ids.dedup();
        let mut printer_ids: Vec<_> = printer_ids.iter().map(String::as_str).collect();
        printer_ids.sort_unstable();
        printer_ids.dedup();
        let request = serde_json::to_vec(&(preview_id, all, &recipient_ids, &printer_ids))
            .map_err(|_| ApiError::internal())?;
        let request_digest = Sha256::digest(request);
        let legacy_digest = Sha256::digest(
            serde_json::to_vec(&(preview_id, all, &printer_ids))
                .map_err(|_| ApiError::internal())?,
        );
        self.write_as(account, |tx| {
            if let Some((original_digest, submission)) = tx
                .query_row(
                    "SELECT request_digest, submission FROM posts
                     WHERE author_id=?1 AND idempotency_key=?2",
                    params![account, idempotency_key],
                    |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?
            {
                if original_digest != request_digest.as_slice()
                    && !(recipient_ids.is_empty() && original_digest == legacy_digest.as_slice())
                {
                    return Err(ApiError::conflict(
                        "This submission key was already used for a different post or audience.",
                    ));
                }
                return serde_json::from_str(&submission).map_err(|_| ApiError::internal());
            }
            let preview_open: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM previews WHERE id=?1 AND author_id=?2 AND created>?3)",
                params![preview_id, account, now - DRAFT_LIFETIME],
                |row| row.get(0),
            )?;
            if !preview_open {
                return Err(ApiError::missing("Preview not found. Make a new preview."));
            }

            let destinations = query_destinations(tx, account, &recipient_ids, &printer_ids, all)?;
            if destinations.is_empty() {
                return Err(invalid(
                    "Choose someone who has a receiving printer, or test your own printer.",
                ));
            }
            expire_queue(tx, now)?;
            enforce_submission_capacity(tx, account, &destinations, now)?;
            tx.execute(
                "INSERT INTO posts (id, author_id, created, height, sha256, raster,
                                    idempotency_key, request_digest)
                 SELECT id, author_id, ?2, height, sha256, raster, ?3, ?4
                 FROM previews WHERE id=?1",
                params![preview_id, now, idempotency_key, request_digest.as_slice()],
            )?;
            tx.execute("DELETE FROM previews WHERE id=?1", [preview_id])?;
            let mut insert = tx.prepare(
                "INSERT INTO deliveries (id, post_id, printer_id, created, expires, state)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'queued')",
            )?;
            for printer in &destinations {
                insert.execute(params![
                    Uuid::new_v4().to_string(),
                    preview_id,
                    printer,
                    now,
                    now + DELIVERY_LIFETIME,
                ])?;
            }
            let mut select = tx.prepare("SELECT * FROM jobs WHERE post_id=?1 ORDER BY sequence")?;
            let deliveries = select
                .query_map([preview_id], |row| Job::read(row, account))?
                .collect::<rusqlite::Result<_>>()?;
            let submission = Submission {
                post_id: preview_id.to_owned(),
                deliveries,
            };
            tx.execute(
                "UPDATE posts SET submission=?2 WHERE id=?1",
                params![
                    preview_id,
                    serde_json::to_string(&submission).map_err(|_| ApiError::internal())?
                ],
            )?;
            Ok(submission)
        })
    }

    pub fn recent(&self, account: &str, now: i64) -> Result<Vec<Job>> {
        self.write_as(account, |tx| {
            expire_queue(tx, now)?;
            let mut problems = tx.prepare(
                "SELECT * FROM jobs WHERE owner_id=?1 AND state='uncertain' AND resolved=0
                 ORDER BY created DESC, sequence DESC",
            )?;
            let mut jobs = problems
                .query_map([account], |row| Job::read(row, account))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut recent = tx.prepare(
                "SELECT * FROM jobs
                 WHERE (author_id=?1 OR (owner_id=?1 AND state IN ('queued', 'received', 'attempting')))
                   AND NOT (owner_id=?1 AND state='uncertain' AND resolved=0)
                 ORDER BY (state='uncertain' AND resolved=0) DESC, created DESC, sequence DESC
                 LIMIT 50",
            )?;
            for job in recent.query_map([account], |row| Job::read(row, account))? {
                jobs.push(job?);
            }
            Ok(jobs)
        })
    }

    pub fn cancel(&self, account: &str, id: &str, now: i64) -> Result<bool> {
        self.write_as(account, |tx| {
            expire_queue(tx, now)?;
            tx.execute(
                "UPDATE deliveries SET state='cancelled', finished=?2, claimed=0
                 WHERE id=?1 AND state IN ('queued', 'received')
                   AND EXISTS(SELECT 1 FROM jobs WHERE id=?1 AND (author_id=?3 OR owner_id=?3))",
                params![id, now, account],
            )?;
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM jobs WHERE id=?1 AND state='cancelled'
                                 AND (author_id=?2 OR owner_id=?2))",
                params![id, account],
                |row| row.get(0),
            )
            .map_err(Into::into)
        })
    }

    pub fn resolve(&self, account: &str, id: &str) -> Result<Job> {
        self.write_as(account, |tx| {
            tx.execute(
                "UPDATE deliveries SET resolved=1 WHERE id=?1 AND state='uncertain'
                   AND EXISTS(SELECT 1 FROM jobs WHERE id=?1 AND owner_id=?2)",
                params![id, account],
            )?;
            tx.query_row(
                "SELECT * FROM jobs WHERE id=?1 AND owner_id=?2 AND state='uncertain'",
                params![id, account],
                |row| Job::read(row, account),
            )
            .optional()?
            .ok_or_else(|| ApiError::conflict("This post has no uncertain attempt to resolve."))
        })
    }
}
