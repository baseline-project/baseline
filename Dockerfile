# syntax=docker/dockerfile:1
# Baseline server image: built with cargo, run as non-root on distroless.
FROM rust:1.93-bookworm AS build
WORKDIR /src
COPY . .
ARG BASELINE_GIT_SHA=unknown
ENV BASELINE_GIT_SHA=${BASELINE_GIT_SHA}
RUN cargo build --release --locked -p baseline \
 && install -D target/release/baseline /out/baseline

# glibc + libgcc, no shell, uid 65532.
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /out/baseline /usr/local/bin/baseline
ARG BASELINE_GIT_SHA=unknown
ENV BASELINE_GIT_SHA=${BASELINE_GIT_SHA} \
    BASELINE_BIND=0.0.0.0:8090
USER nonroot:nonroot
EXPOSE 8090
ENTRYPOINT ["/usr/local/bin/baseline"]
CMD ["serve"]
