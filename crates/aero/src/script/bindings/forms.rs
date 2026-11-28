//! Form control state (values, checkedness, selectedness, selection, form
//! owners), focus and pointer states, over the native state in `dom/forms.rs`
//! and `Document::interaction`. Changes that
//! the renderer shows (values, checkedness, selectedness, focus) bump the
//! render revision; none of them queues mutation records.
use super::{HandleList, native};
use crate::dom::{Document, NodeId, NodeKind};

fn local_name(document: &Document, node: NodeId) -> anyhow::Result<&str> {
    match &document.node(node).kind {
        NodeKind::Element(e) if e.name.ns == html5ever::ns!(html) => Ok(&e.name.local),
        _ => anyhow::bail!("not an HTML element"),
    }
}
fn expect(document: &Document, node: NodeId, names: &[&str]) -> anyhow::Result<()> {
    anyhow::ensure!(
        names.contains(&local_name(document, node)?),
        "not a {} element",
        names.join(" or ")
    );
    Ok(())
}
fn index(value: usize) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

// `inputType(input)`: the canonical keyword of its type state.
native!(input_type, false, |ctx| {
    let node = ctx.node(0)?;
    expect(ctx.document, node, &["input"])?;
    Ok(ctx.document.input_type(node).as_str().to_owned())
});
// `controlValue(element)`: the value of an input, textarea, select or option.
native!(control_value, false, |ctx| {
    let node = ctx.node(0)?;
    Ok(match local_name(ctx.document, node)? {
        "input" => ctx.document.input_value(node),
        "textarea" => ctx.document.textarea_value(node),
        "select" => ctx.document.select_value(node),
        "option" => ctx.document.option_value(node),
        _ => anyhow::bail!("not a form control"),
    })
});
// `setControlValue(element, value)`: sets the dirty value of an input in
// value mode or a textarea (returning the stored, sanitized value), or
// selects a select's first option with that value (returning "").
native!(set_control_value, false, |ctx| {
    let node = ctx.node(0)?;
    let value = ctx.string(1)?;
    ctx.agent.charge(value.len())?;
    ctx.agent.touch();
    Ok(match local_name(ctx.document, node)? {
        "input" => ctx.document.set_input_value(node, &value),
        "textarea" => ctx.document.set_textarea_value(node, &value),
        "select" => {
            ctx.document.set_select_value(node, &value);
            String::new()
        }
        _ => anyhow::bail!("not a form control"),
    })
});
native!(checked, false, |ctx| {
    let node = ctx.node(0)?;
    expect(ctx.document, node, &["input"])?;
    Ok(ctx.document.checkedness(node))
});
// `setChecked(input, checked)`: dirty checkedness; radio groups update.
native!(set_checked, false, |ctx| {
    let node = ctx.node(0)?;
    expect(ctx.document, node, &["input"])?;
    ctx.agent.touch();
    ctx.document.set_checkedness(node, ctx.boolean(1));
    Ok(())
});
native!(selected, false, |ctx| {
    let node = ctx.node(0)?;
    expect(ctx.document, node, &["option"])?;
    Ok(ctx.document.option_selected(node))
});
native!(set_selected, false, |ctx| {
    let node = ctx.node(0)?;
    expect(ctx.document, node, &["option"])?;
    ctx.agent.touch();
    ctx.document.set_option_selected(node, ctx.boolean(1));
    Ok(())
});
native!(selected_index, false, |ctx| {
    let node = ctx.node(0)?;
    expect(ctx.document, node, &["select"])?;
    Ok(ctx.document.selected_index(node).map_or(-1, index))
});
native!(set_selected_index, false, |ctx| {
    let node = ctx.node(0)?;
    expect(ctx.document, node, &["select"])?;
    let position = ctx.int(1)?;
    ctx.agent.touch();
    ctx.document.set_selected_index(node, i64::from(position));
    Ok(())
});
// `options(select)`: the list of options, in tree order.
native!(options, false, |ctx| {
    let node = ctx.node(0)?;
    expect(ctx.document, node, &["select"])?;
    Ok(ctx.document.select_options(node))
});
// `optionSelect(option)`: the select an option belongs to.
native!(option_select, false, |ctx| {
    let node = ctx.node(0)?;
    expect(ctx.document, node, &["option"])?;
    Ok(ctx.document.option_select(node))
});
// `radioGroup(input)`: the radio buttons of its group, itself included.
native!(radio_group, false, |ctx| {
    let node = ctx.node(0)?;
    expect(ctx.document, node, &["input"])?;
    Ok(ctx.document.radio_group(node))
});
native!(form_owner, false, |ctx| {
    let node = ctx.node(0)?;
    Ok(ctx.document.form_owner(node))
});
native!(form_elements, false, |ctx| {
    let node = ctx.node(0)?;
    expect(ctx.document, node, &["form"])?;
    Ok(ctx.document.form_elements(node))
});
// `formListedElements(form)`: `formElements` with image buttons.
native!(form_listed_elements, false, |ctx| {
    let node = ctx.node(0)?;
    expect(ctx.document, node, &["form"])?;
    Ok(ctx.document.form_listed_elements(node))
});
native!(reset_form, false, |ctx| {
    let node = ctx.node(0)?;
    expect(ctx.document, node, &["form"])?;
    ctx.agent.touch();
    ctx.document.reset_form(node);
    Ok(())
});
// `selection(control)`: [start, end, direction] as stored (the bootstrap
// clamps them to the value's length).
native!(selection, false, |ctx| {
    let node = ctx.node(0)?;
    expect(ctx.document, node, &["input", "textarea"])?;
    let (start, end, direction) = ctx
        .document
        .control_state(node)
        .map_or((0, 0, 0), |state| state.selection);
    Ok(HandleList(vec![start, end, u32::from(direction)]))
});
native!(set_selection, false, |ctx| {
    let node = ctx.node(0)?;
    expect(ctx.document, node, &["input", "textarea"])?;
    let start = u32::try_from(ctx.int(1)?).unwrap_or(0);
    let end = u32::try_from(ctx.int(2)?).unwrap_or(0).max(start);
    let direction = u8::try_from(ctx.int(3)?.clamp(0, 2)).unwrap_or(0);
    if let Some(state) = ctx.document.control_state_mut(node) {
        state.selection = (start, end, direction);
    }
    Ok(())
});
// `focused(document)`: the focused element of a document, if it is still
// connected to it (a removed element loses focus).
native!(focused, false, |ctx| {
    let owner = ctx.document_node(0)?;
    let focus = ctx.document.interaction.focus;
    Ok(focus.filter(|&node| {
        ctx.document.get(node).is_some()
            && ctx.document.owner_document(node) == Some(owner)
            && ctx.document.in_document(node)
    }))
});
// `setFocus(document, element | null)`: the focused area (`:focus`).
native!(set_focus, false, |ctx| {
    ctx.document_node(0)?;
    let node = ctx.optional_node(1)?;
    ctx.agent.touch();
    // Stamp both elements: focused text controls paint a caret, which the
    // layout memo must not replay from an unfocused layout (or back).
    let previous = std::mem::replace(&mut ctx.document.interaction.focus, node);
    for changed in [previous, node].into_iter().flatten() {
        let _ = ctx.document.get_mut(changed);
    }
    ctx.document.interaction.focus_visible = false;
    Ok(())
});
// `setFocusVisible(document, visible)`: whether `:focus-visible` matches
// the focused element (keyboard focus).
native!(set_focus_visible, false, |ctx| {
    ctx.document_node(0)?;
    ctx.agent.touch();
    ctx.document.interaction.focus_visible = ctx.boolean(1);
    Ok(())
});
// `modal(document)`: the dialog `:modal` matches, or null.
native!(modal, false, |ctx| {
    ctx.document_node(0)?;
    let modal = ctx.document.interaction.modal;
    Ok(modal.filter(|&node| ctx.document.get(node).is_some()))
});
// `setModal(document, dialog | null)`: the dialog `:modal` matches.
native!(set_modal, false, |ctx| {
    ctx.document_node(0)?;
    let node = ctx.optional_node(1)?;
    let previous = std::mem::replace(&mut ctx.document.interaction.modal, node);
    if previous != node {
        ctx.agent.touch();
        for changed in [previous, node].into_iter().flatten() {
            let _ = ctx.document.get_mut(changed);
        }
    }
    Ok(())
});
// `setPointerState(document, hovered | null, active | null)`: the elements
// `:hover` and `:active` match (with their ancestors).
native!(set_pointer_state, false, |ctx| {
    ctx.document_node(0)?;
    let hover = ctx.optional_node(1)?;
    let active = ctx.optional_node(2)?;
    let interaction = &mut ctx.document.interaction;
    if (interaction.hover, interaction.active) != (hover, active) {
        ctx.agent.touch();
        interaction.hover = hover;
        interaction.active = active;
    }
    Ok(())
});
