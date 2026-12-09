import os

import uvicorn

from .app import create_app

app = create_app()
uvicorn.run(
    app,
    host="127.0.0.1",
    port=int(os.getenv("WARMPOST_PORT", "8000")),
    timeout_graceful_shutdown=300,
)
