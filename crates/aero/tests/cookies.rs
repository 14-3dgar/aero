#![cfg(feature = "script")]
//! `document.cookie` in the renderer process shares the browser's cookie jar:
//! a document starts with the jar's cookies for its URL (HttpOnly ones left
//! out) and every assignment reaches the jar through the resource loader.
use aero::{
    net::{CookieAccess, CookieJar, Fetcher},
    script::{ScriptView, client::ScriptClient, resources::ThreadedResources},
};
use std::{path::Path, sync::Arc};

const URL: &str = "https://example.test/dir/index.html";

#[test]
fn document_cookie_reads_and_writes_the_browser_jar() {
    let jar = Arc::new(CookieJar::in_memory());
    let page = url::Url::parse(URL).unwrap();
    jar.store_response(
        &page,
        ["sid=1; HttpOnly; Path=/", "theme=dark; Path=/"].into_iter(),
    );
    let fetcher = Arc::new(Fetcher::with_cookies(Arc::clone(&jar)));
    let cookies = String::from_utf8(
        fetcher
            .fetch_resource_from(&CookieAccess::Read { url: URL.into() }.encode(), Some(URL))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(cookies, "theme=dark");

    let mut client = ScriptClient::spawn(Path::new(env!("CARGO_BIN_EXE_aero"))).unwrap();
    let loader = {
        let fetcher = Arc::clone(&fetcher);
        ThreadedResources::new(move |url| fetcher.fetch_resource_from(url, Some(URL)))
    };
    let errors = client
        .open_progressive_with_cookies(
            br#"<!doctype html><script>
            window.first = document.cookie;
            document.cookie = 'consent=yes; Max-Age=3600; Path=/';
            document.cookie = 'theme=; Max-Age=0; Path=/';
            document.cookie = 'hidden=1; HttpOnly';
            window.second = document.cookie;
            </script>"#
                .to_vec(),
            2000,
            ScriptView {
                url: Some(URL.into()),
                ..Default::default()
            },
            cookies,
            Box::new(loader),
        )
        .unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    let check = |client: &mut ScriptClient, condition: &str| {
        let errors = client
            .evaluate(format!(
                "if (!({condition})) throw Error('failed: ' + {condition:?} + ' ' + first + ' / ' + second)"
            ))
            .unwrap();
        assert!(errors.is_empty(), "{errors:?}");
    };
    check(
        &mut client,
        "first === 'theme=dark' && second === 'consent=yes'",
    );
    // The writes reach the jar once the renderer's loader turns run.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while jar.document_cookies(&page) != "consent=yes" {
        assert!(
            std::time::Instant::now() < deadline,
            "jar has {:?}",
            jar.document_cookies(&page)
        );
        client.advance_with_viewport(0., None).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        jar.request_header(&page)
            .as_deref()
            .map(|h| h.contains("sid=1")),
        Some(true)
    );
    // A renderer cannot reach another origin's cookies.
    assert!(
        fetcher
            .fetch_resource_from(
                &CookieAccess::Read {
                    url: "https://other.test/".into()
                }
                .encode(),
                Some(URL)
            )
            .is_none()
    );
}
