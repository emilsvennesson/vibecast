//! A simulated player. In a real player, report the observed state after each command.
use cast_media::{Command, MediaSession};
use cast_receiver::{
    messages::{IdleReason, PlayerState},
    namespace::MEDIA,
    Channel, Event,
};

pub async fn handle(media: &mut MediaSession, channel: &Channel, event: Event) {
    match event {
        Event::Connected(sender) => {
            let _ = channel
                .reply(&sender, MEDIA, &media.status_response(0))
                .await;
        }
        Event::Message { sender, data, .. } => {
            let Some(cmd) = media.handle(channel, &sender, data).await else {
                return;
            };
            let (id, state, time, reason) = match cmd {
                Command::Load(load) => {
                    media.current_media = Some(load.media);
                    let state = if load.autoplay {
                        PlayerState::Playing
                    } else {
                        PlayerState::Paused
                    };
                    (
                        load.request_id,
                        state,
                        load.current_time.unwrap_or_default(),
                        None,
                    )
                }
                Command::Play(id) => (id, PlayerState::Playing, media.current_time, None),
                Command::Pause(id) => (id, PlayerState::Paused, media.current_time, None),
                Command::Seek(id, time, resume) => (
                    id,
                    match resume {
                        Some(true) => PlayerState::Playing,
                        Some(false) => PlayerState::Paused,
                        None => media.player_state,
                    },
                    time,
                    None,
                ),
                Command::Tracks(id) | Command::Rate(id) => {
                    (id, media.player_state, media.current_time, None)
                }
                Command::Stop(id) => (id, PlayerState::Idle, 0.0, Some(IdleReason::Cancelled)),
                Command::Volume(_) | Command::SkipAd(_) => return,
            };
            let status = media.report(state, time, None, reason, id);
            let _ = channel.broadcast(MEDIA, &status).await;
            if reason.is_some() {
                media.clear_media();
            }
        }
        _ => {}
    }
}
