//! WebM encryption v1.1. Preserve ciphertext and translate only the framing.
use super::child;
use crate::CencSample;

type Kid = [u8; 16];

fn only(mut input: &[u8], tag: u32) -> Option<&[u8]> {
    let (id, value) = child(&mut input)?;
    (id == tag && input.is_empty()).then_some(value)
}

fn number(bytes: &[u8]) -> Option<u64> {
    (1..=8)
        .contains(&bytes.len())
        .then(|| bytes.iter().fold(0, |n, &b| (n << 8) | u64::from(b)))
}

// Accept a single frame-scoped AES-CTR encoding. Other scopes can also
// transform CodecPrivate or another encoding, which we cannot remux.
fn encoding(input: &[u8]) -> Option<Kid> {
    let mut entry = only(input, 0x6240)?;
    let mut encryption = None;
    let mut encrypted = false;
    while !entry.is_empty() {
        let (tag, body) = child(&mut entry)?;
        match tag {
            0x5031 if number(body)? == 0 => (),
            0x5032 if number(body)? == 1 => (),
            0x5033 if number(body)? == 1 => encrypted = true,
            0x5035 if encryption.is_none() => encryption = Some(body),
            _ => return None,
        }
    }
    let mut fields = encryption?;
    let (mut aes, mut ctr, mut kid) = (false, false, None);
    while !fields.is_empty() {
        let (tag, body) = child(&mut fields)?;
        match tag {
            0x47e1 if number(body)? == 5 => aes = true,
            0x47e2 if kid.is_none() => kid = Some(body.try_into().ok()?),
            0x47e7 if number(only(body, 0x47e8)?)? == 1 => ctr = true,
            _ => return None,
        }
    }
    (encrypted && aes && ctr).then_some(kid?)
}

// Keep encounter order for encrypted events. Track numbers, not the
// order of demuxed packets, identify which samples use each key.
pub(super) fn key_ids(mut tracks: &[u8]) -> Option<Vec<(u32, Kid)>> {
    let mut keys = Vec::new();
    while !tracks.is_empty() {
        let (id, mut track) = child(&mut tracks)?;
        if id != 0xae {
            continue;
        }
        let mut key = None;
        let mut track_id = None;
        while !track.is_empty() {
            let (field, body) = child(&mut track)?;
            match field {
                0xd7 if track_id.is_none() => track_id = Some(u32::try_from(number(body)?).ok()?),
                0x6d80 if key.is_none() => key = Some(encoding(body)?),
                0xd7 | 0x6d80 => return None,
                _ => (),
            }
        }
        if let Some(key) = key {
            let id = track_id?;
            if keys.len() >= 2 || keys.iter().any(|&(n, _)| n == id) {
                return None;
            }
            keys.push((id, key));
        }
    }
    Some(keys)
}

// Partitioned VP9 exposes the uncompressed header needed to identify
// sync samples. A whole-sample encrypted packet cannot supply that header.
pub(super) fn packet(key_id: Kid, bytes: &[u8]) -> Option<(CencSample, &[u8])> {
    let [3, rest @ ..] = bytes else { return None };
    let (iv, rest) = rest.split_at_checked(8)?;
    let (&count, rest) = rest.split_first()?;
    let (offsets, data) = rest.split_at_checked(usize::from(count) * 4)?;
    let mut subsamples = Vec::new();
    let mut start = 0;
    for (i, end) in offsets
        .chunks_exact(4)
        .map(|b| u32::from_be_bytes(b.try_into().unwrap()) as usize)
        .chain(std::iter::once(data.len()))
        .enumerate()
    {
        let size = end.checked_sub(start)?;
        if i % 2 == 0 {
            subsamples.push((u16::try_from(size).ok()?, 0));
        } else {
            subsamples.last_mut()?.1 = u32::try_from(size).ok()?;
        }
        start = end;
    }
    if subsamples.first()?.0 == 0 || count == 0 {
        return None;
    }
    Some((
        CencSample {
            key_id,
            iv: iv.to_vec(),
            subsamples,
        },
        data,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partitions_alternate_clear_and_encrypted_bytes_and_require_a_visible_header() {
        let block = |offsets: &[u32]| {
            let mut bytes = vec![3, 1, 2, 3, 4, 5, 6, 7, 8, offsets.len() as u8];
            for offset in offsets {
                bytes.extend_from_slice(&offset.to_be_bytes());
            }
            bytes.extend_from_slice(&[0x82; 12]);
            bytes
        };
        let bytes = block(&[2, 5, 8, 10]);
        let (sample, data) = packet([7; 16], &bytes).unwrap();
        assert_eq!(sample.iv, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(sample.subsamples, [(2, 3), (3, 2), (2, 0)]);
        assert_eq!(data, [0x82; 12]);
        for offsets in [&[][..], &[0], &[2, 1], &[13], &[1, 12, 17]] {
            assert!(packet([7; 16], &block(offsets)).is_none());
        }
        for len in 0..10 + 4 * 4 {
            assert!(packet([7; 16], &bytes[..len]).is_none());
        }
    }

    #[test]
    fn malformed_or_unsupported_encodings_are_not_clear_tracks() {
        let mut entry = vec![
            0x62, 0x40, 0xad, 0x50, 0x31, 0x81, 0, 0x50, 0x32, 0x81, 1, 0x50, 0x33, 0x81, 1, 0x50,
            0x35, 0x9e, 0x47, 0xe1, 0x81, 5, 0x47, 0xe2, 0x90,
        ];
        entry.extend_from_slice(&[9; 16]);
        entry.extend_from_slice(&[0x47, 0xe7, 0x84, 0x47, 0xe8, 0x81, 1]);
        assert_eq!(encoding(&entry), Some([9; 16]));
        for index in [6, 10, 14, 21, 24, 47] {
            let mut invalid = entry.clone();
            invalid[index] += 1;
            assert!(encoding(&invalid).is_none());
        }
    }
}
