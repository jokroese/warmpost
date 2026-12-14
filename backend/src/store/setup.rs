use rand::{RngCore, rngs::OsRng};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    Store,
    social::{Printer, printer_name},
};
use crate::{ApiError, Result};

const LIFETIME: i64 = 15 * 60;

#[derive(Debug, Serialize)]
pub struct ReceiverSetup {
    pub id: String,
    pub name: String,
    pub expires: i64,
    pub state: &'static str,
    pub printer_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CreatedReceiverSetup {
    #[serde(flatten)]
    pub setup: ReceiverSetup,
    pub code: String,
}

fn unavailable() -> ApiError {
    ApiError::missing("This receiver setup is no longer available. Start again in Warmpost.")
}

impl Store {
    pub fn create_receiver_setup(
        &self,
        account: &str,
        name: &str,
        now: i64,
    ) -> Result<CreatedReceiverSetup> {
        let name = printer_name(name)?;
        // 128 bits prevents online guessing without relying on an IP address.
        let mut random = [0; 16];
        OsRng.fill_bytes(&mut random);
        let code = hex::encode(random);
        let digest: [u8; 32] = Sha256::digest(code.as_bytes()).into();
        let id = Uuid::new_v4().to_string();
        self.write_as(account, |tx| {
            // Starting again invalidates the previous unfinished attempt.
            tx.execute("DELETE FROM receiver_setups WHERE account_id=?1 AND (printer_id IS NULL OR expires<=?2)", params![account, now])?;
            tx.execute("INSERT INTO receiver_setups(id,account_id,name,code_digest,expires) VALUES(?1,?2,?3,?4,?5)", params![id,account,name,digest,now+LIFETIME])?;
            Ok(())
        })?;
        Ok(CreatedReceiverSetup {
            setup: ReceiverSetup {
                id,
                name: name.into(),
                expires: now + LIFETIME,
                state: "waiting",
                printer_id: None,
            },
            code,
        })
    }

    pub fn receiver_setup(&self, account: &str, id: &str, now: i64) -> Result<ReceiverSetup> {
        self.connect()?.query_row("SELECT name,expires,cancelled,printer_id FROM receiver_setups WHERE id=?1 AND account_id=?2", params![id,account], |row| {
            let expires = row.get(1)?;
            let cancelled: Option<i64> = row.get(2)?;
            let printer_id: Option<String> = row.get(3)?;
            Ok(ReceiverSetup { id:id.into(), name:row.get(0)?, expires, state:if printer_id.is_some() {"linked"} else if cancelled.is_some() {"cancelled"} else if expires<=now {"expired"} else {"waiting"}, printer_id })
        }).optional()?.ok_or_else(unavailable)
    }

    pub fn cancel_receiver_setup(&self, account: &str, id: &str, now: i64) -> Result<()> {
        self.write_as(account, |tx| {
            let changed = tx.execute("UPDATE receiver_setups SET cancelled=?3 WHERE id=?1 AND account_id=?2 AND printer_id IS NULL", params![id,account,now])?;
            if changed == 0 { return Err(unavailable()); }
            Ok(())
        })
    }

    pub fn redeem_receiver_setup(&self, code: &str, token: &str, now: i64) -> Result<Printer> {
        // The receiver generates and durably saves its token before redeeming.
        // Only that same token may retry a response lost during Wi-Fi handover.
        if code.len() != 32
            || !code
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || token.len() != 64
            || !token
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(unavailable());
        }
        let code_digest: [u8; 32] = Sha256::digest(code.as_bytes()).into();
        let token_digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        self.write(|tx| {
            let (id, account, name, printer): (String,String,String,Option<String>) = tx.query_row(
                "SELECT id,account_id,name,printer_id FROM receiver_setups WHERE code_digest=?1 AND expires>?2 AND cancelled IS NULL",
                params![code_digest,now], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))
            ).optional()?.ok_or_else(unavailable)?;
            if let Some(printer) = printer {
                return tx.query_row("SELECT * FROM printers WHERE id=?1 AND token_digest=?2 AND deleted IS NULL",params![printer,token_digest],Printer::read).optional()?.ok_or_else(unavailable);
            }
            let used: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM printers WHERE token_digest=?1)",[token_digest],|r|r.get(0))?;
            if used { return Err(unavailable()); }
            let printer = tx.query_row("INSERT INTO printers(id,owner_id,name,token_digest,last_contact) VALUES(?1,?2,?3,?4,?5) RETURNING *", params![Uuid::new_v4().to_string(),account,name,token_digest,now],Printer::read)?;
            tx.execute("INSERT INTO receiving(account_id,printer_id) SELECT ?1,?2 WHERE (SELECT count(*) FROM printers WHERE owner_id=?1)=1 ON CONFLICT(account_id) DO NOTHING",params![account,printer.id])?;
            tx.execute("UPDATE receiver_setups SET printer_id=?2 WHERE id=?1",params![id,printer.id])?;
            Ok(printer)
        })
    }
}
