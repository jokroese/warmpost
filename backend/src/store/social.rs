use rand::{RngCore, rngs::OsRng};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{Store, firmware::ReportedFirmware, invalid};
use crate::{ApiError, Result};

const INVITATION_LIFETIME: i64 = 7 * 24 * 3600;

#[derive(Debug, Serialize)]
pub struct Printer {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub last_contact: Option<i64>,
    pub firmware: Option<ReportedFirmware>,
}

impl Printer {
    pub(super) fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            name: row.get("name")?,
            enabled: row.get("enabled")?,
            last_contact: row.get("last_contact")?,
            firmware: ReportedFirmware::read(row)?,
        })
    }
}

#[derive(Debug, Serialize)]
pub struct Recipient {
    pub id: String,
    pub name: String,
    pub available: bool,
}

impl Recipient {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            name: row.get("name")?,
            available: row.get("available")?,
        })
    }
}

#[derive(Debug, Serialize)]
pub struct Receiving {
    pub printer_id: Option<String>,
}

fn recipient(connection: &Connection, id: &str) -> Result<Recipient> {
    connection.query_row(
        "SELECT a.id, a.name, EXISTS(SELECT 1 FROM receiving r JOIN printers p ON p.id=r.printer_id
         WHERE r.account_id=a.id AND p.deleted IS NULL) AS available
         FROM accounts a WHERE a.id=?1", [id], Recipient::read).map_err(Into::into)
}

#[derive(Debug, Serialize)]
pub struct Invitation {
    pub id: String,
    pub created: i64,
    pub expires: i64,
    pub accepted: bool,
    pub cancelled: bool,
}

impl Invitation {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            created: row.get("created")?,
            expires: row.get("expires")?,
            accepted: row.get("accepted")?,
            cancelled: row.get("cancelled")?,
        })
    }
}

#[derive(Debug, Serialize)]
pub struct CreatedInvitation {
    pub token: String,
    pub invitation: Invitation,
}

#[derive(Debug, Serialize)]
pub struct InvitationView {
    pub owner_name: String,
    pub expires: i64,
}

#[derive(Debug, Serialize)]
pub struct Grant {
    pub account_id: String,
    pub name: String,
    pub allowed: bool,
}

impl Grant {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            account_id: row.get("account_id")?,
            name: row.get("name")?,
            allowed: row.get("allowed")?,
        })
    }
}

pub(super) fn printer_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if !(1..=60).contains(&name.chars().count()) || name.chars().any(char::is_control) {
        return Err(invalid(
            "Enter a printer name of 1 to 60 printable characters.",
        ));
    }
    Ok(name)
}

pub(super) fn printer_missing() -> ApiError {
    ApiError::missing("Printer not found.")
}

fn invitation_missing() -> ApiError {
    ApiError::missing("This invitation is no longer available.")
}

pub(super) fn require_owner(connection: &Connection, account: &str, printer: &str) -> Result<()> {
    let owned: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM printers WHERE id=?1 AND owner_id=?2 AND deleted IS NULL)",
        params![printer, account],
        |row| row.get(0),
    )?;
    if !owned {
        return Err(printer_missing());
    }
    Ok(())
}

pub(super) fn can_send(connection: &Connection, sender: &str, printer: &str) -> Result<bool> {
    connection
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM printers p WHERE p.id=?1 AND p.deleted IS NULL
                  AND (p.owner_id=?2 OR EXISTS(
                      SELECT 1 FROM grants g
                      WHERE g.recipient_id=p.owner_id AND g.account_id=?2 AND g.allowed=1
                  ))
             )",
            params![printer, sender],
            |row| row.get(0),
        )
        .map_err(Into::into)
}

fn hold_active_attempt(connection: &Connection, printer: &str, now: i64) -> Result<()> {
    connection.execute(
        "UPDATE deliveries SET state='uncertain', claimed=0, finished=?2
         WHERE printer_id=?1 AND state='attempting'",
        params![printer, now],
    )?;
    Ok(())
}

impl Store {
    pub fn printers(&self, account: &str) -> Result<Vec<Printer>> {
        let connection = self.connect()?;
        let mut statement = connection.prepare(
            "SELECT * FROM printers WHERE owner_id=?1 AND deleted IS NULL
             ORDER BY name COLLATE NOCASE, id",
        )?;
        Ok(statement
            .query_map([account], Printer::read)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn create_printer(
        &self,
        account: &str,
        name: &str,
        token_digest: &[u8; 32],
    ) -> Result<Printer> {
        let name = printer_name(name)?;
        self.write_as(account, |tx| {
            let printer = tx.query_row(
                "INSERT INTO printers (id, owner_id, name, token_digest) VALUES (?1,?2,?3,?4) RETURNING *",
                params![Uuid::new_v4().to_string(), account, name, token_digest], Printer::read)?;
            tx.execute("INSERT INTO receiving (account_id,printer_id) SELECT ?1,?2
                WHERE (SELECT count(*) FROM printers WHERE owner_id=?1)=1
                ON CONFLICT(account_id) DO NOTHING",
                params![account, printer.id])?;
            Ok(printer)
        })
    }

    pub fn receiving(&self, account: &str) -> Result<Receiving> {
        Ok(Receiving {
            printer_id: self
                .connect()?
                .query_row(
                    "SELECT printer_id FROM receiving WHERE account_id=?1",
                    [account],
                    |r| r.get(0),
                )
                .optional()?,
        })
    }

    pub fn set_receiving(&self, account: &str, printer: Option<&str>) -> Result<Receiving> {
        self.write_as(account, |tx| {
            if let Some(printer) = printer {
                require_owner(tx, account, printer)?;
                tx.execute(
                    "INSERT INTO receiving (account_id,printer_id) VALUES (?1,?2)
                    ON CONFLICT(account_id) DO UPDATE SET printer_id=excluded.printer_id",
                    params![account, printer],
                )?;
            } else {
                tx.execute("DELETE FROM receiving WHERE account_id=?1", [account])?;
            }
            Ok(Receiving {
                printer_id: printer.map(str::to_owned),
            })
        })
    }

    pub fn update_printer(
        &self,
        account: &str,
        id: &str,
        name: Option<&str>,
        enabled: Option<bool>,
    ) -> Result<Printer> {
        let name = name.map(printer_name).transpose()?;
        self.write_as(account, |tx| {
            tx.query_row(
                "UPDATE printers SET name=coalesce(?3,name), enabled=coalesce(?4,enabled)
                 WHERE id=?1 AND owner_id=?2 AND deleted IS NULL RETURNING *",
                params![id, account, name, enabled],
                Printer::read,
            )
            .optional()?
            .ok_or_else(printer_missing)
        })
    }

    pub fn rotate_printer(
        &self,
        account: &str,
        id: &str,
        token_digest: &[u8; 32],
        now: i64,
    ) -> Result<Printer> {
        self.write_as(account, |tx| {
            let printer = tx
                .query_row(
                    "UPDATE printers SET token_digest=?3, last_contact=NULL,
                        firmware_installed_version=NULL, firmware_attempted_version=NULL,
                        firmware_attempted_sequence=NULL, firmware_outcome=NULL, firmware_reported_at=NULL,
                        watchdog_event_id=NULL, watchdog_reset_count=0, watchdog_reset_reason=NULL,
                        watchdog_progress_stage=NULL, watchdog_reported_at=NULL
                     WHERE id=?1 AND owner_id=?2 AND deleted IS NULL RETURNING *",
                    params![id, account, token_digest],
                    Printer::read,
                )
                .optional()?
                .ok_or_else(printer_missing)?;
            hold_active_attempt(tx, id, now)?;
            tx.execute(
                "UPDATE deliveries SET state='queued', claimed=0
                 WHERE printer_id=?1 AND state IN ('queued', 'received') AND claimed=1",
                [id],
            )?;
            Ok(printer)
        })
    }

    pub fn delete_printer(&self, account: &str, id: &str, now: i64) -> Result<()> {
        self.write_as(account, |tx| {
            require_owner(tx, account, id)?;
            tx.execute(
                "UPDATE printers SET deleted=?2, token_digest=NULL, enabled=0 WHERE id=?1",
                params![id, now],
            )?;
            tx.execute("DELETE FROM receiving WHERE printer_id=?1", [id])?;
            tx.execute(
                "UPDATE deliveries SET state='cancelled', finished=?2, claimed=0
                 WHERE printer_id=?1 AND state IN ('queued', 'received')",
                params![id, now],
            )?;
            hold_active_attempt(tx, id, now)
        })
    }

    pub fn invitations(&self, account: &str, now: i64) -> Result<Vec<Invitation>> {
        let connection = self.connect()?;
        let mut statement = connection.prepare(
            "SELECT id, created, expires, accepted_by IS NOT NULL AS accepted,
                    cancelled IS NOT NULL AS cancelled
             FROM invitations WHERE recipient_id=?1
             ORDER BY (expires>?2 AND accepted_by IS NULL AND cancelled IS NULL) DESC,
                      created DESC, rowid DESC LIMIT 100",
        )?;
        Ok(statement
            .query_map(params![account, now], Invitation::read)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn create_invitation(&self, account: &str, now: i64) -> Result<CreatedInvitation> {
        self.write_as(account, |tx| {
            let open: i64 = tx.query_row(
                "SELECT count(*) FROM invitations
                 WHERE recipient_id=?1 AND expires>?2 AND accepted_by IS NULL AND cancelled IS NULL",
                params![account, now],
                |row| row.get(0),
            )?;
            if open >= 100 {
                return Err(ApiError::limited(
                    "You have too many open invitations.",
                ));
            }
            let mut secret = [0; 32];
            OsRng.fill_bytes(&mut secret);
            let token = hex::encode(secret);
            let id = Uuid::new_v4().to_string();
            let expires = now + INVITATION_LIFETIME;
            tx.execute(
                "INSERT INTO invitations (id, recipient_id, token_digest, created, expires)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, account, Sha256::digest(&token).as_slice(), now, expires],
            )?;
            Ok(CreatedInvitation {
                token,
                invitation: Invitation {
                    id,
                    created: now,
                    expires,
                    accepted: false,
                    cancelled: false,
                },
            })
        })
    }

    pub fn cancel_invitation(&self, account: &str, invite_id: &str, now: i64) -> Result<()> {
        self.write_as(account, |tx| {
            let changed = tx.execute(
                "UPDATE invitations SET cancelled=coalesce(cancelled,?3)
                 WHERE id=?1 AND recipient_id=?2 AND accepted_by IS NULL",
                params![invite_id, account, now],
            )?;
            if changed == 0 {
                return Err(invitation_missing());
            }
            Ok(())
        })
    }

    pub fn inspect_invitation(&self, token: &str, now: i64) -> Result<Option<InvitationView>> {
        self.connect()?.query_row(
            "SELECT a.name, i.expires FROM invitations i JOIN accounts a ON a.id=i.recipient_id
             WHERE i.token_digest=?1 AND i.expires>?2 AND i.accepted_by IS NULL AND i.cancelled IS NULL",
            params![Sha256::digest(token).as_slice(),now],
            |row| Ok(InvitationView { owner_name: row.get(0)?, expires: row.get(1)? })).optional().map_err(Into::into)
    }

    pub fn accept_invitation_live(&self, account: &str, token: &str) -> Result<Recipient> {
        self.accept_invitation_with_clock(account, token, crate::now)
    }

    #[cfg(test)]
    pub fn accept_invitation(&self, account: &str, token: &str, now: i64) -> Result<Recipient> {
        self.accept_invitation_with_clock(account, token, || now)
    }

    fn accept_invitation_with_clock(
        &self,
        account: &str,
        token: &str,
        clock: impl FnOnce() -> i64,
    ) -> Result<Recipient> {
        let digest = Sha256::digest(token);
        self.write_as(account, |tx| {
            let now = clock();
            let (owner, expires, cancelled, accepted_by) = tx
                .query_row(
                    "SELECT i.recipient_id, i.expires, i.cancelled IS NOT NULL AS cancelled, i.accepted_by FROM invitations i WHERE i.token_digest=?1",
                    [digest.as_slice()],
                    |row| {
                        Ok((
                            row.get::<_, String>("recipient_id")?,
                            row.get::<_, i64>("expires")?,
                            row.get::<_, bool>("cancelled")?,
                            row.get::<_, Option<String>>("accepted_by")?,
                        ))
                    },
                )
                .optional()?
                .ok_or_else(invitation_missing)?;
            let redeemed_here = accepted_by.as_deref() == Some(account);
            if !redeemed_here {
                if cancelled || expires <= now || accepted_by.is_some() {
                    return Err(invitation_missing());
                }
                if owner == account {
                    return Err(ApiError::conflict("This is your own invitation."));
                }
                tx.execute(
                    "INSERT INTO grants (recipient_id, account_id) VALUES (?1, ?2)
                     ON CONFLICT (recipient_id, account_id) DO NOTHING",
                    params![owner, account],
                )?;
            }
            if !tx.query_row("SELECT allowed FROM grants WHERE recipient_id=?1 AND account_id=?2",
                params![owner,account], |row| row.get::<_,bool>(0))? {
                return Err(ApiError::conflict(
                    "This person has disabled your sending permission.",
                ));
            }
            if !redeemed_here {
                tx.execute(
                    "UPDATE invitations SET accepted_by=?2 WHERE token_digest=?1",
                    params![digest.as_slice(), account],
                )?;
            }
            recipient(tx, &owner)
        })
    }

    pub fn connections(&self, account: &str) -> Result<Vec<Recipient>> {
        let connection = self.connect()?;
        let mut statement = connection.prepare(
            "SELECT a.id, a.name, EXISTS(SELECT 1 FROM receiving r JOIN printers p ON p.id=r.printer_id
             WHERE r.account_id=a.id AND p.deleted IS NULL) AS available
             FROM grants g JOIN accounts a ON a.id=g.recipient_id
             WHERE g.account_id=?1 AND g.allowed=1 ORDER BY a.name COLLATE NOCASE,a.id")?;
        Ok(statement
            .query_map([account], Recipient::read)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn grants(&self, account: &str) -> Result<Vec<Grant>> {
        let connection = self.connect()?;
        let mut statement = connection.prepare(
            "SELECT g.account_id, a.name, g.allowed
             FROM grants g JOIN accounts a ON a.id=g.account_id
             WHERE g.recipient_id=?1 ORDER BY a.name COLLATE NOCASE, g.account_id",
        )?;
        Ok(statement
            .query_map([account], Grant::read)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn update_grant(
        &self,
        account: &str,
        sender: &str,
        allowed: bool,
        now: i64,
    ) -> Result<Grant> {
        self.write_as(account, |tx| {
            let changed = tx.execute(
                "UPDATE grants SET allowed=?3 WHERE recipient_id=?1 AND account_id=?2",
                params![account, sender, allowed],
            )?;
            if changed == 0 {
                return Err(ApiError::missing("Sending permission not found."));
            }
            if !allowed {
                tx.execute(
                    "UPDATE deliveries SET state='cancelled', finished=?3, claimed=0
                     WHERE printer_id IN (SELECT id FROM printers WHERE owner_id=?1) AND state IN ('queued', 'received')
                       AND post_id IN (SELECT id FROM posts WHERE author_id=?2)",
                    params![account, sender, now],
                )?;
            }
            tx.query_row(
                "SELECT g.account_id, a.name, g.allowed
                 FROM grants g JOIN accounts a ON a.id=g.account_id
                 WHERE g.recipient_id=?1 AND g.account_id=?2",
                params![account, sender],
                Grant::read,
            )
            .map_err(Into::into)
        })
    }
}
