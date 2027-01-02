//! The only QuickJS memory read used by the media bindings.
use rquickjs::TypedArray;

/// Snapshot the view before returning control to the receiver. This replaces
/// a full-size Base64 string in the JS heap and its Rust string and decode.
pub(super) fn copy(view: &TypedArray<'_, u8>) -> Option<Vec<u8>> {
    bounded(view, 16 * 1024 * 1024).ok()
}

#[allow(unsafe_code)]
pub(super) fn bounded(view: &TypedArray<'_, u8>, limit: usize) -> super::Result<Vec<u8>> {
    // SAFETY: the receiver owns its JS runtime on one thread. All JS realms
    // (including dedicated workers) run serially on it, and no backing
    // store is shared across runtimes. The live view roots the allocation. From as_bytes through
    // to_vec we call no engine API, run no JS, and cannot detach or resize
    // the buffer. No borrowed bytes escape. Detached views are rejected.
    let bytes = unsafe { view.as_bytes() }.ok_or(super::Error::Invalid)?;
    if bytes.len() > limit {
        return Err(super::Error::Limit);
    }
    Ok(bytes.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rquickjs::{Context, Runtime};

    #[test]
    fn snapshot_owns_only_the_selected_bytes_before_mutation_and_detachment() {
        let runtime = Runtime::new().unwrap();
        let context = Context::full(&runtime).unwrap();
        context.with(|ctx| {
            let view: TypedArray<u8> = ctx
                .eval("globalThis.a = Uint8Array.of(17, 0, 255, 42, 18); globalThis.v = a.subarray(1,4)")
                .unwrap();
            ctx.eval::<(), _>("Object.defineProperty(v, 'length', {value: 0})").unwrap();
            assert!(matches!(bounded(&view, 2), Err(crate::worker::Error::Limit)));
            let saved = bounded(&view, 3).unwrap();
            ctx.eval::<(), _>("a.fill(9)").unwrap();
            assert_eq!(copy(&view).unwrap(), [9; 3]);
            view.arraybuffer().unwrap().detach();
            assert!(copy(&view).is_none());
            assert_eq!(saved, [0, 255, 42]);
        });
    }
}
