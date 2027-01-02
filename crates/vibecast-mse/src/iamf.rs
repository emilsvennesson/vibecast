//! AOM IAMF §6.2.4 and §6.4. Keep the sample entry and temporal units
//! opaque to the packager. Only read the descriptors needed for DASH.
use mp4_atom::{Audio, Decode, FourCC, Header};

// IAMF uses unsigned LEB128 with at most eight bytes and a 32-bit value.
fn leb(input: &mut &[u8]) -> Option<u32> {
    let before = input.len();
    let value = prost::encoding::decode_varint(input).ok()?;
    (before - input.len() <= 8).then_some(())?;
    u32::try_from(value).ok()
}

fn block<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let size = leb(input)? as usize;
    let (body, rest) = input.split_at_checked(size)?;
    *input = rest;
    Some(body)
}

pub(super) fn codec(mut entry: &[u8]) -> Option<String> {
    Audio::decode(&mut entry).ok()?;
    let mut config = None;
    while !entry.is_empty() {
        let header = Header::decode(&mut entry).ok()?;
        let (body, rest) = entry.split_at_checked(header.size?)?;
        entry = rest;
        if header.kind == FourCC::new(b"iacb") && config.replace(body).is_some() {
            return None;
        }
    }
    let mut input = config?.strip_prefix(&[1])?;
    let mut descriptors = block(&mut input)?;
    if !input.is_empty() {
        return None;
    }
    let mut profiles = None;
    let mut codec = None;
    let mut element = false;
    let mut mix = false;
    while !descriptors.is_empty() {
        let header = u8::decode(&mut descriptors).ok()?;
        let mut body = block(&mut descriptors)?;
        if header & 1 != 0 {
            block(&mut body)?; // extension header
        }
        match header >> 3 {
            31 if profiles.is_none() => {
                let [primary, additional] = body.strip_prefix(b"iamf")? else {
                    return None;
                };
                profiles = Some((*primary, *additional));
            }
            _ if profiles.is_none() => return None,
            0 if codec.is_none() => {
                leb(&mut body)?; // codec_config_id
                let id = <[u8; 4]>::decode(&mut body).ok()?;
                leb(&mut body)?; // num_samples_per_frame
                i16::decode(&mut body).ok()?; // audio_roll_distance
                codec = Some(match &id {
                    b"Opus" if body.len() == 11 => "Opus",
                    b"fLaC" if !body.is_empty() => "fLaC",
                    b"mp4a" if !body.is_empty() => "mp4a.40.2",
                    b"ipcm" if !body.is_empty() => "ipcm",
                    _ => return None,
                });
            }
            1 if !body.is_empty() => element = true,
            2 if !body.is_empty() => mix = true,
            _ => return None,
        }
    }
    let (primary, additional) = profiles?;
    let codec = codec?;
    (element && mix).then(|| format!("iamf.{primary:03}.{additional:03}.{codec}"))
}
