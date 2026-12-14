use rusqlite::{
    OptionalExtension, Row, params,
    types::{FromSql, FromSqlError, FromSqlResult, ValueRef},
};
use serde::{Deserialize, Serialize};

use super::{Store, delivery::DevicePrinter};
use crate::{ApiError, Result};

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FirmwareOutcome {
    Succeeded,
    Rejected,
    FailedTrial,
    Interrupted,
}

impl FirmwareOutcome {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Rejected => "rejected",
            Self::FailedTrial => "failed_trial",
            Self::Interrupted => "interrupted",
        }
    }
}

impl FromSql for FirmwareOutcome {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value.as_str()? {
            "succeeded" => Ok(Self::Succeeded),
            "rejected" => Ok(Self::Rejected),
            "failed_trial" => Ok(Self::FailedTrial),
            "interrupted" => Ok(Self::Interrupted),
            _ => Err(FromSqlError::InvalidType),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirmwareStatus {
    pub installed_version: String,
    pub attempted_sequence: Option<u32>,
    pub attempted_version: Option<String>,
    pub outcome: Option<FirmwareOutcome>,
    #[serde(default)]
    pub watchdog_event_id: Option<String>,
    #[serde(default)]
    pub last_reset_reason: Option<String>,
    #[serde(default)]
    pub last_progress_stage: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ReportedFirmware {
    #[serde(flatten)]
    status: FirmwareStatus,
    reported_at: i64,
    watchdog_reset_count: u32,
    last_watchdog_reported_at: Option<i64>,
}

impl ReportedFirmware {
    pub(super) fn read(row: &Row<'_>) -> rusqlite::Result<Option<Self>> {
        let Some(reported_at) = row.get("firmware_reported_at")? else {
            return Ok(None);
        };
        Ok(Some(Self {
            status: FirmwareStatus {
                installed_version: row.get("firmware_installed_version")?,
                attempted_sequence: row.get("firmware_attempted_sequence")?,
                attempted_version: row.get("firmware_attempted_version")?,
                outcome: row.get("firmware_outcome")?,
                watchdog_event_id: row.get("watchdog_event_id")?,
                last_reset_reason: row.get("watchdog_reset_reason")?,
                last_progress_stage: row.get("watchdog_progress_stage")?,
            },
            reported_at,
            watchdog_reset_count: row.get("watchdog_reset_count")?,
            last_watchdog_reported_at: row.get("watchdog_reported_at")?,
        }))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct StagedRelease {
    pub sequence: u32,
    pub digest: String,
    pub image_size: u32,
    pub envelope: Vec<u8>,
}

impl StagedRelease {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            sequence: row.get("sequence")?,
            digest: row.get("digest")?,
            image_size: row.get("image_size")?,
            envelope: row.get("envelope")?,
        })
    }
}

impl Store {
    pub fn record_firmware(
        &self,
        device: &DevicePrinter,
        status: FirmwareStatus,
        now: i64,
    ) -> Result<()> {
        self.write(|tx| {
            device.verify(tx)?;
            tx.execute(
                "UPDATE printers SET firmware_installed_version=?2, firmware_attempted_sequence=?3,
                 firmware_attempted_version=?4, firmware_outcome=?5, firmware_reported_at=?6,
                 watchdog_reset_count=watchdog_reset_count + CASE
                    WHEN ?7 IS NOT NULL AND watchdog_event_id IS NOT ?7 THEN 1 ELSE 0 END,
                 watchdog_event_id=coalesce(?7, watchdog_event_id),
                 watchdog_reset_reason=CASE
                    WHEN ?7 IS NOT NULL AND watchdog_event_id IS NOT ?7 THEN ?8
                    ELSE watchdog_reset_reason END,
                 watchdog_progress_stage=CASE
                    WHEN ?7 IS NOT NULL AND watchdog_event_id IS NOT ?7 THEN ?9
                    ELSE watchdog_progress_stage END,
                 watchdog_reported_at=CASE
                    WHEN ?7 IS NOT NULL AND watchdog_event_id IS NOT ?7 THEN ?6
                    ELSE watchdog_reported_at END
                 WHERE id=?1",
                params![
                    device.id,
                    status.installed_version,
                    status.attempted_sequence,
                    status.attempted_version,
                    status.outcome.as_ref().map(FirmwareOutcome::as_str),
                    now,
                    status.watchdog_event_id,
                    status.last_reset_reason,
                    status.last_progress_stage,
                ],
            )?;
            Ok(())
        })
    }

    pub fn stage_firmware(
        &self,
        release: &StagedRelease,
        persist_image: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.write(|tx| {
            let existing = tx
                .query_row(
                    "SELECT * FROM firmware_releases WHERE sequence=?1",
                    [release.sequence],
                    StagedRelease::read,
                )
                .optional()?;
            if let Some(existing) = existing {
                if existing != *release {
                    return Err(ApiError::conflict(
                        "A different firmware release already uses this sequence.",
                    ));
                }
                return persist_image();
            }
            persist_image()?;
            tx.execute(
                "INSERT INTO firmware_releases (sequence, digest, image_size, envelope)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    release.sequence,
                    release.digest,
                    release.image_size,
                    release.envelope,
                ],
            )?;
            Ok(())
        })
    }

    pub fn activate_firmware(
        &self,
        sequence: u32,
        verify_image: impl FnOnce(&StagedRelease) -> Result<()>,
    ) -> Result<()> {
        self.write(|tx| {
            let (last, active): (Option<u32>, bool) = tx.query_row(
                "SELECT last_activated_sequence, active FROM firmware_offer WHERE id=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if last.is_some_and(|last| sequence < last || (sequence == last && !active)) {
                return Err(ApiError::conflict(
                    "Publish a firmware release with a higher sequence.",
                ));
            }
            let release = tx
                .query_row(
                    "SELECT * FROM firmware_releases WHERE sequence=?1",
                    [sequence],
                    StagedRelease::read,
                )
                .optional()?
                .ok_or_else(|| ApiError::missing("This firmware release has not been staged."))?;
            verify_image(&release)?;
            if last != Some(sequence) {
                tx.execute(
                    "UPDATE firmware_offer SET last_activated_sequence=?1, active=1 WHERE id=1",
                    [sequence],
                )?;
            }
            Ok(())
        })
    }

    pub fn withdraw_firmware(&self) -> Result<()> {
        self.write(|tx| {
            tx.execute("UPDATE firmware_offer SET active=0 WHERE id=1", [])?;
            Ok(())
        })
    }

    pub fn active_firmware(&self) -> Result<Option<StagedRelease>> {
        self.connect()?
            .query_row(
                "SELECT r.* FROM firmware_offer o
                 JOIN firmware_releases r ON r.sequence=o.last_activated_sequence
                 WHERE o.id=1 AND o.active=1",
                [],
                StagedRelease::read,
            )
            .optional()
            .map_err(Into::into)
    }
}
