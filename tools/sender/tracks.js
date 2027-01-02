const f = cast.framework;
const context = f.CastReceiverContext.getInstance();
const player = context.getPlayerManager();
const audio = player.getAudioTracksManager();
const text = player.getTextTracksManager();
let initialAudio, caption, changes = 0;
player.addEventListener(f.events.EventType.PLAYER_LOAD_COMPLETE, () => {
  const track = text.createTrack();
  track.trackContentType = "text/vtt";
  track.trackContentId = location.origin + "/captions.vtt";
  track.language = "sv";
  track.subtype = f.messages.TextTrackType.SUBTITLES;
  text.addTracks([track]);
  text.setActiveByLanguage("SV-SE");
  text.setTextTrackStyle({fontScale:1.25});
  caption = track.trackId;
  initialAudio = audio.getActiveId();
  const other = audio.getTracks().find(t => t.trackId !== initialAudio);
  if (other) audio.setActiveByLanguage(other.language);
});
player.addEventListener(f.events.EventType.TRACKS_CHANGED, event => {
  if (event instanceof f.events.TracksChangedEvent) changes++;
});
player.setMessageInterceptor("MEDIA_STATUS", entry => {
  entry.customData = {caption,changes,initialAudio, audio:audio.getActiveTrack()?.trackId,
    text:text.getActiveIds(),scale:text.getTextTracksStyle()?.fontScale};
  return entry;
});
context.start();
