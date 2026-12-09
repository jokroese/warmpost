import base64
import io
import time
from concurrent.futures import ThreadPoolExecutor

from fastapi.testclient import TestClient
from PIL import Image
from warmpost.app import create_app
from warmpost.render import render
from warmpost.store import Store


def test_preview_send_is_immutable_and_idempotent(tmp_path):
    with TestClient(create_app(tmp_path, start_worker=False)) as client:
        assert client.get("/api/jobs").status_code == 200
        draft = client.post("/api/previews", json={"text": "Hello, paper!", "name": "Jo"}).json()[
            "id"
        ]
        pixels = client.get(f"/api/previews/{draft}.png").content
        with Image.open(io.BytesIO(pixels)) as image:
            assert image.mode == "1" and image.width == 384
        for _ in range(2):
            response = client.post("/api/jobs", json={"preview_id": draft})
            assert response.status_code == 200 and response.json()["state"] == "queued"
        assert len(client.get("/api/jobs").json()) == 1
        assert client.get(f"/api/previews/{draft}.png").content == pixels
        assert client.post(f"/api/jobs/{draft}/cancel").status_code == 200
        assert client.post("/api/jobs", json={"preview_id": draft}).json()["state"] == "cancelled"


def test_validation(tmp_path):
    with TestClient(create_app(tmp_path, start_worker=False)) as client:
        # Narrow letters fit the raster even beyond the former character cap.
        assert client.post("/api/previews", json={"text": "i" * 2100}).status_code == 200
        for payload in ({}, {"text": "Hello", "name": "x" * 61}, {"image": "not an image"}):
            assert client.post("/api/previews", json=payload).status_code == 422
        assert client.post("/api/previews", content=b"x" * (7 * 1024 * 1024 + 1)).status_code == 413
        assert client.post("/api/jobs", json={"preview_id": "0" * 36}).status_code == 404


def test_photo_and_multiline_bounds():
    source = io.BytesIO()
    Image.new("RGB", (800, 600), "red").save(source, "PNG")
    raster = render("Olá\nHello\nHola", "Jo", base64.b64encode(source.getvalue()).decode())
    with Image.open(io.BytesIO(raster)) as image:
        assert image.mode == "1" and image.width == 384 and image.height <= 1600


def test_claim_is_atomic_and_recovery_never_retries(tmp_path):
    store = Store(tmp_path / "queue.db")
    job_id = store.preview(render("One attempt", "", None))
    store.submit(job_id)
    with ThreadPoolExecutor(2) as pool:
        claims = list(pool.map(lambda _: store.claim(0), range(2)))
    assert sum(row is not None for row in claims) == 1
    restarted = Store(tmp_path / "queue.db")
    restarted.recover()
    assert restarted.get(job_id)["state"] == "uncertain"
    assert restarted.claim(0) is None
    assert restarted.submit(job_id)["state"] == "uncertain"


def test_worker_success_and_failure_do_not_repeat(tmp_path, monkeypatch):
    monkeypatch.setenv("WARMPOST_COOLDOWN", "0")

    class FakePrinter:
        configured = True

        def __init__(self):
            self.calls = []

        def send(self, job):
            self.calls.append(job["id"])
            if len(self.calls) == 2:
                raise RuntimeError("Connection lost after bytes sent")
            return "sent", "Transport accepted; physical result unobserved."

    printer = FakePrinter()
    app = create_app(tmp_path, printer=printer)
    for message in ("First", "Second"):
        app.state.store.submit(app.state.store.preview(render(message, "", None)))
    with TestClient(app):
        deadline = time.monotonic() + 5
        states = []
        while time.monotonic() < deadline:
            states = [j["state"] for j in app.state.store.recent()]
            if set(states) == {"sent", "uncertain"}:
                break
            time.sleep(0.05)
        assert set(states) == {"sent", "uncertain"}
    with TestClient(create_app(tmp_path, printer=printer)):
        time.sleep(0.1)
    assert len(printer.calls) == 2
