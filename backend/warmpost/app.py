import asyncio
import fcntl
import logging
import os
from contextlib import asynccontextmanager
from pathlib import Path

from fastapi import FastAPI, HTTPException, Request
from fastapi.responses import FileResponse, Response
from fastapi.staticfiles import StaticFiles
from pydantic import BaseModel, Field, ValidationError
from starlette.concurrency import run_in_threadpool

from .printer import Printer
from .render import render
from .store import Store

ROOT = Path(__file__).resolve().parents[2]
MAX_BODY = 7 * 1024 * 1024
logger = logging.getLogger(__name__)


class Post(BaseModel):
    text: str = ""
    name: str = Field(default="", max_length=60)
    image: str | None = None


class Submit(BaseModel):
    preview_id: str = Field(max_length=36, min_length=36)


async def read_json(request: Request, model):
    data = bytearray()
    async for chunk in request.stream():
        data.extend(chunk)
        if len(data) > MAX_BODY:
            raise HTTPException(413, "This upload is too large. Choose a photo smaller than 5 MB.")
    try:
        return model.model_validate_json(data)
    except ValidationError:
        raise HTTPException(422, "Invalid post data. Names must be at most 60 characters.")


def create_app(data_dir: Path | None = None, printer=None, start_worker: bool = True):
    data = (data_dir or Path(os.getenv("WARMPOST_DATA", ROOT / ".data"))).resolve()
    data.mkdir(parents=True, exist_ok=True, mode=0o700)
    store = Store(data / "queue.sqlite3")
    lab = os.getenv("WARMPOST_LAB_ROOT")
    printer = printer or Printer(
        Path(lab).resolve() if lab else None, os.getenv("WARMPOST_PRINTER", "cat-pd01-01"), data
    )
    cooldown = max(0, float(os.getenv("WARMPOST_COOLDOWN", "300")))

    async def worker(stop):
        while not stop.is_set():
            if printer.configured:
                job = await run_in_threadpool(store.claim, cooldown)
                if job:
                    try:
                        state, detail = await run_in_threadpool(printer.send, job)
                    except Exception:
                        logger.exception("Printer attempt failed; automatic retry disabled")
                        state, detail = (
                            "uncertain",
                            "The attempt stopped unexpectedly. Check the paper; no automatic retry.",
                        )
                    await run_in_threadpool(store.finish, job["id"], state, detail)
            try:
                await asyncio.wait_for(stop.wait(), 1)
            except TimeoutError:
                pass

    @asynccontextmanager
    async def lifespan(app):
        # Prevent a second process recovering a live attempt as uncertain.
        with (data / "worker.lock").open("a") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise RuntimeError("Another Warmpost process is using this data directory.")
            store.recover()
            stop = asyncio.Event()
            task = asyncio.create_task(worker(stop)) if start_worker else None
            try:
                yield
            finally:
                stop.set()
                if task:
                    await task  # Finish an in-flight printer operation before releasing the lock.

    app = FastAPI(
        title="Warmpost", lifespan=lifespan, docs_url=None, redoc_url=None, openapi_url=None
    )
    app.state.store = store

    @app.middleware("http")
    async def headers(request, call_next):
        response = await call_next(request)
        response.headers["Referrer-Policy"] = "no-referrer"
        response.headers["X-Content-Type-Options"] = "nosniff"
        response.headers["Cache-Control"] = "no-store"
        response.headers["Content-Security-Policy"] = (
            "default-src 'self'; img-src 'self' blob: data:; style-src 'self' 'unsafe-inline'; "
            "script-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'"
        )
        return response

    @app.get("/api/status")
    def status():
        return {"printer_configured": printer.configured, "cooldown_seconds": cooldown}

    @app.post("/api/previews")
    async def preview(request: Request):
        post = await read_json(request, Post)
        try:
            png = await run_in_threadpool(render, post.text, post.name, post.image)
        except ValueError as exc:
            raise HTTPException(422, str(exc))
        job_id = await run_in_threadpool(store.preview, png)
        return {"id": job_id}

    @app.get("/api/previews/{job_id}.png")
    def preview_image(job_id: str):
        row = store.get(job_id)
        if row is None:
            raise HTTPException(404, "Preview not found. Make a new preview.")
        return Response(row["png"], media_type="image/png")

    @app.post("/api/jobs")
    async def submit(request: Request):
        body = await read_json(request, Submit)
        try:
            row = await run_in_threadpool(store.submit, body.preview_id)
        except KeyError:
            raise HTTPException(404, "Preview not found. Make a new preview.")
        except ValueError as exc:
            raise HTTPException(429, str(exc))
        return {"id": row["id"], "state": row["state"]}

    @app.get("/api/jobs")
    def jobs():
        return store.recent()

    @app.post("/api/jobs/{job_id}/cancel")
    def cancel(job_id: str):
        if not store.cancel(job_id):
            raise HTTPException(409, "This post has already left the queue.")
        return {"state": "cancelled"}

    dist = ROOT / "frontend/dist"
    if dist.is_dir():
        app.mount("/assets", StaticFiles(directory=dist / "assets"), name="assets")

        @app.get("/")
        def index():
            return FileResponse(dist / "index.html")

    return app
