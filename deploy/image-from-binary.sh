#!/bin/sh
# The container image a deploy ships, made from a baseline binary that is already built: no
# Docker daemon, nothing privileged. .woodpecker/deploy.yaml runs it in crane's debug image
# (crane, and a busybox shell).
#
# It makes the image the Dockerfile's runtime stage makes, and the two must stay the same:
# a change to either (the base image, the files and their owners, ENV, USER, WORKDIR, VOLUME,
# EXPOSE, HEALTHCHECK, STOPSIGNAL, ENTRYPOINT, CMD) goes in the other too.
#
#   sh deploy/image-from-binary.sh BINARY SHA OUT.tar
#
#   BINARY    the release binary (cargo build --release --locked -p baseline), for PLATFORM
#   SHA       the commit, 40 hex digits; the image is tagged baseline:SHA
#   OUT.tar   the image as `docker save` writes it: `docker load` takes it, and so does the
#             server (gzipped, beside deploy/; see deploy/baseline-release)
#   PLATFORM  from the environment: linux/amd64 (the default) or linux/arm64
#
# It runs as root, to give the files their owners, in a container that goes away after it.
# On your own machine, from a checkout:
#   docker run --rm -v "$PWD:/w" -w /w --entrypoint /busybox/sh \
#     gcr.io/go-containerregistry/crane/debug:v0.22.1 \
#     deploy/image-from-binary.sh target/release/baseline "$(git rev-parse HEAD)" image.tar
set -eu

say() { echo "image-from-binary: $*"; }
die() {
  echo "image-from-binary: $*" >&2
  exit 1
}

[ "$#" -eq 3 ] || die "usage: image-from-binary.sh BINARY SHA OUT.tar"
bin=$1
sha=$2
out=$3
platform=${PLATFORM:-linux/amd64}
# The Dockerfile's runtime base, by its tag like there, so each release gets the current
# one. The log names the exact image.
base=gcr.io/distroless/cc-debian12:nonroot

[ -f "$bin" ] || die "no binary at $bin"
case "$sha" in *[!0-9a-f]*) die "SHA must be 40 hex digits, not '$sha'" ;; esac
[ "${#sha}" -eq 40 ] || die "SHA must be 40 hex digits, not '$sha'"
# Cargo builds for the CPU it runs on: the binary has to be for the image's.
elf=$(od -An -tx1 -N4 "$bin" | tr -d ' \n')
cpu=$(od -An -tx1 -j18 -N2 "$bin" | tr -d ' \n')
case "$platform $elf $cpu" in
  "linux/amd64 7f454c46 3e00" | "linux/arm64 7f454c46 b700") ;;
  *) die "$bin is not a $platform program: build it on a $platform machine" ;;
esac

work=$(mktemp -d)
layer=$work/layer
# Only what this script made, each by name.
tidy() {
  rm -f "$work/layer.tar" "$work/crane.tar" "$work/config.json" "$work/image/"* \
    "$layer/usr/local/bin/baseline"
  rmdir "$layer/var/lib/baseline/"* "$layer/var/lib/baseline" "$layer/var/lib" "$layer/var" \
    "$layer/usr/local/bin" "$layer/usr/local" "$layer/usr" "$layer" "$work/image" "$work" \
    2>/dev/null || true
}
trap tidy EXIT

# ---- The one layer on top of the base: the Dockerfile's two COPY lines -------------------
# The binary is root's, the data folders belong to the non-root user (65532), all 0755. The
# layer holds only folders the base does not have: /usr and /var/lib stay the base's, owners
# and all.
mkdir -p "$layer/usr/local/bin" "$layer/var/lib/baseline/media" \
  "$layer/var/lib/baseline/backups" "$layer/var/lib/baseline/config" \
  "$layer/var/lib/baseline/ext-cache"
cp "$bin" "$layer/usr/local/bin/baseline"
chown -R 0:0 "$layer/usr/local"
chown -R 65532:65532 "$layer/var/lib/baseline"
chmod 0755 "$layer/usr/local" "$layer/usr/local/bin" "$layer/usr/local/bin/baseline" \
  "$layer/var/lib/baseline" "$layer/var/lib/baseline/"*
(cd "$layer" && tar -cf "$work/layer.tar" usr/local var/lib/baseline)

# ---- The image: the base, that layer, and the Dockerfile's settings ----------------------
digest=$(crane digest --platform "$platform" "$base")
say "base image $base@$digest ($platform)"
crane mutate --platform "$platform" "$base@$digest" \
  --append "$work/layer.tar" \
  --env "BASELINE_GIT_SHA=$sha" \
  --env BASELINE_BIND=0.0.0.0:8090 \
  --env BASELINE_MEDIA_DIR=/var/lib/baseline/media \
  --env BASELINE_BACKUP_DIR=/var/lib/baseline/backups \
  --env BASELINE_CONFIG_DIR=/var/lib/baseline/config \
  --env BASELINE_EXT_CACHE=/var/lib/baseline/ext-cache \
  --user nonroot:nonroot \
  --workdir /var/lib/baseline \
  --exposed-ports 8090/tcp \
  --entrypoint /usr/local/bin/baseline \
  --cmd serve \
  --tag "baseline:$sha" \
  --output "$work/crane.tar"

# crane has no flags for HEALTHCHECK, STOPSIGNAL or VOLUME, so they are written into the
# image's config here, as the Dockerfile has them (durations in nanoseconds). The config is
# one line of JSON with one "config" object; its file name is its digest, which changes.
# deploy/compose.yaml sets its own health check for the site, so HEALTHCHECK matters only to
# a container started without compose.
mkdir "$work/image"
tar -xf "$work/crane.tar" -C "$work/image"
old=$(sed -n 's/^\[{"Config":"\([^"]*\)".*/\1/p' "$work/image/manifest.json")
[ -f "$work/image/$old" ] || die "crane wrote no image config"
if grep -qE '"(Healthcheck|StopSignal|Volumes)"' "$work/image/$old"; then
  die "the base image now sets HEALTHCHECK, STOPSIGNAL or VOLUME: check what this script adds"
fi
extra='"Healthcheck":{"Test":["CMD","/usr/local/bin/baseline","healthcheck"],"Interval":10000000000,"Timeout":5000000000,"StartPeriod":30000000000,"Retries":6},"StopSignal":"SIGTERM","Volumes":{"/var/lib/baseline":{}},'
sed "s|\"config\":{|\"config\":{$extra|" "$work/image/$old" >"$work/config.json"
grep -qF "\"config\":{$extra" "$work/config.json" || die "could not add HEALTHCHECK, STOPSIGNAL and VOLUME"
new=sha256:$(sha256sum "$work/config.json" | cut -d' ' -f1)
mv "$work/config.json" "$work/image/$new"
rm -f "$work/image/$old"
sed -i "s|\"Config\":\"$old\"|\"Config\":\"$new\"|" "$work/image/manifest.json"
(cd "$work/image" && tar -cf - *) >"$out"
# Every layer against the config's digests, and the config against the manifest.
crane validate --tarball "$out" || die "$out is not a valid image"
say "wrote $out: baseline:$sha, $(wc -c <"$out" | tr -d ' ') bytes"
