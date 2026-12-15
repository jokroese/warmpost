use std::{fs, path::PathBuf, sync::Barrier, thread, time::Duration};

use axum::http::StatusCode;
use chrono::{TimeZone, Utc};
use rusqlite::{Connection, ErrorCode, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    Account, Printer, PrinterPolicy, ReportOutcome, ReportState, Store, policy::PrintWindow,
};
use crate::render::Raster;

const NOW: i64 = 1_790_000_000;
const DAY: i64 = 24 * 3600;
const DIGEST: &str = "test-raster";

struct Database(PathBuf);

impl Database {
    fn new() -> Self {
        let folder = std::env::temp_dir().join(format!("warmpost-store-{}", Uuid::new_v4()));
        fs::create_dir(&folder).unwrap();
        Self(folder)
    }

    fn path(&self) -> PathBuf {
        self.0.join("warmpost.sqlite")
    }

    fn store(&self) -> Store {
        Store::open(self.path()).unwrap()
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn account(store: &Store, name: &str) -> Account {
    store
        .upsert_identity("https://identity.example", name, name)
        .unwrap()
}

fn raster() -> Raster {
    Raster {
        height: 1,
        sha256: DIGEST.into(),
        bytes: vec![0b10101010; 48],
    }
}

fn printer(store: &Store, owner: &Account, token: &str) -> Printer {
    store
        .create_printer(&owner.id, token, &Sha256::digest(token).into())
        .unwrap()
}

fn connect(store: &Store, owner: &Account, _printer: &Printer, sender: &Account) {
    let invite = store.create_invitation(&owner.id, NOW).unwrap();
    store
        .accept_invitation(&sender.id, &invite.token, NOW)
        .unwrap();
}

fn send(store: &Store, sender: &Account, printer: &Printer, key: &str) -> String {
    let owner: String = store
        .connect()
        .unwrap()
        .query_row(
            "SELECT owner_id FROM printers WHERE id=?1",
            [&printer.id],
            |r| r.get(0),
        )
        .unwrap();
    let recipients = if owner == sender.id {
        vec![]
    } else {
        vec![owner]
    };
    let printers = if recipients.is_empty() {
        vec![printer.id.clone()]
    } else {
        vec![]
    };
    let draft = store.create_preview(&sender.id, raster(), NOW).unwrap();
    store
        .submit(&sender.id, &draft, &recipients, &printers, false, key, NOW)
        .unwrap()
        .deliveries
        .pop()
        .unwrap()
        .id
}

#[test]
fn existing_database_requires_fresh_path_without_changing_data() {
    for version in [0, 1, 2] {
        let db = Database::new();
        let original = Connection::open(db.path()).unwrap();
        original
            .execute_batch(
                "CREATE TABLE deliveries (id TEXT); INSERT INTO deliveries VALUES ('keep');",
            )
            .unwrap();
        original
            .pragma_update(None, "user_version", version)
            .unwrap();
        let error = Store::open(db.path()).err().unwrap();
        assert!(error.to_string().contains("fresh database"));
        assert_eq!(
            original
                .pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
                .unwrap(),
            version
        );
        assert_eq!(
            original
                .query_row("SELECT id FROM deliveries", [], |row| row
                    .get::<_, String>(0))
                .unwrap(),
            "keep"
        );
    }
}

#[test]
fn identities_and_printers_are_account_scoped() {
    let db = Database::new();
    let store = db.store();
    let clara = account(&store, "Clara");
    let alex = account(&store, "Alex");
    let other_issuer = store
        .upsert_identity("https://other.example", "Clara", "Clara")
        .unwrap();
    assert_ne!(clara.id, other_issuer.id);
    let updated = store
        .upsert_identity("https://identity.example", "Clara", "New name")
        .unwrap();
    assert_eq!(clara.id, updated.id);
    assert_eq!(updated.name, "New name");

    let device = printer(&store, &clara, "Clara's printer");
    let draft = store.create_preview(&clara.id, raster(), NOW).unwrap();
    assert!(store.raster(&alex.id, &draft, NOW).unwrap().is_none());
    assert!(store.printers(&alex.id).unwrap().is_empty());
    assert_eq!(
        store
            .update_printer(&alex.id, &device.id, Some("New name"), None)
            .unwrap_err()
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        store
            .printer_policy(&alex.id, &device.id)
            .unwrap_err()
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        store
            .delete_printer(&alex.id, &device.id, NOW)
            .unwrap_err()
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        store
            .submit(&alex.id, &draft, &[], &[device.id], false, "key", NOW)
            .unwrap_err()
            .status,
        StatusCode::NOT_FOUND
    );
}

#[test]
fn invitation_redemption_is_atomic_and_never_reenables_a_revoked_grant() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Owner");
    let one = account(&store, "One");
    let two = account(&store, "Two");
    let invite = store.create_invitation(&owner.id, NOW).unwrap();
    let view = store
        .inspect_invitation(&invite.token, NOW)
        .unwrap()
        .unwrap();
    assert_eq!(view.owner_name, "Owner");

    let barrier = Barrier::new(2);
    let first_won = thread::scope(|scope| {
        let first = scope.spawn(|| {
            barrier.wait();
            store.accept_invitation(&one.id, &invite.token, NOW).is_ok()
        });
        let second = scope.spawn(|| {
            barrier.wait();
            store.accept_invitation(&two.id, &invite.token, NOW).is_ok()
        });
        let first_won = first.join().unwrap();
        assert_ne!(first_won, second.join().unwrap());
        first_won
    });
    let (winner, loser) = if first_won {
        (&one, &two)
    } else {
        (&two, &one)
    };
    assert_eq!(
        store
            .accept_invitation(&winner.id, &invite.token, NOW)
            .unwrap()
            .id,
        owner.id
    );
    assert!(
        store
            .inspect_invitation(&invite.token, NOW)
            .unwrap()
            .is_none()
    );
    assert!(store.connections(&loser.id).unwrap().is_empty());
    assert_eq!(store.connections(&winner.id).unwrap().len(), 1);
    store
        .update_grant(&owner.id, &winner.id, false, NOW)
        .unwrap();
    let replacement = store.create_invitation(&owner.id, NOW).unwrap();
    for token in [&invite.token, &replacement.token] {
        assert_eq!(
            store
                .accept_invitation(&winner.id, token, NOW)
                .unwrap_err()
                .status,
            StatusCode::CONFLICT
        );
    }
    assert!(
        store
            .inspect_invitation(&replacement.token, NOW)
            .unwrap()
            .is_some()
    );
    assert!(store.connections(&winner.id).unwrap().is_empty());
    store
        .update_grant(&owner.id, &winner.id, true, NOW)
        .unwrap();
    assert_eq!(
        store
            .accept_invitation(&winner.id, &invite.token, NOW)
            .unwrap()
            .id,
        owner.id
    );
    assert_eq!(
        store
            .accept_invitation(&winner.id, &replacement.token, NOW)
            .unwrap()
            .id,
        owner.id
    );
    assert_eq!(store.connections(&winner.id).unwrap().len(), 1);

    let stale = store.create_invitation(&owner.id, NOW).unwrap();
    assert!(
        store
            .accept_invitation(&loser.id, &stale.token, stale.invitation.expires)
            .is_err()
    );
    let cancelled = store.create_invitation(&owner.id, NOW).unwrap();
    store
        .cancel_invitation(&owner.id, &cancelled.invitation.id, NOW)
        .unwrap();
    assert!(
        store
            .accept_invitation(&loser.id, &cancelled.token, NOW)
            .is_err()
    );
    assert_eq!(store.invitations(&owner.id, NOW).unwrap().len(), 4);
}

#[test]
fn audience_freezes_at_submission_and_retries_preserve_original_result() {
    let db = Database::new();
    let store = db.store();
    let author = account(&store, "Author");
    let one = account(&store, "One");
    let two = account(&store, "Two");
    let three = account(&store, "Three");
    let first = printer(&store, &one, "First");
    let second = printer(&store, &two, "Second");
    let third = printer(&store, &three, "Third");
    connect(&store, &one, &first, &author);
    connect(&store, &two, &second, &author);
    store
        .update_printer(&two.id, &second.id, None, Some(false))
        .unwrap();

    let draft = store.create_preview(&author.id, raster(), NOW).unwrap();
    let original = store
        .submit(&author.id, &draft, &[], &[], true, "all", NOW)
        .unwrap();
    assert_eq!(original.deliveries.len(), 2);
    assert!(
        original
            .deliveries
            .iter()
            .any(|job| job.printer_id == second.id)
    );
    assert!(
        original
            .deliveries
            .iter()
            .all(|job| job.expires == NOW + 7 * DAY)
    );
    assert_eq!(store.recent(&one.id, NOW).unwrap().len(), 1);
    assert!(store.recent(&one.id, NOW).unwrap()[0].post_id.is_none());
    assert!(store.recent(&three.id, NOW).unwrap().is_empty());
    assert!(
        store
            .raster(&one.id, &original.post_id, NOW)
            .unwrap()
            .is_none()
    );
    assert!(
        !store
            .cancel(&three.id, &original.deliveries[0].id, NOW)
            .unwrap()
    );

    connect(&store, &three, &third, &author);
    store.update_grant(&two.id, &author.id, false, NOW).unwrap();
    assert!(
        store
            .recent(&author.id, NOW)
            .unwrap()
            .iter()
            .any(|job| job.state == "cancelled")
    );
    let retry = store
        .submit(&author.id, &draft, &[], &[], true, "all", NOW + 10)
        .unwrap();
    assert_eq!(
        serde_json::to_string(&original).unwrap(),
        serde_json::to_string(&retry).unwrap()
    );

    let explicit_draft = store.create_preview(&author.id, raster(), NOW).unwrap();
    let bad_targets = [one.id.clone(), two.id];
    assert_eq!(
        store
            .submit(
                &author.id,
                &explicit_draft,
                &bad_targets,
                &[],
                false,
                "selected",
                NOW
            )
            .unwrap_err()
            .status,
        StatusCode::CONFLICT
    );
    assert_eq!(store.recent(&author.id, NOW).unwrap().len(), 2);
    let targets = [one.id.clone(), three.id.clone(), one.id.clone()];
    let explicit = store
        .submit(
            &author.id,
            &explicit_draft,
            &targets,
            &[],
            false,
            "selected",
            NOW,
        )
        .unwrap();
    assert_eq!(explicit.deliveries.len(), 2);
    let reordered = [three.id, one.id];
    assert!(
        store
            .submit(
                &author.id,
                &explicit_draft,
                &reordered,
                &[],
                false,
                "selected",
                NOW
            )
            .is_ok()
    );
    assert_eq!(
        store
            .submit(
                &author.id,
                &explicit_draft,
                &reordered[..1],
                &[],
                false,
                "selected",
                NOW
            )
            .unwrap_err()
            .status,
        StatusCode::CONFLICT
    );
}

#[test]
fn expiry_cancels_received_and_prunes_rasters_but_keeps_retry_evidence() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Owner");
    let printer = printer(&store, &owner, "Desk");
    let device = store.device_printer("Desk", NOW).unwrap();
    let draft = store.create_preview(&owner.id, raster(), NOW).unwrap();
    let targets = [printer.id];
    let submission = store
        .submit(&owner.id, &draft, &[], &targets, false, "outbox", NOW)
        .unwrap();
    let id = &submission.deliveries[0].id;
    let expiry = NOW + 7 * DAY;
    assert_eq!(store.claim(&device, expiry - 1).unwrap().unwrap().id, *id);
    assert_eq!(
        store
            .report(&device, id, DIGEST, ReportState::Received, expiry - 1)
            .unwrap(),
        ReportOutcome::Accepted
    );
    assert_eq!(
        store
            .report(&device, id, DIGEST, ReportState::Attempting, expiry)
            .unwrap(),
        ReportOutcome::Cancelled
    );
    let status = store.delivery_state(&device, id, DIGEST, expiry).unwrap();
    assert_eq!(status.state, "expired");
    assert!(!status.attempted);
    store.cleanup(expiry).unwrap();
    let db_connection = store.connect().unwrap();
    assert!(
        db_connection
            .query_row(
                "SELECT raster IS NULL FROM posts WHERE id=?1",
                [&draft],
                |row| row.get::<_, bool>(0)
            )
            .unwrap()
    );
    assert!(store.raster(&owner.id, &draft, expiry).unwrap().is_none());
    let retry = store
        .submit(&owner.id, &draft, &[], &targets, false, "outbox", expiry)
        .unwrap();
    assert_eq!(retry.deliveries[0].id, *id);
}

fn utc(month: u32, day: u32, hour: u32, minute: u32) -> i64 {
    Utc.with_ymd_and_hms(2026, month, day, hour, minute, 0)
        .unwrap()
        .timestamp()
}

#[test]
fn print_windows_use_local_calendar_and_include_overnight_and_repeated_dst_hours() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Owner");
    let printer = printer(&store, &owner, "Desk");
    let mut policy = store.printer_policy(&owner.id, &printer.id).unwrap();
    assert!(policy.allows_time(NOW).unwrap());
    assert_eq!(policy.timezone, "UTC");
    policy.timezone = "Europe/Amsterdam".to_owned();
    policy.windows = vec![PrintWindow {
        weekday: 6,
        start_minute: 23 * 60,
        end_minute: 60,
    }];
    let stored = store
        .update_printer_policy(&owner.id, &printer.id, &policy)
        .unwrap();
    assert_eq!(stored, policy);
    assert!(!stored.allows_time(utc(1, 4, 21, 59)).unwrap());
    assert!(stored.allows_time(utc(1, 4, 22, 0)).unwrap());
    assert!(stored.allows_time(utc(1, 4, 23, 59)).unwrap());
    assert!(!stored.allows_time(utc(1, 5, 0, 0)).unwrap());

    policy.windows = vec![PrintWindow {
        weekday: 6,
        start_minute: 120,
        end_minute: 180,
    }];
    assert!(!policy.allows_time(utc(3, 29, 0, 59)).unwrap());
    assert!(!policy.allows_time(utc(3, 29, 1, 0)).unwrap());
    assert!(policy.allows_time(utc(10, 25, 0, 30)).unwrap());
    assert!(policy.allows_time(utc(10, 25, 1, 30)).unwrap());
    policy.timezone = "fictional-zone".into();
    assert_eq!(
        store
            .update_printer_policy(&owner.id, &printer.id, &policy)
            .unwrap_err()
            .status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[test]
fn paused_and_rate_limited_queue_releases_safely_and_preserves_sender_order() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Owner");
    let sender = account(&store, "Sender");
    let printer = printer(&store, &owner, "Desk");
    let device = store.device_printer("Desk", NOW).unwrap();
    connect(&store, &owner, &printer, &sender);
    let one = send(&store, &sender, &printer, "sender-one");
    let two = send(&store, &sender, &printer, "sender-two");
    let three = send(&store, &owner, &printer, "self");
    let set_policy = |policy: &PrinterPolicy| {
        store
            .update_printer_policy(&owner.id, &printer.id, policy)
            .unwrap()
    };
    let mut policy = store.printer_policy(&owner.id, &printer.id).unwrap();
    policy.per_sender_limit = Some(1);
    policy.total_limit = Some(2);
    set_policy(&policy);

    assert_eq!(store.claim(&device, NOW).unwrap().unwrap().id, one);
    store
        .report(&device, &one, DIGEST, ReportState::Received, NOW)
        .unwrap();
    policy.paused = true;
    set_policy(&policy);
    assert_eq!(
        store
            .report(&device, &one, DIGEST, ReportState::Attempting, NOW)
            .unwrap(),
        ReportOutcome::Deferred
    );
    assert!(store.claim(&device, NOW).unwrap().is_none());
    let state = store.delivery_state(&device, &one, DIGEST, NOW).unwrap();
    assert_eq!(state.state, "queued");
    assert!(!state.attempted);

    policy.paused = false;
    set_policy(&policy);
    assert_eq!(store.claim(&device, NOW).unwrap().unwrap().id, one);
    store
        .report(&device, &one, DIGEST, ReportState::Received, NOW)
        .unwrap();
    store
        .report(&device, &one, DIGEST, ReportState::Attempting, NOW)
        .unwrap();
    store
        .report(&device, &one, DIGEST, ReportState::Attempting, NOW)
        .unwrap();
    store
        .report(&device, &one, DIGEST, ReportState::Sent, NOW)
        .unwrap();

    assert_eq!(store.claim(&device, NOW + 1).unwrap().unwrap().id, three);
    store
        .report(&device, &three, DIGEST, ReportState::Received, NOW + 1)
        .unwrap();
    store
        .report(&device, &three, DIGEST, ReportState::Attempting, NOW + 1)
        .unwrap();
    store
        .report(&device, &three, DIGEST, ReportState::Sent, NOW + 1)
        .unwrap();
    assert!(store.claim(&device, NOW + DAY - 1).unwrap().is_none());
    assert_eq!(store.claim(&device, NOW + DAY).unwrap().unwrap().id, two);
}

#[test]
fn revocation_cancels_received_and_does_not_interrupt_an_authorised_attempt() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Owner");
    let sender = account(&store, "Sender");
    let printer = printer(&store, &owner, "Desk");
    let device = store.device_printer("Desk", NOW).unwrap();
    connect(&store, &owner, &printer, &sender);

    let cancelled = send(&store, &sender, &printer, "cancelled");
    store.claim(&device, NOW).unwrap();
    store
        .report(&device, &cancelled, DIGEST, ReportState::Received, NOW)
        .unwrap();
    store
        .update_grant(&owner.id, &sender.id, false, NOW)
        .unwrap();
    assert_eq!(
        store
            .report(&device, &cancelled, DIGEST, ReportState::Attempting, NOW)
            .unwrap(),
        ReportOutcome::Cancelled
    );
    store
        .update_grant(&owner.id, &sender.id, true, NOW)
        .unwrap();
    assert!(store.claim(&device, NOW).unwrap().is_none());

    let authorised = send(&store, &sender, &printer, "authorised");
    store.claim(&device, NOW).unwrap();
    store
        .report(&device, &authorised, DIGEST, ReportState::Received, NOW)
        .unwrap();
    store
        .report(&device, &authorised, DIGEST, ReportState::Attempting, NOW)
        .unwrap();
    store
        .update_grant(&owner.id, &sender.id, false, NOW)
        .unwrap();
    assert!(!store.cancel(&owner.id, &authorised, NOW).unwrap());
    assert!(!store.cancel(&sender.id, &authorised, NOW).unwrap());
    assert_eq!(
        store
            .report(&device, &authorised, DIGEST, ReportState::Sent, NOW)
            .unwrap(),
        ReportOutcome::Accepted
    );
    assert_eq!(
        store
            .report(&device, &authorised, DIGEST, ReportState::Sent, NOW)
            .unwrap(),
        ReportOutcome::Accepted
    );
    let status = store
        .delivery_state(&device, &authorised, DIGEST, NOW)
        .unwrap();
    assert!(status.attempted);
    assert_eq!(status.state, "sent");
}

#[test]
fn replacement_and_removal_keep_attempt_evidence_and_revoke_stale_credentials() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Owner");
    let sender = account(&store, "Sender");
    let printer = printer(&store, &owner, "Desk");
    let original = store.device_printer("Desk", NOW).unwrap();
    connect(&store, &owner, &printer, &sender);
    let invite = store.create_invitation(&owner.id, NOW).unwrap();
    let mut policy = store.printer_policy(&owner.id, &printer.id).unwrap();
    policy.total_limit = Some(5);
    store
        .update_printer_policy(&owner.id, &printer.id, &policy)
        .unwrap();

    let unattempted = send(&store, &sender, &printer, "unattempted");
    store.claim(&original, NOW).unwrap();
    store
        .report(&original, &unattempted, DIGEST, ReportState::Received, NOW)
        .unwrap();
    let replacement = store
        .rotate_printer(
            &owner.id,
            &printer.id,
            &Sha256::digest("replacement").into(),
            NOW,
        )
        .unwrap();
    assert_eq!(replacement.id, printer.id);
    assert!(replacement.last_contact.is_none());
    assert!(store.device_printer("Desk", NOW).is_err());
    assert_eq!(
        store.claim(&original, NOW).err().unwrap().status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(store.connections(&sender.id).unwrap().len(), 1);
    assert_eq!(
        store.printer_policy(&owner.id, &printer.id).unwrap(),
        policy
    );
    let device = store.device_printer("replacement", NOW).unwrap();
    assert_eq!(
        store
            .delivery_state(&device, &unattempted, DIGEST, NOW)
            .unwrap()
            .state,
        "queued"
    );
    store.claim(&device, NOW).unwrap();
    store
        .report(&device, &unattempted, DIGEST, ReportState::Received, NOW)
        .unwrap();
    store
        .report(&device, &unattempted, DIGEST, ReportState::Attempting, NOW)
        .unwrap();

    store
        .rotate_printer(&owner.id, &printer.id, &Sha256::digest("new").into(), NOW)
        .unwrap();
    let new = store.device_printer("new", NOW).unwrap();
    let held = store
        .delivery_state(&new, &unattempted, DIGEST, NOW)
        .unwrap();
    assert_eq!(held.state, "uncertain");
    assert!(held.attempted);
    assert!(
        store
            .report(&device, &unattempted, DIGEST, ReportState::Sent, NOW)
            .is_err()
    );
    let waiting = send(&store, &sender, &printer, "waiting");
    assert!(store.claim(&new, NOW).unwrap().is_none());
    assert!(store.resolve(&sender.id, &unattempted).is_err());

    store.delete_printer(&owner.id, &printer.id, NOW).unwrap();
    assert!(store.claim(&new, NOW).is_err());
    assert!(
        store
            .inspect_invitation(&invite.token, NOW)
            .unwrap()
            .is_some()
    );
    assert_eq!(store.connections(&sender.id).unwrap().len(), 1);
    assert!(!store.connections(&sender.id).unwrap()[0].available);
    assert!(store.printers(&owner.id).unwrap().is_empty());
    assert_eq!(
        store
            .recent(&sender.id, NOW)
            .unwrap()
            .iter()
            .find(|job| job.id == waiting)
            .unwrap()
            .state,
        "cancelled"
    );
    assert!(!store.resolve(&owner.id, &unattempted).unwrap().can_resolve);
}

#[test]
fn concurrent_attempt_reports_issue_only_one_output_authorisation() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Owner");
    let printer = printer(&store, &owner, "Desk");
    let device = store.device_printer("Desk", NOW).unwrap();
    let second = store.device_printer("Desk", NOW).unwrap();
    let id = send(&store, &owner, &printer, "send");
    assert_eq!(store.claim(&device, NOW).unwrap().unwrap().id, id);
    store
        .report(&device, &id, DIGEST, ReportState::Received, NOW)
        .unwrap();
    let barrier = Barrier::new(2);
    let (first, second) = thread::scope(|scope| {
        let first = scope.spawn(|| {
            barrier.wait();
            store
                .report(&device, &id, DIGEST, ReportState::Attempting, NOW)
                .unwrap()
        });
        let second = scope.spawn(|| {
            barrier.wait();
            store
                .report(&second, &id, DIGEST, ReportState::Attempting, NOW)
                .unwrap()
        });
        (first.join().unwrap(), second.join().unwrap())
    });
    assert_ne!(first, second);
    assert!([first, second].contains(&ReportOutcome::Authorised));
    assert!([first, second].contains(&ReportOutcome::Accepted));
}

#[test]
fn final_gate_samples_time_with_the_write_lock_held() {
    let schedule_cutoff = utc(1, 5, 1, 0);
    for (created, cutoff, windows, expected) in [
        (NOW, NOW + 7 * DAY, vec![], ReportOutcome::Cancelled),
        (
            schedule_cutoff - 60,
            schedule_cutoff,
            vec![PrintWindow {
                weekday: 0,
                start_minute: 0,
                end_minute: 60,
            }],
            ReportOutcome::Deferred,
        ),
    ] {
        let db = Database::new();
        let store = db.store();
        let owner = account(&store, "Owner");
        let printer = printer(&store, &owner, "Desk");
        let mut policy = store.printer_policy(&owner.id, &printer.id).unwrap();
        policy.windows = windows;
        store
            .update_printer_policy(&owner.id, &printer.id, &policy)
            .unwrap();

        let draft = store.create_preview(&owner.id, raster(), created).unwrap();
        let submission = store
            .submit(
                &owner.id,
                &draft,
                &[],
                std::slice::from_ref(&printer.id),
                false,
                "send",
                created,
            )
            .unwrap();
        let id = &submission.deliveries[0].id;
        let request_time = cutoff - 1;
        let device = store.device_printer("Desk", request_time).unwrap();
        assert_eq!(store.claim(&device, request_time).unwrap().unwrap().id, *id);
        store
            .report(&device, id, DIGEST, ReportState::Received, request_time)
            .unwrap();

        let mut writer = store.connect().unwrap();
        let holding_lock = writer
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        holding_lock
            .execute(
                "UPDATE printers SET last_contact=?2 WHERE id=?1",
                rusqlite::params![printer.id, cutoff],
            )
            .unwrap();
        let barrier = Barrier::new(2);
        let result = thread::scope(|scope| {
            let report = scope.spawn(|| {
                barrier.wait();
                store
                    .report_with_clock(&device, id, DIGEST, ReportState::Attempting, || {
                        // The committed contact value stands in for time advancing while the
                        // report waits. Probing the writer lock also tests the ordering when
                        // SQLite grants the report's transaction without making it wait.
                        let mut probe = store.connect().unwrap();
                        let now = probe
                            .query_row(
                                "SELECT last_contact FROM printers WHERE id=?1",
                                [&printer.id],
                                |row| row.get::<_, i64>(0),
                            )
                            .unwrap();
                        assert_eq!(now, cutoff);
                        probe.busy_timeout(Duration::ZERO).unwrap();
                        assert!(matches!(
                            probe.transaction_with_behavior(TransactionBehavior::Immediate),
                            Err(rusqlite::Error::SqliteFailure(error, _))
                                if error.code == ErrorCode::DatabaseBusy
                        ));
                        now
                    })
                    .unwrap()
            });
            barrier.wait();
            holding_lock.commit().unwrap();
            report.join().unwrap()
        });
        assert_eq!(result, expected);
        assert!(
            !store
                .delivery_state(&device, id, DIGEST, cutoff)
                .unwrap()
                .attempted
        );
    }
}

#[test]
fn all_owned_uncertain_deliveries_remain_visible_above_the_recent_limit() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Owner");
    let other = account(&store, "Other");
    let incoming = printer(&store, &owner, "Incoming");
    connect(&store, &owner, &incoming, &other);
    let incoming_id = send(&store, &other, &incoming, "incoming");

    let mut printers = Vec::new();
    let mut recipient_ids = Vec::new();
    let mut own_ids = Vec::new();
    for index in 0..51 {
        let own_name = format!("Own {index}");
        let other_name = format!("Other {index}");
        let own = printer(&store, &owner, &own_name);
        let other = account(&store, &other_name);
        let external = printer(&store, &other, &other_name);
        recipient_ids.push(other.id.clone());
        own_ids.push(own.id.clone());
        connect(&store, &other, &external, &owner);
        printers.push((own.id, own_name));
        printers.push((external.id, other_name));
    }

    let draft = store.create_preview(&owner.id, raster(), NOW).unwrap();
    let submission = store
        .submit(
            &owner.id,
            &draft,
            &recipient_ids,
            &own_ids,
            false,
            "fanout",
            NOW,
        )
        .unwrap();
    printers.push((incoming.id, incoming.name));

    for (_, token) in &printers {
        let device = store.device_printer(token, NOW).unwrap();
        let job = store.claim(&device, NOW).unwrap().unwrap();
        store
            .report(&device, &job.id, DIGEST, ReportState::Received, NOW)
            .unwrap();
        store
            .report(&device, &job.id, DIGEST, ReportState::Attempting, NOW)
            .unwrap();
        store
            .report(&device, &job.id, DIGEST, ReportState::Uncertain, NOW)
            .unwrap();
    }

    let recent = store.recent(&owner.id, NOW).unwrap();
    assert_eq!(recent.len(), 52 + 50);
    assert!(recent[..52].iter().all(|job| job.can_resolve));
    assert!(recent[52..].iter().all(|job| !job.can_resolve));
    assert!(
        recent[..52]
            .iter()
            .any(|job| job.id == incoming_id && job.post_id.is_none())
    );
    let ids = recent
        .iter()
        .map(|job| &job.id)
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(ids.len(), recent.len());
    assert_eq!(submission.deliveries.len(), 102);
}

#[test]
fn myself_uses_selected_receiving_printer_with_or_without_all_connections() {
    let db = Database::new();
    let store = db.store();
    let me = account(&store, "Me");
    let friend = account(&store, "Friend");
    let first = printer(&store, &me, "First");
    let second = printer(&store, &me, "Second");
    let friends_printer = printer(&store, &friend, "Friends");
    connect(&store, &friend, &friends_printer, &me);
    store.set_receiving(&me.id, Some(&second.id)).unwrap();
    let preview = store.create_preview(&me.id, raster(), NOW).unwrap();
    let myself = [me.id.clone()];
    let own = store
        .submit(&me.id, &preview, &myself, &[], false, "myself", NOW)
        .unwrap();
    assert_eq!(own.deliveries.len(), 1);
    assert_eq!(own.deliveries[0].printer_id, second.id);
    assert_ne!(own.deliveries[0].printer_id, first.id);
    let preview = store.create_preview(&me.id, raster(), NOW).unwrap();
    let both = store
        .submit(&me.id, &preview, &myself, &[], true, "everyone", NOW)
        .unwrap();
    assert_eq!(both.deliveries.len(), 2);
    assert!(
        both.deliveries
            .iter()
            .any(|delivery| delivery.printer_id == second.id)
    );
    assert!(
        both.deliveries
            .iter()
            .any(|delivery| delivery.printer_id == friends_printer.id)
    );
}

#[test]
fn person_connection_survives_switching_and_deleting_hardware() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Jo");
    let sender = account(&store, "Friend");
    let stranger = account(&store, "Stranger");
    let invite = store.create_invitation(&owner.id, NOW).unwrap();
    let connected = store
        .accept_invitation(&sender.id, &invite.token, NOW)
        .unwrap();
    assert_eq!(connected.id, owner.id);
    assert_eq!(connected.name, "Jo");
    assert!(!connected.available);
    assert!(store.connections(&owner.id).unwrap().is_empty());
    let first = printer(&store, &owner, "Kitchen");
    let second = printer(&store, &owner, "Studio");
    assert_eq!(
        store.receiving(&owner.id).unwrap().printer_id,
        Some(first.id.clone())
    );
    let draft = store.create_preview(&sender.id, raster(), NOW).unwrap();
    let audience = [owner.id.clone()];
    let original = store
        .submit(&sender.id, &draft, &audience, &[], false, "first", NOW)
        .unwrap();
    assert_eq!(original.deliveries[0].printer_id, first.id);
    assert_eq!(original.deliveries[0].recipient_name, "Jo");
    assert!(store.set_receiving(&stranger.id, Some(&second.id)).is_err());
    store.set_receiving(&owner.id, Some(&second.id)).unwrap();
    let retry = store
        .submit(&sender.id, &draft, &audience, &[], false, "first", NOW)
        .unwrap();
    assert_eq!(retry.deliveries[0].id, original.deliveries[0].id);
    assert_eq!(retry.deliveries[0].printer_id, first.id);
    let draft = store.create_preview(&sender.id, raster(), NOW).unwrap();
    assert!(
        store
            .submit(
                &sender.id,
                &draft,
                &[],
                &[first.id.clone()],
                false,
                "bypass",
                NOW
            )
            .is_err()
    );
    let new = store
        .submit(&sender.id, &draft, &audience, &[], false, "second", NOW)
        .unwrap();
    assert_eq!(new.deliveries[0].printer_id, second.id);
    // The old queue remains authorised by the person-level permission.
    let old_device = store.device_printer("Kitchen", NOW).unwrap();
    assert_eq!(
        store.claim(&old_device, NOW).unwrap().unwrap().id,
        original.deliveries[0].id
    );
    store
        .update_grant(&owner.id, &sender.id, false, NOW)
        .unwrap();
    assert!(
        store
            .recent(&sender.id, NOW)
            .unwrap()
            .iter()
            .all(|job| job.state == "cancelled")
    );
    store
        .update_grant(&owner.id, &sender.id, true, NOW)
        .unwrap();
    let pending_invite = store.create_invitation(&owner.id, NOW).unwrap();
    store.delete_printer(&owner.id, &second.id, NOW).unwrap();
    assert!(store.receiving(&owner.id).unwrap().printer_id.is_none());
    assert_eq!(store.connections(&sender.id).unwrap()[0].id, owner.id);
    assert!(!store.connections(&sender.id).unwrap()[0].available);
    assert!(
        store
            .inspect_invitation(&pending_invite.token, NOW)
            .unwrap()
            .is_some()
    );
    let draft = store.create_preview(&sender.id, raster(), NOW).unwrap();
    assert!(
        store
            .submit(
                &sender.id,
                &draft,
                &audience,
                &[],
                false,
                "unavailable",
                NOW
            )
            .is_err()
    );
    store.set_receiving(&owner.id, Some(&first.id)).unwrap();
    assert!(
        store
            .submit(&sender.id, &draft, &audience, &[], false, "restored", NOW)
            .is_ok()
    );
}

#[test]
fn all_connections_delivers_once_per_person_and_skips_people_without_a_printer() {
    let db = Database::new();
    let store = db.store();
    let sender = account(&store, "Sender");
    let owner = account(&store, "Recipient");
    let waiting = account(&store, "Waiting");
    let first = printer(&store, &owner, "One");
    let second = printer(&store, &owner, "Two");
    for person in [&owner, &waiting] {
        let invite = store.create_invitation(&person.id, NOW).unwrap();
        store
            .accept_invitation(&sender.id, &invite.token, NOW)
            .unwrap();
    }
    store.set_receiving(&owner.id, Some(&second.id)).unwrap();
    let draft = store.create_preview(&sender.id, raster(), NOW).unwrap();
    let sent = store
        .submit(&sender.id, &draft, &[], &[], true, "all", NOW)
        .unwrap();
    assert_eq!(sent.deliveries.len(), 1);
    assert_eq!(sent.deliveries[0].printer_id, second.id);
    assert_ne!(sent.deliveries[0].printer_id, first.id);
    assert_eq!(store.connections(&sender.id).unwrap().len(), 2);
}

#[test]
fn migration_preserves_accounts_invitations_blocks_and_device_credentials() {
    let db = Database::new();
    let old = Connection::open(db.path()).unwrap();
    old.execute_batch(include_str!("fixtures/schema_v3.sql"))
        .unwrap();
    old.pragma_update(None, "user_version", 3).unwrap();
    old.execute_batch("INSERT INTO accounts VALUES ('owner','issuer','owner','Owner'),
        ('sender','issuer','sender','Sender'), ('single','issuer','single','Single');
        INSERT INTO printers(id,owner_id,name) VALUES ('one','owner','One'),('two','owner','Two'),('single-printer','single','Only');
        INSERT INTO grants VALUES ('one','sender',1),('two','sender',0),('single-printer','sender',1);").unwrap();
    old.execute(
        "UPDATE printers SET token_digest=?1 WHERE id='single-printer'",
        [Sha256::digest("old-device").as_slice()],
    )
    .unwrap();
    let token = "a".repeat(64);
    old.execute("INSERT INTO invitations(id,printer_id,token_digest,created,expires) VALUES ('invite','one',?1,?2,?3)",
        params![Sha256::digest(&token).as_slice(), NOW, NOW+DAY]).unwrap();
    drop(old);
    let store = db.store();
    assert_eq!(store.grants("owner").unwrap().len(), 1);
    assert!(!store.grants("owner").unwrap()[0].allowed);
    assert!(store.receiving("owner").unwrap().printer_id.is_none());
    assert_eq!(
        store.receiving("single").unwrap().printer_id.as_deref(),
        Some("single-printer")
    );
    assert_eq!(store.connections("sender").unwrap()[0].id, "single");
    assert_eq!(
        store
            .inspect_invitation(&token, NOW)
            .unwrap()
            .unwrap()
            .owner_name,
        "Owner"
    );
    assert!(store.accept_invitation("sender", &token, NOW).is_err());
    assert!(store.device_printer("old-device", NOW).is_ok());
    assert_eq!(
        store
            .connect()
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        super::SCHEMA_VERSION
    );
    assert!(
        store
            .connect()
            .unwrap()
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query([])
            .unwrap()
            .next()
            .unwrap()
            .is_none()
    );
    drop(store);
    assert!(db.store().ready().is_ok());
}

#[test]
fn adding_hardware_does_not_override_a_deliberate_receiving_choice() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Owner");
    let first = printer(&store, &owner, "First");
    store.set_receiving(&owner.id, None).unwrap();
    let second = printer(&store, &owner, "Second");
    assert!(store.receiving(&owner.id).unwrap().printer_id.is_none());
    store.set_receiving(&owner.id, Some(&second.id)).unwrap();
    store.delete_printer(&owner.id, &first.id, NOW).unwrap();
    assert_eq!(
        store.receiving(&owner.id).unwrap().printer_id,
        Some(second.id)
    );
}

#[test]
fn migration_cancels_newly_blocked_queue_and_preserves_legacy_retry_evidence() {
    let db = Database::new();
    let old = Connection::open(db.path()).unwrap();
    old.execute_batch(include_str!("fixtures/schema_v3.sql"))
        .unwrap();
    old.pragma_update(None, "user_version", 3).unwrap();
    old.execute_batch("INSERT INTO accounts VALUES ('owner','issuer','owner','Owner'),('sender','issuer','sender','Sender');
        INSERT INTO printers(id,owner_id,name) VALUES ('one','owner','One'),('two','owner','Two');
        INSERT INTO grants VALUES ('one','sender',1),('two','sender',0);").unwrap();
    let legacy = serde_json::json!({"post_id":"post", "deliveries":[{
        "id":"delivery", "post_id":"post", "printer_id":"one", "printer_name":"One",
        "author_name":"Sender", "created":NOW, "expires":NOW+DAY, "state":"queued",
        "detail":"", "can_cancel":true, "can_resolve":false
    }]});
    let digest = Sha256::digest(serde_json::to_vec(&("post", false, vec!["one"])).unwrap());
    old.execute("INSERT INTO posts(id,author_id,created,height,sha256,raster,idempotency_key,request_digest,submission)
        VALUES ('post','sender',?1,1,?2,?3,'old-key',?4,?5)",
        params![NOW,DIGEST,raster().bytes,digest.as_slice(),legacy.to_string()]).unwrap();
    old.execute("INSERT INTO deliveries(id,post_id,printer_id,created,expires,state) VALUES ('delivery','post','one',?1,?2,'queued')",
        params![NOW,NOW+DAY]).unwrap();
    drop(old);
    let store = db.store();
    assert_eq!(store.recent("sender", NOW).unwrap()[0].state, "cancelled");
    let retry = store
        .submit(
            "sender",
            "post",
            &[],
            &["one".into()],
            false,
            "old-key",
            NOW,
        )
        .unwrap();
    assert_eq!(retry.deliveries.len(), 1);
    assert_eq!(retry.deliveries[0].id, "delivery");
    assert_eq!(retry.deliveries[0].state, "queued"); // Original submission receipt, not a fresh delivery.
    assert!(
        store
            .submit(
                "sender",
                "post",
                &["owner".into()],
                &[],
                false,
                "old-key",
                NOW
            )
            .is_err()
    );
    assert_eq!(
        store
            .connect()
            .unwrap()
            .query_row("SELECT count(*) FROM deliveries", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn event_readiness_tracks_eligibility_without_claiming_work() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Owner");
    let printer = printer(&store, &owner, "Desk");
    let device = store.device_printer("Desk", NOW).unwrap();

    assert!(!store.has_claimable_delivery(&device, NOW).unwrap());
    let id = send(&store, &owner, &printer, "event-ready");
    assert!(store.has_claimable_delivery(&device, NOW).unwrap());

    // Readiness is a hint, not a reservation: the normal claim path still owns the transition.
    let connection = store.connect().unwrap();
    let claimed: bool = connection
        .query_row("SELECT claimed FROM deliveries WHERE id=?1", [&id], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(!claimed);

    let mut policy = store.printer_policy(&owner.id, &printer.id).unwrap();
    policy.paused = true;
    store
        .update_printer_policy(&owner.id, &printer.id, &policy)
        .unwrap();
    assert!(!store.has_claimable_delivery(&device, NOW).unwrap());

    // A revocation is observed by the read-only event check and stops further notifications.
    store.delete_printer(&owner.id, &printer.id, NOW).unwrap();
    assert!(store.has_claimable_delivery(&device, NOW).is_err());
}

#[test]
fn event_readiness_rechecks_schedule_and_rate_limit_expiry() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Owner");
    let printer = printer(&store, &owner, "Desk");
    let mut policy = store.printer_policy(&owner.id, &printer.id).unwrap();
    policy.windows = [6, 0]
        .into_iter()
        .map(|weekday| PrintWindow {
            weekday,
            start_minute: 22 * 60,
            end_minute: 23 * 60,
        })
        .collect();
    policy.per_sender_limit = Some(1);
    store
        .update_printer_policy(&owner.id, &printer.id, &policy)
        .unwrap();

    let before_window = utc(1, 4, 21, 59);
    let opening = utc(1, 4, 22, 0);
    let device = store.device_printer("Desk", before_window).unwrap();
    let make_delivery = |key: &str, created: i64| {
        let draft = store.create_preview(&owner.id, raster(), created).unwrap();
        store
            .submit(
                &owner.id,
                &draft,
                &[],
                std::slice::from_ref(&printer.id),
                false,
                key,
                created,
            )
            .unwrap()
            .deliveries[0]
            .id
            .clone()
    };
    let first = make_delivery("first-window-job", before_window);
    assert!(
        !store
            .has_claimable_delivery(&device, before_window)
            .unwrap()
    );
    assert!(store.has_claimable_delivery(&device, opening).unwrap());

    assert_eq!(store.claim(&device, opening).unwrap().unwrap().id, first);
    store
        .report(&device, &first, DIGEST, ReportState::Received, opening)
        .unwrap();
    store
        .report(&device, &first, DIGEST, ReportState::Attempting, opening)
        .unwrap();
    store
        .report(&device, &first, DIGEST, ReportState::Sent, opening)
        .unwrap();

    let second = make_delivery("second-window-job", opening + 60);
    assert!(
        !store
            .has_claimable_delivery(&device, opening + 120)
            .unwrap()
    );
    assert!(
        store
            .has_claimable_delivery(&device, opening + DAY)
            .unwrap()
    );
    assert_eq!(
        store.claim(&device, opening + DAY).unwrap().unwrap().id,
        second
    );
}

#[test]
fn receiver_setup_is_one_use_retryable_and_does_not_replace_receiving() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Owner");
    let other = account(&store, "Other");
    let setup = store
        .create_receiver_setup(&owner.id, " Kitchen ", NOW)
        .unwrap();
    assert!(store.printers(&owner.id).unwrap().is_empty());
    assert!(
        store
            .receiver_setup(&other.id, &setup.setup.id, NOW)
            .is_err()
    );
    assert!(
        store
            .cancel_receiver_setup(&other.id, &setup.setup.id, NOW)
            .is_err()
    );
    let token = "a".repeat(64);
    let printer = store
        .redeem_receiver_setup(&setup.code, &token, NOW)
        .unwrap();
    assert_eq!(printer.name, "Kitchen");
    assert_eq!(
        store.receiving(&owner.id).unwrap().printer_id,
        Some(printer.id.clone())
    );
    assert_eq!(
        store
            .redeem_receiver_setup(&setup.code, &token, NOW + 1)
            .unwrap()
            .id,
        printer.id
    );
    assert!(
        store
            .redeem_receiver_setup(&setup.code, &"b".repeat(64), NOW + 1)
            .is_err()
    );
    assert_eq!(
        store
            .receiver_setup(&owner.id, &setup.setup.id, NOW + 1)
            .unwrap()
            .state,
        "linked"
    );
    assert!(
        store
            .cancel_receiver_setup(&owner.id, &setup.setup.id, NOW + 1)
            .is_err()
    );
    let second = store
        .create_receiver_setup(&owner.id, "Desk", NOW + 2)
        .unwrap();
    assert!(
        store
            .redeem_receiver_setup(&second.code, &token, NOW + 2)
            .is_err()
    );
    store
        .redeem_receiver_setup(&second.code, &"b".repeat(64), NOW + 2)
        .unwrap();
    assert_eq!(
        store.receiving(&owner.id).unwrap().printer_id,
        Some(printer.id.clone())
    );
    store
        .delete_printer(&owner.id, &printer.id, NOW + 3)
        .unwrap();
    assert!(
        store
            .redeem_receiver_setup(&setup.code, &token, NOW + 3)
            .is_err()
    );
}

#[test]
fn receiver_setup_expires_cancels_and_starting_again_invalidates_previous_code() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Owner");
    let first = store.create_receiver_setup(&owner.id, "Desk", NOW).unwrap();
    let setup = store
        .create_receiver_setup(&owner.id, "Desk", NOW + 1)
        .unwrap();
    let token = "a".repeat(64);
    assert!(
        store
            .redeem_receiver_setup(&first.code, &token, NOW + 1)
            .is_err()
    );
    assert!(
        store
            .redeem_receiver_setup(&setup.code, &token, setup.setup.expires)
            .is_err()
    );
    assert_eq!(
        store
            .receiver_setup(&owner.id, &setup.setup.id, setup.setup.expires)
            .unwrap()
            .state,
        "expired"
    );
    let setup = store
        .create_receiver_setup(&owner.id, "Desk", NOW + 2)
        .unwrap();
    store
        .cancel_receiver_setup(&owner.id, &setup.setup.id, NOW + 3)
        .unwrap();
    assert!(
        store
            .redeem_receiver_setup(&setup.code, &token, NOW + 4)
            .is_err()
    );
    assert_eq!(
        store
            .receiver_setup(&owner.id, &setup.setup.id, NOW + 4)
            .unwrap()
            .state,
        "cancelled"
    );
    assert!(store.printers(&owner.id).unwrap().is_empty());
}

#[test]
fn receiver_setup_redemption_is_atomic_across_receivers() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Owner");
    let setup = store.create_receiver_setup(&owner.id, "Desk", NOW).unwrap();
    let barrier = std::sync::Arc::new(Barrier::new(2));
    let threads: Vec<_> = ["a", "b"]
        .into_iter()
        .map(|digit| {
            let store = store.clone();
            let code = setup.code.clone();
            let barrier = barrier.clone();
            thread::spawn(move || {
                barrier.wait();
                store
                    .redeem_receiver_setup(&code, &digit.repeat(64), NOW)
                    .is_ok()
            })
        })
        .collect();
    assert_eq!(
        threads
            .into_iter()
            .map(|t| usize::from(t.join().unwrap()))
            .sum::<usize>(),
        1
    );
    assert_eq!(store.printers(&owner.id).unwrap().len(), 1);
}

#[test]
fn receiver_setup_migrates_v4_without_changing_existing_printers() {
    let db = Database::new();
    let old = Connection::open(db.path()).unwrap();
    old.execute_batch(include_str!("schema.sql")).unwrap();
    old.pragma_update(None, "user_version", 4).unwrap();
    old.execute(
        "INSERT INTO accounts VALUES ('owner','issuer','subject','Owner')",
        [],
    )
    .unwrap();
    let digest: [u8; 32] = Sha256::digest(b"existing-device").into();
    old.execute("INSERT INTO printers(id,owner_id,name,token_digest) VALUES('printer','owner','Kitchen',?1)", [digest]).unwrap();
    old.execute("INSERT INTO receiving VALUES('owner','printer')", [])
        .unwrap();
    drop(old);
    let store = db.store();
    assert!(store.device_printer("existing-device", NOW).is_ok());
    assert_eq!(
        store.receiving("owner").unwrap().printer_id.as_deref(),
        Some("printer")
    );
    let setup = store.create_receiver_setup("owner", "Desk", NOW).unwrap();
    store
        .redeem_receiver_setup(&setup.code, &"a".repeat(64), NOW)
        .unwrap();
    assert_eq!(
        store.receiving("owner").unwrap().printer_id.as_deref(),
        Some("printer")
    );
    assert_eq!(db.store().printers("owner").unwrap().len(), 2);
}

#[test]
fn receiver_initiates_pairing_without_creating_unowned_printers() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Owner");
    let other = account(&store, "Other");
    let token = "a".repeat(64);
    let claim = "b".repeat(64);
    store
        .register_receiver_pairing(&token, &claim, NOW)
        .unwrap();
    assert!(store.printers(&owner.id).unwrap().is_empty());
    assert!(!store.receiver_pairing_ready(&token, NOW).unwrap());
    assert!(store.device_printer(&token, NOW).is_err());
    store
        .register_receiver_pairing(&token, &claim, NOW + 1)
        .unwrap();
    assert!(
        store
            .register_receiver_pairing(&token, &"c".repeat(64), NOW + 1)
            .is_err()
    );
    assert!(
        store
            .register_receiver_pairing(&"c".repeat(64), &claim, NOW + 1)
            .is_err()
    );
    let printer = store
        .claim_receiver_pairing(&owner.id, &claim, "Desk", NOW + 2)
        .unwrap();
    assert!(store.receiver_pairing_ready(&token, NOW + 2).unwrap());
    let existing = store
        .linked_receiver_pairing(&owner.id, &claim)
        .unwrap()
        .unwrap();
    assert_eq!(existing.id, printer.id);
    assert_eq!(existing.name, "Desk");
    assert!(
        store
            .linked_receiver_pairing(&other.id, &claim)
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .linked_receiver_pairing(&owner.id, &"f".repeat(64))
            .unwrap()
            .is_none()
    );

    assert_eq!(
        store
            .claim_receiver_pairing(&owner.id, &claim, "Ignored retry name", NOW + 3)
            .unwrap()
            .id,
        printer.id
    );
    assert!(
        store
            .claim_receiver_pairing(&other.id, &claim, "Hijack", NOW + 3)
            .is_err()
    );
    assert_eq!(
        store.receiving(&owner.id).unwrap().printer_id,
        Some(printer.id.clone())
    );
    store
        .delete_printer(&owner.id, &printer.id, NOW + 4)
        .unwrap();
    assert!(
        store
            .register_receiver_pairing(&token, &claim, NOW + 5)
            .is_err()
    );
    assert!(store.receiver_pairing_ready(&token, NOW + 5).is_err());
    assert!(
        store
            .claim_receiver_pairing(&owner.id, &claim, "Revive", NOW + 5)
            .is_err()
    );
}

#[test]
fn pairing_link_expiry_and_competing_accounts_are_atomic() {
    let db = Database::new();
    let store = db.store();
    let owner = account(&store, "Owner");
    let other = account(&store, "Other");
    let token = "a".repeat(64);
    let claim = "b".repeat(64);
    assert!(
        store
            .register_receiver_pairing(&token, &token, NOW)
            .is_err()
    );
    store
        .register_receiver_pairing(&token, &claim, NOW)
        .unwrap();
    assert!(
        store
            .claim_receiver_pairing(&owner.id, &claim, "Desk", NOW + 1800)
            .is_err()
    );
    assert!(store.receiver_pairing_ready(&token, NOW + 1800).is_err());
    // Only the receiver's credential can renew the link after returning to setup.
    store
        .register_receiver_pairing(&token, &claim, NOW + 1801)
        .unwrap();
    let barrier = std::sync::Arc::new(Barrier::new(2));
    let threads: Vec<_> = [owner, other]
        .into_iter()
        .map(|owner| {
            let store = store.clone();
            let barrier = barrier.clone();
            let claim = claim.clone();
            thread::spawn(move || {
                barrier.wait();
                store
                    .claim_receiver_pairing(&owner.id, &claim, "Desk", NOW + 1802)
                    .is_ok()
            })
        })
        .collect();
    assert_eq!(
        threads
            .into_iter()
            .map(|t| usize::from(t.join().unwrap()))
            .sum::<usize>(),
        1
    );
}

#[test]
fn account_deletion_erases_content_revokes_access_and_preserves_other_deliveries() {
    let db = Database::new();
    let store = db.store();
    let erased = account(&store, "Erased person");
    let sender = account(&store, "Sender");
    let other = account(&store, "Other recipient");
    let erased_printer = printer(&store, &erased, "Erased printer");
    let sender_printer = printer(&store, &sender, "Sender printer");
    let other_printer = printer(&store, &other, "Other printer");
    connect(&store, &erased, &erased_printer, &sender);
    connect(&store, &sender, &sender_printer, &erased);
    connect(&store, &other, &other_printer, &sender);
    let invitation = store.create_invitation(&erased.id, NOW).unwrap();
    let setup = store
        .create_receiver_setup(&erased.id, "Erased setup", NOW)
        .unwrap();
    let pair_token = "a".repeat(64);
    let pair_claim = "b".repeat(64);
    store
        .register_receiver_pairing(&pair_token, &pair_claim, NOW)
        .unwrap();
    store
        .claim_receiver_pairing(&erased.id, &pair_claim, "Erased pairing", NOW)
        .unwrap();

    let pending_preview = store.create_preview(&erased.id, raster(), NOW).unwrap();
    let attempted = send(&store, &erased, &sender_printer, "erased-attempt");
    let queued = send(&store, &erased, &sender_printer, "erased-queue");
    let sender_device = store.device_printer("Sender printer", NOW).unwrap();
    let erased_device = store.device_printer("Erased printer", NOW).unwrap();
    assert_eq!(
        store.claim(&sender_device, NOW).unwrap().unwrap().id,
        attempted
    );
    assert_eq!(
        store
            .report(
                &sender_device,
                &attempted,
                DIGEST,
                ReportState::Received,
                NOW
            )
            .unwrap(),
        ReportOutcome::Accepted
    );
    assert_eq!(
        store
            .report(
                &sender_device,
                &attempted,
                DIGEST,
                ReportState::Attempting,
                NOW
            )
            .unwrap(),
        ReportOutcome::Authorised
    );

    let sender_preview = store.create_preview(&sender.id, raster(), NOW).unwrap();
    let recipients = [erased.id.clone(), other.id.clone()];
    let send_to_both = |store: &Store| {
        store
            .submit(
                &sender.id,
                &sender_preview,
                &recipients,
                &[],
                false,
                "fanout",
                NOW,
            )
            .unwrap()
    };
    let original = send_to_both(&store);
    let incoming = original
        .deliveries
        .iter()
        .find(|job| job.printer_id == erased_printer.id)
        .unwrap();
    let surviving = original
        .deliveries
        .iter()
        .find(|job| job.printer_id == other_printer.id)
        .unwrap();
    assert_eq!(
        store.claim(&erased_device, NOW).unwrap().unwrap().id,
        incoming.id
    );
    assert_eq!(
        store
            .report(
                &erased_device,
                &incoming.id,
                DIGEST,
                ReportState::Received,
                NOW
            )
            .unwrap(),
        ReportOutcome::Accepted
    );

    store
        .delete_identity("https://identity.example", &erased.name, NOW + 1)
        .unwrap();
    drop(store);
    let store = db.store();

    let jobs = store.recent(&sender.id, NOW + 2).unwrap();
    let cancelled = jobs.iter().find(|job| job.id == incoming.id).unwrap();
    assert_eq!(cancelled.state, "cancelled");
    assert_eq!(cancelled.recipient_name, "Deleted account");
    assert_eq!(cancelled.printer_name, "Deleted printer");
    let uncertain = jobs.iter().find(|job| job.id == attempted).unwrap();
    assert_eq!(uncertain.state, "uncertain");
    assert_eq!(uncertain.author_name, "Deleted account");
    assert!(uncertain.can_resolve);
    let retry = send_to_both(&store);
    let redacted = retry
        .deliveries
        .iter()
        .find(|job| job.id == incoming.id)
        .unwrap();
    assert_eq!(redacted.recipient_name, "Deleted account");
    assert_eq!(redacted.printer_name, "Deleted printer");
    let unchanged = retry
        .deliveries
        .iter()
        .find(|job| job.id == surviving.id)
        .unwrap();
    assert_eq!(unchanged.recipient_name, other.name);
    assert_eq!(unchanged.printer_name, other_printer.name);
    assert_eq!(unchanged.state, surviving.state);
    assert!(
        store
            .raster(&sender.id, &original.post_id, NOW + 2)
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .raster(&erased.id, &pending_preview, NOW + 2)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .delivery_state(&sender_device, &queued, DIGEST, NOW + 2)
            .unwrap()
            .state,
        "cancelled"
    );
    assert_eq!(
        store
            .report(
                &sender_device,
                &queued,
                DIGEST,
                ReportState::Attempting,
                NOW + 2
            )
            .unwrap(),
        ReportOutcome::Cancelled
    );
    assert_eq!(
        store
            .report(
                &sender_device,
                &attempted,
                DIGEST,
                ReportState::Uncertain,
                NOW + 2
            )
            .unwrap(),
        ReportOutcome::Accepted
    );
    assert!(store.claim(&sender_device, NOW + 2).unwrap().is_none());
    let other_device = store.device_printer("Other printer", NOW + 2).unwrap();
    assert_eq!(
        store.claim(&other_device, NOW + 2).unwrap().unwrap().id,
        surviving.id
    );
    assert!(store.claim(&erased_device, NOW + 2).is_err());
    assert!(store.device_printer("Erased printer", NOW + 2).is_err());
    assert!(store.device_printer(&pair_token, NOW + 2).is_err());
    assert!(store.receiver_pairing_ready(&pair_token, NOW + 2).is_err());
    assert!(
        store
            .redeem_receiver_setup(&setup.code, &"c".repeat(64), NOW + 2)
            .is_err()
    );
    assert!(
        store
            .inspect_invitation(&invitation.token, NOW + 2)
            .unwrap()
            .is_none()
    );
    assert!(store.receiving(&erased.id).unwrap().printer_id.is_none());
    assert!(store.grants(&sender.id).unwrap().is_empty());
    assert_eq!(store.connections(&sender.id).unwrap()[0].id, other.id);

    let connection = store.connect().unwrap();
    let remaining_authored_content: bool = connection
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM posts WHERE author_id=?1 AND (
                    raster IS NOT NULL OR sha256<>'' OR height<>0
                    OR submission IS NOT NULL OR request_digest<>zeroblob(32)
                )
             )",
            [&erased.id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!remaining_authored_content);
    let evidence: (String, String, i64) = connection
        .query_row(
            "SELECT issuer, subject, deleted FROM accounts WHERE id=?1",
            [&erased.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(evidence, (String::new(), erased.id.clone(), NOW + 1));
    assert_eq!(
        store
            .upsert_identity(
                "https://identity.example",
                &erased.name,
                "Changed display name"
            )
            .unwrap_err()
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        store
            .create_preview(&erased.id, raster(), NOW + 2)
            .unwrap_err()
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        store
            .create_receiver_setup(&erased.id, "New setup", NOW + 2)
            .unwrap_err()
            .status,
        StatusCode::UNAUTHORIZED
    );
}

#[test]
fn identity_without_a_warmpost_account_stays_deleted_across_retries() {
    let db = Database::new();
    let store = db.store();
    store.delete_identity("issuer", "subject", NOW).unwrap();
    drop(store);
    let store = db.store();
    store.delete_identity("issuer", "subject", NOW + 1).unwrap();
    assert_eq!(
        store
            .upsert_identity("issuer", "subject", "First sign-in")
            .unwrap_err()
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert!(
        store
            .upsert_identity("other-issuer", "subject", "First sign-in")
            .is_ok()
    );
    assert_eq!(
        store
            .connect()
            .unwrap()
            .query_row("SELECT deleted FROM deleted_identities", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        NOW
    );
}

#[test]
fn expired_deletion_history_closes_receiver_journals_and_preserves_other_receipts() {
    let db = Database::new();
    let store = db.store();
    let erased = account(&store, "Erased person");
    let sender = account(&store, "Sender");
    let other = account(&store, "Other recipient");
    let erased_printer = printer(&store, &erased, "Erased printer");
    let sender_printer = printer(&store, &sender, "Sender printer");
    let other_printer = printer(&store, &other, "Other printer");
    connect(&store, &sender, &sender_printer, &erased);
    connect(&store, &erased, &erased_printer, &sender);
    connect(&store, &other, &other_printer, &sender);

    let old_delivery = send(&store, &erased, &sender_printer, "old-delivery");
    let only_erased_destination = send(&store, &sender, &erased_printer, "only-erased");
    let sender_device = store.device_printer("Sender printer", NOW).unwrap();
    assert_eq!(
        store.claim(&sender_device, NOW).unwrap().unwrap().id,
        old_delivery
    );
    assert_eq!(
        store
            .report(
                &sender_device,
                &old_delivery,
                DIGEST,
                ReportState::Received,
                NOW
            )
            .unwrap(),
        ReportOutcome::Accepted
    );

    let preview = store.create_preview(&sender.id, raster(), NOW).unwrap();
    let recipients = [erased.id.clone(), other.id.clone()];
    let repeat = |now| {
        store
            .submit(
                &sender.id,
                &preview,
                &recipients,
                &[],
                false,
                "two-recipients",
                now,
            )
            .unwrap()
    };
    let receipt = repeat(NOW);
    assert_eq!(receipt.deliveries.len(), 2);
    let retained_delivery = receipt
        .deliveries
        .iter()
        .find(|delivery| delivery.printer_id == other_printer.id)
        .unwrap();

    let deleted = NOW + DAY;
    let cutoff = deleted + super::account::DELETED_HISTORY_LIFETIME;
    store
        .delete_identity("https://identity.example", &erased.name, deleted)
        .unwrap();
    store.cleanup(cutoff - 1).unwrap();
    assert_eq!(repeat(cutoff - 1).deliveries.len(), 2);
    assert_eq!(
        store
            .report(
                &sender_device,
                &old_delivery,
                DIGEST,
                ReportState::Attempting,
                cutoff - 1
            )
            .unwrap(),
        ReportOutcome::Cancelled
    );
    let recent_preview = store
        .create_preview(&sender.id, raster(), cutoff - 1)
        .unwrap();
    let send_recent = || {
        store
            .submit(
                &sender.id,
                &recent_preview,
                &[other.id.clone()],
                &[],
                false,
                "recent",
                cutoff,
            )
            .unwrap()
    };
    let recent_receipt = send_recent();

    store.cleanup(cutoff).unwrap();
    store.cleanup(cutoff + 1).unwrap();
    assert_eq!(
        store
            .report(
                &sender_device,
                &old_delivery,
                DIGEST,
                ReportState::Attempting,
                cutoff
            )
            .unwrap_err()
            .status,
        StatusCode::NOT_FOUND
    );
    // The device status route returns “unrelated” for this result so a
    // receiver with the old journal record can close it and move on.
    assert_eq!(
        store
            .delivery_state(&sender_device, &old_delivery, DIGEST, cutoff)
            .unwrap_err()
            .status,
        StatusCode::NOT_FOUND
    );
    let receipt = repeat(cutoff);
    assert_eq!(receipt.deliveries.len(), 1);
    assert_eq!(receipt.deliveries[0].id, retained_delivery.id);
    assert_eq!(receipt.deliveries[0].state, retained_delivery.state);
    assert_eq!(
        send_recent().deliveries[0].id,
        recent_receipt.deliveries[0].id
    );
    assert!(
        store
            .raster(&sender.id, &recent_receipt.post_id, cutoff)
            .unwrap()
            .is_some()
    );

    let connection = store.connect().unwrap();
    let retained = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM accounts WHERE id=?1)
                 OR EXISTS(SELECT 1 FROM printers WHERE id=?2)
                 OR EXISTS(SELECT 1 FROM posts WHERE author_id=?1 OR idempotency_key='only-erased')
                 OR EXISTS(SELECT 1 FROM deliveries WHERE id=?3)",
            params![erased.id, erased_printer.id, only_erased_destination],
            |row| row.get::<_, bool>(0),
        )
        .unwrap();
    assert!(!retained);
    assert_eq!(
        store
            .upsert_identity("https://identity.example", &erased.name, "Still deleted")
            .unwrap_err()
            .status,
        StatusCode::UNAUTHORIZED
    );
}
