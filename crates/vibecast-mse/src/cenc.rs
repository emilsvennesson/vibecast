//! ISO Common Encryption metadata for fragmented MP4.
//! The decoder receives the original protected sample entry and ciphertext.
mod chunks;
use base64::{engine::general_purpose::STANDARD, Engine as _};
pub use chunks::CencSample;
use mp4_atom::{Audio, Codec, Decode, Encode, FourCC, Header, SencBoxVersion, Traf, Visual};
use quick_xml::{events::BytesText, Writer};
use std::ops::Range;
use uuid::Uuid;

#[derive(Clone)]
pub(super) struct Protection {
    kid: Uuid,
    headers: Vec<(Uuid, Range<usize>)>,
    iv_size: usize,
    track_groups: Vec<u8>,
}

fn next<'a>(input: &mut &'a [u8]) -> Option<([u8; 4], &'a [u8])> {
    let h = Header::decode(input).ok()?;
    let (body, rest) = input.split_at_checked(h.size?)?;
    *input = rest;
    Some((h.kind.into(), body))
}

fn child<'a>(mut data: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    let mut found = None;
    while !data.is_empty() {
        let (kind, body) = next(&mut data)?;
        if kind == *name && found.replace(body).is_some() {
            return None;
        }
    }
    found
}

// Keep offsets into the original initialization so large opaque payloads
// count once against the receiver's media budget.
fn headers(init: &[u8]) -> Option<Vec<(Uuid, Range<usize>)>> {
    let boxes = child(init, b"moov")?;
    scan(boxes, init.len())
}

fn scan(mut boxes: &[u8], end: usize) -> Option<Vec<(Uuid, Range<usize>)>> {
    let mut headers = Vec::new();
    while !boxes.is_empty() {
        let start = end - boxes.len();
        let (kind, mut body) = next(&mut boxes)?;
        if &kind != b"pssh" {
            continue;
        }
        let [version, 0, 0, 0] = <[u8; 4]>::decode(&mut body).ok()? else {
            return None;
        };
        let system = Uuid::from_bytes(<[u8; 16]>::decode(&mut body).ok()?);
        if version == 1 {
            let count = u32::decode(&mut body).ok()? as usize;
            body = body.get(count.checked_mul(16)?..)?;
        } else if version != 0 {
            return None;
        }
        let len = u32::decode(&mut body).ok()? as usize;
        if body.len() != len || headers.len() >= 32 {
            return None;
        }
        headers.push((system, start..end - boxes.len()));
    }
    Some(headers)
}

/// Events belong to the input byte stream, before mux splitting or edits.
/// Only directly adjacent boxes form one CENC initialization data value.
#[derive(Default)]
pub(super) struct InitData {
    pub groups: Vec<Vec<u8>>,
    size: usize,
}

impl InitData {
    pub fn encounter(&mut self, body: &[u8]) -> Option<()> {
        let mut previous = None;
        for (_, range) in scan(body, body.len())? {
            self.size = self.size.checked_add(range.len())?;
            if self.size > 1024 * 1024 {
                return None;
            }
            if previous != Some(range.start) {
                if self.groups.len() >= 128 {
                    return None;
                }
                self.groups.push(Vec::new());
            }
            previous = Some(range.end);
            self.groups.last_mut()?.extend_from_slice(&body[range]);
        }
        Some(())
    }
}

// mp4-atom cannot encode opaque sample entries. Copy the selected trak
// and movie PSSH boxes verbatim, using the filtered defaults from the muxer.
pub(super) fn write_movie(
    bytes: &mut Vec<u8>,
    movie: &[u8],
    index: usize,
    defaults: &mp4_atom::Mvex,
) -> Option<()> {
    let mut boxes = child(movie, b"moov")?;
    let start = bytes.len();
    bytes.extend_from_slice(b"\0\0\0\0moov");
    let mut track = 0;
    while !boxes.is_empty() {
        let before = boxes;
        let (tag, _) = next(&mut boxes)?;
        if &tag == b"trak" {
            track += 1;
            if track != index + 1 {
                continue;
            }
        }
        if &tag == b"mvex" {
            defaults.encode(bytes).ok()?;
        } else {
            bytes.extend_from_slice(&before[..before.len() - boxes.len()]);
        }
    }
    let size = u32::try_from(bytes.len() - start).ok()?;
    bytes[start..start + 4].copy_from_slice(&size.to_be_bytes());
    Some(())
}

// ISO BMFF 8.9. Sample groups may override both the KID and the IV size.
fn encryption_groups(groups: &[mp4_atom::Sgpd]) -> Option<Vec<u8>> {
    let mut matching = groups
        .iter()
        .filter(|g| g.grouping_type == FourCC::new(b"seig"));
    let Some(group) = matching.next() else {
        return Some(Vec::new());
    };
    if matching.next().is_some() {
        return None;
    }
    let mut widths = Vec::new();
    for desc in &group.entries {
        let mp4_atom::AnySampleGroupEntry::UnknownGroupingType(_, data) = &desc.entry else {
            return None;
        };
        if data.len() != 20 || data[..3] != [0, 0, 1] || !matches!(data[3], 8 | 16) {
            return None;
        }
        widths.push(data[3]);
    }
    Some(widths)
}

impl Protection {
    pub fn write(&self, xml: &mut Writer<Vec<u8>>, init: &[u8]) -> std::io::Result<()> {
        xml.create_element("ContentProtection")
            .with_attribute(("schemeIdUri", "urn:mpeg:dash:mp4protection:2011"))
            .with_attribute(("value", "cenc"))
            .with_attribute(("cenc:default_KID", self.kid.to_string().as_str()))
            .write_empty()?;
        for (system, range) in &self.headers {
            // Period boundaries may repeat a track's headers many times.
            if xml.get_ref().len() + range.len().div_ceil(3) * 4 > super::LIMIT {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            let encoded = STANDARD.encode(&init[range.clone()]);
            xml.create_element("ContentProtection")
                .with_attribute(("schemeIdUri", system.urn().to_string().as_str()))
                .write_inner_content(|w| {
                    w.create_element("cenc:pssh")
                        .write_text_content(BytesText::new(&encoded))?;
                    Ok(())
                })?;
        }
        Ok(())
    }

    // mp4-atom exposes encv and enca as opaque entries. Decode the original
    // codec for timeline/manifest metadata only. Never serve this temporary entry.
    pub fn parse(
        kind: &str,
        tag: FourCC,
        data: &[u8],
        init: &[u8],
        groups: &[mp4_atom::Sgpd],
    ) -> Option<(Self, Codec)> {
        let mut children = data;
        match (kind, &<[u8; 4]>::from(tag)) {
            ("audio", b"enca") => {
                Audio::decode(&mut children).ok()?;
            }
            ("video", b"encv") => {
                Visual::decode(&mut children).ok()?;
            }
            _ => return None,
        }
        let mut body = data[..data.len() - children.len()].to_vec();
        let mut info = None;
        while !children.is_empty() {
            let start = children;
            let (name, value) = next(&mut children)?;
            if &name == b"sinf" {
                if info.replace(value).is_some() {
                    return None;
                }
            } else {
                body.extend_from_slice(&start[..start.len() - children.len()]);
            }
        }
        let info = info?;
        let original: &[u8; 4] = child(info, b"frma")?.try_into().ok()?;
        let scheme = child(info, b"schm")?;
        if scheme.len() < 12 || scheme.get(4..8)? != b"cenc" {
            return None;
        }
        let tenc = child(child(info, b"schi")?, b"tenc")?;
        // Version 0, no pattern or constant IV, protected samples.
        if tenc.len() != 24 || tenc.get(..7)? != [0, 0, 0, 0, 0, 0, 1] || !matches!(tenc[7], 8 | 16)
        {
            return None;
        }
        let kid = Uuid::from_slice(tenc.get(8..)?).ok()?;
        let mut entry = Vec::new();
        Header {
            kind: FourCC::new(original),
            size: Some(body.len()),
        }
        .encode(&mut entry)
        .ok()?;
        entry.extend_from_slice(&body);
        let codec = Codec::decode(&mut entry.as_slice()).ok()?;
        Some((
            Self {
                kid,
                headers: headers(init)?,
                iv_size: usize::from(tenc[7]),
                track_groups: encryption_groups(groups)?,
            },
            codec,
        ))
    }

    // Keep mappings run-length encoded. An untrusted sample count must
    // never turn into an allocation of that many IV sizes.
    fn iv_sizes(&self, traf: &Traf, count: u32) -> Option<impl Iterator<Item = usize>> {
        let local = encryption_groups(&traf.sgpd)?;
        let mut groups = traf
            .sbgp
            .iter()
            .filter(|g| g.grouping_type == FourCC::new(b"seig"));
        let mut remaining = count;
        let mut runs = Vec::new();
        if let Some(group) = groups.next() {
            if groups.next().is_some() {
                return None;
            }
            for run in &group.entries {
                remaining = remaining.checked_sub(run.sample_count)?;
                let width = match run.group_description_index {
                    0 => self.iv_size,
                    index @ 1..=0xffff => usize::from(*self.track_groups.get(index as usize - 1)?),
                    0x10000 => return None,
                    index => usize::from(*local.get((index - 0x10001) as usize)?),
                };
                runs.push((width, run.sample_count));
            }
        }
        runs.push((self.iv_size, remaining));
        Some(
            runs.into_iter()
                .flat_map(|(width, n)| std::iter::repeat_n(width, n as usize)),
        )
    }

    pub fn validate(
        &self,
        traf: &Traf,
        moof: &[u8],
        track_index: usize,
        default_size: u32,
    ) -> Option<()> {
        if traf.saiz.len() > 1 || traf.saio.len() > 1 {
            return None;
        }
        let sizes = traf.saiz.first();
        let offsets = traf.saio.first();
        if let (Some(s), Some(o)) = (sizes, offsets) {
            if s.aux_info != o.aux_info {
                return None;
            }
        }
        let aux = sizes
            .and_then(|s| s.aux_info.as_ref())
            .or_else(|| offsets.and_then(|o| o.aux_info.as_ref()));
        if aux.is_some_and(|a| {
            a.aux_info_type != FourCC::new(b"cenc") || a.aux_info_type_parameter != 0
        }) {
            return None;
        }
        // Inline records carry their own count and subsample flag. Auxiliary
        // records instead use the per-sample sizes and moof-relative offset.
        let (mut input, count, subsamples) = if let Some(senc) = &traf.senc {
            let raw = encryption_box(moof, track_index)?;
            if senc.version != SencBoxVersion::V0
                || raw.get(..4)? != [0, 0, 0, if senc.use_subsamples { 2 } else { 0 }]
            {
                return None;
            }
            if let Some(offsets) = offsets {
                if offsets.offsets != [records_offset(moof, raw)?] {
                    return None;
                }
            }
            let mut input = senc.data.as_slice();
            let count = u32::decode(&mut input).ok()?;
            (input, count, Some(senc.use_subsamples))
        } else {
            let sizes = sizes?;
            let records = auxiliary_records(traf, moof, track_index)?;
            (records, sizes.sample_count, None)
        };
        if sizes.is_some_and(|s| s.sample_count != count) {
            return None;
        }
        let mut widths = self.iv_sizes(traf, count)?;
        let mut index = 0;
        for run in &traf.trun {
            for sample in run.samples.iter() {
                let before = input.len();
                let size = match sizes {
                    Some(s) if s.default_sample_info_size == 0 => {
                        Some(*s.sample_info_size.get(index)?)
                    }
                    Some(s) => Some(s.default_sample_info_size),
                    None => None,
                }
                .map(usize::from);
                let width = widths.next()?;
                let has_pairs = subsamples.unwrap_or_else(|| size.is_some_and(|n| n > width));
                let mut pairs = Self::read_record(&mut input, width, has_pairs)?;
                if !pairs.is_empty() {
                    let mut length = 0u64;
                    while !pairs.is_empty() {
                        length += u64::from(u16::decode(&mut pairs).ok()?);
                        length += u64::from(u32::decode(&mut pairs).ok()?);
                    }
                    let sample_size = sample
                        .size
                        .or(traf.tfhd.default_sample_size)
                        .unwrap_or(default_size);
                    if length != u64::from(sample_size) {
                        return None;
                    }
                }
                if size.is_some_and(|n| before - input.len() != n) {
                    return None;
                }
                index += 1;
            }
        }
        (input.is_empty() && index == count as usize).then_some(())
    }
}

fn auxiliary_records<'a>(traf: &Traf, moof: &'a [u8], track_index: usize) -> Option<&'a [u8]> {
    let sizes = traf.saiz.first()?;
    let [offset] = traf.saio.first()?.offsets.as_slice() else {
        return None;
    };
    let offset = usize::try_from(*offset).ok()?;
    let length = if sizes.default_sample_info_size == 0 {
        sizes
            .sample_info_size
            .iter()
            .try_fold(0usize, |sum, &n| sum.checked_add(usize::from(n)))?
    } else {
        (sizes.sample_count as usize).checked_mul(usize::from(sizes.default_sample_info_size))?
    };
    let records = moof.get(offset..)?.get(..length)?;
    // Only accept records stored inside one box of this track.
    // Never interpret box headers or adjacent tracks as IVs.
    let mut boxes = track_box(moof, track_index)?;
    loop {
        let (_, body) = next(&mut boxes)?;
        let start = body.as_ptr() as usize - moof.as_ptr() as usize;
        if offset >= start && offset + length <= start + body.len() {
            break;
        }
    }
    Some(records)
}

// mp4-atom skips unknown boxes on re-encode. Keep such fragments intact
// (including fragment-local PSSH) instead of silently losing metadata.
pub(super) fn editable(mut moof: &[u8]) -> Option<()> {
    while !moof.is_empty() {
        let (tag, mut body) = next(&mut moof)?;
        match &tag {
            b"mfhd" | b"free" => (),
            b"traf" => {
                while !body.is_empty() {
                    let (tag, _) = next(&mut body)?;
                    if !matches!(
                        &tag,
                        b"tfhd"
                            | b"tfdt"
                            | b"trun"
                            | b"sgpd"
                            | b"sbgp"
                            | b"saiz"
                            | b"saio"
                            | b"free"
                            | b"senc"
                    ) {
                        return None;
                    }
                }
            }
            _ => return None,
        }
    }
    Some(())
}

// The first IV follows the full box header and sample count. Use the
// encoded layout because box order and offset widths can change on write.
pub(super) fn first_offset(moof: &[u8]) -> Option<u64> {
    records_offset(moof, encryption_box(moof, 0)?)
}

fn encryption_box(moof: &[u8], index: usize) -> Option<&[u8]> {
    child(track_box(moof, index)?, b"senc")
}

fn track_box(moof: &[u8], mut index: usize) -> Option<&[u8]> {
    let mut boxes = child(moof, b"moof")?;
    while !boxes.is_empty() {
        let (tag, body) = next(&mut boxes)?;
        if &tag == b"traf" {
            if index == 0 {
                return Some(body);
            }
            index -= 1;
        }
    }
    None
}

fn records_offset(moof: &[u8], raw: &[u8]) -> Option<u64> {
    let records = raw.get(8..)?;
    Some((records.as_ptr() as usize - moof.as_ptr() as usize) as u64)
}

impl Protection {
    // Before rewriting a validated fragment, give auxiliary-only records
    // a stable home. The original storage may be discarded by the encoder.
    pub(super) fn prepare_edit(&self, traf: &mut Traf, moof: &[u8], index: usize) -> Option<()> {
        if traf.senc.is_some() {
            return Some(());
        }
        let sizes = traf.saiz.first()?;
        let records = auxiliary_records(traf, moof, index)?;
        // A single senc flag applies to every record. Mixed layouts cannot
        // be moved byte-for-byte into one sample encryption box.
        let mut layouts = self
            .iv_sizes(traf, sizes.sample_count)?
            .enumerate()
            .map(|(i, width)| {
                let size = match sizes.default_sample_info_size {
                    0 => *sizes.sample_info_size.get(i)?,
                    n => n,
                };
                Some(usize::from(size) > width)
            });
        let use_subsamples = layouts.next()??;
        if layouts.any(|layout| layout != Some(use_subsamples)) {
            return None;
        }
        let mut data = sizes.sample_count.to_be_bytes().to_vec();
        data.extend_from_slice(records);
        traf.senc = Some(mp4_atom::Senc {
            use_subsamples,
            data,
            ..Default::default()
        });
        Some(())
    }

    // Consume one IV and return the clear/encrypted byte-count pairs.
    fn read_record<'a>(input: &mut &'a [u8], width: usize, subsamples: bool) -> Option<&'a [u8]> {
        *input = input.get(width..)?;
        if !subsamples {
            return Some(&[]);
        }
        let count = usize::from(u16::decode(input).ok()?);
        let (pairs, rest) = input.split_at_checked(count * 6)?;
        *input = rest;
        Some(pairs)
    }

    pub(super) fn retain_samples(&self, traf: &mut Traf, skip: usize, count: usize) -> Option<()> {
        let senc = traf.senc.as_ref()?;
        let mut input = senc.data.as_slice();
        let total = u32::decode(&mut input).ok()?;
        let mut widths = self.iv_sizes(traf, total)?;
        let total = total as usize;
        let end = skip.checked_add(count.min(total.checked_sub(skip)?))?;
        let mut advance = |n: usize| {
            for _ in 0..n {
                Self::read_record(&mut input, widths.next()?, senc.use_subsamples)?;
            }
            Some(senc.data.len() - input.len())
        };
        let records = advance(skip)?..advance(end - skip)?;
        let retained = u32::try_from(end - skip).ok()?;
        let mut data = retained.to_be_bytes().to_vec();
        data.extend_from_slice(senc.data.get(records)?);
        traf.senc.as_mut()?.data = data;
        if let Some(sizes) = traf.saiz.first_mut() {
            if sizes.default_sample_info_size == 0 {
                sizes.sample_info_size = sizes.sample_info_size.get(skip..end)?.to_vec();
            }
            sizes.sample_count = retained;
        }
        // Keep the description table and its indices. Intersect each mapping
        // run with the retained sample interval, including ungrouped samples.
        for group in &mut traf.sbgp {
            if group.grouping_type != FourCC::new(b"seig") {
                return None;
            }
            let mut start = 0u64;
            group.entries.retain_mut(|run| {
                let stop = start + u64::from(run.sample_count);
                run.sample_count =
                    stop.min(end as u64).saturating_sub(start.max(skip as u64)) as u32;
                start = stop;
                run.sample_count != 0
            });
            if start > total as u64 {
                return None;
            }
        }
        Some(())
    }
}
