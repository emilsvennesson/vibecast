//! The player command sink.

use async_trait::async_trait;

use crate::protocol::PlayerCommand;

/// A player that plays media in response to bridge commands.
///
/// The browser bridge is the default implementation; a future native player
/// can implement this trait without touching the coordinator.
#[async_trait]
pub trait Player: Send + Sync {
    /// Per-player display observations, independent of media session lifetime.
    fn display_updates(&self) -> Option<tokio::sync::watch::Receiver<cast_messages::DisplayState>> {
        None
    }

    /// Direct control of the playback CDM, when available.
    fn eme(&self) -> Option<std::sync::Arc<dyn crate::eme::backend::Backend>> {
        None
    }

    /// Supports prequeueing progressive audio on a continuous timeline.
    fn supports_gapless_audio(&self) -> bool {
        false
    }

    /// Whether this player accepts adaptive stream preparation.
    fn supports_preload(&self) -> bool {
        false
    }

    /// Speculative commands must never delay ordinary playback.
    fn try_preload(&self, _command: PlayerCommand) {}

    /// Deliver a command to the player(s).
    async fn send(&self, command: PlayerCommand);
}
