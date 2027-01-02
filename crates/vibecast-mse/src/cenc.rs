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
    scheme: Scheme,
    kid: Uuid,
    headers: Vec<(Uuid, Range<usize>)>,
    iv_size: usize,
    track_groups: Vec<u8>,
    clear_index: Option<u32>,
    default_index: u32,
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

#[derive(Clone, Copy)]
enum Scheme {
    Cenc,
    Cbcs,
}

impl Scheme {
    fn code(self) -> &'static str {
        match self {
            Self::Cenc => "cenc",
            Self::Cbcs => "cbcs",
        }
    }

    // tenc and seig share the protection fields after the full box header.
    // Zero per-sample IV bytes means the decoder uses the constant IV in
    // the description. Preserve both that IV and the crypt/skip pattern.
    fn iv_size(self, fields: &[u8]) -> Option<u8> {
        let [0, pattern, 1, width, ..] = fields else {
            return None;
        };
        let extension = fields.get(20..)?;
        // The high nibble counts encrypted blocks. A skip-only pattern
        // cannot describe a protected sample.
        if *pattern != 0 && pattern >> 4 == 0 {
            return None;
        }
        match (self, pattern, width, extension) {
            (Self::Cenc, 0, 8 | 16, []) => Some(*width),
            (Self::Cbcs, _, 16, []) => Some(16),
            (Self::Cbcs, _, 0, [16, iv @ ..]) if iv.len() == 16 => Some(0),
            _ => None,
        }
    }
}

// ISO BMFF 8.9. Sample groups may override both the KID and the IV size.
fn encryption_groups(scheme: Scheme, groups: &[mp4_atom::Sgpd]) -> Option<Vec<u8>> {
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
        widths.push(scheme.iv_size(data)?);
    }
    Some(widths)
}

impl Protection {
    pub fn write(&self, xml: &mut Writer<Vec<u8>>, init: &[u8]) -> std::io::Result<()> {
        xml.create_element("ContentProtection")
            .with_attribute(("schemeIdUri", "urn:mpeg:dash:mp4protection:2011"))
            .with_attribute(("value", self.scheme.code()))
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
        let tenc = child(child(info, b"schi")?, b"tenc")?;
        scheme.get(..12)?;
        let scheme = match (scheme.get(4..8)?, tenc.get(..4)?) {
            (b"cenc", [0, 0, 0, 0]) => Scheme::Cenc,
            (b"cbcs", [1, 0, 0, 0]) => Scheme::Cbcs,
            _ => return None,
        };
        let iv_size = usize::from(scheme.iv_size(&tenc[4..])?);
        let kid = Uuid::from_slice(tenc.get(8..24)?).ok()?;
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
                clear_index: None,
                default_index: 1,
                headers: headers(init)?,
                scheme,
                iv_size,
                track_groups: encryption_groups(scheme, groups)?,
            },
            codec,
        ))
    }

    // Keep mappings run-length encoded. An untrusted sample count must
    // never turn into an allocation of that many IV sizes.
    fn iv_sizes(&self, traf: &Traf, count: u32) -> Option<impl Iterator<Item = usize>> {
        let local = encryption_groups(self.scheme, &traf.sgpd)?;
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

    pub(super) fn set_descriptions(
        &mut self,
        encrypted: u32,
        count: u32,
        default: u32,
    ) -> Option<()> {
        if !(1..=count).contains(&default) {
            return None;
        }
        self.default_index = default;
        self.clear_index = (count == 2).then_some(3 - encrypted);
        Some(())
    }

    fn is_clear(&self, traf: &Traf) -> Option<bool> {
        let index = traf
            .tfhd
            .sample_description_index
            .unwrap_or(self.default_index);
        if index == 0 || index > 1 + u32::from(self.clear_index.is_some()) {
            return None;
        }
        Some(self.clear_index == Some(index))
    }

    // A CBCS track with one constant IV can encrypt entire samples without
    // any auxiliary bytes. Never infer that layout for a group override.
    fn uses_track_iv_only(&self, traf: &Traf) -> bool {
        self.iv_size == 0
            && traf.senc.is_none()
            && traf.saiz.is_empty()
            && traf.saio.is_empty()
            && traf.sgpd.is_empty()
            && traf
                .sbgp
                .iter()
                .all(|g| g.grouping_type == FourCC::new(b"roll"))
            && traf.subs.is_empty()
    }

    pub fn validate(
        &self,
        traf: &Traf,
        moof: &[u8],
        track_index: usize,
        default_size: u32,
    ) -> Option<()> {
        if self.is_clear(traf)? {
            return (traf.senc.is_none()
                && traf.saiz.is_empty()
                && traf.saio.is_empty()
                && !traf
                    .sgpd
                    .iter()
                    .any(|g| g.grouping_type == FourCC::new(b"seig"))
                && !traf
                    .sbgp
                    .iter()
                    .any(|g| g.grouping_type == FourCC::new(b"seig")))
            .then_some(());
        }
        if self.uses_track_iv_only(traf) {
            return Some(());
        }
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
            <[u8; 4]>::from(a.aux_info_type) != self.scheme.code().as_bytes()
                || a.aux_info_type_parameter != 0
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
        if self.is_clear(traf)? || traf.senc.is_some() || self.uses_track_iv_only(traf) {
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
        if self.is_clear(traf)? || self.uses_track_iv_only(traf) {
            let total = traf.trun.iter().map(|run| run.samples.len()).sum::<usize>();
            let end = skip.checked_add(count.min(total.checked_sub(skip)?))?;
            return Self::retain_groups(traf, skip, end, total);
        }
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
        Self::retain_groups(traf, skip, end, total)
    }

    fn retain_groups(traf: &mut Traf, skip: usize, end: usize, total: usize) -> Option<()> {
        // Keep the description table and its indices. Intersect each mapping
        // run with the retained sample interval, including ungrouped samples.
        for group in &mut traf.sbgp {
            if !matches!(&<[u8; 4]>::from(group.grouping_type), b"seig" | b"roll") {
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

#[cfg(test)]
mod tests {
    use super::Scheme;

    #[test]
    fn protection_fields_distinguish_constant_and_per_sample_ivs() {
        let mut fields = vec![0, 0x19, 1, 0];
        fields.extend([1; 16]); // key ID
        fields.push(16);
        fields.extend([2; 16]); // track IV
        assert_eq!(Scheme::Cbcs.iv_size(&fields), Some(0));
        assert_eq!(Scheme::Cenc.iv_size(&fields), None);
        for len in 0..fields.len() {
            assert_eq!(Scheme::Cbcs.iv_size(&fields[..len]), None);
        }
        for (index, value) in [(0, 1), (1, 9), (2, 0), (3, 16), (20, 8)] {
            let mut invalid = fields.clone();
            invalid[index] = value;
            assert_eq!(Scheme::Cbcs.iv_size(&invalid), None);
        }
        fields.truncate(20);
        fields[3] = 16;
        assert_eq!(Scheme::Cbcs.iv_size(&fields), Some(16));
        assert_eq!(Scheme::Cenc.iv_size(&fields), None);
        fields[1] = 0;
        fields[3] = 8;
        assert_eq!(Scheme::Cenc.iv_size(&fields), Some(8));
        assert_eq!(Scheme::Cbcs.iv_size(&fields), None);
    }
}
