//! The only QuickJS memory read used by the MSE bindings.
use rquickjs::TypedArray;

/// Snapshot the view before returning control to the receiver. This replaces
/// a full-size Base64 string in the JS heap and its Rust string and decode.
#[allow(unsafe_code)]
pub(super) fn copy(view: &TypedArray<'_, u8>) -> Option<Vec<u8>> {
    // SAFETY: the receiver owns its JS runtime on one thread. MSE accepts
    // fixed, non-shared BufferSources and no backing store is shared across
    // runtimes. The live view roots the allocation. From as_bytes through
    // to_vec we call no engine API, run no JS, and cannot detach or resize
    // the buffer. No borrowed bytes escape. A detached view yields None.
    let bytes = unsafe { view.as_bytes() }?;
    if bytes.len() > 16 * 1024 * 1024 {
        return None;
    }
    Some(bytes.to_vec())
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
                .eval("globalThis.a = Uint8Array.of(17, 0, 255, 42, 18); a.subarray(1,4)")
                .unwrap();
            let saved = copy(&view).unwrap();
            ctx.eval::<(), _>("a.fill(9)").unwrap();
            assert_eq!(copy(&view).unwrap(), [9; 3]);
            view.arraybuffer().unwrap().detach();
            assert!(copy(&view).is_none());
            assert_eq!(saved, [0, 255, 42]);
        });
    }
}
