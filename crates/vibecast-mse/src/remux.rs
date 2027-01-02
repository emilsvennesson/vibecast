//! Shared single-track fragmented MP4 output for elementary inputs.
use super::{trim::encode_fragment, Bytes};
use mp4_atom::{
    Codec, Edts, Elst, ElstEntry, Encode, Ftyp, Mfhd, Moof, Moov, Mvex, Tfdt, Tfhd, Traf, Trak,
    Trex, Trun, TrunEntry, TrunSamples, Url,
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
    let moof = Moof {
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
    };
    encode_fragment(moof, data)
}
