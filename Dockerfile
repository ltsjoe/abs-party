# Stage 1: Build Vue frontend
FROM node:20-slim AS frontend-builder
WORKDIR /app
COPY client/package.json client/package-lock.json* ./client/
# Create the server/static dir so vite outDir exists
RUN mkdir -p server/static
RUN cd client && npm install
COPY client/ ./client/
# vite.config.js sets outDir: '../server/static' relative to client/
RUN cd client && npm run build

# Stage 2: Build Rust backend (needs ≥ 1.85 for edition 2024 in deps)
# Same Debian release as the runtime stage: SAML (samael) links libxml2 and xmlsec1
# dynamically, so build and runtime library versions must match.
FROM rust:1-slim-trixie AS backend-builder
RUN apt-get update && apt-get install -y --no-install-recommends \
        pkg-config libclang-dev clang libxml2-dev libxmlsec1-dev libssl-dev libltdl-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app/server
# Cache dependencies separately
COPY server/Cargo.toml server/Cargo.lock* ./
RUN mkdir src \
    && echo 'fn main(){}' > src/main.rs \
    && echo '' > src/lib.rs \
    && cargo build --release \
    && rm -rf src
COPY server/src ./src
RUN find src -name "*.rs" -exec touch {} + && cargo build --release

# Stage 3: Runtime image
# Same Debian release as the build stage, so the binary finds the glibc and the
# SAML libraries (libxml2, xmlsec1) it was linked against. Debian 13 names the
# 64-bit-time builds of these packages with a t64 suffix.
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates libxml2 libxmlsec1t64 libxmlsec1t64-openssl libssl3t64 libltdl7 \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=backend-builder /app/server/target/release/abs-party ./
COPY --from=frontend-builder /app/server/static/ ./static/

ENV STATIC_DIR=/app/static
EXPOSE 3456

CMD ["./abs-party"]
