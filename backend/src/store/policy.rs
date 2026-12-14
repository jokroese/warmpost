use std::collections::HashMap;

use chrono::{DateTime, Datelike, Timelike, Utc};
use chrono_tz::Tz;
use rusqlite::{Connection, OptionalExtension, Row, params, types::Type};
use serde::{Deserialize, Serialize};

use super::{Store, invalid, social::printer_missing};
use crate::{ApiError, Result};

const RATE_PERIOD: i64 = 24 * 3600;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PrintWindow {
    pub weekday: u8,
    pub start_minute: u16,
    pub end_minute: u16,
}

impl PrintWindow {
    fn includes(&self, weekday: u8, minute: u16) -> bool {
        let overnight = self.end_minute < self.start_minute;
        (self.weekday == weekday
            && minute >= self.start_minute
            && (overnight || minute < self.end_minute))
            || (overnight && (self.weekday + 1) % 7 == weekday && minute < self.end_minute)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PrinterPolicy {
    pub timezone: String,
    pub windows: Vec<PrintWindow>,
    pub paused: bool,
    pub per_sender_limit: Option<u32>,
    pub total_limit: Option<u32>,
}

impl PrinterPolicy {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        let windows: String = row.get("windows")?;
        let windows = serde_json::from_str(&windows).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                row.as_ref().column_index("windows").unwrap_or_default(),
                Type::Text,
                Box::new(error),
            )
        })?;
        Ok(Self {
            timezone: row.get("timezone")?,
            windows,
            paused: row.get("paused")?,
            per_sender_limit: row.get("per_sender_limit")?,
            total_limit: row.get("total_limit")?,
        })
    }

    fn validate(&self) -> Result<()> {
        if self.timezone.parse::<Tz>().is_err() {
            return Err(invalid("Choose a recognised time zone."));
        }
        if self.windows.len() > 64
            || self.windows.iter().any(|window| {
                window.weekday > 6
                    || window.start_minute >= 1440
                    || window.end_minute > 1440
                    || window.start_minute == window.end_minute
            })
        {
            return Err(invalid("Enter valid weekly printing times."));
        }
        if self.per_sender_limit == Some(0) || self.total_limit == Some(0) {
            return Err(invalid("Enter positive print limits or leave them unset."));
        }
        Ok(())
    }

    pub(super) fn allows_time(&self, now: i64) -> Result<bool> {
        if self.paused {
            return Ok(false);
        }
        if self.windows.is_empty() {
            return Ok(true);
        }
        let timezone: Tz = self.timezone.parse().map_err(|_| ApiError::internal())?;
        let instant = DateTime::<Utc>::from_timestamp(now, 0).ok_or_else(ApiError::internal)?;
        let local = instant.with_timezone(&timezone);
        let weekday = local.weekday().num_days_from_monday() as u8;
        let minute = (local.hour() * 60 + local.minute()) as u16;
        Ok(self
            .windows
            .iter()
            .any(|window| window.includes(weekday, minute)))
    }
}

pub(super) struct Admission {
    policy: PrinterPolicy,
    sender_usage: HashMap<String, i64>,
}

impl Admission {
    pub(super) fn read(connection: &Connection, printer: &str, now: i64) -> Result<Option<Self>> {
        let policy = connection
            .query_row(
                "SELECT p.* FROM printers p WHERE p.id=?1 AND p.deleted IS NULL AND p.enabled=1
                   AND NOT EXISTS(SELECT 1 FROM deliveries
                                  WHERE printer_id=p.id AND state='uncertain' AND resolved=0)",
                [printer],
                PrinterPolicy::read,
            )
            .optional()?;
        let Some(policy) = policy else {
            return Ok(None);
        };
        if !policy.allows_time(now)? {
            return Ok(None);
        }

        let mut admission = Self {
            policy,
            sender_usage: HashMap::new(),
        };
        if admission.policy.per_sender_limit.is_some() || admission.policy.total_limit.is_some() {
            let mut statement = connection.prepare(
                "SELECT p.author_id, count(*) FROM deliveries d JOIN posts p ON p.id=d.post_id
                 WHERE d.printer_id=?1 AND d.attempted_at>?2 GROUP BY p.author_id",
            )?;
            admission.sender_usage = statement
                .query_map(params![printer, now - RATE_PERIOD], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            if admission.policy.total_limit.is_some_and(|limit| {
                admission.sender_usage.values().sum::<i64>() >= i64::from(limit)
            }) {
                return Ok(None);
            }
        }
        Ok(Some(admission))
    }

    pub(super) fn allows_sender(&self, sender: &str) -> bool {
        self.policy.per_sender_limit.is_none_or(|limit| {
            self.sender_usage.get(sender).copied().unwrap_or_default() < i64::from(limit)
        })
    }
}

impl Store {
    pub fn printer_policy(&self, account: &str, printer: &str) -> Result<PrinterPolicy> {
        self.connect()?
            .query_row(
                "SELECT * FROM printers WHERE id=?1 AND owner_id=?2 AND deleted IS NULL",
                params![printer, account],
                PrinterPolicy::read,
            )
            .optional()?
            .ok_or_else(printer_missing)
    }

    pub fn update_printer_policy(
        &self,
        account: &str,
        printer: &str,
        policy: &PrinterPolicy,
    ) -> Result<PrinterPolicy> {
        policy.validate()?;
        let windows = serde_json::to_string(&policy.windows).map_err(|_| ApiError::internal())?;
        self.write_as(account, |tx| {
            tx.query_row(
                "UPDATE printers SET timezone=?3, windows=?4, paused=?5,
                    per_sender_limit=?6, total_limit=?7
                 WHERE id=?1 AND owner_id=?2 AND deleted IS NULL RETURNING *",
                params![
                    printer,
                    account,
                    policy.timezone,
                    windows,
                    policy.paused,
                    policy.per_sender_limit,
                    policy.total_limit
                ],
                PrinterPolicy::read,
            )
            .optional()?
            .ok_or_else(printer_missing)
        })
    }
}
