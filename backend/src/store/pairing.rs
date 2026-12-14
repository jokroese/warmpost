use super::{
    Store,
    social::{Printer, printer_name},
};
use crate::{ApiError, Result};
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;
const LIFETIME: i64 = 30 * 60;
fn missing() -> ApiError {
    ApiError::missing(
        "This setup link is no longer available. Reopen receiver setup and try again.",
    )
}
fn digest(secret: &str) -> Result<[u8; 32]> {
    if secret.len() != 64
        || !secret
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(missing());
    }
    Ok(Sha256::digest(secret.as_bytes()).into())
}
impl Store {
    /// A receiver proves possession of two independent random secrets. Only the
    /// claim secret goes into the browser link; the device credential stays local.
    pub fn register_receiver_pairing(&self, token: &str, claim: &str, now: i64) -> Result<()> {
        let token = digest(token)?;
        let claim = digest(claim)?;
        if token == claim {
            return Err(missing());
        }
        self.write(|tx| {
            tx.execute("DELETE FROM receiver_pairings WHERE expires<=?1 AND printer_id IS NULL",[now])?;
            let previous:Option<(Vec<u8>,Option<String>)>=tx.query_row("SELECT claim_digest,printer_id FROM receiver_pairings WHERE token_digest=?1",[token],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
            if let Some((old_claim,printer))=previous {
                if old_claim!=claim {return Err(missing());}
                if let Some(printer)=printer {
                    let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM printers WHERE id=?1 AND token_digest=?2 AND deleted IS NULL)",params![printer,token],|r|r.get(0))?;
                    return if valid{Ok(())}else{Err(missing())};
                }
                tx.execute("UPDATE receiver_pairings SET expires=?2 WHERE token_digest=?1",params![token,now+LIFETIME])?;
                return Ok(());
            }
            let used:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM printers WHERE token_digest=?1) OR EXISTS(SELECT 1 FROM receiver_pairings WHERE claim_digest=?2)",params![token,claim],|r|r.get(0))?;
            if used{return Err(missing());}
            // Bound storage even if unauthenticated enrolment is abused. The
            // application also limits registration requests before entering SQLite.
            let count:i64=tx.query_row("SELECT count(*) FROM receiver_pairings WHERE printer_id IS NULL",[],|r|r.get(0))?;
            if count>=1000{return Err(ApiError::limited("Receiver setup is busy. Please try again shortly."));}
            tx.execute("INSERT INTO receiver_pairings(token_digest,claim_digest,expires) VALUES(?1,?2,?3)",params![token,claim,now+LIFETIME])?;
            Ok(())
        })
    }
    pub fn receiver_pairing_ready(&self, token: &str, now: i64) -> Result<bool> {
        let token = digest(token)?;
        let c = self.connect()?;
        let printer:Option<String>=c.query_row("SELECT printer_id FROM receiver_pairings WHERE token_digest=?1 AND (expires>?2 OR printer_id IS NOT NULL)",params![token,now],|r|r.get(0)).optional()?.ok_or_else(missing)?;
        match printer {
            None => Ok(false),
            Some(printer) => {
                let valid:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM printers WHERE id=?1 AND token_digest=?2 AND deleted IS NULL)",params![printer,token],|r|r.get(0))?;
                if valid { Ok(true) } else { Err(missing()) }
            }
        }
    }
    pub fn linked_receiver_pairing(&self, account: &str, claim: &str) -> Result<Option<Printer>> {
        let claim = digest(claim)?;
        let c = self.connect()?;
        c.query_row(
            "SELECT p.* FROM receiver_pairings r JOIN printers p ON p.id=r.printer_id WHERE r.claim_digest=?1 AND p.owner_id=?2 AND p.token_digest=r.token_digest AND p.deleted IS NULL",
            params![claim, account], Printer::read,
        ).optional().map_err(Into::into)
    }
    pub fn claim_receiver_pairing(
        &self,
        account: &str,
        claim: &str,
        name: &str,
        now: i64,
    ) -> Result<Printer> {
        let claim = digest(claim)?;
        let name = printer_name(name)?;
        self.write_as(account, |tx| {
            let (token,expires,printer):(Vec<u8>,i64,Option<String>)=tx.query_row("SELECT token_digest,expires,printer_id FROM receiver_pairings WHERE claim_digest=?1",[claim],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?.ok_or_else(missing)?;
            if let Some(printer)=printer {return tx.query_row("SELECT * FROM printers WHERE id=?1 AND owner_id=?2 AND token_digest=?3 AND deleted IS NULL",params![printer,account,token],Printer::read).optional()?.ok_or_else(missing);}
            if expires<=now{return Err(missing());}
            let printer=tx.query_row("INSERT INTO printers(id,owner_id,name,token_digest) VALUES(?1,?2,?3,?4) RETURNING *",params![Uuid::new_v4().to_string(),account,name,token],Printer::read)?;
            tx.execute("INSERT INTO receiving(account_id,printer_id) SELECT ?1,?2 WHERE (SELECT count(*) FROM printers WHERE owner_id=?1)=1 ON CONFLICT(account_id) DO NOTHING",params![account,printer.id])?;
            tx.execute("UPDATE receiver_pairings SET printer_id=?2 WHERE claim_digest=?1",params![claim,printer.id])?;
            Ok(printer)
        })
    }
}
