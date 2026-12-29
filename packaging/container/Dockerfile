# Cordial with no screen and nobody at it: docs/container.md, ADR-090.
#
# Built around a .deb that already exists rather than from source, so the image
# holds the same binaries as the release. Put one beside this file and build:
#
#   cp cordial_*_amd64.deb packaging/container/
#   docker build -t cordial packaging/container
#
# Holds no Roblox build. The entrypoint downloads it on the user's machine
# (ADR-015), and an image with one in it must never be published.

# The release the .deb is built on, so its dependencies are the ones it names.
FROM ubuntu:24.04
LABEL org.opencontainers.image.source=https://github.com/luohoa97/cordial

# cage is the compositor, mesa-* draw on a GPU or without one, and wayvnc is for
# signing in. The .deb is mounted, because a COPY would stay in the image.
RUN --mount=type=bind,target=/ctx \
    export DEBIAN_FRONTEND=noninteractive \
 && apt-get update \
 && apt-get install -y --no-install-recommends \
      /ctx/cordial_*.deb \
      cage wayvnc tini \
      mesa-vulkan-drivers libgl1-mesa-dri libegl-mesa0 \
      libpulse0 ca-certificates glib-networking fonts-noto-core \
 && rm -rf /var/lib/apt/lists/* \
 && install -d -o 1000 -g 1000 /data

COPY --chmod=755 entrypoint.sh /usr/local/bin/cordial-container

# `ubuntu` in the base image. A number, so that a host can match it.
USER 1000:1000
# DO_NOT_TRACK, because the usage count is of people (ADR-100).
ENV HOME=/data LANG=C.UTF-8 CORDIAL_SECRET_STORE=file DO_NOT_TRACK=1
VOLUME /data
EXPOSE 5900

# tini, because cage as pid 1 would not reap what the game leaves behind.
ENTRYPOINT ["tini", "--", "cordial-container"]
