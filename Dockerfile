FROM rust:1-bookworm AS build
WORKDIR /src
RUN apt-get update && apt-get install -y --no-install-recommends \
    libopus-dev libssl-dev pkg-config cmake && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY src ./src
ARG CARGO_BUILD_JOBS=2
RUN cargo test --release --locked && cargo build --release --locked

FROM node:24-bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates libopus0 libssl3 python3-venv && rm -rf /var/lib/apt/lists/* \
    && python3 -m venv /opt/resolver
COPY requirements.txt /tmp/requirements.txt
RUN /opt/resolver/bin/pip install --no-cache-dir -r /tmp/requirements.txt
ENV PATH="/opt/resolver/bin:$PATH" HOME=/tmp
COPY --from=build /src/target/release/porygon-z /usr/local/bin/porygon-z
WORKDIR /app
RUN install -d -m 0700 -o node -g node /app/.porygon-z
USER node
RUN porygon-z --check
ENTRYPOINT ["/usr/local/bin/porygon-z"]
