//! Some demuxers interpret the unsigned MP4 media timescale as signed.
//! Reduce only the DASH output clock and only by an exact common divisor.
//! The buffer and all splice decisions stay in the original integer ticks.
use super::{trim, Bytes, Init};
use mp4_atom::{Decode, Encode, Ftyp, Header, Moov, TrunSamples};
use num_integer::gcd;

pub(super) fn divisor(scale: u32, ticks: &[u64]) -> u64 {
    if scale <= i32::MAX as u32 {
        return 1;
    }
    ticks.iter().copied().fold(u64::from(scale), gcd)
}

pub(super) fn init(init: &Init, raw: bool, factor: u64) -> Option<Bytes> {
    if !raw && factor == 1 {
        return Some(init.bytes.clone());
    }
    let mut input = init.bytes.as_ref();
    let ftyp = Ftyp::decode(&mut input).ok()?;
    // A validated init may include optional top-level boxes before moov.
    loop {
        let mut cursor = input;
        let h = Header::decode(&mut cursor).ok()?;
        if <[u8; 4]>::from(h.kind) == *b"moov" {
            break;
        }
        input = cursor.get(h.size?..)?;
    }
    let mut moov = Moov::decode(&mut input).ok()?;
    let track = moov.trak.first_mut()?;
    // For periods after encoder priming DASH presentationTimeOffset
    // replaces the edit. Avoid discarding the first real packet again.
    if raw {
        if init.dimensions.is_some() || init.media_time == 0 || init.delay != 0 {
            return None;
        }
        track.edts = None;
    }
    let mdhd = &mut track.mdia.mdhd;
    mdhd.timescale /= factor as u32;
    if let Some(duration) = &mut mdhd.duration {
        *duration /= factor;
    }
    // Movie and edit segment durations use mvhd, not mdhd.
    if let Some(list) = track.edts.as_mut().and_then(|e| e.elst.as_mut()) {
        for entry in &mut list.entries {
            if let Some(time) = &mut entry.media_time {
                *time /= factor;
            }
        }
    }
    for trex in &mut moov.mvex.as_mut()?.trex {
        if trex.track_id == track.tkhd.track_id {
            trex.default_sample_duration /= factor as u32;
        }
    }
    let mut bytes = Vec::new();
    ftyp.encode(&mut bytes).ok()?;
    moov.encode(&mut bytes).ok()?;
    Some(bytes.into())
}

pub(super) fn fragment(data: &[u8], factor: u64) -> Option<Bytes> {
    // Drop the input sidx along with other optional prefixes. SegmentTimeline
    // addresses the re-encoded moof and its unchanged media payload directly.
    let (mut moof, payload) = trim::parse(data)?;
    let traf = moof.traf.first_mut()?;
    traf.tfdt.as_mut()?.base_media_decode_time /= factor;
    if let Some(duration) = &mut traf.tfhd.default_sample_duration {
        *duration /= factor as u32;
    }
    for run in &mut traf.trun {
        let mut entries = Vec::with_capacity(run.samples.len());
        for mut entry in run.samples.iter() {
            if let Some(duration) = &mut entry.duration {
                *duration /= factor as u32;
            }
            if let Some(offset) = &mut entry.cts {
                *offset /= factor as i64;
            }
            entries.push(entry);
        }
        run.samples = TrunSamples::Explicit(entries);
        run.data_offset = None;
    }
    trim::encode_fragment(moof, payload)
}
