use std::{path::PathBuf, time::Duration};

use axum::http::StatusCode;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::Serialize;
use uuid::Uuid;

use crate::{ApiError, Result, render::Raster};

mod account;
mod delivery;
mod firmware;
mod pairing;
mod policy;
mod posts;
mod setup;
mod social;

pub use delivery::{ReportOutcome, ReportState};
pub use firmware::{FirmwareStatus, StagedRelease};
pub use policy::PrinterPolicy;
pub use posts::{Job, Submission};
pub use setup::{CreatedReceiverSetup, ReceiverSetup};
pub use social::{
    CreatedInvitation, Grant, Invitation, InvitationView, Printer, Receiving, Recipient,
};

#[cfg(test)]
mod tests;

const SCHEMA_VERSION: i64 = 9;

#[derive(Clone)]
pub struct Store {
    path: PathBuf,
}

#[derive(Clone, Debug, Serialize)]
pub struct Account {
    pub id: String,
    pub name: String,
}

impl Store {
    pub fn open(path: PathBuf) -> Result<Self> {
        let store = Self { path };
        let mut connection = store.connect()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let version = match version {
            0 if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name NOT GLOB 'sqlite_*')",
                [],
                |row| row.get::<_, bool>(0),
            )? => {
                tx.execute_batch(include_str!("store/schema.sql"))?;
                4
            }
            3..=SCHEMA_VERSION => version,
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
        };
        for (target, migration) in [
            (4, include_str!("store/migrate_v4.sql")),
            (5, include_str!("store/migrate_v5.sql")),
            (6, include_str!("store/migrate_v6.sql")),
            (7, include_str!("store/migrate_v7.sql")),
            (8, include_str!("store/migrate_v8.sql")),
            (9, include_str!("store/migrate_v9.sql")),
        ] {
            if version < target {
                tx.execute_batch(migration)?;
            }
        }
        if version < SCHEMA_VERSION {
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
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
            .query_row("SELECT count(*) FROM accounts WHERE 0", [], |_| Ok(()))?;
        Ok(())
    }

    pub fn upsert_identity(&self, issuer: &str, subject: &str, name: &str) -> Result<Account> {
        let connection = self.connect()?;
        let read_account = |row: &Row<'_>| {
            Ok(Account {
                id: row.get(0)?,
                name: row.get(1)?,
            })
        };
        if let Some(account) = connection
            .query_row(
                "SELECT id, name FROM accounts
                 WHERE issuer=?1 AND subject=?2 AND name=?3 AND deleted IS NULL",
                params![issuer, subject, name],
                read_account,
            )
            .optional()?
        {
            return Ok(account);
        }
        let digest = account::identity_digest(issuer, subject);
        connection
            .query_row(
                "INSERT INTO accounts (id, issuer, subject, name)
                 SELECT ?1, ?2, ?3, ?4
                 WHERE NOT EXISTS(SELECT 1 FROM deleted_identities WHERE digest=?5)
                 ON CONFLICT (issuer, subject) DO UPDATE SET name=excluded.name
                 WHERE accounts.deleted IS NULL
                 RETURNING id, name",
                params![Uuid::new_v4().to_string(), issuer, subject, name, digest],
                read_account,
            )
            .optional()?
            .ok_or_else(account::deleted_account)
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
