//! Vibecast app, proxy and player adapter for the public Cast receiver.
#![forbid(unsafe_code)]

mod clock;
mod coordinator;
mod hub;

mod proxy;
mod registry;
mod relay;

#[cfg(test)]
mod tests;

pub use cast_receiver::DeviceIdentity;
pub use hub::{DeviceHub, HubConfig};
pub use registry::{AppRegistry, AppResolver, PreparedApp, RegisteredApp, RegistryError};
pub use vibecast_player_api::ProxyRegistrar;
