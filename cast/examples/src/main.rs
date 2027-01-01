use cast_receiver::{
    async_trait,
    messages::{LaunchRequest, Volume},
    Application, Channel, DeviceIdentity, Event, Handler, ReceiverParams, SessionError,
};
use serde_json::json;

const DASHBOARD: &str = "urn:x-cast:example.dashboard";

#[derive(Default)]
struct Dashboard {
    channel: Option<Channel>,
    #[cfg(feature = "media")]
    media: Option<cast_media::MediaSession>,
}

#[async_trait]
impl Handler for Dashboard {
    type Input = ();

    fn supports(&self, id: &str) -> bool {
        id == "DASHBOARD"
    }

    async fn launch(
        &mut self,
        _: &LaunchRequest,
        channel: Channel,
        _volume: Volume,
    ) -> Result<Application, SessionError> {
        self.channel = Some(channel);
        let namespaces = vec![DASHBOARD.into()];
        #[cfg(feature = "media")]
        let namespaces = {
            self.media = Some(cast_media::MediaSession::new(_volume));
            [namespaces, vec![cast_receiver::namespace::MEDIA.into()]].concat()
        };
        Ok(Application {
            display_name: "Dashboard".into(),
            namespaces,
            icon_url: None,
        })
    }

    async fn event(&mut self, _: &str, event: Event) {
        let Some(channel) = &self.channel else { return };
        match event {
            Event::Message {
                sender,
                namespace,
                data,
            } if namespace == DASHBOARD => {
                let response = json!({"shown": data["slide"]});
                let _ = channel.reply(&sender, &namespace, &response).await;
            }
            Event::Stopped => self.channel = None,
            #[cfg(feature = "media")]
            other => media::handle(self.media.as_mut().unwrap(), channel, other).await,
            #[cfg(not(feature = "media"))]
            _ => {}
        }
    }
}

#[cfg(feature = "media")]
mod media;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let identity = DeviceIdentity::new(
        "Dashboard".into(),
        "Chromecast".into(),
        std::env::var("DEVICE_ID")?,
    );
    let ip = std::env::var("LOCAL_IP")?;
    let mut params =
        ReceiverParams::from_manifest(identity, ip.clone(), std::env::var("CERTS")?.as_ref())?;
    params.bind_host = ip.clone();
    params.advertise_mdns = ip != "127.0.0.1";
    let receiver = cast_receiver::spawn(params, Dashboard::default()).await?;
    println!("{}", receiver.cast_port);
    tokio::signal::ctrl_c().await?;
    receiver.shutdown().await;
    Ok(())
}
