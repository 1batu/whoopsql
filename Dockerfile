# Stage 1: build embedded web UI
FROM node:22.14.0-alpine3.21 AS ui-builder
WORKDIR /ui
COPY ui/package.json ui/package-lock.json ./
RUN npm ci
COPY ui/ ./
RUN npm run build

# Stage 2: build static musl binary with embedded UI
FROM rust:1.99.1-alpine3.21 AS builder
ARG TARGETARCH
RUN apk add --no-cache musl-dev cmake make clang perl ca-certificates
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src/ ./src/
COPY --from=ui-builder /ui/dist ./ui/dist
RUN cargo build --release --locked -j 4
# One folder per architecture, so a release can fill in this stage with finished programs
RUN mkdir -p /out/$TARGETARCH && cp target/release/whoopsql /out/$TARGETARCH/ && cp /etc/ssl/certs/ca-certificates.crt /out/

# Stage 3: minimal scratch runtime (no shell, non-root, read-only fs safe)
FROM scratch
ARG TARGETARCH
COPY --from=builder /out/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=builder /out/$TARGETARCH/whoopsql /whoopsql
USER 65532:65532
ENV WHOOPSQL_LISTEN=0.0.0.0:8306
EXPOSE 8306
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 CMD ["/whoopsql", "--health"]
ENTRYPOINT ["/whoopsql"]
