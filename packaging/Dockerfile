# syntax=docker/dockerfile:1
# The quickrest image, from the static binaries of the release (the same bytes the
# tarballs and packages carry, with their build provenance), built by release.yml:
#
#   image/amd64/{quickrest,quickrest-engine,licenses/}, image/arm64/{...}
#   docker buildx build -f packaging/Dockerfile --platform linux/amd64,linux/arm64 image/
#
# The core runs as root in the container (a backup reads every file mounted for it);
# the web server, its gateway, runs as the user quickrest.
FROM alpine:3.25.1@sha256:deacde40308b959536d03736c06b3d40e090189155a25fe244ec5c606cf9dc2e

ARG TARGETARCH
ARG APP_VERSION=dev

LABEL org.opencontainers.image.title="quickrest" \
      org.opencontainers.image.description="Secure backups with restic and rclone: web UI, HTTP API, command line" \
      org.opencontainers.image.source="https://github.com/anto294/quickrest" \
      org.opencontainers.image.licenses="GPL-3.0-or-later" \
      org.opencontainers.image.version="${APP_VERSION}"

# CA certificates for the storages, time zones for the schedules, nothing else.
RUN apk add --no-cache ca-certificates tzdata \
    && addgroup -S quickrest \
    && adduser -S -D -H -h /nonexistent -s /sbin/nologin -G quickrest quickrest \
    && install -d -m 0700 /config /restore /repositories

COPY --chmod=0755 ${TARGETARCH}/quickrest /usr/bin/quickrest
COPY --chmod=0755 ${TARGETARCH}/quickrest-engine /usr/libexec/quickrest/quickrest-engine
# The licenses of QuickRest and of what is in its programs.
COPY ${TARGETARCH}/licenses/ /usr/share/licenses/quickrest/

ENV CONFIG_DIR=/config \
    ENGINE_BIN=/usr/libexec/quickrest/quickrest-engine \
    BACKUP_ROOTS=/source \
    RESTORE_ROOTS=/restore \
    REPO_ROOTS=/repositories \
    WEBUI_PORT=28470

VOLUME ["/config"]
EXPOSE 28470
STOPSIGNAL SIGTERM
# What docker ps says of it: healthy while both processes answer, whatever the port and the certificate.
HEALTHCHECK --interval=1m --timeout=15s --start-period=1m CMD ["/usr/bin/quickrest", "health"]
ENTRYPOINT ["/usr/bin/quickrest"]
