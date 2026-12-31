ARG RUST_IMAGE=rust:1.99.1-alpine@sha256:44819b27be4c97b0e4d7203bd2e02c4820f97700211b6a37fb4c246a2de59383
FROM ${RUST_IMAGE} AS build
RUN apk add --no-cache musl-dev gcc make
WORKDIR /build
COPY . .
ARG CARGO_BUILD_JOBS
RUN cargo build --release --locked && mkdir /data

FROM scratch
LABEL org.opencontainers.image.description="Self-hosted screenshot and recording server"
COPY --from=build /build/target/release/papershot-server /papershot-server
# Both from the root of the repository, the second made by scripts/third-party.py.
COPY LICENSE THIRD_PARTY.md /licenses/
# For a start without a folder of the host: a new volume takes the owner of the directory it covers.
COPY --from=build --chown=1000:1000 /data /data
USER 1000:1000
ENV PAPERSHOT_DATA=/data
EXPOSE 9023
HEALTHCHECK --interval=30s --timeout=6s --start-period=20s CMD ["/papershot-server", "health"]
ENTRYPOINT ["/papershot-server"]
