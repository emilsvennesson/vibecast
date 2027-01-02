//! Video sample entry handling and DASH codec strings.
use mp4_atom::Codec;

pub(super) fn supports_hevc(c: &mp4_atom::Hvcc, profiles: u32) -> bool {
    if profiles == 0 {
        return true;
    }
    if c.general_profile_space != 0 || c.chroma_format_idc != 1 {
        return false;
    }
    let compatible = u32::from_be_bytes(c.general_profile_compatibility_flags).reverse_bits()
        | (1 << c.general_profile_idc);
    let allowed = compatible & profiles;
    let depth = c.bit_depth_luma_minus8.max(c.bit_depth_chroma_minus8);
    (allowed & (1 << 1) != 0 && depth == 0) || (allowed & (1 << 2) != 0 && depth <= 2)
}

// ISO/IEC 14496-15 Annex E numbers compatibility flags from the most
// significant bit and omits trailing zero constraint bytes.
fn hevc_codec(tag: &str, c: &mp4_atom::Hvcc) -> Option<String> {
    let space = ["", "A", "B", "C"].get(usize::from(c.general_profile_space))?;
    let profile = c.general_profile_idc;
    let flags = u32::from_be_bytes(c.general_profile_compatibility_flags).reverse_bits();
    let tier = if c.general_tier_flag { 'H' } else { 'L' };
    let level = c.general_level_idc;
    let mut name = format!("{tag}.{space}{profile}.{flags:X}.{tier}{level}");
    let mut constraints = &c.general_constraint_indicator_flags[..];
    while let Some(rest) = constraints.strip_suffix(&[0]) {
        constraints = rest;
    }
    for byte in constraints {
        name.push_str(&format!(".{byte:02X}"));
    }
    Some(name)
}

fn avc_codec(tag: &str, c: &mp4_atom::Avcc) -> String {
    format!(
        "{tag}.{:02x}{:02x}{:02x}",
        c.avc_profile_indication, c.profile_compatibility, c.avc_level_indication
    )
}

// AV1 ISOBMFF section 5. The optional fields form one indivisible group.
// Use nclx when present and keep the original sequence header in av1C.
fn av1_codec(entry: &mp4_atom::Av01) -> Option<String> {
    let c = &entry.av1c;
    let profile = c.seq_profile;
    let level = c.seq_level_idx_0;
    if profile > 2 || (level > 23 && level != 31) || (level < 8 && c.seq_tier_0) {
        return None;
    }
    let tier = if c.seq_tier_0 { 'H' } else { 'M' };
    let depth = match (c.high_bitdepth, c.twelve_bit) {
        (false, false) => 8,
        (true, false) => 10,
        (true, true) if profile == 2 => 12,
        _ => return None,
    };
    let mut name = format!("av01.{profile}.{level:02}{tier}.{depth:02}");
    for colr in &entry.colr {
        if let mp4_atom::Colr::Nclx {
            colour_primaries: p,
            transfer_characteristics: t,
            matrix_coefficients: m,
            full_range_flag: full,
        } = colr
        {
            if *p > 99 || *t > 99 || *m > 99 {
                return None;
            }
            let mono = u8::from(c.monochrome);
            let x = u8::from(c.chroma_subsampling_x);
            let y = u8::from(c.chroma_subsampling_y);
            let position = if x == 1 && y == 1 {
                c.chroma_sample_position
            } else {
                0
            };
            let range = u8::from(*full);
            name.push_str(&format!(
                ".{mono}.{x}{y}{position}.{p:02}.{t:02}.{m:02}.{range}"
            ));
            break;
        }
    }
    Some(name)
}

pub(super) fn codec_string(entry: &Codec) -> Option<String> {
    let vp_codec = |name: &str, config: &mp4_atom::VpcC| {
        format!(
            "{name}.{:02}.{:02}.{:02}",
            config.profile, config.level, config.bit_depth
        )
    };
    Some(match entry {
        Codec::Vp08(v) => vp_codec("vp08", &v.vpcc),
        Codec::Vp09(v) => vp_codec("vp09", &v.vpcc),
        Codec::Avc1(v) => avc_codec("avc1", &v.avcc),
        Codec::Avc3(v) => avc_codec("avc3", &v.avcc),
        Codec::Hvc1(v) if v.lhvc.is_none() => hevc_codec("hvc1", &v.hvcc)?,
        Codec::Hev1(v) if v.lhvc.is_none() => hevc_codec("hev1", &v.hvcc)?,
        Codec::Av01(v) => av1_codec(v)?,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hevc_compatibility_cannot_override_depth_or_chroma_limits() {
        let mut config = mp4_atom::Hvcc {
            general_profile_idc: 1,
            general_profile_compatibility_flags: [0x60, 0, 0, 0],
            chroma_format_idc: 1,
            ..Default::default()
        };
        assert!(supports_hevc(&config, 1 << 1));
        assert!(supports_hevc(&config, 1 << 2));
        config.bit_depth_chroma_minus8 = 2;
        assert!(!supports_hevc(&config, 1 << 1));
        assert!(supports_hevc(&config, 1 << 2));
        config.bit_depth_luma_minus8 = 4;
        assert!(!supports_hevc(&config, 1 << 2));
        config.bit_depth_luma_minus8 = 2;
        config.chroma_format_idc = 3;
        assert!(!supports_hevc(&config, 1 << 2));
    }
}
