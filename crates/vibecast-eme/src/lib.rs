//! EME configuration selection. The player supplies the combinations it can
//! actually use together, after applying origin policy and consent.
#![forbid(unsafe_code)]
pub mod backend;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Requirement {
    Required,
    #[default]
    Optional,
    NotAllowed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Capability {
    pub content_type: String,
    pub encryption_scheme: Option<String>,
    pub robustness: String,
}

/// A candidate or a selected configuration. An omitted sessionTypes defaults
/// to temporary, while an explicitly empty sequence stays empty.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Configuration {
    pub label: String,
    pub init_data_types: Vec<String>,
    pub audio_capabilities: Vec<Capability>,
    pub video_capabilities: Vec<Capability>,
    pub distinctive_identifier: Requirement,
    pub persistent_state: Requirement,
    pub session_types: Vec<String>,
}

impl Default for Configuration {
    fn default() -> Self {
        Self {
            label: String::new(),
            init_data_types: Vec::new(),
            audio_capabilities: Vec::new(),
            video_capabilities: Vec::new(),
            distinctive_identifier: Requirement::Optional,
            persistent_state: Requirement::Optional,
            session_types: vec!["temporary".into()],
        }
    }
}

/// One jointly supported configuration. Never combine independent profiles
/// to infer support for a codec, scheme or robustness combination.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub key_system: String,
    pub configuration: Configuration,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum AccessError {
    #[error("empty key system or configuration sequence")]
    InvalidRequest,
    #[error("no supported key system configuration")]
    NotSupported,
}

/// Select the first supported candidate in caller order. Only pass profiles
/// for backends that can control the CDM session used for playback.
pub fn select(
    key_system: &str,
    candidates: &[Configuration],
    profiles: &[Profile],
) -> Result<Configuration, AccessError> {
    if key_system.is_empty() || candidates.is_empty() {
        return Err(AccessError::InvalidRequest);
    }
    for candidate in candidates {
        // In EME order (init data, video, audio), prefer the joint profile
        // retaining the earliest requested entry where the profiles differ.
        let mut best = None;
        let mut retained = Vec::new();
        for profile in profiles.iter().filter(|p| p.key_system == key_system) {
            let Some((selected, matches)) = candidate.supported_by(&profile.configuration) else {
                continue;
            };
            if matches.iter().all(|&supported| supported) {
                return Ok(selected);
            }
            if matches > retained {
                best = Some(selected);
                retained = matches;
            }
        }
        if let Some(selected) = best {
            return Ok(selected);
        }
    }
    Err(AccessError::NotSupported)
}

fn requirement(request: Requirement, offered: Requirement) -> Option<Requirement> {
    use Requirement::*;
    match (request, offered) {
        // The backend must explicitly opt in after obtaining consent.
        (Required, NotAllowed | Optional) | (NotAllowed, Required) => None,
        (_, Required) => Some(Required),
        _ => Some(NotAllowed),
    }
}

impl Configuration {
    fn supported_by(&self, profile: &Self) -> Option<(Self, Vec<bool>)> {
        if self.audio_capabilities.is_empty() && self.video_capabilities.is_empty() {
            return None;
        }
        let mut selected = self.clone();
        let mut retained = Vec::new();
        selected.init_data_types.retain(|t| {
            let supported = !t.is_empty() && profile.init_data_types.contains(t);
            retained.push(supported);
            supported
        });
        if !self.init_data_types.is_empty() && selected.init_data_types.is_empty() {
            return None;
        }
        selected.distinctive_identifier =
            requirement(self.distinctive_identifier, profile.distinctive_identifier)?;
        for session in &self.session_types {
            if !profile.session_types.contains(session) {
                return None;
            }
            match session.as_str() {
                "temporary" => (),
                "persistent-license" if self.persistent_state != Requirement::NotAllowed => {
                    selected.persistent_state = Requirement::Required;
                }
                _ => return None,
            }
        }
        selected.persistent_state =
            requirement(selected.persistent_state, profile.persistent_state)?;
        filter(
            &mut selected.video_capabilities,
            &profile.video_capabilities,
            "video",
            &mut retained,
        )?;
        filter(
            &mut selected.audio_capabilities,
            &profile.audio_capabilities,
            "audio",
            &mut retained,
        )?;
        Some((selected, retained))
    }
}

// Use the browser MIME parser. Invalid parameters are ignored, while
// unrecognized valid parameters make this capability unsupported.
fn media_type(input: &str, kind: &str) -> Option<(String, String)> {
    let media: data_url::mime::Mime = input.parse().ok()?;
    if media.type_ != kind || media.parameters.len() != 1 {
        return None;
    }
    let codec = media.get_parameter("codecs")?.trim();
    if codec.is_empty() || codec.contains(',') {
        return None;
    }
    // RFC 6381 §3.3 keeps sample entry names case-sensitive. The AVC
    // suffix encodes three bytes as hex. Normalize only the comparison key.
    let mut codec = codec.to_owned();
    if let Some(("avc1" | "avc3", hex)) = codec.split_once('.') {
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            codec.make_ascii_lowercase();
        }
    }
    Some((media.subtype, codec))
}

fn filter(
    requested: &mut Vec<Capability>,
    offered: &[Capability],
    kind: &str,
    retained: &mut Vec<bool>,
) -> Option<()> {
    if requested.is_empty() {
        return Some(());
    }
    if requested.iter().any(|c| c.content_type.is_empty()) {
        return None;
    }
    requested.retain(|item| {
        let supported = media_type(&item.content_type, kind).is_some_and(|media| {
            offered.iter().any(|available| {
                if item.robustness != available.robustness
                    || (item.encryption_scheme.is_some()
                        && item.encryption_scheme != available.encryption_scheme)
                {
                    return false;
                }
                media_type(&available.content_type, kind).as_ref() == Some(&media)
            })
        });
        retained.push(supported);
        supported
    });
    (!requested.is_empty()).then_some(())
}
