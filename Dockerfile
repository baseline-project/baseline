# syntax=docker/dockerfile:1
# Baseline server image: built with cargo, run as non-root on distroless.
FROM rust:1.99-bookworm AS build
WORKDIR /src
COPY . .
ARG BASELINE_GIT_SHA=unknown
ENV BASELINE_GIT_SHA=${BASELINE_GIT_SHA}
# The cargo registry and target/ are BuildKit cache mounts: they stay on the build machine
# between builds, so a second build compiles only this workspace's own crates, not the 700
# it depends on. They are not part of the image, so the binary is copied out in the same RUN.
#
# Cargo decides what to rebuild from file times alone, and a build context carries whatever
# times its sender gave it (`git archive` gives every file the commit's time, which can be
# older than the last build). The touch makes all of this workspace's source newer than
# anything in the cache, so a cached crate can never stand in for source that changed.
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/src/target,sharing=locked \
    find . -path ./target -prune -o -type f -exec touch {} + \
 && cargo build --release --locked -p baseline \
 && install -D target/release/baseline /out/baseline \
 && mkdir -p /out/data/media /out/data/backups /out/data/config /out/data/ext-cache

# glibc + libgcc, no shell, uid 65532.
# Woodpecker's deploys make this same image from a built binary, without Docker:
# deploy/image-from-binary.sh. The two must stay the same: a change to this stage (base,
# files, owners, settings) goes there too.
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /out/baseline /usr/local/bin/baseline
# Everything Baseline writes to disk lives under /var/lib/baseline: mount one volume there.
# The folders exist in the image, owned by the non-root user, so a new volume starts writable.
COPY --from=build --chown=65532:65532 /out/data /var/lib/baseline
ARG BASELINE_GIT_SHA=unknown
ENV BASELINE_GIT_SHA=${BASELINE_GIT_SHA} \
    BASELINE_BIND=0.0.0.0:8090 \
    BASELINE_MEDIA_DIR=/var/lib/baseline/media \
    BASELINE_BACKUP_DIR=/var/lib/baseline/backups \
    BASELINE_CONFIG_DIR=/var/lib/baseline/config \
    BASELINE_EXT_CACHE=/var/lib/baseline/ext-cache
USER nonroot:nonroot
WORKDIR /var/lib/baseline
VOLUME /var/lib/baseline
EXPOSE 8090
# No shell or curl in the image: the binary checks itself (/healthz.json, database included).
HEALTHCHECK --interval=10s --timeout=5s --start-period=30s --retries=6 \
  CMD ["/usr/local/bin/baseline", "healthcheck"]
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/baseline"]
CMD ["serve"]
