//! Realm-scoped natives: the agent's realm tree, cross-realm adoption
//! bookkeeping and media queries against the realm's viewport.
use super::{HandleList, native, set_adopted_pending};
use mozjs::rooted;

native!(parent_realm, false, realm, |ctx| Ok(ctx
    .agent
    .entry(ctx.realm)?
    .parent
    .map(|parent| parent as i32)));
native!(take_adopted, false, realm, |ctx| {
    set_adopted_pending(false);
    Ok(HandleList(ctx.agent.take_adopted()))
});
// `sweepGroups()`: the wrapper sweep's candidates, flat `count, handle…`
// per kept detached subtree (Agent::sweep_groups).
native!(sweep_groups, false, realm, |ctx| Ok(HandleList(
    ctx.agent.sweep_groups(ctx.document)
)));
// `releaseHandle(handle)`: the handle's wrapper was collected.
native!(release_handle, false, realm, |ctx| {
    let handle = ctx.int(0)?;
    ctx.agent.release_handle(handle as u32);
    Ok(())
});
// `releaseHandles(handles)`: batch release of collected handles in one FFI call.
pub(super) unsafe extern "C" fn release_handles(
    raw: *mut mozjs::context::RawJSContext,
    argc: u32,
    vp: *mut mozjs::jsapi::Value,
) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        let Some(raw) = std::ptr::NonNull::new(raw) else {
            return false;
        };
        let mut cx = mozjs::context::JSContext::from_ptr(raw);
        let args = mozjs::jsapi::CallArgs::from_vp(vp, argc);
        let value = args.get(0).get();
        if !value.is_object() {
            args.rval().set(mozjs::jsval::UndefinedValue());
            return true;
        }
        mozjs::rooted!(&in(&mut cx) let array = value.to_object());
        let mut len = 0u32;
        if !mozjs::jsapi::JS::GetArrayLength(raw.as_ptr(), array.handle().into(), &mut len) {
            return false;
        }
        let mut handles = Vec::with_capacity(len as usize);
        mozjs::rooted!(&in(&mut cx) let mut elem = mozjs::jsval::UndefinedValue());
        for i in 0..len {
            if !mozjs::jsapi::JS_GetElement(
                raw.as_ptr(),
                array.handle().into(),
                i,
                elem.handle_mut().into(),
            ) {
                return false;
            }
            if elem.get().is_int32() {
                handles.push(elem.get().to_int32() as u32);
            }
        }
        let _ = crate::script::host::with_agent(|agent| {
            for handle in handles {
                agent.release_handle(handle);
            }
            Ok(())
        });
        args.rval().set(mozjs::jsval::UndefinedValue());
        true
    }))
    .unwrap_or_else(crate::script::host::native_panicked)
}
// `takeDiscarded()`: handles of nodes of discarded documents; the kernel
// drops their wrappers.
native!(take_discarded, false, realm, |ctx| Ok(HandleList(
    ctx.agent.take_discarded()
)));
// `frameLoadQueued(delta)`: counts iframe load events queued in the calling
// realm (+1) and run or dropped (-1); while any is queued the realm's
// document does not fire its own load.
native!(frame_load_queued, false, realm, |ctx| {
    let delta = ctx.int(0)?;
    let entry = ctx.agent.entry_mut(ctx.realm)?;
    entry.frame_loads = entry.frame_loads.saturating_add_signed(delta as isize);
    Ok(())
});
// `workerClosed()`: the calling worker realm closed; it is discarded once
// its code returned (browsing_context::discard_closed_workers).
native!(worker_closed, false, realm, |ctx| {
    if ctx.agent.entry(ctx.realm)?.worker {
        crate::script::browsing_context::worker_closed(ctx.realm);
    }
    Ok(())
});
// `isWorker()`: the calling realm is a dedicated worker's global scope.
native!(is_worker, false, realm, |ctx| Ok(ctx
    .agent
    .entry(ctx.realm)?
    .worker));
native!(match_media, false, realm, |ctx| {
    let query = ctx.string(0)?;
    let device = ctx.agent.entry(ctx.realm)?.view.borrow().inputs.device();
    Ok(aero_style::media_matches(&query, &device))
});

/// `frameRealm(iframe)`: the realm index of the iframe's current document, or
/// null when it has no browsing context. It needs no document, so it also
/// answers for iframes of discarded documents (from their discarded realm).
pub(super) unsafe extern "C" fn frame_realm(
    _raw: *mut mozjs::context::RawJSContext,
    argc: u32,
    vp: *mut mozjs::jsapi::Value,
) -> bool {
    unsafe {
        let args = mozjs::jsapi::CallArgs::from_vp(vp, argc);
        let value = args.get(0).get();
        let realm = value
            .is_int32()
            .then(|| u32::try_from(value.to_int32()).ok())
            .flatten()
            .and_then(|handle| {
                super::with_agent(|agent| {
                    let node = agent.node(handle)?;
                    Ok(agent.frames.get(&node).map(|frame| frame.realm as i32))
                })
                .ok()
                .flatten()
            });
        args.rval().set(match realm {
            Some(realm) => mozjs::jsval::Int32Value(realm),
            None => mozjs::jsval::NullValue(),
        });
        true
    }
}
// `frameElement()`: the iframe whose browsing context shows the calling
// realm's document, or null.
native!(frame_element, false, realm, |ctx| Ok(ctx
    .agent
    .entry(ctx.realm)?
    .frame));
// `frameList()`: the iframes of the calling realm's document that have a
// browsing context, in tree order.
native!(frame_list, false, realm, |ctx| {
    let document = &*ctx.document;
    let mut frames: Vec<_> = ctx
        .agent
        .frames
        .keys()
        .copied()
        .filter(|node| document.get(*node).is_some())
        .collect();
    if frames.len() > 1 {
        let order: std::collections::HashMap<_, _> = document
            .shadow_including_preorder(document.root)
            .into_iter()
            .enumerate()
            .map(|(index, node)| (node, index))
            .collect();
        frames.sort_by_key(|node| order.get(node).copied().unwrap_or(usize::MAX));
    }
    Ok(frames)
});
