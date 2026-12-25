use core::fmt;
use sha2::{Digest, Sha256};

pub const WIDTH: usize = 384;
pub const ROW_BYTES: usize = WIDTH / 8;
pub const MAX_ROWS: usize = 1600;
pub const MAX_BYTES: usize = ROW_BYTES * MAX_ROWS;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Key {
    pub id: [u8; 16],
    pub sha256: [u8; 32],
}

impl Key {
    pub fn parse(id: &[u8], sha256: &[u8]) -> Option<Self> {
        if id.len() != 36 || sha256.len() != 64 {
            return None;
        }
        let mut compact = [0u8; 32];
        let mut next = 0;
        for (index, &value) in id.iter().enumerate() {
            if matches!(index, 8 | 13 | 18 | 23) {
                if value != b'-' {
                    return None;
                }
            } else {
                compact[next] = value;
                next += 1;
            }
        }
        Some(Self {
            id: lower_hex(&compact)?,
            sha256: lower_hex(sha256)?,
        })
    }

    pub fn id(&self) -> impl fmt::Display + '_ {
        DeliveryId(&self.id)
    }

    pub fn digest(&self) -> impl fmt::Display + '_ {
        LowerHex(&self.sha256)
    }

    pub fn matches(&self, bytes: &[u8]) -> bool {
        Sha256::digest(bytes)[..] == self.sha256
    }
}

pub const fn lower_hex<const N: usize>(input: &[u8]) -> Option<[u8; N]> {
    const fn nibble(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        }
    }
    if input.len() != N * 2 {
        return None;
    }
    let mut result = [0; N];
    let mut index = 0;
    while index < N {
        let (Some(a), Some(b)) = (nibble(input[index * 2]), nibble(input[index * 2 + 1])) else {
            return None;
        };
        result[index] = a << 4 | b;
        index += 1;
    }
    Some(result)
}

struct DeliveryId<'a>(&'a [u8; 16]);

impl fmt::Display for DeliveryId<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, value) in self.0.iter().enumerate() {
            if matches!(index, 4 | 6 | 8 | 10) {
                f.write_str("-")?;
            }
            write!(f, "{value:02x}")?;
        }
        Ok(())
    }
}

struct LowerHex<'a>(&'a [u8]);

impl fmt::Display for LowerHex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for value in self.0 {
            write!(f, "{value:02x}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum State {
    Received = 1,
    Attempting,
    Sent,
    Failed,
    Uncertain,
    Expired,
    Deferred,
    Closed,
}

impl State {
    pub fn from_byte(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Received),
            2 => Some(Self::Attempting),
            3 => Some(Self::Sent),
            4 => Some(Self::Failed),
            5 => Some(Self::Uncertain),
            6 => Some(Self::Expired),
            7 => Some(Self::Deferred),
            8 => Some(Self::Closed),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Received => "received",
            Self::Attempting => "attempting",
            Self::Sent => "sent",
            Self::Failed => "failed",
            Self::Uncertain => "uncertain",
            Self::Expired => "expired",
            Self::Deferred => "deferred",
            Self::Closed => "closed",
        }
    }

    pub fn interrupted_attempt(self) -> Option<Self> {
        (self == Self::Attempting).then_some(Self::Uncertain)
    }

    pub fn after_print_error(self, deferred_by_printer: bool) -> Option<Self> {
        match self {
            Self::Attempting => Some(Self::Uncertain),
            Self::Received if !deferred_by_printer => Some(Self::Failed),
            _ => None,
        }
    }

    pub fn terminal(self) -> bool {
        matches!(
            self,
            Self::Sent | Self::Failed | Self::Uncertain | Self::Expired | Self::Closed
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReportOutcome {
    Accepted,
    Authorised,
    Deferred,
    Closed,
}

impl ReportOutcome {
    pub fn from_status(state: State, status: u16, decision: Option<&[u8]>) -> Option<Self> {
        match (state, status, decision) {
            (State::Deferred | State::Closed, _, _) => None,
            (State::Attempting, 204, Some(b"authorised")) => Some(Self::Authorised),
            (_, 204, None) => Some(Self::Accepted),
            (State::Attempting, 409, Some(b"deferred")) => Some(Self::Deferred),
            (State::Received | State::Attempting, 410, Some(b"cancelled")) => Some(Self::Closed),
            _ => None,
        }
    }

    pub fn permits_transfer(self) -> bool {
        self == Self::Authorised
    }

    pub fn journal_update(self) -> Option<State> {
        match self {
            Self::Accepted | Self::Authorised => None,
            Self::Deferred => Some(State::Deferred),
            Self::Closed => Some(State::Closed),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeliveryStatus {
    WaitingForAuthorisation { claimed: bool },
    Authorised,
    Closed,
}

impl DeliveryStatus {
    pub fn from_http_status(status: u16, decision: Option<&[u8]>) -> Option<Self> {
        match (status, decision) {
            (404, Some(b"unrelated")) => Some(Self::Closed),
            _ => None,
        }
    }

    pub fn parse(state: &str, attempted: bool, claimed: bool) -> Option<Self> {
        match (state, attempted) {
            ("queued" | "received", false) => Some(Self::WaitingForAuthorisation { claimed }),
            ("attempting", true) => Some(Self::Authorised),
            ("failed" | "expired" | "cancelled", false) | ("sent", true) | ("uncertain", _) => {
                Some(Self::Closed)
            }
            _ => None,
        }
    }

    pub fn reconcile(self, local: State) -> Option<State> {
        match (self, local) {
            (Self::WaitingForAuthorisation { .. }, State::Received | State::Uncertain)
            | (Self::WaitingForAuthorisation { claimed: false }, State::Failed) => {
                Some(State::Deferred)
            }
            (Self::Authorised, State::Received) => Some(State::Uncertain),
            (Self::Closed, _) => Some(State::Closed),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printer_faults_cannot_replay_an_authorised_job() {
        // A failed preflight never sent print commands. Once authorised,
        // even a missing final status leaves the physical result unknown.
        assert_eq!(
            State::Received.after_print_error(false),
            Some(State::Failed)
        );
        let uncertain = State::Attempting.after_print_error(false).unwrap();
        assert_eq!(uncertain, State::Uncertain);
        assert_eq!(State::Attempting.interrupted_attempt(), Some(uncertain));
        assert_eq!(DeliveryStatus::Authorised.reconcile(uncertain), None);
        assert!(uncertain.terminal());
    }

    #[test]
    fn only_a_fresh_final_authorisation_allows_transfer() {
        let response =
            |code, decision| ReportOutcome::from_status(State::Attempting, code, decision);
        let replay = response(204, None).unwrap();
        assert_eq!(replay, ReportOutcome::Accepted);
        assert!(!replay.permits_transfer());
        assert!(response(204, Some(b"authorised")).is_some_and(ReportOutcome::permits_transfer));
        assert!(!response(200, Some(b"authorised")).is_some_and(ReportOutcome::permits_transfer));
        assert_eq!(
            ReportOutcome::from_status(State::Received, 204, Some(b"authorised")),
            None
        );
        assert_eq!(
            response(409, Some(b"deferred")).and_then(ReportOutcome::journal_update),
            Some(State::Deferred)
        );
        assert_eq!(
            response(410, Some(b"cancelled")).and_then(ReportOutcome::journal_update),
            Some(State::Closed)
        );
        for code in [200, 401, 404, 409, 410, 412, 500, 503] {
            assert_eq!(response(code, None), None);
        }
        assert_eq!(response(409, Some(b"cancelled")), None);
        assert_eq!(
            ReportOutcome::from_status(State::Received, 409, Some(b"deferred")),
            None
        );
        assert_eq!(
            ReportOutcome::from_status(State::Received, 410, Some(b"cancelled")),
            Some(ReportOutcome::Closed)
        );
        assert_eq!(
            ReportOutcome::from_status(State::Uncertain, 410, Some(b"cancelled")),
            None
        );
    }

    #[test]
    fn cancelled_received_record_can_be_replaced_by_next_claim() {
        let closed = DeliveryStatus::parse("cancelled", false, false).unwrap();
        let state = closed.reconcile(State::Received).unwrap();
        assert_eq!(state, State::Closed);
        assert!(state.terminal());
    }

    #[test]
    fn a_reassigned_receiver_closes_the_old_record_only_on_confirmed_status() {
        assert_eq!(DeliveryStatus::from_http_status(404, None), None);
        assert_eq!(
            DeliveryStatus::from_http_status(401, Some(b"unrelated")),
            None
        );
        let unrelated = DeliveryStatus::from_http_status(404, Some(b"unrelated")).unwrap();
        for previous in [State::Received, State::Sent, State::Uncertain] {
            assert_eq!(unrelated.reconcile(previous), Some(State::Closed));
        }
    }

    #[test]
    fn a_local_failure_stays_pending_while_its_claim_is_held() {
        let held = DeliveryStatus::parse("queued", false, true).unwrap();
        let released = DeliveryStatus::parse("queued", false, false).unwrap();
        assert_eq!(held.reconcile(State::Failed), None);
        assert_eq!(released.reconcile(State::Failed), Some(State::Deferred));
    }

    #[test]
    fn reconciliation_preserves_uncertainty_after_a_relay_ack_is_lost() {
        let authorised = DeliveryStatus::parse("attempting", true, true).unwrap();
        assert_eq!(authorised.reconcile(State::Uncertain), None);
        assert_eq!(
            authorised.reconcile(State::Received),
            Some(State::Uncertain)
        );
        assert_eq!(DeliveryStatus::parse("queued", true, false), None);
        assert_eq!(DeliveryStatus::parse("cancelled", true, false), None);

        let deferred = DeliveryStatus::parse("queued", false, false).unwrap();
        assert_eq!(deferred.reconcile(State::Uncertain), Some(State::Deferred));
        assert!(!State::Deferred.terminal());
    }
}
