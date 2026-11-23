#![cfg(feature = "script")]
use aero::script::{ScriptEngine, ScriptView};
use std::time::Duration;

#[test]
fn stylesheet_interfaces_reflect_live_attributes_tokens_urls_and_native_disable_state() {
    let engine = ScriptEngine::new().unwrap();
    let result=engine.execute_html_in_view(br#"<!doctype html><base href=../css/><body><style id=sheet>#box{width:80px}</style><div id=box></div><script>
    const assert=(value,label)=>{if(!value)throw Error(label)};
    const throws=(fn,label)=>{try{fn()}catch(e){assert(e instanceof TypeError,label);return}throw Error(label)};
    const link=document.createElement('link'), style=document.getElementById('sheet');
    assert(link instanceof HTMLLinkElement && link instanceof HTMLElement,'link wrapper');
    assert(style instanceof HTMLStyleElement && Object.prototype.toString.call(style)==='[object HTMLStyleElement]','style wrapper');
    throws(()=>new HTMLLinkElement(),'illegal link constructor');
    throws(()=>Object.getOwnPropertyDescriptor(HTMLLinkElement.prototype,'href').get.call(style),'href brand');
    throws(()=>Object.getOwnPropertyDescriptor(HTMLStyleElement.prototype,'disabled').set.call(link,true),'disabled brand');
    assert(link.href==='' && link.rel==='' && link.media==='' && !link.disabled,'link defaults');
    link.href='theme.css';assert(link.getAttribute('href')==='theme.css' && link.href==='https://example.test/css/theme.css','href base');
    link.href='\ud800';assert(link.getAttribute('href')==='\ufffd','href USV');
    throws(()=>{link.href=Symbol()},'href Symbol');
    link.rel='stylesheet stylesheet';const rel=link.relList;
    assert(rel===link.relList && rel.length===1 && rel[0]==='stylesheet' && rel.supports('STYLESHEET') && !rel.supports('icon'),'relList');
    link.classList.add('css');assert(link.className==='css' && rel.value==='stylesheet stylesheet','attribute isolation');
    rel.add('alternate');assert(link.rel==='stylesheet alternate','rel mutation');
    link.relList='stylesheet';assert(rel.value==='stylesheet','PutForwards');
    link.media='screen';link.type='text/css';link.hreflang='en';link.integrity='test';link.disabled=true;
    assert(link.hasAttribute('disabled') && link.disabled && link.getAttribute('media')==='screen' && link.type==='text/css','link reflection');
    link.removeAttribute('disabled');assert(!link.disabled,'disabled live');
    link.sizes='16x16 32x32';assert(link.sizes.length===2 && link.sizes===link.sizes,'sizes identity');throws(()=>link.sizes.supports('16x16'),'sizes supported tokens');
    link.blocking.add('render');assert(link.getAttribute('blocking')==='render' && link.blocking.supports('render'),'blocking reflection');
    link.crossOrigin='bad';assert(link.crossOrigin==='anonymous','crossOrigin invalid');link.crossOrigin='USE-CREDENTIALS';assert(link.crossOrigin==='use-credentials','crossOrigin enum');link.crossOrigin=null;assert(link.crossOrigin===null && !link.hasAttribute('crossorigin'),'crossOrigin null');
    link.fetchPriority='HIGH';assert(link.fetchPriority==='high','priority enum');link.fetchPriority='bad';assert(link.fetchPriority==='auto','priority invalid');
    link.as='STYLE';assert(link.as==='style','as enum');link.as='bad';assert(link.as==='','as invalid');
    link.referrerPolicy='NO-REFERRER';assert(link.referrerPolicy==='no-referrer','policy enum');
    const box=document.getElementById('box');assert(box.getBoundingClientRect().width===80,'sheet initial');
    style.disabled=true;assert(style.disabled && !style.hasAttribute('disabled') && box.getBoundingClientRect().width!==80,'native disabled');
    style.media='screen';assert(style.disabled,'media does not recreate sheet');
    const copy=style.cloneNode(true);assert(!copy.disabled,'clone has no associated sheet');
    style.textContent='#box{width:90px}';assert(!style.disabled && box.getBoundingClientRect().width===90,'content recreated sheet');
    style.disabled=true;style.firstChild.textContent='#box{width:100px}';assert(!style.disabled && box.getBoundingClientRect().width===100,'character data recreated sheet');
    style.disabled=true;style.type='text/plain';assert(!style.disabled && box.getBoundingClientRect().width!==100,'type loses sheet');
    style.disabled=true;style.type='text/css';assert(!style.disabled && box.getBoundingClientRect().width===100,'missing sheet setter ignored');
    style.disabled=true;style.parentNode.removeChild(style);assert(!style.disabled,'removal loses sheet');
    style.disabled=true;document.body.appendChild(style);assert(!style.disabled && box.getBoundingClientRect().width===100,'reattach creates enabled sheet');
    const detached=document.createElement('style');detached.disabled=true;detached.textContent='#box{width:110px}';document.body.appendChild(detached);assert(!detached.disabled && box.getBoundingClientRect().width===110,'detached setter ignored');
    document.body.setAttribute('data-elements','PASS');
    </script>"#,Duration::from_secs(2),ScriptView {url:Some("https://example.test/pages/index.html".into()),..Default::default()},None).unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.document.dump().contains("data-elements=\"PASS\""));
}

#[test]
fn retained_stylesheet_disabled_state_repaints_without_attribute_mutations_and_survives_gc() {
    use aero::{
        protocol::{self, RenderRequest},
        script::client::ScriptClient,
    };
    use std::path::Path;
    let mut client = ScriptClient::spawn_with_env(
        Path::new(env!("CARGO_BIN_EXE_aero")),
        &[("AERO_GC_STRESS", "1")],
    )
    .unwrap();
    let pid = client.process_id();
    let errors=client.open(b"<!doctype html><style id=sheet>body{margin:0}#box{position:absolute;left:10px;top:10px;width:80px;height:50px;background:rgb(1,200,3)}</style><body><div id=box></div><script>const sheet=document.getElementById('sheet');const link=document.createElement('link');const rel=link.relList;let mutations=[];new MutationObserver(records=>mutations.push(...records)).observe(sheet,{attributes:true});</script>".to_vec(),2000).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let req = RenderRequest {
        version: protocol::VERSION,
        request_id: 1,
        html: Vec::new(),
        width: 320,
        height: 200,
        scroll_y: 0.,
        url: Some("file:///fixture/index.html".into()),
        resources: Vec::new(),
        discovery_only: false,
        diagnostics: true,
    };
    let enabled = client.render(&req).unwrap();
    assert_eq!(
        image::load_from_memory(&enabled.png)
            .unwrap()
            .to_rgba8()
            .get_pixel(15, 55)
            .0,
        [1, 200, 3, 255]
    );
    let revision = client.revision();
    assert!(client.evaluate("sheet.disabled=true;Promise.resolve().then(()=>{if(mutations.length || sheet.hasAttribute('disabled')) throw Error('CSS flag is not a DOM mutation')});".into()).unwrap().is_empty());
    assert!(client.revision() > revision);
    let disabled = client.render(&req).unwrap();
    assert_eq!(disabled.dom, enabled.dom);
    assert_ne!(
        image::load_from_memory(&disabled.png)
            .unwrap()
            .to_rgba8()
            .get_pixel(15, 55)
            .0,
        [1, 200, 3, 255]
    );
    assert!(client.evaluate("if(sheet!==document.getElementById('sheet') || !sheet.disabled || rel!==link.relList) throw Error('retained wrapper/state');sheet.disabled=false;rel.add('stylesheet');if(link.rel!=='stylesheet') throw Error('retained token owner');".into()).unwrap().is_empty());
    let restored = client.render(&req).unwrap();
    assert_eq!(restored.png, enabled.png);
    assert_eq!(client.process_id(), pid);
    client.close().unwrap();
    assert!(client.open(b"<body><script>if(typeof sheet!=='undefined') throw Error('native sheet leaked');const fresh=document.createElement('style');if(fresh.disabled) throw Error('disabled leaked');</script>".to_vec(),2000).unwrap().is_empty());
    client.close().unwrap();
}
