//! CENC metadata for one encoded sample. Keys belong to the player's CDM.
use super::{next, Protection};
use mp4_atom::{
    Any, AnySampleGroupEntry, Encode, FourCC, Saio, Saiz, Sbgp, SbgpEntry, Senc, Sgpd, SgpdEntry,
    Traf,
};

pub struct CencSample {
    pub key_id: [u8; 16],
    pub iv: Vec<u8>,
    /// Clear and encrypted byte counts in sample order. Empty means full sample.
    pub subsamples: Vec<(u16, u32)>,
}

impl Protection {
    pub(crate) fn identity(&self) -> ([u8; 16], usize) {
        (*self.kid.as_bytes(), self.iv_size)
    }
}

fn atom(kind: &[u8; 4], bytes: Vec<u8>, output: &mut Vec<u8>) -> Option<()> {
    Any::Unknown(kind.into(), bytes).encode(output).ok()
}

// mp4-atom cannot encode Codec::Unknown. Rebuild only the ancestors of
// the single sample entry in our generated initialization, preserving siblings.
fn protect(input: &[u8], path: &[[u8; 4]], info: &[u8]) -> Option<Vec<u8>> {
    let mut input = input;
    let mut output = Vec::new();
    let mut found = false;
    while !input.is_empty() {
        let before = input;
        let (tag, body) = next(&mut input)?;
        if let Some((parent, rest)) = path.split_first() {
            if &tag != parent {
                output.extend_from_slice(&before[..before.len() - input.len()]);
                continue;
            }
            let prefix = if &tag == b"stsd" { 8 } else { 0 };
            let mut rebuilt = body.get(..prefix)?.to_vec();
            rebuilt.extend(protect(body.get(prefix..)?, rest, info)?);
            atom(parent, rebuilt, &mut output)?;
        } else {
            let protected = match &tag {
                b"vp09" => b"encv",
                b"Opus" => b"enca",
                _ => return None,
            };
            let mut sinf = Vec::new();
            atom(b"frma", tag.to_vec(), &mut sinf)?;
            sinf.extend_from_slice(info);
            let mut entry = body.to_vec();
            atom(b"sinf", sinf, &mut entry)?;
            atom(protected, entry, &mut output)?;
        }
        if found {
            return None;
        }
        found = true;
    }
    found.then_some(output)
}

impl CencSample {
    pub(crate) fn initialization(
        init: &[u8],
        key_id: &[u8; 16],
        iv_size: usize,
    ) -> Option<Vec<u8>> {
        let mut info = Vec::new();
        atom(b"schm", b"\0\0\0\0cenc\0\x01\0\0".to_vec(), &mut info)?;
        let mut tenc = vec![0, 0, 0, 0, 0, 0, 1, u8::try_from(iv_size).ok()?];
        tenc.extend_from_slice(key_id);
        let mut schi = Vec::new();
        atom(b"tenc", tenc, &mut schi)?;
        atom(b"schi", schi, &mut info)?;
        protect(
            init,
            &[*b"moov", *b"trak", *b"mdia", *b"minf", *b"stbl", *b"stsd"],
            &info,
        )
    }

    // Each chunk is a one-sample fragment. A delta frame cannot start a
    // period, so override tenc only for this fragment and keep the decoder.
    fn override_defaults(&self, traf: &mut Traf) {
        let grouping_type = FourCC::new(b"seig");
        let mut description = vec![0, 0, 1, self.iv.len() as u8];
        description.extend_from_slice(&self.key_id);
        traf.sgpd.push(Sgpd {
            grouping_type,
            default_length: Some(20),
            default_group_description_index: None,
            static_group_description: false,
            static_mapping: false,
            essential: false,
            entries: vec![SgpdEntry {
                description_length: Some(20),
                entry: AnySampleGroupEntry::UnknownGroupingType(grouping_type, description),
            }],
        });
        traf.sbgp.push(Sbgp {
            grouping_type,
            grouping_type_parameter: None,
            entries: vec![SbgpEntry {
                sample_count: 1,
                group_description_index: 0x10001,
            }],
        });
    }

    pub(crate) fn attach(
        &self,
        traf: &mut Traf,
        size: usize,
        defaults: ([u8; 16], usize),
    ) -> Option<()> {
        if (self.key_id, self.iv.len()) != defaults {
            self.override_defaults(traf);
        }
        Self::attach_records(traf, std::iter::once((self, size)))
    }

    pub(crate) fn attach_records<'a>(
        traf: &mut Traf,
        records: impl ExactSizeIterator<Item = (&'a Self, usize)>,
    ) -> Option<()> {
        let sample_count = u32::try_from(records.len()).ok()?;
        let mut data = sample_count.to_be_bytes().to_vec();
        let mut sizes = Vec::with_capacity(records.len());
        let mut layout = None;
        for (sample, size) in records {
            let start = data.len();
            let current = !sample.subsamples.is_empty();
            if layout
                .replace(current)
                .is_some_and(|previous| previous != current)
            {
                return None;
            }
            sample.write_record(&mut data, size)?;
            sizes.push(u8::try_from(data.len() - start).ok()?);
        }
        let use_subsamples = layout?;
        let uniform = sizes.iter().all(|&n| n == sizes[0]);
        traf.saiz.push(Saiz {
            default_sample_info_size: if uniform { sizes[0] } else { 0 },
            sample_count,
            sample_info_size: if uniform { Vec::new() } else { sizes },
            ..Default::default()
        });
        // encode_fragment fills in both offsets after sizing the movie fragment.
        traf.saio.push(Saio {
            offsets: vec![0],
            ..Default::default()
        });
        traf.senc = Some(Senc {
            use_subsamples,
            data,
            ..Default::default()
        });
        Some(())
    }

    fn write_record(&self, data: &mut Vec<u8>, size: usize) -> Option<()> {
        if !matches!(self.iv.len(), 8 | 16) || self.subsamples.len() > 40 {
            return None;
        }
        data.extend_from_slice(&self.iv);
        if !self.subsamples.is_empty() {
            data.extend_from_slice(&(self.subsamples.len() as u16).to_be_bytes());
            let mut remaining = size;
            for &(clear, encrypted) in &self.subsamples {
                remaining = remaining
                    .checked_sub(clear.into())?
                    .checked_sub(encrypted as usize)?;
                data.extend_from_slice(&clear.to_be_bytes());
                data.extend_from_slice(&encrypted.to_be_bytes());
            }
            if remaining != 0 {
                return None;
            }
        }
        Some(())
    }
}
