//! Web Crypto operations on script-supplied raw keys. MediaKeys and CDM
//! sessions have no representation in this module.
use aws_lc_rs::cipher::{
    EncryptingKey, EncryptionContext, UnboundCipherKey, AES_128, AES_192, AES_256,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rquickjs::{Ctx, Function};
use zeroize::Zeroizing;

pub(super) fn install(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    ctx.globals()
        .set("__importCtr", Function::new(ctx.clone(), import)?)?;
    ctx.eval::<(), _>(include_str!("crypto.js"))
}

fn import(ctx: Ctx<'_>, raw: Vec<u8>) -> rquickjs::Result<Option<Function<'_>>> {
    let raw = Zeroizing::new(raw);
    let algorithm = match raw.len() {
        16 => &AES_128,
        24 => &AES_192,
        32 => &AES_256,
        _ => return Ok(None),
    };
    let Ok(key) = UnboundCipherKey::new(algorithm, &raw).and_then(EncryptingKey::ctr) else {
        return Ok(None);
    };
    Function::new(ctx, move |iv: Vec<u8>, bits: u8, data: String| {
        let counter = u128::from_be_bytes(iv.try_into().ok()?);
        let mut bytes = STANDARD.decode(data).ok()?;
        apply(&key, counter, bits, &mut bytes)?;
        Some(STANDARD.encode(bytes))
    })
    .map(Some)
}

// AWS-LC increments the full 128-bit counter. Web Crypto increments just
// the rightmost bits. At most one wrap is allowed within a message.
fn apply(key: &EncryptingKey, counter: u128, bits: u8, bytes: &mut [u8]) -> Option<()> {
    if !(1..=128).contains(&bits) {
        return None;
    }
    let mask = u128::MAX >> (128 - bits);
    let blocks = bytes.len().div_ceil(16);
    if blocks.saturating_sub(1) as u128 > mask {
        return None;
    }
    let remaining = mask - (counter & mask);
    let split = if remaining < blocks.saturating_sub(1) as u128 {
        (remaining as usize + 1) * 16
    } else {
        bytes.len()
    };
    let (first, rest) = bytes.split_at_mut(split);
    for (iv, part) in [(counter, first), (counter & !mask, rest)] {
        if !part.is_empty() {
            let context = EncryptionContext::Iv128(iv.to_be_bytes().into());
            key.less_safe_encrypt(part, context).ok()?;
        }
    }
    Some(())
}
