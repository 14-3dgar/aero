//! Attributes and the inline style declaration block.
use super::{Strings, native};
use crate::dom::{Document, NodeId, NodeKind};
use crate::script::cssom::DeclarationBlock;
use crate::script::host::Agent;
use serde_json::{Value as Json, json};

/// getAttribute: HTML elements match the lowercased name.
pub(in crate::script) fn attribute(
    document: &Document,
    node: NodeId,
    name: &str,
) -> anyhow::Result<Option<String>> {
    let NodeKind::Element(e) = &document.node(node).kind else {
        anyhow::bail!("not an element")
    };
    Ok(
        if e.name.ns == html5ever::ns!(html) && name.bytes().any(|b| b.is_ascii_uppercase()) {
            e.attr(&name.to_ascii_lowercase()).map(str::to_owned)
        } else {
            e.attr(name).map(str::to_owned)
        },
    )
}

/// The CSSOM operations on an element's inline declaration block.
pub(in crate::script) enum CssOp<'a> {
    Get(&'a str),
    Priority(&'a str),
    Names,
    Remove(&'a str),
    Set(&'a str, &'a str, &'a str),
    Text(Option<&'a str>),
}
impl CssOp<'_> {
    fn argument_bytes(&self) -> usize {
        match self {
            CssOp::Get(a) | CssOp::Priority(a) | CssOp::Remove(a) | CssOp::Text(Some(a)) => a.len(),
            CssOp::Set(a, b, c) => a.len() + b.len() + c.len(),
            CssOp::Names | CssOp::Text(None) => 0,
        }
    }
}

impl Agent {
    pub(in crate::script) fn set_attribute(
        &mut self,
        document: &mut Document,
        node: NodeId,
        name: &str,
        value: &str,
    ) -> anyhow::Result<()> {
        document
            .set_attribute(node, name, value)
            .map_err(anyhow::Error::msg)?;
        if name.eq_ignore_ascii_case("src") {
            self.pending_scripts.push(node);
        }
        Ok(())
    }

    /// Fast zero-clone read of a single inline CSS property (`el.style.prop`).
    pub(in crate::script) fn css_get_str(
        document: &mut Document,
        node: NodeId,
        name: &str,
    ) -> anyhow::Result<String> {
        let NodeKind::Element(element) = &document.node(node).kind else {
            anyhow::bail!("not an element");
        };
        if let Some(block) = element.inline_style.as_deref() {
            return Ok(block.value(name).to_owned());
        }
        let Some(raw) = element.attr("style") else {
            return Ok(String::new());
        };
        let block = DeclarationBlock::parse(raw)?;
        let value = block.value(name).to_owned();
        if let NodeKind::Element(element) =
            &mut document.get_mut(node).expect("owned element").kind
        {
            element.inline_style = Some(Box::new(block));
        }
        Ok(value)
    }

    pub(in crate::script) fn css(
        &mut self,
        document: &mut Document,
        node: NodeId,
        op: CssOp<'_>,
    ) -> anyhow::Result<Json> {
        let NodeKind::Element(element) = &document.node(node).kind else {
            anyhow::bail!("not an element");
        };
        // Fast zero-clone read path for Get / Priority / Names / Text(None).
        if matches!(
            op,
            CssOp::Get(_) | CssOp::Priority(_) | CssOp::Names | CssOp::Text(None)
        ) {
            if let Some(block) = element.inline_style.as_deref() {
                return Ok(match op {
                    CssOp::Get(name) => json!(block.value(name)),
                    CssOp::Priority(name) => json!(block.priority(name)),
                    CssOp::Names => json!(block.names),
                    CssOp::Text(None) => json!(block.serialize()),
                    _ => unreachable!(),
                });
            }
            let raw = element.attr("style");
            let cache = raw.is_some();
            let block = match raw {
                Some(raw) => DeclarationBlock::parse(raw)?,
                None => DeclarationBlock::default(),
            };
            let result = match op {
                CssOp::Get(name) => json!(block.value(name)),
                CssOp::Priority(name) => json!(block.priority(name)),
                CssOp::Names => json!(block.names),
                CssOp::Text(None) => json!(block.serialize()),
                _ => unreachable!(),
            };
            if cache {
                let NodeKind::Element(element) =
                    &mut document.get_mut(node).expect("owned element").kind
                else {
                    unreachable!();
                };
                element.inline_style = Some(Box::new(block));
            }
            return Ok(result);
        }
        // Mutation path (Set / Remove / Text(Some)): avoid double-cloning by
        // taking ownership of the cached block when present.
        let mut next = element.inline_style.as_deref().cloned().map_or_else(
            || DeclarationBlock::parse(element.attr("style").unwrap_or("")),
            Ok,
        )?;
        let (changed, result) = match op {
            CssOp::Remove(name) => {
                let before = next.clone();
                let removed = next.remove(name);
                (next != before, json!(removed))
            }
            CssOp::Set(name, value, priority) => {
                let before = next.clone();
                next.set(name, value, priority)?;
                (next != before, Json::Null)
            }
            CssOp::Text(Some(text)) => {
                next = DeclarationBlock::parse(text)?;
                (true, Json::Null)
            }
            _ => unreachable!(),
        };
        if changed {
            let css = next.serialize();
            // Pending shorthand values can be retained in the native
            // block while disappearing from attribute serialization.
            self.charge(css.len() + op.argument_bytes())?;
            document
                .set_attribute(node, "style", &css)
                .map_err(anyhow::Error::msg)?;
            self.touch();
            let NodeKind::Element(element) =
                &mut document.get_mut(node).expect("owned element").kind
            else {
                unreachable!();
            };
            element.inline_style = Some(Box::new(next));
        }
        Ok(result)
    }
}

native!(get_attribute, false, |ctx| {
    let node = ctx.node(0)?;
    let name = ctx.string(1)?;
    attribute(ctx.document, node, &name)
});
native!(has_attribute, false, |ctx| {
    let node = ctx.node(0)?;
    let name = ctx.string(1)?;
    Ok(attribute(ctx.document, node, &name)?.is_some())
});
native!(set_attribute, true, |ctx| {
    let node = ctx.node(0)?;
    let name = ctx.string(1)?;
    let value = ctx.string(2)?;
    ctx.agent.charge(name.len() + value.len())?;
    ctx.agent.touch();
    ctx.agent.set_attribute(ctx.document, node, &name, &value)
});
// `handlerAttributes(node)`: the element's `on*` attributes as flat
// name/value pairs (event handler content attributes, compiled lazily by the
// bootstrap).
native!(handler_attributes, false, |ctx| {
    let node = ctx.node(0)?;
    let NodeKind::Element(element) = &ctx.document.node(node).kind else {
        anyhow::bail!("not an element")
    };
    let mut pairs = Vec::new();
    for attribute in &element.attrs {
        let name = &*attribute.name.local;
        if attribute.name.ns.is_empty()
            && name.len() > 2
            && name.as_bytes()[..2].eq_ignore_ascii_case(b"on")
        {
            pairs.push(name.to_ascii_lowercase());
            pairs.push(attribute.value.to_string());
        }
    }
    Ok(Strings(pairs))
});
// `attributeNames(node)`: qualified attribute names in order
// (getAttributeNames, dataset keys).
native!(attribute_names, false, |ctx| {
    let node = ctx.node(0)?;
    let NodeKind::Element(element) = &ctx.document.node(node).kind else {
        anyhow::bail!("not an element")
    };
    Ok(Strings(
        element
            .attrs
            .iter()
            .map(|attribute| match &attribute.name.prefix {
                Some(prefix) => format!("{prefix}:{}", attribute.name.local),
                None => attribute.name.local.to_string(),
            })
            .collect(),
    ))
});
native!(remove_attribute, true, |ctx| {
    let node = ctx.node(0)?;
    let name = ctx.string(1)?;
    ctx.agent.touch();
    ctx.document
        .remove_attribute(node, &name)
        .map_err(anyhow::Error::msg)
});
native!(css_get, false, |ctx| {
    let node = ctx.node(0)?;
    let name = ctx.string(1)?;
    Agent::css_get_str(ctx.document, node, &name)
});
native!(css_set, true, |ctx| {
    let node = ctx.node(0)?;
    let name = ctx.string(1)?;
    let value = ctx.string(2)?;
    let priority = ctx.string(3)?;
    ctx.agent
        .css(ctx.document, node, CssOp::Set(&name, &value, &priority))
        .map(drop)
});
// `attributes(node)`: the attribute list as flat (namespace, prefix, local
// name, value) quadruples, '' for a null namespace or prefix (Attr and
// NamedNodeMap).
native!(attributes, false, |ctx| {
    let node = ctx.node(0)?;
    let NodeKind::Element(element) = &ctx.document.node(node).kind else {
        anyhow::bail!("not an element")
    };
    let mut items = Vec::with_capacity(element.attrs.len() * 4);
    for attribute in &element.attrs {
        items.push(attribute.name.ns.to_string());
        items.push(
            attribute
                .name
                .prefix
                .as_ref()
                .map_or_else(String::new, ToString::to_string),
        );
        items.push(attribute.name.local.to_string());
        items.push(attribute.value.to_string());
    }
    Ok(Strings(items))
});
// `getAttributeNS(node, namespace, local)`: '' is the null namespace.
native!(get_attribute_ns, false, |ctx| {
    let node = ctx.node(0)?;
    let namespace = ctx.string(1)?;
    let local = ctx.string(2)?;
    let NodeKind::Element(element) = &ctx.document.node(node).kind else {
        anyhow::bail!("not an element")
    };
    Ok(element
        .attrs
        .iter()
        .find(|a| *a.name.ns == *namespace && *a.name.local == *local)
        .map(|a| a.value.to_string()))
});
// `setAttributeNS(node, namespace, prefix, local, value)`, validated by the
// bootstrap ('' for a null namespace or prefix).
native!(set_attribute_ns, true, |ctx| {
    let node = ctx.node(0)?;
    let namespace = ctx.string(1)?;
    let prefix = ctx.string(2)?;
    let local = ctx.string(3)?;
    let value = ctx.string(4)?;
    ctx.agent.charge(local.len() + value.len())?;
    ctx.agent.touch();
    if namespace.is_empty() && !local.bytes().any(|b| b.is_ascii_uppercase()) {
        return ctx.agent.set_attribute(ctx.document, node, &local, &value);
    }
    ctx.document
        .set_attribute_ns(
            node,
            &namespace,
            (!prefix.is_empty()).then_some(prefix.as_str()),
            &local,
            &value,
        )
        .map_err(anyhow::Error::msg)
});
native!(remove_attribute_ns, true, |ctx| {
    let node = ctx.node(0)?;
    let namespace = ctx.string(1)?;
    let local = ctx.string(2)?;
    ctx.agent.touch();
    ctx.document
        .remove_attribute_ns(node, &namespace, &local)
        .map_err(anyhow::Error::msg)
});
// `innerHTML` setter: parses `text` in the element's (or shadow root's)
// context and replaces its children (template contents for a template).
native!(set_inner_html, true, |ctx| {
    let node = ctx.node(0)?;
    let text = ctx.string(1)?;
    ctx.agent.set_inner_html(ctx.document, node, &text)
});

// Shadow DOM and templates.
native!(shadow_root, false, |ctx| {
    use crate::dom::shadow::ShadowMode;
    let node = ctx.node(0)?;
    anyhow::ensure!(
        matches!(ctx.document.node(node).kind, NodeKind::Element(_)),
        "not an element"
    );
    let document = &*ctx.document;
    Ok(document
        .shadow_root(node)
        .filter(|root| document.shadow_data(*root).unwrap().options.mode == ShadowMode::Open))
});
native!(template_content, false, |ctx| {
    let node = ctx.node(0)?;
    let NodeKind::Element(e) = &ctx.document.node(node).kind else {
        anyhow::bail!("not a template");
    };
    Ok(e.template)
});
// `[host, mode, slotAssignment, flags]` of a shadow root, flags being
// delegatesFocus (1), clonable (2) and serializable (4).
native!(shadow_info, false, |ctx| {
    use super::Item;
    let node = ctx.node(0)?;
    let data = ctx
        .document
        .shadow_data(node)
        .ok_or_else(|| anyhow::anyhow!("not a shadow root"))?;
    let host = ctx.agent.id(data.host) as i32;
    let options = data.options;
    let flags = i32::from(options.delegates_focus)
        | i32::from(options.clonable) << 1
        | i32::from(options.serializable) << 2;
    Ok(super::Items(vec![
        Item::Int(host),
        Item::Str(options.mode.as_str().to_owned()),
        Item::Str(options.slot_assignment.as_str().to_owned()),
        Item::Int(flags),
    ]))
});
// `attachShadow(handle, mode, slotAssignment, flags)` with validated
// options (flags as in `shadowInfo`).
native!(attach_shadow, true, |ctx| {
    use crate::dom::shadow::{ShadowMode, ShadowOptions, SlotAssignment};
    let node = ctx.node(0)?;
    let mode = match ctx.string(1)?.as_str() {
        "open" => ShadowMode::Open,
        "closed" => ShadowMode::Closed,
        _ => anyhow::bail!("invalid shadow mode"),
    };
    let slot_assignment = match ctx.string(2)?.as_str() {
        "named" => SlotAssignment::Named,
        "manual" => SlotAssignment::Manual,
        _ => anyhow::bail!("invalid slot assignment"),
    };
    let flags = ctx.int(3)?;
    let options = ShadowOptions {
        mode,
        delegates_focus: flags & 1 != 0,
        clonable: flags & 2 != 0,
        serializable: flags & 4 != 0,
        slot_assignment,
    };
    ctx.agent.touch();
    // Attaching leaves the document version alone; bump the epoch instead.
    let entry = ctx.agent.entry_mut(ctx.realm)?;
    entry.epoch = entry.epoch.wrapping_add(1);
    anyhow::ensure!(
        ctx.document.shadow_root(node).is_some()
            || ctx.document.len() < ctx.agent.node_budget(ctx.document),
        "DOM node budget exceeded"
    );
    ctx.document
        .attach_shadow(node, options)
        .map_err(|message| {
            anyhow::Error::new(crate::script::host::DomError {
                name: "NotSupportedError",
                message,
            })
        })
});
// Upgrade candidates in shadow-including tree order: elements of the node's
// subtree named `name` (any defined name for null).
native!(custom_candidates, false, |ctx| {
    let node = ctx.node(0)?;
    let name = ctx.optional_string(1)?;
    Ok(ctx.document.custom_candidates(node, name.as_deref()))
});
// `setAdoptedSheets(handle, ...texts)`: a document's or shadow root's
// adopted style sheet sources.
native!(set_adopted_sheets, true, |ctx| {
    let node = ctx.node(0)?;
    anyhow::ensure!(
        matches!(ctx.document.node(node).kind, NodeKind::Document)
            || ctx.document.shadow_data(node).is_some(),
        "not a document or shadow root"
    );
    let sheets = (1..ctx.argc())
        .map(|i| ctx.string(i).map(Into::into))
        .collect::<anyhow::Result<Vec<std::sync::Arc<str>>>>()?;
    ctx.agent
        .charge(sheets.iter().map(|text| text.len()).sum())?;
    ctx.document.set_adopted_sheets(node, sheets);
    ctx.agent.touch();
    Ok(())
});
// `getRootNode`: the tree root, or the shadow-including root when composed.
native!(tree_root, false, |ctx| {
    let node = ctx.node(0)?;
    Ok(if ctx.boolean(1) {
        ctx.document.shadow_including_root(node)
    } else {
        ctx.document.tree_root(node)
    })
});
// `getElementById` of a document fragment or shadow root: the first element
// of its subtree in tree order with the given ID.
native!(root_id, false, |ctx| {
    let node = ctx.node(0)?;
    let document = &*ctx.document;
    anyhow::ensure!(
        matches!(
            document.node(node).kind,
            NodeKind::Document | NodeKind::Fragment
        ),
        "not a document or fragment"
    );
    let value = ctx.string(1)?;
    let mut next = document.node(node).first_child;
    while let Some(current) = next {
        let here = document.node(current);
        if let NodeKind::Element(e) = &here.kind
            && e.attr("id") == Some(value.as_str())
        {
            return Ok(Some(current));
        }
        // Preorder successor within `node`'s subtree.
        next = here.first_child.or_else(|| {
            let mut up = current;
            loop {
                let n = document.node(up);
                if n.next_sibling.is_some() {
                    return n.next_sibling;
                }
                match n.parent {
                    Some(parent) if parent != node => up = parent,
                    _ => return None,
                }
            }
        });
    }
    Ok(None)
});
// `offsetParent` and the `offset*` metrics (0 top, 1 left, 2 width, 3
// height) of an element's first border box, from the layout observation.
native!(offset_parent, false, |ctx| {
    let node = ctx.node(0)?;
    let offset = ctx.agent.offset_of(ctx.document, ctx.realm, node)?;
    Ok(offset.and_then(|(parent, _)| parent))
});
native!(offset_metric, false, |ctx| {
    let node = ctx.node(0)?;
    let which = ctx.int(1)?;
    let offset = ctx.agent.offset_of(ctx.document, ctx.realm, node)?;
    Ok(offset.map_or(0., |(_, rect)| {
        f64::from(match which {
            0 => rect.y,
            1 => rect.x,
            2 => rect.width,
            _ => rect.height,
        })
    }))
});
// CSSOM View reads from the layout observation.
// Optional arg 1 (`need_scroll`, default true): pass false for `client*` reads
// to avoid walking descendants for `scrollWidth`/`scrollHeight` and to answer
// root `client*` directly from the viewport without forcing layout.
native!(scroll_metrics, false, |ctx| {
    let node = ctx.node(0)?;
    let need_scroll = if ctx.argc() > 1 {
        ctx.boolean(1)
    } else {
        true
    };
    let metrics = ctx
        .agent
        .scroll_metrics_mode_of(ctx.document, ctx.realm, node, need_scroll)?;
    Ok(super::Items(
        metrics
            .into_iter()
            .map(|value| super::Item::Num(f64::from(value)))
            .collect(),
    ))
});
// `[scrollLeft, scrollTop]` of a scroll container.
native!(scroll_offset, false, |ctx| {
    let node = ctx.node(0)?;
    let (x, y) = ctx.agent.scroll_offset_of(ctx.document, ctx.realm, node)?;
    Ok(super::Items(vec![
        super::Item::Num(f64::from(x)),
        super::Item::Num(f64::from(y)),
    ]))
});
// `setScrollOffset(element, left, top, user)` (NaN keeps an axis): scrolls a
// scroll container within its scroll range, as the user when `user`
// (`overflow: hidden` axes then stay put); whether its position changed.
native!(set_scroll_offset, false, |ctx| {
    let node = ctx.node(0)?;
    let (left, top) = (ctx.number(1)?, ctx.number(2)?);
    let user = ctx.int(3)? != 0;
    let axis = |value: f64| (!value.is_nan()).then_some(value as f32);
    ctx.agent
        .scroll_element(ctx.document, ctx.realm, node, axis(left), axis(top), user)
});
// `hasImages(node)`: whether the node's document ever created an HTML img.
native!(has_images, false, |ctx| {
    ctx.node(0)?;
    Ok(ctx.document.has_img_elements())
});
// `hasMedia(node)`: whether the node's document ever created an HTML
// video or audio element.
native!(has_media, false, |ctx| {
    ctx.node(0)?;
    Ok(ctx.document.has_media_elements())
});
// `detachedImages(node)`: the disconnected img elements of the node's arena
// whose loads are watched.
native!(detached_images, false, |ctx| {
    ctx.node(0)?;
    Ok(ctx.document.detached_images().to_vec())
});
// `forgetDetachedImage(img)`: the image's load settled; stop loading it.
native!(forget_detached_image, true, |ctx| {
    let node = ctx.node(0)?;
    ctx.document.forget_detached_image(node);
    Ok(())
});
// `imageState(img)`: `[url, state, width, height]`, state 0 without a
// source, 1 loading, 2 loaded (with its natural size), 3 broken.
native!(image_state, false, |ctx| {
    use crate::render::ImageLoad;
    let node = ctx.node(0)?;
    let (url, state, width, height) =
        match ctx.agent.image_load_of(ctx.document, ctx.realm, node)? {
            ImageLoad::None => (String::new(), 0, 0, 0),
            ImageLoad::Pending(url) => (url, 1, 0, 0),
            ImageLoad::Loaded(url, width, height) => (url, 2, width, height),
            ImageLoad::Broken(url) => (url, 3, 0, 0),
        };
    Ok(super::Items(vec![
        super::Item::Str(url),
        super::Item::Int(state),
        super::Item::Num(f64::from(width)),
        super::Item::Num(f64::from(height)),
    ]))
});
// Flat `[x, y, width, height, ...]` of the element's client rects.
native!(client_rects, false, |ctx| {
    let node = ctx.node(0)?;
    let rects = ctx.agent.client_rects_of(ctx.document, ctx.realm, node)?;
    Ok(super::Items(
        rects
            .into_iter()
            .flat_map(|r| [r.x, r.y, r.width, r.height])
            .map(|value| super::Item::Num(f64::from(value)))
            .collect(),
    ))
});
native!(element_from_point, false, |ctx| {
    let node = ctx.node(0)?;
    let (x, y) = (ctx.number(1)? as f32, ctx.number(2)? as f32);
    ctx.agent
        .element_from_point(ctx.document, ctx.realm, node, x, y)
});
native!(computed_resolved, false, |ctx| {
    let node = ctx.node(0)?;
    let (pseudo, property) = (ctx.string(1)?, ctx.string(2)?);
    ctx.agent
        .computed_resolved(ctx.document, ctx.realm, node, &pseudo, &property)
});
native!(define_custom, false, realm, |ctx| {
    let name = ctx.string(0)?;
    let mut observed: aero_style::FxHashSet<String> = Default::default();
    if let Some(list) = ctx.optional_string(1)? {
        for attr in list.split('\0') {
            if !attr.is_empty() {
                observed.insert(attr.to_owned());
            }
        }
    }
    ctx.document.define_custom_name(&name, observed);
    Ok(())
});
