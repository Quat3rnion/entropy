FROM node:24-trixie-slim AS panel
WORKDIR /src/web
COPY web/package*.json web/.npmrc ./
RUN npm ci --ignore-scripts
COPY web/ ./
COPY branding/art/*.svg /src/branding/art/
RUN npm run build

FROM rust:1.99.1-trixie AS controller
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
COPY third_party/ third_party/
COPY sdk/ sdk/
ARG CARGO_BUILD_JOBS=2
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p entropy-server -p entropy-cli -p harness \
      --bin entropy-server --bin entropy-cli --bin entropy-experiment-worker && \
    install target/release/entropy-server /entropy-server && strip /entropy-server && \
    install target/release/entropy-cli /entropy && strip /entropy && \
    install target/release/entropy-experiment-worker /entropy-experiment-worker && \
    strip /entropy-experiment-worker

FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
      bubblewrap ca-certificates curl git openssh-client tini util-linux && \
    rm -rf /var/lib/apt/lists/* && \
    groupadd --gid 10001 entropy && \
    useradd --uid 10001 --gid entropy --home-dir /var/lib/entropy --no-create-home entropy && \
    install -d -m 0700 -o entropy -g entropy /var/lib/entropy
COPY --from=panel /src/target/entropy-web /opt/entropy/web
COPY --from=controller /entropy-server /usr/local/bin/entropy-server
COPY --from=controller /entropy /usr/local/bin/entropy
COPY --from=controller /entropy-experiment-worker /usr/local/bin/entropy-experiment-worker
COPY LICENSE /usr/share/doc/entropy/LICENSE
COPY THIRD_PARTY_NOTICES.md /usr/share/doc/entropy/THIRD_PARTY_NOTICES.md
ENV ENTROPY_STATE_DIR=/var/lib/entropy \
    ENTROPY_LISTEN=0.0.0.0:8080 \
    ENTROPY_WEB_DIR=/opt/entropy/web \
    ENTROPY_REQUIRE_AUTH=1 \
    HOME=/var/lib/entropy
VOLUME ["/var/lib/entropy"]
EXPOSE 8080
USER 10001:10001
HEALTHCHECK --interval=30s --timeout=5s --start-period=15s \
  CMD curl -fsS --max-time 3 http://127.0.0.1:8080/api/health || exit 1
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/entropy-server"]
