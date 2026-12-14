use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::signature::{Ed25519KeyPair, KeyPair};

use super::*;

const RECEIVER: &str = "e20e01249c4bd43bec225a2af2d7a96b4949db8ab258938771ee4ba9fbad71e74";
const OPERATOR: &str = "wp_ota_877dcc9a6cf2a13e4865908f9740e804ebdb4921aa55bb6ec9bb86a01fa8ef47";
const RELEASES: &str = "/api/operator/firmware/releases";
const ACTIVE: &str = "/api/operator/firmware/active";
const MANIFEST: &str = "/api/device/firmware/manifest";
const STATUS: &str = "/api/device/firmware/status";
const IMAGE: &[u8] = &[0x35; 512];
const SHARED_ENVELOPE: &[u8] =
    include_bytes!("../../../receiver/tests/fixtures/firmware-envelope.json");
const SHARED_PUBLIC_KEY: &str = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";

fn signing_key() -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap()
}

fn hosting(dir: &TestDir, public_key: &[u8]) -> firmware::Hosting {
    firmware::Hosting::new(&dir.path, public_key.try_into().unwrap(), Some(OPERATOR)).unwrap()
}

fn candidate(sequence: u32, version: &str, image: &[u8]) -> Value {
    let digest = hex::encode(Sha256::digest(image));
    json!({
        "build": "a1b2a1b2a1b2a1b2a1b2a1b2a1b2a1b2a1b2a1b2",
        "kind": "esp-app",
        "schema": 1,
        "sequence": sequence,
        "sha256": digest,
        "size": image.len(),
        "target": "esp32s3",
        "url": format!("/api/device/firmware/images/{digest}"),
        "version": version,
    })
}

fn envelope(manifest: &Value, key: &Ed25519KeyPair) -> Vec<u8> {
    let manifest = serde_json::to_vec(manifest).unwrap();
    let signature = key.sign(&manifest);
    serde_json::to_vec(&json!({
        "manifest": URL_SAFE_NO_PAD.encode(&manifest),
        "signature": hex::encode(signature),
    }))
    .unwrap()
}

fn bundle(envelope: &[u8], image: &[u8]) -> Vec<u8> {
    let mut bundle = (envelope.len() as u32).to_be_bytes().to_vec();
    bundle.extend_from_slice(envelope);
    bundle.extend_from_slice(image);
    bundle
}

async fn upload(app: &Router, bytes: Vec<u8>, credential: (&str, &str)) -> StatusCode {
    app.clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(RELEASES)
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .header(credential.0, credential.1)
                .body(Body::from(bytes))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

fn device(dir: &TestDir) -> (String, String, String) {
    let (owner, cookie, _) = dir.account("owner");
    let printer = dir
        .store()
        .create_printer(&owner, "Kitchen", &Sha256::digest(RECEIVER).into())
        .unwrap();
    (owner, cookie, printer.id)
}

#[tokio::test]
async fn staged_firmware_is_private_until_activated_and_survives_restart() {
    let dir = TestDir::new();
    let public_key = hex::decode(SHARED_PUBLIC_KEY).unwrap();
    let app = dir
        .router_with_firmware(Some(hosting(&dir, &public_key)))
        .await;
    let (_, cookie, _) = device(&dir);
    let receiver_bearer = format!("Bearer {RECEIVER}");
    let operator_bearer = format!("Bearer {OPERATOR}");
    let receiver = ("authorization", receiver_bearer.as_str());
    let operator = ("authorization", operator_bearer.as_str());
    let digest = hex::encode(Sha256::digest(IMAGE));
    let image_path = &format!("/api/device/firmware/images/{digest}");
    let packed = bundle(SHARED_ENVELOPE, IMAGE);

    for credential in [receiver, ("cookie", cookie.as_str())] {
        assert_eq!(
            upload(&app, packed.clone(), credential).await,
            StatusCode::UNAUTHORIZED,
        );
        for (method, path) in [
            ("PUT", "/api/operator/firmware/active/42"),
            ("DELETE", ACTIVE),
        ] {
            assert_eq!(
                request(&app, method, path, None, &[credential])
                    .await
                    .status(),
                StatusCode::UNAUTHORIZED,
            );
        }
    }
    for artifact in [MANIFEST, image_path] {
        assert_eq!(
            request(&app, "GET", artifact, None, &[operator])
                .await
                .status(),
            StatusCode::UNAUTHORIZED,
        );
    }

    for _ in 0..2 {
        assert_eq!(
            upload(&app, packed.clone(), operator).await,
            StatusCode::NO_CONTENT
        );
    }
    assert_eq!(
        request(&app, "GET", MANIFEST, None, &[receiver])
            .await
            .status(),
        StatusCode::NO_CONTENT,
    );
    assert_eq!(
        request(&app, "GET", image_path, None, &[receiver])
            .await
            .status(),
        StatusCode::NOT_FOUND,
    );

    for _ in 0..2 {
        assert_eq!(
            request(
                &app,
                "PUT",
                "/api/operator/firmware/active/42",
                None,
                &[operator]
            )
            .await
            .status(),
            StatusCode::NO_CONTENT,
        );
    }
    drop(app);
    let app = dir
        .router_with_firmware(Some(hosting(&dir, &public_key)))
        .await;
    for (path, expected) in [(MANIFEST, SHARED_ENVELOPE), (image_path, IMAGE)] {
        let response = request(&app, "GET", path, None, &[receiver]).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/octet-stream"
        );
        assert_eq!(
            response.headers()[header::CONTENT_LENGTH],
            expected.len().to_string()
        );
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "no-store, no-transform"
        );
        assert!(response.headers().get(header::CONTENT_ENCODING).is_none());
        assert_eq!(body(response).await, expected);
    }

    for _ in 0..2 {
        assert_eq!(
            request(&app, "DELETE", ACTIVE, None, &[operator])
                .await
                .status(),
            StatusCode::NO_CONTENT,
        );
    }
    assert_eq!(
        request(&app, "GET", MANIFEST, None, &[receiver])
            .await
            .status(),
        StatusCode::NO_CONTENT,
    );
    assert_eq!(
        request(&app, "GET", image_path, None, &[receiver])
            .await
            .status(),
        StatusCode::NOT_FOUND,
    );
    assert_eq!(
        request(
            &app,
            "PUT",
            "/api/operator/firmware/active/42",
            None,
            &[operator]
        )
        .await
        .status(),
        StatusCode::CONFLICT,
    );
    assert_eq!(
        std::fs::read(dir.path.join("firmware/images").join(digest)).unwrap(),
        IMAGE
    );
}

#[tokio::test]
async fn invalid_images_signatures_and_sequence_reuse_leave_the_active_offer_intact() {
    let dir = TestDir::new();
    let key = signing_key();
    let app = dir
        .router_with_firmware(Some(hosting(&dir, key.public_key().as_ref())))
        .await;
    device(&dir);
    let receiver_bearer = format!("Bearer {RECEIVER}");
    let operator_bearer = format!("Bearer {OPERATOR}");
    let receiver = ("authorization", receiver_bearer.as_str());
    let operator = ("authorization", operator_bearer.as_str());
    let initial = envelope(&candidate(41, "0.4.1", IMAGE), &key);
    assert_eq!(
        upload(&app, bundle(&initial, IMAGE), operator).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(
            &app,
            "PUT",
            "/api/operator/firmware/active/41",
            None,
            &[operator]
        )
        .await
        .status(),
        StatusCode::NO_CONTENT,
    );

    let replacement = &[0x7a; 512];
    let mut release = candidate(42, "0.4.2", replacement);
    let signed = envelope(&release, &key);
    let wrong_key = Ed25519KeyPair::from_seed_unchecked(&[8; 32]).unwrap();
    let oversized = vec![0; 0x180001];
    let undersized = [0; 303];
    let mut invalid = vec![
        bundle(&signed, &replacement[..replacement.len() - 1]),
        bundle(&signed, &vec![0; replacement.len()]),
        bundle(&envelope(&release, &wrong_key), replacement),
        bundle(
            &envelope(&candidate(42, "0.4.2", &oversized), &key),
            &oversized,
        ),
        bundle(
            &envelope(&candidate(42, "0.4.2", &undersized), &key),
            &undersized,
        ),
        bundle(&[b'A'; 1025], replacement),
    ];
    for (field, value) in [
        ("target", json!("esp32c3")),
        ("kind", json!("full-flash")),
        ("schema", json!(2)),
        ("url", json!("https://example.test/redirect")),
        ("version", json!(" \t ")),
        ("build", json!("not-a-commit")),
    ] {
        let previous = std::mem::replace(&mut release[field], value);
        invalid.push(bundle(&envelope(&release, &key), replacement));
        release[field] = previous;
    }
    let mut altered: Value = serde_json::from_slice(&signed).unwrap();
    let mut altered_manifest = release.clone();
    altered_manifest["version"] = json!("0.4.3");
    altered["manifest"] =
        json!(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&altered_manifest).unwrap()));
    invalid.push(bundle(&serde_json::to_vec(&altered).unwrap(), replacement));
    for invalid in invalid {
        let status = upload(&app, invalid, operator).await;
        assert!(matches!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY | StatusCode::PAYLOAD_TOO_LARGE
        ));
    }
    assert_eq!(
        request(
            &app,
            "PUT",
            "/api/operator/firmware/active/42",
            None,
            &[operator]
        )
        .await
        .status(),
        StatusCode::NOT_FOUND,
    );
    assert_eq!(
        upload(
            &app,
            bundle(
                &envelope(&candidate(41, "0.4.1", replacement), &key),
                replacement
            ),
            operator
        )
        .await,
        StatusCode::CONFLICT,
    );

    assert_eq!(
        upload(&app, bundle(&signed, replacement), operator).await,
        StatusCode::NO_CONTENT
    );
    let digest = release["sha256"].as_str().unwrap();
    let staged_file = dir.path.join("firmware/images").join(digest);
    std::fs::write(&staged_file, vec![0; replacement.len()]).unwrap();
    assert_eq!(
        request(
            &app,
            "PUT",
            "/api/operator/firmware/active/42",
            None,
            &[operator]
        )
        .await
        .status(),
        StatusCode::SERVICE_UNAVAILABLE,
    );
    assert_eq!(
        body(request(&app, "GET", MANIFEST, None, &[receiver]).await).await,
        initial
    );
    std::fs::write(staged_file, replacement).unwrap();
    assert_eq!(
        request(
            &app,
            "PUT",
            "/api/operator/firmware/active/42",
            None,
            &[operator]
        )
        .await
        .status(),
        StatusCode::NO_CONTENT,
    );
    assert_eq!(
        request(
            &app,
            "PUT",
            "/api/operator/firmware/active/41",
            None,
            &[operator]
        )
        .await
        .status(),
        StatusCode::CONFLICT,
    );
    assert_eq!(
        body(request(&app, "GET", MANIFEST, None, &[receiver]).await).await,
        signed
    );
}

#[tokio::test]
async fn receiver_status_is_independent_of_printing_and_visible_only_to_its_owner() {
    let dir = TestDir::new();
    let app = dir.router().await;
    let (owner, cookie, printer) = device(&dir);
    let (_, other_cookie, _) = dir.account("other");
    let store = dir.store();
    store
        .update_printer(&owner, &printer, None, Some(false))
        .unwrap();
    let receiver_bearer = format!("Bearer {RECEIVER}");
    let receiver = ("authorization", receiver_bearer.as_str());
    let report = json!({
        "installed_version": "0.4.1",
        "attempted_version": "0.4.2",
        "attempted_sequence": 42,
        "outcome": "failed_trial",
        "watchdog_event_id": "0123456789abcdef0123456789abcdef",
        "last_reset_reason": "watchdog",
        "last_progress_stage": "idle_wait",
    });

    let before = now();
    assert_eq!(
        request(
            &app,
            "POST",
            STATUS,
            Some(report.clone()),
            &[("cookie", &cookie)]
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED,
    );
    assert_eq!(
        request(&app, "POST", STATUS, Some(report.clone()), &[receiver])
            .await
            .status(),
        StatusCode::NO_CONTENT,
    );
    assert_eq!(
        request(&app, "POST", STATUS, Some(report.clone()), &[receiver])
            .await
            .status(),
        StatusCode::NO_CONTENT,
    );
    assert_eq!(
        request(&app, "POST", STATUS, Some(json!({})), &[receiver])
            .await
            .status(),
        StatusCode::NO_CONTENT,
    );
    assert_eq!(
        request(
            &app,
            "POST",
            STATUS,
            Some(json!({"unexpected": true})),
            &[receiver]
        )
        .await
        .status(),
        StatusCode::UNPROCESSABLE_ENTITY,
    );
    let printers =
        response_json(request(&app, "GET", "/api/printers", None, &[("cookie", &cookie)]).await)
            .await;
    let mut firmware = printers[0]["firmware"].clone();
    let object = firmware.as_object_mut().unwrap();
    let reported_at = object.remove("reported_at").unwrap().as_i64().unwrap();
    assert_eq!(object.remove("watchdog_reset_count").unwrap(), 1);
    assert!(object.remove("last_watchdog_reported_at").unwrap().is_i64());
    assert!((before..=now()).contains(&reported_at));
    assert_eq!(firmware, report);
    assert_eq!(printers[0]["enabled"], false);

    let second_event = json!({
        "installed_version": "0.4.1",
        "attempted_version": "0.4.2",
        "attempted_sequence": 42,
        "outcome": "failed_trial",
        "watchdog_event_id": "fedcba9876543210fedcba9876543210",
        "last_reset_reason": "watchdog",
        "last_progress_stage": "idle_wait",
    });
    assert_eq!(
        request(
            &app,
            "POST",
            STATUS,
            Some(second_event.clone()),
            &[receiver]
        )
        .await
        .status(),
        StatusCode::NO_CONTENT,
    );
    let after_second =
        response_json(request(&app, "GET", "/api/printers", None, &[("cookie", &cookie)]).await)
            .await;
    assert_eq!(after_second[0]["firmware"]["watchdog_reset_count"], 2);
    assert_eq!(
        after_second[0]["firmware"]["watchdog_event_id"],
        second_event["watchdog_event_id"]
    );
    assert_eq!(
        request(
            &app,
            "POST",
            STATUS,
            Some(json!({
                "installed_version": "0.4.2",
                "attempted_sequence": null,
                "attempted_version": null,
                "outcome": null,
            })),
            &[receiver],
        )
        .await
        .status(),
        StatusCode::NO_CONTENT,
    );
    let after_normal_report =
        response_json(request(&app, "GET", "/api/printers", None, &[("cookie", &cookie)]).await)
            .await;
    assert_eq!(
        after_normal_report[0]["firmware"]["watchdog_reset_count"],
        2
    );
    assert_eq!(
        after_normal_report[0]["firmware"]["last_progress_stage"],
        "idle_wait"
    );

    let malformed_event = json!({
        "installed_version": "0.4.1",
        "attempted_sequence": null,
        "attempted_version": null,
        "outcome": null,
        "watchdog_event_id": "not-a-valid-id",
        "last_reset_reason": "watchdog",
        "last_progress_stage": "idle_wait",
    });
    assert_eq!(
        request(&app, "POST", STATUS, Some(malformed_event), &[receiver])
            .await
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY,
    );
    assert_eq!(
        response_json(
            request(
                &app,
                "GET",
                "/api/printers",
                None,
                &[("cookie", &other_cookie)]
            )
            .await
        )
        .await,
        json!([]),
    );

    store
        .rotate_printer(&owner, &printer, &[0; 32], now())
        .unwrap();
    assert_eq!(
        request(&app, "POST", STATUS, Some(json!({})), &[receiver])
            .await
            .status(),
        StatusCode::UNAUTHORIZED,
    );
    let after_rotation =
        response_json(request(&app, "GET", "/api/printers", None, &[("cookie", &cookie)]).await)
            .await;
    assert!(after_rotation[0]["firmware"].is_null());
}
