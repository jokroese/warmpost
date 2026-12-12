use std::{path::PathBuf, time::Duration};

use axum::http::StatusCode;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::Serialize;
use uuid::Uuid;

use crate::{ApiError, Result, render::Raster};

mod delivery;
mod policy;
mod posts;
mod social;

pub use delivery::{ReportOutcome, ReportState};
pub use policy::PrinterPolicy;
pub use posts::{Job, Submission};
pub use social::{CreatedInvitation, Grant, Invitation, InvitationView, Printer};

#[cfg(test)]
mod tests;

const SCHEMA_VERSION: i64 = 2;

#[derive(Clone)]
pub struct Store {
    path: PathBuf,
}

#[derive(Clone, Debug, Serialize)]
pub struct Account {
    pub id: String,
    pub name: String,
}

pub struct SessionAccount {
    pub account: Account,
    pub provider_token: String,
    pub checked_at: i64,
}

impl Store {
    pub fn open(path: PathBuf) -> Result<Self> {
        let store = Self { path };
        let mut connection = store.connect()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        match version {
            0 if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name NOT GLOB 'sqlite_*')",
                [],
                |row| row.get::<_, bool>(0),
            )? => {
                tx.execute_batch(include_str!("store/schema.sql"))?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            SCHEMA_VERSION => (),
            0..SCHEMA_VERSION => {
                return Err(ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Warmpost accounts require a fresh database. Configure a new database path and keep the previous file.",
                ));
            }
            _ => {
                return Err(ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "This database needs a newer version of Warmpost.",
                ));
            }
        }
        tx.commit()?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        Ok(store)
    }

    fn connect(&self) -> Result<Connection> {
        let connection = Connection::open(&self.path)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.pragma_update(None, "synchronous", "FULL")?;
        connection.pragma_update(None, "foreign_keys", true)?;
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

    pub fn upsert_identity(&self, issuer: &str, subject: &str, name: &str) -> Result<Account> {
        self.connect()?
            .query_row(
                "INSERT INTO accounts (id, issuer, subject, name) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (issuer, subject) DO UPDATE SET name=excluded.name
                 RETURNING id, name",
                params![Uuid::new_v4().to_string(), issuer, subject, name],
                |row| {
                    Ok(Account {
                        id: row.get(0)?,
                        name: row.get(1)?,
                    })
                },
            )
            .map_err(Into::into)
    }

    pub fn create_session(
        &self,
        key: &[u8; 32],
        account_id: &str,
        expires: i64,
        provider_token: &str,
        now: i64,
    ) -> Result<()> {
        self.connect()?.execute(
            "INSERT INTO sessions (id, account_id, expires, provider_token, checked_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![key, account_id, expires, provider_token, now],
        )?;
        Ok(())
    }

    pub fn session_account(&self, key: &[u8; 32], now: i64) -> Result<Option<SessionAccount>> {
        self.connect()?
            .query_row(
                "SELECT a.id, a.name, s.provider_token, s.checked_at
                 FROM sessions s JOIN accounts a ON a.id=s.account_id
                 WHERE s.id=?1 AND s.expires>?2",
                params![key, now],
                |row| {
                    Ok(SessionAccount {
                        account: Account {
                            id: row.get(0)?,
                            name: row.get(1)?,
                        },
                        provider_token: row.get(2)?,
                        checked_at: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn touch_session(&self, key: &[u8; 32], now: i64) -> Result<()> {
        self.connect()?.execute(
            "UPDATE sessions SET checked_at=max(checked_at,?2) WHERE id=?1",
            params![key, now],
        )?;
        Ok(())
    }

    pub fn delete_session(&self, key: &[u8; 32]) -> Result<()> {
        self.connect()?
            .execute("DELETE FROM sessions WHERE id=?1", [key])?;
        Ok(())
    }
}

fn read_raster(row: &Row<'_>) -> rusqlite::Result<Raster> {
    Ok(Raster {
        height: row.get("height")?,
        bytes: row.get("raster")?,
        sha256: row.get("sha256")?,
    })
}

fn invalid(detail: &'static str) -> ApiError {
    ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, detail)
}
