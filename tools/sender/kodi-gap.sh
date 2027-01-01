#!/bin/sh
# Inside the disposable test container, only the private null sink is recorded.
set -eu
cp -R /fixture/addons/* /usr/share/kodi/addons/
sed -i 's|</addons>|<addon>script.module.websocket</addon><addon>script.module.inputstreamhelper</addon><addon>service.vibecast</addon></addons>|' /usr/share/kodi/system/addon-manifest.xml
mkdir -p "$HOME/.kodi/userdata/addon_data/service.vibecast"
echo "<settings version=\"2\"><setting id=\"server_port\">$1</setting></settings>" > "$HOME/.kodi/userdata/addon_data/service.vibecast/settings.xml"
echo '<advancedsettings><fullscreen>false</fullscreen><services><zeroconf>false</zeroconf></services></advancedsettings>' > "$HOME/.kodi/userdata/advancedsettings.xml"
echo '<settings version="2"><setting id="videoscreen.screenmode">WINDOW</setting><setting id="lookandfeel.sounds">resource.uisounds.none</setting></settings>' > "$HOME/.kodi/userdata/guisettings.xml"
for port in "$1" "$2"; do
    socat TCP4-LISTEN:"$port",bind=127.0.0.1,reuseaddr,fork TCP4:host.docker.internal:"$port" &
done
pulseaudio --start -n --exit-idle-time=-1 --load=module-native-protocol-unix --load="module-null-sink sink_name=fixture rate=48000 channels=2"
parec --device=fixture.monitor --rate=48000 --channels=2 --format=s16le --latency-msec=20 > /output/audio.raw &
exec xvfb-run -e /dev/stderr -a -s '-screen 0 1280x720x24' kodi --audio-backend=pulseaudio
