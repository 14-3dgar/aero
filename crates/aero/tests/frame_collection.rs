#![cfg(feature = "script")]
//! Documents of removed frames are collected: nothing the agent keeps for
//! all its realms (the mutation observer map, the blob URL store, worker
//! realms) holds their realms. The renderer runs a full collection after
//! every source and turn (`AERO_GC_STRESS`), so what is unreachable is gone
//! when the page checks.
use aero::script::client::ScriptClient;
use std::path::Path;

#[test]
fn removed_frames_are_collected() {
    let mut client = ScriptClient::spawn_with_env(
        Path::new(env!("CARGO_BIN_EXE_aero")),
        &[("AERO_GC_STRESS", "1")],
    )
    .unwrap();
    let errors = client
        .open(
            br#"<!doctype html><body><script>
            globalThis.refs = {plain: [], observer: [], blob: [], worker: []};
            const frame = (kind, code) => {
              const element = document.body.appendChild(document.createElement('iframe'));
              const view = element.contentWindow;
              refs[kind].push(new WeakRef(view));
              return [element, view.eval(code)];
            };
            for (let i = 0; i < 3; i++) {
              frame('plain', '1')[0].remove();
              frame('observer', "new MutationObserver(() => {}).observe(document.body, {childList: true}); document.body.append('x');")[0].remove();
              frame('blob', "URL.createObjectURL(new Blob(['x']))")[0].remove();
              const [element, worker] = frame('worker', "new Worker('data:text/javascript,onmessage = event => postMessage(event.data);')");
              worker.onmessage = () => setTimeout(() => element.remove(), 0);
              worker.postMessage('ready');
            }
            </script>"#
                .to_vec(),
            2000,
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    for _ in 0..10 {
        assert!(client.advance(10.).unwrap().is_empty());
    }
    let errors = client
        .evaluate(
            "const alive = list => list.filter(ref => ref.deref() !== undefined).length;
             const counts = [alive(refs.plain), alive(refs.observer), alive(refs.blob), alive(refs.worker)].join();
             // The blob URL store is made in the first realm that needs one.
             if (counts !== '0,0,1,0') throw new Error('frames alive: ' + counts);"
                .into(),
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
}
