# Packages the pre-built static musl `rustprobe-hub` binary from the RustProbe
# monorepo (`hub/`, `agent/`, `web-admin/`, `web-theme/`).
#
# Release packaging:
#   CI (`release.yml`) already builds `web-admin`, packages `web-theme`, and
#   compiles static musl binaries for both amd64 and arm64. Packaging those
#   exact artifacts avoids drift between release binaries and container images.
#
# Manual local build from the monorepo root:
#   (cd web-theme && npm ci && npm run build)
#   (cd web-admin && npm ci && npm run build)
#   cargo build --release --locked -p rustprobe-hub --target x86_64-unknown-linux-musl
#   cp target/x86_64-unknown-linux-musl/release/rustprobe-hub ./rustprobe-hub-amd64
#   docker build -t ghcr.io/gsdpgit/rustprobe:latest .
# (Or place binaries in a subdirectory and pass `--build-arg BIN_DIR=dist`.)
# Pre-built image: `docker pull ghcr.io/gsdpgit/rustprobe:latest`.

# Pinned to the build platform because zoneinfo is arch-independent data, which
# keeps a multi-platform build from needing QEMU emulation.
FROM --platform=$BUILDPLATFORM alpine:3@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf AS base
RUN apk add --no-cache tzdata && mkdir /data

FROM scratch
ARG TARGETARCH
ARG BIN_DIR=.

# Day and billing-period boundaries use local dates (`db.rs`), and chrono falls
# back to UTC silently when zoneinfo is missing.
COPY --from=base /usr/share/zoneinfo /usr/share/zoneinfo
ENV TZ=UTC

# No shell in `scratch` and the hub runs as nobody (65534), so `/data` is
# pre-created with matching ownership.
COPY --from=base --chown=65534:65534 /data /data
# Explicit `--chmod=0755` preserves executability across artifact uploads.
COPY --chmod=0755 --chown=65534:65534 ${BIN_DIR}/rustprobe-hub-${TARGETARCH} /rustprobe-hub
USER 65534:65534

EXPOSE 28080
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 CMD ["/rustprobe-hub", "--healthcheck"]
ENTRYPOINT ["/rustprobe-hub", "--db", "/data/rustprobe.db"]
CMD ["--listen", "0.0.0.0:28080"]
