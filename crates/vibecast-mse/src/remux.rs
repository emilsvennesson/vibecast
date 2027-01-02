//! Shared single-track fragmented MP4 output for elementary inputs.
use super::{trim::encode_fragment, Bytes};
use mp4_atom::{
    Audio, Codec, Dops, Edts, Elst, ElstEntry, Encode, Ftyp, Mfhd, Moof, Moov, Mvex, Opus,
    OpusChannelMapping, Tfdt, Tfhd, Traf, Trak, Trex, Trun, TrunEntry, TrunSamples, Url,
};

pub(super) fn initialization(
    track_id: u32,
    timescale: u32,
    duration: Option<u64>,
    codec: Codec,
    dimensions: Option<(u16, u16)>,
) -> Option<Bytes> {
    let mut trak = Trak::default();
    trak.tkhd.track_id = track_id;
    trak.tkhd.enabled = true;
    trak.tkhd.in_movie = true;
    if let Some((width, height)) = dimensions {
        trak.tkhd.width = width.into();
        trak.tkhd.height = height.into();
        trak.mdia.hdlr.handler = b"vide".into();
        trak.mdia.minf.vmhd = Some(Default::default());
    } else {
        trak.mdia.hdlr.handler = b"soun".into();
        trak.tkhd.volume = 1u8.into();
        trak.mdia.minf.smhd = Some(Default::default());
    }
    if let Codec::Opus(opus) = &codec {
        if opus.dops.pre_skip > 0 {
            trak.edts = Some(Edts {
                elst: Some(Elst {
                    entries: vec![ElstEntry {
                        segment_duration: 0,
                        media_time: Some(opus.dops.pre_skip.into()),
                        media_rate: 1i16.into(),
                    }],
                }),
            });
        }
    }
    trak.mdia.mdhd.timescale = timescale;
    trak.mdia.mdhd.language = "und".into();
    let minf = &mut trak.mdia.minf;
    minf.dinf.dref.entries = vec![Url {
        location: String::new(),
    }
    .into()];
    minf.stbl.stco = Some(Default::default());
    minf.stbl.stsd.codecs.push(codec);
    let mut moov = Moov::default();
    moov.mvhd.next_track_id = track_id.checked_add(1)?;
    moov.mvhd.timescale = timescale;
    moov.mvhd.duration = duration;
    moov.trak.push(trak);
    moov.mvex = Some(Mvex {
        mehd: None,
        trex: vec![Trex {
            track_id,
            default_sample_description_index: 1,
            ..Default::default()
        }],
    });
    let mut bytes = vec![];
    Ftyp {
        major_brand: b"iso6".into(),
        minor_version: 0,
        compatible_brands: vec![b"iso6".into(), b"dash".into()],
    }
    .encode(&mut bytes)
    .ok()?;
    moov.encode(&mut bytes).ok()?;
    Some(bytes.into())
}

pub(super) fn fragment(
    track_id: u32,
    sequence_number: u32,
    first: u64,
    samples: Vec<TrunEntry>,
    data: &[u8],
) -> Option<Bytes> {
    encode_fragment(
        movie_fragment(track_id, sequence_number, first, samples),
        data,
    )
}

pub(super) fn movie_fragment(
    track_id: u32,
    sequence_number: u32,
    first: u64,
    samples: Vec<TrunEntry>,
) -> Moof {
    Moof {
        mfhd: Mfhd { sequence_number },
        traf: vec![Traf {
            tfhd: Tfhd {
                track_id,
                default_base_is_moof: true,
                ..Default::default()
            },
            tfdt: Some(Tfdt {
                base_media_decode_time: first,
            }),
            trun: vec![Trun {
                data_offset: None,
                samples: TrunSamples::Explicit(samples),
            }],
            ..Default::default()
        }],
    }
}

pub(super) fn opus_head(extra: &[u8]) -> Option<Dops> {
    use symphonia_common::xiph::audio::opus::OpusHead;
    use symphonia_core::io::BufReader;

    let head = OpusHead::read(&mut BufReader::new(extra), 1).ok()?;
    let channels = u8::try_from(head.channels.count()).ok()?;
    // Symphonia identifies the layout but does not expose the stream map.
    // Preserve the actual table, including silent or repeated channels.
    // mp4-atom validates the stream counts and indices when writing dOps.
    let channel_mapping = match extra.get(18..)? {
        [0, ..] => None,
        [1, streams, coupled, table @ ..] => Some(OpusChannelMapping {
            family: 1,
            stream_count: *streams,
            coupled_count: *coupled,
            channel_mapping: table.get(..usize::from(channels))?.to_vec(),
        }),
        _ => return None,
    };
    Some(Dops {
        output_channel_count: channels,
        pre_skip: head.pre_skip,
        input_sample_rate: head.original_sample_rate,
        output_gain: head.gain,
        channel_mapping,
    })
}

pub(super) fn opus(dops: Dops) -> Codec {
    Codec::Opus(Opus {
        audio: Audio {
            data_reference_index: 1,
            channel_count: dops.output_channel_count.into(),
            sample_size: 16,
            sample_rate: 48000u16.into(),
        },
        dops,
        btrt: None,
    })
}

// RFC 6716 §3.1. Decode the packet duration on the Opus 48 kHz clock.
pub(super) fn opus_samples(data: &[u8]) -> Option<u32> {
    let config = data.first()? >> 3;
    let frame = match config {
        0..=11 => [480, 960, 1920, 2880][usize::from(config & 3)],
        12..=15 => [480, 960][usize::from(config & 1)],
        _ => 120 << (config & 3),
    };
    let count = match data[0] & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => data.get(1)? & 63,
    };
    let n = frame * u32::from(count);
    (1..=5760).contains(&n).then_some(n)
}
