FROM debian:sid-slim
RUN echo 'deb http://deb.debian.org/debian experimental main' > /etc/apt/sources.list.d/kodi.list \
    && apt-get update -qq \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        kodi/experimental kodi-bin/experimental kodi-data/experimental kodi-inputstream-adaptive/experimental \
        xvfb xauth pulseaudio pulseaudio-utils socat dbus-x11 libgl1-mesa-dri \
    && dpkg-query -W kodi kodi-inputstream-adaptive \
    && rm -rf /var/lib/apt/lists/*
RUN dpkg-query -W -f='${Version}' kodi | grep -Eq ':22[.]'
