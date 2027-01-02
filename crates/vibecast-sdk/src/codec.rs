//! Codec matching shared by receiver probes and media selection.
use crate::PlayerCapabilities;
use regex::Regex;
use std::sync::LazyLock;

impl PlayerCapabilities {
    /// Check one codec identifier against the advertised player profile.
    /// A video container may include audio tracks as well as video tracks.
    #[must_use]
    pub fn supports_media_codec(&self, codec: &str, video: bool) -> bool {
        let codec = codec.trim().to_ascii_lowercase();
        let (token, params) = codec.split_once('.').unwrap_or((&codec, ""));
        // Some receivers probe UHD by level alone. Retain the conservative
        // output-size policy when there is no explicit decoder level.
        let uhd = self.max_resolution.width >= 3840 && self.max_resolution.height >= 2160;
        let name = match token {
            "avc1" | "avc3" => {
                if codec.contains('.') {
                    if params.len() != 6 || !params.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return false;
                    }
                    let level = u8::from_str_radix(&params[4..], 16).unwrap();
                    if self
                        .max_avc_level_idc
                        .map_or(!uhd && level >= 51, |max| level > max)
                    {
                        return false;
                    }
                }
                "h264"
            }
            "hev1" | "hvc1" => {
                if codec.contains('.') && !self.supports_hevc_params(params, uhd) {
                    return false;
                }
                "hevc"
            }
            "h265" => "hevc",
            "vp08" => "vp8",
            "vp09" => {
                if codec.contains('.') && !vp9_params(params, self.max_vp9_level) {
                    return false;
                }
                "vp9"
            }
            "av01" => {
                if codec.contains('.') && !av1_params(params, self.max_av1_level_idx) {
                    return false;
                }
                "av1"
            }
            "mp4a" => match params.split('.').next() {
                Some("40") if params.split('.').nth(1) == Some("5") => "heaac",
                Some("67") => "aac-mpeg2",
                Some("69" | "6b") => "mp3",
                Some("a5") => "ac3",
                Some("a6") => "eac3",
                _ => "aac",
            },
            "ac-3" => "ac3",
            "ec-3" => "eac3",
            "iamf" => {
                static IAMF: LazyLock<Regex> = LazyLock::new(|| {
                    Regex::new(r"^([0-9]{3})\.([0-9]{3})\.(?:opus|flac|mp4a\.40\.2|ipcm)$").unwrap()
                });
                return IAMF.captures(params).is_some_and(|p| {
                    p[1].parse::<u8>().is_ok()
                        && p[2].parse::<u8>().is_ok()
                        && self
                            .audio_codecs
                            .iter()
                            .any(|c| c.eq_ignore_ascii_case(&codec))
                });
            }
            "" => return false,
            other => other,
        };
        self.audio_codecs.iter().any(|c| c == name) || (video && self.supports_video_codec(name))
    }

    fn supports_hevc_params(&self, params: &str, uhd: bool) -> bool {
        static HEVC: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^([abc]?)([0-9]|[12][0-9]|3[01])\.([0-9a-f]{1,8})\.[lh]([0-9]{1,3})(?:\.[0-9a-f]{1,2}){0,6}$").unwrap()
        });
        let Some(p) = HEVC.captures(params) else {
            return false;
        };
        let Ok(level) = p[4].parse::<u8>() else {
            return false;
        };
        if self
            .max_hevc_level_idc
            .map_or(!uhd && level >= 150, |max| level > max)
        {
            return false;
        }
        let profiles = (u32::from(self.supports_video_codec("hevc-main")) << 1)
            | (u32::from(self.supports_video_codec("hevc-main10")) << 2);
        if profiles == 0 {
            return true;
        }
        // In codec strings bit N indicates compatibility with profile N.
        let compatible =
            (1 << p[2].parse::<u32>().unwrap()) | u32::from_str_radix(&p[3], 16).unwrap();
        p[1].is_empty() && compatible & profiles != 0
    }
}

fn vp9_params(params: &str, max_level: Option<u8>) -> bool {
    static VP9: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?-u)^0[0-3]\.(00|[1-4][01]|[56][0-2])\.(08|10|12)(?:\.0[0-3]\.\d{2}\.\d{2}\.\d{2}\.0[01])?$").unwrap()
    });
    VP9.captures(params)
        .is_some_and(|p| max_level.is_none_or(|max| p[1].parse::<u8>().unwrap() <= max))
}

fn av1_params(params: &str, max_level: Option<u8>) -> bool {
    static AV1: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?-u)^([0-2])\.(0\d|1\d|2[0-3]|31)([mh])\.(08|10|12)(?:\.[01]\.(?:000|100|11[0-2])\.\d{2}\.\d{2}\.\d{2}\.[01])?$").unwrap()
    });
    AV1.captures(params).is_some_and(|p| {
        let level = p[2].parse::<u8>().unwrap();
        max_level.is_none_or(|max| level <= max)
            && (&p[3] != "h" || level >= 8)
            && (&p[4] != "12" || &p[1] == "2")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Resolution;

    #[test]
    fn vp9_and_av1_use_distinct_level_numbering() {
        let mut player = PlayerCapabilities {
            video_codecs: vec!["vp9".into(), "av1".into()],
            ..Default::default()
        };
        for codec in ["vp09.02.62.10", "av01.0.31M.08"] {
            assert!(player.supports_media_codec(codec, true));
        }
        player.max_vp9_level = Some(41);
        player.max_av1_level_idx = Some(0);
        for codec in [
            "vp9",
            "vp09",
            "vp09.00.00.08",
            "vp09.00.41.08",
            "av01.0.00M.08",
        ] {
            assert!(player.supports_media_codec(codec, true), "{codec}");
        }
        for codec in [
            "vp09.00.50.08",
            "vp09.00.32.08",
            "vp09.0.4.08",
            "av01.0.01M.08",
            "av01.0.31M.08",
        ] {
            assert!(!player.supports_media_codec(codec, true), "{codec}");
        }
    }

    #[test]
    fn level_probes_and_hevc_compatibility_use_the_same_output_profile() {
        let mut player = PlayerCapabilities::default();
        player.video_codecs.push("hevc-main".into());
        for codec in [
            "avc1.640032",
            "AVC3.64002A",
            "hev1.1.2.L123",
            "hvc1.2.6.L120.B0",
        ] {
            assert!(player.supports_media_codec(codec, true), "{codec}");
            assert!(!player.supports_media_codec(codec, false), "{codec}");
        }
        let uhd = [
            "avc1.640033",
            "avc3.640034",
            "hvc1.1.2.L150",
            "hev1.1.2.H153",
        ];
        for codec in uhd {
            assert!(!player.supports_media_codec(codec, true), "{codec}");
        }
        player.max_resolution = Resolution::new(3840, 2160);
        for codec in uhd {
            assert!(player.supports_media_codec(codec, true), "{codec}");
        }
        for codec in [
            "hev1.2.4.L153.B0",
            "hvc1.1.2.L120.badflag",
            "avc1.6400zz",
            "avc1.123éa",
        ] {
            assert!(!player.supports_media_codec(codec, true), "{codec}");
        }
    }

    #[test]
    fn audio_profiles_are_distinct_even_inside_video() {
        let mut player = PlayerCapabilities::default();
        for (codec, token) in [
            ("mp4a.40.5", "heaac"),
            ("mp4a.67", "aac-mpeg2"),
            ("mp4a.6B", "mp3"),
            ("mp4a.A5", "ac3"),
            ("mp4a.A6", "eac3"),
        ] {
            assert!(!player.supports_media_codec(codec, true));
            player.audio_codecs.push(token.into());
            assert!(player.supports_media_codec(codec, false));
        }
    }
}
