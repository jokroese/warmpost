use std::{path::PathBuf, time::Duration};

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{ApiError, Result, render::Raster};

pub const DELIVERY_LIFETIME: i64 = 24 * 3600;
const DRAFT_LIFETIME: i64 = 24 * 3600;
const CONTENT_RETENTION: i64 = 7 * 24 * 3600;
const QUEUE_CAPACITY: i64 = 20;
const DRAFT_CAPACITY: i64 = 120;

#[derive(Clone)]
pub struct Store {
    path: PathBuf,
}

#[derive(Serialize, Debug)]
pub struct Job {
    pub id: String,
    pub created: i64,
    pub state: String,
    pub detail: &'static str,
    pub can_cancel: bool,
    pub can_resolve: bool,
}

impl Job {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        let state: String = row.get("state")?;
        let claimed: bool = row.get("claimed")?;
        let resolved: bool = row.get("resolved")?;
        let detail = match state.as_str() {
            "queued" if claimed => "The receiver has claimed this post.",
            "sent" => "The printer protocol completed.",
            "failed" => "The receiver stopped before starting a print attempt.",
            "uncertain" if resolved => "The uncertain attempt has been resolved.",
            "uncertain" => "Check the paper before resolving this attempt.",
            "expired" => "The post expired before printing.",
            _ => "",
        };
        Ok(Self {
            id: row.get("id")?,
            created: row.get("created")?,
            can_cancel: state == "queued" && !claimed,
            can_resolve: state == "uncertain" && !resolved,
            state,
            detail,
        })
    }
}

pub struct Delivery {
    pub id: String,
    pub state: String,
    pub expires: i64,
    pub raster: Raster,
}

#[derive(Deserialize, Debug, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum ReportState {
    Received,
    Attempting,
    Sent,
    Failed,
    Uncertain,
    Expired,
}

impl ReportState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Received => "received",
            Self::Attempting => "attempting",
            Self::Sent => "sent",
            Self::Failed => "failed",
            Self::Uncertain => "uncertain",
            Self::Expired => "expired",
        }
    }

    fn terminal(self) -> bool {
        !matches!(self, Self::Received | Self::Attempting)
    }
}

impl Store {
    pub fn open(path: PathBuf) -> Result<Self> {
        let store = Self { path };
        let connection = store.connect()?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS deliveries (
                id TEXT PRIMARY KEY,
                created INTEGER NOT NULL,
                state TEXT NOT NULL CHECK (state IN (
                    'draft', 'queued', 'received', 'attempting', 'sent', 'failed',
                    'uncertain', 'expired', 'cancelled'
                )),
                claimed INTEGER NOT NULL DEFAULT 0 CHECK (claimed IN (0, 1)),
                resolved INTEGER NOT NULL DEFAULT 0 CHECK (resolved IN (0, 1)),
                received INTEGER NOT NULL DEFAULT 0 CHECK (received IN (0, 1)),
                attempted INTEGER NOT NULL DEFAULT 0 CHECK (attempted IN (0, 1)),
                expires INTEGER,
                finished INTEGER,
                height INTEGER NOT NULL,
                sha256 TEXT NOT NULL,
                raster BLOB
            );
            CREATE UNIQUE INDEX IF NOT EXISTS one_claimed_delivery ON deliveries(claimed)
                WHERE claimed = 1 AND state IN ('queued', 'received', 'attempting');
            CREATE INDEX IF NOT EXISTS delivery_queue ON deliveries(state, created);
            CREATE INDEX IF NOT EXISTS delivery_cleanup ON deliveries(finished)
                WHERE raster IS NOT NULL;
            CREATE TABLE IF NOT EXISTS sessions (
                id BLOB PRIMARY KEY,
                expires INTEGER NOT NULL
            );",
        )?;
        Ok(store)
    }

    fn connect(&self) -> Result<Connection> {
        let connection = Connection::open(&self.path)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.pragma_update(None, "synchronous", "FULL")?;
        Ok(connection)
    }

    fn write<T>(&self, task: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut connection = self.connect()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = task(&transaction)?;
        transaction.commit()?;
        Ok(result)
    }

    pub fn ready(&self) -> Result<()> {
        self.connect()?
            .query_row("SELECT count(*) FROM sessions WHERE 0", [], |_| Ok(()))?;
        Ok(())
    }

    pub fn create_session(&self, key: &[u8; 32], expires: i64) -> Result<()> {
        self.connect()?.execute(
            "INSERT INTO sessions VALUES (?1, ?2)",
            params![key, expires],
        )?;
        Ok(())
    }

    pub fn has_session(&self, key: &[u8; 32], now: i64) -> Result<bool> {
        self.connect()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND expires>?2)",
                params![key, now],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    pub fn delete_session(&self, key: &[u8; 32]) -> Result<()> {
        self.connect()?
            .execute("DELETE FROM sessions WHERE id=?1", params![key])?;
        Ok(())
    }

    fn expire_queue(connection: &Connection, now: i64) -> Result<()> {
        connection.execute(
            "UPDATE deliveries SET state='expired', finished=?1
             WHERE state='queued' AND claimed=0 AND expires<=?1",
            [now],
        )?;
        Ok(())
    }

    pub fn cleanup(&self, now: i64) -> Result<()> {
        self.write(|tx| {
            Self::expire_queue(tx, now)?;
            tx.execute(
                "DELETE FROM deliveries WHERE state='draft' AND created<=?1",
                [now - DRAFT_LIFETIME],
            )?;
            tx.execute(
                "UPDATE deliveries SET raster=NULL WHERE raster IS NOT NULL AND finished<=?1",
                [now - CONTENT_RETENTION],
            )?;
            tx.execute("DELETE FROM sessions WHERE expires<=?1", [now])?;
            // Keep submitted IDs, digests and outcomes for idempotent retries after content expiry.
            Ok(())
        })
    }

    pub fn create_preview(&self, raster: Raster, now: i64) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        self.write(|tx| {
            tx.execute(
                "DELETE FROM deliveries WHERE state='draft' AND created<=?1",
                [now - DRAFT_LIFETIME],
            )?;
            let drafts: i64 = tx.query_row(
                "SELECT count(*) FROM deliveries WHERE state='draft'",
                [],
                |row| row.get(0),
            )?;
            if drafts >= DRAFT_CAPACITY {
                return Err(ApiError::limited(
                    "Too many previews are waiting. Use an existing preview or try later.",
                ));
            }
            tx.execute(
                "INSERT INTO deliveries(id, created, state, height, sha256, raster)
                 VALUES (?1, ?2, 'draft', ?3, ?4, ?5)",
                params![id, now, raster.height, raster.sha256, raster.bytes],
            )?;
            Ok(id)
        })
    }

    pub fn raster(&self, id: &str, now: i64) -> Result<Option<Raster>> {
        self.connect()?
            .query_row(
                "SELECT height, raster, sha256 FROM deliveries
             WHERE id=?1 AND raster IS NOT NULL
               AND (state!='draft' OR created>?2)
               AND (finished IS NULL OR finished>?3)",
                params![id, now - DRAFT_LIFETIME, now - CONTENT_RETENTION],
                read_raster,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn submit(&self, id: &str, now: i64) -> Result<Job> {
        self.write(|tx| {
            Self::expire_queue(tx, now)?;
            let existing = tx.query_row(
                "SELECT * FROM deliveries WHERE id=?1 AND (state!='draft' OR created>?2)",
                params![id, now - DRAFT_LIFETIME],
                Job::read,
            ).optional()?.ok_or_else(|| ApiError::missing("Preview not found. Make a new preview."))?;
            if existing.state != "draft" {
                return Ok(existing);
            }
            let queued: i64 = tx.query_row(
                "SELECT count(*) FROM deliveries WHERE state IN ('queued', 'received', 'attempting')",
                [], |row| row.get(0),
            )?;
            if queued >= QUEUE_CAPACITY {
                return Err(ApiError::limited("The queue is full. Please wait before sending another post."));
            }
            tx.execute(
                "UPDATE deliveries SET state='queued', created=?2, expires=?3 WHERE id=?1",
                params![id, now, now + DELIVERY_LIFETIME],
            )?;
            tx.query_row("SELECT * FROM deliveries WHERE id=?1", [id], Job::read).map_err(Into::into)
        })
    }

    pub fn recent(&self, now: i64) -> Result<Vec<Job>> {
        self.write(|tx| {
            Self::expire_queue(tx, now)?;
            let mut statement = tx.prepare(
                "SELECT * FROM deliveries WHERE state!='draft'
                 ORDER BY (state='uncertain' AND resolved=0) DESC, created DESC, rowid DESC LIMIT 10",
            )?;
            let jobs = statement.query_map([], Job::read)?.collect::<rusqlite::Result<_>>()?;
            Ok(jobs)
        })
    }

    pub fn cancel(&self, id: &str, now: i64) -> Result<bool> {
        self.write(|tx| {
            Self::expire_queue(tx, now)?;
            tx.execute(
                "UPDATE deliveries SET state='cancelled', finished=?2
                 WHERE id=?1 AND state='queued' AND claimed=0",
                params![id, now],
            )?;
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM deliveries WHERE id=?1 AND state='cancelled')",
                [id],
                |row| row.get(0),
            )
            .map_err(Into::into)
        })
    }

    pub fn resolve(&self, id: &str) -> Result<Job> {
        self.write(|tx| {
            tx.execute(
                "UPDATE deliveries SET resolved=1 WHERE id=?1 AND state='uncertain'",
                [id],
            )?;
            tx.query_row(
                "SELECT * FROM deliveries WHERE id=?1 AND state='uncertain'",
                [id],
                Job::read,
            )
            .optional()?
            .ok_or_else(|| ApiError::conflict("This post has no uncertain attempt to resolve."))
        })
    }

    pub fn claim(&self, now: i64) -> Result<Option<Delivery>> {
        self.write(|tx| {
            Self::expire_queue(tx, now)?;
            let existing = tx
                .query_row(
                    "SELECT * FROM deliveries
                 WHERE claimed=1 AND state IN ('queued', 'received', 'attempting')",
                    [],
                    read_delivery,
                )
                .optional()?;
            if existing.is_some() {
                return Ok(existing);
            }
            let paused: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM deliveries WHERE state='uncertain' AND resolved=0)",
                [],
                |row| row.get(0),
            )?;
            if paused {
                return Ok(None);
            }
            let next = tx
                .query_row(
                    "SELECT * FROM deliveries WHERE state='queued' ORDER BY created, rowid LIMIT 1",
                    [],
                    read_delivery,
                )
                .optional()?;
            if let Some(delivery) = &next {
                tx.execute(
                    "UPDATE deliveries SET claimed=1 WHERE id=?1",
                    params![delivery.id],
                )?;
            }
            Ok(next)
        })
    }

    pub fn report(&self, id: &str, digest: &str, report: ReportState, now: i64) -> Result<()> {
        self.write(|tx| {
            let (state, sha256, expires, received, attempted) = tx
                .query_row(
                    "SELECT state, sha256, expires, received, attempted
                 FROM deliveries WHERE id=?1 AND claimed=1",
                    [id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, bool>(3)?,
                            row.get::<_, bool>(4)?,
                        ))
                    },
                )
                .optional()?
                .ok_or_else(|| ApiError::missing("Delivery not found."))?;
            if digest != sha256 {
                return Err(ApiError::conflict(
                    "The raster digest does not match this delivery.",
                ));
            }
            if state == report.as_str()
                || matches!(report, ReportState::Received) && received
                || matches!(report, ReportState::Attempting) && attempted
            {
                return Ok(());
            }
            let valid = match report {
                ReportState::Received => state == "queued",
                ReportState::Attempting => state == "received" && now < expires,
                ReportState::Sent => state == "attempting",
                ReportState::Failed => matches!(state.as_str(), "queued" | "received"),
                ReportState::Uncertain => matches!(state.as_str(), "received" | "attempting"),
                ReportState::Expired => {
                    matches!(state.as_str(), "queued" | "received") && now >= expires
                }
            };
            if !valid {
                return Err(ApiError::conflict(
                    "The delivery cannot accept that report in its current state.",
                ));
            }
            tx.execute(
                "UPDATE deliveries SET state=?2, finished=?3,
                    received=(received OR ?4), attempted=(attempted OR ?5) WHERE id=?1",
                params![
                    id,
                    report.as_str(),
                    report.terminal().then_some(now),
                    matches!(report, ReportState::Received),
                    matches!(report, ReportState::Attempting),
                ],
            )?;
            Ok(())
        })
    }
}

fn read_raster(row: &Row<'_>) -> rusqlite::Result<Raster> {
    Ok(Raster {
        height: row.get("height")?,
        bytes: row.get("raster")?,
        sha256: row.get("sha256")?,
    })
}

fn read_delivery(row: &Row<'_>) -> rusqlite::Result<Delivery> {
    Ok(Delivery {
        id: row.get("id")?,
        state: row.get("state")?,
        expires: row.get("expires")?,
        raster: read_raster(row)?,
    })
}
