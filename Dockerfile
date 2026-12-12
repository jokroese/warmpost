# The slim Rust image includes GCC and libc headers for bundled SQLite.
FROM rust:1.98.1-slim-bookworm AS backend
WORKDIR /build/backend
COPY backend/ ./
RUN rustup target add wasm32-unknown-unknown \
    && cargo install wasm-pack --version 0.13.1 --locked \
    && wasm-pack build renderer --release --target web --out-dir pkg
RUN cargo build --locked --release --bin warmpost-server

FROM node:24.21.0-bookworm-slim AS frontend
WORKDIR /build/frontend
RUN npm install --global pnpm@10.34.6
COPY frontend/package.json frontend/pnpm-lock.yaml frontend/pnpm-workspace.yaml ./
RUN pnpm install --frozen-lockfile
COPY frontend/ ./
COPY --from=backend /build/backend/renderer/pkg/ ./src/generated/
RUN pnpm run build

FROM node:24.21.0-bookworm-slim AS auth
WORKDIR /build/auth
RUN npm install --global pnpm@10.34.6
COPY auth/package.json auth/pnpm-lock.yaml ./
RUN pnpm install --prod --frozen-lockfile
COPY auth/ ./

FROM node:24.21.0-bookworm-slim
RUN apt-get update \
    && apt-get install --no-install-recommends --yes curl \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -m 0750 -o 10001 -g 10001 /var/lib/warmpost

COPY --from=backend /build/backend/target/release/warmpost-server /usr/local/bin/warmpost-server
COPY --from=frontend /build/frontend/dist/ /opt/warmpost/public/
COPY --from=auth /build/auth/ /opt/warmpost/auth/

ENV NODE_ENV=production \
    WARMPOST_EDGE_BIND=0.0.0.0:8000 \
    WARMPOST_DATA=/var/lib/warmpost/email-accounts-v1 \
    WARMPOST_STATIC=/opt/warmpost/public
USER 10001:10001
EXPOSE 8000
HEALTHCHECK --interval=15s --timeout=3s --start-period=10s --retries=3 \
    CMD ["curl", "--fail", "--silent", "--show-error", "http://127.0.0.1:8000/healthz"]
ENTRYPOINT ["node", "/opt/warmpost/auth/server.mjs"]
