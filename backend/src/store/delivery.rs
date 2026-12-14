use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Store, policy::Admission, posts::expire_queue, read_raster, social::can_send};
use crate::{ApiError, Result, render::Raster};

pub struct DevicePrinter {
    pub id: String,
    token_digest: [u8; 32],
}

impl DevicePrinter {
    pub(super) fn verify(&self, connection: &Connection) -> Result<()> {
        let valid: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM printers
                           WHERE id=?1 AND token_digest=?2 AND deleted IS NULL)",
            params![self.id, self.token_digest],
            |row| row.get(0),
        )?;
        if !valid {
            return Err(device_unauthorised());
        }
        Ok(())
    }
}

pub struct Delivery {
    pub id: String,
    pub state: String,
    pub expires: i64,
    pub raster: Raster,
}

#[derive(Debug, Serialize)]
pub struct DeliveryStatus {
    pub state: String,
    pub attempted: bool,
    pub claimed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportOutcome {
    Accepted,
    Authorised,
    Deferred,
    Cancelled,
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

struct CurrentReport {
    status: DeliveryStatus,
    author_id: String,
    received: bool,
}

fn read_delivery(row: &Row<'_>) -> rusqlite::Result<Delivery> {
    Ok(Delivery {
        id: row.get("id")?,
        state: row.get("state")?,
        expires: row.get("expires")?,
        raster: read_raster(row)?,
    })
}

fn device_unauthorised() -> ApiError {
    ApiError::unauthorised("Device authentication required.")
}

fn current_report(
    connection: &Connection,
    printer: &str,
    id: &str,
    digest: &str,
) -> Result<CurrentReport> {
    let (current, stored_digest, author_deleted) = connection
        .query_row(
            "SELECT d.state, d.claimed, d.received, d.attempted_at IS NOT NULL AS attempted,
                    p.author_id, p.sha256, a.deleted IS NOT NULL AS author_deleted
             FROM deliveries d JOIN posts p ON p.id=d.post_id
             JOIN accounts a ON a.id=p.author_id
             WHERE d.printer_id=?1 AND d.id=?2",
            params![printer, id],
            |row| {
                Ok((
                    CurrentReport {
                        status: DeliveryStatus {
                            state: row.get("state")?,
                            attempted: row.get("attempted")?,
                            claimed: row.get("claimed")?,
                        },
                        received: row.get("received")?,
                        author_id: row.get("author_id")?,
                    },
                    row.get::<_, String>("sha256")?,
                    row.get::<_, bool>("author_deleted")?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| ApiError::missing("Delivery not found."))?;
    // A deleted author's fingerprint is erased. The authenticated receiver
    // can still reconcile its journal against the terminal delivery state.
    if !author_deleted && stored_digest != digest {
        return Err(ApiError::conflict(
            "The raster digest does not match this delivery.",
        ));
    }
    Ok(current)
}

fn load_delivery(connection: &Connection, id: &str) -> Result<Delivery> {
    connection
        .query_row(
            "SELECT d.id, d.state, d.expires, p.height, p.raster, p.sha256
             FROM deliveries d JOIN posts p ON p.id=d.post_id WHERE d.id=?1",
            [id],
            read_delivery,
        )
        .map_err(Into::into)
}

fn release_claim(connection: &Connection, id: &str) -> Result<()> {
    connection.execute(
        "UPDATE deliveries SET state='queued', claimed=0 WHERE id=?1",
        [id],
    )?;
    Ok(())
}

fn cancel_unpermitted(connection: &Connection, id: &str, now: i64) -> Result<()> {
    connection.execute(
        "UPDATE deliveries SET state='cancelled', claimed=0, finished=?2 WHERE id=?1",
        params![id, now],
    )?;
    Ok(())
}

impl Store {
    pub fn device_printer(&self, token: &str, now: i64) -> Result<DevicePrinter> {
        let token_digest: [u8; 32] = Sha256::digest(token).into();
        let id = self
            .connect()?
            .query_row(
                "UPDATE printers SET last_contact=max(coalesce(last_contact,?2),?2)
                 WHERE token_digest=?1 AND deleted IS NULL RETURNING id",
                params![token_digest, now],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(device_unauthorised)?;
        Ok(DevicePrinter { id, token_digest })
    }

    pub fn claim(&self, device: &DevicePrinter, now: i64) -> Result<Option<Delivery>> {
        self.write(|tx| {
            device.verify(tx)?;
            expire_queue(tx, now)?;
            let existing = tx
                .query_row(
                    "SELECT d.id, d.state, p.author_id
                     FROM deliveries d JOIN posts p ON p.id=d.post_id
                     WHERE d.printer_id=?1 AND d.claimed=1
                       AND d.state IN ('queued', 'received', 'attempting')",
                    [&device.id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()?;
            let admission = Admission::read(tx, &device.id, now)?;
            if let Some((id, state, author)) = existing {
                if state == "attempting" {
                    return load_delivery(tx, &id).map(Some);
                }
                if !can_send(tx, &author, &device.id)? {
                    cancel_unpermitted(tx, &id, now)?;
                } else if admission
                    .as_ref()
                    .is_some_and(|gate| gate.allows_sender(&author))
                {
                    return load_delivery(tx, &id).map(Some);
                } else {
                    release_claim(tx, &id)?;
                }
            }
            let Some(admission) = admission else {
                return Ok(None);
            };

            // Visit queue entries in submission order and consider the first one from each author.
            // Later entries from an ineligible author have the same permission and rate limit.
            let mut statement = tx.prepare(
                "SELECT d.id, p.author_id
                 FROM deliveries d JOIN posts p ON p.id=d.post_id
                 JOIN printers printer ON printer.id=d.printer_id
                 WHERE d.printer_id=?1 AND d.state='queued'
                   AND (p.author_id=printer.owner_id OR EXISTS(
                       SELECT 1 FROM grants g WHERE g.recipient_id=printer.owner_id
                         AND g.account_id=p.author_id AND g.allowed=1
                   ))
                 ORDER BY d.rowid",
            )?;
            let candidates = statement.query_map([&device.id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for candidate in candidates {
                let (id, author) = candidate?;
                if admission.allows_sender(&author) {
                    tx.execute("UPDATE deliveries SET claimed=1 WHERE id=?1", [&id])?;
                    return load_delivery(tx, &id).map(Some);
                }
            }
            Ok(None)
        })
    }

    /// Return whether a claim would currently return a delivery, without changing queue state.
    pub fn has_claimable_delivery(&self, device: &DevicePrinter, now: i64) -> Result<bool> {
        let connection = self.connect()?;
        device.verify(&connection)?;

        // An authorised attempt must always be reconciled, even when the current policy would
        // prevent starting a new print. `claim` returns this record before checking admission.
        let attempting: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM deliveries
                           WHERE printer_id=?1 AND claimed=1 AND state='attempting')",
            [&device.id],
            |row| row.get(0),
        )?;
        if attempting {
            return Ok(true);
        }

        let Some(admission) = Admission::read(&connection, &device.id, now)? else {
            return Ok(false);
        };

        // A claimed, received delivery is returned by `claim` when its sender remains permitted
        // and policy admission still allows that sender.
        let mut received = connection.prepare(
            "SELECT p.author_id FROM deliveries d JOIN posts p ON p.id=d.post_id
             WHERE d.printer_id=?1 AND d.claimed=1 AND d.state='received' AND d.expires>?2",
        )?;
        for author in received.query_map(params![device.id, now], |row| row.get::<_, String>(0))? {
            let author = author?;
            if can_send(&connection, &author, &device.id)? && admission.allows_sender(&author) {
                return Ok(true);
            }
        }

        // Match the candidate ordering and permission filter in `claim`; policy limits are
        // evaluated by the same Admission snapshot above. Expired queue entries are ignored just
        // as they would be after `claim` runs its expiry update.
        let mut candidates = connection.prepare(
            "SELECT d.id, p.author_id FROM deliveries d
             JOIN posts p ON p.id=d.post_id
             JOIN printers printer ON printer.id=d.printer_id
             WHERE d.printer_id=?1 AND d.state='queued' AND d.expires>?2
               AND (p.author_id=printer.owner_id OR EXISTS(
                   SELECT 1 FROM grants g WHERE g.recipient_id=printer.owner_id
                     AND g.account_id=p.author_id AND g.allowed=1
               ))
             ORDER BY d.rowid",
        )?;
        for candidate in candidates.query_map(params![device.id, now], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })? {
            let (_, author) = candidate?;
            if can_send(&connection, &author, &device.id)? && admission.allows_sender(&author) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn delivery_state(
        &self,
        device: &DevicePrinter,
        id: &str,
        digest: &str,
        now: i64,
    ) -> Result<DeliveryStatus> {
        self.write(|tx| {
            device.verify(tx)?;
            expire_queue(tx, now)?;
            Ok(current_report(tx, &device.id, id, digest)?.status)
        })
    }

    pub fn report_live(
        &self,
        device: &DevicePrinter,
        id: &str,
        digest: &str,
        report: ReportState,
    ) -> Result<ReportOutcome> {
        self.report_with_clock(device, id, digest, report, crate::now)
    }

    #[cfg(test)]
    pub fn report(
        &self,
        device: &DevicePrinter,
        id: &str,
        digest: &str,
        report: ReportState,
        now: i64,
    ) -> Result<ReportOutcome> {
        self.report_with_clock(device, id, digest, report, || now)
    }

    pub(super) fn report_with_clock(
        &self,
        device: &DevicePrinter,
        id: &str,
        digest: &str,
        report: ReportState,
        clock: impl FnOnce() -> i64,
    ) -> Result<ReportOutcome> {
        self.write(|tx| {
            device.verify(tx)?;
            let now = clock();
            expire_queue(tx, now)?;
            let current = current_report(tx, &device.id, id, digest)?;
            let state = current.status.state.as_str();
            if state == report.as_str()
                || matches!(report, ReportState::Received)
                    && current.received
                    && current.status.attempted
                || matches!(report, ReportState::Attempting) && current.status.attempted
            {
                return Ok(ReportOutcome::Accepted);
            }
            if matches!(state, "cancelled" | "expired" | "failed") {
                return Ok(ReportOutcome::Cancelled);
            }
            if state == "queued" && !current.status.claimed {
                return Ok(ReportOutcome::Deferred);
            }

            let valid = match report {
                ReportState::Received => state == "queued",
                ReportState::Attempting => {
                    if state != "received" {
                        return Err(ApiError::conflict(
                            "The receiver must report receipt before attempting a print.",
                        ));
                    }
                    if !can_send(tx, &current.author_id, &device.id)? {
                        cancel_unpermitted(tx, id, now)?;
                        return Ok(ReportOutcome::Cancelled);
                    }
                    if !Admission::read(tx, &device.id, now)?
                        .is_some_and(|gate| gate.allows_sender(&current.author_id))
                    {
                        release_claim(tx, id)?;
                        return Ok(ReportOutcome::Deferred);
                    }
                    true
                }
                ReportState::Sent | ReportState::Uncertain => state == "attempting",
                ReportState::Failed => matches!(state, "queued" | "received"),
                ReportState::Expired => false,
            };
            if !valid {
                return Err(ApiError::conflict(
                    "The delivery cannot accept that report in its current state.",
                ));
            }
            tx.execute(
                "UPDATE deliveries SET state=?2, finished=?3, claimed=(claimed AND NOT ?4),
                    received=(received OR ?5), attempted_at=coalesce(attempted_at, ?6)
                 WHERE id=?1",
                params![
                    id,
                    report.as_str(),
                    report.terminal().then_some(now),
                    report.terminal(),
                    matches!(report, ReportState::Received),
                    matches!(report, ReportState::Attempting).then_some(now),
                ],
            )?;
            if matches!(report, ReportState::Attempting) {
                return Ok(ReportOutcome::Authorised);
            }
            Ok(ReportOutcome::Accepted)
        })
    }
}
