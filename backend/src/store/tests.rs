use std::{fs, path::PathBuf, sync::Barrier, thread, time::Duration};

use axum::http::StatusCode;
use chrono::{TimeZone, Utc};
use rusqlite::{Connection, ErrorCode, TransactionBehavior};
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

fn connect(store: &Store, owner: &Account, printer: &Printer, sender: &Account) {
    let invite = store
        .create_invitation(&owner.id, &printer.id, NOW)
        .unwrap();
    store
        .accept_invitation(&sender.id, &invite.token, NOW)
        .unwrap();
}

fn send(store: &Store, sender: &Account, printer: &Printer, key: &str) -> String {
    let draft = store.create_preview(&sender.id, raster(), NOW).unwrap();
    store
        .submit(
            &sender.id,
            &draft,
            std::slice::from_ref(&printer.id),
            false,
            key,
            NOW,
        )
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
            .submit(&alex.id, &draft, &[device.id], false, "key", NOW)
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
    let printer = printer(&store, &owner, "Desk");
    let invite = store
        .create_invitation(&owner.id, &printer.id, NOW)
        .unwrap();
    let view = store
        .inspect_invitation(&invite.token, NOW)
        .unwrap()
        .unwrap();
    assert_eq!(view.printer_name, "Desk");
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
        printer.id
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
        .update_grant(&owner.id, &printer.id, &winner.id, false, NOW)
        .unwrap();
    let replacement = store
        .create_invitation(&owner.id, &printer.id, NOW)
        .unwrap();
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
        .update_grant(&owner.id, &printer.id, &winner.id, true, NOW)
        .unwrap();
    assert_eq!(
        store
            .accept_invitation(&winner.id, &invite.token, NOW)
            .unwrap()
            .id,
        printer.id
    );
    assert_eq!(
        store
            .accept_invitation(&winner.id, &replacement.token, NOW)
            .unwrap()
            .id,
        printer.id
    );
    assert_eq!(store.connections(&winner.id).unwrap().len(), 1);

    let stale = store
        .create_invitation(&owner.id, &printer.id, NOW)
        .unwrap();
    assert!(
        store
            .accept_invitation(&loser.id, &stale.token, stale.invitation.expires)
            .is_err()
    );
    let cancelled = store
        .create_invitation(&owner.id, &printer.id, NOW)
        .unwrap();
    store
        .cancel_invitation(&owner.id, &printer.id, &cancelled.invitation.id, NOW)
        .unwrap();
    assert!(
        store
            .accept_invitation(&loser.id, &cancelled.token, NOW)
            .is_err()
    );
    assert_eq!(
        store
            .invitations(&owner.id, &printer.id, NOW)
            .unwrap()
            .len(),
        4
    );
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
        .submit(&author.id, &draft, &[], true, "all", NOW)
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
    store
        .update_grant(&two.id, &second.id, &author.id, false, NOW)
        .unwrap();
    assert!(
        store
            .recent(&author.id, NOW)
            .unwrap()
            .iter()
            .any(|job| job.state == "cancelled")
    );
    let retry = store
        .submit(&author.id, &draft, &[], true, "all", NOW + 10)
        .unwrap();
    assert_eq!(
        serde_json::to_string(&original).unwrap(),
        serde_json::to_string(&retry).unwrap()
    );

    let explicit_draft = store.create_preview(&author.id, raster(), NOW).unwrap();
    let bad_targets = [first.id.clone(), second.id];
    assert_eq!(
        store
            .submit(
                &author.id,
                &explicit_draft,
                &bad_targets,
                false,
                "selected",
                NOW
            )
            .unwrap_err()
            .status,
        StatusCode::CONFLICT
    );
    assert_eq!(store.recent(&author.id, NOW).unwrap().len(), 2);
    let targets = [first.id.clone(), third.id.clone(), first.id.clone()];
    let explicit = store
        .submit(
            &author.id,
            &explicit_draft,
            &targets,
            false,
            "selected",
            NOW,
        )
        .unwrap();
    assert_eq!(explicit.deliveries.len(), 2);
    let reordered = [third.id, first.id];
    assert!(
        store
            .submit(
                &author.id,
                &explicit_draft,
                &reordered,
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
        .submit(&owner.id, &draft, &targets, false, "outbox", NOW)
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
        .submit(&owner.id, &draft, &targets, false, "outbox", expiry)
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
        .update_grant(&owner.id, &printer.id, &sender.id, false, NOW)
        .unwrap();
    assert_eq!(
        store
            .report(&device, &cancelled, DIGEST, ReportState::Attempting, NOW)
            .unwrap(),
        ReportOutcome::Cancelled
    );
    store
        .update_grant(&owner.id, &printer.id, &sender.id, true, NOW)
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
        .update_grant(&owner.id, &printer.id, &sender.id, false, NOW)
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
    let invite = store
        .create_invitation(&owner.id, &printer.id, NOW)
        .unwrap();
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
            .is_none()
    );
    assert!(store.connections(&sender.id).unwrap().is_empty());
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
    for index in 0..51 {
        let own_name = format!("Own {index}");
        let other_name = format!("Other {index}");
        let own = printer(&store, &owner, &own_name);
        let external = printer(&store, &other, &other_name);
        connect(&store, &other, &external, &owner);
        printers.push((own.id, own_name));
        printers.push((external.id, other_name));
    }

    let draft = store.create_preview(&owner.id, raster(), NOW).unwrap();
    let destinations = printers
        .iter()
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    let submission = store
        .submit(&owner.id, &draft, &destinations, false, "fanout", NOW)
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
