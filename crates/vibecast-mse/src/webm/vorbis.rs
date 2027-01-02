//! DASH carries Vorbis in WebM. Retain the source track entry and store
//! compressed packets in the shared run table for trimming and retiming.
use super::{
    element, remux, Bytes, FormatReader, Init, MkvReader, MkvTrack, Packet, TrunEntry, CLUSTER,
    EBML, SEGMENT, TRACKS,
};
use mp4_atom::Trex;
use symphonia_codec_vorbis::VorbisDecoder;
use symphonia_core::codecs::audio::{well_known::CODEC_ID_VORBIS, AudioDecoder};

pub(super) fn accepts(track: &MkvTrack) -> bool {
    track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .is_some_and(|p| p.codec == CODEC_ID_VORBIS)
}

// Use a fixed-width EBML length when filtering a container element.
fn size(out: &mut Vec<u8>, n: usize) -> Option<()> {
    if n >= (1 << 28) - 1 {
        return None;
    }
    out.extend_from_slice(&((n as u32) | (1 << 28)).to_be_bytes());
    Some(())
}

fn track_entry(mut entries: &[u8], id: u32) -> Option<&[u8]> {
    while !entries.is_empty() {
        let (tag, end, head) = element(entries)??;
        let (entry, rest) = entries.split_at(end);
        entries = rest;
        if tag != 0xae {
            continue;
        }
        let mut fields = &entry[head..];
        while !fields.is_empty() {
            let (key, value) = super::child(&mut fields)?;
            if key == 0xd7
                && value.len() <= 4
                && value.iter().fold(0u32, |v, &b| v << 8 | u32::from(b)) == id
            {
                return Some(entry);
            }
        }
    }
    None
}

fn header(data: &[u8], track: &MkvTrack) -> Option<(Bytes, u64)> {
    if !(1..=126).contains(&track.id) {
        return None;
    }
    let (EBML, n, _) = element(data)?? else {
        return None;
    };
    let (SEGMENT, m, _) = element(&data[n..])?? else {
        return None;
    };
    let mut output = data[..n].to_vec();
    output.extend_from_slice(&SEGMENT.to_be_bytes());
    output.push(0xff);
    let mut rest = &data[n + m..];
    while !rest.is_empty() {
        let (id, len, prefix) = element(rest)??;
        if id == 0x1549a966 {
            output.extend_from_slice(&rest[..len]);
        }
        if id == TRACKS {
            let entry = track_entry(&rest[prefix..len], track.id)?;
            output.extend_from_slice(&TRACKS.to_be_bytes());
            size(&mut output, entry.len())?;
            output.extend_from_slice(entry);
            let (_, mut fields) = super::child(&mut &entry[..])?;
            let mut delay = 0;
            while !fields.is_empty() {
                let (key, value) = super::child(&mut fields)?;
                if key == 0x56aa {
                    if value.len() > 8 {
                        return None;
                    }
                    delay = value.iter().fold(0u64, |v, &b| v << 8 | u64::from(b));
                }
            }
            return Some((output.into(), delay));
        }
        rest = &rest[len..];
    }
    None
}

pub(super) fn init(mkv: &MkvReader<'_>, track: &MkvTrack, data: &[u8]) -> Option<Init> {
    let (bytes, delay_ns) = header(data, track)?;
    let base = track.time_base?;
    if base.numer.get() != 1 || !accepts(track) {
        return None;
    }
    let scale = base.denom.get();
    let params = track.codec_params.as_ref()?.audio()?;
    VorbisDecoder::try_new(params, &Default::default()).ok()?;
    Some(Init {
        protection: None,
        language: track.language.as_deref().unwrap_or("und").into(),
        id: 0,
        duration: mkv
            .media_info()
            .duration
            .map_or(f64::INFINITY, |d| d.get() as f64 / f64::from(scale)),
        bytes,
        defaults: Trex {
            track_id: track.id,
            ..Default::default()
        },
        description: Default::default(),
        scale,
        divisor: 1,
        media_time: delay_ns.checked_div(1_000_000_000 / u64::from(scale))?,
        delay: 0,
        codec: "vorbis".into(),
        dimensions: None,
    })
}

pub(super) fn fragment(
    mkv: &MkvReader<'_>,
    id: u32,
    packets: Vec<Packet>,
    seq: u32,
    delay: u64,
    padding_ns: u64,
) -> Option<Bytes> {
    let track = mkv.tracks().iter().find(|t| t.id == id)?;
    let params = track.codec_params.as_ref()?.audio()?;
    let scale = u64::from(track.time_base?.denom.get());
    let rate = u64::from(params.sample_rate?);
    // Symphonia subtracts CodecDelay. Restore the original block timestamps
    // because the WebM track entry keeps that delay for the player.
    let first = packets.first()?.pts.get().checked_add_unsigned(delay)?;
    let last = packets.last()?;
    // WebM usually omits BlockDuration. Vorbis overlap depends on both
    // adjacent block sizes, so ask Symphonia for the final packet length.
    i16::try_from(last.pts.get().checked_sub(packets.first()?.pts.get())?).ok()?;
    let mut decoder = VorbisDecoder::try_new(params, &Default::default()).ok()?;
    let prev = packets.get(packets.len().saturating_sub(2))?;
    decoder.decode(prev).ok()?;
    let frames = decoder.decode(last).ok()?.frames() as u64;
    let tail = (frames.checked_mul(scale)? + rate / 2).checked_div(rate)?;
    let tick_ns = 1_000_000_000u64.checked_div(scale)?;
    let cut = padding_ns.checked_add(tick_ns / 2)?.checked_div(tick_ns)?;
    let mut samples = Vec::new();
    let mut data = Vec::new();
    for (i, p) in packets.iter().enumerate() {
        let (duration, padding) = match packets.get(i + 1) {
            Some(next) => (
                u64::try_from(next.pts.get().checked_sub(p.pts.get())?).ok()?,
                0,
            ),
            None => (tail.checked_sub(cut)?, padding_ns),
        };
        if duration == 0 {
            return None;
        }
        samples.push(TrunEntry {
            duration: Some(duration.try_into().ok()?),
            size: Some((8 + p.data.len()).try_into().ok()?),
            flags: Some(0x02000000),
            cts: None,
        });
        // Keep the original duration with each internal packet. Edits can
        // shorten its run-table duration without rewriting the payload.
        let original = duration.checked_mul(tick_ns)?.checked_add(padding)?;
        data.extend_from_slice(&original.to_be_bytes());
        data.extend_from_slice(&p.data);
    }
    remux::fragment(id, seq, first.try_into().ok()?, samples, &data)
}

// The run table contains unpacked frames. Rewrap them as single, unlaced
// SimpleBlocks using the edited decode time and durations.
pub(crate) fn cluster(init: &Init, bytes: &[u8]) -> Option<Bytes> {
    let (moof, mut payload) = crate::trim::parse(bytes)?;
    let traf = moof.traf.first()?;
    let start = traf.tfdt.as_ref()?.base_media_decode_time;
    let mut body = vec![0xe7, 0x88];
    body.extend_from_slice(&start.to_be_bytes());
    let mut delta = 0u32;
    for run in &traf.trun {
        for entry in run.samples.iter() {
            let (frame, rest) = payload.split_at_checked(entry.size? as usize)?;
            payload = rest;
            let (duration, frame) = frame.split_first_chunk::<8>()?;
            let tick_ns = 1_000_000_000 / u64::from(init.scale);
            let discard =
                u64::from_be_bytes(*duration).checked_sub(u64::from(entry.duration?) * tick_ns)?;
            if discard == 0 {
                body.push(0xa3);
            } else {
                // BlockGroup contains a Block and signed DiscardPadding in ns.
                body.push(0xa0);
                size(&mut body, 5 + 4 + frame.len() + 11)?;
                body.push(0xa1);
            }
            size(&mut body, frame.len() + 4)?;
            body.push(0x80 | u8::try_from(init.defaults.track_id).ok()?);
            body.extend_from_slice(&i16::try_from(delta).ok()?.to_be_bytes());
            body.push(if discard == 0 { 0x80 } else { 0 });
            body.extend_from_slice(frame);
            if discard != 0 {
                body.extend_from_slice(&[0x75, 0xa2, 0x88]);
                body.extend_from_slice(&discard.to_be_bytes());
            }
            delta = delta.checked_add(entry.duration?)?;
        }
    }
    let mut out = CLUSTER.to_be_bytes().to_vec();
    size(&mut out, body.len())?;
    out.extend_from_slice(&body);
    Some(out.into())
}
