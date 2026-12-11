//! URL natives (the `url` crate implements the WHATWG URL Standard) and the
//! document state behind Location, History and Document: the realm's current
//! document URL, its base URL and its quirks mode. Also the random bytes of
//! `crypto.getRandomValues`.
use super::super::host::DomError;
use super::{Strings, native};

/// The components of a parsed URL in the order `URL` (url.js) reads them:
/// href, origin, protocol, username, password, host, hostname, port,
/// pathname, search, hash.
fn record(url: &url::Url) -> Strings {
    use url::quirks;
    Strings(vec![
        quirks::href(url).to_owned(),
        quirks::origin(url),
        quirks::protocol(url).to_owned(),
        quirks::username(url).to_owned(),
        quirks::password(url).to_owned(),
        quirks::host(url).to_owned(),
        quirks::hostname(url).to_owned(),
        quirks::port(url).to_owned(),
        quirks::pathname(url).to_owned(),
        quirks::search(url).to_owned(),
        quirks::hash(url).to_owned(),
    ])
}

/// Parses `input` against an optional base URL string; None on failure.
fn parse(input: &str, base: Option<&str>) -> Option<url::Url> {
    match base {
        Some(base) => url::Url::parse(base).ok()?.join(input).ok(),
        None => url::Url::parse(input).ok(),
    }
}

// `urlParse(input, base?)`: the component record, or null when either fails.
native!(url_parse, false, realm, |ctx| {
    let input = ctx.string(0)?;
    let base = ctx.optional_string(1)?;
    Ok(parse(&input, base.as_deref()).map(|url| record(&url)))
});
// `urlSet(href, field, value)`: the record after a setter; null when `href`
// is set to an unparsable value (the other setters ignore bad input).
native!(url_set, false, realm, |ctx| {
    use url::quirks;
    let href = ctx.string(0)?;
    let field = ctx.string(1)?;
    let value = ctx.string(2)?;
    let mut url = url::Url::parse(&href).map_err(|error| anyhow::anyhow!("{error}"))?;
    // Setters report failures that the URL Standard ignores; the URL is unchanged.
    let _ = match field.as_str() {
        "href" => {
            if quirks::set_href(&mut url, &value).is_err() {
                return Ok(None);
            }
            Ok(())
        }
        "protocol" => quirks::set_protocol(&mut url, &value),
        "username" => quirks::set_username(&mut url, &value),
        "password" => quirks::set_password(&mut url, &value),
        "host" => quirks::set_host(&mut url, &value),
        "hostname" => quirks::set_hostname(&mut url, &value),
        "port" => quirks::set_port(&mut url, &value),
        "pathname" => {
            quirks::set_pathname(&mut url, &value);
            Ok(())
        }
        "search" => {
            quirks::set_search(&mut url, &value);
            Ok(())
        }
        "hash" => {
            quirks::set_hash(&mut url, &value);
            Ok(())
        }
        _ => anyhow::bail!("unknown URL component"),
    };
    Ok(Some(record(&url)))
});
// `queryParse(text)`: application/x-www-form-urlencoded name/value pairs,
// flattened as [name0, value0, name1, value1, ...].
native!(query_parse, false, realm, |ctx| {
    let text = ctx.string(0)?;
    let text = text.strip_prefix('?').unwrap_or(&text);
    let mut pairs = Vec::new();
    for (name, value) in url::form_urlencoded::parse(text.as_bytes()) {
        pairs.push(name.into_owned());
        pairs.push(value.into_owned());
    }
    Ok(Strings(pairs))
});
// `documentUrl()`: the calling realm's document URL.
native!(document_url, false, realm, |ctx| Ok(ctx
    .agent
    .entry(ctx.realm)?
    .url()
    .unwrap_or_else(|| "about:blank".into())));
// `setDocumentUrl(url)`: a same-document navigation changed the URL.
native!(set_document_url, false, realm, |ctx| {
    let url = ctx.string(0)?;
    let realm = ctx.realm;
    ctx.agent.set_document_url(realm, url)
});
// `baseUrl()`: the calling realm's document base URL (null without one).
native!(base_url, false, realm, |ctx| {
    let realm = ctx.realm;
    Ok(ctx.agent.base_url(realm, Some(&*ctx.document)))
});
// `nodeBaseUrl(node, url?)`: the base URL of the node's own document. The
// realm's document resolves as `baseUrl` does; a document made by script
// uses its first `<base href>`, else `url` (its document URL, from url.js).
native!(node_base_url, false, |ctx| {
    let node = ctx.node(0)?;
    let url = ctx.optional_string(1)?;
    let owner = ctx.document.owner_document(node).unwrap_or(node);
    if owner == ctx.document.root {
        let realm = ctx.realm;
        return Ok(ctx.agent.base_url(realm, Some(&*ctx.document)));
    }
    let url = url.unwrap_or_else(|| "about:blank".into());
    Ok(
        super::super::loading::document_base_from(ctx.document, owner, Some(&url))
            .base()
            .map(|base| base.to_string()),
    )
});
// `quirks(node)`: whether the node's arena was parsed in quirks mode.
native!(quirks, false, |ctx| Ok(
    ctx.document.quirks == html5ever::interface::QuirksMode::Quirks
));
// `randomBytes(count)`: `count` random bytes (at most 65536) as a string of
// code units 0..=255, from the operating system's generator.
native!(random_bytes, false, realm, |ctx| {
    let count = usize::try_from(ctx.int(0)?).unwrap_or(0).min(65_536);
    let mut bytes = vec![0; count];
    getrandom::getrandom(&mut bytes).map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(bytes.into_iter().map(char::from).collect::<String>())
});
// `btoa(text)`: Latin1 string to base64 (WHATWG HTML).
native!(btoa, false, realm, |ctx| {
    use base64::Engine as _;
    let text = ctx.string(0)?;
    let mut bytes = Vec::with_capacity(text.len());
    for ch in text.chars() {
        let code = ch as u32;
        if code > 0xFF {
            anyhow::bail!(DomError {
                name: "InvalidCharacterError",
                message: "The string contains characters outside of the Latin1 range",
            });
        }
        bytes.push(code as u8);
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(&bytes))
});
// `atob(text)`: forgiving-base64 string to Latin1 string (WHATWG Infra).
native!(atob, false, realm, |ctx| {
    use base64::Engine as _;
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    static FORGIVING: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    let text = ctx.string(0)?;
    let mut clean: Vec<u8> = Vec::with_capacity(text.len());
    for b in text.bytes() {
        if !matches!(b, b'\t' | b'\n' | 0x0C | b'\r' | b' ') {
            clean.push(b);
        }
    }
    if clean.len().is_multiple_of(4) {
        if clean.ends_with(b"==") {
            clean.truncate(clean.len() - 2);
        } else if clean.ends_with(b"=") {
            clean.pop();
        }
    }
    if clean.len() % 4 == 1 || clean.contains(&b'=') {
        anyhow::bail!(DomError {
            name: "InvalidCharacterError",
            message: "The string to be decoded is not correctly encoded",
        });
    }
    let bytes = FORGIVING.decode(&clean).map_err(|_| DomError {
        name: "InvalidCharacterError",
        message: "The string to be decoded is not correctly encoded",
    })?;
    Ok(bytes.into_iter().map(char::from).collect::<String>())
});
