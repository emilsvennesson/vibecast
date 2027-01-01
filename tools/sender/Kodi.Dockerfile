FROM debian:trixie-slim
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends kodi kodi-bin xvfb xauth pulseaudio pulseaudio-utils socat dbus-x11 libgl1-mesa-dri && rm -rf /var/lib/apt/lists/*
